//! Capture of the Warframe window as packed BGRA. A backend supplies two
//! operations, `grab_bgra` and `window_rect`; the crops and diagnostics frames
//! below are written once on top of the grab.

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
    /// A native Wayland game on a desktop without the KDE capture interfaces.
    UnsupportedWayland,
}

const UNSUPPORTED_WAYLAND_MESSAGE: &str = "Warframe is running as a native Wayland client. \
FrameForge can capture that only on KDE Plasma 6.8 or newer. Remove the \
PROTON_ENABLE_WAYLAND=1 / PROTON_USE_WAYLAND=1 launch option so the game runs through XWayland.";

/// Whether the game process has Wine's Wayland driver loaded.
/// `None` (unreadable maps) counts as no, which keeps the X11 path.
fn maps_show_wayland_driver(maps: Option<&str>) -> bool {
    maps.is_some_and(|m| {
        m.lines()
            .any(|l| l.split_whitespace().last().is_some_and(|p| p.ends_with("/winewayland.so")))
    })
}

/// An X11 "Warframe" window wins over the maps signal.
fn select(x11_window: bool, maps: Option<&str>) -> bool {
    !x11_window && maps_show_wayland_driver(maps)
}

/// The driver answer per pid: a process cannot change its graphics driver,
/// and a new pid misses the cache by itself.
static WAYLAND_BY_PID: Mutex<Option<(u32, bool)>> = Mutex::new(None);

fn cached_by_pid(cache: &Mutex<Option<(u32, bool)>>, pid: u32, read: impl FnOnce() -> bool) -> bool {
    let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
    match *cache {
        Some((cached, wayland)) if cached == pid => wayland,
        _ => {
            let wayland = read();
            *cache = Some((pid, wayland));
            wayland
        }
    }
}

fn game_is_native_wayland() -> bool {
    if x11::window_exists() {
        return false;
    }
    let Some(pid) = Platform::find_warframe_pid() else {
        return false;
    };
    cached_by_pid(&WAYLAND_BY_PID, pid, || {
        let maps = std::fs::read_to_string(format!("/proc/{pid}/maps")).ok();
        select(false, maps.as_deref())
    })
}

/// Stub until the KDE interfaces are probed.
fn kde_interfaces_present() -> bool {
    false
}

pub fn capture_situation() -> CaptureSituation {
    if !game_is_native_wayland() {
        CaptureSituation::X11
    } else if kde_interfaces_present() {
        CaptureSituation::KdeWayland
    } else {
        CaptureSituation::UnsupportedWayland
    }
}

const KDE_NOT_IMPLEMENTED: &str = "KDE Wayland capture is not available yet";

/// Grab the whole game window as BGRA.
fn grab_bgra() -> Result<(Vec<u8>, u32, u32), String> {
    match capture_situation() {
        CaptureSituation::X11 => x11::grab_bgra(),
        CaptureSituation::KdeWayland => Err(KDE_NOT_IMPLEMENTED.into()),
        CaptureSituation::UnsupportedWayland => Err(UNSUPPORTED_WAYLAND_MESSAGE.into()),
    }
}

/// The game's window geometry in XWayland pixels, as `[x, y, w, h]`.
pub fn warframe_window_rect() -> Result<[i32; 4], String> {
    match capture_situation() {
        CaptureSituation::X11 => x11::window_rect(),
        CaptureSituation::KdeWayland => Err(KDE_NOT_IMPLEMENTED.into()),
        CaptureSituation::UnsupportedWayland => Err(UNSUPPORTED_WAYLAND_MESSAGE.into()),
    }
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
pub fn capture_warframe_reward_area() -> Option<(Vec<u8>, u32, u32, u32, String)> {
    let (mut pixels, width, full_h) = grab_bgra().ok()?;
    let cap_h = ((full_h as f32 * 0.80) as u32).max(1);
    pixels.truncate((width * cap_h * 4) as usize);
    let avg = avg_brightness(&pixels);
    let backend = match capture_situation() {
        CaptureSituation::X11 => "xcb/X11",
        _ => "KDE Wayland",
    };
    let info =
        format!("{backend}  {width}×{full_h}px (top 80%, cap {cap_h}px)  avg_brightness={avg}");
    Some((pixels, width, cap_h, full_h, info))
}


#[cfg(test)]
mod tests {
    use super::*;

    const WAYLAND_MAPS: &str = "7f00-7f10 r-xp 0 08:01 1 /opt/proton/lib/wine/x86_64-unix/winewayland.so\n";
    const X11_MAPS: &str = "7f00-7f10 r-xp 0 08:01 1 /opt/proton/lib/wine/x86_64-unix/winex11.so\n";

    #[test]
    fn wayland_driver_selected() {
        assert!(select(false, Some(WAYLAND_MAPS)));
    }

    #[test]
    fn x11_driver_only_is_not_wayland() {
        assert!(!select(false, Some(X11_MAPS)));
    }

    #[test]
    fn both_drivers_count_as_wayland() {
        assert!(select(false, Some(&format!("{X11_MAPS}{WAYLAND_MAPS}"))));
    }

    #[test]
    fn unreadable_maps_keep_x11() {
        assert!(!select(false, None));
    }

    #[test]
    fn x11_window_beats_maps() {
        assert!(!select(true, Some(WAYLAND_MAPS)));
    }

    #[test]
    fn pid_is_read_once_and_a_new_pid_rereads() {
        let cache = Mutex::new(None);
        let mut reads = 0;
        for pid in [1, 1, 2] {
            cached_by_pid(&cache, pid, || {
                reads += 1;
                true
            });
        }
        assert_eq!(reads, 2);
    }
}
