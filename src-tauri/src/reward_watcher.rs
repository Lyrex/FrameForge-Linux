use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tauri::{Emitter, Manager};
use tracing::{error, info, warn};

use crate::app_state::AppState;
use crate::monitor::{append_to_file, now_hms};
use crate::wfcd::RelicReward;
use crate::{db, events, log_parser, log_watcher};

/// Shared state for the reward watcher thread.
pub(crate) struct RewardWatcherDeps {
    pub app: tauri::AppHandle,
    pub flag: Arc<AtomicBool>,
    pub auto_capture_dir: std::path::PathBuf,
}

/// Spawn the single EE.log tailer thread, started once at app startup and running
/// for the app's lifetime. Every handler runs whether or not the memory scanner is
/// on, except the relic-reward OCR trigger, which fires only while `flag`
/// (`monitor_active`) is set.
pub(crate) fn spawn_reward_watcher_thread(deps: RewardWatcherDeps) {
    let RewardWatcherDeps { app, flag, auto_capture_dir } = deps;

    let (session_log_path, last_found_path, blob_sync_pending) = {
        let state = app.state::<AppState>();
        (
            state.overlay_log.clone(),
            state.roots.state.join("frameforge_last_reward.txt"),
            state.blob_sync_pending.clone(),
        )
    };

    let ee_log_path = log_parser::watched_log_path();

    // The gate only makes blob capture faster; with no log to tail the monitor
    // still escalates on its own interval. A missing gate therefore changes no
    // behaviour, so it is reported once at startup.
    info!(
        target: "frameforge::blob_capture",
        gate = if ee_log_path.is_some() { "armed" } else { "disarmed (no EE.log)" },
        "inventory-sync marker gate"
    );
    let Some(log_path) = ee_log_path else { return };
    if !log_path.is_file() {
        warn!(path = %log_path.display(), "EE.log not found; log-driven features stay idle until it appears");
    }

    // Shared flag: true while the reward screen is active according to EE.log
    let reward_screen_active = Arc::new(AtomicBool::new(false));

    // Unix-ms timestamp of the last relic-rewards emit with real items. Zero = never.
    // Written by the OCR task when it locks and emits; read by the dismiss handler to
    // enforce a minimum overlay display time so fast EE.log flushes don't hide the
    // overlay before the user has time to read it.
    let rewards_emitted_ms: Arc<std::sync::atomic::AtomicU64> =
        Arc::new(std::sync::atomic::AtomicU64::new(0));

    // Mirror of the OCR loop's best-confirmed-so-far payload. If the reward screen
    // closes before OCR reaches "complete", dismiss_relic_rewards uses this to show
    // whatever was already confirmed instead of discarding it. Reset at the start
    // of each new trigger; consumed (and cleared) by dismiss_relic_rewards.
    let best_reward_payload: Arc<Mutex<Option<serde_json::Value>>> = Arc::new(Mutex::new(None));

    // Shared squad size: updated by EE.log watcher when VoidProjections sequence
    // completes, read by OCR loop for each attempt. This lets late-arriving squad
    // data (VoidProjections often arrives 1-2 s after the screen opens) inform
    // subsequent OCR retries so the card count is always correct.
    let shared_squad_size: Arc<Mutex<Option<log_watcher::SquadHint>>> = Arc::new(Mutex::new(None));

    // Squad member names collected from EE.log "AddSquadMember:" lines.
    // Passed to OCR so it can reject any text that fuzzy-matches a player name.
    let shared_squad_names: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    // The local player's own reward path from EE.log's "gets reward /Lotus/..."
    // line — a 100%-certain, non-OCR source for whichever reward card is the
    // local player's. Updated by the EE.log watcher as soon as the handshake
    // names it, read by the OCR loop each attempt (same pattern as squad_size).
    let shared_own_item: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    std::thread::spawn(move || {
        log_watcher::seed_ee_log_names(&log_path, &shared_squad_names, &app);

        // Arbitration runs finished while FrameForge was closed are still in
        // the log, so the recorder gets the file from the top before the tail
        // below starts. It keeps its parser afterwards, which is also what
        // lets a run already under way at startup end correctly.
        //
        // Every other handler skips this first read: replaying an old log
        // would fire reward overlays and trade prompts for missions the
        // player finished hours ago.
        let mut arbitration_runs = db::ArbitrationRecorder::default();
        let mut tail = log_parser::LogTail::from_start(log_path.clone());
        let mut backfill_tail = String::new();
        if let Some(backfill) = tail.read() {
            if let Some(end) = backfill.text.rfind('\n') {
                backfill_tail = backfill.text[end + 1..].to_string();
            }
            log_watcher::record_arbitration_runs(&app, &mut arbitration_runs, backfill.text, false);
        }
        // Trailing partial-line buffer: a marker split across two reads by a
        // mid-write wake-up (e.g. a relic resource-load or dismiss line
        // half-flushed) must never be tested half-formed by the
        // `.contains()`/`.lines()` detectors below — a split "Resource load
        // completed" line silently drops that relic from session_relics.
        // Capped so a stalled or pathologically long line can't grow forever.
        //
        // Seeded with the backfill's unfinished last line so the first live
        // read completes it instead of starting mid-line.
        let mut line_carry = backfill_tail;
        const MAX_LINE_CARRY_BYTES: usize = 64 * 1024;

        let mut active_since: Option<std::time::Instant> = None;
        // Cooldown: don't fire riven-screen-open again within 4 seconds of the last fire.
        let mut last_riven_fire: Option<std::time::Instant> = None;
        // Cooldown: prevent spawning multiple relic-pick OCR threads if the trigger fires rapidly.
        let mut last_relic_pick_trigger: Option<std::time::Instant> = None;
        // Rolling raw log text used to reconstruct multi-read trade dialogs.
        let mut trade_buffer = String::new();

        // ── VoidProjections reward sequence state ─────────────────────────
        // The game logs squad reward info BEFORE the screen trigger fires.
        // We accumulate it across poll iterations so it's ready when OCR starts.
        let mut vp_state = log_watcher::VoidProjectionState::default();
        // Cooldown: after any dismiss, block new triggers for 5 s to filter
        // stale EE.log lines that can arrive shortly after a dismiss.
        let mut last_dismiss_at: Option<std::time::Instant> = None;
        // ── Relic prefilter ───────────────────────────────────────────────────
        // Projection paths collected from "Resource load completed" EE.log lines
        // while squad loadouts download. Used at trigger time to narrow the OCR
        // candidate list from ~700 items to the ~6-24 rewards of the active relics.
        let mut session_relics: Vec<String> = Vec::new();
        // Relics loaded since the last dismiss: seeds the squad-size hint.
        let mut round_relics: Vec<String> = Vec::new();
        // Catch up relics already loaded this mission before this thread
        // started (e.g. FrameForge launched mid-mission) — otherwise the
        // live tailer below, which only reads past the backfill, would
        // never see those earlier "Resource load completed" lines.
        log_watcher::seed_session_relics(&log_path, &mut session_relics, &mut round_relics);
        // One diagnostics folder per trigger→dismiss cycle.
        // Created at trigger, BMP written after overlay confirmed, session log at dismiss.
        let diag_arc: Arc<Mutex<Option<std::path::PathBuf>>> = Arc::new(Mutex::new(None));

        // ponytail: polling; switch to inotify if wake-up latency matters.
        loop {
            std::thread::sleep(std::time::Duration::from_millis(50));
            let Some(chunk) = tail.read() else { continue };
            if chunk.restarted {
                // A new launch's log. No run or reward handshake survives it,
                // the relics were downloaded for missions already played, and
                // a half line held over from the old file would otherwise be
                // glued onto the new file's boot-time header.
                // Queued writes that failed are history and survive the reset.
                arbitration_runs.restart();
                trade_buffer.clear();
                vp_state = log_watcher::VoidProjectionState::default();
                session_relics.clear();
                round_relics.clear();
                last_dismiss_at = None;
                line_carry.clear();
            }
            let restarted = chunk.restarted;
            let raw = chunk.text;
            line_carry.push_str(&raw);
            if line_carry.len() > MAX_LINE_CARRY_BYTES {
                let mut cut = line_carry.len() - MAX_LINE_CARRY_BYTES;
                while cut < line_carry.len() && !line_carry.is_char_boundary(cut) { cut += 1; }
                line_carry.drain(..cut);
            }
            // Hand the handlers below only complete lines; a line still being
            // written by the game waits in line_carry for the next read.
            let buf: String = match line_carry.rfind('\n') {
                Some(split_at) => line_carry.drain(..=split_at).collect(),
                None => String::new(),
            };

            // A panic in one handler must not end the thread and with it every
            // log-driven feature. The tail has already moved past this chunk,
            // so the chunk that panicked is lost.
            let handled = catch_unwind(AssertUnwindSafe(|| {
                // A replaced log arrives whole and may hold runs finished long
                // before this read; those are backfill too.
                //
                // ponytail: a stall of this thread while the game keeps writing
                // the same file also hands over old runs, and they count as live.
                // Nothing in practice stalls it for the length of a mission; gate
                // on the run's own wall clock if that changes.
                //
                // The recorder keeps its own partial line, so it takes the raw
                // chunk and skips the completed lines below.
                log_watcher::record_arbitration_runs(&app, &mut arbitration_runs, raw, !restarted);

                if buf.is_empty() { return; }
                log_watcher::note_inventory_sync(&buf, &blob_sync_pending);

                let lower = buf.to_lowercase();

                log_watcher::collect_void_projection_state(
                    &buf,
                    &mut vp_state,
                    &shared_squad_size,
                    &shared_own_item,
                );

                // Relics are announced before the reward screen opens, narrowing OCR candidates.
                log_watcher::collect_session_relics(&buf, &mut session_relics, &mut round_relics);

                // AddSquadMember, avatar changes and local login all feed the OCR filter.
                log_watcher::collect_ee_log_names(&buf, &shared_squad_names, &app);

                // ── WFM trade whisper detection ──────────────────────────────────
                if lower.contains("(warframe.market)") {
                    log_watcher::parse_and_emit_wfm_whisper(&app, &buf);
                }

                log_watcher::handle_riven_events(&app, &buf, &lower, &mut last_riven_fire);
                log_watcher::handle_relic_pick_events(&app, &lower, &mut last_relic_pick_trigger);
                log_watcher::handle_trade_completion(&app, &buf, &mut trade_buffer);

                // Unveil: riven challenge completion
                if lower.contains("modreveal") || (lower.contains("riven") && lower.contains("unveiled")) {
                    let _ = app.emit(events::RIVEN_UNVEILED, ());
                }

                // Trigger: "VoidProjections: OpenVoidProjectionRewardScreenRMI" fires when
                // the reward screen actually opens on screen. A prior version of this code
                // waited for "GetVoidProjectionReward[s]" instead (the server delivering the
                // reward choices), believing the open event fired before cards were visible —
                // but field EE.log captures show the open event consistently precedes "Get"
                // by ~5s, and OCR attempts right after "Get" immediately see populated card
                // text, meaning those 5 seconds of real display time were being missed. Kept
                // "Get"/sequence-completed too since they're free (same line family) and
                // harmless as a fallback if "Open" is ever missing from a read batch.
                // Matching the singular prefix catches both "Reward" and "Rewards" variants.
                //
                // The completed sequence is consumed on every chunk, so one that
                // finished while the monitor was off cannot fire once it is on.
                let sequence_completed = vp_state.consume_sequence_completed();
                let has_trigger = lower.contains("voidprojections: openvoidprojectionrewardscreenrmi")
                    || lower.contains("voidprojections: getvoidprojectionreward")
                    || sequence_completed;

                let has_dismiss = log_watcher::dismiss_relic_rewards(
                    &app,
                    &buf,
                    &session_log_path,
                    &diag_arc,
                    &reward_screen_active,
                    &rewards_emitted_ms,
                    &best_reward_payload,
                    log_watcher::DismissState {
                        active_since: &mut active_since,
                        last_dismiss_at: &mut last_dismiss_at,
                        session_relics: &mut session_relics,
                        projection_state: &mut vp_state,
                    },
                );

                // The relic-pick grid only opens after the reward screen has closed.
                // Hide the reward overlay now rather than waiting for the "shut down" line.
                if active_since.is_some()
                    && lower.contains("themedprojectionmanager.lua: populateinventorygrid")
                {
                    log_watcher::close_reward_overlay(
                        &app,
                        &session_log_path,
                        &diag_arc,
                        &reward_screen_active,
                        &mut active_since,
                        &mut last_dismiss_at,
                        &rewards_emitted_ms,
                        "PICK SCREEN OPENED (reward screen closed)",
                    );
                }

                // Requiem relics (Kuva Lich / Sister reward flow, path prefix
                // "T5VoidProjection") are never void-fissure rewards — the reward
                // catalog has no entries for them, so OCR would only ever mismatch.
                // Never show the overlay for a session that saw one.
                let has_requiem_relic = session_relics
                    .iter()
                    .any(|path| path.contains("T5VoidProjection"));

                // active_since.is_none() guards against duplicate triggers: multiple
                // matching lines (e.g. "OpenVoidProjectionRewardScreenRMI", then
                // "GetVoidProjectionReward" a few seconds later, then the completed
                // sequence) can arrive in consecutive reads while the
                // same reward screen is still open. A second OCR task would emit
                // different card positions and make the overlay stutter.
                let trigger_allowed = !has_dismiss
                    && active_since.is_none()
                    && last_dismiss_at.is_none_or(|t| t.elapsed().as_secs() >= 5)
                    && flag.load(Ordering::SeqCst)
                    && !has_requiem_relic;
                if has_trigger && trigger_allowed {
                    reward_screen_active.store(true, Ordering::SeqCst);
                    active_since = Some(std::time::Instant::now());

                    log_watcher::prepare_reward_trigger(
                        &app,
                        &shared_squad_names,
                        &shared_squad_size,
                        &round_relics,
                    );

                    let trigger_line = log_watcher::reward_trigger_line(&buf).to_string();

                    let ts0 = now_hms();

                    // Read at trigger time so a catalogue refresh since startup is used.
                    let full_catalog = {
                        let state = app.state::<AppState>();
                        let relic_rewards = state.relic_rewards.lock().unwrap_or_else(|e| e.into_inner());
                        Arc::new(full_reward_catalog(&relic_rewards))
                    };
                    let (filtered_cat, prefilter_log) = log_watcher::build_relic_reward_catalog(
                        &app,
                        &session_relics,
                        &full_catalog,
                    );
                    log_watcher::prepare_reward_session(
                        &session_log_path,
                        &shared_squad_names,
                        log_watcher::RewardTrigger {
                            timestamp: &ts0,
                            trigger_line: &trigger_line,
                            prefilter_log: &prefilter_log,
                            catalog_len: filtered_cat.len(),
                        },
                        app.state::<AppState>().auto_capture_enabled.load(Ordering::SeqCst)
                            .then_some(auto_capture_dir.as_path()),
                        &diag_arc,
                        &last_found_path,
                    );
                    // Fired immediately, before OCR starts — the ground-truth
                    // anchor for whether the trigger itself was seen on time.
                    log_watcher::schedule_trigger_moment_capture(Arc::clone(&diag_arc));
                    // Fired immediately, before OCR starts — the ground-truth
                    // anchor for whether the trigger itself was seen on time.

                    if app.state::<AppState>().overlays_enabled.load(Ordering::SeqCst) {
                        let _ = app.emit(events::FF_STATUS, "🔍 Relic reward screen detected");
                        // Tell App.tsx to pre-create the overlay window NOW, before OCR finishes.
                        // Window creation takes 1-2 s; pre-creating shaves that off the visible delay.
                        let _ = app.emit(events::RELIC_TRIGGER, ());
                    }

                    spawn_reward_ocr(RewardOcrTask {
                        app: app.clone(),
                        cat: filtered_cat,
                        fallback_cat: full_catalog,
                        lpath: last_found_path.clone(),
                        slog: session_log_path.clone(),
                        active: reward_screen_active.clone(),
                        emitted_ms: rewards_emitted_ms.clone(),
                        squad_arc: Arc::clone(&shared_squad_size),
                        names_arc: Arc::clone(&shared_squad_names),
                        diag_arc: Arc::clone(&diag_arc),
                        own_item_arc: Arc::clone(&shared_own_item),
                        shared_best: Arc::clone(&best_reward_payload),
                    });
                }

                // After the trigger so the block lands under the new session's header.
                vp_state.flush_squad_block(&session_log_path, flag.load(Ordering::SeqCst));

                log_watcher::auto_dismiss_relic_rewards(
                    &app,
                    &session_log_path,
                    &diag_arc,
                    &reward_screen_active,
                    &mut active_since,
                    &mut last_dismiss_at,
                    &rewards_emitted_ms,
                );
            }));
            if handled.is_err() {
                error!("EE.log chunk handler panicked; the chunk was skipped");
            }
        }
    });
}

