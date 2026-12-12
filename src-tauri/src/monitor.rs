use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::State;
use crate::app_state::AppState;
use crate::catalogue::fix_category;
use crate::db::QuantityChange;
use crate::inventory_state::{load_inventory_state_cache, inventory_path_aliases};
use crate::mastery_rules;
use crate::memory_scanner;

// ─── Live monitor ─────────────────────────────────────────────────────────────

#[derive(serde::Serialize, Clone)]
pub struct CraftingJob {
    /// Holds the path of the blueprint in the Foundry.
    pub unique_name: String,
    pub item_name: String,
    pub completion_ms: i64,
    /// The item the blueprint builds. Holds the blueprint path when the
    /// recipes were not loaded or name no such blueprint.
    pub result: String,
}

#[derive(serde::Serialize, Clone)]
pub struct BlobStatusPayload {
    pub stage:   String,  // "scanning" | "done" | "error"
    pub detail:  String,  // human-readable detail
}

#[derive(serde::Serialize, Clone)]
pub struct InventoryUpdate {
    pub quantities: HashMap<String, i64>,
    pub crafting: Vec<CraftingJob>,
    pub mastery_rank: Option<u32>,
    pub mastery_data: HashMap<String, u32>,
    pub owned_levels: HashMap<String, Vec<u32>>,
    pub changes: Vec<QuantityChange>,
    pub warframe_running: bool,
    /// None only on the startup replay of a cache that never recorded a scan time.
    pub scanned_at: Option<i64>,
    /// Replayed from the persisted cache at startup rather than read from a live blob.
    pub from_cache: bool,
    /// Warframe unique-name paths from InfestedFoundry.ConsumedSuits (Helminth subsumed).
    /// Non-empty only when the memory scanner found the ConsumedSuits array this window.
    pub consumed_suits: Vec<String>,
    /// Mod/arcane inventory: unique_name → {total, by_rank}.
    /// Empty when no scan data available yet; scanner-sourced until API provides rank detail.
    pub mods: HashMap<String, memory_scanner::ModCount>,
    /// Warframe unique-name → socketed Archon Shards read from memory.
    /// Only populated for warframes where ArchonCrystalUpgrades was found.
    pub socketed_shards: HashMap<String, Vec<memory_scanner::ArchonShard>>,
    /// Item unique-name → number of Forma applied (polarized count from blob).
    /// Only populated for items that have at least one Forma applied.
    pub forma_counts: HashMap<String, u32>,
    /// True only on the end-of-full-pass emit. Frontend should REPLACE archonShards
    /// state instead of merging so stale entries are cleaned up.
    pub is_full_pass: bool,
    /// Local Warframe account name ("Logged in NAME" from EE.log). None until detected.
    pub player_name: Option<String>,
    /// Owned Kubrows/Kavats for the Companions tab.
    pub companions: Vec<crate::companions::ResolvedCompanion>,
}

pub(crate) fn now_hms() -> String {
    chrono::Local::now().format("%H:%M:%S%.3f").to_string()
}

pub(crate) fn append_to_file(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    f.write_all(text.as_bytes())
}

#[tracing::instrument(level = "debug", skip_all)]
#[tauri::command]
pub(crate) fn stop_monitor(state: State<AppState>) {
    end_monitor_run(&state.monitor_active, &state.monitor_generation);
}

pub(crate) fn begin_monitor_run(active: &AtomicBool, generation: &AtomicU64) -> Option<u64> {
    if active.swap(true, Ordering::SeqCst) {
        return None;
    }
    // Claimed after the swap, so a stop in between cannot retire this run
    // before its loop starts and leave the monitor on with no loop running. A
    // fresh id keeps two starts that race a stop from sharing a run.
    Some(generation.fetch_add(1, Ordering::SeqCst) + 1)
}

pub(crate) fn end_monitor_run(active: &AtomicBool, generation: &AtomicU64) {
    // The generation moves before the flag clears, so a loop that finds the
    // flag already set again by a quick restart still sees a stale generation.
    generation.fetch_add(1, Ordering::SeqCst);
    active.store(false, Ordering::SeqCst);
}

/// A loop checks this only once per tick. Without the generation, a stop and
/// restart inside one tick would leave the flag set and the old loop running
/// next to the new one.
pub(crate) fn monitor_run_is_current(active: &AtomicBool, generation: &AtomicU64, run: u64) -> bool {
    active.load(Ordering::SeqCst) && generation.load(Ordering::SeqCst) == run
}

