//! Where FrameForge keeps its files.
//!
//! Everything used to sit in a single directory next to the database. The four
//! functions below split it along the XDG roles instead: throwaway downloads in
//! the cache root, the user's settings in the config root, the database and the
//! auction IDs in the data root, and logs, debug dumps and scan results in the
//! state root.
//! `migrate` carries the irreplaceable files over from the old layout.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use tracing::{info, warn};

const APP_DIR: &str = "frameforge";

#[derive(Debug)]
pub enum PathError {
    MissingPlatformDir(&'static str),
    CreateDirectory { path: PathBuf, source: io::Error },
}

impl std::fmt::Display for PathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingPlatformDir(role) => write!(f, "platform {role} directory is unavailable"),
            Self::CreateDirectory { path, source } => {
                write!(f, "cannot create {}: {source}", path.display())
            }
        }
    }
}

impl std::error::Error for PathError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::MissingPlatformDir(_) => None,
            Self::CreateDirectory { source, .. } => Some(source),
        }
    }
}

/// Layout used before the XDG split, still on disk for anyone upgrading.
const LEGACY_DIR: &str = "warframe-companion";

/// When set, all four roots become subdirectories of this path. Tests use it to
/// keep off the real user directories, and `FRAMEFORGE_ROOT` sets it so a
/// development run leaves the installed app's files alone.
static ROOT_OVERRIDE: OnceLock<PathBuf> = OnceLock::new();

pub fn root() -> Option<&'static Path> {
    ROOT_OVERRIDE.get().map(PathBuf::as_path)
}

/// Dev and installed runs share the temp directory, so a marker there from a
/// reset in one would wipe the other's database on its next launch.
pub fn factory_reset_marker() -> PathBuf {
    match root() {
        Some(root) => root.join("factory-reset"),
        None => std::env::temp_dir().join("frameforge_factory_reset"),
    }
}

/// Made absolute because Tauri resolves a relative directory override against
/// the binary's directory, while `FRAMEFORGE_ROOT` is relative to the cwd.
pub fn webview_dir(root: &Path) -> PathBuf {
    std::path::absolute(root)
        .unwrap_or_else(|_| root.to_path_buf())
        .join("webview")
}

/// Fails if a root has already been chosen, which is why tests share one.
#[cfg(test)]
pub fn set_root_override(root: PathBuf) -> Result<(), PathBuf> {
    ROOT_OVERRIDE.set(root)
}

pub struct Roots {
    pub config: PathBuf,
    pub data: PathBuf,
    pub cache: PathBuf,
    pub state: PathBuf,
}

/// The only place directories get created: the lookups below are pure so hot
/// callers can use them freely. A root deleted mid-session comes back through
/// the write helpers, which recreate the parent of whatever they write.
pub fn init() -> Result<Roots, PathError> {
    if let Some(root) = std::env::var_os("FRAMEFORGE_ROOT").filter(|root| !root.is_empty()) {
        let _ = ROOT_OVERRIDE.set(PathBuf::from(root));
    }
    Ok(Roots {
        config: ensure(config_dir()?)?,
        data: ensure(data_dir()?)?,
        cache: ensure(cache_dir()?)?,
        state: ensure(state_dir()?)?,
    })
}

/// Doing nothing when the old directory is gone makes the migration safe to
/// run on every launch, so no marker file records that it ran.
pub fn migrate(roots: &Roots) {
    touch_cache_tag(&roots.cache);
    // First, so a scan file already in the cache dir beats an older legacy copy.
    move_scan_state(&roots.cache, &roots.state);
    migrate_into(&legacy_root(), &roots.config, &roots.data, &roots.state);
}

/// Downloaded catalogues, price snapshots, item images, OCR models: anything
/// that can be fetched again.
pub fn cache_dir() -> Result<PathBuf, PathError> {
    match ROOT_OVERRIDE.get() {
        Some(root) => Ok(root.join("cache")),
        None => base(dirs::cache_dir(), "cache"),
    }
}

/// settings.json.
pub fn config_dir() -> Result<PathBuf, PathError> {
    match ROOT_OVERRIDE.get() {
        Some(root) => Ok(root.join("config")),
        None => base(dirs::config_dir(), "config"),
    }
}

