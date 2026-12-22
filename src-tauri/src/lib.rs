use std::collections::HashMap;
use tracing::{info, warn};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex};
use tauri::{Manager, State};
use app_state::{load_corrections, AppState};
use catalogue::{CATALOGUE_CACHE, patch_catalogue_items, patch_drop_locations};
use inventory_state::load_inventory_state_cache;
use pricing::{BulkPrices, BULK_PRICES_CACHE};
use relic_pick::park_overlay_offscreen;
use settings::{flush_window_state, queue_window_state, restore_window_state, WindowGeometry};
use wfm::{PriceQuote, Wfm};

pub mod arbitration;
mod arbitrations;
mod blob_capture;
mod cache;
mod db;
// EE.log lives at a different path per platform (Proton prefix on Linux), so
// path construction lives here rather than being inlined at each watcher.
mod log_parser;
mod logging;
mod mem_regions;
mod memory_scanner;
mod memory_scanner_linux;
mod capture;
mod ocr;
mod overlay_layer;
mod overlay_linux;
mod paths;
mod refresh;
mod resolver;
mod riven_grade;
mod riven_market;
mod riven_stats;
mod updater;
mod wfcd;
mod wfm;

mod app_state;
mod catalogue;
mod companion_api;
mod companions;
mod credentials;
mod diagnostics;
mod events;
mod image_cache;
mod inventory_state;
mod log_watcher;
mod mastery;
mod mastery_nodes;
mod mastery_progress;
mod mastery_recipe;
mod mastery_relics;
mod mastery_rules;
mod monitor;
mod platform;
mod pricing;
mod relic_pick;
mod reward_watcher;
mod rivens;
mod settings;
mod stats;
mod syndicates;
mod trade_log;
mod wfm_commands;
mod wfm_queue;
mod wfm_top;
mod worldstate;
#[cfg(test)]
mod test_corpus;

// ─── Structs ──────────────────────────────────────────────────────────────────

pub struct OcrParams<'a> {
    pixels: &'a [u8],
    pix_w: u32,
    pix_h: u32,
    game_h: u32,
    catalog: &'a [(String, String)],
    capture_info: &'a str,
    hint_squad_size: Option<log_watcher::SquadHint>,
    player_names: &'a [String],
    /// Where an empty read leaves the captured frame.
    debug_dir: &'a std::path::Path,
}

// ─── Live monitor ─────────────────────────────────────────────────────────────

#[tauri::command]
async fn start_monitor(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    launch_monitor(&app, &state)
}

