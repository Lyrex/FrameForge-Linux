use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{Emitter, Manager};
use tracing::{debug, info, warn};

use crate::app_state::AppState;
use crate::catalogue::sanitize_chat_item_name;
use crate::diagnostics::write_bmp;
use crate::monitor::append_to_file;
use crate::relic_pick::{build_relic_pick_payload, park_overlay_offscreen, relic_pick_hide, relic_pick_show, show_overlay};
use crate::{db, events, log_parser, memory_scanner, ocr, OcrParams};


pub(crate) type RewardOcrResult = (bool, bool, Vec<String>, Vec<f32>, String);

// ── Reward-pipeline parameter groups ──────────────────────────────────────────
// Grouped so the reward-session helpers stay within clippy's argument limit.

/// One OCR attempt's identity: attempt counter, timestamp, card reads, diagnostics.
pub(crate) struct RewardAttempt<'a> {
    pub(crate) attempt: u32,
    pub(crate) ts: &'a str,
    pub(crate) items: &'a [String],
    pub(crate) dbg: &'a str,
}

/// The session-log and last-result paths shared by the reward log helpers.
pub(crate) struct RewardPaths<'a> {
    pub(crate) session_log_path: &'a std::path::Path,
    pub(crate) last_path: &'a std::path::Path,
}

/// The trigger line that opened a reward session plus its catalog prefilter summary.
pub(crate) struct RewardTrigger<'a> {
    pub(crate) timestamp: &'a str,
    pub(crate) trigger_line: &'a str,
    pub(crate) prefilter_log: &'a str,
    pub(crate) catalog_len: usize,
}

/// Mutable reward-screen watch state owned by the EE.log reader loop.
pub(crate) struct DismissState<'a> {
    pub(crate) active_since: &'a mut Option<std::time::Instant>,
    pub(crate) last_dismiss_at: &'a mut Option<std::time::Instant>,
    pub(crate) session_relics: &'a mut Vec<String>,
    pub(crate) projection_state: &'a mut VoidProjectionState,
}

// ── Trade dialog parser ───────────────────────────────────────────────────────

struct ParsedTrade {
    with_player: String,
    trade_type: String,
    offered_items: Vec<(String, i64)>,
    offered_plat: i64,
    received_items: Vec<(String, i64)>,
    received_plat: i64,
    session_id: String,
    timestamp: String,
}

const MAX_TRADE_BUFFER_BYTES: usize = 256 * 1024;
const TRADE_SUCCESS_MARKER: &str = "the trade was successful";

/// Clean a single item line from a trade dialog:
/// strips Warframe PUA rank-dot characters and normalises mod rank suffixes.
fn clean_trade_item(raw: &str) -> String {
    let raw = raw.trim();
    let filled = raw.chars().filter(|&c| c == '\u{E114}').count();
    let total  = raw.chars().filter(|&c| c == '\u{E114}' || c == '\u{E112}').count();
    if total > 0 {
        let base: String = raw.chars().take_while(|&c| c != '\u{E114}' && c != '\u{E112}').collect();
        let base = base.trim();
        return if filled == 0 { format!("{} (R0)", base) } else { format!("{} (R{})", base, filled) };
    }
    if let Some(p) = raw.find(" (") {
        let inside = &raw[p + 2..];
        if let Some(r) = inside.to_lowercase().find("rank ") {
            let rank_n = inside[r + 5..].trim_end_matches(')').trim();
            return format!("{} (R{})", &raw[..p], rank_n);
        }
        return raw[..p].trim().to_string();
    }
    raw.to_string()
}

/// Parse all items from one section of a trade dialog (offered or received).
/// Handles both repeated-line stacking and "Item x N" inline quantities.
fn extract_trade_items(section: &str) -> Vec<(String, i64)> {
    let mut order: Vec<String> = Vec::new();
    let mut counts: HashMap<String, i64> = HashMap::new();
    for line in section.lines() {
        let raw = line.trim();
        if raw.is_empty() || raw.to_lowercase().contains("platinum") { continue; }
        let (raw_name, qty) = if let Some(x_pos) = raw.rfind(" x ") {
            let qty_part = raw[x_pos + 3..].trim();
            if let Ok(n) = qty_part.parse::<i64>() { (&raw[..x_pos], n) } else { (raw, 1i64) }
        } else {
            (raw, 1i64)
        };
        let name = clean_trade_item(raw_name);
        if !name.is_empty() {
            if !counts.contains_key(&name) { order.push(name.clone()); }
            *counts.entry(name).or_insert(0) += qty;
        }
    }
    order.into_iter().map(|k| { let q = counts[&k]; (k, q) }).collect()
}

