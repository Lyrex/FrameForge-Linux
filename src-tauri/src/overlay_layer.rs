//! The overlays as layer-shell surfaces, for niri.
//!
//! xwayland-satellite gives an X11 window no say in where it goes, so on niri
//! the app runs as a Wayland client and its overlays sit on the overlay layer,
//! the only one niri draws above a fullscreen window. A layer surface has no
//! global position: it hangs off one monitor by its margins.

use std::ffi::{c_char, c_int};
use std::sync::OnceLock;

use gtk::gdk;
use gtk::glib::translate::ToGlibPtr;
use gtk::prelude::*;
use libloading::Library;
use tauri::WebviewWindow;
use tracing::{info, warn};

use crate::overlay_linux::AfterHinting;

type GtkWindow = *mut gtk::ffi::GtkWindow;

/// Loaded at run time: only niri needs the library, and not every distribution
/// installs it with GTK.
struct LayerShell {
    init_for_window: unsafe extern "C" fn(GtkWindow),
    set_namespace: unsafe extern "C" fn(GtkWindow, *const c_char),
    set_layer: unsafe extern "C" fn(GtkWindow, c_int),
    set_monitor: unsafe extern "C" fn(GtkWindow, *mut gdk::ffi::GdkMonitor),
    set_anchor: unsafe extern "C" fn(GtkWindow, c_int, c_int),
    set_margin: unsafe extern "C" fn(GtkWindow, c_int, c_int),
    set_exclusive_zone: unsafe extern "C" fn(GtkWindow, c_int),
}

const LAYER_OVERLAY: c_int = 3;
const EDGE_LEFT: c_int = 0;
const EDGE_TOP: c_int = 2;

fn load() -> Result<LayerShell, libloading::Error> {
    // SAFETY: the signatures are those of gtk-layer-shell.h, stable for the
    // library's soname. The library is never unloaded, so the pointers stay valid.
    unsafe {
        let lib = Box::leak(Box::new(Library::new("libgtk-layer-shell.so.0")?));
        Ok(LayerShell {
            init_for_window: *lib.get(b"gtk_layer_init_for_window\0")?,
            set_namespace: *lib.get(b"gtk_layer_set_namespace\0")?,
            set_layer: *lib.get(b"gtk_layer_set_layer\0")?,
            set_monitor: *lib.get(b"gtk_layer_set_monitor\0")?,
            set_anchor: *lib.get(b"gtk_layer_set_anchor\0")?,
            set_margin: *lib.get(b"gtk_layer_set_margin\0")?,
            set_exclusive_zone: *lib.get(b"gtk_layer_set_exclusive_zone\0")?,
        })
    }
}

static LAYER_SHELL: OnceLock<Option<LayerShell>> = OnceLock::new();

fn wanted(env: impl Fn(&str) -> Option<String>) -> bool {
    let set = |key: &str| env(key).is_some_and(|v| !v.is_empty());
    // The AppImage launcher exports GDK_BACKEND=x11 itself, so there it is not
    // the player's choice.
    let backend_is_free = !set("GDK_BACKEND")
        || env("GDK_BACKEND").as_deref() == Some("wayland")
        || set("APPIMAGE");
    set("NIRI_SOCKET") && set("WAYLAND_DISPLAY") && backend_is_free
}

/// Decide once, before GTK starts, whether this run uses layer surfaces.
pub(crate) fn choose() -> bool {
    LAYER_SHELL
        .get_or_init(|| {
            if !wanted(|key| std::env::var(key).ok()) {
                return None;
            }
            load()
                .map_err(|e| warn!("Overlays will be misplaced on niri without gtk-layer-shell: {e}"))
                .ok()
        })
        .is_some()
}

/// Whether the frontend places overlays in logical pixels. Monitors of unlike
/// scale overlap in physical ones, which X11's single scale never lets happen.
#[tauri::command]
pub(crate) fn overlays_use_logical_pixels() -> bool {
    active()
}

pub(crate) fn active() -> bool {
    LAYER_SHELL.get().is_some_and(Option::is_some)
}

