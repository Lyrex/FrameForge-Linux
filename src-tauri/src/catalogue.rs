use std::sync::Arc;
use std::collections::HashMap;
use tauri::{Emitter, Manager, State};
use crate::app_state::{AppState, CorrectionEntry};
use crate::inventory_state::{persist_inventory_state_cache, CachedItem};
use crate::monitor::CraftingJob;
use crate::wfcd::{RecipeComponent, WfcdItem};
use crate::{cache, events, mastery_recipe, mastery_rules, wfcd};

// ─── Item catalog ─────────────────────────────────────────────────────────────

#[derive(serde::Serialize, Clone)]
pub struct CatalogItem {
    pub unique_name: String,
    pub name: String,
    pub category: String,
    pub image_name: Option<String>,
    pub vaulted: Option<bool>,
    pub ducats: Option<u32>,
    pub mastery_req: Option<u32>,
    pub max_level_cap: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fusion_limit: Option<u32>,
    /// Whether levelling this item grants mastery XP (from WFCD).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub masterable: Option<bool>,
    /// Explicit tradeability flag from corrections.json. `Some(false)` = not on WFM.
    /// `None` = auto-detected from ducat_price / category (the normal case for WFCD items).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tradeable_wfm: Option<bool>,
    /// Set on non-craftable weapon items returned by get_craftable_items.
    /// Values: "kuva_lich", "sister", "baro", "duviri", "event", "amp", "zaw", "acquired".
    /// None = craftable (has a recipe in ExportRecipes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_type: Option<String>,
}


/// Item captured when debug categorization is enabled and an inventory path either
/// has no WFCD catalog entry or falls through to the "Misc" catch-all.
#[derive(serde::Serialize, Clone)]
pub struct DebugUnmatched {
    pub path:             String,
    pub name:             String,
    pub item_type:        String,
    pub product_category: String,
    pub wfcd_category:    String,
    pub final_category:   String,
    /// "no_wfcd_match" = path not in catalog; "misc_fallback" = in catalog but landed in Misc
    pub reason:           String,
    // ── Blob fields present alongside this path ──────────────────────────────
    /// ItemCount from blob (stackable items only)
    pub item_count:   Option<i64>,
    /// Section from blob (unique items: "Suits", "LongGuns", "Melee", etc.)
    pub section:      Option<String>,
    /// Number of polarised slots from blob (unique items only)
    pub polarized:    Option<u32>,
    /// Total copies from blob (mods only)
    pub mod_total:    Option<i64>,
    /// Last 4 non-trivial path segments — helpful when WFCD has no entry for this path
    pub path_hint:    Vec<String>,
}

