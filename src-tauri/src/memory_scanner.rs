use memchr::memmem;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::HashMap;
use tracing::debug;
use tracing::{info, warn};

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct ModCount {
    /// Total copies owned (all ranks combined)
    pub total: i64,
    /// rank (0 = unranked) → count at that rank
    pub by_rank: HashMap<u8, i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BlobRivenStat {
    pub tag:   String,
    pub value: i64,
}

/// Which stage of unlocking a riven is at. Matches warframe.market terminology.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum RivenState {
    /// From RawUpgrades — only the weapon type (Rifle/Pistol/Melee…) is visible.
    Unrevealed,
    /// From Upgrades with a `challenge` fingerprint but no `compat` — challenge is visible
    /// but not yet completed; weapon has not been assigned.
    Revealed,
    /// From Upgrades with a `compat` — weapon assigned, stats fully visible.
    #[default]
    Unlocked,
}

/// One owned riven mod (unrevealed, revealed, or fully unlocked).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlobRivenEntry {
    /// MongoDB ObjectId hex string (empty for unrevealed stacks).
    pub item_id:  String,
    /// Lotus path, e.g. /Lotus/Upgrades/Mods/Randomized/LotusMeleeRandomModRare
    pub item_type: String,
    /// Which stage this riven is at (unrevealed / revealed / unlocked).
    /// Old cache entries without this field default to Unlocked.
    #[serde(default)]
    pub riven_state: RivenState,
    /// Weapon unique_name from `compat` field. Only present for Unlocked rivens.
    pub compat:   Option<String>,
    /// Challenge path from fingerprint. Only present for Revealed rivens.
    /// e.g. "/Lotus/Types/Challenges/HighExterminationUndetected"
    #[serde(default)]
    pub challenge_type: Option<String>,
    /// Complication path. e.g. "/Lotus/Types/Challenges/Complications/SoloPlayer"
    #[serde(default)]
    pub challenge_complication: Option<String>,
    /// MR required to equip.
    pub lvl_req:  Option<u32>,
    /// Polarity slot (AP_ATTACK, AP_DEFENSE, etc.).
    pub polarity: Option<String>,
    pub buffs:    Vec<BlobRivenStat>,
    pub curses:   Vec<BlobRivenStat>,
    /// Current mod level (rank).
    pub mod_rank: u8,
    /// >1 for stacked unrevealed rivens of the same type.
    pub count:    u32,
    /// Number of times this riven has been re-rolled (Kuva spent). 0 = never rolled.
    #[serde(default)]
    pub rerolls:  u32,
    /// Generated riven mod name (e.g. "cronitron"). Computed from buffs at parse time.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mod_name: String,
}

#[derive(Debug, Serialize, Clone)]
pub struct PendingRecipe {
    pub unique_name: String,
    /// Unix timestamp in milliseconds when the craft completes
    pub completion_ms: i64,
}

/// One Archon Shard socketed into a Warframe.
/// `upgrade_type` is the effect path (e.g. `.../ArchonCrystalUpgradeWarframeEnergyMax`).
/// `color` is the raw string value from the JSON (e.g. `"ACC_CRIMSON"`, `"ACC_AZURE_TAUFORGED"`).
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ArchonShard {
    pub upgrade_type: String,
    pub color: String,
}

// ─── Blob inventory types ─────────────────────────────────────────────────────

/// Parsed representation of an Actual_inventory_FULL_ACCOUNT blob.
/// Single authoritative source for all inventory data.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BlobInventory {
    pub credits:         i64,
    pub endo:            i64,
    pub platinum:        i64,
    pub free_platinum:   i64,
    pub mastery_level:   u32,
    pub unique_items:    Vec<BlobUniqueEntry>,
    pub stackable_items: Vec<BlobStackableEntry>,
    /// Aggregated from RawUpgrades (unranked) + Upgrades (ranked).
    pub mods:            HashMap<String, ModCount>,
    /// FlavourItems — glyphs, palettes, emotes, titles, ship skins. Path → occurrence count.
    pub flavour_items:   HashMap<String, i64>,
    /// WeaponSkins — sigils and cosmetic weapon overlays. Path → occurrence count.
    pub weapon_skins:    HashMap<String, i64>,
    /// XPInfo: affinity per equipment type. `None` when the section was not an
    /// array; an empty array is a real zero.
    pub mastery_xp:      Option<HashMap<String, i64>>,
    /// PlayerSkills: Intrinsic ranks (`LPS_*`) and banked points (`LPP_*`)
    /// under the game's own field names. `None` when the section was not an
    /// object, while an empty object is a real zero everywhere.
    pub player_skills:   Option<HashMap<String, i64>>,
    /// Missions: completion counts per node key. `None` when the section was
    /// not an array. An empty array is a real zero and stays `Some`.
    pub missions:        Option<HashMap<String, BlobMission>>,
    /// Affiliations: standing and rank per syndicate tag. `None` when the
    /// section was not an array. A syndicate the player never touched has
    /// no entry, so absence in a present array means zero standing.
    pub affiliations:    Option<HashMap<String, BlobAffiliation>>,
    pub pending_recipes: Vec<BlobPendingRecipe>,
    /// Warframe paths fed to Helminth (InfestedFoundry.ConsumedSuits).
    pub consumed_suits:  Vec<String>,
    /// All owned riven mods (veiled and revealed).
    pub rivens:          Vec<BlobRivenEntry>,
    /// True Kubrows and Kavats (not Infested Vulpaphyla/Predasite) with their raw
    /// appearance Details, extracted from the KubrowPets array.
    #[serde(default)]
    pub companions:      Vec<BlobCompanionEntry>,
    /// Top-level JSON keys present in the blob — used to detect front-truncated captures.
    #[serde(default)]
    pub sections:        Vec<String>,
    /// Hash of the parsed inventory content (0 = unknown). Lets the monitor skip a
    /// blob identical to the one it already applied.
    #[serde(default)]
    pub content_hash:    u64,
}

impl BlobInventory {
    /// Deterministic hash of everything except `content_hash` itself. Goes through
    /// `serde_json::Value` (sorted maps) so HashMap iteration order can't change it.
    /// Returns 0 if serialization fails, which callers treat as "never equal".
    pub fn compute_content_hash(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut copy = self.clone();
        copy.content_hash = 0;
        let bytes = match serde_json::to_value(&copy).and_then(|v| serde_json::to_vec(&v)) {
            Ok(b) => b,
            Err(_) => return 0,
        };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut h);
        h.finish().max(1)
    }
}

/// One owned unique item (warframe, weapon, companion, archwing, amp, mech).
/// Multiple entries with the same item_type = multiple owned copies.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlobUniqueEntry {
    pub item_type:     String,
    pub section:       String,
    pub polarized:     u32,
    /// For gilded modular items (Amps, Kitguns, Zaws) XP resets to 0 on gilding,
    /// so this reflects post-gild progress.
    pub xp:            i64,
    /// Player-assigned name (set when an item is gilded in the Foundry).
    pub item_name:     Option<String>,
    pub pet_name:      Option<String>,
    pub focus_lens:    Option<String>,
    pub archon_shards: Vec<ArchonShard>,
    /// Component paths for modular items (Amps, Kitguns, Zaws).
    /// Populated from the blob's `ModularParts` array.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modular_parts: Vec<String>,
}
/// One `Missions` entry. `Completes` counts every clear of the node across
/// modes, so a node first cleared on the Steel Path counts as cleared on the
/// normal chart too. `Tier` is null on most entries and 1, 2 or 8 on the
/// rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobMission {
    pub completes: u32,
    pub tier:      Option<u32>,
}

impl BlobMission {
    /// On a verified account every node and junction cleared on the Steel
    /// Path carried tier 1 and every other one carried null.
    // TODO: bits 2 and 8 are not understood.
    pub fn steel_path_cleared(&self) -> bool {
        self.tier.is_some_and(|tier| tier & 1 != 0)
    }
}

/// One `Affiliations` entry. `Title` is the rank; it is absent at rank 0
/// and negative for a syndicate the player has been demoted by, where
/// `Standing` is negative too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobAffiliation {
    pub standing: i64,
    pub title:    i32,
}

/// A stackable item: resource, blueprint, relic, Ayatan sculpture, etc.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlobStackableEntry {
    pub item_type:  String,
    pub item_count: i64,
    /// Ayatan sockets (FusionTreasures only).
    pub sockets:    Option<i64>,
}

/// Active Foundry crafting job parsed from PendingRecipes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlobPendingRecipe {
    pub item_type:     String,
    pub completion_ms: i64,
}

/// One owned Kubrow, Kavat, Vulpaphyla, or Predasite — all four share the same
/// `KubrowPets` blob array (Infested Vulpaphyla/Predasite under `/Lotus/Types/
/// Friendly/Pets/CreaturePets/...`, true Kubrow/Kavat under `/Lotus/Types/Game/
/// {KubrowPet,CatbrowPet}/...`); species classification happens downstream in
/// `companions::resolve_companion`, not here.
///
/// `details` is kept as the raw, unmodified `Details` sub-object. The real field
/// names for appearance traits (size, body type, colors, pattern, eyes, head/tail
/// for Kavats, gender) are NOT confirmed anywhere — no sample blob or API response
/// with a live companion has been captured yet, and no public documentation of this
/// nested schema exists. Only `Details.Name` (the player-given nickname) is
/// verified real. Resolution into display fields happens downstream in
/// `companions.rs` against a best-guess candidate key list, so a wrong guess can be
/// corrected there without touching this parser. Keeping the raw value here also
/// lets a debug capture dump exactly what DE actually sends.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlobCompanionEntry {
    /// Breed path, e.g. /Lotus/Types/Game/KubrowPet/AdventurerKubrowPetPowerSuit.
    pub item_type: String,
    /// Player-given nickname (Details.Name) — verified real field.
    pub pet_name:  Option<String>,
    /// Raw Details object, unresolved.
    pub details:   serde_json::Value,
}

fn digits_end(data: &[u8], start: usize) -> usize {
    let mut i = start;
    while i < data.len() && data[i].is_ascii_digit() { i += 1; }
    i
}

/// Finds the session accountId and nonce the game keeps after login, either as
/// the login response JSON (`"id":"<24 hex>"` near `"Nonce":<digits>`) or as
/// the URL-encoded request form (`accountId=<24 hex>&nonce=<digits>`).
///
/// The login response has carried `Nonce` on either side of `id`: in December
/// 2026 it sat about 900 bytes ahead of it.
pub fn scan_auth_credentials(data: &[u8]) -> Option<(String, String)> {
    let id_key = b"\"id\":\"";
    let nonce_key = b"\"Nonce\":";
    for next in memmem::find_iter(data, id_key) {
        let id_start = next + id_key.len();
        let id_slice = &data[id_start..id_start.saturating_add(26).min(data.len())];
        let close = id_slice.iter().position(|&b| b == b'"').unwrap_or(0);
        if close != 24 { continue; }
        let id_bytes = &id_slice[..24];
        if !id_bytes.iter().all(|&b| b.is_ascii_hexdigit()) { continue; }
        let account_id = std::str::from_utf8(id_bytes).unwrap_or("").to_string();

        let nonce_search_start = next.saturating_sub(2048);
        let nonce_search_end = (id_start + 2048).min(data.len());
        // Forward first, so an id-led login keeps its own nonce when another
        // object's sits just ahead of it. Behind the id, the nearest one wins.
        let candidates = [
            memmem::find(&data[id_start..nonce_search_end], nonce_key).map(|rel| id_start + rel),
            memmem::rfind(&data[nonce_search_start..next], nonce_key).map(|rel| nonce_search_start + rel),
        ];
        for at in candidates.into_iter().flatten() {
            let ns = at + nonce_key.len();
            let ne = digits_end(data, ns);
            // Digits that reach the end of the buffer may be cut short by it.
            if ne - ns >= 5 && ne < data.len() {
                if let Ok(nonce) = std::str::from_utf8(&data[ns..ne]) {
                    return Some((account_id, nonce.to_string()));
                }
            }
        }
    }

    let ak = b"accountId=";
    let nk = b"nonce=";
    for next in memmem::find_iter(data, ak) {
        let id_start = next + ak.len();
        let id_end = data[id_start..].iter().position(|&b| !b.is_ascii_hexdigit()).map(|p| id_start + p).unwrap_or(data.len());
        if id_end - id_start != 24 { continue; }
        let account_id = std::str::from_utf8(&data[id_start..id_end]).unwrap_or("").to_string();
        let nonce_search_end = (id_end + 512).min(data.len());
        if let Some(rel) = memmem::find(&data[id_end..nonce_search_end], nk) {
            let ns = id_end + rel + nk.len();
            let ne = digits_end(data, ns);
            if ne - ns >= 5 && ne < data.len() {
                if let Ok(nonce) = std::str::from_utf8(&data[ns..ne]) {
                    return Some((account_id, nonce.to_string()));
                }
            }
        }
    }
    None
}

pub fn scan_steam_id(data: &[u8]) -> Option<String> {
    let key = b"steamId=";
    for next in memmem::find_iter(data, key) {
        let id_start = next + key.len();
        let id_end = data[id_start..].iter().position(|&b| !b.is_ascii_digit()).map(|p| id_start + p).unwrap_or(data.len());
        if id_end - id_start >= 15 && id_end - id_start <= 20 {
            if let Ok(sid) = std::str::from_utf8(&data[id_start..id_end]) {
                return Some(sid.to_string());
            }
        }
    }
    None
}

// ─── Public helpers ──────────────────────────────────────────────────────────

// ─── Raw memory format probe ──────────────────────────────────────────────────
//
// Scans Warframe's memory and returns raw text context around every occurrence
// of a set of known strings.  Capped at max_hits total.  Used to reverse-engineer
// the actual JSON format for inventory items without any parsing assumptions.

// ─── Full-account blob parser ─────────────────────────────────────────────────

