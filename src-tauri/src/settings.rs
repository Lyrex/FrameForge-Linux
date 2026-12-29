use tracing::warn;
use tauri::{Emitter, State};
use crate::app_state::AppState;
use crate::cache::atomic_write;
use crate::credentials::wfm_delete_credentials;
use crate::events;
use crate::paths;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

// ==============================================================================
/// Wipe all app data and restart — factory reset.
/// Wipes all user data and restarts the app into a clean state.
///
/// The DB files cannot be deleted while the current process holds them open,
/// so we write a marker to the temp dir and finish the deletion on the next launch
/// (before a new connection is opened).  Everything else is deleted immediately.
#[tauri::command]
pub(crate) async fn factory_reset(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let _ = wfm_delete_credentials().await;

    let paths::Roots { config: config_dir, data: data_dir, cache: cache_dir, .. } = &state.roots;

    // Delete user-editable config files.
    for name in &["settings.json", "corrections.json"] {
        let _ = std::fs::remove_file(config_dir.join(name));
    }
    // Delete user state that isn't the DB.
    let _ = std::fs::remove_file(data_dir.join("auction_ids.json"));
    let _ = std::fs::remove_file(data_dir.join(crate::mastery_progress::PLAN_FILE));
    // The scanned inventory lives in the state root, which keeps its logs.
    let _ = std::fs::remove_file(&state.inventory_state_cache_path);
    let _ = std::fs::remove_file(state.inventory_state_cache_path.with_file_name("section_baseline.json"));
    // Wipe the entire cache tree — everything in it refetches on next launch.
    let _ = std::fs::remove_dir_all(cache_dir);

    // Ask the next launch to delete the DB once it can (before opening a connection).
    let marker = paths::factory_reset_marker();
    std::fs::write(&marker, b"").map_err(|e| e.to_string())?;

    app.restart();
}

/// Hard-exit the process. Called from the frontend close handler when destroy()
/// is unreliable (e.g. after a Promise.race timeout on a hanging WFM API call).
#[tracing::instrument(level = "debug", skip_all)]
#[tauri::command]
pub(crate) fn force_quit() {
    flush_window_state();
    std::process::exit(0);
}

#[tracing::instrument(level = "info", skip_all)]
#[tauri::command]
pub(crate) fn load_settings(state: State<AppState>) -> String {
    std::fs::read_to_string(&state.settings_path).unwrap_or_default()
}

// settings.json is written from several threads (the save_settings command,
// the window-state writer). Every writer must go through
// merge_settings; an unserialized or non-atomic write used to tear the file
// and wipe all settings on the next merge.
static SETTINGS_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) fn read_settings_map(path: &std::path::Path) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    let raw = std::fs::read_to_string(path).unwrap_or_default();
    if raw.trim().is_empty() {
        return Ok(serde_json::Map::new());
    }
    match serde_json::from_str::<serde_json::Value>(&raw) {
        Ok(serde_json::Value::Object(m)) => Ok(m),
        _ => Err(format!("{} exists but is not a valid JSON object; refusing to overwrite it", path.display())),
    }
}

fn merge_settings(path: &std::path::Path, apply: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>)) -> Result<(), String> {
    // Poison recovery is safe: the lock guards the file, not the map, and a
    // panicking closure bails before the write, leaving the file untouched.
    let _guard = SETTINGS_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut map = read_settings_map(path)?;
    apply(&mut map);
    atomic_write(path, serde_json::Value::Object(map).to_string().as_bytes()).map_err(|e| e.to_string())
}

#[tracing::instrument(level = "debug", skip_all)]
#[tauri::command]
pub(crate) fn save_settings(app: tauri::AppHandle, state: State<AppState>, json: String) -> Result<(), String> {
    let excluded = crate::mastery::excluded_classes(&state.settings_path);
    merge_patch(&state.settings_path, &json)?;
    app.emit(events::SETTINGS_UPDATED, ()).ok();
    // Every save would otherwise make each window reload the whole catalogue.
    if crate::mastery::excluded_classes(&state.settings_path) != excluded {
        let count = state.wfcd_items.lock().unwrap_or_else(|e| e.into_inner()).len();
        app.emit(events::CATALOGUE_UPDATED, count).ok();
    }
    Ok(())
}

