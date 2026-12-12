use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::Ordering;
use tauri::{Emitter, State};

use crate::app_state::AppState;
use crate::mastery_rules::earned_rank;
use crate::inventory_state::{load_inventory_state_cache, persist_inventory_state_cache, CachedItem};
use crate::{memory_scanner, memory_scanner_linux};

const DISABLED: &str = "Warframe API is disabled in Settings";

fn truncate(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Reads the session accountId, nonce and steamId the game holds after login.
/// No password is ever handled.
#[tauri::command]
pub(crate) async fn scan_warframe_credentials(state: State<'_, AppState>) -> Result<(String, String, String), String> {
    if !state.companion_api_enabled.load(Ordering::SeqCst) {
        return Err(DISABLED.to_string());
    }
    tauri::async_runtime::spawn_blocking(memory_scanner_linux::scan_warframe_credentials_process)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn scan_warframe_api_urls() -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(memory_scanner_linux::scan_api_url_strings)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn fetch_warframe_inventory(
    account_id: String,
    nonce: String,
    steam_id: String,
    state: State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    if !state.companion_api_enabled.load(Ordering::SeqCst) {
        return Err(DISABLED.to_string());
    }
    let log_dir = state.api_log_enabled.load(Ordering::SeqCst).then(|| state.api_log_dir.clone());
    tauri::async_runtime::spawn_blocking(move || fetch_inventory_sync(&account_id, &nonce, &steam_id, log_dir))
        .await
        .map_err(|e| e.to_string())?
}

fn fetch_inventory_sync(
    account_id: &str,
    nonce: &str,
    steam_id: &str,
    log_dir: Option<std::path::PathBuf>,
) -> Result<serde_json::Value, String> {
    // An account inventory runs to several megabytes, past ureq's 10 MB
    // default for `read_to_string` on large accounts.
    const MAX_BODY: u64 = 64 * 1024 * 1024;
    let endpoints = [
        "https://api.warframe.com/api/inventory.php",
        "https://api.warframe.com/api/profile.php",
    ];
    let mut body = format!("accountId={account_id}&nonce={nonce}&ct=STM");
    if !steam_id.is_empty() {
        body.push_str(&format!("&steamId={steam_id}"));
    }
    body.push_str("&SteamOnly=1");

    let mut last_err = String::new();
    for url in endpoints {
        let result = ureq::post(url)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("User-Agent", "Mozilla/5.0")
            .header("Accept", "application/json")
            .config()
            .http_status_as_error(false)
            .timeout_global(Some(std::time::Duration::from_secs(60)))
            .build()
            .send(&body);
        let mut resp = match result {
            Ok(resp) => resp,
            Err(e) => { last_err = format!("Request to {url} failed: {e}"); continue; }
        };
        let status = resp.status();
        let text = resp.body_mut().with_config().limit(MAX_BODY).read_to_string().unwrap_or_default();
        if let Some(dir) = &log_dir {
            let endpoint = url.rsplit('/').next().unwrap_or("response");
            let ts = chrono::Utc::now().format("%Y-%m-%dT%H-%M-%S");
            let _ = std::fs::write(dir.join(format!("{ts}_{endpoint}.json")), &text);
        }
        if status == 200 {
            return serde_json::from_str(&text)
                .map_err(|e| format!("Parse failed: {e} — body: {}", truncate(&text, 200)));
        }
        last_err = format!("HTTP {status} from {url}: {}", truncate(&text, 100));
    }
    Err(last_err)
}

/// Turns per-item affinity into ranks and raises them in the inventory cache
/// and the Mastery tab's progress record; a higher rank always wins. Returns
/// the ranks so the frontend applies the same numbers.
#[tauri::command]
pub(crate) fn save_mastery_data(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    xp: HashMap<String, i64>,
) -> Result<HashMap<String, u32>, String> {
    let data: HashMap<String, u32> = xp.into_iter()
        .map(|(path, xp)| { let rank = earned_rank(xp, &path, None); (path, rank) })
        .collect();
    if data.is_empty() { return Ok(data); }
    let now = chrono::Utc::now().timestamp();
    let changed = state.mastery_progress.lock().unwrap_or_else(|e| e.into_inner()).apply_api_ranks(&data, now);
    if changed {
        let _ = app.emit(crate::events::MASTERY_UPDATE, ());
    }
    persist_inventory_state_cache(&state.inventory_state_cache_path, |cache| {
        for (k, v) in &data {
            let entry = cache.items.entry(k.clone()).or_insert_with(|| CachedItem {
                unique_name: k.clone(), ..Default::default()
            });
            if *v > entry.mastery_rank { entry.mastery_rank = *v; }
        }
    })?;
    Ok(data)
}

#[derive(serde::Serialize, serde::Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ApiModCopy {
    pub(crate) unique_name: String,
    pub(crate) rank: u32,
    pub(crate) count: i64,
}

/// Returns all owned riven mods (veiled and revealed) from the persisted inventory cache.
/// Runs in a blocking thread so the large inventory JSON deserialization doesn't stall the UI.
#[tauri::command]
pub(crate) async fn get_rivens(state: State<'_, AppState>) -> Result<Vec<memory_scanner::BlobRivenEntry>, String> {
    let path = state.inventory_state_cache_path.clone();
    tauri::async_runtime::spawn_blocking(move || {
        load_inventory_state_cache(&path).rivens
    })
    .await
    .map_err(|e| e.to_string())
}

/// Writes API quantities, mod copies and subsumed warframes into the inventory
/// cache, only for items the scanner has not reported. The scanner rebuilds
/// the cache from scratch on every pass, so a stale `amount == 0` on disk
/// cannot be told from a real zero; the live scanner maps can.
#[tauri::command]
pub(crate) fn save_api_inventory(
    state: State<'_, AppState>,
    api_quantities: HashMap<String, i64>,
    api_mod_copies: Vec<ApiModCopy>,
    consumed_suits: Vec<String>,
) -> Result<(), String> {
    persist_inventory_state_cache(&state.inventory_state_cache_path, |cache| {
        {
            let scanned = state.current_quantities.lock().unwrap_or_else(|e| e.into_inner());
            for (k, qty) in &api_quantities {
                if scanned.contains_key(k) { continue; }
                let entry = cache.items.entry(k.clone()).or_insert_with(|| CachedItem {
                    unique_name: k.clone(), ..Default::default()
                });
                entry.amount = *qty;
            }
        }
        {
            let scanned_mods = state.current_mods.lock().unwrap_or_else(|e| e.into_inner());
            let mut by_mod: HashMap<&str, HashMap<String, i64>> = HashMap::new();
            for mc in &api_mod_copies {
                if scanned_mods.contains_key(&mc.unique_name) { continue; }
                *by_mod.entry(&mc.unique_name).or_default().entry(mc.rank.to_string()).or_insert(0) += mc.count;
            }
            for (name, ranks) in by_mod {
                let entry = cache.items.entry(name.to_string()).or_insert_with(|| CachedItem {
                    unique_name: name.to_string(), ..Default::default()
                });
                if entry.mod_ranks.is_none() {
                    entry.amount = ranks.values().sum();
                    entry.mod_ranks = Some(ranks);
                }
            }
        }
        for suit in &consumed_suits {
            cache.items.entry(suit.clone()).or_insert_with(|| CachedItem {
                unique_name: suit.clone(), ..Default::default()
            }).subsumed = true;
        }
    })
}

/// Same gap-fill as `save_api_inventory`, for riven detail. Rivens the scanner
/// has not confirmed are re-derived from each payload, so repeated polls do not
/// pile up duplicates.
#[tauri::command]
pub(crate) fn save_api_rivens(
    state: State<'_, AppState>,
    rivens: Vec<memory_scanner::BlobRivenEntry>,
) -> Result<(), String> {
    persist_inventory_state_cache(&state.inventory_state_cache_path, |cache| {
        let scanned_mods = state.current_mods.lock().unwrap_or_else(|e| e.into_inner());
        cache.rivens.retain(|r| scanned_mods.contains_key(&r.item_type));
        for riven in rivens {
            if scanned_mods.contains_key(&riven.item_type) { continue; }
            cache.rivens.push(riven);
        }
    })
}

#[derive(serde::Deserialize)]
pub(crate) struct ApiChange {
    pub item_name: String,
    pub old_qty: i64,
    pub new_qty: i64,
}

#[tauri::command]
pub(crate) fn log_api_changes(state: State<'_, AppState>, changes: Vec<ApiChange>) -> Result<(), String> {
    let mut f = std::fs::OpenOptions::new()
        .create(true).append(true)
        .open(&state.changes_log_path)
        .map_err(|e| e.to_string())?;
    let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    for c in &changes {
        let _ = writeln!(f, "[{}] Warframe API  | {} | {} → {}", ts, c.item_name, c.old_qty, c.new_qty);
    }
    Ok(())
}