/// Offset just past the FULL_ACCOUNT blob's closing brace, from the rightmost
/// [`END_MARKERS`] hit.
///
/// A marker key counts only when its boolean value is followed directly by
/// `}`: the same key also appears mid-blob with fields after it, and the
/// first `}` after that copy closes a nested object, not the blob.
fn find_blob_end(raw: &[u8]) -> Option<usize> {
    const BOOL_VALUES: &[&[u8]] = &[b"true", b"false"];
    let skip_ws = |from: usize| {
        raw[from..]
            .iter()
            .position(|&b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
            .map_or(raw.len(), |p| from + p)
    };
    let mut best: Option<usize> = None;
    for marker in END_MARKERS {
        let mut search_from = 0;
        while let Some(rel) = memmem::find(&raw[search_from..], marker) {
            let key_pos = search_from + rel;
            search_from = key_pos + marker.len();
            let val_start = skip_ws(search_from);
            let Some(val_len) = BOOL_VALUES
                .iter()
                .find(|v| raw[val_start..].starts_with(v))
                .map(|v| v.len())
            else { continue };
            let after_val = skip_ws(val_start + val_len);
            if raw.get(after_val) != Some(&b'}') { continue }
            let end = after_val + 1;
            if best.is_none_or(|prev| end > prev) {
                best = Some(end);
            }
        }
    }
    best
}

/// Cross-checks `find_blob_end`'s literal-marker result by independently
/// walking forward from `buf`'s start (always the JSON `{`, by construction —
/// every caller passes a buffer already sliced to the true object start) and
/// counting brace/bracket depth, string- and escape-aware, until it returns
/// to zero.
///
/// This never changes what gets parsed — the literal marker stays the sole
/// source of truth for where a blob is cut. It only logs a warning on
/// disagreement, so a future DE blob restructuring that moves the literal end
/// markers (`HWIDProtectEnabled`/`DeathSquadable`) shows up in logs
/// immediately instead of silently truncating or corrupting a scan.
fn verify_blob_end_by_brace_count(buf: &[u8], literal_end: usize, scan_id: usize) {
    let mut depth: i32 = 0;
    let mut in_string = false;
    let mut escaped = false;
    for (i, &b) in buf.iter().enumerate() {
        if escaped { escaped = false; continue; }
        if in_string {
            match b {
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    let brace_end = i + 1;
                    if brace_end != literal_end {
                        warn!(
                            target: "frameforge::blob_parse",
                            scan_id, literal_end, brace_count_end = brace_end,
                            "blob end mismatch: literal marker vs brace-count validator"
                        );
                    }
                    return;
                }
            }
            _ => {}
        }
    }
    warn!(
        target: "frameforge::blob_parse",
        scan_id, literal_end,
        "brace-count validator never closed — buffer may be malformed"
    );
}

const START_MARKER: &[u8] = b"\"SubscribedToEmails\"";
const ALT_STARTS: &[&[u8]] = &[
    b"\"RegularCredits\":",
    b"\"Created\":",
];

/// Walk backward from `marker_off` counting braces; return the offset of the
/// outermost `{` that encloses the marker.  Returns `None` when the buffer is
/// inconsistent (freed/partial blob where the opening brace was overwritten).
fn enclosing_object_start(buf: &[u8], marker_off: usize) -> Option<usize> {
    let mut depth: i32 = 0;
    for i in (0..marker_off).rev() {
        match buf[i] {
            b'}' => depth += 1,
            b'{' => {
                depth -= 1;
                if depth < 0 { return Some(i); }
            }
            _ => {}
        }
    }
    None
}

/// Where a stitched buffer's blob begins: `(marker_at, seed_at)`.
///
/// `marker_at` is the marker occurrence the seed is anchored to; `seed_at` is
/// the brace enclosing it, or the marker itself when no occurrence has a
/// brace that reads as an object head. See `enclosing_object_start` for why
/// marker and brace are rarely the same offset.
///
/// With no primary marker anywhere the fallbacks keep both offsets in bounds,
/// down to the buffer's last byte when nothing matches at all. Such a seed is
/// junk and fails to parse, which is what the walk already does with a bad
/// start.
fn blob_seed_offsets(combined: &[u8]) -> (usize, usize) {
    // The heap can hold a stale copy of the blob ahead of the live one: its
    // marker survives but its opening brace was overwritten, so brace-matching
    // backward from it lands on a stray `{` in binary garbage. A live seed is
    // a JSON object head, so only accept a brace followed by a quote, and keep
    // trying later marker occurrences until one qualifies.
    let mut first_marker = None;
    let mut search_from = 0;
    while let Some(found) = memmem::find(&combined[search_from..], START_MARKER) {
        let marker_at = search_from + found;
        first_marker.get_or_insert(marker_at);
        if let Some(open) = enclosing_object_start(combined, marker_at) {
            if combined.get(open + 1) == Some(&b'"') {
                return (marker_at, open);
            }
        }
        search_from = marker_at + 1;
    }
    // Without a plausible brace anywhere, seed at the first marker: the
    // parser can rebuild the object head from a marker-anchored seed.
    let marker_at = first_marker
        .or_else(|| ALT_STARTS.iter().find_map(|a| memmem::find(combined, a)))
        .unwrap_or(combined.len().saturating_sub(1));
    (marker_at, first_marker.unwrap_or_else(||
        enclosing_object_start(combined, marker_at).unwrap_or(marker_at)))
}

/// Parse a FULL_ACCOUNT blob from raw memory bytes into structured inventory data.
///
/// Compute the deterministic riven mod name from its buff stats.
/// Mirrors the RIVEN_NAME_PARTS table in MarketHelper.tsx.
/// 1 buff  → coreSuffix       (buff's prefix word + buff's suffix word)
/// 2 buffs → coreSuffix       (higher's prefix + lower's suffix, no dash)
/// 3 buffs → prefix-coreSuffix (highest - second + lowest, with dash)
pub fn compute_riven_mod_name(buffs: &[BlobRivenStat]) -> String {
    fn parts(tag: &str) -> Option<(&'static str, &'static str)> {
        match tag {
            "WeaponMeleeComboBonusOnHitMod" | "WeaponMeleeComboPointsOnHitMod" => Some(("Laci",  "Nus"  )),
            "WeaponAmmoMaxMod"                                                  => Some(("Ampi",  "Bin"  )),
            "WeaponMeleeFactionDamageCorpus"   | "WeaponFactionDamageCorpus"   => Some(("Manti", "Tron" )),
            "WeaponMeleeFactionDamageGrineer"  | "WeaponFactionDamageGrineer"  => Some(("Argi",  "Con"  )),
            "WeaponMeleeFactionDamageInfested" | "WeaponFactionDamageInfested" => Some(("Pura",  "Ada"  )),
            "WeaponFreezeDamageMod"            => Some(("Geli",  "Do"   )),
            "ComboDurationMod"                 => Some(("Tempi", "Nem"  )),
            "WeaponCritChanceMod"              => Some(("Crita", "Cron" )),
            "SlideAttackCritChanceMod"         => Some(("Pleci", "Nent" )),
            "WeaponCritDamageMod"              => Some(("Acri",  "Tis"  )),
            "WeaponDamageAmountMod" | "WeaponMeleeDamageMod" => Some(("Visi", "Ata")),
            "WeaponElectricityDamageMod"       => Some(("Vexi",  "Tio"  )),
            "WeaponFireDamageMod"              => Some(("Igni",  "Pha"  )),
            "WeaponMeleeFinisherDamageMod"     => Some(("Exi",   "Cta"  )),
            "WeaponFireRateMod"                => Some(("Croni", "Dra"  )),
            "WeaponProjectileSpeedMod"         => Some(("Conci", "Nak"  )),
            "WeaponMeleeComboInitialBonusMod"  => Some(("Para",  "Um"   )),
            "WeaponImpactDamageMod"            => Some(("Magna", "Ton"  )),
            "WeaponClipMaxMod"                 => Some(("Arma",  "Tin"  )),
            "WeaponMeleeComboEfficiencyMod"    => Some(("Forti", "Us"   )),
            "WeaponFireIterationsMod"          => Some(("Sati",  "Can"  )),
            "WeaponToxinDamageMod"             => Some(("Toxi",  "Tox"  )),
            "WeaponPunctureDepthMod"           => Some(("Lexi",  "Nok"  )),
            "WeaponArmorPiercingDamageMod"     => Some(("Insi",  "Cak"  )),
            "WeaponReloadSpeedMod"             => Some(("Feva",  "Tak"  )),
            "WeaponMeleeRangeIncMod"           => Some(("Locti", "Tor"  )),
            "WeaponSlashDamageMod"             => Some(("Sci",   "Sus"  )),
            "WeaponStunChanceMod"              => Some(("Hexa",  "Dex"  )),
            "WeaponProcTimeMod"                => Some(("Deci",  "Des"  )),
            "WeaponRecoilReductionMod"         => Some(("Zeti",  "Mag"  )),
            "WeaponZoomFovMod"                 => Some(("Hera",  "Lis"  )),
            _ => None,
        }
    }
    if buffs.is_empty() { return String::new(); }
    let mut sorted: Vec<&BlobRivenStat> = buffs.iter().collect();
    sorted.sort_by_key(|b| std::cmp::Reverse(b.value));
    let Some((hi_p, _))  = parts(&sorted[0].tag)                   else { return String::new(); };
    let Some((_, lo_s))  = parts(&sorted[sorted.len() - 1].tag)    else { return String::new(); };
    if sorted.len() >= 3 {
        if let Some((mid_p, _)) = parts(&sorted[1].tag) {
            return format!("{}-{}{}", hi_p.to_lowercase(), mid_p.to_lowercase(), lo_s.to_lowercase());
        }
    }
    format!("{}{}", hi_p.to_lowercase(), lo_s.to_lowercase())
}

/// Cut the JSON object out of a stitched memory buffer.
///
/// A scan buffer is whole memory regions glued together, so the blob's last
/// brace is followed by whatever heap bytes happened to sit in the tail of the
/// final region — potentially tens of megabytes of noise. This trims to just
/// the valid JSON object so both the parser and the debug dump files see clean data.
pub fn extract_blob_json(raw: &[u8]) -> Option<Vec<u8>> {
    extract_blob_json_at(raw, find_blob_end(raw)?).map(Cow::into_owned)
}

/// Borrowing form taking an already-known `end_pos`, so callers that located the
/// blob end for their own purposes (e.g. the minimum-size check in
/// [`parse_full_account_blob`]) don't pay for a second scan. The common case
/// (buffer still starts with the original `{`) needs no copy at all; only the
/// fallback, where the opening brace was overwritten in memory and has to be
/// reinstated, allocates.
fn extract_blob_json_at(raw: &[u8], end_pos: usize) -> Option<Cow<'_, [u8]>> {
    if raw.first() == Some(&b'{') {
        Some(Cow::Borrowed(&raw[..end_pos]))
    } else {
        let start_pos = memmem::find(raw, START_MARKER)?;
        // The first start marker can sit past the end in a stitched tail.
        let body = raw.get(start_pos..end_pos)?;
        let mut v = Vec::with_capacity(body.len() + 1);
        v.push(b'{');
        v.extend_from_slice(body);
        Some(Cow::Owned(v))
    }
}