#[tracing::instrument(level = "debug", skip_all)]
#[tauri::command]
pub(crate) fn poke_scan(state: State<AppState>) {
    state.force_pid_check.store(true, Ordering::SeqCst);
}

#[tracing::instrument(level = "debug", skip_all)]
#[tauri::command]
pub(crate) fn set_relic_pick_enabled(state: State<AppState>, enabled: bool) {
    state.relic_pick_overlay_enabled.store(enabled, Ordering::SeqCst);
}

#[tracing::instrument(level = "debug", skip_all)]
#[tauri::command]
pub(crate) fn set_overlays_enabled(state: State<AppState>, enabled: bool) {
    state.overlays_enabled.store(enabled, Ordering::SeqCst);
}

#[tracing::instrument(level = "debug", skip_all)]
#[tauri::command]
pub(crate) fn get_monitor_status(state: State<AppState>) -> bool {
    state.monitor_active.load(Ordering::SeqCst)
}

// ── Monitor catalog ───────────────────────────────────────────────────────────

pub(crate) struct MonitorCatalog {
    pub path_to_name: HashMap<String, String>,
    pub path_to_ducat: HashMap<String, u32>,
    pub path_to_vaulted: HashMap<String, bool>,
    pub path_to_tradable: HashMap<String, bool>,
    pub path_to_masterable: HashMap<String, bool>,
    pub path_to_max_level_cap: HashMap<String, u32>,
    pub path_to_category: HashMap<String, String>,
    pub path_to_item_type: HashMap<String, String>,
    pub path_to_product_category: HashMap<String, String>,
    pub path_to_wfcd_cat: HashMap<String, String>,
    pub alias_excluded: std::collections::HashSet<String>,
    pub ignored_paths: std::collections::HashSet<String>,
    pub unique_names: Vec<String>,
    pub display_names: Vec<String>,
    pub relic_drops_snapshot: HashMap<String, Vec<String>>,
    pub blueprint_results: HashMap<String, String>,
}

