use std::collections::HashMap;
use tracing::warn;
use std::sync::atomic::Ordering;
use tauri::{Emitter, State};
use crate::app_state::AppState;
use crate::cache::atomic_write;
use crate::catalogue::fix_category;
use crate::events;
use crate::inventory_state::{load_inventory_state_cache, CachedItem};
use crate::resolver::ItemResolver;
use crate::resolver;
use crate::wfm::{to_wfm_slug, PriceQuote};

const FLUSH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);

// ─── WFM price queue ──────────────────────────────────────────────────────────
// All warframe.market price fetches are routed through a single background
// thread that enforces the ≤3 req/sec rate limit globally. The frontend enqueues
// slugs via wfm_queue_prices and listens for "wfm-price-update" events.

#[derive(serde::Serialize, Clone)]
struct WfmPriceUpdate {
    url_name:     String,
    sell_median:  Option<u32>,
    tradeable:    bool,
}

/// Start the WFM price queue drain thread (no-op if already running).
/// Must be called after fetch_item_list so wfcd_items is populated.
#[tracing::instrument(level = "debug", skip_all)]
#[tauri::command]
pub(crate) fn start_wfm_queue(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    if state.wfm_queue_started.swap(true, Ordering::SeqCst) {
        return Ok(());
    }

    // Prices in inventory_state_cache.json predate the stamped quote file, so
    // they replay with no age and get refetched as soon as anything asks.
    {
        let disk = load_inventory_state_cache(&state.inventory_state_cache_path);
        for item in disk.items.values() {
            if !item.name.is_empty() {
                let slug = to_wfm_slug(&item.name);
                if !slug.is_empty() {
                    if let Some(p) = item.wfm_price {
                        state.wfm.seed_price(slug, PriceQuote { price: Some(p), fetched_at: None });
                    }
                }
            }
        }
    }

    // Build slug → unique_name + tradeable map from a snapshot of wfcd_items.
    // Items are loaded once and the thread keeps this snapshot (items rarely change).
    let slug_map: HashMap<String, (String, bool)> = {
        let items = state.wfcd_items.lock().unwrap_or_else(|e| e.into_inner());
        let resolver = ItemResolver::from_items(&items);
        let mut m = HashMap::new();
        for item in items.iter() {
            let cat = fix_category(
                &item.name,
                &item.item_type,
                &item.product_category,
                &item.category,
                &item.unique_name,
            );
            let tradeable = item.ducats.is_some() || matches!(cat.as_str(), "Mods" | "Arcanes");
            if !tradeable {
                continue;
            }
            let Some(resolved) = resolver.by_unique(&item.unique_name) else {
                continue;
            };
            for slug in resolver::slug_variants(&resolved.slug) {
                m.insert(slug, (item.unique_name.clone(), true));
            }
        }
        m
    };

    let queue       = state.wfm_price_queue.clone();
    let wfm         = state.wfm.clone();
    let cache_path  = state.inventory_state_cache_path.clone();
    let quotes_path = state.wfm_quotes_path.clone();

    std::thread::spawn(move || {
        // The inventory cache is a megabyte file, so one rewrite per quote
        // would dominate the drain.
        let mut pending: HashMap<String, (Option<u32>, bool)> = HashMap::new();
        let mut last_flush = std::time::Instant::now();
        let flush = |pending: &mut HashMap<String, (Option<u32>, bool)>, last_flush: &mut std::time::Instant| {
            wfm.flush_quotes(&quotes_path);
            if !pending.is_empty() {
                let mut inv = load_inventory_state_cache(&cache_path);
                for (unique_name, (price, tradeable)) in pending.drain() {
                    let entry = inv.items.entry(unique_name.clone())
                        .or_insert_with(|| CachedItem { unique_name, ..Default::default() });
                    entry.wfm_price     = price;
                    entry.tradeable_wfm = tradeable;
                }
                if let Ok(json) = serde_json::to_string(&inv) {
                    let _ = atomic_write(&cache_path, json.as_bytes());
                }
            }
            *last_flush = std::time::Instant::now();
        };
        loop {
            let slug = queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front();

            let slug = match slug {
                Some(s) => s,
                None => {
                    flush(&mut pending, &mut last_flush);
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    continue;
                }
            };
            if last_flush.elapsed() >= FLUSH_INTERVAL { flush(&mut pending, &mut last_flush); }

            // A bulk-mirror seed does not count: the queue refines it.
            if resolver::slug_variants(&slug).iter().any(|s| wfm.is_live_price_cached(s)) { continue; }

            // Fetch — the rate limiter inside enforces the 3 req/sec limit.
            let price = match wfm.price_with_fallback(&slug) {
                Ok(p) => p,
                Err(e) => {
                    warn!(slug = %slug, error = %e, "price lookup failed, skipping");
                    continue;
                }
            };
            let tradeable = price.is_some();

            wfm.cache_price(slug.clone(), price);
            if let Some((unique_name, _)) = slug_map.get(&slug) {
                pending.insert(unique_name.clone(), (price, tradeable));
            }

            // Notify the frontend.
            let _ = app.emit(events::WFM_PRICE_UPDATE, WfmPriceUpdate {
                url_name: slug, sell_median: price, tradeable,
            });
        }
    });

    Ok(())
}

/// Add slugs to the normal-priority WFM price queue. A slug with a fresh
/// per-item quote under either blueprint spelling is skipped; a bulk-mirror
/// seed does not count, so the queue still refines it.
#[tracing::instrument(level = "debug", skip_all)]
#[tauri::command]
pub(crate) fn wfm_queue_prices(state: State<'_, AppState>, url_names: Vec<String>) {
    let mut q = state.wfm_price_queue.lock().unwrap_or_else(|e| e.into_inner());
    // Snapshot existing queue entries to deduplicate without holding a borrow during push_back.
    let already_queued: std::collections::HashSet<String> = q.iter().cloned().collect();
    for slug in url_names {
        let cached = resolver::slug_variants(&slug).iter().any(|s| state.wfm.is_live_price_cached(s));
        if !cached && !already_queued.contains(&slug) {
            q.push_back(slug);
        }
    }
}

/// Return the current in-memory WFM price cache (slug → price).
/// Frontend calls this on startup to populate prices without waiting for the queue.
#[tracing::instrument(level = "debug", skip_all)]
#[tauri::command]
pub(crate) fn wfm_get_cached_prices(state: State<'_, AppState>) -> HashMap<String, Option<u32>> {
    state.wfm.cached_prices()
}