/// `raw` must span from the JSON opening `{` (or from `"SubscribedToEmails"`) through
/// `"DeathSquadable":`. Returns `None` if neither start can be located or JSON is malformed.
#[tracing::instrument(level = "debug", skip_all)]
pub fn parse_full_account_blob(raw: &[u8]) -> Option<BlobInventory> {
    let end_pos = find_blob_end(raw)?;

    // Real FULL_ACCOUNT blobs are several hundred KB — anything smaller is a
    // small false-positive fragment that matched the end marker by coincidence.
    const MIN_PARSE_BYTES: usize = 50_000;
    if end_pos < MIN_PARSE_BYTES {
        debug!(target: "frameforge::blob_parse", end_pos, min = MIN_PARSE_BYTES, "too small — skipping");
        return None;
    }

    // Section completeness check: field order varies per account, so the true
    // outer `{` of the blob can sit in a memory region the stitcher never
    // recovered — the resulting seed still parses as valid JSON, just starting
    // mid-object (e.g. right at SubscribedToEmails) and silently missing every
    // top-level section that came before it.
    //
    // Which optional sections exist differs per account, so this is only a
    // small universal core that every real account has. The per-account check
    // ("a section the last good blob had is now gone") lives in `SectionBaseline`,
    // applied by the monitor loop using `BlobInventory::sections`.
    const CORE_SECTIONS: &[&[u8]] = &[
        b"\"RegularCredits\":",
        b"\"PlayerLevel\":",
        b"\"XPInfo\":",
        b"\"Suits\":",
        b"\"MiscItems\":",
        b"\"RawUpgrades\":",
    ];
    let search_range = &raw[..end_pos.min(raw.len())];
    for required in CORE_SECTIONS {
        if memchr::memmem::find(search_range, required).is_none() {
            debug!(
                target: "frameforge::blob_parse",
                missing = %std::str::from_utf8(required).unwrap_or("?"),
                "incomplete blob — missing required section, skipping"
            );
            return None;
        }
    }

    let json_bytes = extract_blob_json_at(raw, end_pos)?;

    let json: serde_json::Value = serde_json::from_slice(&json_bytes)
        .map_err(|e| {
            let head: String = json_bytes[..json_bytes.len().min(48)]
                .iter().map(|&b| if (0x20..0x7f).contains(&b) { b as char } else { '.' }).collect();
            debug!(target: "frameforge::blob_parse", error = %e, head = ?head, "JSON error");
        })
        .ok()?;

    // Scalars
    let credits       = json["RegularCredits"].as_i64().unwrap_or(0);
    let endo          = json["FusionPoints"].as_i64().unwrap_or(0);
    let platinum      = json["PremiumCredits"].as_i64().unwrap_or(0);
    let free_platinum = json["PremiumCreditsFree"].as_i64().unwrap_or(0);
    let mastery_level = json["PlayerLevel"].as_u64().unwrap_or(0) as u32;

    // Unique item sections — each array entry = one owned copy
    const UNIQUE_SECS: &[&str] = &[
        "Suits", "LongGuns", "Pistols", "Melee",
        "SpaceSuits", "SpaceMelee", "SpaceGuns",
        "Sentinels", "SentinelWeapons", "KubrowPets", "MoaPets",
        "OperatorAmps", "MechSuits", "Hoverboards",
    ];
    let mut unique_items = Vec::new();
    let mut companions: Vec<BlobCompanionEntry> = Vec::new();
    for &sec in UNIQUE_SECS {
        if let Some(arr) = json[sec].as_array() {
            for e in arr {
                let Some(it) = e["ItemType"].as_str() else { continue };
                if !it.starts_with("/Lotus/") { continue; }
                let archon_shards = e["ArchonCrystalUpgrades"].as_array()
                    .map(|a| a.iter().filter_map(|s| {
                        Some(ArchonShard {
                            color:        s["Color"].as_str()?.to_string(),
                            upgrade_type: s["UpgradeType"].as_str().unwrap_or("").to_string(),
                        })
                    }).collect())
                    .unwrap_or_default();
                let modular_parts = e["ModularParts"].as_array()
                    .map(|a| a.iter().filter_map(|p| p.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                let pet_name = e["Details"]["Name"].as_str().map(String::from);
                // Covers true Kubrows/Kavats AND Infested Vulpaphyla/Predasite — both
                // live in this same KubrowPets array, just under different ItemType
                // prefixes. Species classification (and dropping anything that isn't
                // actually a companion breed) is `companions::resolve_companion`'s job,
                // not this scanner's — keep that logic in one place.
                if sec == "KubrowPets" {
                    companions.push(BlobCompanionEntry {
                        item_type: it.to_string(),
                        pet_name:  pet_name.clone(),
                        details:   e["Details"].clone(),
                    });
                }
                unique_items.push(BlobUniqueEntry {
                    item_type:     it.to_string(),
                    section:       sec.to_string(),
                    polarized:     e["Polarized"].as_u64().unwrap_or(0) as u32,
                    xp:            e["XP"].as_i64().unwrap_or(0),
                    item_name:     e["ItemName"].as_str().map(String::from),
                    pet_name,
                    focus_lens:    e["FocusLens"].as_str().map(String::from),
                    archon_shards,
                    modular_parts,
                });
            }
        }
    }

    // Stackable item sections
    const STACK_SECS: &[(&str, bool)] = &[
        ("MiscItems",          false),
        ("Recipes",            false),
        ("FusionTreasures",    true),   // has Sockets
        ("CrewShipRawSalvage", false),
        ("ShipDecorations",    false),
    ];
    let mut stackable_items = Vec::new();
    for &(sec, has_sockets) in STACK_SECS {
        if let Some(arr) = json[sec].as_array() {
            for e in arr {
                let Some(it) = e["ItemType"].as_str() else { continue };
                if !it.starts_with("/Lotus/") { continue; }
                let count = e["ItemCount"].as_i64().unwrap_or(0);
                if count <= 0 { continue; }
                stackable_items.push(BlobStackableEntry {
                    item_type:  it.to_string(),
                    item_count: count,
                    sockets:    if has_sockets { e["Sockets"].as_i64() } else { None },
                });
            }
        }
    }

    // Rivens + Mods: RawUpgrades (unranked, ItemCount) + Upgrades (ranked, one entry = one copy).
    // Riven paths contain "RandomMod" — extract them separately and skip from mods map.
    let mut rivens: Vec<BlobRivenEntry> = Vec::new();
    let mut mods: HashMap<String, ModCount> = HashMap::new();
    if let Some(arr) = json["RawUpgrades"].as_array() {
        for e in arr {
            let Some(it) = e["ItemType"].as_str() else { continue };
            if !it.starts_with("/Lotus/") { continue; }
            let count = e["ItemCount"].as_i64().unwrap_or(0);
            if count <= 0 { continue; }
            if it.contains("RandomMod") {
                // Unrevealed riven: stacked in RawUpgrades, only type visible.
                rivens.push(BlobRivenEntry {
                    item_id:  String::new(),
                    item_type: it.to_string(),
                    riven_state: RivenState::Unrevealed,
                    compat: None, challenge_type: None, challenge_complication: None,
                    lvl_req: None, polarity: None,
                    buffs: vec![], curses: vec![],
                    mod_rank: 0, count: count as u32, rerolls: 0,
                    mod_name: String::new(),
                });
                continue;
            }
            let mc = blob_entry(&mut mods, it);
            *mc.by_rank.entry(0).or_insert(0) += count;
            mc.total += count;
        }
    }
    if let Some(arr) = json["Upgrades"].as_array() {
        for e in arr {
            let Some(it) = e["ItemType"].as_str() else { continue };
            if !it.starts_with("/Lotus/") { continue; }
            if it.contains("RandomMod") {
                let fp_str = e["UpgradeFingerprint"].as_str().unwrap_or("{}");
                if let Ok(fp) = serde_json::from_str::<serde_json::Value>(fp_str) {
                    let item_id = e["ItemId"]["$oid"].as_str().unwrap_or("").to_string();
                    if let Some(compat) = fp["compat"].as_str() {
                        // Unlocked riven: weapon assigned + stats visible.
                        let buffs: Vec<BlobRivenStat> = fp["buffs"].as_array()
                            .map(|a| a.iter().filter_map(|s| Some(BlobRivenStat {
                                tag:   s["Tag"].as_str()?.to_string(),
                                value: s["Value"].as_i64().unwrap_or(0),
                            })).collect())
                            .unwrap_or_default();
                        let curses: Vec<BlobRivenStat> = fp["curses"].as_array()
                            .map(|a| a.iter().filter_map(|s| Some(BlobRivenStat {
                                tag:   s["Tag"].as_str()?.to_string(),
                                value: s["Value"].as_i64().unwrap_or(0),
                            })).collect())
                            .unwrap_or_default();
                        let mod_name = compute_riven_mod_name(&buffs);
                        rivens.push(BlobRivenEntry {
                            item_id, item_type: it.to_string(),
                            riven_state: RivenState::Unlocked,
                            compat: Some(compat.to_string()),
                            challenge_type: None, challenge_complication: None,
                            lvl_req:  fp["lvlReq"].as_u64().map(|v| v as u32),
                            polarity: fp["pol"].as_str().map(String::from),
                            mod_rank: fp["lvl"].as_u64().map(|v| v as u8).unwrap_or(0),
                            count: 1,
                            rerolls: fp["rerolls"].as_u64().unwrap_or(0) as u32,
                            mod_name,
                            buffs,
                            curses,
                        });
                        continue;
                    } else if fp["challenge"].is_object() {
                        // Revealed riven: challenge assigned but not yet completed.
                        let challenge_type = fp["challenge"]["Type"].as_str().map(String::from);
                        let challenge_complication = fp["challenge"]["Complication"].as_str().map(String::from);
                        rivens.push(BlobRivenEntry {
                            item_id, item_type: it.to_string(),
                            riven_state: RivenState::Revealed,
                            compat: None, challenge_type, challenge_complication,
                            lvl_req: None, polarity: None,
                            buffs: vec![], curses: vec![],
                            mod_rank: 0, count: 1, rerolls: 0,
                            mod_name: String::new(),
                        });
                        continue;
                    }
                }
            }
            let rank = blob_extract_mod_rank(e["UpgradeFingerprint"].as_str());
            let mc = blob_entry(&mut mods, it);
            *mc.by_rank.entry(rank).or_insert(0) += 1;
            mc.total += 1;
        }
    }

    // FlavourItems (glyphs, palettes, emotes, titles, ship skins): each entry = one copy.
    let mut flavour_items: HashMap<String, i64> = HashMap::new();
    if let Some(arr) = json["FlavourItems"].as_array() {
        for e in arr {
            let Some(it) = e["ItemType"].as_str() else { continue };
            if !it.starts_with("/Lotus/") { continue; }
            *blob_entry(&mut flavour_items, it) += 1;
        }
    }

    // WeaponSkins (sigils, cosmetic skins): each array entry = one owned copy,
    // count occurrences of the same ItemType.
    let mut weapon_skins: HashMap<String, i64> = HashMap::new();
    if let Some(arr) = json["WeaponSkins"].as_array() {
        for e in arr {
            let Some(it) = e["ItemType"].as_str() else { continue };
            if !it.starts_with("/Lotus/") { continue; }
            *blob_entry(&mut weapon_skins, it) += 1;
        }
    }

    let mastery_xp: Option<HashMap<String, i64>> = json["XPInfo"].as_array().map(|arr| {
        arr.iter().filter_map(|e| Some((e["ItemType"].as_str()?.to_string(), e["XP"].as_i64()?))).collect()
    });

    let player_skills: Option<HashMap<String, i64>> = json["PlayerSkills"].as_object().map(|skills| {
        skills.iter().filter_map(|(field, value)| Some((field.clone(), value.as_i64()?))).collect()
    });

    let missions: Option<HashMap<String, BlobMission>> = json["Missions"].as_array().map(|arr| {
        arr.iter().filter_map(|e| Some((
            e["Tag"].as_str()?.to_string(),
            BlobMission { completes: e["Completes"].as_u64()? as u32, tier: e["Tier"].as_u64().map(|t| t as u32) },
        ))).collect()
    });

    let affiliations: Option<HashMap<String, BlobAffiliation>> = json["Affiliations"].as_array().map(|arr| {
        arr.iter().filter_map(|e| Some((
            e["Tag"].as_str()?.to_string(),
            BlobAffiliation {
                standing: e["Standing"].as_i64()?,
                title: if e["Title"].is_null() { 0 } else { i32::try_from(e["Title"].as_i64()?).ok()? },
            },
        ))).collect()
    });

    // PendingRecipes (Foundry)
    let pending_recipes: Vec<BlobPendingRecipe> = json["PendingRecipes"].as_array()
        .map(|a| a.iter().filter_map(|e| {
            let it = e["ItemType"].as_str()?.to_string();
            let ms = e["CompletionDate"]["$date"]["$numberLong"]
                .as_str().and_then(|s| s.parse::<i64>().ok())
                .or_else(|| e["CompletionDate"]["$date"]["$numberLong"].as_i64())
                .unwrap_or(0);
            Some(BlobPendingRecipe { item_type: it, completion_ms: ms })
        }).collect())
        .unwrap_or_default();

    // Helminth consumed suits
    let consumed_suits: Vec<String> = json["InfestedFoundry"]["ConsumedSuits"].as_array()
        .map(|a| a.iter().filter_map(|e| e["s"].as_str().map(String::from)).collect())
        .unwrap_or_default();

    // Every valid FULL_ACCOUNT blob at the orbiter has at least one Warframe in Suits.
    // An empty unique_items means we captured an incomplete blob (game is mid-write,
    // returning from mission, or the blob sections were partially stitched out of order).
    if unique_items.is_empty() {
        debug!(target: "frameforge::blob_parse", "blob has no warframes/weapons — incomplete blob, rejecting");
        return None;
    }

    let sections: Vec<String> = json.as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();

    let mut inv = BlobInventory {
        credits, endo, platinum, free_platinum, mastery_level,
        unique_items, stackable_items, mods,
        flavour_items, weapon_skins, mastery_xp, player_skills, missions, affiliations, pending_recipes, consumed_suits,
        rivens, companions, sections, content_hash: 0,
    };
    inv.content_hash = inv.compute_content_hash();
    Some(inv)
}

/// Consecutive rejected blobs after which a missing section is accepted as
/// genuinely gone (~2 min at the 10 s scan interval).
pub const MAX_MISSING_STREAK: u32 = 12;

/// Top-level JSON sections that appear and disappear from memory depending on
/// game state (e.g. after a vendor interaction or inventory sync). These should
/// never trigger a truncated-capture rejection because their absence is normal.
const VOLATILE_SECTIONS: &[&str] = &[
    "RecentVendorPurchases",
    "MiscAccountData",
];

/// Per-account memory of which top-level sections a complete blob contains.
///
/// The monitor applies each accepted blob as a full replacement, so a blob that
/// lost its front (sections before `SubscribedToEmails`) would wipe those items
/// and the next full capture would restore them — visible flicker. Instead of a
/// fixed section list (which rejects accounts that never had an optional
/// section), a blob is rejected only if it lacks a section the previous accepted
/// blob had. Gaining sections is always fine.
#[derive(Debug, Default, Clone)]
pub struct SectionBaseline {
    known: std::collections::BTreeSet<String>,
    missing_streak: u32,
}

impl SectionBaseline {
    pub fn from_keys<I: IntoIterator<Item = String>>(keys: I) -> Self {
        Self { known: keys.into_iter().collect(), missing_streak: 0 }
    }

    pub fn keys(&self) -> Vec<String> {
        self.known.iter().cloned().collect()
    }

    /// `Ok(changed)` — blob accepted; `changed` is true when the baseline was updated
    /// and should be persisted. `Err(missing)` — blob rejected as truncated.
    pub fn evaluate(&mut self, sections: &[String]) -> Result<bool, Vec<String>> {
        let current: std::collections::BTreeSet<&str> = sections.iter().map(String::as_str).collect();
        let missing: Vec<String> = self.known.iter()
            .filter(|k| !current.contains(k.as_str()))
            .filter(|k| !VOLATILE_SECTIONS.contains(&k.as_str()))
            .cloned()
            .collect();

        if !missing.is_empty() {
            self.missing_streak += 1;
            if self.missing_streak < MAX_MISSING_STREAK {
                return Err(missing);
            }
            // Persistently absent: the account really dropped these sections.
        }

        self.missing_streak = 0;
        // Filter volatile sections from the baseline so they are never tracked.
        let new_known: std::collections::BTreeSet<String> = sections.iter()
            .filter(|k| !VOLATILE_SECTIONS.contains(&k.as_str()))
            .cloned()
            .collect();
        let changed = self.known != new_known;
        if changed {
            self.known = new_known;
        }
        Ok(changed)
    }
}

/// Duplicate ItemTypes dominate every map the blob parse builds, so the lookup
/// checks `get_mut` first rather than paying for `entry()`'s unconditional
/// `to_string()` on each of the tens of thousands of repeats.
fn blob_entry<'a, V: Default>(map: &'a mut HashMap<String, V>, key: &str) -> &'a mut V {
    // The double lookup is what the borrow checker costs here; it is still
    // cheaper than allocating a key per occurrence.
    if map.contains_key(key) {
        map.get_mut(key).expect("just checked the key is present")
    } else {
        map.entry(key.to_string()).or_default()
    }
}