fn merge_patch(path: &std::path::Path, json: &str) -> Result<(), String> {
    let new_vals: serde_json::Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    merge_settings(path, |existing| {
        if let serde_json::Value::Object(new_map) = new_vals {
            for (k, v) in new_map { existing.insert(k, v); }
        }
    })
}

pub(crate) const WINDOW_STATE_DEBOUNCE: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WindowGeometry {
    maximized: bool,
    pos: Option<(i32, i32)>,
    size: Option<(u32, u32)>,
}

impl WindowGeometry {
    /// Call this inside the window event. The position and size getters can
    /// deadlock when called later from a main-thread handler.
    pub(crate) fn capture(window: &tauri::Window) -> Self {
        let maximized = window.is_maximized().unwrap_or(false);
        let normal = !maximized && !window.is_minimized().unwrap_or(false);
        // The far-off-screen position and dummy 160x28 size slip through when
        // is_minimized() is unreliable.
        Self {
            maximized,
            pos: window.outer_position().ok().filter(|p| normal && p.x > -10_000 && p.y > -10_000).map(|p| (p.x, p.y)),
            size: window.outer_size().ok().filter(|s| normal && s.width >= 100 && s.height >= 50).map(|s| (s.width, s.height)),
        }
    }

    /// A minimize right after a drag must not discard the dragged position
    /// before it was written.
    fn then(self, next: Self) -> Self {
        Self { maximized: next.maximized, pos: next.pos.or(self.pos), size: next.size.or(self.size) }
    }

    fn write(&self, settings_path: &std::path::Path, prefix: &str) {
        let result = merge_settings(settings_path, |map| {
            map.insert(format!("{prefix}Maximized"), self.maximized.into());
            if let Some((x, y)) = self.pos {
                map.insert(format!("{prefix}X"), x.into());
                map.insert(format!("{prefix}Y"), y.into());
            }
            if let Some((w, h)) = self.size {
                map.insert(format!("{prefix}Width"), w.into());
                map.insert(format!("{prefix}Height"), h.into());
            }
        });
        if let Err(e) = result {
            warn!(error = %e, prefix, "not saving window state");
        }
    }
}

/// A drag fires dozens of Moved/Resized events a second, so each window's
/// geometry is written once the window has been still for WINDOW_STATE_DEBOUNCE.
pub(crate) struct WindowStateWriter {
    settings_path: PathBuf,
    pending: Mutex<HashMap<&'static str, (Instant, WindowGeometry)>>,
    wake: Condvar,
    // Held across take-and-write so that flush(), which runs just before the
    // process exits, waits for a write already in flight.
    writing: Mutex<()>,
}

impl WindowStateWriter {
    fn new(settings_path: PathBuf) -> Self {
        Self { settings_path, pending: Mutex::default(), wake: Condvar::new(), writing: Mutex::default() }
    }

    fn update(&self, prefix: &'static str, geometry: WindowGeometry, now: Instant) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let merged = pending.get(prefix).map_or(geometry, |(_, old)| old.then(geometry));
        pending.insert(prefix, (now + WINDOW_STATE_DEBOUNCE, merged));
        self.wake.notify_one();
    }

    fn take_due(&self, now: Instant) -> Vec<(&'static str, WindowGeometry)> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let due: Vec<_> = pending.iter().filter(|(_, (at, _))| *at <= now).map(|(p, (_, g))| (*p, *g)).collect();
        pending.retain(|_, (at, _)| *at > now);
        due
    }

    fn flush(&self) {
        let _writing = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        let all = std::mem::take(&mut *self.pending.lock().unwrap_or_else(|e| e.into_inner()));
        for (prefix, (_, geometry)) in all {
            geometry.write(&self.settings_path, prefix);
        }
    }

    fn run(&self) -> ! {
        loop {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let now = Instant::now();
                pending = match pending.values().map(|(at, _)| *at).min() {
                    None => self.wake.wait(pending).unwrap_or_else(|e| e.into_inner()),
                    Some(at) if at > now => self.wake.wait_timeout(pending, at - now).unwrap_or_else(|e| e.into_inner()).0,
                    Some(_) => break,
                };
            }
            drop(pending);
            let _writing = self.writing.lock().unwrap_or_else(|e| e.into_inner());
            for (prefix, geometry) in self.take_due(Instant::now()) {
                geometry.write(&self.settings_path, prefix);
            }
        }
    }
}

