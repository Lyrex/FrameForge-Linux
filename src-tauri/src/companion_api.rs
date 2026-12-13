use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use tauri::{Emitter, State};
use tracing::{info, warn};

use crate::app_state::AppState;
use crate::mastery_rules::earned_rank;
use crate::cache::atomic_write;
use crate::inventory_state::load_inventory_state_cache;
use crate::{memory_scanner, memory_scanner_linux};

fn require_enabled(state: &AppState) -> Result<(), String> {
    if state.companion_api_enabled.load(Ordering::SeqCst) { Ok(()) }
    else {
        warn!("Warframe API command refused: the setting is off in the backend");
        Err("Warframe API is disabled in Settings".to_string())
    }
}

fn truncate(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// The game keeps this session in memory after login, so the app never handles a password.
#[tauri::command]
pub(crate) async fn scan_warframe_credentials(state: State<'_, AppState>) -> Result<(String, String, String), String> {
    require_enabled(&state)?;
    tauri::async_runtime::spawn_blocking(memory_scanner_linux::scan_warframe_credentials_process)
        .await
        .map_err(|e| e.to_string())?
        .inspect_err(|error| warn!(%error, "API session scan failed"))
}

#[tauri::command]
pub(crate) async fn scan_warframe_api_urls(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    require_enabled(&state)?;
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
        .inspect_err(|error| warn!(%error, "API inventory fetch failed"))
}

fn fetch_inventory_sync(
    account_id: &str,
    nonce: &str,
    steam_id: &str,
    log_dir: Option<std::path::PathBuf>,
) -> Result<serde_json::Value, String> {
    // ureq's `read_to_string` refuses bodies over 10 MB by default, and a large
    // account's inventory can come close to that.
    const MAX_BODY: u64 = 64 * 1024 * 1024;
    const URL: &str = "https://api.warframe.com/api/inventory.php";
    let mut body = format!("accountId={account_id}&nonce={nonce}&ct=STM");
    if !steam_id.is_empty() {
        body.push_str(&format!("&steamId={steam_id}"));
    }
    body.push_str("&SteamOnly=1");

    let mut resp = crate::cache::http().post(URL)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("User-Agent", "Mozilla/5.0")
        .header("Accept", "application/json")
        .config()
        .http_status_as_error(false)
        .timeout_global(Some(std::time::Duration::from_secs(60)))
        .build()
        .send(&body)
        .map_err(|e| format!("Request to {URL} failed: {e}"))?;
    let status = resp.status();
    let text = resp.body_mut().with_config().limit(MAX_BODY).read_to_string().unwrap_or_default();
    if let Some(dir) = &log_dir {
        let ts = chrono::Utc::now().format("%Y-%m-%dT%H-%M-%S");
        let _ = std::fs::write(dir.join(format!("{ts}_inventory.php.json")), &text);
    }
    info!(%status, bytes = text.len(), has_steam_id = !steam_id.is_empty(), "API inventory response");
    if status != 200 {
        return Err(format!("HTTP {status} from {URL}: {}", truncate(&text, 100)));
    }
    parse_inventory_body(&text)
}

/// Every account owns at least one warframe, so a body without `Suits` is an
/// error object or a different endpoint's answer. Treating it as an inventory
/// would wipe the saved one.
fn parse_inventory_body(text: &str) -> Result<serde_json::Value, String> {
    let json: serde_json::Value = serde_json::from_str(text)
        .map_err(|e| format!("Parse failed: {e} — body: {}", truncate(text, 200)))?;
    if !json.get("Suits").is_some_and(serde_json::Value::is_array) {
        return Err(format!("Response is not an inventory: {}", truncate(text, 200)));
    }
    Ok(json)
}

/// Returns the ranks so the UI shows the same numbers the Mastery tab stores.
#[tauri::command]
pub(crate) fn save_mastery_data(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    xp: HashMap<String, i64>,
) -> HashMap<String, u32> {
    // Without the catalogue cap a Kuva or Tenet weapon stops at rank 30.
    let caps: HashMap<String, u32> = state.wfcd_items.lock().unwrap_or_else(|e| e.into_inner()).iter()
        .filter_map(|i| crate::mastery_rules::known_cap(state.corrections.get(&i.unique_name), i.max_level_cap)
            .map(|cap| (i.unique_name.clone(), cap)))
        .collect();
    let ranks: HashMap<String, u32> = xp.into_iter()
        .map(|(path, xp)| { let rank = earned_rank(xp, &path, caps.get(&path).copied()); (path, rank) })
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

/// This file is separate from the inventory cache because that cache seeds the
/// scanner's state at startup, and API values stored there would pass for
/// scanned ones.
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

/// The scanner reads every riven from one blob, so the API list stands in only
/// when the scanner has none.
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

#[cfg(test)]
mod tests {
    use super::parse_inventory_body;

    #[test]
    fn inventory_body_needs_the_suits_array() {
        assert!(parse_inventory_body(r#"{"Suits":[]}"#).is_ok());
        assert!(parse_inventory_body(r#"{"Results":[{"DisplayName":"Tenno"}]}"#).is_err(), "profile JSON is not an inventory");
        assert!(parse_inventory_body(r#"{"error":"nonce expired"}"#).is_err());
        assert!(parse_inventory_body("").is_err());
    }
}