/// Extract the `lvl` field from a mod UpgradeFingerprint JSON string.
/// Returns 0 for unranked or missing fingerprint.
fn blob_extract_mod_rank(fingerprint: Option<&str>) -> u8 {
    fingerprint
        .and_then(|fp| {
            let pos = fp.find("\"lvl\":")?;
            let after = fp[pos + 6..].trim_start();
            let end = after.find(|c: char| !c.is_ascii_digit()).unwrap_or(after.len());
            after[..end].parse::<u8>().ok()
        })
        .unwrap_or(0)
}

// ─── Blob capture ─────────────────────────────────────────────────────────────

// Cache: remember the region address where the blob was last successfully found.
// On the next cycle we probe that address first — if the blob is still there we
// finish in milliseconds instead of walking the full address space.
pub(crate) static LAST_BLOB_REGION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

// Digest of the last blob whose bytes were about to be parsed. Inventory
// changes maybe once per mission, so most 10s scan cycles find byte-identical
// JSON — hashing a few MB is far cheaper than rebuilding BlobInventory's
// HashMaps/Vecs from scratch every cycle.
static LAST_BLOB_DIGEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Outcome of probing the cached region address: either the bytes changed and
/// were reparsed, or they're identical to what the previous cycle already
/// sent and there's nothing new to do.
pub(crate) enum CachedBlobScan {
    Fresh(usize, Box<BlobInventory>),
    Unchanged,
}

/// Set once the probe has reported that nothing changed, cleared as soon as
/// anything does. Probes run every couple of seconds and nearly all of them
/// find byte-identical JSON, so logging each one drowns out the rest of the
/// log. Only the transition into that state is logged.
static STEADY_STATE_LOGGED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// True the first time the probe settles into "unchanged", false for every
/// repeat until [`blob_unchanged`] sees bytes that differ.
fn steady_state_notice_due() -> bool {
    !STEADY_STATE_LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed)
}

pub fn has_cached_blob() -> bool {
    LAST_BLOB_REGION.load(std::sync::atomic::Ordering::Relaxed) != 0
}

/// Clear the fast-path region cache. Call when Warframe's PID changes so the
/// next scan doesn't probe a stale address from the previous process instance.
pub fn reset_last_blob_region() {
    LAST_BLOB_REGION.store(0, std::sync::atomic::Ordering::Relaxed);
    LAST_BLOB_DIGEST.store(0, std::sync::atomic::Ordering::Relaxed);
    STEADY_STATE_LOGGED.store(false, std::sync::atomic::Ordering::Relaxed);
}

/// Discard the digest baseline so the next candidate is parsed no matter what
/// its bytes are. Call after a parse failure: skipping a re-parse is only safe
/// while the baseline names bytes that are known to parse, and `blob_unchanged`
/// records its argument before the parse outcome is known.
pub(crate) fn forget_blob_digest() {
    LAST_BLOB_DIGEST.store(0, std::sync::atomic::Ordering::Relaxed);
}

/// Checks `json` against the digest recorded by the previous call, then
/// records `json`'s digest as the new baseline — check-and-update in one
/// step, so a caller should invoke this exactly once per candidate blob,
/// right before deciding whether to parse it.
///
/// A caller that then fails to parse `json` must call `forget_blob_digest`:
/// the skip paths treat a match as "already parsed this successfully", and
/// unparseable bytes that persist across cycles would otherwise be mistaken
/// for a result and suppress the rest of the walk indefinitely.
///
/// Returns true when `json` is byte-identical to what the previous call saw.
fn blob_unchanged(json: &[u8]) -> bool {
    digest_unchanged(blob_digest(json))
}

fn blob_digest(json: &[u8]) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    // Callers hand over a stitched buffer, not a trimmed blob. The stitch stops
    // at the mapping that closes the JSON, so everything past the closing brace
    // is whatever heap shared that mapping, tens of megabytes of it, rewritten
    // constantly by a running client. Hash that tail and the digest never
    // matches, so every probe reparses and the skip never happens. Bytes with no
    // blob end are hashed whole; they only need to compare equal to themselves.
    let blob = &json[..find_blob_end(json).unwrap_or(json.len())];
    let mut hasher = DefaultHasher::new();
    blob.hash(&mut hasher);
    // OR in a set bit so a hashed digest can never equal the 0 sentinel that
    // reset_last_blob_region stores — that sentinel must always compare as
    // "changed" to force a re-parse after a PID change.
    hasher.finish() | 1
}

fn digest_unchanged(digest: u64) -> bool {
    let unchanged = LAST_BLOB_DIGEST.swap(digest, std::sync::atomic::Ordering::Relaxed) == digest;
    if !unchanged {
        // Bytes moved, so the next settle into the steady state is worth
        // saying out loud again.
        STEADY_STATE_LOGGED.store(false, std::sync::atomic::Ordering::Relaxed);
    }
    unchanged
}

// ─── Shared constants ─────────────────────────────────────────────────────────

// Shared by the cold walk and the cached-region fast path, so a region
// rejected as a mission delta or a scan dropped for growing past the cap
// means the same thing in either place.
pub(crate) const MAX_SCAN: usize = 20 * 1024 * 1024;
const MISSION_DELTA: &[u8] = b"\"InventoryChanges\":";
const LOTUS_KEY: &[u8] = b"/Lotus/";
/// The blob's last field. Which key that is varies by account and region —
/// `HWIDProtectEnabled` on some, `DeathSquadable` on others — so all are tried
/// and the rightmost wins. Finding one is not finding the blob's end: the
/// closing brace can still be a region away. It only gates the `find_blob_end`
/// call that answers that question.
const END_MARKERS: &[&[u8]] = &[b"\"HWIDProtectEnabled\":", b"\"DeathSquadable\":"];
/// Drives the search backoff, so no marker can be split across two windows.
const END_MARKER_MAX_LEN: usize = 21; // len("\"HWIDProtectEnabled\":")

/// Incremental [`END_MARKERS`] search over an append-only stitch buffer.
///
/// Each `search` covers only the bytes appended since the last one, backed
/// off by one marker length so a copy split across a region boundary is still
/// caught (O(n) over the whole stitch instead of O(n²)). The marker's offset
/// latches once seen, so a marker flush against a boundary is not left behind
/// the search window. `blob_end` only ever re-scans the tail after the
/// marker, never the whole buffer.
#[derive(Default)]
struct EndMarkerLatch {
    search_from: usize,
    marker_at: Option<usize>,
}

impl EndMarkerLatch {
    /// Call after every append to `data`.
    fn search(&mut self, data: &[u8]) {
        if self.marker_at.is_none() {
            let from = self.search_from;
            self.search_from = data.len().saturating_sub(END_MARKER_MAX_LEN - 1);
            // Earliest marker in the window: `find_blob_end` re-scans from there
            // and still picks the rightmost, whichever key arrived first.
            self.marker_at = END_MARKERS
                .iter()
                .filter_map(|m| memmem::find(&data[from..], m))
                .min()
                .map(|found| from + found);
        }
    }

    /// End offset of the blob, once the marker has been seen and the closing
    /// brace after it has arrived.
    fn blob_end(&self, data: &[u8]) -> Option<usize> {
        let at = self.marker_at?;
        find_blob_end(&data[at..]).map(|end| at + end)
    }
}
const ANCHORS: &[&[u8]] = &[
    b"\"SubscribedToEmails\"",
    b"\"MiscItems\":[",
    b"\"Suits\":[",
    b"\"LongGuns\":[",
    b"\"Melee\":[",
    b"\"Pistols\":[",
];

/// Re-read the blob straight from the address the last successful scan found
/// it at, stitching forward through following regions until the JSON closes.
///
/// The game rarely moves the blob between cycles, and the full walk reads
/// gigabytes to reach it. Probing the remembered address first turns the
/// common case into a few megabytes.
///
/// Returns `None` whenever anything looks different from last time, which puts
/// the caller back on the full walk rather than reporting a stale inventory.
#[tracing::instrument(level = "debug", skip_all)]
pub(crate) fn scan_cached_blob(
    src: &dyn crate::mem_regions::RegionSource,
) -> Option<CachedBlobScan> {
    let cached_addr = LAST_BLOB_REGION.load(std::sync::atomic::Ordering::Relaxed) as usize;
    if cached_addr == 0 {
        return None;
    }

    let (mut next_addr, first_bytes) = src.read_at(cached_addr, MAX_SCAN)?;
    if first_bytes.len() < 8 {
        debug!(addr = format_args!("0x{cached_addr:012x}"), "fast-path miss — unreadable");
        return None;
    }

    // The walk seeds from the blob's opening brace, from the start marker
    // itself when the brace sits in a region it could not stitch, or from an
    // ALT_STARTS fallback. Every shape `blob_seed_offsets` can cache must be
    // accepted here, or the walk stores addresses the fast path then rejects
    // forever. Anything else reads as a stale address. The anchor check waits
    // for the full stitch below: `first_bytes` end at the seed's mapping, and
    // a blob whose anchors all live past that boundary is still the blob.
    // The prefix tests come first: they read a handful of bytes and gate the
    // mission-delta search over the whole first read.
    let seeds_a_blob = first_bytes.starts_with(b"{\"")
        || first_bytes.starts_with(START_MARKER)
        || ALT_STARTS.iter().any(|alt| first_bytes.starts_with(alt));
    if !seeds_a_blob || memmem::find(&first_bytes, MISSION_DELTA).is_some() {
        debug!(addr = format_args!("0x{cached_addr:012x}"), "fast-path miss — not blob data");
        return None;
    }

    let mut stitched = first_bytes;
    let mut latch = EndMarkerLatch::default();
    loop {
        latch.search(&stitched);
        if latch.blob_end(&stitched).is_some() {
            break;
        }
        if stitched.len() >= MAX_SCAN {
            break;
        }
        let Some((end, bytes)) = src.read_at(next_addr, MAX_SCAN - stitched.len()) else { break };
        next_addr = end;
        // An unreadable mapping ends the stitch: the blob is contiguous, so a
        // gap means the address no longer holds what it held last cycle.
        if bytes.is_empty() {
            break;
        }
        let fits = bytes.len().min(MAX_SCAN - stitched.len());
        stitched.extend_from_slice(&bytes[..fits]);
    }

    // A stitch that never closed proves nothing about the blob, so it must
    // not touch the digest. `blob_unchanged` swaps the baseline as it checks,
    // and clobbering it with a truncated buffer's digest would cost the next
    // full walk its digest fast-skip.
    if latch.blob_end(&stitched).is_none() {
        debug!(addr = format_args!("0x{cached_addr:012x}"), "fast-path miss — blob did not close");
        return None;
    }
    let looks_like_blob = memmem::find(&stitched, LOTUS_KEY).is_some()
        || ANCHORS.iter().any(|a| memmem::find(&stitched, a).is_some());
    if !looks_like_blob {
        debug!(addr = format_args!("0x{cached_addr:012x}"), "fast-path miss — not blob data");
        return None;
    }

    if blob_unchanged(&stitched) {
        if steady_state_notice_due() {
            debug!(addr = format_args!("0x{cached_addr:012x}"), "fast-path hit: unchanged since last scan; quiet until it changes");
        }
        return Some(CachedBlobScan::Unchanged);
    }
    match parse_full_account_blob(&stitched) {
        Some(inventory) => Some(CachedBlobScan::Fresh(cached_addr, Box::new(inventory))),
        None => {
            forget_blob_digest();
            None
        }
    }
}