/// data.db and the WFM auction IDs: user state that no refetch can rebuild.
pub fn data_dir() -> Result<PathBuf, PathError> {
    match ROOT_OVERRIDE.get() {
        Some(root) => Ok(root.join("data")),
        None => base(dirs::data_dir(), "data"),
    }
}

/// Logs, session transcripts, screenshot dumps, scan results.
pub fn state_dir() -> Result<PathBuf, PathError> {
    match ROOT_OVERRIDE.get() {
        Some(root) => Ok(root.join("state")),
        // Only Linux defines a state directory; elsewhere this material sits
        // with the rest of the app data.
        None => base(dirs::state_dir().or_else(dirs::data_dir), "state"),
    }
}

/// Tells backup and sync tools to skip the directory
/// (https://bford.info/cachedir/). Advisory only: a tag that cannot be written
/// costs some backup space, not a launch.
fn touch_cache_tag(cache: &Path) {
    let tag = cache.join("CACHEDIR.TAG");
    if tag.exists() {
        return;
    }
    if let Err(e) = fs::write(
        &tag,
        "Signature: 8a477f597d28d172789f06886806bc55\n\
         # This file is a cache directory tag created by FrameForge.\n\
         # For information about cache directory tags see https://bford.info/cachedir/\n",
    ) {
        warn!("cannot write {}: {e}", tag.display());
    }
}

fn base(dir: Option<PathBuf>, role: &'static str) -> Result<PathBuf, PathError> {
    dir.map(|dir| dir.join(APP_DIR))
        .ok_or(PathError::MissingPlatformDir(role))
}

fn ensure(dir: PathBuf) -> Result<PathBuf, PathError> {
    fs::create_dir_all(&dir).map_err(|source| PathError::CreateDirectory {
        path: dir.clone(),
        source,
    })?;
    Ok(dir)
}

fn legacy_root() -> PathBuf {
    match ROOT_OVERRIDE.get() {
        Some(root) => root.join("legacy"),
        None => dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(LEGACY_DIR),
    }
}

/// No build reads these caches any more. Early builds also wrote them into the
/// new cache directory, so the sweep removes them there as well as from the old
/// layout.
const RETIRED_CACHE_FILES: &[&str] = &[
    "items_cache.json",
    "recipes_cache.json",
    "relic_drops_cache.json",
    "relic_rewards_cache.json",
    "wfm_top_cache.json",
    "syndicate_catalog.json",
    "relics_run_prices.json",
];

const LEGACY_CACHE_DIRS: &[&str] = &["img_cache", "ocr_models"];

/// Only a live game scan can produce these again, so they live in the state
/// root: backup tools skip the cache root and cache cleaners may wipe it.
const SCAN_STATE_FILES: &[&str] = &[
    "quantities_cache.json",
    "inventory_state_cache.json",
    "section_baseline.json",
];

/// Scan files that earlier builds wrote to the cache root. A copy already in
/// the state root wins and the stale one is dropped.
fn move_scan_state(cache: &Path, state: &Path) {
    for name in SCAN_STATE_FILES {
        let (src, dst) = (cache.join(name), state.join(name));
        move_file(&src, &dst);
        // Only after the destination is confirmed present.
        if src.exists() && dst.exists() {
            let _ = fs::remove_file(&src);
        }
    }
}

fn migrate_into(old: &Path, config: &Path, data: &Path, state: &Path) {
    if !old.is_dir() {
        return;
    }
    info!("migrating from {}", old.display());

    let mut complete = true;
    let mut carry = |name: &str, dst: PathBuf| {
        let src = old.join(name);
        if src.exists() && !move_file(&src, &dst) {
            complete = false;
        }
    };
    carry("settings.json", config.join("settings.json"));
    carry("corrections.json", config.join("corrections.json"));
    carry("auction_ids.json", data.join("auction_ids.json"));
    for name in SCAN_STATE_FILES {
        carry(name, state.join(name));
    }
    carry("inventory_changes.txt", state.join("inventory_changes.txt"));
    complete &= move_db(old, data);

    // Each of these refills itself on the next fetch, and scan_log.txt is
    // rewritten every session, so the migration deletes them.
    for name in RETIRED_CACHE_FILES.iter().chain(&["scan_log.txt"]) {
        let _ = fs::remove_file(old.join(name));
    }
    for name in LEGACY_CACHE_DIRS {
        let _ = fs::remove_dir_all(old.join(name));
    }
    if !complete {
        // Leave it under its own name so the next launch retries.
        return;
    }
    // Renamed even with unrecognised files left in it, and even when empty: a
    // build from before the split would otherwise keep writing here and
    // re-trigger this every launch.
    retire_legacy_dir(old);
}