pub(crate) fn launch_monitor(app: &tauri::AppHandle, state: &AppState) -> Result<(), String> {
    let Some(run) = monitor::begin_monitor_run(&state.monitor_active, &state.monitor_generation) else {
        return Ok(()); // already running
    };

    let catalog = {
        let items = state.wfcd_items.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let relic_drops = state.relic_drops.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let recipes = Arc::clone(&state.recipes.lock().unwrap_or_else(|e| e.into_inner()));
        let extra_names = state.extra_names.lock().unwrap_or_else(|e| e.into_inner()).clone();
        monitor::build_monitor_catalog(&items, &extra_names, &state.corrections, &relic_drops, &recipes)
    };

    // Channel for the blob capture thread to deliver a parsed BlobInventory to the monitor loop.
    let (blob_tx, blob_rx) = std::sync::mpsc::channel::<memory_scanner::BlobInventory>();
    blob_capture::spawn_blob_capture_thread(blob_capture::BlobCaptureDeps {
        app: app.clone(),
        flag: state.monitor_active.clone(),
        generation: state.monitor_generation.clone(),
        run,
        db_path: state.db_path.clone(),
        inventory_state_cache_path: state.inventory_state_cache_path.clone(),
        mastery_progress: state.mastery_progress.clone(),
        shared_quantities: state.current_quantities.clone(),
        shared_unique: state.unique_quantities.clone(),
        shared_mods: state.current_mods.clone(),
        shared_crafting: state.current_crafting.clone(),
        blob_log_enabled: state.blob_log_enabled.clone(),
        blob_log_dir: state.blob_log_dir.clone(),
        blob_sync_pending: state.blob_sync_pending.clone(),
        debug_cat_enabled: state.debug_cat_enabled.clone(),
        unmatched_paths_dir: state.unmatched_paths_dir.clone(),
        force_pid_check: state.force_pid_check.clone(),
        blob_rx,
        blob_tx,
    }, catalog);

    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    logging::mark_process_start();
    // ==========================================================================
    // Linux: run the GTK/WebKit side under XWayland, not native Wayland
    // ==========================================================================
    //
    // The relic and riven overlays exist to sit exactly on top of the game
    // window, and they are hidden by being parked off-screen. Wayland gives a
    // client no say in where its own surfaces go, so under the native backend
    // `set_position` silently does nothing: the overlay would appear wherever the
    // compositor decided, and "hiding" it off-screen would leave it on screen.
    //
    // Forcing GDK to the X11 backend restores absolute positioning and
    // always-on-top, and it costs nothing in fidelity here — Warframe itself runs
    // under XWayland (it is a Proton/Wine X11 client), so the overlay ends up in
    // the same coordinate space as the window it tracks.
    //
    // niri is the exception: see `overlay_layer`.
    //
    // Set before any GTK call, which for Tauri means before the builder runs.
    if overlay_layer::choose() {
        std::env::set_var("GDK_BACKEND", "wayland");
    } else if std::env::var_os("GDK_BACKEND").is_none() {
        std::env::set_var("GDK_BACKEND", "x11");
    }

    // A <select> opens a native GTK menu the GTK theme paints, not the page, so
    // our dark CSS never reaches it. The AppImage launcher pins GTK_THEME to the
    // desktop's Adwaita variant, so on a light desktop the popup renders light.
    // Force the dark variant before GTK starts; an explicit APPIMAGE_GTK_THEME
    // still overrides it.
    if std::env::var_os("APPIMAGE_GTK_THEME").is_none() {
        std::env::set_var("GTK_THEME", "Adwaita:dark");
    }

    // WebKitGTK 2.42+ renders through DMA-BUF by default, and on the NVIDIA
    // proprietary driver that leaves the window blank while the app runs.
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }

    let roots = paths::init()?;
    // Before the migration, the DB open and the cache loads below, so their
    // lines and spans are captured.
    logging::init(&roots.state);
    // Everything below used to sit in a single directory; carry the files that
    // cannot be refetched over to the split layout before anything opens them.
    paths::migrate(&roots);
    if let Some(root) = paths::root() {
        info!("FRAMEFORGE_ROOT: keeping all files under {}", root.display());
    }
    let paths::Roots { config: config_dir, data: data_dir, cache: cache_dir, state: state_dir } = &roots;
    paths::sweep_retired_caches(cache_dir, catalogue::CATALOGUE_CACHE, &wfcd::source_names());

    let db_path = data_dir.join("data.db");
    let inventory_state_cache_path = state_dir.join("inventory_state_cache.json");
    let mastery_progress_path = cache_dir.join("mastery-progress-v1.json");
    let mastery_plan_path = data_dir.join(mastery_progress::PLAN_FILE);
    let wfm_quotes_path = cache_dir.join("wfm-quotes-v1.json");
    let settings_path = config_dir.join("settings.json");
    log_parser::init_watched_log_path(&settings_path);
    let log_path = state_dir.join("scan_log.txt");
    let changes_log_path = state_dir.join("inventory_changes.txt");
    let debug_root = state_dir.join("Debugging");
    let blob_log_dir = debug_root.join("Inventory Snapshots");
    let api_log_dir = debug_root.join("Api Responses");
    let auto_capture_dir = debug_root.join("Auto-Capture");
    let manual_capture_dir = debug_root.join("Manual Capture");
    let memory_probe_dir = debug_root.join("Memory Probe");
    let raw_scan_dir = debug_root.join("Raw Memory Record");
    let unmatched_paths_dir = debug_root.join("Unmatched Paths");
    let raw_scan_path = raw_scan_dir.join("raw_scan.txt");
    let memory_probe_path = memory_probe_dir.join("memory_probe.txt");
    for dir in &[&blob_log_dir, &api_log_dir, &auto_capture_dir, &manual_capture_dir,
                 &memory_probe_dir, &raw_scan_dir, &unmatched_paths_dir] {
        let _ = std::fs::create_dir_all(dir);
    }
    let img_cache_dir = cache_dir.join("img_cache");
    if let Err(e) = std::fs::create_dir_all(&img_cache_dir) {
        warn!("cannot create {}: {e}", img_cache_dir.display());
    }
    let auction_ids_path = data_dir.join("auction_ids.json");
    let initial_auction_ids: Vec<String> = std::fs::read_to_string(&auction_ids_path)
        .ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    // Serve whatever prices were last written, however old; the background
    // refresh below replaces them once the window is up.
    let (initial_relics_run, bulk_retrieved_at) = cache::load::<BulkPrices>(BULK_PRICES_CACHE)
        .map(|c| (c.data, Some(c.retrieved_at_unix as i64)))
        .unwrap_or_default();
    let initial_relics_run_prices = initial_relics_run.by_name;
    let initial_wfm_prices: HashMap<String, Option<u32>> = initial_relics_run
        .by_slug
        .into_iter()
        .map(|(k, v)| (k, Some(v)))
        .collect();

    // If a factory-reset was requested on the previous run, finish it now:
    // the DB files can only be deleted before a new connection is opened.
    let reset_marker = paths::factory_reset_marker();
    if reset_marker.exists() {
        let _ = std::fs::remove_file(&reset_marker);
        for suffix in ["data.db", "data.db-wal", "data.db-shm"] {
            let _ = std::fs::remove_file(data_dir.join(suffix));
        }
    }

    let conn = db::init_db(&db_path).expect("Failed to initialize database");

    // Serve the last catalogue written, however old — the frontend revalidates
    // it in the background once the window is up. `fallback_items` is the floor
    // for a first launch with no network.
    let corrections = load_corrections(&config_dir.join("corrections.json"));
    let cached_catalogue = cache::load::<wfcd::FetchResult>(CATALOGUE_CACHE).map(|c| c.data);
    let (
        initial_items,
        initial_recipes,
        initial_relic_drops,
        initial_drop_locations,
        initial_relic_rewards,
        initial_blueprint_names,
        initial_syndicate_catalog,
        initial_extra_names,
    ) = match cached_catalogue {
        Some(c) => (
            patch_catalogue_items(c.items, &corrections),
            mastery_recipe::with_correction_names(mastery_recipe::normalize_recipes(c.recipes), &corrections),
            c.relic_drops,
            patch_drop_locations(c.drop_locations),
            c.relic_rewards,
            c.blueprint_names,
            c.syndicate_catalog,
            c.extra_names,
        ),
        None => (
            wfcd::fallback_items(),
            HashMap::new(),
            HashMap::new(),
            HashMap::new(),
            HashMap::new(),
            HashMap::new(),
            HashMap::new(),
            HashMap::new(),
        ),
    };
    let initial_weapon_dispositions: HashMap<String, f32> = initial_items.iter()
        .filter_map(|i| i.omega_attenuation.map(|d| (i.unique_name.clone(), d)))
        .collect();
    // Load unified inventory state cache. All data lives in items: unique_name → CachedItem.
    let initial_state = load_inventory_state_cache(&inventory_state_cache_path);
    let mastery_progress = mastery_progress::MasteryProgress::load(mastery_progress_path, mastery_plan_path, &initial_state);
    let initial_quantities = initial_state.stackable_quantities();
    let initial_unique = initial_state.unique_quantities();
    // Mods and arcanes.
    let initial_mods: HashMap<String, memory_scanner::ModCount> = initial_state.items.iter()
        .filter(|(_, v)| v.mod_ranks.is_some())
        .map(|(k, v)| {
            let mc = memory_scanner::ModCount {
                total: v.amount,
                by_rank: v.mod_ranks.as_ref().unwrap()
                    .iter()
                    .filter_map(|(r, &c)| r.parse::<u8>().ok().map(|rank| (rank, c)))
                    .collect(),
            };
            (k.clone(), mc)
        })
        .collect();
    // Before any command can read the log: rows recorded for a path before it
    // was ignored would otherwise show until the seven-day prune.
    for (path, c) in &corrections {
        if c.category.as_deref() == Some("Ignored") {
            let _ = conn.execute("DELETE FROM quantity_changes WHERE unique_name = ?1", [path]);
        }
    }

    info!(elapsed_ms = logging::since_start_ms(), "startup: state seeded");

    let mut context = tauri::generate_context!();
    if let Some(root) = paths::root() {
        // Every webview, the frontend's included, stores its data here.
        context.config_mut().app.app_directories_override =
            Some(tauri::utils::config::AppDirectoriesOverride::Directories(
                tauri::utils::config::AppDirectoryOverrides {
                    local_data: Some(paths::webview_dir(root)),
                    ..Default::default()
                },
            ));
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(updater::LaunchCheck::default())
        .manage(AppState {
            riven_log: roots.state.join("frameforge_riven_session.txt"),
            overlay_log: roots.state.join("frameforge_overlay_session.txt"),
            roots,
            db_path,
            inventory_state_cache_path,
            mastery_progress: Arc::new(Mutex::new(mastery_progress)),
            settings_path,
            log_path,
            changes_log_path,
            conn: Mutex::new(conn),
            wfcd_items: Mutex::new(initial_items),
            recipe_consumers: Mutex::new(Arc::new(mastery_recipe::recipe_consumers(&initial_recipes))),
            recipes: Mutex::new(Arc::new(initial_recipes)),
            relic_drops: Mutex::new(initial_relic_drops),
            drop_locations: Mutex::new(Arc::new(initial_drop_locations)),
            relic_rewards: Mutex::new(initial_relic_rewards),
            blueprint_to_result: Mutex::new(initial_blueprint_names),
            weapon_dispositions: Mutex::new(initial_weapon_dispositions),
            extra_names: Mutex::new(Arc::new(initial_extra_names)),
            current_quantities: Arc::new(Mutex::new(initial_quantities)),
            unique_quantities: Arc::new(Mutex::new(initial_unique)),
            current_mods: Arc::new(Mutex::new(initial_mods)),
            last_ocr_frame: Arc::new(Mutex::new(None)),
            current_crafting: Arc::new(Mutex::new(vec![])),
            monitor_active: Arc::new(AtomicBool::new(false)),
            monitor_generation: Arc::new(AtomicU64::new(0)),
            raw_scan_active: Arc::new(AtomicBool::new(false)),
            raw_scan_path,
            blob_sync_pending: Arc::new(AtomicBool::new(false)),
            blob_log_enabled: Arc::new(AtomicBool::new(false)),
            blob_log_dir,
            api_log_enabled: Arc::new(AtomicBool::new(false)),
            api_log_dir,
            companion_api_enabled: Arc::new(AtomicBool::new(false)),
            wfm_whisper_log_enabled: Arc::new(AtomicBool::new(false)),
            wfm: {
                let w = Arc::new(Wfm::new());
                w.load_quotes(&wfm_quotes_path);
                for (slug, price) in initial_wfm_prices {
                    w.seed_price(slug, PriceQuote { price, fetched_at: bulk_retrieved_at });
                }
                w
            },
            wfm_quotes_path,
            wfm_price_queue: Arc::new(Mutex::new(std::collections::VecDeque::new())),
            wfm_queue_started: Arc::new(AtomicBool::new(false)),
            syndicate_catalog: Mutex::new(Arc::new(initial_syndicate_catalog)),
            auction_ids: Mutex::new(initial_auction_ids),
            auction_ids_path,
            img_cache_dir,
            local_player_name: Arc::new(Mutex::new(None)),
            pending_relic_rewards: Mutex::new(None),
            relics_run_prices: Mutex::new(initial_relics_run_prices),
            worldstate_cache: Mutex::new(None),
            debug_cat_enabled: Arc::new(AtomicBool::new(false)),
            auto_capture_enabled: Arc::new(AtomicBool::new(false)),
            debug_root,
            auto_capture_dir,
            manual_capture_dir,
            memory_probe_path,
            unmatched_paths_dir,
            corrections,
            force_pid_check: Arc::new(AtomicBool::new(false)),
            relic_pick_overlay_enabled: Arc::new(AtomicBool::new(true)),
            arbitration_overlay_enabled: Arc::new(AtomicBool::new(false)),
            overlays_enabled: Arc::new(AtomicBool::new(true)),
        })
        .setup(|app| {
            use tauri::Manager;

            // Every Linux bundle carries its own Tesseract language model. Point
            // the OCR engine at it before anything can call it.
            if let Ok(dir) = app.path().resource_dir() {
                ocr::use_bundled_tessdata(&dir);
            }

            // The cache directory is not under any Tauri path variable, so
            // the asset scope cannot be declared in tauri.conf.json.
            let img_cache_dir = app.state::<AppState>().img_cache_dir.clone();
            app.asset_protocol_scope()
                .allow_directory(&img_cache_dir, false)
                .map_err(|e| e.to_string())?;

            if let Some(window) = app.get_webview_window("main") {
                let icon = tauri::image::Image::from_bytes(
                    include_bytes!("../icons/icon.png")
                ).map_err(|e| e.to_string())?;
                window.set_icon(icon).map_err(|e| e.to_string())?;
                if paths::root().is_some() {
                    let _ = window.set_title("FrameForge Dev");
                }

                // Restore saved window geometry, then show (window starts hidden so
                // it doesn't flash at the default position on the primary monitor first)
                let state = app.state::<AppState>();
                restore_window_state(app.handle(), &window, &state.settings_path, "window", 400, 300);
                let _ = window.show();
                info!(elapsed_ms = logging::since_start_ms(), "startup: main window shown");
            }

            // Overlay windows start as visible:false in tauri.conf.json. show() here
            // triggers webview initialisation so the first fissure doesn't pay for it,
            // and the window is hidden again immediately so nothing flashes on
            // screen.
            if let Some(win) = app.get_webview_window("relic-overlay") {
                // A window that has been mapped cannot become a layer surface.
                if !overlay_layer::active() {
                    let _ = win.show();
                    park_overlay_offscreen(app.handle(), "relic-overlay");
                }
                overlay_linux::hint_before_map(&win, overlay_linux::AfterHinting::LeaveHidden);
                {
                    // The band reports on the rewards and is never clicked, so
                    // the pointer belongs to the game underneath it.
                    let _ = win.set_ignore_cursor_events(true);
                }
            }

            // Created hidden. Hinting realises them, which the picker also needs
            // for itself: its page turns on click-through as soon as it mounts,
            // and on GTK that request unwraps the window's GdkWindow and aborts
            // the app if there is none yet.
            for label in ["relic-pick-overlay", "arbitration-overlay"] {
                if let Some(win) = app.get_webview_window(label) {
                    overlay_linux::hint_before_map(&win, overlay_linux::AfterHinting::LeaveHidden);
                }
            }

            // The riven panel is created from the frontend on demand and is on
            // screen the moment it exists, so its hints are written from here
            // rather than at a call site that would have to know about X11.
            {
                use tauri::Listener;
                let handle = app.handle().clone();
                app.listen("tauri://window-created", move |event| {
                    #[derive(serde::Deserialize)]
                    struct Created {
                        label: String,
                    }
                    let Ok(created) = serde_json::from_str::<Created>(event.payload()) else {
                        return;
                    };
                    if created.label != "riven-overlay" {
                        return;
                    }
                    if let Some(win) = handle.get_webview_window(&created.label) {
                        overlay_linux::hint_before_map(&win, overlay_linux::AfterHinting::ShowAgain);
                    }
                });
            }

            {
                let state = app.state::<AppState>();
                reward_watcher::spawn_reward_watcher_thread(reward_watcher::RewardWatcherDeps {
                    app: app.handle().clone(),
                    flag: state.monitor_active.clone(),
                    auto_capture_dir: state.auto_capture_dir.clone(),
                });
            }

            // Every cache is revalidated from here on: the first tick, five
            // seconds in, walks the whole table, and a cache still inside its
            // TTL costs a disk read.
            refresh::spawn(app.handle().clone());

            // A development run must never install a release over itself.
            if paths::root().is_none() {
                updater::spawn_launch_check(app.handle().clone());
            }

            // Sync commands and window events run on the GTK thread, so a stall
            // there delays every IPC message.
            #[cfg(debug_assertions)]
            {
                let handle = app.handle().clone();
                std::thread::spawn(move || loop {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    let sent = std::time::Instant::now();
                    let _ = handle.run_on_main_thread(move || {
                        let lag = sent.elapsed();
                        if lag > std::time::Duration::from_millis(250) {
                            warn!(lag_ms = lag.as_millis(), "main thread lag");
                        }
                    });
                });
            }

            info!(elapsed_ms = logging::since_start_ms(), "startup: setup done");
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            catalogue::get_all_items,
            catalogue::get_items_by_paths,
            catalogue::get_current_quantities,
            catalogue::get_player_name,
            catalogue::get_item_list_status,
            catalogue::fetch_item_list,
            logging::startup_mark,
            stats::get_change_log,
            stats::get_tracked_items,
            stats::add_tracked_item,
            stats::remove_tracked_item,
            stats::get_item_snapshots,
            trade_log::get_trades,
            trade_log::add_trade,
            trade_log::update_trade,
            stats::get_arbitration_runs,
            stats::delete_arbitration_run,
            stats::export_stats,
            stats::import_stats,
            diagnostics::clear_cache,
            settings::load_settings,
            settings::save_settings,
            log_parser::get_ee_log_status,
            diagnostics::dump_memory_probe,
            diagnostics::toggle_raw_scan,
            diagnostics::set_blob_log,
            diagnostics::set_api_log,
            diagnostics::set_companion_api_enabled,
            diagnostics::set_auto_capture_enabled,
            diagnostics::set_wfm_whisper_log,
            diagnostics::get_wfm_whisper_debug_log,
            updater::check_for_update,
            updater::pending_update,
            updater::restart_app,
            settings::force_quit,
            mastery::get_mastery_overview,
            mastery::evaluate_mastery_plan,
            mastery::load_mastery_plan,
            mastery::save_mastery_plan,
            mastery_recipe::plan_crafts,
            catalogue::get_craftable_items,
            diagnostics::toggle_debug_categorization,
            catalogue::get_recipe,
            catalogue::get_recipes_bulk,
            catalogue::get_relic_drops,
            wfcd::get_drop_data,
            wfm_commands::fetch_wfm_items,
            wfm_queue::start_wfm_queue,
            wfm_queue::wfm_queue_prices,
            wfm_queue::wfm_get_cached_prices,
            wfm_top::get_wfm_top_items,
            wfm_commands::get_item_price,
            pricing::get_bulk_prices,
            settings::factory_reset,
            pricing::refresh_all_caches,
            pricing::get_cache_statuses,
            wfm_commands::wfm_set_status,
            rivens::ocr_riven_log_error,
            rivens::save_riven_roll,
            rivens::get_saved_riven_rolls,
            rivens::delete_saved_riven_roll,
            rivens::rename_saved_riven_roll,
            rivens::get_riven_weapons,
            rivens::reload_riven_database,
            rivens::analyze_riven,
            riven_grade::grade_owned_rivens,
            riven_market::search_riven_auctions,
            rivens::ocr_riven_screen,
            diagnostics::get_riven_session_log,
            wfm_commands::wfm_debug_dump,
            wfm_commands::wfm_get_riven_attributes,
            wfm_commands::wfm_get_item_orders,
            wfm_commands::wfm_get_item_statistics,
            wfm_commands::wfm_refresh_token,
            wfm_commands::wfm_set_jwt,
            wfm_commands::wfm_get_jwt,
            platform::get_platform_capabilities,
            credentials::wfm_save_credentials,
            credentials::wfm_load_credentials,
            wfm_commands::wfm_login,
            wfm_commands::wfm_logout,
            wfm_commands::wfm_get_session,
            wfm_commands::wfm_fetch_status,
            wfm_commands::wfm_get_orders,
            wfm_commands::wfm_get_item_info,
            wfm_commands::wfm_create_order,
            wfm_commands::wfm_update_order,
            wfm_commands::wfm_delete_order,
            wfm_commands::wfm_close_order,
            wfm_commands::wfm_create_riven_auction,
            wfm_commands::wfm_switch_riven_type,
            wfm_commands::wfm_get_my_riven_auctions,
            wfm_commands::wfm_delete_auction,
            wfm_commands::wfm_update_auction,
            wfm_commands::wfm_set_auction_visible,
            inventory_state::get_saved_consumed_suits,
            companion_api::get_rivens,
            companion_api::scan_warframe_credentials,
            companion_api::scan_warframe_api_urls,
            companion_api::fetch_warframe_inventory,
            companion_api::save_mastery_data,
            companion_api::get_api_inventory,
            companion_api::save_api_inventory,
            companion_api::log_api_changes,
            rivens::get_weapon_dispositions,
            syndicates::get_syndicate_stores,
            syndicates::get_research_lab_stores,
            worldstate::fetch_worldstate,
            arbitrations::fetch_arbitration_schedule,
            diagnostics::get_warframe_window_rect,
            diagnostics::get_overlay_session_log,
            relic_pick::get_pending_relic_rewards,
            diagnostics::log_relic_fe,
            relic_pick::show_overlay_window,
            relic_pick::place_overlay,
            capture::choose_shared_window,
            overlay_layer::overlays_use_logical_pixels,
            relic_pick::move_overlay_offscreen,
            diagnostics::get_diag_folder_size,
            diagnostics::clear_diag_folder,
            diagnostics::capture_diagnostics,
            image_cache::get_img_cache_dir,
            image_cache::prewarm_image_cache,
            diagnostics::open_debug_folder,
            diagnostics::clear_debug_data,
            diagnostics::get_debug_data_size,
            start_monitor,
            monitor::stop_monitor,
            monitor::poke_scan,
            monitor::set_relic_pick_enabled,
            monitor::set_overlays_enabled,
            relic_pick::set_arbitration_overlay_enabled,
            monitor::get_monitor_status,
            platform::get_system_locale,
            catalogue::get_current_crafting,
            relic_pick::debug_detect_fissure_era,
            relic_pick::test_relic_pick_overlay,
            relic_pick::hide_relic_pick_overlay,
            relic_pick::show_relic_pick_window,
            relic_pick::test_arbitration_overlay,
            relic_pick::debug_ee_log_tail,
            wfcd::get_drop_data,
            pricing::get_cache_statuses,
            pricing::refresh_all_caches,
        ])
        .on_window_event(|window, event| {
            let label = window.label().to_string();
            if label == "main" || label == "modular-popout" {
                let prefix = if label == "main" { "window" } else { "modularWin" };
                match event {
                    tauri::WindowEvent::Moved(_) | tauri::WindowEvent::Resized(_) => {
                        // Capture good position/size as they happen so a later minimize-then-close
                        // doesn't overwrite them with sentinel coordinates (-32000,-32000).
                        let state = window.app_handle().state::<AppState>();
                        queue_window_state(&state.settings_path, prefix, WindowGeometry::capture(window));
                    }
                    tauri::WindowEvent::CloseRequested { .. } => {
                        // Don't capture geometry here. The window position/size methods can
                        // deadlock when called from within a main-thread event handler, and
                        // every Moved/Resized event has already captured it.
                    }
                    tauri::WindowEvent::Destroyed if label == "main" => {
                        flush_window_state();
                        let state = window.app_handle().state::<AppState>();
                        state.wfm.flush_quotes(&state.wfm_quotes_path);
                        // Kill the process only when the main window is destroyed
                        // (prevents orphaned overlay/modular windows keeping the process alive)
                        std::process::exit(0);
                    }
                    _ => {}
                }
            }
        })
        .run(context)?;
    Ok(())
}