/// Split a PascalCase path segment into space-separated words.
/// e.g. "GarudaSystemsBlueprint" → "Garuda Systems Blueprint"
///      "ChromaBeaconCComponent"  → "Chroma Beacon C Component"
pub(crate) fn camel_to_words(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() + 8);
    for (i, &c) in chars.iter().enumerate() {
        let prev_lower      = i > 0 && chars[i - 1].is_lowercase();
        let prev_up_next_lo = i > 0 && chars[i - 1].is_uppercase()
            && i + 1 < chars.len() && chars[i + 1].is_lowercase();
        if c.is_uppercase() && i > 0 && (prev_lower || prev_up_next_lo) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// Determine the correct display category for an item, using all three WFCD fields
/// in priority order: type → productCategory → category (display) → name/path heuristics.
pub(crate) fn fix_category(name: &str, item_type: &str, product_category: &str, display_cat: &str, path: &str) -> String {
    // ── Tier 0: explicit exclusions ────────────────────────────────────────────
    // Exalted Weapons are frame abilities, not player inventory items.
    if matches!(item_type, "Exalted Weapon" | "Node") {
        return "Excluded".to_string();
    }
    // Nightwave/Season challenge definitions leak from the account blob.
    // They have item_type="Rifle"/"Pistol" etc. which would wrongly place them
    // in weapon categories. Exclude them entirely — they are not inventory items.
    if path.contains("/Types/Challenges/") {
        return "Excluded".to_string();
    }

    // ── Tier 1: Mods and Arcanes ───────────────────────────────────────────────
    // Checked BEFORE the Blueprint name rule — some mods/arcanes have "Blueprint"
    // in their display name (e.g. "Balefire Surge Blueprint") and must not flip.
    if display_cat == "Mods"    { return "Mods".to_string(); }
    if display_cat == "Arcanes" { return "Arcanes".to_string(); }

    // ── Tier 2: Blueprint name rule ────────────────────────────────────────────
    if name.contains("Blueprint") { return "Blueprints".to_string(); }

    // ── Tier 3: type field — most reliable, covers all 17 000 items ───────────
    match item_type {
        // Venari carries type Warframe; the game's profile files it with Kavats.
        "Warframe" => return if display_cat == "Companions" { "Companions" } else { "Warframes" }.to_string(),

        // Companion weapons MUST come before Primary/Secondary checks — WFCD stores
        // Sentinel weapons (Akaten, Sweeper, Verglas, etc.) with category=Primary.
        "Companion Weapon" => return "Companions".to_string(),

        "Rifle" | "Shotgun" | "Bow" | "Sniper" | "Launcher" | "Throwing" => {
            // Railjack turrets/crew weapons share weapon types with Primary weapons.
            if product_category == "CrewShipWeapons" { return "Railjack".to_string(); }
            // WFCD types ten melee weapons (Paracesis, Prova, Mk1-Bo, …) as Rifle.
            if product_category == "Melee" { return "Melee".to_string(); }
            return "Primary".to_string();
        }

        "Pistol" | "Dual Pistols" => {
            // Amp Prisms (barrels) have type=Pistol but live under /OperatorAmplifiers/.
            if path.contains("/OperatorAmplifiers/") {
                return "Operator Weapons".to_string();
            }
            // Sirocco has type=Pistol but productCategory=OperatorAmps.
            if product_category == "OperatorAmps" {
                return "Operator Weapons".to_string();
            }
            if product_category != "SentinelWeapons" {
                return "Secondary".to_string();
            }
        }

        "Melee"     => return "Melee".to_string(),
        "Sentinel"  => return "Companions".to_string(),
        "Pets"      => return "Companions".to_string(),
        "Archwing"  => return "Archwing".to_string(),
        "Arch-Gun"  => return "Archwing".to_string(),
        "Arch-Melee" => return "Archwing".to_string(),
        "Railjack Turret" => return "Railjack".to_string(),
        "Relic"     => return "Relics".to_string(),

        // Modular weapon and companion components → Parts
        "Zaw Component" | "Kitgun Component" | "K-Drive Component"
        | "Amp" | "Pet Resource" | "Pet Parts"
            => return "Parts".to_string(),

        // Forma, Catalysts, Reactors, Arcane Adapters — consumable equipment items.
        // WFCD groups these under their slot category (Primary/Secondary/etc.) but
        // they are not weapons — treat them as Resources.
        "Equipment Adapter" => return "Resources".to_string(),

        // Stackable resources
        "Resource" | "Fish" | "Fish Part" | "Gem" | "Cut Gem" | "Plant" | "Alloy"
        | "Medallion" | "Ayatan Sculpture" | "Ayatan Star" | "Eidolon Shard"
        | "Gear" | "Key" | "Conservation Tag" | "Conservation Prey" | "Boosters"
        | "Focus Way" | "Focus Lens" | "Currency" | "Fish Bait" | "Specter" | "Extractor"
            => return "Resources".to_string(),

        // Cosmetics — Sigils and Glyphs get their own tabs
        "Sigil" => return "Sigils".to_string(),
        "Glyph" => return "Glyphs".to_string(),

        "Skin" | "Emotes" | "Color Palette" | "Fur Color"
        | "Fur Pattern" | "Themes" | "Theme Background" | "Theme Sound"
        | "Ship Decoration" | "Syandana" | "Pet Collar" | "Captura" | "Simulacrum"
        | "Orbiter" | "Skins"
            => {
                if path.contains("/RailJack/") { return "Railjack".to_string(); }
                return "Skins".to_string();
            }

        _ => {} // fall through to productCategory
    }

    // ── Tier 4: productCategory — very clean for the 1 137 items that have it ─
    match product_category {
        "Suits" | "MechSuits"   => return "Warframes".to_string(),
        "LongGuns"              => return "Primary".to_string(),
        "Melee"                 => return "Melee".to_string(),
        "SentinelWeapons"       => return "Companions".to_string(),
        "OperatorAmps"          => return "Operator Weapons".to_string(),
        "SpaceSuits"            => return "Archwing".to_string(),
        "SpaceGuns"             => return "Archwing".to_string(),
        "SpaceMelee"            => return "Archwing".to_string(),
        "Sentinels" | "KubrowPets" => return "Companions".to_string(),
        "CrewShipWeapons"       => return "Railjack".to_string(),
        _ => {}
    }

    // ── Tier 5: display-category fallback ─────────────────────────────────────
    match display_cat {
        "Companions"  => return "Companions".to_string(),
        "Archwing"    => return "Archwing".to_string(),
        "Railjack"    => return "Railjack".to_string(),
        "Resources"   => return "Resources".to_string(),
        // wfcd.rs explicitly sets category="Parts" for built recipe components
        // (warframe parts, weapon components). Trust that assignment here so they
        // never fall to the Miscellaneous catch-all.
        "Parts"       => return "Parts".to_string(),
        "Primary"     => return "Primary".to_string(),
        "Secondary"   => return "Secondary".to_string(),
        "Warframes"   => return "Warframes".to_string(),
        "Relics" => {
            // Guard against non-relic items WFCD mis-groups under Relics (segments, etc.)
            let n = name.to_lowercase();
            if n.ends_with("intact") || n.ends_with("exceptional")
                || n.ends_with("flawless") || n.ends_with("radiant")
            { return "Relics".to_string(); }
        }
        "Sigils" => return "Sigils".to_string(),
        "Glyphs" => return "Glyphs".to_string(),
        _ => {}
    }

    // ── Tier 6: path guards for sub-components type/productCategory doesn't cover
    if path.contains("/MoaPetEngine") || path.contains("/MoaPetPayload") || path.contains("/MoaPetLeg")
        || path.contains("/ZanukaPetPartBody") || path.contains("/ZanukaPetPartLegs")
        || path.contains("/ZanukaPetPartTail") || path.contains("/CreaturePetParts/")
    {
        return "Parts".to_string();
    }

    // ── Tier 7: name-suffix fallback for direct-drop components ───────────────
    // Warframe-frame components (Chassis, Neuroptics, Systems) always carry
    // "Blueprint" in their name, caught above. These suffixes cover weapon parts
    // and companion components that drop pre-built.
    const PART_SUFFIXES: &[&str] = &[
        " receiver", " stock", " barrel", " blade", " handle", " guard",
        " hilt", " link", " gauntlet", " carapace", " cerebrum", " systems",
        " upper limb", " lower limb", " strike", " boot", " head", " grip",
        // Bow/thrown weapon components
        " string", " disc", " stars",
        // Modular companion (MOA) components — gyrome/loader/bracket are never the companion itself
        " gyrome", " loader", " bracket",
    ];
    let lower = name.to_lowercase();
    if PART_SUFFIXES.iter().any(|s| lower.ends_with(s)) {
        return "Parts".to_string();
    }

    // WFCD mis-tags some direct-drop components as "Blueprints" (no "Blueprint" in name).
    if display_cat == "Blueprints" {
        return "Parts".to_string();
    }

    // ── Tier 8: path-prefix rules ──────────────────────────────────────────────
    // Bandaid categorization for paths WFCD doesn't cover. Items caught here still
    // land in the Unmatched Paths debug file (reason: "path_rule") so they can get
    // explicit name corrections in corrections.json in the future.
    if path.contains("/CosmeticEnhancers/Antiques/") { return "Arcanes".to_string(); }
    if path.contains("/SentinelPrecepts/")            { return "Mods".to_string(); }
    if path.contains("/MeleeTrees/")                  { return "Mods".to_string(); }

    // ── Catch-all ──────────────────────────────────────────────────────────────
    "Miscellaneous".to_string()
}

/// Return the "X Prime" prefix (e.g. "Lex Prime") for a prime item name, or None.
fn prime_set_prefix(name: &str) -> Option<String> {
    let lower = name.to_lowercase();
    let pos = lower.find("prime")?;
    Some(name[..pos + 5].to_string()) // 5 = "prime".len()
}

/// WFCD gives a cap only to items above 30, and none to Necramechs, prisms
/// or Kitgun chambers.
fn catalogue_cap(corrections: &HashMap<String, CorrectionEntry>, i: &WfcdItem) -> Option<u32> {
    let correction = corrections.get(&i.unique_name);
    if mastery_rules::masterable(correction, i.masterable, &i.unique_name) == Some(true) {
        Some(mastery_rules::rank_cap(correction, &i.unique_name, i.max_level_cap))
    } else { i.max_level_cap }
}

/// Applies the `masteryExclude` settings. Owned items stay, because Founders
/// still have the ones nobody else can get.
fn apply_mastery_exclude(
    result: &mut Vec<CatalogItem>,
    corrections: &HashMap<String, CorrectionEntry>,
    settings_path: &std::path::Path,
    owned: &HashMap<String, i64>,
) {
    let excluded = crate::mastery::excluded_classes(settings_path);
    result.retain(|i| {
        owned.get(&i.unique_name).is_some_and(|&n| n > 0)
            || corrections.get(&i.unique_name)
                .and_then(|c| c.unobtainable)
                .is_none_or(|class| !excluded.contains(&class))
    });
}

#[tracing::instrument(level = "info", skip_all)]
fn get_all_items_inner(state: &AppState) -> Vec<CatalogItem> {
    // Clone data and release locks immediately — the catalog build below is O(n²)
    // and holding the locks blocks the monitor thread and other commands.
    let items: Vec<wfcd::WfcdItem> = state.wfcd_items.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let bp_names: HashMap<String, (String, Option<u32>)> = state.blueprint_to_result.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let corrections = &state.corrections;
    let items = &items;
    let bp_names = &bp_names;

    // ExportRecipes is the authoritative source for blueprint items — their paths
    // match what the Warframe API returns in data.Recipes.
    // WFCD is authoritative for everything else (main warframes, weapons, parts).
    //
    // Strategy:
    //  1. Add all non-blueprint WFCD items (category ≠ "Blueprints" and
    //     unique_name doesn't start with /Lotus/Types/Recipes/)
    //  2. Add ALL ExportRecipes blueprint entries (no dedup needed — the map
    //     is keyed by unique_name so each entry appears only once)
    //  3. Add WFCD-only blueprints not covered by ExportRecipes (older content)
    //
    // This eliminates the "Dante Blueprint" duplicate: WFCD's recipe-path entry
    // is replaced by ExportRecipes' entry which matches the API path exactly.

    // ── Rebuild to eliminate cross-source blueprint duplicates ───────────────
    //
    // Root cause: WFCD stores the same blueprint at MULTIPLE paths (recipe path
    // + non-recipe path), causing it to appear in every category.
    //
    // Fix: ExportRecipes blueprints go in FIRST (authoritative API-matching
    // paths). WFCD blueprint items are then skipped if ExportRecipes already
    // has them by display name. WFCD non-blueprint items always go in.
    // ─────────────────────────────────────────────────────────────────────────

    let mut result: Vec<CatalogItem> = Vec::new();

    // Items whose base names can never have a real blueprint (Mods, Arcanes).
    // ExportRecipes sometimes contains phantom entries like "Ballistic Bullseye
    // Blueprint" even though mods cannot be crafted — we skip those here so
    // the inventory never shows a mod under the wrong name or category.
    let non_craftable_names: std::collections::HashSet<String> = items.iter()
        .filter(|i| i.category == "Mods" || i.category == "Arcanes")
        .map(|i| i.name.to_lowercase())
        .collect();

    // Phase 1: ExportRecipes blueprints (correct API paths, 1 per name)
    // Build a name→vaulted map from WFCD so blueprints inherit the correct vaulted status.
    // ExportRecipes has no vaulted field; WFCD does.  We look up by bp_name first, then
    // fall back to the base name without " Blueprint" (covers weapon/warframe entries).
    let wfcd_vaulted: std::collections::HashMap<String, Option<bool>> = items.iter()
        .map(|i| (i.name.to_lowercase(), i.vaulted))
        .collect();

    // Vaulted lookup helper: exact name → base without " Blueprint" → "X Prime" set entry.
    // WFCD's vaulted flag is most reliably set on the assembled warframe/weapon ("Mag Prime",
    // "Venato Prime") rather than on every individual component.  Falling back to the set entry
    // means components never lose the lock icon just because WFCD left their own field null.
    let prime_vaulted = |name: &str| -> Option<bool> {
        let n = name.to_lowercase();
        let base = n.strip_suffix(" blueprint").unwrap_or(&n).to_string();
        let prime_key = n.find("prime").map(|pos| n[..pos + 5].to_string());
        wfcd_vaulted.get(&n).and_then(|v| *v)
            .or_else(|| wfcd_vaulted.get(&base).and_then(|v| *v))
            .or_else(|| prime_key.as_deref().and_then(|pk| wfcd_vaulted.get(pk).and_then(|v| *v)))
    };

    let mut bp_names_added: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    for (bp_unique, (bp_name, bp_ducats)) in bp_names.iter() {
        // Skip phantom blueprint entries for mods/arcanes.
        // Strip the " Blueprint" suffix and check against the known mod names.
        let base = bp_name
            .strip_suffix(" Blueprint")
            .unwrap_or(bp_name)
            .to_lowercase();
        if non_craftable_names.contains(&base) { continue; }

        let n = bp_name.to_lowercase();
        if bp_names_added.insert(n.clone()) {
            let vaulted = prime_vaulted(bp_name);
            result.push(CatalogItem {
                unique_name:   bp_unique.clone(),
                name:          bp_name.clone(),
                category:      "Blueprints".to_string(),
                image_name:    None,
                vaulted,
                ducats:        *bp_ducats,
                mastery_req:   None,
                max_level_cap: None,
                fusion_limit:  None,
                masterable:    None,
                tradeable_wfm: None,
                source_type:   None,
            });
        }
    }

    // Phase 2: WFCD items — keep WFCD categories, only fix blueprint names.
    // Skip blueprints already covered by ExportRecipes or already added
    // (WFCD may store the same blueprint at multiple paths).
    for i in items.iter().filter(|i| !i.unique_name.contains("PvPVariant")) {
        let cat = fix_category(&i.name, &i.item_type, &i.product_category, &i.category, &i.unique_name);
        if cat == "Excluded" { continue; }
        let n = i.name.to_lowercase();
        if cat == "Blueprints"
            && !bp_names_added.insert(n) { continue; } // skip if already seen
        // Inherit vaulted from the prime set entry when WFCD left the component field null.
        let vaulted = i.vaulted.or_else(|| {
            if i.name.to_lowercase().contains("prime") { prime_vaulted(&i.name) } else { None }
        });
        result.push(CatalogItem {
            unique_name:   i.unique_name.clone(),
            name:          i.name.clone(),
            category:      cat,
            image_name:    i.image_name.clone(),
            vaulted,
            ducats:        i.ducats,
            mastery_req:   i.mastery_req,
            max_level_cap: catalogue_cap(corrections, i),
            fusion_limit:  i.fusion_limit,
            masterable:    mastery_rules::masterable(corrections.get(&i.unique_name), i.masterable, &i.unique_name),
            tradeable_wfm: None,
            source_type:   None,
        });
    }

    // Phase 3: WFCD-only blueprints NOT covered by ExportRecipes.
    for item in items.iter() {
        if !item.unique_name.starts_with("/Lotus/Types/Recipes/") { continue; }
        let n = item.name.to_lowercase();
        if !bp_names_added.insert(n) { continue; }
        let vaulted = item.vaulted.or_else(|| {
            if item.name.to_lowercase().contains("prime") { prime_vaulted(&item.name) } else { None }
        });
        result.push(CatalogItem {
            unique_name:   item.unique_name.clone(),
            name:          item.name.clone(),
            category:      "Blueprints".to_string(),
            image_name:    item.image_name.clone(),
            vaulted,
            ducats:        item.ducats,
            mastery_req:   item.mastery_req,
            max_level_cap: None,
            fusion_limit:  None,
            masterable:    None,
            tradeable_wfm: None,
            source_type:   None,
        });
    }

    // ── Corrections: remove Ignored items ────────────────────────────────────
    result.retain(|i| {
        corrections.get(&i.unique_name)
            .map(|c| c.category.as_deref() != Some("Ignored"))
            .unwrap_or(true)
    });

    apply_mastery_exclude(&mut result, corrections, &state.settings_path,
        &state.unique_quantities.lock().unwrap_or_else(|e| e.into_inner()));

    // ── Corrections: override name/category/tradeable_wfm ─────────────────────
    for item in result.iter_mut() {
        if let Some(c) = corrections.get(&item.unique_name) {
            if let Some(ref name) = c.name { item.name = name.clone(); }
            if let Some(ref cat) = c.category {
                if cat != "Ignored" { item.category = cat.clone(); }
            }
            if c.tradeable_wfm.is_some() { item.tradeable_wfm = c.tradeable_wfm; }
        }
    }

    // ── Phase 2.5: correction-only items (not in WFCD, have a name) ───────────
    {
        let covered: std::collections::HashSet<String> =
            result.iter().map(|i| i.unique_name.clone()).collect();
        for (path, c) in corrections.iter() {
            if covered.contains(path) { continue; }
            if c.category.as_deref() == Some("Ignored") { continue; }
            let name = match c.name.as_deref() {
                Some(n) if !n.is_empty() => n.to_string(),
                _ => continue,
            };
            let category = c.category.clone().unwrap_or_else(|| "Miscellaneous".to_string());
            result.push(CatalogItem {
                unique_name:   path.clone(),
                name,
                category,
                image_name:    None,
                vaulted:       None,
                ducats:        None,
                mastery_req:   None,
                max_level_cap: None,
                fusion_limit:  None,
                masterable:    None,
                tradeable_wfm: c.tradeable_wfm,
                source_type:   None,
            });
        }
    }

    // Virtual currency entries (tracked via memory scan, not in WFCD).
    for (path, name, img) in [
        ("/_currency/Endo",         "Endo",            "/endo.webp"),
        ("/_currency/Credits",      "Credits",         "/credits.webp"),
        ("/_currency/Platinum",     "Platinum",        "/platinum.webp"),
        ("/_currency/PlatinumGift", "Platinum (Gift)", "/platinum-gift.webp"),
    ] {
        result.push(CatalogItem {
            unique_name:   path.to_string(),
            name:          name.to_string(),
            category:      "Miscellaneous".to_string(),
            image_name:    Some(img.to_string()),
            vaulted:       None,
            ducats:        None,
            mastery_req:   None,
            max_level_cap: None,
            fusion_limit:  None,
            masterable:    None,
            tradeable_wfm: None,
            source_type:   None,
        });
    }

    // Phase 4: Path-inferred items — blob paths not covered by any catalog source.
    // Rule: last path segment ends with "Blueprint" → category Blueprints, name from camelCase parse.
    // These items are still tracked in the Unmatched Paths debug file (reason: "path_inferred").
    {
        let covered: std::collections::HashSet<String> = result.iter()
            .map(|i| i.unique_name.clone()).collect();
        let quantities = state.current_quantities.lock().unwrap_or_else(|e| e.into_inner());
        for path in quantities.keys() {
            if covered.contains(path) { continue; }
            let last = path.rsplit('/').next().unwrap_or(path.as_str());
            if last.ends_with("Blueprint") && path.contains("/Recipes/") {
                result.push(CatalogItem {
                    unique_name:   path.clone(),
                    name:          camel_to_words(last),
                    category:      "Blueprints".to_string(),
                    image_name:    None,
                    vaulted:       None,
                    ducats:        None,
                    mastery_req:   None,
                    max_level_cap: None,
                    fusion_limit:  None,
                    masterable:    None,
                    tradeable_wfm: None,
                    source_type:   None,
                });
            }
        }
    }

    // Final safety dedup by unique_name
    let mut seen_unique: std::collections::HashSet<String> = std::collections::HashSet::new();
    result.retain(|i| seen_unique.insert(i.unique_name.clone()));

    result
}

#[tracing::instrument(level = "debug", skip_all)]
#[tauri::command]
pub(crate) fn get_all_items(state: State<AppState>) -> Vec<CatalogItem> {
    get_all_items_inner(&state)
}

/// Return catalog items for the given unique-name paths plus all set-sibling items
/// (every item whose name shares the same "X Prime" prefix).  Used by the relic
/// overlay so it never needs the full 19 000-item catalog at startup.
#[tracing::instrument(level = "debug", skip_all)]
#[tauri::command]
pub(crate) fn get_items_by_paths(paths: Vec<String>, state: State<AppState>) -> Vec<CatalogItem> {
    let all = get_all_items_inner(&state);

    // Normalise: strip /Lotus/StoreItems/ so comparisons are consistent.
    let normalized: Vec<String> = paths.iter()
        .map(|p| p.replace("/Lotus/StoreItems/", "/Lotus/"))
        .collect();

    // Collect the prime-set prefixes of the directly-matched items (e.g. "Lex Prime").
    let prefixes: Vec<String> = all.iter()
        .filter(|i| {
            let norm = i.unique_name.replace("/Lotus/StoreItems/", "/Lotus/");
            normalized.contains(&norm) || paths.contains(&i.unique_name)
        })
        .filter_map(|i| prime_set_prefix(&i.name))
        .collect();

    // Keep an item if it was requested directly OR its name shares a set prefix.
    all.into_iter()
        .filter(|i| {
            let norm = i.unique_name.replace("/Lotus/StoreItems/", "/Lotus/");
            if normalized.contains(&norm) || paths.contains(&i.unique_name) {
                return true;
            }
            let iname = i.name.to_lowercase();
            prefixes.iter().any(|p| iname.starts_with(&p.to_lowercase()))
        })
        .collect()
}

#[tracing::instrument(level = "debug", skip_all)]
#[tauri::command]
pub(crate) fn get_current_quantities(state: State<AppState>) -> HashMap<String, i64> {
    let mut q = state.current_quantities.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let uq = state.unique_quantities.lock().unwrap_or_else(|e| e.into_inner());
    for (name, &qty) in uq.iter() {
        q.entry(name.clone()).or_insert(qty);
    }
    let mods = state.current_mods.lock().unwrap_or_else(|e| e.into_inner());
    for (path, mc) in mods.iter() {
        q.entry(path.clone()).or_insert(mc.total);
    }
    q
}

#[tauri::command]
pub(crate) fn get_player_name(state: State<AppState>) -> Option<String> {
    state.local_player_name.lock().ok().and_then(|name| name.clone())
}

#[tracing::instrument(level = "debug", skip_all)]
#[tauri::command]
pub(crate) fn get_current_crafting(state: State<AppState>) -> Vec<CraftingJob> {
    state.current_crafting.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Drop locations for parts the fetched data no longer locates, keyed by the
/// blueprint path a plan runs short of. Entries come from warframe-drop-data,
/// except those with a `note`, which were curated by hand.
const BUNDLED_DROP_LOCATIONS: &str = include_str!("../resources/drop_locations.json");

#[derive(serde::Deserialize)]
struct CuratedDropLocations {
    path: String,
    locations: Vec<wfcd::DropLocation>,
}

/// Runs on every load, so an edit to the table ships with the build and
/// needs no catalogue refetch.
pub(crate) fn patch_drop_locations(mut fetched: HashMap<String, Vec<wfcd::DropLocation>>) -> HashMap<String, Vec<wfcd::DropLocation>> {
    let curated: Vec<CuratedDropLocations> = serde_json::from_str(BUNDLED_DROP_LOCATIONS).expect("bundled drop_locations.json is valid");
    for entry in curated {
        fetched.entry(entry.path).or_insert(entry.locations);
    }
    fetched
}

#[tracing::instrument(level = "info", skip_all)]
#[tauri::command]
pub(crate) fn get_item_list_status(state: State<AppState>) -> serde_json::Value {
    let items = state.wfcd_items.lock().unwrap_or_else(|e| e.into_inner());
    let recipes = state.recipes.lock().unwrap_or_else(|e| e.into_inner());
    // Sample a few recipe keys for diagnostics
    let sample: Vec<&String> = recipes.keys().take(3).collect();
    serde_json::json!({
        "count": items.len(),
        "recipe_count": recipes.len(),
        "recipe_sample": sample,
    })
}

pub(crate) const CATALOGUE_CACHE: &str = "catalogue-v9.json";

/// Game updates land far more slowly than once a day, and a conditional GET
/// makes an unchanged catalogue nearly free anyway.
const CATALOGUE_TTL: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// Corrections that live in the code rather than in the payload, so they are
/// reapplied on every load and a new build never needs the cache cleared.
#[tracing::instrument(level = "info", skip_all)]
pub(crate) fn patch_catalogue_items(items: Vec<WfcdItem>, corrections: &HashMap<String, CorrectionEntry>) -> Vec<WfcdItem> {
    with_uncatalogued_masterables(dedup_known_aliases(
        items
            .into_iter()
            .map(|mut i| {
                i.name = patch_item_name(&i.unique_name, &i.name);
                i.category = patch_item_category(&i.name, &i.category, &i.unique_name);
                i
            })
            .collect(),
    ), corrections)
}

/// The Plexus has no WFCD entry. A masterable, named corrections row the
/// catalogue lacks joins the item list as a stand-in carrying the row's
/// name and category.
pub(crate) fn with_uncatalogued_masterables(mut items: Vec<WfcdItem>, corrections: &HashMap<String, CorrectionEntry>) -> Vec<WfcdItem> {
    let catalogued: std::collections::HashSet<&str> = items.iter().map(|i| i.unique_name.as_str()).collect();
    let mut table_only: Vec<WfcdItem> = corrections.values()
        .filter(|c| !catalogued.contains(c.path.as_str())
            && c.name.as_deref().is_some_and(|n| !n.is_empty())
            && mastery_rules::masterable(Some(c), None, &c.path) == Some(true))
        .map(|c| WfcdItem {
            unique_name: c.path.clone(),
            name: c.name.clone().unwrap_or_default(),
            category: c.category.clone().unwrap_or_default(),
            masterable: Some(true),
            ..Default::default()
        })
        .collect();
    table_only.sort_by(|a, b| a.unique_name.cmp(&b.unique_name));
    items.extend(table_only);
    items
}

#[tracing::instrument(level = "info", skip_all)]
#[tauri::command]
pub(crate) async fn fetch_item_list(state: State<'_, AppState>, force: Option<bool>) -> Result<usize, String> {
    let force = force.unwrap_or(false);
    let ttl = if force { std::time::Duration::ZERO } else { CATALOGUE_TTL };
    let (result, source, warning) = tauri::async_runtime::spawn_blocking(move || {
        cache::get_or_refresh(CATALOGUE_CACHE, ttl, |etag| wfcd::fetch_items(etag, force))
    })
    .await
    .map_err(|e| e.to_string())?;

    let result = result.ok_or_else(|| warning.unwrap_or_else(|| "catalogue unavailable".into()))?;
    // A fresh cache is the same payload `run()` already seeded the state with;
    // re-patching ~30k items and rewriting the inventory cache would be a no-op.
    if source == cache::Source::Fresh {
        return Ok(result.items.len());
    }
    Ok(apply_catalogue(&state, result))
}

/// Background-refresh entry point. `force` ignores both the cached copy's age
/// and its ETags, so the sources have to answer with a body.
pub(crate) fn refresh_catalogue(app: &tauri::AppHandle, force: bool) -> Result<(), String> {
    let ttl = if force { std::time::Duration::ZERO } else { CATALOGUE_TTL };
    let (result, source, warning) =
        cache::get_or_refresh(CATALOGUE_CACHE, ttl, |etag| wfcd::fetch_items(etag, force));
    match result {
        // The state already holds a fresh cache's payload (seeded by `run()` or
        // by whichever refresh stored it), so only new data is worth applying.
        Some(_) if warning.is_none() && source == cache::Source::Fresh => Ok(()),
        Some(result) if warning.is_none() => {
            let state = app.state::<AppState>();
            let running = state.monitor_active.load(std::sync::atomic::Ordering::SeqCst);
            let before = if running { state.wfcd_items.lock().unwrap_or_else(|e| e.into_inner()).clone() } else { Vec::new() };
            let extra_before = state.extra_names.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let count = apply_catalogue(&state, result);
            tracing::info!(items = count, "catalogue refreshed in background");
            let restart = monitor_needs_restart(
                running,
                (&before, &extra_before),
                (&state.wfcd_items.lock().unwrap_or_else(|e| e.into_inner()), &state.extra_names.lock().unwrap_or_else(|e| e.into_inner())),
            );
            // Leave the monitor stopped if the user stopped it while the catalogue was applied.
            if restart && state.monitor_active.load(std::sync::atomic::Ordering::SeqCst) {
                crate::monitor::end_monitor_run(&state.monitor_active, &state.monitor_generation);
                match crate::launch_monitor(app, &state) {
                    Ok(()) => tracing::info!(items = count, "monitor restarted on the refreshed item list"),
                    Err(e) => tracing::warn!("monitor stopped: restart after the catalogue refresh failed: {e}"),
                }
            }
            let _ = app.emit(events::CATALOGUE_UPDATED, count);
            Ok(())
        }
        _ => Err(warning.unwrap_or_else(|| "catalogue unavailable".into())),
    }
}

/// A running monitor matches against the names it started with, from the item
/// list and from DE's export, so it needs a restart to see a name a refresh
/// added or changed.
fn monitor_needs_restart(
    running: bool,
    before: (&[WfcdItem], &HashMap<String, String>),
    after: (&[WfcdItem], &HashMap<String, String>),
) -> bool {
    let names = |(items, extra): (&[WfcdItem], &HashMap<String, String>)| -> std::collections::BTreeSet<(String, String)> {
        items.iter().map(|i| (i.unique_name.clone(), i.name.clone())).chain(extra.iter().map(|(p, n)| (p.clone(), n.clone()))).collect()
    };
    running && names(before) != names(after)
}

#[tracing::instrument(level = "info", skip_all)]
fn apply_catalogue(state: &AppState, result: wfcd::FetchResult) -> usize {
    let count = result.items.len();
    let recipes = mastery_recipe::with_correction_names(mastery_recipe::normalize_recipes(result.recipes), &state.corrections);
    let deduped = patch_catalogue_items(result.items, &state.corrections);

    // Write names and level caps into inventory_state_cache.json so they are
    // available at startup without requiring wfcd_items to be loaded first.
    let _ = persist_inventory_state_cache(&state.inventory_state_cache_path, |inv| {
        for item in deduped.iter().filter(|i| i.fusion_limit.is_some() || i.max_level_cap.is_some() || {
            let cat = fix_category(&i.name, &i.item_type, &i.product_category, &i.category, &i.unique_name);
            matches!(cat.as_str(), "Warframes" | "Primary" | "Secondary" | "Melee"
                                 | "Companions" | "Archwing" | "Operator Weapons")
        }) {
            let entry = inv.items.entry(item.unique_name.clone())
                .or_insert_with(|| CachedItem { unique_name: item.unique_name.clone(), ..Default::default() });
            if entry.name.is_empty() { entry.name = item.name.clone(); }
            let cat = fix_category(&item.name, &item.item_type, &item.product_category, &item.category, &item.unique_name);
            let levelable = item.max_level_cap.is_some() || matches!(cat.as_str(),
                "Warframes" | "Primary" | "Secondary" | "Melee"
                | "Companions" | "Archwing" | "Operator Weapons");
            if levelable {
                entry.max_level_cap = Some(mastery_rules::rank_cap(state.corrections.get(&item.unique_name), &item.unique_name, item.max_level_cap));
            }
        }
    });

    *state.wfcd_items.lock().unwrap_or_else(|e| e.into_inner()) = deduped;
    *state.recipe_consumers.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(mastery_recipe::recipe_consumers(&recipes));
    *state.recipes.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(recipes);
    *state.relic_drops.lock().unwrap_or_else(|e| e.into_inner()) = result.relic_drops;
    *state.drop_locations.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(patch_drop_locations(result.drop_locations));
    *state.relic_rewards.lock().unwrap_or_else(|e| e.into_inner()) = result.relic_rewards;
    *state.blueprint_to_result.lock().unwrap_or_else(|e| e.into_inner()) = result.blueprint_names;
    *state.extra_names.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(result.extra_names);
    if !result.weapon_dispositions.is_empty() {
        *state.weapon_dispositions.lock().unwrap_or_else(|e| e.into_inner()) = result.weapon_dispositions;
    }
    if !result.syndicate_catalog.is_empty() {
        *state.syndicate_catalog.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(result.syndicate_catalog);
    }
    count
}

// ─── Foundry / Recipes ────────────────────────────────────────────────────────

/// Founders-program items (closed November 2013) — permanently unobtainable by
/// anyone, unlike every other category below which remains acquirable today.
const FOUNDERS_ITEMS: [&str; 3] = [
    "/Lotus/Powersuits/Excalibur/ExcaliburPrime",
    "/Lotus/Weapons/Tenno/Pistol/LatoPrime",
    "/Lotus/Weapons/Tenno/Melee/LongSword/SkanaPrime",
];
fn acquired_source_label(name: &str, path: &str) -> &'static str {
    if FOUNDERS_ITEMS.contains(&path) { return "founders"; }
    if name.ends_with(" Prisma") || name.starts_with("Prisma ") { return "baro"; }
    if name.ends_with(" Wraith") || name.ends_with(" Vandal") || name.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("mk1-")) { return "event"; }
    if name.starts_with("Coda ") { return "duviri"; }
    if path.contains("/ZawWeapon") || path.contains("Zaw/") { return "zaw"; }
    if path.contains("/Amp/") { return "amp"; }
    "acquired"
}