/// Scans Warframe process memory for the FULL_ACCOUNT inventory blob and sends it
/// through `blob_tx` for the monitor loop to apply.
///
/// Multi-scan strategy: the blob may span many memory regions and multiple copies
/// can exist at different addresses. We track every potential start point as a
/// separate in-flight scan and stitch them all in parallel as the region walk
/// advances. Every scan that parses becomes a candidate, and the one holding the
/// most items is sent once the walk ends. This is far more robust than the old
/// single-start approach when the blob is large or when the first start hit
/// leads to a truncated region.
///
/// Algorithm:
///   1. Walk every committed readable region.
///   2. If a region has START_MARKER ("SubscribedToEmails") and is NOT a mission
///      delta ("InventoryChanges"), open a new ActiveScan seeded with that region's
///      data from the START_MARKER offset onwards.
///   3. Every readable region is appended to ALL active scans (stitching).
///   4. After each append, check every scan for the end marker. If found, parse it.
///      On success keep the inventory as a candidate. On failure drop the scan.
///   5. Drop any scan that grows past MAX_SCAN_BYTES without finding the end.
///
/// When `save=true` every candidate is sent and its raw text written to
/// `blob_dir` for debugging.
///
/// `None` means no blob completed at all. `Some` carries the number of blob
/// files written, always 0 when `save=false`. A winner whose bytes match the
/// previous digest is not sent, so the count alone cannot say whether the walk
/// found anything.
pub(crate) fn stitch_blobs(
    src: &mut dyn crate::mem_regions::RegionSource,
    blob_dir: &std::path::Path,
    ts: &str,
    blob_tx: std::sync::mpsc::Sender<BlobInventory>,
    save: bool,
) -> Option<usize> {
    const MAX_BLOBS: usize = 25;
    // A walk keeps at most MAX_CANDIDATE_SEEDS scans open or parsed. Once the first candidate
    // parses, it keeps reading for another EXTRA_SEED_BUDGET bytes to find a
    // second copy. A stale copy left over from before a re-serialize sits in the
    // same heap area as the live one, so a short window catches the pair while
    // a walk with one copy still exits early. Save mode seeds without either limit, because comparing every
    // in-memory copy against the others is what the debug capture is for.
    const MAX_CANDIDATE_SEEDS: usize = 6;
    const EXTRA_SEED_BUDGET: u64 = 64 * 1024 * 1024;

    struct ActiveScan {
        data: Vec<u8>,
        id: usize,
        /// Absolute address of the JSON opening brace this scan was seeded at
        /// (mid-region, not a region base). Cached in LAST_BLOB_REGION on success.
        seed_addr: usize,
        latch: EndMarkerLatch,
    }
    let mut scans: Vec<ActiveScan> = Vec::new();
    let mut next_scan_id = 0usize;

    // Pre-buffer: rolling window of recent regions that have Lotus paths / anchor keys
    // but no SubscribedToEmails yet.  Used to recover the true JSON start when the
    // outer `{` of the FULL_ACCOUNT blob lives in a region that precedes the region
    // containing SubscribedToEmails (field order varies by account).
    struct PreChunk { addr: usize, end_addr: usize, data: Vec<u8> }
    let mut pre_buf: std::collections::VecDeque<PreChunk> = std::collections::VecDeque::new();
    const PRE_BUF_BYTES: usize = 8 * 1024 * 1024; // keep ≤8 MB of prefix history

    let mut saved = 0usize;
    let mut regions_read    = 0usize;
    let mut starts_found    = 0usize;
    let mut t_search = std::time::Duration::ZERO;
    let mut bytes_read: u64 = 0;
    let mut found_blob = false;
    // A stale copy of the blob can stay fully intact beside the live one, and
    // whichever finishes stitching first depends on address order. Outside save
    // mode every candidate is kept here and the most complete one wins after
    // the walk. Item counts rarely shrink, so the larger copy is the current one.
    let mut completed: Vec<(usize, u64, BlobInventory)> = Vec::new();
    let mut candidate_at_bytes: Option<u64> = None;

    loop {
        if saved >= MAX_BLOBS { break; }
        let no_more_seeds = !save
            // Seeds that were dropped or did not parse do not count: freed
            // fragments below the live blob would otherwise use up the cap.
            && (completed.len() + scans.len() >= MAX_CANDIDATE_SEEDS
                || candidate_at_bytes.is_some_and(|b| bytes_read - b > EXTRA_SEED_BUDGET));
        if no_more_seeds && scans.is_empty() { break; }

        let (region_addr, buf) = match src.next_region() {
            Some(r) => r,
            None => break,
        };
        let n = buf.len();
        bytes_read += n as u64;
        let chunk = buf;
        regions_read += 1;

        // ── Step 1: append this chunk to every active scan and check for completion ──
        // search_from tracks where we left off so we only scan newly-appended bytes
        // (plus a small overlap for markers that straddle a region boundary).
        scans.retain_mut(|scan| {
            // The append is capped at what is left of the budget rather than
            // dropped for overrunning it. A blob that closes on the very last
            // byte the budget allows still parses.
            let remaining = MAX_SCAN.saturating_sub(scan.data.len());
            let exceeds_limit = chunk.len() > remaining;
            scan.data.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
            scan.latch.search(&scan.data);
            let Some(end_pos) = scan.latch.blob_end(&scan.data) else {
                if exceeds_limit {
                    warn!(target: "frameforge::blob_capture", scan_id = scan.id, max_mb = MAX_SCAN / 1024 / 1024, "scan exceeded size limit without end — dropped");
                    return false; // drop oversized scan
                }
                return true; // keep waiting for end
            };
            verify_blob_end_by_brace_count(&scan.data, end_pos, scan.id);
            match parse_full_account_blob(&scan.data) {
                Some(inv) => {
                    info!(
                        target: "frameforge::blob_capture",
                        scan_id = scan.id,
                        addr = format_args!("0x{:012x}", scan.seed_addr),
                        unique = inv.unique_items.len(),
                        stackable = inv.stackable_items.len(),
                        mods = inv.mods.len(),
                        "scan SUCCESS"
                    );
                    if save {
                        LAST_BLOB_REGION.store(scan.seed_addr as u64, std::sync::atomic::Ordering::Relaxed);
                        let name = format!("Actual_inventory_FULL_ACCOUNT_v{}_{}_{:02}.json", env!("CARGO_PKG_VERSION"), ts, saved + 1);
                        let path = blob_dir.join(&name);
                        if let Some(json) = extract_blob_json(&scan.data) {
                            if std::fs::write(&path, &json).is_ok() { saved += 1; }
                        }
                        blob_tx.send(inv).ok();
                        found_blob = true;
                    } else {
                        candidate_at_bytes.get_or_insert(bytes_read);
                        completed.push((scan.seed_addr, blob_digest(&scan.data), inv));
                    }
                }
                None => {
                    warn!(target: "frameforge::blob_capture", scan_id = scan.id, "end marker found but JSON parse failed — dropped");
                }
            }
            false // remove completed (or failed) scan
        });

        // ── Step 2: check if this chunk opens a new scan ──
        if no_more_seeds { continue; }

        let t2 = std::time::Instant::now();
        // Every region pays for this one search, since it gates both
        // prefix-buffer eligibility and qualification. The rest run only once a
        // region already looks like blob data. `/Lotus/` leads because an
        // inventory region contains it within the first few hundred bytes,
        // which cuts the anchor scans short. `qualifies` needs no explicit
        // blob-shape clause: both of its start conditions are &&-gated on
        // `blob_shaped`, so a region without Lotus paths or anchors can
        // never open a scan.
        let blob_shaped   = memchr::memmem::find(chunk, LOTUS_KEY).is_some()
            || ANCHORS.iter().any(|a| memchr::memmem::find(chunk, a).is_some());
        let has_start     = blob_shaped && memchr::memmem::find(chunk, START_MARKER).is_some();
        let has_alt_start = blob_shaped && !has_start
            && ALT_STARTS.iter().any(|a| memchr::memmem::find(chunk, a).is_some());
        let is_mission    = blob_shaped && memchr::memmem::find(chunk, MISSION_DELTA).is_some();
        let qualifies     = (has_start || has_alt_start) && !is_mission;
        t_search += t2.elapsed();

        // Accumulate regions with Lotus paths (no SubscribedToEmails, no mission delta) into
        // a pre-buffer.  When SubscribedToEmails is found in a later region, we prepend
        // contiguous pre-buffer regions so that the backward {"  search finds the true
        // outermost JSON opening rather than a nested {"$oid":…} inside the blob.
        if blob_shaped && !has_start && !is_mission {
            // Keep only the tail of large regions in the pre-buffer: a chunk
            // bigger than PRE_BUF_BYTES can never be fully kept, so trim it to
            // PRE_BUF_BYTES before enqueueing.
            let chunk_data = if n > PRE_BUF_BYTES {
                chunk[n - PRE_BUF_BYTES..].to_vec()
            } else {
                chunk.to_vec()
            };
            while pre_buf.iter().map(|p| p.data.len()).sum::<usize>() + chunk_data.len()
                > PRE_BUF_BYTES
                && !pre_buf.is_empty()
            {
                pre_buf.pop_front();
            }
            let stored_len = chunk_data.len();
            pre_buf.push_back(PreChunk {
                addr:     region_addr + (n - stored_len),
                end_addr: region_addr + n,
                data:     chunk_data,
            });
        }

        if qualifies {
            // Prepend any contiguous pre-buffer regions that immediately precede this one.
            // This recovers the full blob when the outer { lives in an earlier region and
            // SubscribedToEmails appears later (field order varies per account/build).
            let mut combined: Vec<u8> = Vec::new();
            // `(offset in combined, absolute address)` of every chunk spliced
            // in. The chain tolerates ≤4 KB address gaps that `combined` does
            // not represent. An offset into it therefore cannot be turned
            // into an address by adding it to the first chunk's base — it has
            // to be resolved against the chunk it falls in.
            let mut segments: Vec<(usize, usize)> = Vec::new();
            {
                let mut expect_end = region_addr;
                let mut chain: Vec<usize> = Vec::new();
                for (i, pc) in pre_buf.iter().enumerate().rev() {
                    // Allow ≤4 KB alignment gap between regions.
                    if pc.end_addr <= expect_end && pc.end_addr + 4096 >= expect_end {
                        chain.push(i);
                        expect_end = pc.addr;
                    } else if pc.end_addr < expect_end.saturating_sub(4096) {
                        break;
                    }
                }
                chain.reverse();
                for &i in &chain {
                    let pc = &pre_buf[i];
                    segments.push((combined.len(), pc.addr));
                    combined.extend_from_slice(&pc.data);
                }
            }
            segments.push((combined.len(), region_addr));
            combined.extend_from_slice(chunk);

            let (start_off, json_open) = blob_seed_offsets(&combined);

            // Absolute memory address of the seed start (for LAST_BLOB_REGION cache).
            let seed_addr = segments
                .iter()
                .rev()
                .find(|(offset, _)| *offset <= json_open)
                .map(|(offset, addr)| addr + (json_open - offset))
                .expect("segments cover offset 0 onward");

            let id = next_scan_id;
            next_scan_id += 1;
            starts_found += 1;
            let pre_bytes = combined.len() - n;
            debug!(
                target: "frameforge::blob_capture",
                scan_id = id,
                addr = format_args!("0x{region_addr:012x}"),
                start_off,
                json_open,
                seed = format_args!("0x{seed_addr:012x}"),
                pre_bytes,
                "scan started"
            );
            let seed = combined[json_open..].to_vec();

            if let Some(end_pos) = find_blob_end(&seed) {
                verify_blob_end_by_brace_count(&seed, end_pos, id);
                match parse_full_account_blob(&seed) {
                    Some(inv) => {
                        info!(
                            target: "frameforge::blob_capture",
                            scan_id = id,
                            addr = format_args!("0x{region_addr:012x}"),
                            unique = inv.unique_items.len(),
                            stackable = inv.stackable_items.len(),
                            "scan immediate SUCCESS"
                        );
                        if save {
                            LAST_BLOB_REGION.store(seed_addr as u64, std::sync::atomic::Ordering::Relaxed);
                            let name = format!("Actual_inventory_FULL_ACCOUNT_v{}_{}_{:02}.json", env!("CARGO_PKG_VERSION"), ts, saved + 1);
                            if let Some(json) = extract_blob_json(&seed) {
                                if std::fs::write(blob_dir.join(&name), &json).is_ok() { saved += 1; }
                            }
                            blob_tx.send(inv).ok();
                            found_blob = true;
                        } else {
                            candidate_at_bytes.get_or_insert(bytes_read);
                            completed.push((seed_addr, blob_digest(&seed), inv));
                        }
                    }
                    None => {
                        warn!(target: "frameforge::blob_capture", scan_id = id, "immediate end found but parse failed — dropping");
                    }
                }
            } else {
                scans.push(ActiveScan { data: seed, id, seed_addr, latch: EndMarkerLatch::default() });
            }
        }
    }

    let candidates = completed.len();
    if let Some((seed_addr, digest, inv)) = completed.into_iter().max_by_key(|(_, _, inv)| {
        inv.unique_items.len() + inv.stackable_items.len() + inv.mods.len()
    }) {
        LAST_BLOB_REGION.store(seed_addr as u64, std::sync::atomic::Ordering::Relaxed);
        found_blob = true;
        if digest_unchanged(digest) {
            debug!(target: "frameforge::blob_capture", addr = format_args!("0x{seed_addr:012x}"), candidates, "unchanged since last scan — not resent");
        } else {
            info!(
                target: "frameforge::blob_capture",
                addr = format_args!("0x{seed_addr:012x}"),
                candidates,
                unique = inv.unique_items.len(),
                stackable = inv.stackable_items.len(),
                mods = inv.mods.len(),
                "picked most complete candidate"
            );
            blob_tx.send(inv).ok();
        }
    }

    info!(
        target: "frameforge::blob_capture",
        regions_read,
        starts_found,
        saved,
        candidates,
        bytes_mb = bytes_read / 1_000_000,
        search_ms = t_search.as_secs_f64() * 1000.0,
        "capture done"
    );
    found_blob.then_some(saved)
}

// ─── Cheap probe ──────────────────────────────────────────────────────────────

/// What a probe of the cached blob address concluded.
///
/// `Unchanged` and `Updated` are definitive answers obtained for a few
/// megabytes of reads. `CacheMiss` is not: the game may have reallocated the
/// blob because the inventory changed, or the address may be stale for some
/// unrelated reason, and telling those apart costs a full region walk.
#[derive(Debug, PartialEq, Eq)]
pub enum ScanOutcome {
    /// Cached address hit, bytes identical to the last cycle.
    Unchanged,
    /// Blob parsed and sent through `blob_tx`.
    Updated,
    /// Cached address absent, stale, or unparseable. `blob_known` is false when
    /// no blob has been found yet (login screen), true when an address is
    /// remembered but no longer holds one.
    CacheMiss { blob_known: bool },
}

/// Map a cached-region scan onto a probe outcome, sending any fresh inventory.
pub(crate) fn probe_outcome(
    scan: Option<CachedBlobScan>,
    blob_tx: &std::sync::mpsc::Sender<BlobInventory>,
) -> ScanOutcome {
    match scan {
        Some(CachedBlobScan::Fresh(address, inventory)) => {
            debug!(
                addr = format_args!("0x{address:012x}"),
                unique = inventory.unique_items.len(),
                stackable = inventory.stackable_items.len(),
                "probe hit"
            );
            blob_tx.send(*inventory).ok();
            ScanOutcome::Updated
        }
        Some(CachedBlobScan::Unchanged) => ScanOutcome::Unchanged,
        None => ScanOutcome::CacheMiss { blob_known: has_cached_blob() },
    }
}

// ─── Inventory-sync marker, read from memory rather than from EE.log ──────────
//
// Warframe composes its log lines in process memory long before they reach
// EE.log: the game buffers writes and flushes in bursts, and sampling the live
// client showed the newest in-memory line running 23 s ahead of the newest line
// on disk. Tailing the file therefore reports an inventory sync at an unknown,
// variable delay, and that delay lands on every capture gated behind it.
//
// The formatted lines are findable by content, so no pointer chain and no
// per-build offsets are involved:
//
//   19761.848 Sys [Info]: OnInventoryResults completed in 339ms
//
// Only the log text holds ` Sys [Info]: ` preceded by a seconds-since-launch
// timestamp, and once the buffer is found its address caches like
// LAST_BLOB_REGION.

/// The formatted marker. Shared with the file tail rather than re-spelled: a
/// mismatch between the two readers degrades to plain interval polling, which
/// is hard to tell from working correctly.
const SYNC_MARKER: &[u8] = crate::log_parser::INVENTORY_SYNC_MARKER.as_bytes();

/// Present on every log line, so it identifies the buffer regardless of what
/// the game happens to have logged recently.
pub(crate) const LOG_LINE_MARKER: &[u8] = b" Sys [Info]: ";

