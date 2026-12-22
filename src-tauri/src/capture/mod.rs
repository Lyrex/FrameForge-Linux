//! Capture of the Warframe window as packed BGRA. A backend supplies two
//! operations, `grab_bgra` and `window_rect`; the crops and diagnostics frames
//! below are written once on top of the grab.

mod kde;
mod portal;
mod wlr;
pub(crate) mod x11;

use crate::ocr::avg_brightness;
use crate::platform::{Platform, ProcessAccess};
use std::sync::Mutex;

/// Which capture path the running game calls for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CaptureSituation {
    X11,
    KdeWayland,
    /// A native Wayland game on a compositor offering the wlroots-family
    /// capture protocols.
    Wlroots,
    /// A native Wayland game on a desktop that shares windows only through its
    /// portal dialog, such as GNOME.
    Portal,
    /// A native Wayland game on a desktop offering none of these.
    UnsupportedWayland,
}

const WINDOW_NOT_FOUND: &str = "Warframe window not found";

const UNSUPPORTED_WAYLAND_MESSAGE: &str = "Warframe is running as a native Wayland client. \
This desktop offers FrameForge no way to capture it: neither KDE Plasma 6.8's or the \
wlroots family's interfaces, nor a screen-sharing portal with PipeWire. Remove the \
PROTON_ENABLE_WAYLAND=1 / PROTON_USE_WAYLAND=1 launch option so the game runs through XWayland.";

/// Which Wine graphics driver the game process has mapped: `Some(true)` for
/// Wayland, `Some(false)` for X11, `None` while neither is mapped yet or the
/// maps are unreadable.
fn wayland_driver_from_maps(maps: Option<&str>) -> Option<bool> {
    let mapped = |driver: &str| {
        maps?
            .lines()
            .any(|l| l.split_whitespace().last().is_some_and(|p| p.ends_with(driver)))
            .then_some(())
    };
    mapped("/winewayland.so")
        .map(|_| true)
        .or_else(|| mapped("/winex11.so").map(|_| false))
}

/// An X11 "Warframe" window wins over the maps signal, which is only read when
/// there is none. The compositor probes connect to Wayland, so they run only
/// for a game on the Wayland driver.
fn situation(
    x11_window: bool,
    wayland_driver: impl FnOnce() -> bool,
    kde: impl FnOnce() -> bool,
    wlroots: impl FnOnce() -> bool,
    portal: impl FnOnce() -> bool,
) -> CaptureSituation {
    if x11_window || !wayland_driver() {
        CaptureSituation::X11
    } else if kde() {
        CaptureSituation::KdeWayland
    } else if wlroots() {
        CaptureSituation::Wlroots
    } else if portal() {
        CaptureSituation::Portal
    } else {
        CaptureSituation::UnsupportedWayland
    }
}

type PidCache = Mutex<Option<(u32, bool)>>;

/// The driver answer per pid: a process cannot change its graphics driver,
/// and a new pid misses the cache by itself. An unknown answer is not cached,
/// because the driver is not mapped yet early in the game's startup.
static WAYLAND_BY_PID: PidCache = Mutex::new(None);

fn cached_by_pid(cache: &PidCache, pid: u32, read: impl FnOnce() -> Option<bool>) -> bool {
    let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached, wayland)) = *cache {
        if cached == pid {
            return wayland;
        }
    }
    let driver = read();
    if let Some(wayland) = driver {
        *cache = Some((pid, wayland));
    }
    driver.unwrap_or(false)
}

fn game_is_native_wayland() -> bool {
    let Some(pid) = Platform::find_warframe_pid() else {
        return false;
    };
    cached_by_pid(&WAYLAND_BY_PID, pid, || {
        let maps = std::fs::read_to_string(format!("/proc/{pid}/maps")).ok();
        wayland_driver_from_maps(maps.as_deref())
    })
}