static WINDOW_STATE: OnceLock<WindowStateWriter> = OnceLock::new();

pub(crate) fn queue_window_state(settings_path: &std::path::Path, prefix: &'static str, geometry: WindowGeometry) {
    WINDOW_STATE
        .get_or_init(|| {
            std::thread::spawn(|| WINDOW_STATE.wait().run());
            WindowStateWriter::new(settings_path.to_owned())
        })
        .update(prefix, geometry, Instant::now());
}

pub(crate) fn flush_window_state() {
    if let Some(writer) = WINDOW_STATE.get() {
        writer.flush();
    }
}

#[tracing::instrument(level = "info", skip_all)]
pub(crate) fn restore_window_state(app: &tauri::AppHandle, window: &tauri::WebviewWindow, settings_path: &std::path::Path, prefix: &str, min_w: u32, min_h: u32) {
    let Ok(map) = read_settings_map(settings_path) else { return };

    let maximized = map.get(&format!("{}Maximized", prefix)).and_then(|v| v.as_bool()).unwrap_or(false);
    if maximized {
        let _ = window.maximize();
        return;
    }

    let x = map.get(&format!("{}X", prefix)).and_then(|v| v.as_i64());
    let y = map.get(&format!("{}Y", prefix)).and_then(|v| v.as_i64());
    let w = map.get(&format!("{}Width",  prefix)).and_then(|v| v.as_i64()).map(|v| v as u32);
    let h = map.get(&format!("{}Height", prefix)).and_then(|v| v.as_i64()).map(|v| v as u32);

    if let (Some(x), Some(y)) = (x, y) {
        // Guard against positions that fall outside every connected monitor
        // (e.g. secondary unplugged since last run).
        if x > -10_000 && y > -10_000 {
            let monitors = app.available_monitors().unwrap_or_default();
            let on_screen = monitors.iter().any(|m| {
                let mp = m.position();
                let ms = m.size();
                x >= mp.x as i64 && x < (mp.x as i64 + ms.width as i64) &&
                y >= mp.y as i64 && y < (mp.y as i64 + ms.height as i64)
            });
            if on_screen {
                let _ = window.set_position(tauri::PhysicalPosition::new(x as i32, y as i32));
            }
            // If off-screen, leave the window at its default centered position.
        }
    }
    if let (Some(w), Some(h)) = (w, h) {
        if w >= min_w && h >= min_h {
            // Clamp to the monitor that contains the window's top-left corner so the
            // bottom edge never ends up off-screen (e.g. a session saved on a 1440p monitor
            // restored on a 768p monitor would otherwise put the bottom 432px off-screen,
            // making the scrollbar unreachable and the bottom of every page inaccessible).
            let monitors = app.available_monitors().unwrap_or_default();
            let wx = x.unwrap_or(0);
            let wy = y.unwrap_or(0);
            let max_h = monitors.iter()
                .find(|m| {
                    let mp = m.position();
                    let ms = m.size();
                    wx >= mp.x as i64 && wx < (mp.x as i64 + ms.width as i64) &&
                    wy >= mp.y as i64 && wy < (mp.y as i64 + ms.height as i64)
                })
                .map(|m| {
                    // Leave 60px for the taskbar (physical pixels, before DPI scale).
                    m.size().height.saturating_sub(60)
                });
            let clamped_h = if let Some(max) = max_h { h.min(max) } else { h };
            let max_w = monitors.iter()
                .find(|m| {
                    let mp = m.position();
                    let ms = m.size();
                    wx >= mp.x as i64 && wx < (mp.x as i64 + ms.width as i64) &&
                    wy >= mp.y as i64 && wy < (mp.y as i64 + ms.height as i64)
                })
                .map(|m| m.size().width);
            let clamped_w = if let Some(max) = max_w { w.min(max) } else { w };
            let _ = window.set_size(tauri::PhysicalSize::new(clamped_w, clamped_h));
        }
    }
}

#[cfg(test)]
mod settings_merge_tests {
    use super::{merge_patch, merge_settings, read_settings_map};
    use std::path::PathBuf;