struct RewardOcrTask {
    app: tauri::AppHandle,
    cat: Arc<Vec<(String, String)>>,
    /// Full catalog, used after 3 no-match attempts on the relic prefilter.
    fallback_cat: Arc<Vec<(String, String)>>,
    lpath: std::path::PathBuf,
    slog: std::path::PathBuf,
    active: Arc<AtomicBool>,
    emitted_ms: Arc<std::sync::atomic::AtomicU64>,
    squad_arc: Arc<Mutex<Option<log_watcher::SquadHint>>>,
    names_arc: Arc<Mutex<Vec<String>>>,
    diag_arc: Arc<Mutex<Option<std::path::PathBuf>>>,
    own_item_arc: Arc<Mutex<Option<String>>>,
    /// Best confirmed payload so far, shown by the dismiss handler if the
    /// screen closes before this task locks a result.
    shared_best: Arc<Mutex<Option<serde_json::Value>>>,
}

fn spawn_reward_ocr(task: RewardOcrTask) {
    let RewardOcrTask {
        app, cat, fallback_cat, lpath, slog, active, emitted_ms, squad_arc, names_arc, diag_arc,
        own_item_arc, shared_best,
    } = task;
    tauri::async_runtime::spawn(async move {
        // With overlays off the only consumer left is the auto-capture screenshot.
        let wanted = {
            let state = app.state::<AppState>();
            state.overlays_enabled.load(Ordering::SeqCst)
                || state.auto_capture_enabled.load(Ordering::SeqCst)
        };
        if !wanted {
            return;
        }
        let deadline = std::time::Instant::now()
            + std::time::Duration::from_secs(45);
        if let Ok(mut g) = shared_best.lock() { *g = None; }
        log_watcher::wait_for_squad_hint(&squad_arc).await;

        // Allow the catalog to be rebuilt inside the loop — it may be empty
        // when the trigger fired before WFCD data finished loading.
        let mut cat = cat;
        let mut no_match_streak = 0u32;
        let mut attempt = 0u32;
        let mut screenshot_saved = false;
        let mut best_item_count = 0usize;
        let mut best_payload: Option<serde_json::Value> = None; // locked when complete
        let mut best_low_confidence = false;
        // When no EE squad hint is available, the first "complete" result may
        // undercount cards (e.g. dark text hides a 2-line item name).
        // soft_complete_at tracks the first attempt that returned complete-without-hint
        // so we do one extra retry before locking.
        let mut soft_complete_at: Option<usize> = None;
        // Item count at the time soft_complete_at was set.
        // If the follow-up attempt finds no more items, emit best_payload even if
        // a newly-arrived EE hint raised estimated_cards above the count we saw.
        // (Warframe can show fewer unique cards than squad size when players share
        // the same relic reward — one player lacking reactant is another example.)
        let mut soft_complete_count: usize = 0;
        // If the same confirmed item set comes back on consecutive attempts,
        // trust it instead of waiting out the full low-confidence/hint-wants-more
        // retry window — a repeated read is itself evidence the answer is right,
        // and this is what lets a stale EE.log squad hint (e.g. a player left
        // mid-session) stop blocking on a card that will never be found.
        let mut prev_confirmed: Option<Vec<String>> = None;
        let mut stable_streak: u32 = 0;
        const STABLE_ACCEPT: u32 = 2;
        // Attempt where the confirmed set first became stable while still short
        // of the expected card count. `complete` only turns true once every
        // expected card is confirmed, so a card that never clears the confirm
        // threshold would otherwise keep the loop spinning until dismiss or the
        // 45 s timeout: after a few extra retries the stable partial is shown.
        let mut incomplete_stable_at: Option<usize> = None;
        const INCOMPLETE_STABLE_GRACE: usize = 4;
        // Healthy reads confirm an item by the first to third attempt. Six attempts
        // also outlast the switch to the full catalog after three no-match reads.
        const READ_FAILED_AFTER: u32 = 6;
        loop {
            attempt += 1;
            // Rebuild catalog if WFCD hadn't loaded when this OCR session started.
            // Runs only while cat is empty — once populated it stays populated.
            if cat.is_empty() {
                if let Some(fallback) = log_watcher::build_fallback_reward_catalog(&app) {
                    cat = fallback;
                }
            }
            let _ = app.emit(events::FF_STATUS, "📷 OCR scanning...");
            let result = log_watcher::capture_reward_items(
                &app,
                Arc::clone(&cat),
                Arc::clone(&squad_arc),
                Arc::clone(&names_arc),
                Arc::clone(&own_item_arc),
            ).await;
            if result.is_some() && !screenshot_saved {
                log_watcher::save_reward_screenshot(&app, &diag_arc);
                screenshot_saved = true;
            }
            // Re-read hint for confirm_ready logic below (same mutex, post-capture value).
            let hint_squad = squad_arc.lock().ok().and_then(|g| *g).map(|hint| hint.size);

            let ts = now_hms();
            let sleep_ms = match &result {
                // ✅ 1+ items found (solo=1, duo=2, trio=3, full squad=4)
                Some((complete, low_confidence, ref items, ref positions, ref dbg)) if !items.is_empty() => {
                    no_match_streak = 0;
                    let payload = Some(reward_payload(items, positions, &cat));

                    // Determine whether this complete result should be locked now.
                    // If we have an EE squad hint the count is authoritative.
                    // If we don't, wait 3 retries (≈1.2 s) before confirming —
                    // the VoidProjections EE.log sequence typically arrives 1–2 s
                    // after the trigger, and we need it before we can validate the
                    // card count. Waiting 3 extra attempts gives it time to arrive.
                    // "?:"-prefixed entries are unmatched OCR fragments, not real
                    // catalog hits — count only the confirmed matches.
                    let confirmed_items: Vec<String> = items.iter()
                        .filter(|s| !s.starts_with("?:")).cloned().collect();
                    let n_confirmed = confirmed_items.len();
                    if !confirmed_items.is_empty() && prev_confirmed.as_ref() == Some(&confirmed_items) {
                        stable_streak += 1;
                    } else {
                        stable_streak = if confirmed_items.is_empty() { 0 } else { 1 };
                        prev_confirmed = Some(confirmed_items);
                    }
                    let is_stable = stable_streak >= STABLE_ACCEPT;

                    let soft_retries_done = soft_complete_at
                        .is_some_and(|sa| (attempt as usize).saturating_sub(sa) >= 3);
                    // If the EE hint just arrived saying the squad is LARGER than
                    // what we matched, suppress confirmation and keep retrying.
                    // The next pass will use word_card_count = hint_squad, split
                    // the columns correctly, and find the missing card.
                    // A repeated identical read (is_stable) short-circuits both the
                    // hint and the low-confidence waits, including a hint gone stale
                    // because a squad member left after it was computed.
                    let hint_wants_more = hint_squad
                        .is_some_and(|h| h > n_confirmed);
                    let confirm_ready = (!hint_wants_more || is_stable)
                        && (hint_squad.is_some() || soft_retries_done)
                        && (!*low_confidence || soft_retries_done || is_stable);

                    // Save best result; only emit to overlay when confirmed (LOCK).
                    // Partial updates are intentionally suppressed — emitting
                    // partial data while the user is still hovering cards causes
                    // the overlay to flicker with wrong items between attempts.
                    // A confident read of as many cards replaces a low-confidence
                    // one, or the retries the gate above waits for could never
                    // change what gets shown.
                    let is_new_best = n_confirmed > best_item_count
                        || (n_confirmed == best_item_count && best_low_confidence && !*low_confidence);
                    if is_new_best {
                        best_item_count = n_confirmed;
                        best_payload = payload.clone();
                        best_low_confidence = *low_confidence;
                        if let Ok(mut g) = shared_best.lock() { *g = payload.clone(); }
                        log_watcher::log_reward_best_result(
                            &app,
                            log_watcher::RewardAttempt {
                                attempt, ts: &ts, items, dbg,
                            },
                            *complete, confirm_ready,
                            log_watcher::RewardPaths {
                                session_log_path: &slog,
                                last_path: &lpath,
                            },
                        );
                    } else if !*complete || !confirm_ready {
                        // Logged so a read that matched nothing new (e.g. the
                        // "Retrieving rewards..." transition) leaves no gap in the session log.
                        log_watcher::log_reward_partial_no_improvement(
                            attempt, &ts, items, dbg, &slog,
                        );
                    }

                    if !*complete {
                        if !is_stable {
                            incomplete_stable_at = None;
                        } else if incomplete_stable_at.is_none() {
                            incomplete_stable_at = Some(attempt as usize);
                        }
                    }

                    // Stop retrying and emit ONLY when all expected cards found AND confirmed.
                    if *complete {
                        if confirm_ready {
                            // Hard cutoff: if dismiss arrived while OCR was running, drop the result.
                            if !active.load(Ordering::SeqCst) { break; }
                            if !is_new_best {
                                log_watcher::log_reward_confirm_no_improvement(
                                    attempt, &ts, items, &slog,
                                );
                            }
                            let _ = append_to_file(&slog, "[STEP 3] OVERLAY OPENED\n\n");
                            // Always emit the BEST result captured so far, not the
                            // current attempt — later attempts may have worse OCR
                            // quality (player-name pollution, brightness change).
                            let emit_val = if best_payload.is_some() { &best_payload } else { &payload };
                            log_watcher::publish_relic_rewards(&app, emit_val.as_ref());
                            store_now_ms(&emitted_ms);
                            if let Ok(mut g) = shared_best.lock() { *g = None; }
                            log_watcher::schedule_reward_safety_cleanup(
                                app.clone(),
                                slog.clone(),
                                Arc::clone(&diag_arc),
                            );
                            break;
                        } else if soft_complete_at.is_none() {
                            // Only the first soft-complete attempt is recorded.
                            // Overwriting it later would reset the retry counter every loop.
                            soft_complete_at = Some(attempt as usize);
                            soft_complete_count = best_item_count;
                        }
                    } else if soft_complete_at.is_some() && n_confirmed <= soft_complete_count {
                        // Soft-complete confirmation retry found no more items.
                        // A late EE hint may have raised estimated_cards above what
                        // the screen actually shows (e.g. squad=4 but only 3 unique
                        // cards because one player lacked reactant or shared a reward).
                        // Emit best_payload now rather than retrying until timeout.
                        if !active.load(Ordering::SeqCst) { break; }
                        let emit_val = best_payload.clone().unwrap_or(serde_json::Value::Null);
                        log_watcher::publish_relic_rewards(&app, Some(&emit_val));
                        store_now_ms(&emitted_ms);
                        if let Ok(mut g) = shared_best.lock() { *g = None; }
                        let _ = append_to_file(&slog,
                            "[STEP 3] OVERLAY OPENED (soft-complete confirmed — no improvement)\n\n");
                        log_watcher::schedule_reward_safety_cleanup(
                            app.clone(),
                            slog.clone(),
                            Arc::clone(&diag_arc),
                        );
                        break;
                    } else if incomplete_stable_at
                        .is_some_and(|sa| (attempt as usize).saturating_sub(sa) >= INCOMPLETE_STABLE_GRACE)
                    {
                        // Same confirmed subset for several attempts, still short of
                        // the expected count: the missing card is not matchable or not
                        // read at all (Paris Prime Lower Limb topped out at 0.61 across
                        // 29 identical reads), so show what we have.
                        if !active.load(Ordering::SeqCst) { break; }
                        let emit_val = best_payload.clone()
                            .or_else(|| payload.clone())
                            .unwrap_or(serde_json::Value::Null);
                        log_watcher::publish_relic_rewards(&app, Some(&emit_val));
                        store_now_ms(&emitted_ms);
                        if let Ok(mut g) = shared_best.lock() { *g = None; }
                        let _ = append_to_file(&slog,
                            "[STEP 3] OVERLAY OPENED (stable partial — gave up waiting for remaining card)\n\n");
                        log_watcher::schedule_reward_safety_cleanup(
                            app.clone(),
                            slog.clone(),
                            Arc::clone(&diag_arc),
                        );
                        break;
                    }
                    // Partial result (or soft-complete pending confirmation) — retry
                    400u64
                }
                // ❌ Text found but no catalog match
                Some((_, _, ref items, _, ref dbg)) => {
                    log_watcher::log_reward_no_match(
                        &app,
                        log_watcher::RewardAttempt {
                            attempt, ts: &ts, items, dbg,
                        },
                        &mut no_match_streak, &mut cat, &fallback_cat,
                        log_watcher::RewardPaths {
                            session_log_path: &slog,
                            last_path: &lpath,
                        },
                    )
                }
                // ⚠️ Warframe window not found
                None => {
                    log_watcher::log_reward_capture_failed(&app, attempt, &ts, &slog, &lpath)
                }
            };

            if attempt == READ_FAILED_AFTER && best_payload.is_none() && active.load(Ordering::SeqCst) {
                log_watcher::publish_relic_read_failed(&app);
            }

            if std::time::Instant::now() >= deadline {
                log_watcher::finalize_reward_ocr_timeout(
                    &app,
                    best_payload,
                    &active,
                    &slog,
                    &diag_arc,
                );
                break;
            }
            if !active.load(Ordering::SeqCst) {
                log_watcher::log_reward_ocr_stopped(&slog);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(sleep_ms)).await;
        }
    });
}