fn retire_legacy_dir(old: &Path) {
    let name = old.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let target = (0u32..)
        .map(|n| match n {
            0 => old.with_file_name(format!("{name}.migrated")),
            n => old.with_file_name(format!("{name}.migrated.{n}")),
        })
        .find(|t| !t.exists())
        .expect("unbounded range");
    match fs::rename(old, &target) {
        Ok(()) => info!("renamed {} to {}", old.display(), target.display()),
        Err(e) => warn!("cannot rename {} to {}: {e}", old.display(), target.display()),
    }
}

/// Deletes what earlier builds left in the cache directory. The scanned
/// quantities share this directory and only a game scan can rebuild them, so
/// files are matched by exact name and anything unrecognised stays.
pub(crate) fn sweep_retired_caches(cache: &Path, catalogue: &str, sources: &[String]) {
    let old_catalogue = |name: &str| {
        name != catalogue
            && name.strip_prefix("catalogue-v").and_then(|n| n.strip_suffix(".json"))
                .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
    };
    let files = |dir: &Path| -> Vec<(PathBuf, String)> {
        let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
        entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .map(|e| (e.path(), e.file_name().to_string_lossy().into_owned()))
            .collect()
    };
    let stale = files(cache)
        .into_iter()
        .filter(|(_, name)| old_catalogue(name) || RETIRED_CACHE_FILES.contains(&name.as_str()))
        .chain(files(&cache.join("catalogue")).into_iter().filter(|(path, _)| {
            !path.file_stem().is_some_and(|stem| sources.iter().any(|s| stem == s.as_str()))
        }));
    for (path, _) in stale {
        match fs::remove_file(&path) {
            Ok(()) => info!("removed retired cache {}", path.display()),
            Err(e) => warn!("cannot remove retired cache {}: {e}", path.display()),
        }
    }
}

/// SQLite's write-ahead log and shared-memory files only make sense next to the
/// database they belong to, so either all three arrive or none do.
fn move_db(old: &Path, data: &Path) -> bool {
    let db = old.join("data.db");
    if !db.exists() || data.join("data.db").exists() {
        return true;
    }
    if !move_file(&db, &data.join("data.db")) {
        return false;
    }
    for suffix in ["data.db-wal", "data.db-shm"] {
        let src = old.join(suffix);
        if !src.exists() {
            continue;
        }
        if !move_file(&src, &data.join(suffix)) {
            warn!("rolling the database back to {}", old.display());
            let _ = move_file(&data.join("data.db"), &db);
            for done in ["data.db-wal", "data.db-shm"] {
                let _ = move_file(&data.join(done), &old.join(done));
            }
            return false;
        }
    }
    true
}

/// Returns whether `dst` now holds the file. An existing destination is left
/// untouched and reported as success: the new location wins, and the stale
/// copy stays where it is for the user to inspect.
pub(crate) fn move_file(src: &Path, dst: &Path) -> bool {
    if !src.exists() {
        return false;
    }
    if dst.exists() {
        warn!("{} already exists, keeping it", dst.display());
        return true;
    }
    match fs::rename(src, dst) {
        Ok(()) => true,
        // A rename across filesystems fails, which is the normal case when the
        // XDG roots are on different mounts.
        Err(_) => match copy_then_delete(src, dst) {
            Ok(()) => true,
            Err(e) => {
                warn!("cannot move {} to {}: {e}", src.display(), dst.display());
                false
            }
        },
    }
}