    /// Each test gets its own file so they can run in parallel.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join("frameforge-settings-tests");
        std::fs::create_dir_all(&dir).expect("temp dir is always writable");
        let path = dir.join(format!("{name}.json"));
        let _ = std::fs::remove_file(&path);
        path
    }

    /// A truncated settings.json (crash or app kill mid-write, e.g. during an
    /// update) used to parse as "no settings", and the next merge rewrote the
    /// file from an empty map, wiping tracked and favorites. A file that
    /// exists but does not parse must be left exactly as it is.
    #[test]
    fn a_corrupt_settings_file_is_never_replaced() {
        let path = scratch("corrupt");
        let truncated = r#"{"tracked":["/Lotus/Weapons/Boar"],"favorites":["/Lo"#;
        std::fs::write(&path, truncated).expect("scratch file is writable");

        let result = merge_settings(&path, |map| {
            map.insert("windowX".into(), 10.into());
        });

        assert!(result.is_err(), "merging over an unparseable file must refuse, not wipe");
        let after = std::fs::read_to_string(&path).expect("file still exists");
        assert_eq!(after, truncated, "the corrupt file must be preserved for recovery");
    }

    /// A missing or empty file is an ordinary first launch, not corruption.
    #[test]
    fn a_missing_or_empty_file_is_a_fresh_start() {
        let path = scratch("fresh");
        assert!(read_settings_map(&path).expect("missing file is fine").is_empty());
        std::fs::write(&path, "").expect("scratch file is writable");
        assert!(read_settings_map(&path).expect("empty file is fine").is_empty());
        merge_settings(&path, |map| {
            map.insert("tracked".into(), serde_json::json!(["a"]));
        })
        .expect("merging into a fresh file succeeds");
    }

    #[test]
    fn merging_preserves_unrelated_keys() {
        let path = scratch("preserve");
        std::fs::write(&path, r#"{"tracked":["a"],"favorites":["b"]}"#).expect("scratch file is writable");
        merge_settings(&path, |map| {
            map.insert("windowX".into(), 42.into());
        })
        .expect("merge succeeds");
        let map = read_settings_map(&path).expect("file parses");
        assert_eq!(map["tracked"], serde_json::json!(["a"]));
        assert_eq!(map["favorites"], serde_json::json!(["b"]));
        assert_eq!(map["windowX"], serde_json::json!(42));
    }

    /// Two windows each save only the key they changed; whichever lands
    /// second must not drop the other's.
    #[test]
    fn patches_to_different_keys_keep_both_in_either_order() {
        for (name, first, second) in [
            ("patch-order-ab", r#"{"favorites":["b"]}"#, r#"{"textScale":1.5}"#),
            ("patch-order-ba", r#"{"textScale":1.5}"#, r#"{"favorites":["b"]}"#),
        ] {
            let path = scratch(name);
            std::fs::write(&path, r#"{"favorites":["a"],"textScale":1,"windowX":5}"#).expect("scratch file is writable");
            merge_patch(&path, first).expect("first patch merges");
            merge_patch(&path, second).expect("second patch merges");
            let map = read_settings_map(&path).expect("file parses");
            assert_eq!(map["favorites"], serde_json::json!(["b"]), "{name}");
            assert_eq!(map["textScale"], serde_json::json!(1.5), "{name}");
            assert_eq!(map["windowX"], serde_json::json!(5), "{name}");
        }
    }

    /// The window-state writer and save_settings on the command thread both
    /// write the file. Unserialized, one writer read the file mid-truncate
    /// of the other and resurrected a stale or empty map.
    #[test]
    fn concurrent_merges_do_not_lose_keys() {
        let path = scratch("concurrent");
        std::fs::write(&path, r#"{"tracked":["a"]}"#).expect("scratch file is writable");
        std::thread::scope(|s| {
            for t in 0..8 {
                let path = &path;
                s.spawn(move || {
                    for i in 0..25 {
                        merge_settings(path, |map| {
                            map.insert(format!("k{t}_{i}"), i.into());
                        })
                        .expect("merge never fails on a valid file");
                    }
                });
            }
        });
        let map = read_settings_map(&path).expect("file parses after the storm");
        assert_eq!(map["tracked"], serde_json::json!(["a"]));
        for t in 0..8 {
            for i in 0..25 {
                assert!(map.contains_key(&format!("k{t}_{i}")), "lost k{t}_{i}");
            }
        }
    }
}

#[cfg(test)]
mod window_state_debounce_tests {
    use super::{read_settings_map, WindowGeometry, WindowStateWriter, WINDOW_STATE_DEBOUNCE};
    use std::time::{Duration, Instant};

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("frameforge-window-state-tests");
        std::fs::create_dir_all(&dir).expect("temp dir is always writable");
        let path = dir.join(format!("{name}.json"));
        let _ = std::fs::remove_file(&path);
        path
    }

    fn at(x: i32, y: i32) -> WindowGeometry {
        WindowGeometry { maximized: false, pos: Some((x, y)), size: Some((800, 600)) }
    }

    #[test]
    fn a_drag_burst_yields_one_write_with_the_last_geometry() {
        let writer = WindowStateWriter::new(scratch("burst"));
        let t0 = Instant::now();
        let step = Duration::from_millis(10);
        for i in 0..20 {
            writer.update("window", at(i, i), t0 + step * i as u32);
        }
        let last = t0 + step * 19;
        assert!(writer.take_due(last + WINDOW_STATE_DEBOUNCE - Duration::from_millis(1)).is_empty());
        assert_eq!(writer.take_due(last + WINDOW_STATE_DEBOUNCE), vec![("window", at(19, 19))]);
        assert!(writer.take_due(last + WINDOW_STATE_DEBOUNCE * 10).is_empty());
    }

    #[test]
    fn each_window_gets_one_write_under_its_own_prefix() {
        let path = scratch("two-labels");
        let writer = WindowStateWriter::new(path.clone());
        let t0 = Instant::now();
        writer.update("window", at(1, 2), t0);
        writer.update("modularWin", at(3, 4), t0);
        writer.update("window", at(5, 6), t0);
        let mut due = writer.take_due(t0 + WINDOW_STATE_DEBOUNCE);
        due.sort_by_key(|(prefix, _)| *prefix);
        assert_eq!(due, vec![("modularWin", at(3, 4)), ("window", at(5, 6))]);
        for (prefix, geometry) in due {
            geometry.write(&path, prefix);
        }
        let map = read_settings_map(&path).expect("file parses");
        assert_eq!((&map["windowX"], &map["windowY"]), (&5.into(), &6.into()));
        assert_eq!((&map["modularWinX"], &map["modularWinY"]), (&3.into(), &4.into()));
        assert_eq!(map["modularWinWidth"], serde_json::json!(800));
    }

    #[test]
    fn flush_writes_geometry_still_waiting_out_its_delay() {
        let path = scratch("flush");
        let writer = WindowStateWriter::new(path.clone());
        let t0 = Instant::now();
        writer.update("window", at(7, 8), t0);
        writer.flush();
        let map = read_settings_map(&path).expect("file parses");
        assert_eq!((&map["windowX"], &map["windowY"]), (&7.into(), &8.into()));
        assert!(writer.take_due(t0 + WINDOW_STATE_DEBOUNCE).is_empty(), "a flushed write must not repeat");
    }

    #[test]
    fn minimizing_right_after_a_drag_keeps_the_dragged_position() {
        let writer = WindowStateWriter::new(scratch("minimize"));
        let t0 = Instant::now();
        writer.update("window", at(9, 10), t0);
        writer.update("window", WindowGeometry { maximized: false, pos: None, size: None }, t0);
        assert_eq!(writer.take_due(t0 + WINDOW_STATE_DEBOUNCE), vec![("window", at(9, 10))]);
    }

    #[test]
    fn the_worker_writes_after_the_window_settles() {
        let path = scratch("worker");
        let writer: &'static WindowStateWriter = Box::leak(Box::new(WindowStateWriter::new(path.clone())));
        std::thread::spawn(|| writer.run());
        writer.update("window", at(11, 12), Instant::now());
        let deadline = Instant::now() + Duration::from_secs(5);
        while read_settings_map(&path).map_or(true, |m| m.get("windowX").is_none()) {
            assert!(Instant::now() < deadline, "the worker never wrote");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(read_settings_map(&path).expect("file parses")["windowY"], serde_json::json!(12));
    }
}