pub fn capture_situation() -> CaptureSituation {
    situation(
        x11::window_exists(),
        game_is_native_wayland,
        kde::interfaces_present,
        wlr::interfaces_present,
        portal::available,
    )
}

/// Run an X11 operation, and consult the process only when it found no window,
/// so the X11 path costs one connection and one lookup.
fn with_backend<T>(
    x11_op: fn() -> Result<T, String>,
    kde_op: fn() -> Result<T, String>,
    wlr_op: fn() -> Result<T, String>,
    portal_op: fn() -> Result<T, String>,
) -> (CaptureSituation, Result<T, String>) {
    match x11_op() {
        Err(e) if x11::no_window(&e) => {
            match situation(
                false,
                game_is_native_wayland,
                kde::interfaces_present,
                wlr::interfaces_present,
                portal::available,
            ) {
                CaptureSituation::X11 => (CaptureSituation::X11, Err(e)),
                CaptureSituation::KdeWayland => (CaptureSituation::KdeWayland, kde_op()),
                CaptureSituation::Wlroots => (CaptureSituation::Wlroots, wlr_op()),
                CaptureSituation::Portal => (CaptureSituation::Portal, portal_op()),
                CaptureSituation::UnsupportedWayland => (
                    CaptureSituation::UnsupportedWayland,
                    Err(UNSUPPORTED_WAYLAND_MESSAGE.into()),
                ),
            }
        }
        result => (CaptureSituation::X11, result),
    }
}

/// Let the player pick the game's window in the desktop's share dialog.
#[tauri::command(async)]
pub fn choose_shared_window() {
    portal::choose_window();
}

fn grab_bgra() -> Result<(Vec<u8>, u32, u32), String> {
    with_backend(x11::grab_bgra, kde::grab_bgra, wlr::grab_bgra, portal::grab_bgra).1
}

/// The game's window geometry as `[x, y, w, h]`, in the pixels the overlays
/// are placed in: XWayland's, or logical ones when they are layer surfaces.
pub fn warframe_window_rect() -> Result<[i32; 4], String> {
    // niri knows where an XWayland game is too, and xwayland-satellite does not.
    if crate::overlay_layer::active() {
        return wlr::window_rect();
    }
    with_backend(x11::window_rect, kde::window_rect, wlr::window_rect, portal::window_rect).1
}

pub fn capture_warframe_pixels() -> Result<(Vec<u8>, u32, u32), String> {
    grab_bgra()
}

/// Half-resolution capture for automatic diagnostics: a 2×2 box average, which
/// keeps small UI text legible in the saved BMP where dropping every other pixel
/// would alias it away.
pub fn capture_screen_for_diagnostics_half() -> Result<(Vec<u8>, u32, u32), String> {
    let (pixels, width, height) = grab_bgra()?;
    let (half_w, half_h) = ((width / 2).max(1), (height / 2).max(1));
    let mut out = Vec::with_capacity((half_w * half_h * 4) as usize);
    for y in 0..half_h {
        for x in 0..half_w {
            for channel in 0..4 {
                let sample = |dy: u32, dx: u32| {
                    let i = (((y * 2 + dy) * width + x * 2 + dx) * 4 + channel) as usize;
                    pixels[i] as u32
                };
                let sum = sample(0, 0) + sample(0, 1) + sample(1, 0) + sample(1, 1);
                out.push((sum / 4) as u8);
            }
        }
    }
    Ok((out, half_w, half_h))
}

/// Reward-strip capture. Only the top 80% of the window is kept: reward cards
/// never reach the lower fifth of the screen, and cropping there removes the
/// squad list and chat box from the OCR input.
#[tracing::instrument(level = "info", skip_all)]
pub fn capture_warframe_reward_area() -> Result<(Vec<u8>, u32, u32, u32, String), String> {
    let (situation, grab) = with_backend(x11::grab_bgra, kde::grab_bgra, wlr::grab_bgra, portal::grab_bgra);
    let (mut pixels, width, full_h) = grab?;
    let cap_h = ((full_h as f32 * 0.80) as u32).max(1);
    pixels.truncate((width * cap_h * 4) as usize);
    let avg = avg_brightness(&pixels);
    let backend = match situation {
        CaptureSituation::X11 => "xcb/X11",
        CaptureSituation::Wlroots => "wlroots Wayland",
        CaptureSituation::Portal => "portal",
        _ => "KDE Wayland",
    };
    let info =
        format!("{backend}  {width}×{full_h}px (top 80%, cap {cap_h}px)  avg_brightness={avg}");
    Ok((pixels, width, cap_h, full_h, info))
}


