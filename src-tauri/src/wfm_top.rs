use std::collections::HashMap;

use tauri::{AppHandle, Emitter, Manager, State};
use crate::app_state::AppState;
use crate::cache;
use crate::events;
use crate::refresh::{self, WFM_TOP_OUTCOME};
use crate::rivens::WfmScanSlot;
use crate::wfm::{sanitize_display_name, to_wfm_slug, Wfm, WfmTopItem};

// ── Top WFM items by 7-day trade volume ───────────────────────────────────────

const WFM_TOP_CACHE: &str = "wfm-top-v1.json";
const WFM_TOP_TTL: std::time::Duration = std::time::Duration::from_secs(3 * 3600);

/// Arcane name, WFM slug and image, as handed to a scan.
type ArcaneCandidate = (String, String, Option<String>);

#[derive(serde::Serialize, Clone)]
struct WfmTopProgress {
    completed: usize,
    total: usize,
    refreshing: bool,
}

fn arcane_candidates(state: &AppState) -> Result<Vec<ArcaneCandidate>, String> {
    let items = state.wfcd_items.lock().map_err(|e| e.to_string())?;
    Ok(items.iter()
        .filter(|i| i.category == "Arcanes")
        .map(|i| (sanitize_display_name(&i.name), to_wfm_slug(&i.name), i.image_name.clone()))
        .collect())
}

/// Catalogue display name (lower-cased) → image file, for the items that have one.
fn image_index(state: &AppState) -> HashMap<String, String> {
    match state.wfcd_items.lock() {
        Ok(items) => items.iter()
            .filter_map(|i| Some((i.name.to_lowercase(), i.image_name.clone()?)))
            .collect(),
        Err(e) => {
            tracing::warn!("WFM top-items image lookup could not read the catalog: {e}");
            HashMap::new()
        }
    }
}

/// Prime sets are not catalogue entries of their own, so a set's picture is its
/// parent item's — "Citrine Prime Set" → "Citrine Prime". That's the same
/// catalogue entry the market's set cards use, so the file is already covered
/// by the image cache prewarm and served from the local image server.
fn backfill_images(items: &mut [WfmTopItem], index: &HashMap<String, String>) {
    for item in items.iter_mut() {
        if item.image_name.is_some() { continue; }
        let lower = item.name.to_lowercase();
        let Some(base) = lower.strip_suffix(" set") else { continue };
        item.image_name = index.get(base).cloned();
    }
}

/// A cache written before the image lookup existed still serves the old rows.
/// They are filled in on load so they do not wait out the TTL.
fn load_disk_cache(state: &AppState) -> Option<cache::Cached<Vec<WfmTopItem>>> {
    let mut cached = cache::load::<Vec<WfmTopItem>>(WFM_TOP_CACHE).filter(|c| !c.data.is_empty())?;
    backfill_images(&mut cached.data, &image_index(state));
    Some(cached)
}

fn spawn_wfm_top_scan(app: AppHandle, slot: WfmScanSlot, arcane_candidates: Vec<ArcaneCandidate>, refreshing: bool) {
    let wfm = app.state::<AppState>().wfm.clone();
    std::thread::spawn(move || {
        let _slot = slot;
        let scan = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let results = scan_wfm_top_items(&wfm, &arcane_candidates, &app, refreshing);
            finish_wfm_top_scan(&wfm, results, &app);
        }));
        if scan.is_err() {
            refresh::report(&WFM_TOP_OUTCOME, Err("WFM top items scan panicked".into()));
        }
    });
}