pub(crate) fn build_monitor_catalog(
    wfcd_items: &[crate::wfcd::WfcdItem],
    extra_names: &HashMap<String, String>,
    corrections: &HashMap<String, crate::app_state::CorrectionEntry>,
    relic_drops: &HashMap<String, Vec<String>>,
    recipes: &HashMap<String, Vec<crate::wfcd::RecipeComponent>>,
) -> MonitorCatalog {
    let mut unique_names: Vec<String> = wfcd_items.iter().map(|i| i.unique_name.clone()).collect();
    let mut display_names: Vec<String> = wfcd_items.iter().map(|i| i.name.clone()).collect();
    // Virtual catalog entries for currency fields not present in WFCD.
    for (path, name) in [
        ("/_currency/Endo",        "Endo"),
        ("/_currency/Credits",     "Credits"),
        ("/_currency/Platinum",    "Platinum"),
        ("/_currency/PlatinumGift","Platinum (Gift)"),
    ] {
        unique_names.push(path.to_string());
        display_names.push(name.to_string());
    }
    // Items that share a game path with a canonical counterpart (dual-body warframes,
    // renamed items, etc.).  Map  secondary_path → primary_path.
    // The scanner searches for ALL paths, but stores results under the primary so the
    // inventory shows one entry with the canonical display name.
    let path_aliases = inventory_path_aliases();

    // Alias keys (secondary paths) are excluded from the inventory cache entirely —
    // they would show as phantom zero-quantity duplicates of the canonical entry.
    let mut alias_excluded: std::collections::HashSet<String> =
        path_aliases.keys().map(|s| s.to_string()).collect();

    // Build path→name and path→ducat lookups once from the catalog snapshot.
    // Alternate paths in path_aliases resolve to the canonical name.
    let mut path_to_name: HashMap<String, String> = unique_names.iter().zip(display_names.iter())
        .map(|(u, d)| (u.clone(), d.clone()))
        .collect();
    for (alt, primary) in &path_aliases {
        if let Some(name) = path_to_name.get(*primary).cloned() {
            path_to_name.insert(alt.to_string(), name);
        }
    }
    for (path, name) in extra_names {
        path_to_name.entry(path.clone()).or_insert_with(|| name.clone());
    }
    let path_to_ducat: HashMap<String, u32> = wfcd_items.iter()
        .filter_map(|i| i.ducats.map(|d| (i.unique_name.clone(), d)))
        .collect();
    let path_to_vaulted: HashMap<String, bool> = wfcd_items.iter()
        .filter_map(|i| i.vaulted.map(|v| (i.unique_name.clone(), v)))
        .collect();
    let path_to_tradable: HashMap<String, bool> = wfcd_items.iter()
        .filter_map(|i| i.tradable.map(|t| (i.unique_name.clone(), t)))
        .collect();
    let path_to_max_level_cap: HashMap<String, u32> = wfcd_items.iter()
        .filter_map(|i| mastery_rules::known_cap(corrections.get(&i.unique_name), i.max_level_cap)
            .map(|cap| (i.unique_name.clone(), cap)))
        .collect();
    let path_to_masterable: HashMap<String, bool> = wfcd_items.iter()
        .filter_map(|i| mastery_rules::masterable(corrections.get(&i.unique_name), i.masterable, &i.unique_name)
            .map(|m| (i.unique_name.clone(), m)))
        .collect();
    // Owned maps for debug capture — cloned once, no borrow from `items`.
    let path_to_item_type: HashMap<String, String> = wfcd_items.iter()
        .map(|i| (i.unique_name.clone(), i.item_type.clone())).collect();
    let path_to_product_category: HashMap<String, String> = wfcd_items.iter()
        .map(|i| (i.unique_name.clone(), i.product_category.clone())).collect();
    let path_to_wfcd_cat: HashMap<String, String> = wfcd_items.iter()
        .map(|i| (i.unique_name.clone(), i.category.clone())).collect();
    let mut path_to_category: HashMap<String, String> = wfcd_items.iter()
        .map(|i| (i.unique_name.clone(), fix_category(&i.name, &i.item_type, &i.product_category, &i.category, &i.unique_name)))
        .collect();
    for (path, name) in [
        ("/_currency/Endo",        "Endo"),
        ("/_currency/Credits",     "Credits"),
        ("/_currency/Platinum",    "Platinum"),
        ("/_currency/PlatinumGift","Platinum (Gift)"),
    ] {
        path_to_name.insert(path.to_string(), name.to_string());
        path_to_category.insert(path.to_string(), "Miscellaneous".to_string());
    }

    // ── Apply corrections to path lookups ─────────────────────────────────────
    let ignored_paths: std::collections::HashSet<String> = corrections.iter()
        .filter(|(_, c)| c.category.as_deref() == Some("Ignored"))
        .map(|(path, _)| path.clone())
        .collect();
    for p in &ignored_paths {
        path_to_name.remove(p);
        path_to_category.remove(p);
    }
    for (path, c) in corrections {
        if ignored_paths.contains(path) { continue; }
        if let Some(ref name) = c.name {
            if !name.is_empty() { path_to_name.insert(path.clone(), name.clone()); }
        }
        if let Some(ref cat) = c.category {
            path_to_category.insert(path.clone(), cat.clone());
        }
    }
    // Ignored paths are suppressed from the inventory cache just like alias secondaries.
    alias_excluded.extend(ignored_paths.iter().cloned());


    MonitorCatalog {
        path_to_name, path_to_ducat, path_to_vaulted, path_to_tradable,
        path_to_masterable, path_to_max_level_cap, path_to_category,
        path_to_item_type, path_to_product_category, path_to_wfcd_cat,
        alias_excluded, ignored_paths, unique_names, display_names,
        relic_drops_snapshot: relic_drops.clone(),
        blueprint_results: crate::mastery_recipe::blueprint_results(recipes).into_iter()
            .map(|(blueprint, result)| (blueprint.to_string(), result.to_string())).collect(),
    }
}

pub(crate) fn build_crafting_jobs(recipes: &[(String, i64)], catalog: &MonitorCatalog) -> Vec<CraftingJob> {
    recipes.iter().map(|(unique_name, completion_ms)| {
        let item_name = catalog.display_names.iter().zip(catalog.unique_names.iter())
            .find(|(_, u)| **u == *unique_name)
            .map(|(d, _)| d.clone())
            .unwrap_or_else(|| unique_name.split('/').next_back().unwrap_or("?").to_string());
        let result = catalog.blueprint_results.get(unique_name).unwrap_or(unique_name).clone();
        CraftingJob { unique_name: unique_name.clone(), item_name, completion_ms: *completion_ms, result }
    }).collect()
}