/// Parse the full trade confirmation dialog from EE.log.
/// Returns None if the dialog doesn't contain the expected markers.
fn parse_trade_dialog(raw: &str) -> Option<ParsedTrade> {
    // Player names in this dialog are sometimes suffixed by a private-use-area
    // glyph (e.g. U+E000, an in-game rank/status icon) with no preceding space —
    // strip trailing PUA codepoints so `with_player` doesn't carry it along.
    let with_player = raw.find("will receive from ")
        .and_then(|i| { let a = &raw[i + 18..]; a.find(" the following").map(|j| {
            a[..j].trim().trim_end_matches(|c: char| ('\u{E000}'..='\u{F8FF}').contains(&c)).trim().to_string()
        }) })?;
    let offered_raw = raw.find("You are offering:")
        .and_then(|i| { let a = &raw[i + 17..]; a.find("and will receive from").map(|j| a[..j].trim().to_string()) })
        .unwrap_or_default();
    let received_raw = raw.find("the following:")
        .and_then(|i| { let a = &raw[i + 14..]; a.find(", title=").map(|j| a[..j].trim().to_string()) })
        .unwrap_or_default();

    let parse_plat = |s: &str| -> i64 {
        s.find("Platinum x ")
            .and_then(|i| s[i + 11..].split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    };

    let offered_plat  = parse_plat(&offered_raw);
    let received_plat = parse_plat(&received_raw);
    let offered_items  = extract_trade_items(&offered_raw);
    let received_items = extract_trade_items(&received_raw);

    if offered_items.is_empty() && received_items.is_empty() && offered_plat == 0 && received_plat == 0 {
        return None;
    }

    let trade_type = if offered_plat > 0 { "purchase" } else if received_plat > 0 { "sale" } else { "trade" };
    let now = chrono::Utc::now();

    Some(ParsedTrade {
        with_player,
        trade_type: trade_type.to_string(),
        offered_items,
        offered_plat,
        received_items,
        received_plat,
        session_id: now.format("%Y%m%dT%H%M%S%3f").to_string(),
        timestamp: now.to_rfc3339(),
    })
}

/// Keep enough raw EE.log text to reconstruct a trade dialog when Windows wakes
/// the tailer while Warframe is still writing the multi-line log entry.
fn collect_trade_completion(
    buf: &str,
    trade_buffer: &mut String,
) -> (bool, Option<ParsedTrade>) {
    trade_buffer.push_str(buf);
    if trade_buffer.len() > MAX_TRADE_BUFFER_BYTES {
        let mut start = trade_buffer.len() - MAX_TRADE_BUFFER_BYTES;
        while !trade_buffer.is_char_boundary(start) {
            start += 1;
        }
        trade_buffer.drain(..start);
    }

    let mut scan_start = trade_buffer
        .len()
        .saturating_sub(buf.len() + TRADE_SUCCESS_MARKER.len());
    while !trade_buffer.is_char_boundary(scan_start) {
        scan_start += 1;
    }
    if !trade_buffer[scan_start..]
        .to_ascii_lowercase()
        .contains(TRADE_SUCCESS_MARKER)
    {
        return (false, None);
    }

    let lower = trade_buffer.to_ascii_lowercase();
    let trade = lower
        .rfind("dialog::createokcancel")
        .and_then(|start| parse_trade_dialog(&trade_buffer[start..]));
    trade_buffer.clear();
    (true, trade)
}

/// Parses outside the database lock and takes it only for the writes. A write
/// that fails leaves its runs queued in the recorder, so this logs and returns
/// rather than tearing the watcher thread down over a busy database.
///
/// The overlay is raised before the runs are written, deliberately: the
/// summary comes from the log, not the row, and a run whose insert failed is
/// still queued for the next attempt. Waiting on the write would only lose
/// the overlay to a transient database failure.
pub(crate) fn record_arbitration_runs(
    app: &tauri::AppHandle,
    recorder: &mut db::ArbitrationRecorder,
    chunk: String,
    live: bool,
) {
    let ended = recorder.parse(chunk);

    let state = app.state::<AppState>();
    let overlay_on = state.arbitration_overlay_enabled.load(Ordering::SeqCst);
    if let Some(summary) = db::live_run_summary(&ended, live, overlay_on) {
        show_overlay(app, "arbitration-overlay");
        if let Err(e) = app.emit(events::ARBITRATION_RUN_ENDED, &summary) {
            warn!(error = %e, "arbitration overlay event not delivered");
        }
    }

    if !recorder.has_pending() {
        return;
    }
    let stored = {
        let conn = match state.conn.lock() {
            Ok(conn) => conn,
            Err(e) => {
                warn!(error = %e, "database lock poisoned; arbitration runs held back");
                return;
            }
        };
        recorder.store(&conn)
    };
    match stored {
        Ok(0) => {}
        Ok(stored) => {
            info!(runs = stored, "arbitration runs recorded");
            app.emit(events::ARBITRATION_RUNS_CHANGED, ()).ok();
        }
        Err(e) => warn!(error = %e, "storing arbitration runs failed; retrying on the next read"),
    }
}

/// Separates "the game fetched inventory" from "some unrelated allocation
/// moved". The blob capture loop uses the flag to decide whether a cache miss
/// is worth a full memory walk.
///
/// The in-memory probe usually reports the same sync about 20 s earlier and
/// has already walked for it, so a stamp the probe has seen leaves the flag
/// alone.
///
/// shortcut: when two syncs land inside the tail's lag, the older one arms the
/// flag again, because any stamp change counts as new so that client restarts
/// still report. Fixing it needs a restart signal that does not come from the
/// stamps.
pub(crate) fn note_inventory_sync(text: &str, blob_sync_pending: &AtomicBool) {
    let mut unstamped = false;
    let mut newest: Option<f64> = None;
    for line in text
        .lines()
        .filter(|line| log_parser::is_inventory_sync_line(line))
    {
        match memory_scanner::newest_sync_timestamp(line.as_bytes()) {
            Some(stamp) => newest = Some(newest.map_or(stamp, |best: f64| best.max(stamp))),
            None => unstamped = true,
        }
    }
    // This runs even when an unstamped line has armed the flag already, so the
    // stamped sync is recorded and the probe does not report it again.
    let reported = memory_scanner::sync_marker_is_new(newest);
    if reported || unstamped {
        blob_sync_pending.store(true, Ordering::SeqCst);
    }
}

fn is_riven_trigger(lower: &str) -> bool {
    lower.contains("omegarerollselection.swf") || lower.contains("samodeusdioramaloaded")
}

fn riven_trigger_line(text: &str) -> &str {
    text.lines()
        .find(|line| is_riven_trigger(&line.to_lowercase()))
        .unwrap_or("<unknown trigger line>")
        .trim()
}

/// True, and ends the riven session, when `lower` is the card-UI-hidden line
/// inside the 1-600 s window after the open trigger. The same line also appears
/// when leaving the Mods screen, hence the open-session requirement.
fn take_riven_hudvis_close(lower: &str, last_riven_fire: &mut Option<std::time::Instant>) -> bool {
    let active = lower.contains("diegeticartifactcards.lua: dbg: hudvis 0")
        && last_riven_fire.is_some_and(|t| (1..600).contains(&t.elapsed().as_secs()));
    if active {
        *last_riven_fire = None;
    }
    active
}

/// Detect riven reroll/unveil screen open and close from freshly-read EE.log text.
/// `last_riven_fire` is the caller's cooldown/session state, carried across calls.
/// Called from the single EE.log tailer thread in `reward_watcher.rs`.
pub(crate) fn handle_riven_events(
    app: &tauri::AppHandle,
    text: &str,
    lower: &str,
    last_riven_fire: &mut Option<std::time::Instant>,
) {
    // ── Riven reroll / unveil ─────────────────────────────────────────
    let riven_trigger = is_riven_trigger(lower);

    let cooldown_ok = last_riven_fire
        .is_none_or(|t| t.elapsed().as_secs() >= 4);

    if riven_trigger && cooldown_ok
        && app.state::<AppState>().overlays_enabled.load(Ordering::SeqCst) {
        *last_riven_fire = Some(std::time::Instant::now());
        let _ = append_to_file(&app.state::<AppState>().riven_log, &format!(
            "[STEP 1] EE.log TRIGGER\n\
             ├─ Time     : {}\n\
             └─ Line     : \"{}\"\n\n",
            chrono::Local::now().format("%H:%M:%S%.3f"),
            riven_trigger_line(text),
        ));
        let _ = app.emit(events::RIVEN_SCREEN_OPEN, ());
        let _ = app.emit(events::FF_STATUS, "🎲 Riven screen detected");
    }

    // ── Riven screen close — card UI hidden (primary) ─────────────────
    // DiegeticArtifactCards.lua: DBG: HudVis 0 fires when the mod card
    // overlay is hidden — the most direct signal the riven screen closed.
    // Guard: only fire ≥1 s after the open trigger (so open+close in the
    // same EE.log buffer don't cancel each other out).
    if take_riven_hudvis_close(lower, last_riven_fire) {
        let riven_log = app.state::<AppState>().riven_log.clone();
        let ts = chrono::Local::now().format("%H:%M:%S%.3f").to_string();
        let _ = append_to_file(&riven_log, &format!(
            "[STEP 4] CLOSE (DiegeticArtifactCards HudVis 0) — {}\n\n", ts
        ));
        let _ = app.emit(events::RIVEN_SCREEN_CLOSE, ());
    }

    // ── Riven screen close — orbiter scene reload (fallback) ──────────
    // When the player exits the riven screen, the orbiter scene reloads
    // and creates VolumetricFog render targets. Kept as a fallback in case
    // the HudVis 0 trigger is missed.
    if lower.contains("creating render target: /ee/materials/volumetricfog") {
        let riven_active = last_riven_fire.is_some_and(|t| {
            let e = t.elapsed().as_secs();
            (3..600).contains(&e)
        });
        if riven_active {
            *last_riven_fire = None;
            let riven_log = app.state::<AppState>().riven_log.clone();
            let ts = chrono::Local::now().format("%H:%M:%S%.3f").to_string();
            let _ = append_to_file(&riven_log, &format!(
                "[STEP 4] CLOSE (VolumetricFog render target = orbiter loaded) — {}\n\n", ts
            ));
            let _ = app.emit(events::RIVEN_SCREEN_CLOSE, ());
        }
    }
}

/// Detect the relic-pick screen trigger and its dismiss from freshly-read EE.log text.
/// `last_relic_pick_trigger` is the caller's cooldown state, carried across calls.
pub(crate) fn handle_relic_pick_events(
    app: &tauri::AppHandle,
    lower: &str,
    last_relic_pick_trigger: &mut Option<std::time::Instant>,
) {
    // ── Relic selection screen ───────────────────────────────────────
    // Trigger: relic grid fully loaded → OCR the era from top-left quarter.
    if lower.contains("themedprojectionmanager.lua: populateinventorygrid") {
        info!("relic-pick: PopulateInventoryGrid detected — spawning OCR thread");
        let now = std::time::Instant::now();
        let state = app.state::<AppState>();
        let relic_pick_on = state.overlays_enabled.load(Ordering::SeqCst)
            && state.relic_pick_overlay_enabled.load(Ordering::SeqCst);
        let should_trigger = relic_pick_on && last_relic_pick_trigger
            .is_none_or(|t| now.duration_since(t).as_secs() >= 5);
        if should_trigger {
            *last_relic_pick_trigger = Some(now);
            let app_clone = app.clone();
            std::thread::spawn(move || {
                // Brief delay for the screen to finish rendering before capture.
                std::thread::sleep(std::time::Duration::from_millis(400));
                let state = app_clone.state::<AppState>();
                if !state.overlays_enabled.load(Ordering::SeqCst)
                    || !state.relic_pick_overlay_enabled.load(Ordering::SeqCst) {
                    return;
                }
                let era = crate::ocr::detect_fissure_era();
                info!("relic-pick: OCR result = {:?}", era);
                if let Some(era) = era {
                    let payload = build_relic_pick_payload(&era, &app_clone);
                    let state = app_clone.state::<AppState>();
                    if !state.overlays_enabled.load(Ordering::SeqCst)
                        || !state.relic_pick_overlay_enabled.load(Ordering::SeqCst) {
                        return;
                    }
                    let relic_count = payload["relics"].as_array().map_or(0, |a| a.len());
                    info!("relic-pick: emitting relic-pick-open era={} relics={}", era, relic_count);
                    // Show the overlay window from Rust — more reliable than
                    // calling win.show() from the WebView (avoids timing races).
                    relic_pick_show(&app_clone);
                    let state = app_clone.state::<AppState>();
                    if !state.overlays_enabled.load(Ordering::SeqCst)
                        || !state.relic_pick_overlay_enabled.load(Ordering::SeqCst) {
                        relic_pick_hide(&app_clone);
                        let _ = app_clone.emit(events::RELIC_PICK_CLOSE, ());
                        return;
                    }
                    let _ = app_clone.emit(events::RELIC_PICK_OPEN, payload);
                    // Safety net: the only dismiss triggers are mapredux regaining
                    // focus or OnEntitlementServiceComplete — if neither EE.log
                    // line fires for a given mission-launch path, the overlay would
                    // otherwise stay stuck open until the next relic screen. Force
                    // it closed after 20s regardless; closing an already-closed
                    // overlay is a no-op.
                    let app_safety = app_clone.clone();
                    tauri::async_runtime::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_secs(20)).await;
                        relic_pick_hide(&app_safety);
                        let _ = app_safety.emit(events::RELIC_PICK_CLOSE, ());
                    });
                }
            });
        } else {
            info!("relic-pick: trigger suppressed by 5-second cooldown");
        }
    }
    // Dismiss: solar map regains input focus (player cancelled or mission started).
    let mapredux_dismiss = lower.contains("subscribing for /lotus/interface/mapredux.swf")
        && lower.contains("mapreduxinputfilter");
    // Candidate: entitlement service completing signals the refinement screen closed.
    let entitlement_dismiss = lower.contains("onentitlementservicecomplete false:");
    if mapredux_dismiss || entitlement_dismiss {
        let which = if entitlement_dismiss { "OnEntitlementServiceComplete" } else { "mapredux" };
        info!("relic-pick: dismiss fired ({})", which);
        relic_pick_hide(app);
        let _ = app.emit(events::RELIC_PICK_CLOSE, ());
    }
}

/// Detect an in-game trade offer dialog and its completion from EE.log text.
pub(crate) fn handle_trade_completion(
    app: &tauri::AppHandle,
    buf: &str,
    trade_buffer: &mut String,
) {
    let (completed, trade) = collect_trade_completion(buf, trade_buffer);
    if let Some(t) = trade {
        info!(
            with_player = %t.with_player,
            trade_type = %t.trade_type,
            offered_items = t.offered_items.len(),
            received_items = t.received_items.len(),
            "trade completion detected"
        );
        if let Err(error) = app.emit(events::TRADE_COMPLETED, serde_json::json!({
            "sessionId":     t.session_id,
            "withPlayer":    t.with_player,
            "tradeType":     t.trade_type,
            "offeredItems":  t.offered_items.iter().map(|(n, q)| serde_json::json!({"name": n, "qty": q})).collect::<Vec<_>>(),
            "offeredPlat":   t.offered_plat,
            "receivedItems": t.received_items.iter().map(|(n, q)| serde_json::json!({"name": n, "qty": q})).collect::<Vec<_>>(),
            "receivedPlat":  t.received_plat,
            "timestamp":     t.timestamp,
        })) {
            warn!(%error, "failed to emit trade-completed event");
        }
    } else if completed {
        warn!("trade completion detected, but confirmation dialog could not be parsed");
    }
}

/// Extract the local player name from EE.log lines containing "Logged in NAME".
/// Adds the name to shared_squad_names (for OCR filtering) and AppState.local_player_name
/// (for UI display). Safe to call with a single line or the full log contents.
pub(crate) fn parse_logged_in_name(
    text: &str,
    squad_names: &std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    app: &tauri::AppHandle,
) {
    if let Some(name) = text.lines().rev().find_map(logged_in_name) {
        publish_player_name(&name, squad_names, app);
    }
}

/// The account name on a "Sys [Info]: Logged in Sikewyrm" line.
/// The account-login line has exactly ONE token after "Logged in" and nothing more.
/// Lines like "Logged in to region server" have multiple tokens — skip them.
fn logged_in_name(line: &str) -> Option<String> {
    const MARKER: &str = "]: Logged in ";
    let pos = line.find(MARKER)?;
    let after = line[pos + MARKER.len()..].trim();
    let name: String = after.chars().take_while(|c| !c.is_whitespace()).collect();
    let remainder = after[name.len()..].trim();
    (name.len() >= 3 && remainder.is_empty()).then_some(name)
}

/// First account login in the log, read forward line by line.
// ponytail: a log with no login is read in full; cap the scan if that ever
// shows up as a slow first tail read.
fn first_logged_in_name(mut reader: impl std::io::BufRead) -> Option<String> {
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return None,
            Ok(_) => {}
        }
        // Lossy: a stray non-UTF-8 byte on one line must not hide the login on another.
        if let Some(name) = logged_in_name(&String::from_utf8_lossy(&line)) {
            return Some(name);
        }
    }
}