/// Returns all items that have a crafting recipe (for the Foundry search list).
#[tracing::instrument(level = "debug", skip_all)]
#[tauri::command]
pub(crate) fn get_craftable_items(state: State<AppState>) -> Vec<CatalogItem> {
    // Collect recipe keys first, drop the lock, then lock items separately
    // to avoid holding two locks simultaneously (prevents potential deadlock
    // with fetch_item_list which locks in the opposite order).
    let recipe_keys: std::collections::HashSet<String> = {
        let recipes = state.recipes.lock().unwrap_or_else(|e| e.into_inner());
        recipes.keys().cloned().collect()
    };
    let items = state.wfcd_items.lock().unwrap_or_else(|e| e.into_inner());
    let corrections = &state.corrections;

    let mut result: Vec<CatalogItem> = items.iter()
        .filter(|i| recipe_keys.contains(&i.unique_name) && !i.unique_name.contains("PvPVariant"))
        .filter_map(|i| {
            let mut cat = fix_category(&i.name, &i.item_type, &i.product_category, &i.category, &i.unique_name);
            let mut name = i.name.clone();
            if let Some(c) = corrections.get(&i.unique_name) {
                if c.category.as_deref() == Some("Ignored") { return None; }
                if let Some(ref cn) = c.name { name = cn.clone(); }
                if let Some(ref cc) = c.category { cat = cc.clone(); }
            }
            if cat == "Excluded" { return None; }
            Some(CatalogItem {
                unique_name:   i.unique_name.clone(),
                name,
                category:      cat,
                image_name:    i.image_name.clone(),
                vaulted:       i.vaulted,
                ducats:        i.ducats,
                mastery_req:   i.mastery_req,
                max_level_cap: catalogue_cap(corrections, i),
                fusion_limit:  i.fusion_limit,
                masterable:    mastery_rules::masterable(corrections.get(&i.unique_name), i.masterable, &i.unique_name),
                tradeable_wfm: None,
                source_type:   None,
            })
        })
        .collect();

    // Corrections-only items (not in WFCD) that have a craftable recipe
    let covered: std::collections::HashSet<String> = result.iter().map(|i| i.unique_name.clone()).collect();
    for (path, c) in corrections.iter() {
        if covered.contains(path) { continue; }
        if !recipe_keys.contains(path) { continue; }
        if c.category.as_deref() == Some("Ignored") { continue; }
        let name = match c.name.as_deref() {
            Some(n) if !n.is_empty() => n.to_string(),
            _ => continue,
        };
        let category = c.category.clone().unwrap_or_else(|| "Miscellaneous".to_string());
        result.push(CatalogItem {
            unique_name:   path.clone(),
            name,
            category,
            image_name:    None,
            vaulted:       None,
            ducats:        None,
            mastery_req:   None,
            max_level_cap: None,
            fusion_limit:  None,
            masterable:    None,
            tradeable_wfm: c.tradeable_wfm,
            source_type:   None,
        });
    }

    // Non-recipe weapon items — acquired in-game (Wraith, Vandal, Prisma, Coda, Zaw, Amp, etc.)
    let weapon_cats: [&str; 5] = ["Primary", "Secondary", "Melee", "Archwing", "Operator Weapons"];
    let covered: std::collections::HashSet<String> = result.iter().map(|i| i.unique_name.clone()).collect();
    for i in items.iter() {
        if i.unique_name.contains("PvPVariant") { continue; }
        let mut cat = fix_category(&i.name, &i.item_type, &i.product_category, &i.category, &i.unique_name);
        if !weapon_cats.contains(&cat.as_str()) && !FOUNDERS_ITEMS.contains(&i.unique_name.as_str()) { continue; }
        if covered.contains(&i.unique_name) { continue; }
        let mut name = i.name.clone();
        if let Some(c) = corrections.get(&i.unique_name) {
            if c.category.as_deref() == Some("Ignored") { continue; }
            if let Some(ref cn) = c.name { name = cn.clone(); }
            if let Some(ref cc) = c.category { cat = cc.clone(); }
        }
        if cat == "Excluded" { continue; }
        let source = acquired_source_label(&name, &i.unique_name);
        result.push(CatalogItem {
            unique_name:   i.unique_name.clone(),
            name,
            category:      cat,
            image_name:    i.image_name.clone(),
            vaulted:       i.vaulted,
            ducats:        i.ducats,
            mastery_req:   i.mastery_req,
            max_level_cap: catalogue_cap(corrections, i),
            fusion_limit:  i.fusion_limit,
            masterable:    mastery_rules::masterable(corrections.get(&i.unique_name), i.masterable, &i.unique_name),
            tradeable_wfm: None,
            source_type:   Some(source.to_string()),
        });
    }

    drop(items);
    apply_mastery_exclude(&mut result, corrections, &state.settings_path,
        &state.unique_quantities.lock().unwrap_or_else(|e| e.into_inner()));
    result
}