/// Holds the inventory as last applied. The blob capture loop seeds it from the
/// previous session's cache and updates it with every blob.
pub(crate) struct MonitorStartupState {
    pub known: HashMap<String, i64>,
    pub unique_quantities: HashMap<String, i64>,
    pub known_mods: HashMap<String, memory_scanner::ModCount>,
    pub prev_mods: HashMap<String, memory_scanner::ModCount>,
    pub current_mastery_rank: Option<u32>,
    pub current_mastery_data: HashMap<String, u32>,
    pub current_owned_levels: HashMap<String, Vec<u32>>,
    pub current_recipes: Vec<memory_scanner::PendingRecipe>,
    pub current_consumed_suits: Vec<String>,
    pub current_socketed_shards: HashMap<String, Vec<memory_scanner::ArchonShard>>,
    pub current_forma_counts: HashMap<String, u32>,
    pub last_snapshot_date: String,
    pub current_companions: Vec<crate::companions::ResolvedCompanion>,
    /// When the startup cache was last observed from a live blob.
    pub cached_scanned_at: Option<i64>,
}

pub(crate) fn init_monitor_startup_state(
    shared_quantities: &Arc<Mutex<HashMap<String, i64>>>,
    shared_mods: &Arc<Mutex<HashMap<String, memory_scanner::ModCount>>>,
    inventory_state_cache_path: &std::path::PathBuf,
) -> MonitorStartupState {
    // Start from whatever quantities were last known (survives restarts).
    let mut known: HashMap<String, i64> =
        shared_quantities.lock().unwrap_or_else(|e| e.into_inner()).clone();

    // Load the full inventory state from the last session so the UI shows data
    // immediately on restart without waiting for the first full scan pass.
    let startup_cache = load_inventory_state_cache(inventory_state_cache_path);

    for (path, amount) in startup_cache.stackable_quantities() {
        known.entry(path).or_insert(amount);
    }
    // Keep shared_quantities in sync so the cache-clear detector doesn't misfire.
    {
        let mut q = shared_quantities.lock().unwrap_or_else(|e| e.into_inner());
        if q.is_empty() && !known.is_empty() { *q = known.clone(); }
    }

    let unique_quantities = startup_cache.unique_quantities();

    // Mods: commit hint results directly on every partial pass.
    // The hint is the live inventory-root region and is always authoritative.
    // No stability buffer needed — wrong counts on a bad scan self-correct next pass.
    // Pre-seed from startup cache so mods/arcanes show immediately on restart instead
    // of going blank until the hint scan rediscovers the RawUpgrades region.
    let known_mods: HashMap<String, memory_scanner::ModCount> = {
        let from_shared = shared_mods.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if !from_shared.is_empty() {
            from_shared
        } else {
            startup_cache.items.iter()
                .filter(|(_, v)| v.mod_ranks.is_some())
                .map(|(path, v)| {
                    let by_rank: HashMap<u8, i64> = v.mod_ranks.as_ref()
                        .map(|ranks| ranks.iter()
                            .filter_map(|(r, &c)| r.parse::<u8>().ok().map(|rank| (rank, c)))
                            .collect())
                        .unwrap_or_default();
                    let total = by_rank.values().sum();
                    (path.clone(), memory_scanner::ModCount { total, by_rank })
                })
                .collect()
        }
    };
    let prev_mods: HashMap<String, memory_scanner::ModCount> = known_mods.clone();
    // Track the last date we recorded daily snapshots (YYYY-MM-DD).
    // Initialise to yesterday so the first scan of a new day always fires.
    let last_snapshot_date = String::new();
    let current_mastery_rank: Option<u32> = startup_cache.mastery_rank;
    let current_mastery_data: HashMap<String, u32> = startup_cache.mastery_data();
    let current_owned_levels = startup_cache.owned_levels();
    let current_recipes: Vec<memory_scanner::PendingRecipe> = Vec::new();
    let current_consumed_suits: Vec<String> = startup_cache.consumed_suits();
    let current_socketed_shards: HashMap<String, Vec<memory_scanner::ArchonShard>> = startup_cache.items.iter()
        .filter(|(_, v)| !v.archon_shards.is_empty())
        .map(|(k, v)| (k.clone(), v.archon_shards.clone()))
        .collect();
    let current_forma_counts = startup_cache.forma_counts();
    let current_companions = startup_cache.companions.clone();
    let cached_scanned_at = startup_cache.last_scanned_at;

    MonitorStartupState {
        known, unique_quantities, known_mods, prev_mods,
        current_mastery_rank, current_mastery_data, current_owned_levels,
        current_recipes, current_consumed_suits, current_socketed_shards,
        current_forma_counts, last_snapshot_date, current_companions, cached_scanned_at,
    }
}