fn publish_player_name(
    name: &str,
    squad_names: &std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    app: &tauri::AppHandle,
) {
    if let Ok(mut g) = squad_names.lock() {
        if !g.iter().any(|n: &String| n == name) { g.push(name.to_string()); }
    }
    if let Ok(mut n) = app.state::<AppState>().local_player_name.lock() {
        *n = Some(name.to_string());
    }
    // Emit immediately so the header updates without waiting for the next scan tick.
    let _ = app.emit(events::PLAYER_NAME, name);
}

/// Seed local-player and squad names from the log written before the watcher started.
///
/// The account login can sit anywhere before the first mission (127 KB into a
/// 25 MB log has been seen), so a forward scan finds it, bounded by where it
/// sits rather than by log size. Squad members join during mission load-in, so
/// only the last 1 MB is read for them, and a later login there overrides the
/// first one.
pub(crate) fn seed_ee_log_names(
    log_path: &std::path::Path,
    squad_names: &std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    app: &tauri::AppHandle,
) {
    use std::io::{BufReader, Read, Seek, SeekFrom};

    let Ok(mut f) = std::fs::File::open(log_path) else { return };
    if let Some(name) = first_logged_in_name(BufReader::new(&f)) {
        publish_player_name(&name, squad_names, app);
    }

    let file_len = f.seek(SeekFrom::End(0)).unwrap_or(0);
    let read_from = file_len.saturating_sub(1_048_576);
    let _ = f.seek(SeekFrom::Start(read_from));
    let mut buf = Vec::with_capacity(1_048_576);
    let _ = f.read_to_end(&mut buf);
    // Skip the first, potentially partial, line when starting mid-file.
    let start = if read_from > 0 {
        buf.iter().position(|&b| b == b'\n').map_or(0, |i| i + 1)
    } else {
        0
    };
    if let Ok(text) = std::str::from_utf8(&buf[start..]) {
        collect_ee_log_names(text, squad_names, app);
    }
}

/// Update the OCR name filter from newly appended EE.log lines.
pub(crate) fn collect_ee_log_names(
    text: &str,
    squad_names: &std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    app: &tauri::AppHandle,
) {
    for line in text.lines() {
        let name = if let Some(after) = line.find("AddSquadMember: ").map(|i| &line[i + 16..]) {
            after.split(',').next().map(str::trim).filter(|name| !name.is_empty())
        } else if line.contains(" - new avatar: ") {
            line.find("]: ")
                .map(|i| &line[i + 3..])
                .and_then(|after| after.split(" - new avatar:").next())
                .map(str::trim)
                .filter(|name| name.len() >= 3 && !name.contains(' '))
        } else {
            None
        };
        if let Some(name) = name {
            if let Ok(mut names) = squad_names.lock() {
                if !names.iter().any(|existing| existing == name) {
                    names.push(name.to_string());
                }
            }
        }
        if line.contains("Logged in ") {
            parse_logged_in_name(line, squad_names, app);
        }
    }
}

/// Where a squad-size hint came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HintSource {
    RelicCount,
    Handshake,
}

/// Expected number of reward cards, with the evidence it rests on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SquadHint {
    pub(crate) size: usize,
    pub(crate) source: HintSource,
}

impl SquadHint {
    #[cfg(test)]
    pub(crate) fn handshake(size: usize) -> Self {
        Self { size, source: HintSource::Handshake }
    }

    pub(crate) fn describe(self) -> String {
        let source = match self.source {
            HintSource::RelicCount => "relic count",
            HintSource::Handshake => "VoidProjections handshake",
        };
        format!("{} players (from {})", self.size, source)
    }
}

fn is_dismiss_line(lower: &str) -> bool {
    lower.contains("relic reward screen shut down")
        || lower.contains("closevoidprojectionrewardscreen")
        || lower.contains("matchingservice::endsession")
}

/// Collect the distinct relic projection paths announced while squad loadouts download.
///
/// `round_relics` holds only the relics loaded since the last dismiss line, in
/// log order, so a chunk that spans a dismiss splits the rounds correctly.
/// `session_relics` outlives dismisses: the next round's relic loads between
/// the dismiss and the relic screen closing, and the OCR prefilter needs it.
pub(crate) fn collect_session_relics(
    text: &str,
    session_relics: &mut Vec<String>,
    round_relics: &mut Vec<String>,
) {
    for line in text.lines() {
        if is_dismiss_line(&line.to_ascii_lowercase()) {
            round_relics.clear();
        }
        if line.contains("Resource load completed")
            && line.contains("/Lotus/Types/Game/Projections/")
        {
            if let Some(paren) = line.find("(/Lotus/Types/Game/Projections/") {
                let path = line[paren + 1..].split(')').next().unwrap_or("").trim();
                if !path.is_empty() && !session_relics.iter().any(|relic| relic == path) {
                    session_relics.push(path.to_string());
                }
                if !path.is_empty() && !round_relics.iter().any(|relic| relic == path) {
                    round_relics.push(path.to_string());
                }
            }
        }
    }
}

/// Catch up `session_relics` from EE.log history at thread startup, for when
/// FrameForge is launched mid-mission — the live tailer only reads forward from
/// the file's current end, so any relic loads that already happened this mission
/// (before FrameForge attached) would otherwise never enter the OCR prefilter.
///
/// Reads the last `BACKFILL_BYTES` of EE.log and only considers text after the
/// most recent dismiss marker in that window (mirroring the live clear-on-dismiss
/// behavior), so relics from an already-closed earlier cycle aren't seeded in.
pub(crate) fn seed_session_relics(
    log_path: &std::path::Path,
    session_relics: &mut Vec<String>,
    round_relics: &mut Vec<String>,
) {
    use std::io::{Read, Seek, SeekFrom};
    const BACKFILL_BYTES: u64 = 4 * 1024 * 1024;

    let Ok(mut f) = std::fs::File::open(log_path) else { return };
    let file_len = f.seek(SeekFrom::End(0)).unwrap_or(0);
    let read_from = file_len.saturating_sub(BACKFILL_BYTES);
    if f.seek(SeekFrom::Start(read_from)).is_err() { return; }
    let mut buf = Vec::with_capacity((file_len - read_from) as usize);
    if f.read_to_end(&mut buf).is_err() { return; }
    let Ok(text) = std::str::from_utf8(&buf) else { return };

    // ASCII-only lowercasing keeps byte offsets aligned with `text` so the slice
    // below can't land mid-character (unlike `to_lowercase()`, which can change
    // byte length for some non-ASCII input such as accented player names).
    let lower = text.to_ascii_lowercase();
    let last_dismiss_pos = ["relic reward screen shut down", "closevoidprojectionrewardscreen", "matchingservice::endsession"]
        .iter()
        .filter_map(|marker| lower.rfind(marker))
        .max();
    let scan_from = last_dismiss_pos.unwrap_or(0);
    collect_session_relics(&text[scan_from..], session_relics, round_relics);
}

#[derive(Default)]
pub(crate) struct VoidProjectionState {
    in_sequence: bool,
    sequence_completed: bool,
    other_ids: std::collections::HashSet<String>,
    own_item: String,
    /// Log block for the last completed handshake, written by the caller once
    /// the session log it belongs to exists.
    squad_block: Option<String>,
}

impl VoidProjectionState {
    /// Append the pending squad block to the session log, or drop it when `log` is false.
    pub(crate) fn flush_squad_block(&mut self, session_log_path: &std::path::Path, log: bool) {
        if let Some(block) = self.squad_block.take() {
            if log {
                let _ = append_to_file(session_log_path, &block);
            }
        }
    }

    pub(crate) fn consume_sequence_completed(&mut self) -> bool {
        std::mem::take(&mut self.sequence_completed)
    }

    pub(crate) fn take_own_item(&mut self) -> Option<String> {
        if self.own_item.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut self.own_item))
        }
    }
}

/// Update the VoidProjections reward-handshake state from newly appended EE.log lines.
///
/// The handshake fires before the screen opens:
///   "VoidProjections: GetVoidProjectionReward[s]"  → sequence start
///   "[id] gets reward /Lotus/..."                  → local player's item
///   "Still waiting on response from [id]"          → one other player
///   "Client has reward info for all players now"   → sequence complete
///
/// squad_size = 1 (local) + count("Still waiting") lines.
///
/// `squad_size` is purely the squad's player count — DE's own client-side
/// EE.log never reveals whether another squad member's reward was null
/// ("Client got reward info from <id>" fires identically for a real item or
/// nothing), so there is no way to detect that case from this log and this
/// value must only be used as an upper bound on expected reward cards, never
/// a floor (see `hint_squad_size` usage in ocr/mod.rs).
pub(crate) fn collect_void_projection_state(
    text: &str,
    state: &mut VoidProjectionState,
    squad_size: &std::sync::Arc<std::sync::Mutex<Option<SquadHint>>>,
    own_item_shared: &std::sync::Arc<std::sync::Mutex<Option<String>>>,
) {
    for line in text.lines() {
        let lower = line.to_lowercase();
        if lower.contains("voidprojections: getvoidprojectionreward") {
            state.in_sequence = true;
            state.other_ids.clear();
            state.own_item.clear();
            // Reset the shared hint so an OCR loop still retrying from a previous
            // fissure doesn't carry a stale squad count into the next one.
            if let Ok(mut size) = squad_size.lock() {
                *size = None;
            }
            if let Ok(mut shared) = own_item_shared.lock() {
                *shared = None;
            }
        }
        // The server can confirm the local player's reward just after the
        // screen opens, in the same flush but after the sequence has closed,
        // so the line is read outside the sequence too.
        if lower.contains("gets reward /lotus/") {
            if let Some(index) = line.find("/Lotus/") {
                state.own_item = line[index..].trim().to_string();
                // Published as soon as it's known, not only at sequence
                // completion — the handshake usually finishes before the
                // reward screen trigger fires, but not always, and the OCR
                // loop (which reads this live, see capture_reward_items)
                // should get it the instant it's available either way.
                if let Ok(mut shared) = own_item_shared.lock() {
                    *shared = Some(state.own_item.clone());
                }
            }
        }
        if state.in_sequence {
            if lower.contains("still waiting on response from") {
                if let Some(id) = lower.split_whitespace().last() {
                    state.other_ids.insert(id.to_string());
                }
            } else if lower.contains("has reward info for all players now") {
                let squad_total = (1 + state.other_ids.len()).clamp(1, 4);
                if let Ok(mut size) = squad_size.lock() {
                    *size = Some(SquadHint { size: squad_total, source: HintSource::Handshake });
                }
                state.in_sequence = false;
                state.sequence_completed = true;
                state.squad_block = Some(
                    format!(
                        "[EE.log] VoidProjections squad\n\
                         ├─ Time : {}\n\
                         ├─ Local item : {}\n\
                         ├─ Other players (unique IDs) : {}\n\
                         └─ Squad size : {} total (upper bound on reward cards — some may be empty-handed)\n\n",
                        chrono::Local::now().format("%H:%M:%S%.3f"),
                        if state.own_item.is_empty() { "(not found)" } else { &state.own_item },
                        state.other_ids.len(),
                        squad_total,
                    ),
                );
            }
        }
    }
}