/// The candidate buffers are a few MB against several GB of readable mappings,
/// so anything larger is some other allocation that happens to quote a log line.
pub(crate) const MAX_LOG_REGION: usize = 16 * 1024 * 1024;

pub(crate) static LAST_LOG_REGION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Probes still to skip before the cold search may run again.
pub(crate) static LOG_SEARCH_BACKOFF: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether the cold search is allowed to run on this probe. That search reads
/// every non-executable mapping under [`MAX_LOG_REGION`], hundreds of MB.
///
/// Without this, a client whose log buffers cannot be located pays a walk-sized
/// read on the monitor thread every couple of seconds for the whole session.
/// Backing off costs only latency: the marker is an optimisation, and the
/// EE.log tail reports the same syncs meanwhile.
pub(crate) fn cold_log_search_due() -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    LOG_SEARCH_BACKOFF
        .fetch_update(Relaxed, Relaxed, |left| Some(left.saturating_sub(1)))
        .is_ok_and(|left| left == 0)
}

/// Probes to sit out after a failed cold search, at the monitor's 2 s cadence.
pub(crate) const LOG_SEARCH_BACKOFF_PROBES: u64 = 30;

/// Game timestamp of the newest sync marker already reported, as `f64` bits.
static LAST_SYNC_TIMESTAMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Forget the log buffer's address and the marker baseline. Call alongside
/// [`reset_last_blob_region`] when the PID changes: the timestamps are seconds
/// since *that* client launched, so a baseline from the previous process would
/// swallow every marker the new one writes.
pub fn reset_log_region() {
    LAST_LOG_REGION.store(0, std::sync::atomic::Ordering::Relaxed);
    LAST_SYNC_TIMESTAMP.store(0, std::sync::atomic::Ordering::Relaxed);
    LOG_SEARCH_BACKOFF.store(0, std::sync::atomic::Ordering::Relaxed);
}

/// Seconds-since-launch stamp opening the line that `offset` falls inside, e.g.
/// `19761.848` from `19761.848 Sys [Info]: …`.
///
/// Both buffers hold complete formatted lines but end them differently: the
/// pending file-write buffer uses CRLF, the heap ring LF, so the search back
/// to the line start stops at either.
fn line_timestamp(chunk: &[u8], offset: usize) -> Option<f64> {
    let start = chunk[..offset]
        .iter()
        .rposition(|&byte| byte == b'\n' || byte == b'\r')
        .map_or(0, |index| index + 1);
    // `offset` lands on the space opening ` Sys [Info]: ` for one caller and
    // partway into the message for the other, so the stamp runs to whichever
    // comes first: the next space, or the marker itself.
    let line = &chunk[start..offset];
    let end = line.iter().position(|&byte| byte == b' ').unwrap_or(line.len());
    let stamp = std::str::from_utf8(&line[..end]).ok()?;
    // Reject anything that is not the timestamp shape: a bare integer or a
    // stray word would otherwise parse and then compare as a valid ordering.
    let (seconds, millis) = stamp.split_once('.')?;
    if seconds.is_empty()
        || !seconds.bytes().all(|byte| byte.is_ascii_digit())
        || millis.len() != 3
        || !millis.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    stamp.parse().ok()
}

/// True when `chunk` holds formatted log lines rather than, say, the `.rdata`
/// copy of the format string. The timestamp is what tells the two apart.
pub(crate) fn looks_like_log_buffer(chunk: &[u8]) -> bool {
    let mut from = 0;
    // A handful of probes is enough: the log text is dense with these, so a
    // buffer that fails several in a row is not it.
    for _ in 0..8 {
        let Some(hit) = memmem::find(&chunk[from..], LOG_LINE_MARKER) else { return false };
        let offset = from + hit;
        if line_timestamp(chunk, offset).is_some() {
            return true;
        }
        from = offset + LOG_LINE_MARKER.len();
    }
    false
}

/// Newest game timestamp among the sync markers in `chunk`.
///
/// Every match is examined rather than just the last, because the heap ring
/// wraps: the newest line is not necessarily the one at the highest address.
pub(crate) fn newest_sync_timestamp(chunk: &[u8]) -> Option<f64> {
    let mut newest: Option<f64> = None;
    let mut from = 0;
    while let Some(hit) = memmem::find(&chunk[from..], SYNC_MARKER) {
        let offset = from + hit;
        if let Some(stamp) = line_timestamp(chunk, offset) {
            newest = Some(newest.map_or(stamp, |best: f64| best.max(stamp)));
        }
        from = offset + SYNC_MARKER.len();
    }
    newest
}

/// Fold a freshly-observed marker timestamp into the baseline, reporting
/// whether it names a sync that has not been reported yet.
///
/// Any difference from the baseline counts, in both directions. The stamps are
/// seconds since the client launched, so the only way they run backwards is a
/// game restart, and the sync logged just after one is the login sync that
/// populates the inventory.
///
/// The first observation counts too, rather than being spent establishing a
/// baseline. A buffer that already holds markers at app start is reporting
/// history, but reporting it costs nothing, because the first capture walks
/// memory unconditionally and nothing reads the marker on that tick. Spending
/// the first observation would instead swallow the login sync after every
/// restart, since the PID change clears the baseline right before it arrives.
pub(crate) fn sync_marker_is_new(newest: Option<f64>) -> bool {
    let Some(newest) = newest else { return false };
    let previous = f64::from_bits(LAST_SYNC_TIMESTAMP.swap(newest.to_bits(), std::sync::atomic::Ordering::Relaxed));
    let is_new = newest != previous;
    if is_new {
        // Four in a 40-minute session, and the walk policy keys off them, so
        // they are logged rather than left to be inferred from the walks.
        info!(t = format_args!("{newest:.3}s"), "inventory sync marker");
    }
    is_new
}

#[cfg(test)]
mod seed_tests {
    use super::{enclosing_object_start, blob_seed_offsets, extract_blob_json, extract_blob_json_at, find_blob_end};
    use std::borrow::Cow;

    #[test]
    fn enclosing_finds_outer_brace() {
        let buf = b"{\"SubscribedToEmails\":1}";
        let off = buf.windows(b"SubscribedToEmails".len())
            .position(|w| w == b"SubscribedToEmails").unwrap();
        assert_eq!(enclosing_object_start(buf, off), Some(0));
    }

    #[test]
    fn enclosing_skips_nested_braces() {
        let buf = b"{\"nested\":{\"a\":1},\"SubscribedToEmails\":1}";
        let off = buf.windows(b"SubscribedToEmails".len())
            .position(|w| w == b"SubscribedToEmails").unwrap();
        assert_eq!(enclosing_object_start(buf, off), Some(0));
    }

    #[test]
    fn enclosing_returns_none_when_no_open_brace() {
        // Stale/freed blob — the outer { was overwritten
        let buf = b"x\"SubscribedToEmails\":1}";
        assert_eq!(enclosing_object_start(buf, 0), None);
    }

    #[test]
    fn seed_offsets_with_start_marker() {
        let buf = b"{\"SubscribedToEmails\":1,\"RegularCredits\":100}";
        let (marker_off, json_open) = blob_seed_offsets(buf);
        assert_eq!(json_open, 0);
        // Both markers are present; the primary one must win over the alt-start.
        assert_eq!(marker_off, 1);
    }

    #[test]
    fn seed_offsets_with_alt_start_regular_credits() {
        // No SubscribedToEmails — falls through to RegularCredits alt-start
        let buf = b"{\"RegularCredits\":999}";
        let (marker_off, json_open) = blob_seed_offsets(buf);
        assert_eq!(json_open, 0);
        assert_eq!(marker_off, 1);
    }

    #[test]
    fn seed_offsets_stale_blob_falls_back_to_marker() {
        // The outer { was overwritten — json_open falls back to marker_off
        let buf = b"x\"SubscribedToEmails\":1}";
        let (marker_off, json_open) = blob_seed_offsets(buf);
        assert_eq!(json_open, marker_off);
    }

    /// A freed copy of the blob can sit ahead of the live one with its marker
    /// intact but its opening brace overwritten. Brace-matching backward from
    /// that copy lands on a stray `{` in binary garbage ("key must be a string
    /// at line 1 column 2"), so the stale occurrence has to be skipped in
    /// favour of the live one.
    #[test]
    fn a_stale_headless_copy_is_skipped_for_the_live_blob() {
        let mut combined = b"\x00{J>\x01\x02 garbage ".to_vec();
        combined.extend_from_slice(br#""SubscribedToEmails":0,"RegularCredits":1,"#);
        combined.extend_from_slice(b"\x03\x04 more garbage ");
        let live_at = combined.len();
        combined.extend_from_slice(br#"{"SubscribedToEmails":0,"RegularCredits":42}"#);

        let (marker_at, seed_at) = blob_seed_offsets(&combined);
        assert_eq!(seed_at, live_at, "seed is the live copy's opening brace");
        assert!(marker_at > live_at, "the marker used is the live copy's");
    }

    /// With only the headless copy in the buffer, seeding at the marker lets
    /// the parser rebuild the object head instead of parsing garbage.
    #[test]
    fn a_lone_headless_copy_seeds_at_its_marker() {
        let mut combined = b"\x00{J>\x01\x02 garbage ".to_vec();
        let marker = combined.len();
        combined.extend_from_slice(br#""SubscribedToEmails":0,"RegularCredits":42,"#);

        let (marker_at, seed_at) = blob_seed_offsets(&combined);
        assert_eq!(marker_at, marker);
        assert_eq!(seed_at, marker, "seed skips the garbage brace");
    }

    #[test]
    fn mid_blob_marker_is_not_treated_as_end() {
        let raw = br#"{"SubscribedToEmails":0,"HWIDProtectEnabled":false,"MiscItems":[{"ItemType":"/x","ItemCount":1}]}"#;
        assert!(find_blob_end(raw).is_none());
    }

    #[test]
    fn marker_accepted_when_last_field() {
        let raw = br#"{"SubscribedToEmails":0,"MiscItems":[],"HWIDProtectEnabled":false}"#;
        assert_eq!(find_blob_end(raw), Some(raw.len()));
    }

    #[test]
    fn rightmost_valid_marker_wins() {
        let raw = br#"{"HWIDProtectEnabled":true,"DeathSquadable":false}"#;
        assert_eq!(find_blob_end(raw), Some(raw.len()));
    }

    #[test]
    fn blob_json_stops_at_the_closing_brace_of_the_object() {
        // A stitched scan buffer: the blob, then the rest of the memory region
        // it happened to end in.
        let mut raw = br#"{"SubscribedToEmails":0,"DeathSquadable":false}"#.to_vec();
        let blob_len = raw.len();
        raw.extend(std::iter::repeat_n(0xABu8, 1_000_000));

        let json = extract_blob_json(&raw).expect("end marker present");
        assert_eq!(json.len(), blob_len);
        assert!(serde_json::from_slice::<serde_json::Value>(&json).is_ok());
    }

    #[test]
    fn blob_json_reinstates_the_opening_brace_when_it_was_overwritten() {
        let mut raw = br#"x"SubscribedToEmails":0,"DeathSquadable":false}"#.to_vec();
        let blob_len = raw.len();
        raw.extend(std::iter::repeat_n(0xABu8, 1024));

        let json = extract_blob_json(&raw).expect("end marker present");
        assert_eq!(json.len(), blob_len);
        assert_eq!(json[0], b'{');
        assert!(serde_json::from_slice::<serde_json::Value>(&json).is_ok());
    }

    #[test]
    fn blob_json_ref_borrows_in_the_common_case_and_owns_in_the_fallback() {
        let intact = br#"{"SubscribedToEmails":0,"DeathSquadable":false}"#;
        assert!(matches!(extract_blob_json_at(intact, intact.len()), Some(Cow::Borrowed(_))));

        let overwritten = br#"x"SubscribedToEmails":0,"DeathSquadable":false}"#;
        assert!(matches!(extract_blob_json_at(overwritten, overwritten.len()), Some(Cow::Owned(_))));
    }
}

// LAST_BLOB_REGION and LAST_BLOB_DIGEST are process-global statics shared by
// every test in this binary. A bare reset-then-assert is enough isolation
// when the calls in between are nanoseconds apart (no other thread gets a
// window to interleave). A test driving a real region source reads another
// process's memory between touching the digest, which is long enough for
// another test's own digest write to land in the gap. Tests that scan through
// a region source take this lock so only one of them touches the shared
// statics at a time.
#[cfg(test)]
static BLOB_DIGEST_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Take the lock and clear the statics, so each test starts from a known
/// baseline instead of inheriting whatever the previous holder left behind.
///
/// The reset has to happen on entry, not on exit. The digest covers only the
/// blob's JSON, so two tests built on the same fixture produce the same digest,
/// and one of them would otherwise see its "first" sighting reported as
/// unchanged.
#[cfg(test)]
pub(crate) fn blob_digest_test_guard() -> std::sync::MutexGuard<'static, ()> {
    let guard = BLOB_DIGEST_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_last_blob_region();
    guard
}

#[cfg(test)]
mod blob_digest_tests {
    use super::{
        blob_digest_test_guard, blob_unchanged, forget_blob_digest, reset_last_blob_region,
        steady_state_notice_due,
    };

    #[test]
    fn digest_tracks_changes_and_resets() {
        let _digest_guard = blob_digest_test_guard();

        let blob = b"{\"SubscribedToEmails\":1,\"RegularCredits\":100}".to_vec();
        assert!(!blob_unchanged(&blob), "first call always reports changed");
        assert!(blob_unchanged(&blob), "identical bytes report unchanged");

        let mut mutated = blob.clone();
        mutated[0] = b'[';
        assert!(!blob_unchanged(&mutated), "a changed byte must report changed");
        assert!(blob_unchanged(&mutated), "the new bytes become the baseline");

        reset_last_blob_region();
        assert!(!blob_unchanged(&mutated), "reset forces the next call to report changed");
    }

    /// The probe stitches whole mappings, so the blob arrives with a tail of
    /// unrelated heap that a running client rewrites between probes. Digesting
    /// that tail is indistinguishable from the inventory itself changing, which
    /// reparses and re-emits a settled inventory on every probe.
    #[test]
    fn a_rewritten_tail_after_the_blob_is_not_a_change() {
        let _digest_guard = blob_digest_test_guard();

        let blob = br#"{"SubscribedToEmails":1,"DeathSquadable":false}"#;
        let mut first = blob.to_vec();
        first.extend_from_slice(b"\x00\x11garbage from a neighbouring allocation");
        let mut second = blob.to_vec();
        second.extend_from_slice(b"\xff\xfe an entirely different neighbour, and longer");

        assert!(!blob_unchanged(&first), "first sighting reports changed");
        assert!(blob_unchanged(&second), "same blob, different tail, is unchanged");
    }

    /// Probes run every couple of seconds and nearly all of them find the same
    /// bytes, so the steady-state notice has to be a transition rather than a
    /// per-probe line, otherwise it drowns out everything else in the log.
    #[test]
    fn the_steady_state_notice_fires_once_per_settle() {
        let _digest_guard = blob_digest_test_guard();

        let blob = b"{\"SubscribedToEmails\":1,\"RegularCredits\":100}".to_vec();
        assert!(!blob_unchanged(&blob), "first sighting reports changed");
        assert!(blob_unchanged(&blob), "second sighting is the steady state");
        assert!(steady_state_notice_due(), "entering the steady state logs once");
        assert!(!steady_state_notice_due(), "staying in it does not log again");

        let mut mutated = blob.clone();
        mutated[0] = b'[';
        assert!(!blob_unchanged(&mutated), "the bytes changed");
        assert!(blob_unchanged(&mutated), "and settled again");
        assert!(steady_state_notice_due(), "the next settle logs again");

        reset_last_blob_region();
        assert!(steady_state_notice_due(), "a new game process starts the cycle over");
    }

    // Unparseable bytes that persist across scan cycles must not start
    // reporting as unchanged — the skip paths read that as "already parsed
    // this", which would wedge the walk on a region that never parsed.
    #[test]
    fn forgetting_after_a_failed_parse_forces_a_retry() {
        let _digest_guard = blob_digest_test_guard();

        let garbage = b"{\"MiscItems\":[ truncated".to_vec();
        assert!(!blob_unchanged(&garbage), "first sighting reports changed");
        forget_blob_digest();
        assert!(!blob_unchanged(&garbage), "same bytes report changed again after a failed parse");
    }
}

/// LAST_LOG_REGION, LAST_SYNC_TIMESTAMP and LOG_SEARCH_BACKOFF are
/// process-global, and reset_log_region clears them all at once, so a test
/// that touches any of them races every other such test mid-sequence.
#[cfg(test)]
static LOG_STATE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) fn log_state_test_guard() -> std::sync::MutexGuard<'static, ()> {
    let guard = LOG_STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_log_region();
    guard
}