fn copy_then_delete(src: &Path, dst: &Path) -> io::Result<()> {
    // The copy only takes `dst`'s name once complete. A copy cut short at `dst`
    // (a full disk) would count as moved on the next launch and lose the
    // source.
    let mut partial = dst.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    let staged = (|| {
        fs::copy(src, &partial)?;
        // The delete below makes the copy the only remaining version, so it
        // has to be on the platter before then, directory entry included: a
        // power loss right after the unlink would lose the file despite its
        // synced contents.
        fs::OpenOptions::new().write(true).open(&partial)?.sync_all()?;
        fs::rename(&partial, dst)
    })();
    if staged.is_err() {
        let _ = fs::remove_file(&partial);
    }
    staged?;
    #[cfg(unix)]
    if let Some(dir) = dst.parent() {
        fs::File::open(dir)?.sync_all()?;
    }
    fs::remove_file(src)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_tag_is_written_once_and_never_fatal() {
        let cache = scratch("cache-tag").join("cache");
        let tag = cache.join("CACHEDIR.TAG");
        touch_cache_tag(&cache);
        assert!(fs::read_to_string(&tag).unwrap()
            .starts_with("Signature: 8a477f597d28d172789f06886806bc55\n"));

        fs::write(&tag, "user edited").unwrap();
        touch_cache_tag(&cache);
        assert_eq!(fs::read_to_string(&tag).unwrap(), "user edited");

        fs::remove_file(&tag).unwrap();
        fs::create_dir(&tag).unwrap();
        touch_cache_tag(&cache);
        assert!(tag.is_dir());
    }

    #[test]
    fn webview_dir_is_absolute_under_the_root() {
        assert_eq!(
            webview_dir(Path::new("/srv/ff")),
            PathBuf::from("/srv/ff/webview")
        );
        let relative = webview_dir(Path::new("tmp/ff"));
        assert_eq!(
            relative,
            std::env::current_dir().unwrap().join("tmp/ff/webview")
        );
    }

    #[test]
    fn missing_platform_root_reports_its_role() {
        let error = base(None, "config").expect_err("missing platform directory");
        assert_eq!(error.to_string(), "platform config directory is unavailable");
    }

    #[cfg(unix)]
    #[test]
    fn unwritable_root_reports_the_path_and_cause() {
        use std::os::unix::fs::PermissionsExt;

        if unsafe { libc::geteuid() } == 0 {
            return;
        }

        let parent = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../tmp/paths-permission-test");
        fs::create_dir_all(&parent).expect("writable test directory");
        let path = parent.join("config");
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o500))
            .expect("test owns directory");
        let result = ensure(path.clone());
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o700))
            .expect("test owns directory");

        let error = result.expect_err("root is not writable");
        assert!(error.to_string().contains(&path.display().to_string()));
        assert!(matches!(error, PathError::CreateDirectory { source, .. }
            if source.kind() == io::ErrorKind::PermissionDenied));
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join("frameforge-paths-tests")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("old")).unwrap();
        fs::create_dir_all(dir.join("config")).unwrap();
        fs::create_dir_all(dir.join("data")).unwrap();
        fs::create_dir_all(dir.join("cache")).unwrap();
        fs::create_dir_all(dir.join("state")).unwrap();
        dir
    }

    fn write(path: PathBuf, body: &str) {
        fs::write(path, body).unwrap();
    }

    #[test]
    fn moves_user_state_and_drops_caches() {
        let dir = scratch("moves");
        let (old, config, data, state) = (
            dir.join("old"),
            dir.join("config"),
            dir.join("data"),
            dir.join("state"),
        );
        write(old.join("settings.json"), "{}");
        write(old.join("auction_ids.json"), "[]");
        write(old.join("corrections.json"), "[]");
        write(old.join("inventory_state_cache.json"), "inv");
        write(old.join("quantities_cache.json"), "qty");
        write(old.join("data.db"), "db");
        write(old.join("data.db-wal"), "wal");
        write(old.join("items_cache.json"), "[]");
        fs::create_dir_all(old.join("img_cache")).unwrap();

        migrate_into(&old, &config, &data, &state);

        assert_eq!(
            fs::read_to_string(config.join("settings.json")).unwrap(),
            "{}"
        );
        assert_eq!(
            fs::read_to_string(data.join("auction_ids.json")).unwrap(),
            "[]"
        );
        assert_eq!(fs::read_to_string(data.join("data.db")).unwrap(), "db");
        assert_eq!(fs::read_to_string(data.join("data.db-wal")).unwrap(), "wal");
        assert_eq!(
            fs::read_to_string(config.join("corrections.json")).unwrap(),
            "[]"
        );
        assert_eq!(
            fs::read_to_string(state.join("inventory_state_cache.json")).unwrap(),
            "inv"
        );
        assert_eq!(
            fs::read_to_string(state.join("quantities_cache.json")).unwrap(),
            "qty"
        );
        assert!(!old.join("items_cache.json").exists());
        assert!(!old.join("img_cache").exists());
        assert!(!old.exists());
    }

    #[test]
    fn never_overwrites_the_destination() {
        let dir = scratch("no-overwrite");
        let (old, config, data, state) = (
            dir.join("old"),
            dir.join("config"),
            dir.join("data"),
            dir.join("state"),
        );
        write(old.join("settings.json"), "old");
        write(config.join("settings.json"), "new");
        write(old.join("data.db"), "old-db");
        write(data.join("data.db"), "new-db");

        migrate_into(&old, &config, &data, &state);

        assert_eq!(
            fs::read_to_string(config.join("settings.json")).unwrap(),
            "new"
        );
        assert_eq!(fs::read_to_string(data.join("data.db")).unwrap(), "new-db");
        assert_eq!(
            fs::read_to_string(dir.join("old.migrated").join("settings.json")).unwrap(),
            "old"
        );
    }

    #[test]
    fn renames_the_old_directory_when_something_is_left_in_it() {
        let dir = scratch("leftovers");
        let (old, config, data, state) = (
            dir.join("old"),
            dir.join("config"),
            dir.join("data"),
            dir.join("state"),
        );
        write(old.join("settings.json"), "{}");
        write(old.join("notes_from_the_user.txt"), "keep me");

        migrate_into(&old, &config, &data, &state);

        assert!(!old.exists());
        assert_eq!(
            fs::read_to_string(dir.join("old.migrated").join("notes_from_the_user.txt")).unwrap(),
            "keep me"
        );
    }

    #[test]
    fn does_nothing_without_an_old_directory() {
        let dir = scratch("absent");
        fs::remove_dir_all(dir.join("old")).unwrap();
        migrate_into(
            &dir.join("old"),
            &dir.join("config"),
            &dir.join("data"),
            &dir.join("state"),
        );
        assert!(!dir.join("config").join("settings.json").exists());
    }

    #[test]
    fn a_second_run_changes_nothing() {
        let dir = scratch("idempotent");
        let (old, config, data, state) = (
            dir.join("old"),
            dir.join("config"),
            dir.join("data"),
            dir.join("state"),
        );
        write(old.join("settings.json"), "{}");

        migrate_into(&old, &config, &data, &state);
        migrate_into(&old, &config, &data, &state);

        assert_eq!(
            fs::read_to_string(config.join("settings.json")).unwrap(),
            "{}"
        );
    }

    #[test]
    fn scan_state_moves_from_cache_to_state() {
        let dir = scratch("scan-state");
        let (cache, state) = (dir.join("cache"), dir.join("state"));
        for name in SCAN_STATE_FILES {
            write(cache.join(name), name);
        }

        move_scan_state(&cache, &state);

        for name in SCAN_STATE_FILES {
            assert_eq!(fs::read_to_string(state.join(name)).unwrap(), *name);
            assert!(!cache.join(name).exists());
        }
    }

    #[test]
    fn scan_state_in_the_state_dir_wins_over_the_cache_copy() {
        let dir = scratch("scan-state-both");
        let (cache, state) = (dir.join("cache"), dir.join("state"));
        write(cache.join("quantities_cache.json"), "stale");
        write(state.join("quantities_cache.json"), "current");

        move_scan_state(&cache, &state);

        assert_eq!(
            fs::read_to_string(state.join("quantities_cache.json")).unwrap(),
            "current"
        );
        assert!(!cache.join("quantities_cache.json").exists());
    }

    #[test]
    fn legacy_dir_is_renamed_after_a_full_migration() {
        let dir = scratch("renamed");
        let (old, config, data, state) =
            (dir.join("old"), dir.join("config"), dir.join("data"), dir.join("state"));
        write(old.join("settings.json"), "{}");

        migrate_into(&old, &config, &data, &state);

        assert!(!old.exists());
        assert!(dir.join("old.migrated").is_dir());
    }

    #[test]
    fn a_failed_move_keeps_the_old_directory() {
        let dir = scratch("failed-move");
        let (old, config, data) = (dir.join("old"), dir.join("config"), dir.join("data"));
        write(old.join("settings.json"), "{}");
        write(old.join("quantities_cache.json"), "qty");

        // A state root that does not exist makes every move into it fail.
        migrate_into(&old, &config, &data, &dir.join("missing-state"));

        assert!(old.join("quantities_cache.json").exists());
        assert!(!dir.join("old.migrated").exists());
    }

    /// Reading /proc/self/mem from offset 0 fails with EIO after the copy has
    /// created its target, like a disk filling up partway through.
    #[test]
    fn a_copy_that_fails_partway_leaves_no_file_at_the_destination() {
        let dir = scratch("partial-copy");
        let dst = dir.join("state").join("quantities_cache.json");

        assert!(!move_file(Path::new("/proc/self/mem"), &dst));

        assert_eq!(fs::read_dir(dir.join("state")).unwrap().count(), 0);
    }

    #[test]
    fn an_existing_migrated_dir_is_neither_read_nor_duplicated() {
        let dir = scratch("migrated-twice");
        let (old, config, data, state) =
            (dir.join("old"), dir.join("config"), dir.join("data"), dir.join("state"));
        fs::remove_dir_all(&old).unwrap();
        fs::create_dir_all(dir.join("old.migrated")).unwrap();
        write(dir.join("old.migrated").join("settings.json"), "{}");

        migrate_into(&old, &config, &data, &state);

        assert!(!config.join("settings.json").exists());
        assert!(!dir.join("old.migrated.1").exists());
    }

    #[test]
    fn a_taken_migrated_name_gets_a_numeric_suffix() {
        let dir = scratch("migrated-taken");
        let (old, config, data, state) =
            (dir.join("old"), dir.join("config"), dir.join("data"), dir.join("state"));
        fs::create_dir_all(dir.join("old.migrated")).unwrap();
        write(old.join("settings.json"), "{}");

        migrate_into(&old, &config, &data, &state);

        assert!(dir.join("old.migrated").is_dir());
        assert!(dir.join("old.migrated.1").is_dir());
    }

    #[test]
    fn sweep_drops_old_catalogues_and_retired_caches_only() {
        let cache = scratch("sweep").join("cache");
        let current = crate::catalogue::CATALOGUE_CACHE;
        for name in ["catalogue-v1.json", "catalogue-v7.json", current, "quantities_cache.json", "catalogue-vx.json"]
            .iter()
            .chain(RETIRED_CACHE_FILES)
        {
            write(cache.join(name), "{}");
        }

        sweep_retired_caches(&cache, current, &[]);

        assert!(!cache.join("catalogue-v1.json").exists());
        assert!(!cache.join("catalogue-v7.json").exists());
        assert!(RETIRED_CACHE_FILES.iter().all(|name| !cache.join(name).exists()));
        assert!(cache.join(current).exists());
        assert!(cache.join("quantities_cache.json").exists());
        assert!(cache.join("catalogue-vx.json").exists());
    }

    #[test]
    fn sweep_drops_bodies_of_sources_no_longer_fetched() {
        let cache = scratch("sweep-sources").join("cache");
        let bodies = cache.join("catalogue");
        fs::create_dir_all(&bodies).unwrap();
        let sources = crate::wfcd::source_names();
        for name in &sources {
            write(bodies.join(format!("{name}.json")), "[]");
        }
        write(bodies.join("Retired.json"), "[]");

        sweep_retired_caches(&cache, crate::catalogue::CATALOGUE_CACHE, &sources);

        assert!(!bodies.join("Retired.json").exists());
        assert!(sources.iter().all(|name| bodies.join(format!("{name}.json")).exists()));
    }
}