/// Apply the local player's EE.log reward before the next memory scan completes.
pub(crate) fn apply_reward_inventory_update(
    app: &tauri::AppHandle,
    store_path: String,
    session_log_path: &std::path::Path,
) {
    let inv_path = crate::worldstate::store_to_unique(&store_path);
    let state: tauri::State<AppState> = app.state();
    let (old_qty, new_qty) = {
        let mut quantities = state.current_quantities.lock().unwrap_or_else(|e| e.into_inner());
        let old = *quantities.get(&inv_path).unwrap_or(&0);
        let new = old + 1;
        quantities.insert(inv_path.clone(), new);
        (old, new)
    };
    let item_name = inv_path.split('/').next_back().unwrap_or("?").to_string();
    let timestamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&state.changes_log_path)
    {
        use std::io::Write;
        let _ = writeln!(
            file,
            "[{}] EE.log Reward | {} | {} → {} (gets reward)",
            timestamp, item_name, old_qty, new_qty
        );
    }
    let _ = app.emit(events::INVENTORY_REWARD, serde_json::json!({ "path": inv_path, "qty": new_qty }));
    let _ = append_to_file(
        session_log_path,
        &format!(
            "[REWARD] Inventory updated from EE.log\n\
             ├─ Store path : {}\n\
             ├─ Inv path   : {}\n\
             └─ Qty        : {} → {}\n\n",
            store_path, inv_path, old_qty, new_qty
        ),
    );
}

/// Handle an EE.log reward-screen dismissal and schedule the overlay cleanup.
///
/// "Relic reward screen shut down" fires when the player selects a reward (or
/// the countdown expires). "relic timer closed" is not a dismiss: it fires when
/// the screen opens, in the same flush as the trigger.
/// "CloseVoidProjectionRewardScreen" fires at the same moment as shut down, and
/// "EndSession" is the final fallback for abrupt disconnects. Host migration is
/// not a dismiss; the mission continues with a new host.
pub(crate) fn dismiss_relic_rewards(
    app: &tauri::AppHandle,
    text: &str,
    session_log_path: &std::path::Path,
    diag_dir: &std::sync::Arc<std::sync::Mutex<Option<std::path::PathBuf>>>,
    reward_screen_active: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    rewards_emitted_ms: &std::sync::Arc<std::sync::atomic::AtomicU64>,
    best_reward_payload: &std::sync::Arc<std::sync::Mutex<Option<serde_json::Value>>>,
    state: DismissState<'_>,
) -> bool {
    let DismissState {
        active_since,
        last_dismiss_at,
        session_relics,
        projection_state,
    } = state;
    let lower = text.to_lowercase();
    let is_dismiss = lower.contains("relic reward screen shut down")
        || lower.contains("closevoidprojectionrewardscreen")
        || lower.contains("matchingservice::endsession");
    if !is_dismiss {
        return false;
    }

    // Past this point the handler only tracks state and parks the overlay;
    // nothing is logged or published while the monitor is off.
    let monitor_on = app.state::<AppState>().monitor_active.load(Ordering::SeqCst);
    let log = |entry: &str| {
        if monitor_on {
            let _ = append_to_file(session_log_path, entry);
        }
    };
    let dismiss_line = text.lines()
        .find(|line| {
            let line = line.to_lowercase();
            line.contains("relic reward screen shut down")
                || line.contains("closevoidprojectionrewardscreen")
                || line.contains("matchingservice::endsession")
        })
        .unwrap_or("<unknown dismiss line>")
        .trim();
    let elapsed = active_since.map(|time| time.elapsed().as_secs_f64());
    log(
        &format!(
            "[STEP 4] DISMISS\n\
             ├─ Time     : {}\n\
             ├─ Line     : \"{}\"\n\
             └─ Open for : {}\n\n",
            chrono::Local::now().format("%H:%M:%S%.3f"),
            dismiss_line,
            elapsed.map(|seconds| format!("{seconds:.1}s")).unwrap_or_else(|| "(unknown)".to_string()),
        ),
    );
    if let Ok(mut guard) = diag_dir.lock() {
        if let Some(folder) = guard.take() {
            let _ = std::fs::copy(session_log_path, folder.join("ocr_session_log.txt"));
        }
    }
    reward_screen_active.store(false, Ordering::SeqCst);
    *active_since = None;
    *last_dismiss_at = Some(std::time::Instant::now());
    // Only clear relics on actual mission end. In survival fissures the reward
    // screen fires "shut down" after every round, but the next round's relic is
    // selected between that event and the relic selection screen closing.
    // Clearing here would leave session_relics empty for every round after the first.
    if lower.contains("matchingservice::endsession") {
        session_relics.clear();
    }
    if let Some(store_path) = projection_state.take_own_item() {
        // The bump previews the next memory scan. With the monitor off no scan
        // follows to confirm it, so the count is left alone.
        if monitor_on {
            apply_reward_inventory_update(app, store_path, session_log_path);
        }
    }

    // EE.log is sometimes buffered: the "shut down" line can arrive 1-2 s after
    // the trigger even though the in-game screen was open much longer, so the
    // overlay stays up at least this long once rewards were shown.
    const MIN_DISPLAY_MS: u64 = 5_000;
    let emitted_at = rewards_emitted_ms.load(Ordering::SeqCst);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);

    // Nothing was ever shown this session (OCR never reached complete/soft-complete)
    // but a confirmed partial match may be sitting ready — publish it now instead of
    // discarding it, so the user sees something rather than nothing. The full grace
    // period applies from this moment since the overlay hasn't been visible yet.
    let late_payload = if emitted_at == 0 && monitor_on {
        best_reward_payload.lock().ok().and_then(|mut guard| guard.take())
    } else {
        None
    };
    let delay_ms = if let Some(payload) = &late_payload {
        publish_relic_rewards(app, Some(payload));
        log("[STEP 3] OVERLAY OPENED (published on dismiss — partial result)\n\n");
        MIN_DISPLAY_MS
    } else if emitted_at > 0 {
        MIN_DISPLAY_MS.saturating_sub(now_ms.saturating_sub(emitted_at))
    } else {
        0
    };
    rewards_emitted_ms.store(0, Ordering::SeqCst);

    let dismiss_app = app.clone();
    std::thread::spawn(move || {
        if delay_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        }
        park_overlay_offscreen(&dismiss_app, "relic-overlay");
        if let Ok(mut rewards) = dismiss_app.state::<AppState>().pending_relic_rewards.lock() {
            *rewards = None;
        }
        if monitor_on {
            let _ = dismiss_app.emit(events::RELIC_REWARDS, serde_json::Value::Null);
        }
    });
    true
}

/// Dismiss a reward overlay that remained active beyond its maximum window.
pub(crate) fn auto_dismiss_relic_rewards(
    app: &tauri::AppHandle,
    session_log_path: &std::path::Path,
    diag_dir: &std::sync::Arc<std::sync::Mutex<Option<std::path::PathBuf>>>,
    reward_screen_active: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    active_since: &mut Option<std::time::Instant>,
    last_dismiss_at: &mut Option<std::time::Instant>,
    rewards_emitted_ms: &std::sync::Arc<std::sync::atomic::AtomicU64>,
) {
    let Some(since) = *active_since else { return };
    if since.elapsed().as_secs() < 20 {
        return;
    }
    close_reward_overlay(
        app,
        session_log_path,
        diag_dir,
        reward_screen_active,
        active_since,
        last_dismiss_at,
        rewards_emitted_ms,
        "AUTO-DISMISS (20s timeout)",
    );
}

/// Hide the reward overlay now and clear its state. Used by the 20 s timeout and
/// when the relic-pick grid opens (the reward screen has closed by then, even if
/// its "shut down" line hasn't reached EE.log yet). Skips the 5 s minimum display.
pub(crate) fn close_reward_overlay(
    app: &tauri::AppHandle,
    session_log_path: &std::path::Path,
    diag_dir: &std::sync::Arc<std::sync::Mutex<Option<std::path::PathBuf>>>,
    reward_screen_active: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    active_since: &mut Option<std::time::Instant>,
    last_dismiss_at: &mut Option<std::time::Instant>,
    rewards_emitted_ms: &std::sync::Arc<std::sync::atomic::AtomicU64>,
    reason: &str,
) {
    let open_for = active_since.map(|since| since.elapsed().as_secs_f64());
    let _ = append_to_file(
        session_log_path,
        &format!(
            "[STEP 4] {}\n├─ Time     : {}\n└─ Open for : {}\n\n",
            reason,
            chrono::Local::now().format("%H:%M:%S%.3f"),
            open_for.map(|seconds| format!("{seconds:.1}s")).unwrap_or_else(|| "(unknown)".to_string()),
        ),
    );
    if let Ok(mut guard) = diag_dir.lock() {
        if let Some(folder) = guard.take() {
            let _ = std::fs::copy(session_log_path, folder.join("ocr_session_log.txt"));
        }
    }
    reward_screen_active.store(false, Ordering::SeqCst);
    *active_since = None;
    *last_dismiss_at = Some(std::time::Instant::now());
    rewards_emitted_ms.store(0, Ordering::SeqCst);
    park_overlay_offscreen(app, "relic-overlay");
    if let Ok(mut rewards) = app.state::<AppState>().pending_relic_rewards.lock() {
        *rewards = None;
    }
    let _ = app.emit(events::RELIC_REWARDS, serde_json::Value::Null);
}

/// Narrow the OCR catalog to rewards from relics seen in the current session.
pub(crate) fn build_relic_reward_catalog(
    app: &tauri::AppHandle,
    session_relics: &[String],
    full_catalog: &std::sync::Arc<Vec<(String, String)>>,
) -> (std::sync::Arc<Vec<(String, String)>>, String) {
    if session_relics.is_empty() {
        return (
            std::sync::Arc::clone(full_catalog),
            "  No relics collected — using full catalog (FrameForge started mid-mission?)".to_string(),
        );
    }
    let rewards: Vec<(String, String)> = {
        let state = app.state::<AppState>();
        let reward_map = state.relic_rewards.lock().unwrap_or_else(|e| e.into_inner());
        ocr::reward_cards(
            session_relics
                .iter()
                .filter_map(|path| reward_map.get(path.as_str()))
                .flat_map(|rewards| rewards.iter().map(|reward| (reward.unique_name.clone(), reward.name.clone()))),
        )
    };
    if rewards.is_empty() {
        return (
            std::sync::Arc::clone(full_catalog),
            format!(
                "  {} relic path(s) found but none matched relic_rewards — using full catalog\n  Paths: {:?}",
                session_relics.len(), session_relics
            ),
        );
    }
    let names: Vec<&str> = rewards.iter().map(|(_, name)| name.as_str()).collect();
    let sample = &names[..names.len().min(8)];
    let log = format!(
        "  {} relic(s) → {} rewards (direct from Relics.json)\n  Relics: {:?}\n  Rewards: {:?}",
        session_relics.len(), rewards.len(), session_relics, sample
    );
    (std::sync::Arc::new(rewards), log)
}

