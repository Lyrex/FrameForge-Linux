//! Platform abstraction layer.
//!
//! Traits for the OS services the app depends on, implemented for Linux by
//! `Platform`.

mod linux;

// ─── Credential Store ─────────────────────────────────────────────────────────

/// Encrypted credential storage (OS keychain / credential manager).
///
/// Implementations may block on user interaction. A locked keychain prompts,
/// and the prompt is answered at human speed (or never). Call these from a
/// blocking context, not from a sync command handler.
pub trait CredentialStore {
    fn save_credentials(target: &str, email: &str, token: &str) -> Result<(), String>;
    fn load_credentials(target: &str) -> Result<Option<(String, String)>, String>;
    fn delete_credentials(target: &str) -> Result<(), String>;
}

// ─── Process Access ───────────────────────────────────────────────────────────

/// Find and interact with OS processes.
pub trait ProcessAccess {
    /// Find the PID of the Warframe process by name.
    fn find_warframe_pid() -> Option<u32>;

    /// Open a process handle for reading memory.
    fn open_process(pid: u32) -> Result<Box<dyn ProcessHandle>, String>;
}

/// An open handle to a process, allowing efficient repeated memory operations.
pub trait ProcessHandle {
    /// Reads into `buf` and returns how many bytes landed there. A short read
    /// is what a faulted page inside an otherwise readable region looks like,
    /// so the count is the whole answer: there is no "try again for the rest".
    fn read_into(&self, addr: usize, buf: &mut [u8]) -> usize;

    /// Maps regions at or after `from`, in ascending address order.
    /// Yields one region per step, as the OS queries it.
    fn regions_from(&self, from: usize) -> Box<dyn Iterator<Item = MemoryRegionInfo> + '_>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegionBacking {
    /// Private memory: the heap, the stack, plain anonymous mappings.
    Anonymous,
    File,
    /// Pages the kernel provides, like `[vvar]` and `[vsyscall]`. They are
    /// readable but can never hold a heap allocation.
    Kernel,
}

#[derive(Debug, Clone)]
pub struct MemoryRegionInfo {
    pub base_address: usize,
    pub region_size: usize,
    pub is_executable: bool,
    pub backing: RegionBacking,
}

// ─── Locale ───────────────────────────────────────────────────────────────────

/// Get system locale information.
pub trait LocaleProvider {
    /// Get the user's default locale (e.g. "en-US", "nl-NL").
    fn get_system_locale() -> String;
}

// ─── Window Management ────────────────────────────────────────────────────────

/// Interact with OS windows.
pub trait WindowManager {
    /// Find the Warframe window and return its client rect as [x, y, w, h].
    fn get_warframe_window_rect() -> Result<[i32; 4], String>;
}

// ─── Platform selector ────────────────────────────────────────────────────────

/// The concrete platform implementation for the current OS.
pub struct Platform;

impl CredentialStore for Platform {
    fn save_credentials(target: &str, email: &str, token: &str) -> Result<(), String> {
        linux::save_credentials(target, email, token)
    }
    fn load_credentials(target: &str) -> Result<Option<(String, String)>, String> {
        linux::load_credentials(target)
    }
    fn delete_credentials(target: &str) -> Result<(), String> {
        linux::delete_credentials(target)
    }
}

impl ProcessAccess for Platform {
    fn find_warframe_pid() -> Option<u32> {
        linux::find_warframe_pid()
    }
    fn open_process(pid: u32) -> Result<Box<dyn ProcessHandle>, String> {
        linux::open_process(pid)
    }
}

impl LocaleProvider for Platform {
    fn get_system_locale() -> String {
        linux::get_system_locale()
    }
}

impl WindowManager for Platform {
    fn get_warframe_window_rect() -> Result<[i32; 4], String> {
        linux::get_warframe_window_rect()
    }
}

// ─── Tauri commands ───────────────────────────────────────────────────────────

/// What the running platform can actually do, so the UI hides controls that
/// would only ever return an error instead of letting the user discover the
/// limitation by clicking.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlatformCapabilities {
    persistent_credentials: bool,
    /// Which capture path the running game takes; shown in Settings → Debugging.
    capture: crate::capture::CaptureSituation,
}

#[tauri::command]
pub(crate) async fn get_platform_capabilities() -> PlatformCapabilities {
    PlatformCapabilities {
        persistent_credentials: crate::credentials::credential_store_available().await,
        capture: crate::capture::capture_situation(),
    }
}

#[tracing::instrument(level = "debug", skip_all)]
#[tauri::command]
pub(crate) fn get_system_locale() -> String {
    <Platform as LocaleProvider>::get_system_locale()
}