/// Return the top 10 most-traded items on warframe.market by 7-day total value.
/// Queries Prime Sets and Arcanes from the local WFCD catalog (already loaded).
/// Results are cached for 3 hours so repeated tab opens are instant.
#[tauri::command]
pub(crate) async fn get_wfm_top_items(app: AppHandle, state: State<'_, AppState>) -> Result<Vec<WfmTopItem>, String> {
    // In-memory cache, fresh within the TTL — the client owns it.
    if let Some(items) = state.wfm.cached_top_items(WFM_TOP_TTL) {
        return Ok(items);
    }

    // Disk cache — survives app restarts. An empty list is a scan that found
    // nothing, which is never worth serving.
    let now_secs = cache::now_unix();
    let disk = load_disk_cache(&state);
    if let Some(cached) = &disk {
        if now_secs.saturating_sub(cached.retrieved_at_unix) < WFM_TOP_TTL.as_secs() {
            state.wfm.set_top_items(cached.data.clone());
            cache::set_status(WFM_TOP_CACHE, cache::CacheStatus {
                source:       cache::Source::Fresh,
                last_updated: Some(cached.retrieved_at_unix),
                warning:      None,
            });
            return Ok(cached.data.clone());
        }
    }

    // Collect arcane candidates from WFCD without holding the lock across await points.
    // Prime Sets come from WFM's own item list (fetched inside the scan) so that we get
    // canonical slugs — WFCD doesn't have set-level entries.
    let arcane_candidates = arcane_candidates(&state)?;

    // Only one scan at a time: a second one would compete for the same rate-limiter
    // budget and take twice as long for both.
    let scan_slot = WfmScanSlot::claim();

    // An expired copy beats an empty tab for the minute and a half a scan takes,
    // so hand it over and rescan behind it.
    if let Some(cached) = disk {
        if let Some(slot) = scan_slot {
            spawn_wfm_top_scan(app, slot, arcane_candidates, true);
        }
        cache::set_status(WFM_TOP_CACHE, cache::CacheStatus {
            source:       cache::Source::Refreshing,
            last_updated: Some(cached.retrieved_at_unix),
            warning:      None,
        });
        return Ok(cached.data);
    }

    // Nothing to show, so the caller has to wait for a scan either way.
    let Some(_slot) = scan_slot else {
        for _ in 0..120u32 {  // poll every 5 s, max 10 minutes
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            if let Some(items) = state.wfm.cached_top_items(WFM_TOP_TTL) {
                return Ok(items);
            }
        }
        return Err("WFM top items scan timed out".to_string());
    };

    // Run blocking ureq calls on the thread pool — keeps the async runtime free
    let wfm = state.wfm.clone();
    let scan_app = app.clone();
    let scan_result =
        tokio::task::spawn_blocking(move || scan_wfm_top_items(&wfm, &arcane_candidates, &scan_app, false)).await;

    let results = scan_result.map_err(|e| {
        refresh::report(&WFM_TOP_OUTCOME, Err(e.to_string()));
        e.to_string()
    })?;
    finish_wfm_top_scan(&state.wfm, results.clone(), &app);
    Ok(results)
}

/// Background-refresh entry point. A scan walks the whole WFM item list under a
/// rate limiter and takes minutes, so it runs on its own thread rather than
/// holding up every other refresh, and reports its outcome to the loop when done.
pub(crate) fn refresh_wfm_top(app: &tauri::AppHandle, force: bool) -> Result<(), String> {
    let state = app.state::<AppState>();
    if !force && state.wfm.cached_top_items(WFM_TOP_TTL).is_none() {
        // A restart empties the in-memory copy while the disk one is still
        // good; adopting it is what keeps a launch from scanning.
        let now_secs = cache::now_unix();
        if let Some(cached) = load_disk_cache(&state)
            .filter(|c| now_secs.saturating_sub(c.retrieved_at_unix) < WFM_TOP_TTL.as_secs())
        {
            state.wfm.set_top_items(cached.data);
        }
    }
    if !force && state.wfm.cached_top_items(WFM_TOP_TTL).is_some() {
        return Ok(());
    }
    let Some(slot) = WfmScanSlot::claim() else {
        return Ok(());
    };
    let refreshing = state.wfm.top_items().is_some();
    let arcane_candidates = arcane_candidates(&state)?;
    spawn_wfm_top_scan(app.clone(), slot, arcane_candidates, refreshing);
    Ok(())
}