/// Build a fallback OCR catalog when the initial cache was empty at monitor startup.
pub(crate) fn build_fallback_reward_catalog(
    app: &tauri::AppHandle,
) -> Option<std::sync::Arc<Vec<(String, String)>>> {
    let state = app.state::<AppState>();
    let items = state.wfcd_items.lock().unwrap_or_else(|e| e.into_inner());
    if items.is_empty() {
        return None;
    }
    let blueprints = state.blueprint_to_result.lock().unwrap_or_else(|e| e.into_inner());
    let excluded = [
        "Warframes", "Primary", "Secondary", "Melee", "Companion", "Sentinels", "Archwing",
        "Arch-Gun", "Arch-Melee", "Pets", "Robotic",
    ];
    let mut catalog: Vec<(String, String)> = items
        .iter()
        .filter(|item| {
            let name = item.name.to_lowercase();
            !excluded.contains(&item.category.as_str())
                && !name.ends_with("intact")
                && !name.ends_with("exceptional")
                && !name.ends_with("flawless")
                && !name.ends_with("radiant")
                && (name.contains("prime") || name.starts_with("forma"))
        })
        .map(|item| (item.unique_name.clone(), item.name.clone()))
        .collect();
    for (path, (name, _)) in blueprints.iter() {
        let lower = name.to_lowercase();
        if lower.contains("prime") || lower.starts_with("forma") {
            catalog.push((path.clone(), name.clone()));
        }
    }
    catalog.sort_by(|a, b| a.0.cmp(&b.0));
    catalog.dedup_by(|a, b| a.0 == b.0);
    (!catalog.is_empty()).then(|| std::sync::Arc::new(catalog))
}

/// The EE.log line that fired a reward trigger, handshake completion included.
pub(crate) fn reward_trigger_line(text: &str) -> &str {
    text.lines()
        .find(|line| {
            let line = line.to_lowercase();
            line.contains("voidprojections: openvoidprojectionrewardscreenrmi")
                || line.contains("voidprojections: getvoidprojectionreward")
                || line.contains("has reward info for all players now")
        })
        .unwrap_or("<unknown trigger line>")
        .trim()
}

/// Start the diagnostic files for a relic-reward OCR session.
pub(crate) fn prepare_reward_session(
    session_log_path: &std::path::Path,
    squad_names: &std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    trigger: RewardTrigger<'_>,
    auto_capture_dir: Option<&std::path::Path>,
    diag_dir: &std::sync::Arc<std::sync::Mutex<Option<std::path::PathBuf>>>,
    last_found_path: &std::path::Path,
) {
    let RewardTrigger {
        timestamp,
        trigger_line,
        prefilter_log,
        catalog_len,
    } = trigger;
    let names = squad_names.lock().map(|names| names.clone()).unwrap_or_default();
    let known_names = if names.is_empty() {
        "  (none — names not yet seen in EE.log)".to_string()
    } else {
        names.iter().map(|name| format!("  • {name}")).collect::<Vec<_>>().join("\n")
    };
    if let Err(error) = std::fs::write(
        session_log_path,
        format!(
            "══════════════════════════════════════════════\n\
             RELIC OVERLAY SESSION — {}\n\
             ══════════════════════════════════════════════\n\
             Log path  : {}\n\n\
             [KNOWN PLAYERS — OCR username filter]\n\
             {}\n\n\
             [STEP 1] EE.log TRIGGER\n\
             ├─ Time     : {}\n\
             ├─ Line     : \"{}\"\n\
             ├─ Prefilter: {}\n\
             └─ Catalog  : {} items\n\n",
            timestamp,
            session_log_path.display(),
            known_names,
            timestamp,
            trigger_line,
            prefilter_log,
            catalog_len,
        ),
    ) {
        warn!(error = %error, "session log write failed");
    }
    // With no folder set, the screenshot and log copies later in the session are skipped.
    let run_dir = auto_capture_dir.map(|dir| {
        let run_dir = dir.join(chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string());
        let _ = std::fs::create_dir_all(&run_dir);
        run_dir
    });
    if let Ok(mut guard) = diag_dir.lock() {
        *guard = run_dir;
    }
    let _ = std::fs::write(
        last_found_path,
        format!("=== {} ===\nEE.log trigger fired\n{}\n", timestamp, trigger_line),
    );
}

/// Prepare OCR hints immediately when a relic reward screen is triggered.
pub(crate) fn prepare_reward_trigger(
    app: &tauri::AppHandle,
    squad_names: &std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    squad_size: &std::sync::Arc<std::sync::Mutex<Option<SquadHint>>>,
    round_relics: &[String],
) {
    if let Ok(local_player) = app.state::<AppState>().local_player_name.lock() {
        if let Some(name) = local_player.as_ref() {
            if let Ok(mut names) = squad_names.lock() {
                if !names.iter().any(|existing| existing == name) {
                    names.push(name.clone());
                }
            }
        }
    }
    seed_relic_hint(squad_size, round_relics);
}

fn seed_relic_hint(
    squad_size: &std::sync::Arc<std::sync::Mutex<Option<SquadHint>>>,
    round_relics: &[String],
) {
    let relic_hint = round_relics.len().min(4);
    if relic_hint >= 1 {
        if let Ok(mut hint) = squad_size.lock() {
            // A handshake count is exact; an earlier relic count is only a guess.
            if hint.is_none_or(|held| held.source == HintSource::RelicCount) {
                *hint = Some(SquadHint { size: relic_hint, source: HintSource::RelicCount });
            }
        }
    }
}

/// Give the VoidProjections sequence a short window to provide an OCR card-count hint.
pub(crate) async fn wait_for_squad_hint(
    squad_size: &std::sync::Arc<std::sync::Mutex<Option<SquadHint>>>,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
    while std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        if squad_size.lock().ok().is_some_and(|hint| hint.is_some()) {
            break;
        }
    }
}

/// Capture the reward area and run OCR after reading the latest EE.log hints.
pub(crate) async fn capture_reward_items(
    app: &tauri::AppHandle,
    catalog: std::sync::Arc<Vec<(String, String)>>,
    squad_size: std::sync::Arc<std::sync::Mutex<Option<SquadHint>>>,
    squad_names: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    own_item: std::sync::Arc<std::sync::Mutex<Option<String>>>,
) -> Option<RewardOcrResult> {
    let state = app.state::<AppState>();
    let frame = std::sync::Arc::clone(&state.last_ocr_frame);
    let debug_root = state.debug_root.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (pixels, width, capture_height, game_height, capture_info) =
            crate::ocr::capture_warframe_reward_area()?;
        // Keep the source frame for diagnostics without another GPU readback.
        if let Ok(mut cached) = frame.lock() {
            *cached = Some((pixels.clone(), width, capture_height));
        }
        let hint_squad_size = squad_size.lock().ok().and_then(|hint| *hint);
        let player_names = squad_names.lock().map(|names| names.clone()).unwrap_or_default();
        let own_item = own_item.lock().ok().and_then(|g| g.clone());
        Some(ocr::extract_reward_items_twophase(OcrParams {
            pixels: &pixels,
            pix_w: width,
            pix_h: capture_height,
            game_h: game_height,
            catalog: &catalog,
            capture_info: &capture_info,
            hint_squad_size,
            player_names: &player_names,
            own_item: own_item.as_deref(),
            debug_dir: &debug_root,
        }))
    })
    .await
    .ok()
    .flatten()
}

/// Save a game-window screenshot the instant the EE.log trigger fires, before any
/// OCR capture/matching work begins. Call only after `prepare_reward_session`
/// has populated `diag_dir` with this trigger's folder.
///
/// This is the ground-truth anchor for "was the trigger seen on time": the
/// reward screen (and any on-screen match/mission timer) is already visible
/// in-game by the time EE.log writes the trigger line, so this BMP shows
/// exactly what the player saw at the moment FrameForge detected it — letting
/// a late-looking overlay be diagnosed as a late *detection* (compare this
/// screenshot's timer against when the trigger fired) vs. slow *OCR
/// processing* (compare this screenshot against the later `screenshot.bmp`
/// and the per-attempt timestamps in the session log).
pub(crate) fn schedule_trigger_moment_capture(
    diag_dir: std::sync::Arc<std::sync::Mutex<Option<std::path::PathBuf>>>,
) {
    let folder = diag_dir.lock().ok().and_then(|guard| guard.clone());
    if let Some(folder) = folder {
        tauri::async_runtime::spawn_blocking(move || {
            if let Some((pixels, width, height)) = crate::ocr::capture_warframe_pixels().ok() {
                let _ = write_bmp(&folder.join("trigger_moment.bmp"), &pixels, width, height);
            }
        });
    }
}

/// Schedule the final cleanup when the normal EE.log dismissal never arrives.
pub(crate) fn schedule_reward_safety_cleanup(
    app: tauri::AppHandle,
    session_log_path: std::path::PathBuf,
    diag_dir: std::sync::Arc<std::sync::Mutex<Option<std::path::PathBuf>>>,
) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(20)).await;
        if let Ok(mut rewards) = app.state::<AppState>().pending_relic_rewards.lock() {
            *rewards = None;
        }
        let _ = app.emit(events::RELIC_REWARDS, serde_json::Value::Null);
        park_overlay_offscreen(&app, "relic-overlay");
        let _ = append_to_file(&session_log_path, "[STEP 4] AUTO-DISMISS (20s safety fallback)\n\n");
        if let Ok(mut guard) = diag_dir.lock() {
            if let Some(folder) = guard.take() {
                let _ = std::fs::copy(&session_log_path, folder.join("ocr_session_log.txt"));
            }
        }
    });
}

/// Store the payload for a late overlay mount, then notify the frontend.
pub(crate) fn publish_relic_rewards(
    app: &tauri::AppHandle,
    payload: Option<&serde_json::Value>,
) {
    if payload.is_some_and(|payload| !payload.is_null())
        && !app.state::<AppState>().overlays_enabled.load(Ordering::SeqCst) {
        return;
    }
    if let Some(payload) = payload.filter(|payload| !payload.is_null()) {
        if let Ok(mut pending) = app.state::<AppState>().pending_relic_rewards.lock() {
            *pending = Some(payload.clone());
        }
    }
    let _ = app.emit(events::RELIC_REWARDS, payload);
}