fn with_gtk_window(
    window: &WebviewWindow,
    apply: impl FnOnce(&LayerShell, &gtk::ApplicationWindow) + Send + 'static,
) {
    let on_main = window.clone();
    let scheduled = window.run_on_main_thread(move || {
        let Some(Some(shell)) = LAYER_SHELL.get() else { return };
        match on_main.gtk_window() {
            Ok(gtk_window) => apply(shell, &gtk_window),
            Err(e) => warn!(window = on_main.label(), error = %e, "no GTK window for the overlay"),
        }
    });
    if let Err(e) = scheduled {
        warn!(window = window.label(), error = %e, "overlay change not scheduled");
    }
}

/// Turn a window that has not been shown yet into a layer surface.
pub(crate) fn prepare(window: &WebviewWindow, after: AfterHinting) {
    let label = window.label().to_string();
    with_gtk_window(window, move |shell, gtk_window| {
        let (x, y) = gtk_window.position();
        let (width, height) = gtk_window.default_size();
        // tao makes the window unresizable on its first configure event. On a
        // layer surface that leaves GTK waiting for a second one that never
        // comes, and nothing is drawn.
        gtk_window.set_size_request(width, height);
        gtk_window.set_resizable(false);
        // tao gives an undecorated Wayland window an empty title bar. GTK then
        // resets the input region with every resize, which undoes click-through.
        gtk_window.set_titlebar(None::<&gtk::Widget>);
        let raw = gtk_window.upcast_ref::<gtk::Window>().to_glib_none().0;
        // SAFETY: a live GtkWindow, on GTK's thread.
        unsafe {
            (shell.init_for_window)(raw);
            (shell.set_namespace)(raw, c"frameforge-overlay".as_ptr());
            (shell.set_layer)(raw, LAYER_OVERLAY);
            (shell.set_anchor)(raw, EDGE_LEFT, 1);
            (shell.set_anchor)(raw, EDGE_TOP, 1);
            // Margins count from the monitor's edge, not from below a bar.
            (shell.set_exclusive_zone)(raw, -1);
        }
        if matches!(after, AfterHinting::LeaveHidden) {
            // Click-through is set on the GdkWindow, which has to exist by then.
            gtk_window.realize();
        }
        info!(window = label, x, y, "overlay is a layer surface");
        if matches!(after, AfterHinting::ShowAgain) {
            hang(shell, gtk_window, x, y);
            gtk_window.show_all();
        }
    });
}

/// Put the overlay at a rect of the logical desktop.
pub(crate) fn place(window: &WebviewWindow, [x, y, width, height]: [i32; 4]) {
    with_gtk_window(window, move |shell, gtk_window| {
        // An unresizable window takes its size from the request alone.
        gtk_window.set_size_request(width, height);
        gtk_window.resize(width, height);
        hang(shell, gtk_window, x, y);
    });
}

fn hang(shell: &LayerShell, gtk_window: &gtk::ApplicationWindow, x: i32, y: i32) {
    // GDK answers with the nearest monitor for a point on none.
    let Some(monitor) = gtk_window.display().monitor_at_point(x, y) else {
        warn!("no monitor to put the overlay on");
        return;
    };
    let origin = monitor.geometry();
    let raw = gtk_window.upcast_ref::<gtk::Window>().to_glib_none().0;
    // SAFETY: live GTK objects, on GTK's thread.
    unsafe {
        (shell.set_monitor)(raw, monitor.to_glib_none().0);
        (shell.set_margin)(raw, EDGE_LEFT, x - origin.x());
        (shell.set_margin)(raw, EDGE_TOP, y - origin.y());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(pairs: &'static [(&str, &str)]) -> bool {
        wanted(|key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
        })
    }

    #[test]
    fn only_niri_gets_layer_surfaces() {
        assert!(on(&[("NIRI_SOCKET", "/run/niri.sock"), ("WAYLAND_DISPLAY", "wayland-1")]));
        assert!(!on(&[("SWAYSOCK", "/run/sway.sock"), ("WAYLAND_DISPLAY", "wayland-1")]));
        assert!(!on(&[("NIRI_SOCKET", "/run/niri.sock")]));
    }

    #[test]
    fn a_chosen_x11_backend_is_respected_outside_the_appimage() {
        assert!(!on(&[
            ("NIRI_SOCKET", "s"),
            ("WAYLAND_DISPLAY", "w"),
            ("GDK_BACKEND", "x11"),
        ]));
        assert!(on(&[
            ("NIRI_SOCKET", "s"),
            ("WAYLAND_DISPLAY", "w"),
            ("GDK_BACKEND", "x11"),
            ("APPIMAGE", "/opt/FrameForge.AppImage"),
        ]));
    }
}