#[cfg(test)]
mod tests {
    use super::*;

    const WAYLAND_MAPS: &str = "7f00-7f10 r-xp 0 08:01 1 /opt/proton/lib/wine/x86_64-unix/winewayland.so\n";
    const X11_MAPS: &str = "7f00-7f10 r-xp 0 08:01 1 /opt/proton/lib/wine/x86_64-unix/winex11.so\n";
    const NO_DRIVER_MAPS: &str = "7f00-7f10 r-xp 0 08:01 1 /usr/lib/libc.so.6\n";

    #[test]
    fn wayland_driver_selected() {
        assert_eq!(wayland_driver_from_maps(Some(WAYLAND_MAPS)), Some(true));
    }

    #[test]
    fn x11_driver_only_is_not_wayland() {
        assert_eq!(wayland_driver_from_maps(Some(X11_MAPS)), Some(false));
    }

    #[test]
    fn both_drivers_count_as_wayland() {
        let both = format!("{X11_MAPS}{WAYLAND_MAPS}");
        assert_eq!(wayland_driver_from_maps(Some(&both)), Some(true));
    }

    #[test]
    fn unreadable_or_driverless_maps_are_unknown() {
        assert_eq!(wayland_driver_from_maps(None), None);
        assert_eq!(wayland_driver_from_maps(Some(NO_DRIVER_MAPS)), None);
    }

    #[test]
    fn x11_window_beats_maps_without_reading_them() {
        let s = situation(true, || panic!("maps read"), || true, || true, || true);
        assert_eq!(s, CaptureSituation::X11);
    }

    #[test]
    fn wayland_game_without_a_capturing_compositor_is_unsupported() {
        assert_eq!(
            situation(false, || true, || false, || false, || false),
            CaptureSituation::UnsupportedWayland
        );
    }

    #[test]
    fn kde_wins_over_wlroots_without_probing_it() {
        let s = situation(false, || true, || true, || panic!("wlroots probed"), || panic!("portal probed"));
        assert_eq!(s, CaptureSituation::KdeWayland);
    }

    #[test]
    fn wayland_game_on_a_wlroots_compositor_is_wlroots() {
        assert_eq!(situation(false, || true, || false, || true, || panic!("portal probed")), CaptureSituation::Wlroots);
    }

    #[test]
    fn x11_game_probes_no_compositor() {
        let s = situation(false, || false, || panic!("kde probed"), || panic!("wlroots probed"), || panic!("portal probed"));
        assert_eq!(s, CaptureSituation::X11);
    }

    #[test]
    fn pid_is_read_once_and_a_new_pid_rereads() {
        let cache = Mutex::new(None);
        let mut reads = 0;
        for pid in [1, 1, 2] {
            cached_by_pid(&cache, pid, || {
                reads += 1;
                Some(true)
            });
        }
        assert_eq!(reads, 2);
    }

    #[test]
    fn an_unknown_driver_is_reread_until_one_is_mapped() {
        let cache = Mutex::new(None);
        assert!(!cached_by_pid(&cache, 1, || None));
        assert!(cached_by_pid(&cache, 1, || Some(true)));
        assert!(cached_by_pid(&cache, 1, || panic!("cached")));
    }

    #[test]
    fn the_portal_is_the_last_resort() {
        let s = situation(false, || true, || false, || false, || true);
        assert_eq!(s, CaptureSituation::Portal);
    }
}