fn scan_wfm_top_items(wfm: &Wfm, arcane_candidates: &[ArcaneCandidate], app: &AppHandle, refreshing: bool) -> Vec<WfmTopItem> {
    let prime_sets = wfm.prime_sets();
    let mut out: Vec<WfmTopItem> = Vec::new();
    let total = prime_sets.len() + arcane_candidates.len();
    let mut completed = 0;
    let report_progress = |completed| {
        let _ = app.emit(events::WFM_TOP_PROGRESS, WfmTopProgress { completed, total, refreshing });
    };
    report_progress(completed);

    for (name, url_name) in &prime_sets {
        if let Some((price, daily_vol)) = wfm.stats_7day(url_name) {
            out.push(WfmTopItem {
                name:           name.clone(),
                url_name:       url_name.clone(),
                image_name:     None,
                unit_price:     price,
                daily_volume:   daily_vol,
                total_value_7d: (price as f64 * daily_vol * 7.0) as u64,
            });
        }
        completed += 1;
        report_progress(completed);
    }

    for (name, slug, image_name) in arcane_candidates {
        if let Some((price, daily_vol)) = wfm.stats_7day(slug) {
            out.push(WfmTopItem {
                name:           name.clone(),
                url_name:       slug.clone(),
                image_name:     image_name.clone(),
                unit_price:     price,
                daily_volume:   daily_vol,
                total_value_7d: (price as f64 * daily_vol * 7.0) as u64,
            });
        }
        completed += 1;
        report_progress(completed);
    }

    out.sort_by_key(|e| std::cmp::Reverse(e.total_value_7d));
    out.truncate(10);
    backfill_images(&mut out, &image_index(&app.state::<AppState>()));
    out
}

fn finish_wfm_top_scan(wfm: &Wfm, results: Vec<WfmTopItem>, app: &AppHandle) {
    // A scan that priced nothing means warframe.market was unreachable, not that
    // nothing trades. Both readers skip an empty list anyway, so storing one only
    // throws away the copy that still has items in it.
    if results.is_empty() {
        cache::set_status(WFM_TOP_CACHE, cache::CacheStatus {
            source:       cache::Source::Stale,
            last_updated: cache::load::<Vec<WfmTopItem>>(WFM_TOP_CACHE).map(|c| c.retrieved_at_unix),
            warning:      Some("warframe.market top items: scan returned nothing".into()),
        });
        // Closes the progress bar in Reports without replacing the ranking on screen.
        let _ = app.emit(events::WFM_TOP_UPDATED, wfm.top_items().unwrap_or_default());
        refresh::report(&WFM_TOP_OUTCOME, Err("scan returned nothing".into()));
        return;
    }
    if let Err(e) = cache::store(WFM_TOP_CACHE, None, &results) {
        tracing::warn!("cannot write WFM top items cache: {e}");
    }
    cache::set_status(WFM_TOP_CACHE, cache::CacheStatus {
        source:       cache::Source::Refreshed,
        last_updated: Some(cache::now_unix()),
        warning:      None,
    });
    wfm.set_top_items(results.clone());
    let _ = app.emit(events::WFM_TOP_UPDATED, results);
    refresh::report(&WFM_TOP_OUTCOME, Ok(()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn top_item(name: &str, image_name: Option<&str>) -> WfmTopItem {
        WfmTopItem {
            name: name.into(),
            url_name: String::new(),
            image_name: image_name.map(Into::into),
            unit_price: 0,
            daily_volume: 0.0,
            total_value_7d: 0,
        }
    }

    #[test]
    fn a_prime_set_borrows_its_parent_items_image() {
        let index = HashMap::from([("citrine prime".to_string(), "citrine-prime.png".to_string())]);
        let mut items = vec![
            top_item("Citrine Prime Set", None),
            top_item("Arcane Energize", Some("arcane.png")),
            top_item("Unknown Prime Set", None),
        ];
        backfill_images(&mut items, &index);
        assert_eq!(items[0].image_name.as_deref(), Some("citrine-prime.png"));
        assert_eq!(items[1].image_name.as_deref(), Some("arcane.png"));
        assert_eq!(items[2].image_name, None);
    }
}