/// Emit the best partial result after OCR timed out, hide the overlay, and
/// persist the session log to the diagnostic folder.
pub(crate) fn finalize_reward_ocr_timeout(
    app: &tauri::AppHandle,
    best_payload: Option<serde_json::Value>,
    active: &std::sync::atomic::AtomicBool,
    session_log_path: &std::path::Path,
    diag_dir: &std::sync::Arc<std::sync::Mutex<Option<std::path::PathBuf>>>,
) {
    let emit_val = if active.load(Ordering::SeqCst) {
        best_payload.unwrap_or(serde_json::Value::Null)
    } else {
        serde_json::Value::Null
    };
    publish_relic_rewards(app, Some(&emit_val));
    let _ = append_to_file(
        session_log_path,
        "[STEP 2] OCR TIMEOUT — 45 seconds elapsed, emitting best result\n\n",
    );
    park_overlay_offscreen(app, "relic-overlay");
    active.store(false, Ordering::SeqCst);
    if let Ok(mut g) = diag_dir.lock() {
        if let Some(folder) = g.take() {
            let _ = std::fs::copy(session_log_path, folder.join("ocr_session_log.txt"));
        }
    }
}

/// Log that the OCR loop was stopped by an external dismiss signal.
pub(crate) fn log_reward_ocr_stopped(session_log_path: &std::path::Path) {
    let _ = append_to_file(
        session_log_path,
        "[STEP 2] OCR STOPPED — dismiss signal received\n\n",
    );
}

// ── OCR retry-loop helpers ────────────────────────────────────────────────────

pub(crate) fn log_reward_capture_failed(
    app: &tauri::AppHandle,
    attempt: u32,
    ts: &str,
    session_log_path: &std::path::Path,
    last_path: &std::path::Path,
) -> u64 {
    let entry = format!(
        "[STEP 2] OCR ATTEMPT #{}\n\
         ├─ Time     : {}\n\
         └─ RESULT   : capture failed — Warframe window not found\n\
            Retrying in 500ms…\n\n",
        attempt, ts
    );
    let _ = append_to_file(session_log_path, &entry);
    let _ = std::fs::write(last_path, format!("=== {} ===\nCapture failed (window not found?)\n", ts));
    let _ = app.emit(events::FF_STATUS, "⚠️ Capture failed");
    500
}

pub(crate) fn log_reward_no_match(
    app: &tauri::AppHandle,
    attempt_info: RewardAttempt<'_>,
    no_match_streak: &mut u32,
    cat: &mut std::sync::Arc<Vec<(String, String)>>,
    fallback_cat: &std::sync::Arc<Vec<(String, String)>>,
    paths: RewardPaths<'_>,
) -> u64 {
    let RewardAttempt { attempt, ts, items, dbg } = attempt_info;
    let RewardPaths { session_log_path, last_path } = paths;
    *no_match_streak += 1;
    let expanded = if *no_match_streak == 3 && cat.len() < fallback_cat.len() {
        *cat = std::sync::Arc::clone(fallback_cat);
        true
    } else {
        false
    };
    let cur_cat_len = cat.len();
    let expand_note = if expanded {
        format!(" [expanded to full catalog: {}]", cur_cat_len)
    } else {
        String::new()
    };
    let entry = format!(
        "[STEP 2] OCR ATTEMPT #{}\n\
         ├─ Time     : {}\n\
         {}\n\
         └─ RESULT   : no catalog match (catalog={}){}\u{2192} retrying in 700ms\n\n",
        attempt, ts, dbg, cur_cat_len, expand_note
    );
    let _ = append_to_file(session_log_path, &entry);
    let _ = std::fs::write(
        last_path,
        format!("=== {} ===\nno match (catalog={}): {:?}\n{}\n", ts, cur_cat_len, items, dbg),
    );
    let _ = app.emit(events::FF_STATUS, "❌ No catalog match, retrying...");
    700
}

/// Call this only after a capture succeeded. `last_ocr_frame` is shared across
/// sessions and still holds the previous relic run's frame after a failed capture.
pub(crate) fn save_reward_screenshot(
    app: &tauri::AppHandle,
    diag_dir: &std::sync::Arc<std::sync::Mutex<Option<std::path::PathBuf>>>,
) {
    let frame = app.state::<AppState>().last_ocr_frame.lock()
        .ok().and_then(|g| g.clone());
    let diag_snap = diag_dir.lock().ok().and_then(|g| g.clone());
    if let (Some((px, w, h)), Some(folder)) = (frame, diag_snap) {
        let _ = write_bmp(&folder.join("screenshot.bmp"), &px, w, h);
    }
}

pub(crate) fn log_reward_best_result(
    app: &tauri::AppHandle,
    attempt_info: RewardAttempt<'_>,
    complete: bool,
    confirm_ready: bool,
    paths: RewardPaths<'_>,
) {
    let RewardAttempt { attempt, ts, items, dbg } = attempt_info;
    let RewardPaths { session_log_path, last_path } = paths;
    let label = if complete && confirm_ready { "✅" } else { "⚡" };
    let status_label = if complete && confirm_ready {
        "locked"
    } else if complete {
        "soft-complete, waiting for EE hint"
    } else {
        "waiting"
    };
    let _ = app.emit(events::FF_STATUS, format!("{} {} items ({})", label, items.len(), status_label));
    let result_label = if complete && confirm_ready {
        "LOCKED & emitting"
    } else if complete {
        "soft-complete, retrying (waiting for EE hint)"
    } else {
        "saved, retrying"
    };
    let session_entry = format!(
        "[STEP 2] OCR ATTEMPT #{}\n\
         ├─ Time     : {}\n\
         {}\n\
         └─ RESULT   : {} items found → {}\n\
         └─ Items    : {:?}\n\n",
        attempt, ts, dbg, items.len(), result_label, items,
    );
    let _ = append_to_file(session_log_path, &session_entry);
    let _ = std::fs::write(last_path, format!("=== {} ===\nItems: {:?}\n{}\n", ts, items, dbg));
}

pub(crate) fn log_reward_partial_no_improvement(
    attempt: u32,
    ts: &str,
    items: &[String],
    dbg: &str,
    session_log_path: &std::path::Path,
) {
    let _ = append_to_file(
        session_log_path,
        &format!(
            "[STEP 2] OCR ATTEMPT #{}\n\
             \u{251c}\u{2500} Time     : {}\n\
             {}\n\
             \u{2514}\u{2500} RESULT   : {} items found (no improvement over best) \u{2192} retrying in 400ms\n\n",
            attempt, ts, dbg, items.len()
        ),
    );
}

pub(crate) fn log_reward_confirm_no_improvement(
    attempt: u32,
    ts: &str,
    items: &[String],
    session_log_path: &std::path::Path,
) {
    let _ = append_to_file(
        session_log_path,
        &format!(
            "[STEP 2] OCR ATTEMPT #{} (confirm)\n\
             \u{251c}\u{2500} Time     : {}\n\
             \u{2514}\u{2500} {} items \u{2014} same as before, confirmed\n\n",
            attempt, ts, items.len()
        ),
    );
}

// ── WFM whisper parsing ──────────────────────────────────────────────────────

pub(crate) struct ParsedWfmWhisper {
    pub from: String,
    pub item: Option<String>,
    pub price: Option<u64>,
    /// Always the *local player's own* role in the trade: "buy" means the
    /// local player is the buyer (`from` is the seller), "sell" means the
    /// local player is the seller (`from` is the buyer) — regardless of
    /// which literal phrase ("I want to buy"/"I want to sell") appears in
    /// the message, and regardless of who actually sent it. See `incoming`.
    pub direction: &'static str,
    /// false for a whisper the local client sent ("IRC out:" — the message
    /// text describes the local player's own intent directly); true for one
    /// the local client received ("IRC in:" — the message text describes
    /// the *sender's* intent, which is the opposite of the local player's
    /// role, and the real sender must be read from the IRC prefix rather
    /// than the PRIVMSG target, which here is the local player).
    pub incoming: bool,
}

/// Find the IRC sender nick from a prefix of the form ":Nick!user@host"
/// appearing somewhere before "PRIVMSG " on an incoming IRC line. Standard
/// IRC wire format is ":<prefix> PRIVMSG <target> :<text>"; we scan tokens
/// right-to-left so a log-line marker that happens to start with ':' earlier
/// in the string (there are none today, but nothing guarantees that stays
/// true) can't be mistaken for the sender.
fn extract_irc_sender(before_privmsg: &str) -> Option<String> {
    before_privmsg
        .split_whitespace()
        .rev()
        .find(|tok| tok.starts_with(':') && tok.contains('!'))
        .and_then(|tok| tok[1..].find('!').map(|i| tok[1..1 + i].to_string()))
}

/// Parse a WFM trade-whisper line from EE.log, sent or received.
///
/// Outgoing real format: "... IRC out: PRIVMSG <name> :Hi! I want to buy: \"<item>\" for N platinum. (warframe.market)"
/// ("@From " never appears for outgoing whispers — PRIVMSG's target *is* the trade partner.)
///
/// Incoming format is NOT yet confirmed against a real captured EE.log line —
/// no "IRC in:" sample has been seen. This assumes Warframe mirrors standard
/// IRC wire syntax for the sender prefix: "... IRC in: :<name>!user@host PRIVMSG <local player> :Hi! I want to buy: \"<item>\" for N platinum. (warframe.market)".
/// If a real sample ever contradicts this, the WFM whisper debug log (see
/// `parse_and_emit_wfm_whisper`) is what should be used to correct it.
fn parse_wfm_whisper(raw: &str) -> ParsedWfmWhisper {
    let lower = raw.to_lowercase();
    // Default to the only shape this parser originally supported (outgoing)
    // if neither direction tag is present, so unrecognized lines don't
    // regress into being treated as incoming.
    let incoming = lower.contains("irc in:") && !lower.contains("irc out:");

    let privmsg_idx = raw.find("PRIVMSG ");
    let privmsg_target = privmsg_idx
        .map(|i| &raw[i + 8..])
        .and_then(|s| s.split(" :").next())
        .map(|s| s.trim().to_string());

    let from = if incoming {
        privmsg_idx
            .and_then(|i| extract_irc_sender(&raw[..i]))
            .unwrap_or_else(|| "Unknown".to_string())
    } else {
        privmsg_target.unwrap_or_else(|| "Unknown".to_string())
    };

    // The phrase always describes whoever SENT the whisper's own stated
    // intent. For an outgoing whisper that's the local player, so it's used
    // directly; for an incoming one it's the trade partner, so the local
    // player's actual role is the opposite.
    let (stated, item_prefix) = if raw.contains("want to sell: \"") {
        ("sell", "want to sell: \"")
    } else {
        ("buy", "want to buy: \"")
    };
    let direction: &'static str = if incoming {
        if stated == "sell" { "buy" } else { "sell" }
    } else {
        stated
    };

    let item = {
        let suffix = "\" for ";
        raw.find(item_prefix).and_then(|i| {
            let rest = &raw[i+item_prefix.len()..];
            rest.find(suffix).map(|j| sanitize_chat_item_name(&rest[..j]))
        })
    };
    let price: Option<u64> = raw.find(" for ").and_then(|i| {
        let rest = &raw[i+5..];
        rest.find(" platinum").and_then(|j| rest[..j].trim().parse().ok())
    });
    ParsedWfmWhisper { from, item, price, direction, incoming }
}