fn store_now_ms(cell: &std::sync::atomic::AtomicU64) {
    cell.store(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0),
        Ordering::SeqCst,
    );
}

fn reward_payload(cards: &[String], positions: &[f32], catalog: &[(String, String)]) -> serde_json::Value {
    let (items, counts): (Vec<&str>, Vec<u32>) = cards.iter()
        .map(|card| match catalog.iter().find(|(_, text)| text == card) {
            Some((unique, text)) => (unique.as_str(), crate::ocr::split_count(text).0),
            None => (card.as_str(), 1),
        })
        .unzip();
    serde_json::json!({ "items": items, "counts": counts, "positions": positions })
}

fn full_reward_catalog(
    relic_rewards: &HashMap<String, Vec<RelicReward>>,
) -> Vec<(String, String)> {
    crate::ocr::reward_cards(
        relic_rewards.values().flatten().map(|r| (r.unique_name.clone(), r.name.clone())),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORMA: &str = "/Lotus/Types/Recipes/Components/FormaBlueprint";

    fn reward(unique_name: &str, name: &str) -> RelicReward {
        RelicReward { unique_name: unique_name.into(), name: name.into(), rarity: String::new(), image_name: None, chance: None }
    }

    #[test]
    fn both_forma_cards_stay_in_the_catalogue() {
        let tables: HashMap<String, Vec<RelicReward>> = [
            ("lith".to_string(), vec![reward(FORMA, "Forma Blueprint"), reward("/Lotus/Lex", "Lex Prime Barrel")]),
            ("meso".to_string(), vec![reward(FORMA, "2X Forma Blueprint"), reward("", "2X Forma Blueprint")]),
        ].into();
        let mut catalog = full_reward_catalog(&tables);
        catalog.sort();
        assert_eq!(catalog, vec![
            ("/Lotus/Lex".to_string(), "Lex Prime Barrel".to_string()),
            (FORMA.to_string(), "2 X Forma Blueprint".to_string()),
            (FORMA.to_string(), "Forma Blueprint".to_string()),
        ]);
    }

    #[test]
    fn the_payload_names_each_card_by_unique_name_and_count() {
        let catalog = crate::ocr::reward_cards([
            (FORMA, "Forma Blueprint"), (FORMA, "2X Forma Blueprint"), ("/Lotus/Lex", "Lex Prime Barrel"),
        ].map(|(u, n)| (u.to_string(), n.to_string())));
        let items = ["2 X Forma Blueprint", "Forma Blueprint", "Lex Prime Barrel", "?:Lex Pr"].map(String::from);
        assert_eq!(
            reward_payload(&items, &[0.25, 0.5, 0.75, 1.0], &catalog),
            serde_json::json!({
                "items": [FORMA, FORMA, "/Lotus/Lex", "?:Lex Pr"],
                "counts": [2, 1, 1, 1],
                "positions": [0.25, 0.5, 0.75, 1.0],
            })
        );
    }

    #[test]
    fn the_reward_catalogue_lists_each_reward_once() {
        const BARREL: &str = "/Lotus/Types/Recipes/Weapons/WeaponParts/BratonPrimeBarrel";
        let table = vec![reward(BARREL, "Braton Prime Barrel"), reward("", "2X Forma Blueprint")];
        let tables: HashMap<String, Vec<RelicReward>> = [
            ("/Lotus/Types/Game/Projections/T1VoidProjectionVanguardPrimeABronze".to_string(), table.clone()),
            ("/Lotus/Types/Game/Projections/T1VoidProjectionVanguardPrimeAPlatinum".to_string(), table),
        ].into();
        assert_eq!(full_reward_catalog(&tables), [
            (String::new(), "2 X Forma Blueprint".to_string()),
            (BARREL.to_string(), "Braton Prime Barrel".to_string()),
        ]);
    }
}
