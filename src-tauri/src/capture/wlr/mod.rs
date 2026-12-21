//! Backend for a game on Wine's Wayland driver under a compositor offering the
//! wlroots-family capture protocols (sway, Hyprland, niri, river, labwc,
//! COSMIC). Each call opens its own Wayland connection: captures run at most a
//! couple of times a second, and nothing outlives a compositor restart.

mod copy;
mod pixels;
mod place;
mod screencopy;
mod toplevels;

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1;
use wayland_protocols::ext::image_capture_source::v1::client::ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1;
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1;
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1;

/// Copying the game window needs all three ext globals.
fn offers_window_copy<'a>(interfaces: impl Iterator<Item = &'a str> + Clone) -> bool {
    [
        ExtForeignToplevelListV1::interface().name,
        ExtForeignToplevelImageCaptureSourceManagerV1::interface().name,
        ExtImageCopyCaptureManagerV1::interface().name,
    ]
    .into_iter()
    .all(|name| interfaces.clone().any(|i| i == name))
}

/// `zwlr_screencopy` alone copies the game's output, which is enough for a
/// placed game.
fn can_capture<'a>(interfaces: impl Iterator<Item = &'a str> + Clone) -> bool {
    offers_window_copy(interfaces.clone())
        || interfaces
            .into_iter()
            .any(|i| i == ZwlrScreencopyManagerV1::interface().name)
}

struct Registry;

impl Dispatch<WlRegistry, GlobalListContents> for Registry {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// The interface names the compositor offers.
fn offered_interfaces() -> Result<Vec<String>, String> {
    let conn = Connection::connect_to_env().map_err(|e| e.to_string())?;
    let (globals, _) = registry_queue_init::<Registry>(&conn).map_err(|e| e.to_string())?;
    let list = globals.contents().clone_list();
    Ok(list.into_iter().map(|g| g.interface).collect())
}

/// Whether the compositor offers a way to capture the game.
pub(super) fn interfaces_present() -> bool {
    match offered_interfaces() {
        Ok(list) => can_capture(list.iter().map(String::as_str)),
        Err(e) => {
            tracing::debug!("No Wayland compositor to probe: {e}");
            false
        }
    }
}

/// The game window where the compositor can copy one, else its output
/// cropped to the game.
pub(super) fn grab_bgra() -> Result<(Vec<u8>, u32, u32), String> {
    let interfaces = offered_interfaces()?;
    let has = |name: &str| interfaces.iter().any(|i| i == name);
    if offers_window_copy(interfaces.iter().map(String::as_str)) {
        let listing = toplevels::list()?;
        match listing.game_or_err()?.ext {
            Some(handle) => return copy::grab(&listing, &handle),
            // The game is only known to the wlr list, which has no handle to copy.
            None if !has(ZwlrScreencopyManagerV1::interface().name) => return Err(
                "The compositor lists the game without a handle to copy and offers no output copy"
                    .into(),
            ),
            None => {}
        }
    }
    screencopy::grab()
}

/// The game's rect in XWayland pixels.
pub(super) fn window_rect() -> Result<[i32; 4], String> {
    place::xwayland_rect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW_COPY: [&str; 3] = [
        "ext_foreign_toplevel_list_v1",
        "ext_foreign_toplevel_image_capture_source_manager_v1",
        "ext_image_copy_capture_manager_v1",
    ];

    #[test]
    fn window_copy_globals_capture() {
        assert!(can_capture(WINDOW_COPY.into_iter()));
    }

    #[test]
    fn screencopy_alone_captures() {
        assert!(can_capture(
            ["wl_shm", "zwlr_screencopy_manager_v1"].into_iter()
        ));
    }

    #[test]
    fn a_missing_toplevel_source_falls_back_to_the_output() {
        // sway 1.11 and niri: an output source, no toplevel source.
        let sway_1_11 = [
            "ext_foreign_toplevel_list_v1",
            "ext_image_copy_capture_manager_v1",
            "zwlr_screencopy_manager_v1",
        ];
        assert!(!offers_window_copy(sway_1_11.into_iter()));
        assert!(can_capture(sway_1_11.into_iter()));
        assert!(offers_window_copy(WINDOW_COPY.into_iter()));
    }

    #[test]
    fn an_incomplete_window_copy_set_does_not_capture() {
        // sway 1.11 and niri: an output source, no toplevel source.
        let partial = [
            "ext_foreign_toplevel_list_v1",
            "ext_image_copy_capture_manager_v1",
        ];
        assert!(!can_capture(partial.into_iter()));
    }

    #[test]
    fn kde_globals_alone_do_not_capture() {
        let kwin = [
            "org_kde_plasma_window_management",
            "zkde_screencast_unstable_v1",
        ];
        assert!(!can_capture(kwin.into_iter()));
    }
}
