use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use tauri::{Emitter, State};

use crate::app_state::AppState;
use crate::mastery_rules::earned_rank;
use crate::cache::atomic_write;
use crate::inventory_state::load_inventory_state_cache;
use crate::{memory_scanner, memory_scanner_linux};

fn require_enabled(state: &AppState) -> Result<(), String> {
    if state.companion_api_enabled.load(Ordering::SeqCst) { Ok(()) }
    else { Err("Warframe API is disabled in Settings".to_string()) }
}

fn truncate(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Reads the session the game holds after login; no password is ever handled.
#[tauri::command]
pub(crate) async fn scan_warframe_credentials(state: State<'_, AppState>) -> Result<(String, String, String), String> {
    require_enabled(&state)?;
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
    require_enabled(&state)?;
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

/// Raises mastery ranks from API affinity in the Mastery tab's record; a
/// higher rank always wins. Returns the ranks so the UI shows the same numbers.
#[tauri::command]
pub(crate) fn save_mastery_data(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    xp: HashMap<String, i64>,
) -> HashMap<String, u32> {
    let ranks: HashMap<String, u32> = xp.into_iter()
        .map(|(path, xp)| { let rank = earned_rank(xp, &path, None); (path, rank) })
        .collect();
    let now = chrono::Utc::now().timestamp();
    if state.mastery_progress.lock().unwrap_or_else(|e| e.into_inner()).apply_api_ranks(&ranks, now) {
        let _ = app.emit(crate::events::MASTERY_UPDATE, ());
    }
    ranks
}

#[derive(serde::Serialize, serde::Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ApiModCopy {
    pub(crate) unique_name: String,
    pub(crate) rank: u32,
    pub(crate) count: i64,
}

/// The last Warframe API poll. Kept out of the inventory cache because that
/// file seeds the scanner's own state at startup, where API values would pass
/// for scanned ones.
#[derive(serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ApiInventory {
    quantities: HashMap<String, i64>,
    mod_copies: Vec<ApiModCopy>,
    consumed_suits: Vec<String>,
    rivens: Vec<memory_scanner::BlobRivenEntry>,
}

pub(crate) fn api_inventory_path(state: &AppState) -> PathBuf {
    state.inventory_state_cache_path.with_file_name("api_inventory.json")
}

fn load_api_inventory(path: &Path) -> ApiInventory {
    std::fs::read(path).ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

#[tauri::command]
pub(crate) async fn get_api_inventory(state: State<'_, AppState>) -> Result<ApiInventory, String> {
    let path = api_inventory_path(&state);
    tauri::async_runtime::spawn_blocking(move || load_api_inventory(&path))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn save_api_inventory(state: State<'_, AppState>, inventory: ApiInventory) -> Result<(), String> {
    require_enabled(&state)?;
    let json = serde_json::to_vec(&inventory).map_err(|e| e.to_string())?;
    atomic_write(&api_inventory_path(&state), &json).map_err(|e| e.to_string())
}

/// Owned rivens from the last scan. The scanner reads every riven from one
/// blob, so the API list stands in only when the scanner has none.
#[tauri::command]
pub(crate) async fn get_rivens(state: State<'_, AppState>) -> Result<Vec<memory_scanner::BlobRivenEntry>, String> {
    let path = state.inventory_state_cache_path.clone();
    let api_path = state.companion_api_enabled.load(Ordering::SeqCst).then(|| api_inventory_path(&state));
    tauri::async_runtime::spawn_blocking(move || {
        let scanned = load_inventory_state_cache(&path).rivens;
        match api_path {
            Some(api_path) if scanned.is_empty() => load_api_inventory(&api_path).rivens,
            _ => scanned,
        }
    })
    .await
    .map_err(|e| e.to_string())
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