/// Returns the recipe component tree for a single item (empty vec = not found).
/// Returns Vec instead of Option to avoid Tauri serialization edge cases.
#[tracing::instrument(level = "debug", skip_all)]
#[tauri::command]
pub(crate) fn get_recipe(state: State<AppState>, unique_name: String) -> Vec<RecipeComponent> {
    let recipes = state.recipes.lock().unwrap_or_else(|e| e.into_inner());
    recipes.get(&unique_name).cloned().unwrap_or_default()
}

#[tracing::instrument(level = "debug", skip_all)]
#[tauri::command]
pub(crate) fn get_recipes_bulk(state: State<AppState>, unique_names: Vec<String>) -> HashMap<String, Vec<RecipeComponent>> {
    let recipes = state.recipes.lock().unwrap_or_else(|e| e.into_inner());
    unique_names.into_iter()
        .map(|name| {
            let r = recipes.get(&name).cloned().unwrap_or_default();
            (name, r)
        })
        .collect()
}

/// Returns the relic drop map: component unique_name → relic unique_names.
#[tracing::instrument(level = "debug", skip_all)]
#[tauri::command]
pub(crate) fn get_relic_drops(state: State<AppState>) -> HashMap<String, Vec<String>> {
    state.relic_drops.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// WFCD has a recurring bug where dual-pistol component weapons get the parent's
/// name prepended. These overrides replace the bad names with the correct ones.
pub(crate) fn sanitize_chat_item_name(s: &str) -> String {
    // Warframe's chat item links embed rank pips and other glyphs as Private Use Area
    // codepoints (U+E000–U+F8FF). Preserve their count as the item's visible rank.
    let rank = s.chars().filter(|&c| ('\u{E000}'..='\u{F8FF}').contains(&c)).count();
    let clean = s.chars()
        .filter(|&c| !('\u{E000}'..='\u{F8FF}').contains(&c) && !c.is_control())
        .collect::<String>()
        .trim()
        .to_string();
    if rank > 0 { format!("{clean} (R{rank})") } else { clean }
}

fn patch_item_name(unique_name: &str, name: &str) -> String {
    match unique_name {
        "/Lotus/Weapons/Tenno/Pistols/Magnum/Magnum"                    => "Magnus".into(),
        "/Lotus/Weapons/Tenno/Pistols/PrimeMagnus/PrimeMagnusWeapon"    => "Magnus Prime".into(),
        "/Lotus/Weapons/Tenno/Pistol/BroncoPrime"                       => "Bronco Prime".into(),
        "/Lotus/Weapons/Tenno/Pistols/PrimeLex/PrimeLex"                => "Lex Prime".into(),
        "/Lotus/Weapons/Tenno/Pistols/PrimeVasto/PrimeVastoPistol"      => "Vasto Prime".into(),
        "/Lotus/Weapons/Tenno/Melee/Swords/KatanaAndWakizashi/Katana"   => "Dragon Nikana".into(),
        "/Lotus/Types/Recipes/Weapons/WeaponParts/WarBlade"             => "Broken War Blade".into(),
        "/Lotus/Types/Recipes/Weapons/WeaponParts/WarHilt"              => "Broken War Hilt".into(),
        "/Lotus/Types/Recipes/Weapons/WeaponParts/ArchHeavyPistolsBarrel"    => "Dual Decurion Barrel".into(),
        "/Lotus/Types/Recipes/Weapons/WeaponParts/ArchHeavyPistolsReceiver"  => "Dual Decurion Receiver".into(),
        _ => name.to_string(),
    }
}

fn patch_item_category(name: &str, category: &str, unique_name: &str) -> String {
    if unique_name.contains("/Recipes/") {
        return if name.contains("Blueprint") { "Blueprints".to_string() } else { "Parts".to_string() };
    }
    if name.contains("Blueprint") { "Blueprints".to_string() } else { category.to_string() }
}

/// Remove known duplicate entries caused by the game listing the same warframe under
/// two name orderings (e.g. "Orion & Sirius" vs "Sirius & Orion").
/// Extend this list whenever DE adds another dual-character warframe with swapped names.
fn dedup_known_aliases(mut items: Vec<WfcdItem>) -> Vec<WfcdItem> {
    // Each tuple: (alias to drop, canonical name to keep)
    const ALIASES: &[(&str, &str)] = &[
        ("Orion & Sirius",           "Sirius & Orion"),
        ("Orion & Sirius Blueprint", "Sirius & Orion Blueprint"),
    ];
    for (alias, canonical) in ALIASES {
        let has_canonical = items.iter().any(|i| i.name == *canonical);
        if has_canonical {
            items.retain(|i| &i.name.as_str() != alias);
        }
    }
    items
}

#[cfg(test)]
mod apply_mastery_exclude_tests {
    use super::*;
    use crate::mastery_rules::Unobtainable;

    const EXCALIBUR: &str = "/Lotus/Powersuits/Excalibur/Excalibur";
    const PRIME: &str = "/Lotus/Powersuits/Excalibur/ExcaliburPrime";

    #[test]
    fn an_excluded_item_leaves_the_catalogue_unless_it_is_owned() {
        let (_dir, settings) = crate::cache::test_scratch("catalogue-mastery-exclude");
        let corrections = HashMap::from([(PRIME.to_string(), CorrectionEntry {
            path: PRIME.into(), unobtainable: Some(Unobtainable::Founders), ..Default::default()
        })]);
        for (founders, owned, expected) in [
            (true, 0, vec![EXCALIBUR]),
            (true, 1, vec![PRIME, EXCALIBUR]),
            (false, 0, vec![PRIME, EXCALIBUR]),
        ] {
            std::fs::write(&settings, format!(r#"{{"masteryExclude":{{"founders":{founders}}}}}"#)).expect("scratch file is writable");
            let mut items: Vec<CatalogItem> = [PRIME, EXCALIBUR].map(|path| CatalogItem {
                unique_name: path.into(), name: path.into(), category: "Warframes".into(), image_name: None,
                vaulted: None, ducats: None, mastery_req: None, max_level_cap: None, fusion_limit: None,
                masterable: None, tradeable_wfm: None, source_type: None,
            }).into();
            apply_mastery_exclude(&mut items, &corrections, &settings, &HashMap::from([(PRIME.to_string(), owned)]));
            assert_eq!(items.iter().map(|i| i.unique_name.as_str()).collect::<Vec<_>>(), expected, "founders {founders}, owned {owned}");
        }
    }
}

#[cfg(test)]
mod acquired_source_label_tests {
    use super::*;

    #[test]
    fn founders_items_are_labelled_founders_not_generic_acquired() {
        for path in FOUNDERS_ITEMS {
            assert_eq!(acquired_source_label("doesn't matter", path), "founders");
        }
    }

    #[test]
    fn non_founders_weapons_still_resolve_existing_labels() {
        assert_eq!(acquired_source_label("Soma Prisma", "/Lotus/Weapons/Grineer/SomaPrisma"), "baro");
        assert_eq!(acquired_source_label("Braton Vandal", "/Lotus/Weapons/Corpus/BratonVandal"), "event");
        assert_eq!(acquired_source_label("Mk1-Braton", "/Lotus/Weapons/MK1Series/MK1Braton"), "event");
        assert_eq!(acquired_source_label("Coda Broadblade", "/Lotus/Weapons/Tenno/CodaBroadblade"), "duviri");
        assert_eq!(acquired_source_label("Plinx", "/Lotus/Weapons/Tenno/ZawWeapon/Plinx"), "zaw");
        assert_eq!(acquired_source_label("Mote Prism", "/Lotus/Weapons/Tenno/Amp/MotePrism"), "amp");
        assert_eq!(acquired_source_label("Some Other Weapon", "/Lotus/Weapons/Other/Weapon"), "acquired");
    }
}

#[cfg(test)]
mod catalogue_cap_tests {
    use super::*;

    fn wfcd(path: &str, masterable: Option<bool>) -> WfcdItem {
        WfcdItem { unique_name: path.into(), masterable, ..Default::default() }
    }

    #[test]
    fn a_masterable_table_row_the_catalogue_lacks_joins_it_once_with_its_name() {
        const PLEXUS: &str = "/Lotus/Types/Game/CrewShip/RailJack/DefaultHarness";
        const NEGATOR: &str = "/Lotus/Types/Recipes/Components/VorBoltRemoverFakeItem";
        const VOIDRIG: &str = "/Lotus/Powersuits/EntratiMech/NechroTech";
        let row = |path: &str, name: &str, masterable| (path.to_string(), CorrectionEntry {
            path: path.into(), name: Some(name.into()), category: Some("Railjack".into()), masterable, ..Default::default()
        });
        let corrections = [row(PLEXUS, "Plexus", Some(true)), row(NEGATOR, "Ascaris Negator", None), row(VOIDRIG, "Voidrig", Some(true))].into();
        let items = with_uncatalogued_masterables(vec![wfcd(VOIDRIG, Some(true))], &corrections);
        let listed: Vec<_> = items.iter().map(|i| (i.unique_name.as_str(), i.name.as_str(), i.category.as_str(), i.masterable)).collect();
        assert_eq!(listed, [(VOIDRIG, "", "", Some(true)), (PLEXUS, "Plexus", "Railjack", Some(true))]);
    }

    #[test]
    fn masterable_items_without_a_wfcd_cap_get_their_rank_cap() {
        let none = HashMap::new();
        // WFCD marks prisms not masterable.
        let prism = wfcd("/Lotus/Weapons/Sentients/OperatorAmplifiers/Set1/Barrel/SentAmpSet1BarrelPartA", Some(false));
        let chamber = wfcd("/Lotus/Weapons/SolarisUnited/Secondary/SUModularSecondarySet1/Barrel/SUModularSecondaryBarrelAPart", Some(true));
        let voidrig = wfcd("/Lotus/Powersuits/EntratiMech/NechroTech", Some(true));
        let ferrite = wfcd("/Lotus/Types/Items/MiscItems/Ferrite", None);
        assert_eq!(catalogue_cap(&none, &prism), Some(30));
        assert_eq!(catalogue_cap(&none, &chamber), Some(30));
        assert_eq!(catalogue_cap(&none, &voidrig), Some(40));
        assert_eq!(catalogue_cap(&none, &ferrite), None);
    }
}

#[cfg(test)]
mod monitor_restart_tests {
    use super::*;

    fn item(path: &str, name: &str) -> WfcdItem {
        WfcdItem { unique_name: path.into(), name: name.into(), ..Default::default() }
    }

    #[test]
    fn a_changed_item_list_restarts_only_a_running_monitor() {
        let before = vec![item("/Lotus/A", "Alpha"), item("/Lotus/B", "Beta")];
        let added = vec![item("/Lotus/A", "Alpha"), item("/Lotus/B", "Beta"), item("/Lotus/C", "Gamma")];
        let renamed = vec![item("/Lotus/A", "Alpha"), item("/Lotus/B", "Beta Prime")];
        let reordered = vec![item("/Lotus/B", "Beta"), item("/Lotus/A", "Alpha")];
        let none = HashMap::new();

        assert!(monitor_needs_restart(true, (&before, &none), (&added, &none)));
        assert!(monitor_needs_restart(true, (&before, &none), (&renamed, &none)));
        assert!(!monitor_needs_restart(false, (&before, &none), (&added, &none)));
        assert!(!monitor_needs_restart(false, (&before, &none), (&renamed, &none)));
        assert!(!monitor_needs_restart(true, (&before, &none), (&before, &none)));
        assert!(!monitor_needs_restart(true, (&before, &none), (&reordered, &none)));
    }

    #[test]
    fn names_learned_only_from_des_export_restart_a_running_monitor() {
        let items = vec![item("/Lotus/A", "Alpha")];
        let none = HashMap::new();
        let learned = HashMap::from([("/Lotus/Upgrades/Mods/Pistol/WeaponTauDamageMod".to_string(), "Sensate Shot".to_string())]);

        assert!(monitor_needs_restart(true, (&items, &none), (&items, &learned)));
        assert!(!monitor_needs_restart(true, (&items, &learned), (&items, &learned)));
    }
}

#[cfg(test)]
mod drop_location_tests {
    use super::*;
    use crate::wfcd::DropLocation;

    const FOLLIE_BP: &str = "/Lotus/Types/Recipes/WarframeRecipes/FollieBlueprint";
    const FOLLIE_CHASSIS_BP: &str = "/Lotus/Types/Recipes/WarframeRecipes/FollieChassisBlueprint";

    #[test]
    fn curated_locations_fill_only_what_fetched_data_leaves_unlocated() {
        let fetched = vec![DropLocation { location: "Earth/Mantle (Capture)".into(), chance: Some(7.5) }];
        let merged = patch_drop_locations([(FOLLIE_BP.to_string(), fetched.clone())].into());
        assert_eq!(merged[FOLLIE_BP], fetched);
        assert_eq!(merged[FOLLIE_CHASSIS_BP].first().map(|d| (d.location.as_str(), d.chance)), Some(("Venus/Vesper Relay (Follie's Hunt), Rotation A", Some(5.0))));
    }

    #[test]
    fn bundled_drop_locations_parse_and_hand_entries_cite_a_source() {
        let entries: Vec<serde_json::Value> = serde_json::from_str(BUNDLED_DROP_LOCATIONS).expect("bundled drop_locations.json is valid");
        for entry in &entries {
            let path = entry["path"].as_str().expect("every entry has a path");
            assert!(entry["locations"].as_array().is_some_and(|l| !l.is_empty()), "{path} lists no location");
            // Cinta and Feverspine are absent from warframe-drop-data.
            if path.contains("DaxDuviriAsymmetricalLongBow") || path.contains("HoverboardInfestedB") {
                assert!(entry["note"].as_str().is_some_and(|n| !n.is_empty()), "{path} has no source note");
            }
        }
    }
}