#[cfg(test)]
mod run_tests {
    use super::*;

    #[test]
    fn stop_then_immediate_start_retires_the_first_loop() {
        let active = AtomicBool::new(false);
        let generation = AtomicU64::new(0);
        let first = begin_monitor_run(&active, &generation).expect("monitor was off");
        assert!(monitor_run_is_current(&active, &generation, first));

        end_monitor_run(&active, &generation);
        let second = begin_monitor_run(&active, &generation).expect("monitor was stopped");

        assert!(!monitor_run_is_current(&active, &generation, first));
        assert!(monitor_run_is_current(&active, &generation, second));
    }

    #[test]
    fn start_while_running_is_a_no_op() {
        let active = AtomicBool::new(false);
        let generation = AtomicU64::new(0);
        let run = begin_monitor_run(&active, &generation).expect("monitor was off");
        assert_eq!(begin_monitor_run(&active, &generation), None);
        assert!(monitor_run_is_current(&active, &generation, run));
    }

    /// Two starts racing a stop could both read the generation the stop left
    /// behind, and then both loops passed `monitor_run_is_current`.
    #[test]
    fn concurrent_starts_and_stops_never_share_a_run() {
        let active = AtomicBool::new(false);
        let generation = AtomicU64::new(0);
        let runs: Vec<u64> = std::thread::scope(|scope| {
            let starters: Vec<_> = (0..3).map(|_| scope.spawn(|| {
                (0..100_000).filter_map(|_| begin_monitor_run(&active, &generation)).collect::<Vec<_>>()
            })).collect();
            scope.spawn(|| for _ in 0..100_000 { end_monitor_run(&active, &generation) });
            starters.into_iter().flat_map(|s| s.join().unwrap()).collect()
        });
        let distinct: std::collections::HashSet<u64> = runs.iter().copied().collect();
        assert_eq!(distinct.len(), runs.len());
    }

    #[test]
    fn stop_without_restart_ends_the_loop() {
        let active = AtomicBool::new(false);
        let generation = AtomicU64::new(0);
        let run = begin_monitor_run(&active, &generation).expect("monitor was off");
        end_monitor_run(&active, &generation);
        assert!(!monitor_run_is_current(&active, &generation, run));
    }
}

#[cfg(test)]
mod crafting_tests {
    use super::*;
    use crate::wfcd::RecipeComponent;

    #[test]
    fn a_job_carries_the_result_its_blueprint_builds() {
        const FORMA: &str = "/Lotus/Types/Items/MiscItems/Forma";
        const FORMA_BP: &str = "/Lotus/Types/Recipes/Components/FormaBlueprint";
        const UNKNOWN_BP: &str = "/Lotus/Types/Recipes/Weapons/UnknownBlueprint";
        let blueprint = RecipeComponent {
            unique_name: FORMA_BP.into(), name: "Forma Blueprint".into(), count: 1, result_count: 1,
            components: vec![], credits: Some(35_000), reusable: false,
        };
        let recipes = [(FORMA.to_string(), vec![blueprint])].into();
        let catalog = build_monitor_catalog(&[], &HashMap::new(), &HashMap::new(), &HashMap::new(), &recipes);
        let jobs = build_crafting_jobs(&[(FORMA_BP.into(), 5), (UNKNOWN_BP.into(), 6)], &catalog);
        let results: Vec<_> = jobs.iter().map(|j| (j.unique_name.as_str(), j.result.as_str())).collect();
        assert_eq!(results, [(FORMA_BP, FORMA), (UNKNOWN_BP, UNKNOWN_BP)]);
    }
}