#[cfg(test)]
mod sync_marker_tests {
    use super::{
        cold_log_search_due, log_state_test_guard, looks_like_log_buffer, newest_sync_timestamp,
        reset_log_region, sync_marker_is_new, LOG_SEARCH_BACKOFF, LOG_SEARCH_BACKOFF_PROBES,
    };
    use crate::log_watcher::note_inventory_sync;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn a_failed_cold_search_sits_out_the_next_probes() {
        let _guard = log_state_test_guard();
        assert!(cold_log_search_due(), "the first search runs");

        LOG_SEARCH_BACKOFF.store(LOG_SEARCH_BACKOFF_PROBES, std::sync::atomic::Ordering::Relaxed);
        for probe in 0..LOG_SEARCH_BACKOFF_PROBES {
            assert!(!cold_log_search_due(), "probe {probe} searched during the backoff");
        }
        assert!(cold_log_search_due(), "the search resumes once the backoff expires");

        // A PID change clears it: the new client's buffers are worth looking for
        // straight away.
        LOG_SEARCH_BACKOFF.store(LOG_SEARCH_BACKOFF_PROBES, std::sync::atomic::Ordering::Relaxed);
        reset_log_region();
        assert!(cold_log_search_due());
    }

    /// The heap ring uses LF, the pending file-write buffer CRLF, and the
    /// marker has to be found in either.
    #[test]
    fn marker_is_read_from_both_buffer_shapes() {
        let ring = b"19760.121 Sys [Info]: SyncInventoryFromDB\n\
                     19761.848 Sys [Info]: OnInventoryResults completed in 339ms\n";
        assert_eq!(newest_sync_timestamp(ring), Some(19761.848));

        let pending = b"19760.121 Sys [Info]: SyncInventoryFromDB\r\n\
                        19761.848 Sys [Info]: OnInventoryResults completed in 339ms\r\n";
        assert_eq!(newest_sync_timestamp(pending), Some(19761.848));
    }

    /// The ring wraps, so the newest line is not the one at the highest
    /// address. Taking the last match would report an already-seen sync.
    #[test]
    fn newest_marker_wins_regardless_of_position() {
        let wrapped = b"19999.500 Sys [Info]: OnInventoryResults completed in 41ms\n\
                        11000.000 Sys [Info]: OnInventoryResults completed in 88ms\n";
        assert_eq!(newest_sync_timestamp(wrapped), Some(19999.500));
    }

    /// `OnInventoryResults completed in` also exists as a read-only format
    /// string, which carries no timestamp and must not be mistaken for a line
    /// the game actually wrote.
    #[test]
    fn format_string_without_a_timestamp_is_not_a_marker() {
        assert_eq!(newest_sync_timestamp(b"OnInventoryResults completed in %dms\0"), None);
        assert!(!looks_like_log_buffer(b"Sys [Info]: %s\0 Sys [Info]: %s\0"));
        assert!(looks_like_log_buffer(b"19761.848 Sys [Info]: Revive completed on KubrowPetAvatar14482\n"));
    }

    #[test]
    fn baseline_reports_only_unseen_syncs() {
        let _guard = log_state_test_guard();
        assert!(sync_marker_is_new(Some(100.000)), "the first marker seen is not yet reported");
        assert!(!sync_marker_is_new(Some(100.000)), "the same sync must not report twice");
        assert!(sync_marker_is_new(Some(140.250)), "a later sync reports");
        // Seconds since launch, so a stamp running backwards means the client
        // restarted; ignoring it would swallow markers until the new session
        // outran the old one.
        assert!(sync_marker_is_new(Some(12.500)), "a restarted client reports again");
        assert!(!sync_marker_is_new(None), "no marker in the buffer reports nothing");
        reset_log_region();
    }

    /// The PID change that clears the baseline lands moments before the login
    /// sync, which is the marker the gate is there to catch. Spending the
    /// first observation on a baseline would drop it on every restart.
    #[test]
    fn login_sync_after_a_restart_is_reported() {
        let _guard = log_state_test_guard();
        assert!(sync_marker_is_new(Some(9821.400)), "a marker from the previous client");
        reset_log_region();
        assert!(sync_marker_is_new(Some(13.036)), "the new client's login sync must report");
    }

    #[test]
    fn tail_line_already_reported_from_memory_is_not_rearmed() {
        let _guard = log_state_test_guard();
        let pending = AtomicBool::new(false);
        assert!(sync_marker_is_new(Some(19761.848)));
        note_inventory_sync("19761.848 Sys [Info]: OnInventoryResults completed in 339ms\n", &pending);
        assert!(!pending.load(Ordering::SeqCst));
    }

    #[test]
    fn tail_line_memory_missed_arms_once() {
        let _guard = log_state_test_guard();
        let pending = AtomicBool::new(false);
        assert!(sync_marker_is_new(Some(19761.848)));
        note_inventory_sync(
            "19800.000 Sys [Info]: OnInventoryResults completed in 41ms\n\
             19900.500 Sys [Info]: OnInventoryResults completed in 88ms\n",
            &pending,
        );
        assert!(pending.load(Ordering::SeqCst));
        assert!(!sync_marker_is_new(Some(19900.500)), "memory must not report the tail's sync again");
    }

    #[test]
    fn tail_line_from_a_restarted_client_arms() {
        let _guard = log_state_test_guard();
        let pending = AtomicBool::new(false);
        assert!(sync_marker_is_new(Some(9821.400)));
        note_inventory_sync("13.036 Sys [Info]: OnInventoryResults completed in 339ms\n", &pending);
        assert!(pending.load(Ordering::SeqCst));
    }

    #[test]
    fn tail_line_without_a_stamp_still_arms() {
        let _guard = log_state_test_guard();
        let pending = AtomicBool::new(false);
        assert!(sync_marker_is_new(Some(19761.848)));
        note_inventory_sync("Sys [Info]: OnInventoryResults completed in 339ms\n", &pending);
        assert!(pending.load(Ordering::SeqCst));
    }
}

#[cfg(test)]
mod credential_scan_tests {
    use super::{scan_auth_credentials, scan_steam_id};

    #[test]
    fn auth_credentials_finds_json_form() {
        let buf = br#"{"id":"594144e63ade7f2f2091c48e","Nonce":123456789}"#;
        let (account_id, nonce) = scan_auth_credentials(buf).expect("should find credentials");
        assert_eq!(account_id, "594144e63ade7f2f2091c48e");
        assert_eq!(nonce, "123456789");
    }

    #[test]
    fn auth_credentials_finds_nonce_ahead_of_id() {
        let buf = br#"{"DisplayName":"x","Nonce":123456789,"BuildLabel":"y","id":"594144e63ade7f2f2091c48e","Token":"z"}"#;
        let (account_id, nonce) = scan_auth_credentials(buf).expect("should find credentials");
        assert_eq!(account_id, "594144e63ade7f2f2091c48e");
        assert_eq!(nonce, "123456789");
    }

    #[test]
    fn auth_credentials_prefers_the_nonce_after_the_id_over_an_earlier_object() {
        let buf = br#"{"Nonce":null}{"Nonce":999999999}{"id":"594144e63ade7f2f2091c48e","Nonce":123456789}"#;
        let (_, nonce) = scan_auth_credentials(buf).expect("should find credentials");
        assert_eq!(nonce, "123456789");
    }

    #[test]
    fn auth_credentials_rejects_a_nonce_cut_off_by_the_buffer_end() {
        let buf = br#"{"id":"594144e63ade7f2f2091c48e","Nonce":123456"#;
        assert_eq!(scan_auth_credentials(buf), None);
        let buf = b"accountId=594144e63ade7f2f2091c48e&nonce=123456";
        assert_eq!(scan_auth_credentials(buf), None);
    }

    #[test]
    fn auth_credentials_finds_url_encoded_form() {
        let buf = b"accountId=594144e63ade7f2f2091c48e&nonce=123456789&ct=STM";
        let (account_id, nonce) = scan_auth_credentials(buf).expect("should find credentials");
        assert_eq!(account_id, "594144e63ade7f2f2091c48e");
        assert_eq!(nonce, "123456789");
    }

    #[test]
    fn auth_credentials_none_on_no_match() {
        let buf = b"nothing interesting in here at all";
        assert_eq!(scan_auth_credentials(buf), None);
    }

    #[test]
    fn steam_id_finds_value_past_false_starts() {
        let buf = b"ssssssssteamId=steamId=76561198012345678";
        let sid = scan_steam_id(buf).expect("should find steam id");
        assert_eq!(sid, "76561198012345678");
    }

    #[test]
    fn steam_id_none_on_no_match() {
        let buf = b"steamId=short";
        assert_eq!(scan_steam_id(buf), None);
    }
}

#[cfg(test)]
mod stitch_engine_tests {
    use super::{blob_digest_test_guard, parse_full_account_blob, reset_last_blob_region, stitch_blobs, BlobAffiliation, BlobInventory, BlobMission};
    use crate::mem_regions::RecordedRegions;

    /// Carries every section `parse_full_account_blob`'s completeness checks
    /// require (`CORE_SECTIONS`, 50 KB of padding, one owned Warframe), or the
    /// engine is never reached at all. `fields` is interpolated last so a test's
    /// override (e.g. `"RegularCredits":42`) wins over the section's default,
    /// because a JSON object with a duplicate key keeps the last occurrence's value.
    fn make_blob(fields: &str) -> Vec<u8> {
        make_blob_with_xp_info(fields, "[]")
    }