/// Path to the WFM trade-whisper debug log: every EE.log line matched as a
/// possible trade whisper (the same trigger `reward_watcher.rs` uses), with
/// the raw text and everything the parser derived from it. Added so sent-vs-
/// received misclassification reports can be diagnosed from a real session
/// instead of guesswork. Also read by `diagnostics::get_wfm_whisper_debug_log`.
pub(crate) fn wfm_whisper_debug_log_path() -> std::path::PathBuf {
    crate::paths::state_dir()
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("frameforge_wfm_whisper_debug.log")
}

pub(crate) fn parse_and_emit_wfm_whisper(
    app: &tauri::AppHandle,
    log_line: &str,
) {
    let raw = log_line;
    let parsed = parse_wfm_whisper(raw);

    if app.state::<AppState>().wfm_whisper_log_enabled.load(Ordering::SeqCst) {
        let ts = chrono::Local::now().format("%H:%M:%S%.3f");
        let debug_entry = format!(
            "[{ts}] RAW: {}\n       -> incoming={} from=\"{}\" item={:?} price={:?} direction=\"{}\"\n\n",
            raw.trim(), parsed.incoming, parsed.from, parsed.item, parsed.price, parsed.direction,
        );
        let _ = append_to_file(&wfm_whisper_debug_log_path(), &debug_entry);
    }
    debug!(
        target: "frameforge::wfm_whisper",
        incoming = parsed.incoming,
        from = %parsed.from,
        direction = %parsed.direction,
        "wfm whisper parsed"
    );

    let _ = app.emit(events::WFM_WHISPER, serde_json::json!({
        "from": parsed.from,
        "message": raw.trim(),
        "item": parsed.item,
        "price": parsed.price,
        "direction": parsed.direction,
        "incoming": parsed.incoming,
        "timestamp": chrono::Local::now().format("%H:%M:%S").to_string(),
    }));
}

#[cfg(test)]
mod wfm_whisper_tests {
    use super::*;

    /// Real EE.log line (player name redacted) captured directly from a live
    /// game session for the "trade partner shows as Unknown" report
    /// (2026-11-08). The old extraction looked for an "@From " token that
    /// never appears for outgoing whispers — the recipient is the PRIVMSG
    /// target instead — and the item prefix was missing the colon that
    /// actually precedes the opening quote, so `item` was always None.
    #[test]
    fn outgoing_whisper_extracts_recipient_item_and_price() {
        let raw = "2602.089 Net [Info]: IRC out: PRIVMSG Mojhe1 :Hi! I want to buy: \"Mecha Recharge (rank 0)\" for 20 platinum. (warframe.market)";

        let parsed = parse_wfm_whisper(raw);

        assert_eq!(parsed.from, "Mojhe1");
        assert_eq!(parsed.item, Some("Mecha Recharge (rank 0)".to_string()));
        assert_eq!(parsed.price, Some(20));
        assert_eq!(parsed.direction, "buy", "local player is buying, so `from` is the seller, not someone who 'wants' the item");
        assert!(!parsed.incoming);
    }

    /// The seller-side WFM template ("want to sell") must be recognized too,
    /// and must not be misclassified as "buy" just because the message also
    /// contains the word "buy" nowhere relevant.
    #[test]
    fn outgoing_whisper_detects_sell_direction() {
        let raw = "Net [Info]: IRC out: PRIVMSG Buyer99 :Hi! I want to sell: \"Primed Flow\" for 15 platinum. (warframe.market)";

        let parsed = parse_wfm_whisper(raw);

        assert_eq!(parsed.from, "Buyer99");
        assert_eq!(parsed.item, Some("Primed Flow".to_string()));
        assert_eq!(parsed.direction, "sell", "local player is selling, so `from` is the buyer");
    }

    /// Second real example, with a dotted player name and a multi-word item,
    /// confirming the fix generalizes beyond the first captured line.
    #[test]
    fn outgoing_whisper_handles_dotted_names_and_multiword_items() {
        let raw = "Net [Info]: IRC out: PRIVMSG Mr.FaHai :Hi! I want to buy: \"Momentous Bond (rank 0)\" for 18 platinum. (warframe.market)";

        let parsed = parse_wfm_whisper(raw);

        assert_eq!(parsed.from, "Mr.FaHai");
        assert_eq!(parsed.item, Some("Momentous Bond (rank 0)".to_string()));
        assert_eq!(parsed.price, Some(18));
    }

    /// A line with no PRIVMSG target at all should fall back to "Unknown"
    /// rather than panicking or extracting garbage.
    #[test]
    fn whisper_without_privmsg_falls_back_to_unknown() {
        let raw = "some unrelated line mentioning (warframe.market) with no PRIVMSG";

        let parsed = parse_wfm_whisper(raw);

        assert_eq!(parsed.from, "Unknown");
        assert_eq!(parsed.item, None);
    }

    /// SPECULATIVE: no real "IRC in:" EE.log line has been captured yet. This
    /// assumes Warframe mirrors standard IRC wire syntax (":nick!user@host
    /// PRIVMSG target :text") for incoming lines, same as the outgoing
    /// format assumption documented on `parse_wfm_whisper`. If the WFM
    /// whisper debug log ever captures a real incoming line that doesn't
    /// match this, update this test (and the parser) from that real sample.
    #[test]
    fn incoming_whisper_flips_direction_and_reads_real_sender() {
        let raw = "Net [Info]: IRC in: :Mojhe1!Mojhe1@entries.warframe.com PRIVMSG LocalPlayer :Hi! I want to buy: \"Mecha Recharge (rank 0)\" for 20 platinum. (warframe.market)";

        let parsed = parse_wfm_whisper(raw);

        assert_eq!(parsed.from, "Mojhe1", "the trade partner, never the local player");
        assert_eq!(parsed.item, Some("Mecha Recharge (rank 0)".to_string()));
        assert_eq!(parsed.price, Some(20));
        assert!(parsed.incoming);
        assert_eq!(parsed.direction, "sell", "the sender wants to buy, so the local player's role is selling");
    }

    /// Same speculative format, "want to sell" case — local player's role
    /// must flip to "buy".
    #[test]
    fn incoming_whisper_sell_phrase_flips_to_local_buy() {
        let raw = "Net [Info]: IRC in: :Buyer99!Buyer99@entries.warframe.com PRIVMSG LocalPlayer :Hi! I want to sell: \"Primed Flow\" for 15 platinum. (warframe.market)";

        let parsed = parse_wfm_whisper(raw);

        assert_eq!(parsed.from, "Buyer99");
        assert!(parsed.incoming);
        assert_eq!(parsed.direction, "buy", "the sender wants to sell, so the local player's role is buying");
    }

    /// If an incoming line doesn't carry a recognizable IRC sender prefix,
    /// fall back to "Unknown" — never reuse the PRIVMSG target, which for an
    /// incoming line is the local player, not the trade partner.
    #[test]
    fn incoming_whisper_without_recognizable_prefix_falls_back_to_unknown() {
        let raw = "Net [Info]: IRC in: PRIVMSG LocalPlayer :Hi! I want to buy: \"Primed Flow\" for 15 platinum. (warframe.market)";

        let parsed = parse_wfm_whisper(raw);

        assert_eq!(parsed.from, "Unknown");
        assert!(parsed.incoming);
    }
}

#[cfg(test)]
mod trade_dialog_tests {
    use super::*;

    /// Real (player-redacted) dialog text captured from EE.log for a trade where
    /// the local player sold 4 Sevagoth Prime blueprints for 33 platinum. The
    /// player name is followed by a private-use-area glyph (U+E000) with no
    /// preceding space, and item lines are prefixed with a bare '\r'.
    /// Regression coverage for the "trades not detected" report (2026-09-28):
    /// the backend-modularization refactor (eaaaa42) accidentally turned the
    /// single-stage `received_raw` extraction into a two-stage one that
    /// re-searched the already-stripped substring for "the following:" — a
    /// string that, by construction, could never be found there again, so
    /// every trade's received side (items and/or platinum) silently vanished.
    #[test]
    fn trade_sale_for_platinum_extracts_received_plat_and_offered_items() {
        let raw = "1037.335 Script [Info]: Dialog.lua: Dialog::CreateOkCancel(description=Are you sure you want to accept this trade? You are offering:\n\rSevagoth Prime Chassis Blueprint\n\rSevagoth Prime Neuroptics Blueprint\n\rSevagoth Prime Systems Blueprint\n\rSevagoth Prime Blueprint\r\n\r\nand will receive from Winter.Mine\u{E000} the following:\n\rPlatinum x 33, title= leftItem=/Menu/Confirm_Item_Ok, rightItem=/Menu/Confirm_Item_Cancel)\n";

        let parsed = parse_trade_dialog(raw).expect("dialog should parse");
        assert_eq!(parsed.with_player, "Winter.Mine", "trailing PUA glyph should be stripped from the player name");
        assert_eq!(parsed.trade_type, "sale");
        assert_eq!(parsed.received_plat, 33, "platinum received must survive the received_raw extraction");
        assert_eq!(parsed.offered_plat, 0);
        assert!(parsed.received_items.is_empty());
        assert_eq!(
            parsed.offered_items,
            vec![
                ("Sevagoth Prime Chassis Blueprint".to_string(), 1),
                ("Sevagoth Prime Neuroptics Blueprint".to_string(), 1),
                ("Sevagoth Prime Systems Blueprint".to_string(), 1),
                ("Sevagoth Prime Blueprint".to_string(), 1),
            ]
        );
    }

    /// A purchase (offering platinum, receiving an item) must also keep its
    /// received side — this was silently empty under the same bug, which meant
    /// `useOverlays.ts`'s `tradeType === "purchase"` branch had nothing to log.
    #[test]
    fn trade_purchase_extracts_received_items() {
        let raw = "Dialog::CreateOkCancel(description=Are you sure you want to accept this trade? You are offering:\r\nPlatinum x 20\r\n\r\nand will receive from Buyer123 the following:\r\nAyatan Anasa Sculpture, title= leftItem=/Menu/Confirm_Item_Ok, rightItem=/Menu/Confirm_Item_Cancel)";

        let parsed = parse_trade_dialog(raw).expect("dialog should parse");
        assert_eq!(parsed.trade_type, "purchase");
        assert_eq!(parsed.offered_plat, 20);
        assert_eq!(parsed.received_items, vec![("Ayatan Anasa Sculpture".to_string(), 1)]);
    }

    #[test]
    fn trade_completion_reassembles_split_log_reads() {
        let chunks = [
            "unrelated log text\nDialog::CreateOkCan",
            "cel(description=Are you sure? You are off",
            "ering:\r\nSaryn Prime Chassis Blueprint\r\n\r\nand will receive from Buyer123 the follow",
            "ing:\r\nPlatinum x 15, title= leftItem=/Menu/Confirm_Item_Ok)\nThe trade was succ",
            "essful\n",
        ];
        let mut trade_buffer = String::new();
        let mut result = None;

        for chunk in chunks {
            let (_, parsed) = collect_trade_completion(chunk, &mut trade_buffer);
            if parsed.is_some() {
                result = parsed;
            }
        }

        let parsed = result.expect("split dialog and completion should be reconstructed");
        assert_eq!(parsed.with_player, "Buyer123");
        assert_eq!(parsed.trade_type, "sale");
        assert_eq!(parsed.received_plat, 15);
        assert_eq!(parsed.offered_items, vec![("Saryn Prime Chassis Blueprint".to_string(), 1)]);
        assert!(trade_buffer.is_empty());
    }
}

#[cfg(test)]
mod login_scan_tests {
    use super::first_logged_in_name;
    use std::io::{BufReader, Cursor};

    const LOGIN: &str = "12.345 Sys [Info]: Logged in Sikewyrm\n";

    /// A log with `head` bytes before the login line and `tail` bytes after
    /// it, the shape of an app restart partway through a long session.
    fn log_with_login_at(head: usize, tail: usize) -> String {
        let filler = "12.345 Net [Info]: Logged in to region server\n";
        let mut log = filler.repeat(head / filler.len() + 1);
        log.push_str(LOGIN);
        log.push_str(&filler.repeat(tail / filler.len() + 1));
        log
    }

    /// Login 64 KB in with more than 1 MB after it: seen in the wild as
    /// "Logged in" at byte 127115 of a 25 MB log.
    #[test]
    fn a_login_deep_in_a_large_log_is_found() {
        let log = log_with_login_at(64 * 1024, 1024 * 1024);
        let name = first_logged_in_name(BufReader::new(Cursor::new(log)));
        assert_eq!(name.as_deref(), Some("Sikewyrm"));
    }

    #[test]
    fn a_log_without_a_login_reads_to_the_end_and_yields_nothing() {
        let log = "12.345 Net [Info]: Logged in to region server\n".repeat(2000);
        assert_eq!(first_logged_in_name(BufReader::new(Cursor::new(log))), None);
    }

    /// The scan cost is bounded by where the login sits, so a 25 MB log with
    /// the login in the first few hundred KB must not be read to the end.
    #[test]
    fn the_scan_stops_at_the_first_login() {
        let log = log_with_login_at(100 * 1024, 4 * 1024 * 1024);
        let login_end = log.find(LOGIN).expect("login line was appended") + LOGIN.len();
        let mut cursor = Cursor::new(log);
        const READ_AHEAD: usize = 8 * 1024;
        let name = first_logged_in_name(BufReader::with_capacity(READ_AHEAD, &mut cursor));
        assert_eq!(name.as_deref(), Some("Sikewyrm"));
        assert!(
            cursor.position() as usize <= login_end + READ_AHEAD,
            "read {} bytes past the login line",
            cursor.position() as usize - login_end
        );
    }

    #[test]
    fn a_line_with_invalid_utf8_does_not_end_the_scan() {
        let mut log = b"12.345 Sys [Info]: \xff\xfe garbage\n".to_vec();
        log.extend_from_slice(LOGIN.as_bytes());
        let name = first_logged_in_name(BufReader::new(Cursor::new(log)));
        assert_eq!(name.as_deref(), Some("Sikewyrm"));
    }
}

#[cfg(test)]
mod void_projection_tests {
    use super::{
        collect_session_relics, collect_void_projection_state, prepare_reward_session,
        reward_trigger_line, riven_trigger_line, seed_relic_hint, HintSource, RewardTrigger,
        SquadHint, VoidProjectionState,
    };
    use std::sync::{Arc, Mutex};

    const SEQUENCE: &str = "\
100.000 Script [Info]: VoidProjections: GetVoidProjectionRewards\n\
100.100 Script [Info]: 1a2b gets reward /Lotus/StoreItems/Types/Recipes/Weapons/WeaponParts/BratonPrimeBarrel\n\
100.200 Script [Info]: Still waiting on response from 3c4d\n\
100.300 Script [Info]: Still waiting on response from 5e6f\n\
100.400 Script [Info]: Still waiting on response from 3c4d\n\
100.500 Script [Info]: Client has reward info for all players now\n";

    fn relic_loads(paths: &[&str]) -> String {
        paths
            .iter()
            .map(|path| format!("1.0 Sys [Info]: Resource load completed ({path})\n"))
            .collect()
    }

    const DISMISS: &str = "2.0 Script [Info]: ProjectionRewardChoice.lua: Relic reward screen shut down\n";

    #[test]
    fn each_round_seeds_the_hint_from_its_own_relics() {
        let (mut session, mut round) = (Vec::new(), Vec::new());
        let hint = Arc::new(Mutex::new(None));
        let round_one = ["A", "B", "C"].map(|name| format!("/Lotus/Types/Game/Projections/{name}"));
        collect_session_relics(&relic_loads(&round_one.each_ref().map(String::as_str)), &mut session, &mut round);
        collect_session_relics(DISMISS, &mut session, &mut round);
        // Same paths again: the second round loads the squad's relics afresh.
        collect_session_relics(&relic_loads(&round_one.each_ref().map(String::as_str)), &mut session, &mut round);

        seed_relic_hint(&hint, &round);

        assert_eq!(
            *hint.lock().expect("test holds the only lock"),
            Some(SquadHint { size: 3, source: HintSource::RelicCount }),
        );
        assert_eq!(session.len(), 3);
    }

    #[test]
    fn a_relic_loaded_after_the_dismiss_counts_toward_the_next_round() {
        let (mut session, mut round) = (Vec::new(), Vec::new());
        let text = format!(
            "{}{DISMISS}{}",
            relic_loads(&["/Lotus/Types/Game/Projections/A", "/Lotus/Types/Game/Projections/B"]),
            relic_loads(&["/Lotus/Types/Game/Projections/C"]),
        );

        collect_session_relics(&text, &mut session, &mut round);

        assert_eq!(round, ["/Lotus/Types/Game/Projections/C"]);
        assert_eq!(session.len(), 3, "the prefilter keeps every relic of the mission");
    }

    #[test]
    fn a_handshake_hint_is_not_replaced_by_a_relic_count() {
        let hint = Arc::new(Mutex::new(Some(SquadHint::handshake(2))));
        seed_relic_hint(&hint, &["a".into(), "b".into(), "c".into()]);
        assert_eq!(*hint.lock().expect("test holds the only lock"), Some(SquadHint::handshake(2)));
    }

    #[test]
    fn the_hint_names_its_source() {
        let relic = SquadHint { size: 3, source: HintSource::RelicCount }.describe();
        let handshake = SquadHint::handshake(3).describe();
        assert_eq!(relic, "3 players (from relic count)");
        assert_eq!(handshake, "3 players (from VoidProjections handshake)");
    }

    #[test]
    fn a_completed_sequence_sets_the_squad_size_and_fires_once() {
        let dir = tempfile::tempdir().expect("system temp dir is writable");
        let session_log = dir.path().join("session.txt");
        let squad_size = Arc::new(Mutex::new(Some(SquadHint { size: 4, source: HintSource::RelicCount })));
        let own_item = Arc::new(Mutex::new(None));
        let mut state = VoidProjectionState::default();

        collect_void_projection_state(SEQUENCE, &mut state, &squad_size, &own_item);

        assert_eq!(*squad_size.lock().expect("test holds the only lock"), Some(SquadHint::handshake(3)));
        assert_eq!(
            own_item.lock().expect("test holds the only lock").as_deref(),
            Some("/Lotus/StoreItems/Types/Recipes/Weapons/WeaponParts/BratonPrimeBarrel"),
        );
        assert!(state.consume_sequence_completed());
        assert!(!state.consume_sequence_completed());
        assert_eq!(
            state.take_own_item().as_deref(),
            Some("/Lotus/StoreItems/Types/Recipes/Weapons/WeaponParts/BratonPrimeBarrel"),
        );
    }

    #[test]
    fn the_squad_block_follows_the_step_1_header_when_it_shares_the_triggers_chunk() {
        let dir = tempfile::tempdir().expect("system temp dir is writable");
        let session_log = dir.path().join("session.txt");
        let squad_size = Arc::new(Mutex::new(None));
        let own_item = Arc::new(Mutex::new(None));
        let mut state = VoidProjectionState::default();

        collect_void_projection_state(SEQUENCE, &mut state, &squad_size, &own_item);
        prepare_reward_session(
            &session_log,
            &Arc::new(Mutex::new(Vec::new())),
            RewardTrigger {
                timestamp: "12:00:00.000",
                trigger_line: reward_trigger_line(SEQUENCE),
                prefilter_log: "",
                catalog_len: 0,
            },
            None,
            &Arc::new(Mutex::new(None)),
            &dir.path().join("last.txt"),
        );
        state.flush_squad_block(&session_log, true);

        let log = std::fs::read_to_string(&session_log).expect("session log was written");
        let step1 = log.find("[STEP 1]").expect("header present");
        let squad = log.find("[EE.log] VoidProjections squad").expect("squad block survives");
        assert!(step1 < squad);
        assert!(log[squad..].contains("├─ Time : "));
    }

    #[test]
    fn a_squad_block_is_dropped_when_the_monitor_is_off() {
        let dir = tempfile::tempdir().expect("system temp dir is writable");
        let session_log = dir.path().join("session.txt");
        let mut state = VoidProjectionState::default();
        let squad_size = Arc::new(Mutex::new(None));
        let own_item = Arc::new(Mutex::new(None));

        collect_void_projection_state(SEQUENCE, &mut state, &squad_size, &own_item);
        state.flush_squad_block(&session_log, false);

        assert!(!session_log.exists());
    }

    #[test]
    fn the_handshake_closing_line_is_a_trigger_line() {
        let chunk = "100.500 Script [Info]: Client has reward info for all players now\n";
        assert_eq!(reward_trigger_line(chunk), chunk.trim());
        assert_eq!(reward_trigger_line("nothing here\n"), "<unknown trigger line>");
    }

    #[test]
    fn the_riven_trigger_line_is_found_in_a_chunk() {
        let chunk = "1.0 Sys: x\n2.0 UI: OmegaRerollSelection.swf loaded\n";
        assert_eq!(riven_trigger_line(chunk), "2.0 UI: OmegaRerollSelection.swf loaded");
    }
}

#[cfg(test)]
mod riven_close_tests {
    use super::take_riven_hudvis_close;
    use std::time::{Duration, Instant};

    const LINE: &str = "diegeticartifactcards.lua: dbg: hudvis 0";

    #[test]
    fn closes_an_open_session_and_clears_it() {
        let mut fire = Some(Instant::now() - Duration::from_secs(2));
        assert!(take_riven_hudvis_close(LINE, &mut fire));
        assert!(fire.is_none());
    }

    #[test]
    fn does_nothing_without_an_open_session() {
        let mut fire = None;
        assert!(!take_riven_hudvis_close(LINE, &mut fire));
    }
}