    fn make_blob_with_xp_info(fields: &str, xp_info: &str) -> Vec<u8> {
        let padding = "x".repeat(60_000);
        format!(
            r#"{{"SubscribedToEmails":0,
"RegularCredits":0,"FusionPoints":0,"PremiumCredits":0,"PremiumCreditsFree":0,"PlayerLevel":0,
"FlavourItems":[],"InfestedFoundry":{{}},"PendingRecipes":[],"RawUpgrades":[],"Upgrades":[],"WeaponSkins":[],"XPInfo":{xp_info},
"Suits":[{{"ItemType":"/Lotus/Powersuits/Mag/Mag","XP":0}}],"LongGuns":[],"Pistols":[],"Melee":[],"SpaceSuits":[],"SpaceMelee":[],"SpaceGuns":[],"Sentinels":[],"SentinelWeapons":[],"KubrowPets":[],"OperatorAmps":[],"MechSuits":[],
"MiscItems":[],"Recipes":[],"FusionTreasures":[],"CrewShipRawSalvage":[],"ShipDecorations":[],
"_pad":"{padding}",
{fields},
"DeathSquadable":false}}"#
        )
        .into_bytes()
    }

    #[test]
    fn xp_info_distinguishes_empty_from_absent() {
        let empty = parse_full_account_blob(&make_blob(r#""RegularCredits":1"#)).expect("parses");
        assert_eq!(empty.mastery_xp.as_ref().map(|xp| xp.len()), Some(0));

        let credited = parse_full_account_blob(&make_blob_with_xp_info(
            r#""RegularCredits":1"#, r#"[{"ItemType":"/Lotus/Weapons/Tenno/Rifle/Braton","XP":450000}]"#,
        )).expect("parses");
        assert_eq!(credited.mastery_xp.expect("array").get("/Lotus/Weapons/Tenno/Rifle/Braton"), Some(&450_000));

        let absent = parse_full_account_blob(&make_blob_with_xp_info(r#""RegularCredits":7"#, "null")).expect("still parses");
        assert!(absent.mastery_xp.is_none());
        assert_eq!(absent.credits, 7);
    }

    /// A capture with every Drifter track at 10 carried `LPP_DRIFTER: 0`
    /// while `LPP_SPACE` held 89,930 next to unmaxed Railjack tracks, so the
    /// `LPP_*` fields are banked points, not lifetime earnings.
    #[test]
    fn player_skills_are_carried_as_named_numbers_and_absent_when_missing() {
        let captured = parse_full_account_blob(&make_blob(
            r#""RegularCredits":1,"PlayerSkills":{"LPP_SPACE":89930,"LPS_GUNNERY":8,"LPS_ENGINEERING":8,"LPS_TACTICAL":10,"LPS_PILOTING":9,"LPP_DRIFTER":0,"LPS_DRIFT_RIDING":10,"LPS_DRIFT_COMBAT":10,"LPS_DRIFT_OPPORTUNITY":10,"LPS_DRIFT_ENDURANCE":10,"LPS_COMMAND":10,"Note":"ignored"}"#,
        )).expect("parses");
        let skills = captured.player_skills.expect("object");
        assert_eq!(skills.len(), 11);
        assert_eq!((skills["LPP_SPACE"], skills["LPS_GUNNERY"], skills["LPP_DRIFTER"], skills["LPS_DRIFT_ENDURANCE"]), (89_930, 8, 0, 10));

        let empty = parse_full_account_blob(&make_blob(r#""RegularCredits":1,"PlayerSkills":{}"#)).expect("parses");
        assert_eq!(empty.player_skills.as_ref().map(|s| s.len()), Some(0));

        assert!(parse_full_account_blob(&make_blob(r#""RegularCredits":1"#)).expect("parses").player_skills.is_none());
        assert!(parse_full_account_blob(&make_blob(r#""RegularCredits":1,"PlayerSkills":null"#)).expect("parses").player_skills.is_none());
    }

    #[test]
    fn missions_distinguish_empty_from_absent_and_keep_the_tier() {
        let absent = parse_full_account_blob(&make_blob(r#""RegularCredits":1"#)).expect("parses");
        assert!(absent.missions.is_none());

        let empty = parse_full_account_blob(&make_blob(r#""RegularCredits":1,"Missions":[]"#)).expect("parses");
        assert_eq!(empty.missions.as_ref().map(|m| m.len()), Some(0));

        let cleared = parse_full_account_blob(&make_blob(
            r#""RegularCredits":1,"Missions":[{"Completes":14,"Tier":1,"Tag":"SolNode27"},{"Completes":2,"Tag":"EarthToVenusJunction"},{"Tag":"SolNode1"},{"Completes":3}]"#,
        )).expect("parses");
        let missions = cleared.missions.expect("array");
        assert_eq!(missions.get("SolNode27"), Some(&BlobMission { completes: 14, tier: Some(1) }));
        assert_eq!(missions.get("EarthToVenusJunction"), Some(&BlobMission { completes: 2, tier: None }));
        assert_eq!(missions.len(), 2, "an entry without both tag and count is dropped");
    }

    #[test]
    fn affiliations_keep_standing_and_title_and_skip_malformed_entries() {
        let absent = parse_full_account_blob(&make_blob(r#""RegularCredits":1"#)).expect("parses");
        assert!(absent.affiliations.is_none());

        let empty = parse_full_account_blob(&make_blob(r#""RegularCredits":1,"Affiliations":[]"#)).expect("parses");
        assert_eq!(empty.affiliations.as_ref().map(|a| a.len()), Some(0));

        let captured = parse_full_account_blob(&make_blob(
            r#""RegularCredits":1,"Affiliations":[{"Standing":334561,"Title":5,"FreeFavorsEarned":[1,2],"Tag":"CetusSyndicate"},{"Initiated":true,"Standing":61579,"Tag":"LibrarySyndicate"},{"Standing":-71000,"Title":-2,"Tag":"NewLokaSyndicate"},{"Title":3,"Tag":"NoStanding"},{"Standing":5,"Title":1},{"Standing":"5","Title":1,"Tag":"TextStanding"},{"Standing":5,"Title":"1","Tag":"TextTitle"}]"#,
        )).expect("parses");
        let affiliations = captured.affiliations.expect("array");
        assert_eq!(affiliations.get("CetusSyndicate"), Some(&BlobAffiliation { standing: 334_561, title: 5 }));
        assert_eq!(affiliations.get("LibrarySyndicate"), Some(&BlobAffiliation { standing: 61_579, title: 0 }), "no Title is rank 0");
        assert_eq!(affiliations.get("NewLokaSyndicate"), Some(&BlobAffiliation { standing: -71_000, title: -2 }));
        assert_eq!(affiliations.len(), 3, "entries without a tag or with a non-numeric standing or title are dropped");
    }

    fn run(regions: Vec<(usize, Vec<u8>)>) -> Option<BlobInventory> {
        // The engine withholds a winner whose bytes match the last digest, which
        // is process-wide state shared with every other test that touches it.
        let _digest_guard = blob_digest_test_guard();
        reset_last_blob_region();
        let mut src = RecordedRegions::new(regions);
        let (tx, rx) = std::sync::mpsc::channel();
        let dir = std::env::temp_dir();
        stitch_blobs(&mut src, &dir, "test", tx, false);
        rx.try_recv().ok()
    }

    #[test]
    fn single_region_blob_is_parsed() {
        let blob = make_blob(r#""RegularCredits":12345"#);
        let inv = run(vec![(0x1000, blob)]).expect("should parse");
        assert_eq!(inv.credits, 12345);
    }

    #[test]
    fn blob_spanning_two_regions_is_stitched() {
        let blob = make_blob(r#""RegularCredits":999"#);
        let mid = blob.len() / 2;
        let r1 = (0x1000, blob[..mid].to_vec());
        let r2 = (0x1000 + mid, blob[mid..].to_vec());
        let inv = run(vec![r1, r2]).expect("should stitch and parse");
        assert_eq!(inv.credits, 999);
    }

    #[test]
    fn mission_delta_region_is_skipped() {
        let delta = b"\"InventoryChanges\":[{\"Credits\":1}]".to_vec();
        let blob  = make_blob(r#""RegularCredits":77"#);
        // Delta at a lower address; real blob follows.
        let inv = run(vec![(0x1000, delta), (0x2000, blob)]).expect("real blob should win");
        assert_eq!(inv.credits, 77);
    }

    #[test]
    fn oversized_scan_is_dropped_and_does_not_panic() {
        // First region qualifies (has start marker) but never closes;
        // second region is the real complete blob.
        let mut open = make_blob(r#""RegularCredits":1"#);
        // Strip the closing brace so it looks like a truncated blob.
        open.pop();
        // Pad it past MAX_SCAN so the engine drops it.
        open.extend(vec![b' '; super::MAX_SCAN + 1]);

        let real = make_blob(r#""RegularCredits":42"#);
        let inv = run(vec![(0x1000, open), (0x9000_0000, real)]).expect("real blob should parse");
        assert_eq!(inv.credits, 42);
    }

    fn live_blob() -> Vec<u8> {
        make_blob(
            r#""RegularCredits":2,"Suits":[{"ItemType":"/Lotus/Powersuits/A/A"},{"ItemType":"/Lotus/Powersuits/B/B"},{"ItemType":"/Lotus/Powersuits/C/C"}]"#,
        )
    }

    #[test]
    fn stale_copy_at_a_lower_address_does_not_beat_the_live_one() {
        let stale = make_blob(r#""RegularCredits":1"#);
        let inv = run(vec![(0x1000, stale), (0x9000, live_blob())]).expect("should pick a candidate");
        assert_eq!(inv.credits, 2);
        assert_eq!(inv.unique_items.len(), 3);
    }

    #[test]
    fn stale_copy_at_a_higher_address_does_not_beat_the_live_one() {
        let stale = make_blob(r#""RegularCredits":1"#);
        let inv = run(vec![(0x1000, live_blob()), (0x9000, stale)]).expect("should pick a candidate");
        assert_eq!(inv.credits, 2);
        assert_eq!(inv.unique_items.len(), 3);
    }

    /// The scan falls back to file-backed regions when the anonymous walk
    /// reports `None`, so an unchanged winner must still count as found.
    #[test]
    fn unchanged_winner_is_found_but_not_resent() {
        let _digest_guard = blob_digest_test_guard();
        reset_last_blob_region();
        let dir = std::env::temp_dir();
        let walk = || {
            let mut src = RecordedRegions::new(vec![(0x1000, live_blob())]);
            let (tx, rx) = std::sync::mpsc::channel();
            let found = stitch_blobs(&mut src, &dir, "test", tx, false);
            (found, rx.try_recv().is_ok())
        };
        assert_eq!(walk(), (Some(0), true));
        assert_eq!(walk(), (Some(0), false));
    }
}

#[cfg(test)]
mod section_baseline_tests {
    use super::{parse_full_account_blob, SectionBaseline, MAX_MISSING_STREAK};

    /// Account with only the core sections — no Sentinels, KubrowPets, MechSuits etc.
    fn minimal_account_blob() -> Vec<u8> {
        let padding = "x".repeat(60_000);
        format!(
            r#"{{"SubscribedToEmails":0,"RegularCredits":5,"PlayerLevel":3,"XPInfo":[],
"Suits":[{{"ItemType":"/Lotus/Powersuits/Test/Test"}}],"MiscItems":[],"RawUpgrades":[],
"_pad":"{padding}","DeathSquadable":false}}"#
        )
        .into_bytes()
    }

    fn keys(v: &[&str]) -> Vec<String> { v.iter().map(|s| s.to_string()).collect() }

    #[test]
    fn account_without_optional_sections_is_accepted() {
        let inv = parse_full_account_blob(&minimal_account_blob()).expect("core-only account must parse");
        assert_eq!(inv.credits, 5);
        assert!(inv.sections.iter().any(|s| s == "Suits"));
        assert!(!inv.sections.iter().any(|s| s == "Sentinels"));
    }

    #[test]
    fn kubrow_pets_section_captures_both_true_companions_and_infested_variants() {
        let padding = "x".repeat(60_000);
        let blob = format!(
            r#"{{"SubscribedToEmails":0,"RegularCredits":5,"PremiumCredits":0,"PlayerLevel":3,"XPInfo":[],
"Suits":[{{"ItemType":"/Lotus/Powersuits/Test/Test"}}],"MiscItems":[],"RawUpgrades":[],"Upgrades":[],"MechSuits":[],
"KubrowPets":[
{{"ItemType":"/Lotus/Types/Game/KubrowPet/FurtiveKubrowPetPowerSuit","Details":{{"Name":"Rex"}}}},
{{"ItemType":"/Lotus/Types/Friendly/Pets/CreaturePets/VulpineInfestedCatbrowPetPowerSuit","Details":{{"Name":"Sly"}}}}
],
"_pad":"{padding}","DeathSquadable":false}}"#
        );
        let inv = parse_full_account_blob(blob.as_bytes()).expect("blob with a KubrowPets section must parse");
        assert_eq!(inv.companions.len(), 2, "both the true Kubrow and the Infested Vulpaphyla must reach blob.companions");
        assert!(inv.companions.iter().any(|c| c.item_type == "/Lotus/Types/Game/KubrowPet/FurtiveKubrowPetPowerSuit"));
        assert!(inv.companions.iter().any(|c| c.item_type == "/Lotus/Types/Friendly/Pets/CreaturePets/VulpineInfestedCatbrowPetPowerSuit"));
    }

    #[test]
    fn identical_blobs_hash_equal_and_changed_content_differs() {
        let a = parse_full_account_blob(&minimal_account_blob()).unwrap();
        let b = parse_full_account_blob(&minimal_account_blob()).unwrap();
        assert_ne!(a.content_hash, 0);
        assert_eq!(a.content_hash, b.content_hash);

        let changed = String::from_utf8(minimal_account_blob()).unwrap()
            .replace("\"RegularCredits\":5", "\"RegularCredits\":6");
        let c = parse_full_account_blob(changed.as_bytes()).unwrap();
        assert_ne!(a.content_hash, c.content_hash);
    }

    #[test]
    fn blob_missing_a_core_section_is_rejected() {
        let s = String::from_utf8(minimal_account_blob()).unwrap().replace("\"MiscItems\":[],", "");
        assert!(parse_full_account_blob(s.as_bytes()).is_none());
    }

    #[test]
    fn first_blob_is_accepted_and_sets_baseline() {
        let mut b = SectionBaseline::default();
        assert_eq!(b.evaluate(&keys(&["A", "B"])), Ok(true));
        assert_eq!(b.keys(), vec!["A", "B"]);
    }

    #[test]
    fn identical_blob_does_not_change_baseline() {
        let mut b = SectionBaseline::from_keys(keys(&["A", "B"]));
        assert_eq!(b.evaluate(&keys(&["B", "A"])), Ok(false));
    }

    #[test]
    fn gaining_a_section_is_accepted() {
        let mut b = SectionBaseline::from_keys(keys(&["A", "B"]));
        assert_eq!(b.evaluate(&keys(&["A", "B", "C"])), Ok(true));
        assert_eq!(b.keys(), vec!["A", "B", "C"]);
    }

    #[test]
    fn truncated_blob_after_good_blob_is_rejected() {
        let mut b = SectionBaseline::from_keys(keys(&["A", "B", "C"]));
        assert_eq!(b.evaluate(&keys(&["B", "C"])), Err(keys(&["A"])));
        // Baseline untouched: the next complete blob is still accepted unchanged.
        assert_eq!(b.evaluate(&keys(&["A", "B", "C"])), Ok(false));
    }

    #[test]
    fn interleaved_good_blobs_reset_the_streak() {
        let mut b = SectionBaseline::from_keys(keys(&["A", "B"]));
        for _ in 0..(MAX_MISSING_STREAK * 3) {
            assert!(b.evaluate(&keys(&["B"])).is_err());
            assert_eq!(b.evaluate(&keys(&["A", "B"])), Ok(false));
        }
    }

    #[test]
    fn persistently_missing_section_is_eventually_accepted() {
        let mut b = SectionBaseline::from_keys(keys(&["A", "B"]));
        for _ in 0..(MAX_MISSING_STREAK - 1) {
            assert!(b.evaluate(&keys(&["B"])).is_err());
        }
        assert_eq!(b.evaluate(&keys(&["B"])), Ok(true));
        assert_eq!(b.keys(), vec!["B"]);
    }
}
