//! X11 capture backend. Warframe runs under Proton as an X11 client (an
//! XWayland client on a Wayland session), so the window is grabbed over `xcb`.

// X11 capture
// ==============================================================================
//
// Warframe runs under Proton, and on a Wayland session it is an XWayland client:
// an ordinary X11 window titled exactly "Warframe". Capture therefore goes
// through plain X11 (`xcb` GetImage on the window drawable) whether the session
// is X11 or Wayland — no desktop portal, no permission prompt, no monitor-wide
// grab, and no dependency on the compositor's screencast support.
//
// Deliberately not using a cross-platform capture crate (`xcap`) for this: its
// Linux build pulls the whole Wayland/PipeWire stack in for a code path this app
// never takes, and that stack does not currently compile against a recent
// PipeWire. The three X11 requests below are all that is actually needed.
//
// Capture is one primitive — `grab_bgra`, the window grab, in the
// BGRA byte order the shared pipeline (`to_bmp`, `preprocess_for_ocr`,
// `find_rarity_bars`, `classify_card_icon`) assumes. Everything above it —
// cropping, preprocessing, rarity bars, icon classification, catalog
// matching — feeds `run_ocr` (Tesseract) for the raw text.

/// The game's X11 window title. Warframe uses this exact string under Proton,
/// with no version suffix, which is why an equality test is safe here.
const WARFRAME_WINDOW_TITLE: &str = "Warframe";

const WINDOW_NOT_FOUND: &str = "Warframe window not found";
const NO_SERVER: &str = "Cannot connect to the X server";

/// Whether an error means there is no X11 game window to capture, as opposed to
/// a failure of capturing one.
pub(super) fn no_window(error: &str) -> bool {
    error == WINDOW_NOT_FOUND || error.starts_with(NO_SERVER)
}

/// Connect to the X server named by `DISPLAY`.
///
/// A fresh connection per call rather than a cached one: capture happens at most
/// a few times a second, the handshake is local-socket cheap, and a cached
/// connection would have to be re-established anyway whenever the X server or
/// XWayland restarts.
pub(crate) fn x11_connect() -> Result<xcb::Connection, String> {
    xcb::Connection::connect(None)
        .map(|(conn, _screen)| conn)
        .map_err(|e| format!("{NO_SERVER}: {e}"))
}

/// Look up an atom by name.
fn x11_atom(conn: &xcb::Connection, name: &str) -> Result<xcb::x::Atom, String> {
    let cookie = conn.send_request(&xcb::x::InternAtom {
        only_if_exists: true,
        name: name.as_bytes(),
    });
    conn.wait_for_reply(cookie)
        .map(|reply| reply.atom())
        .map_err(|e| format!("Cannot intern the {name} atom: {e}"))
}

/// Read a window's title, preferring the EWMH `_NET_WM_NAME` (UTF-8) over the
/// legacy `WM_NAME` (Latin-1). Wine sets both; other clients may set only one.
fn x11_window_title(conn: &xcb::Connection, window: xcb::x::Window) -> Option<String> {
    let read = |property: xcb::x::Atom, r#type: xcb::x::Atom| -> Option<String> {
        let cookie = conn.send_request(&xcb::x::GetProperty {
            delete: false,
            window,
            property,
            r#type,
            long_offset: 0,
            long_length: 256,
        });
        let reply = conn.wait_for_reply(cookie).ok()?;
        let value: &[u8] = reply.value();
        (!value.is_empty()).then(|| String::from_utf8_lossy(value).into_owned())
    };

    let net_wm_name = x11_atom(conn, "_NET_WM_NAME").ok();
    let utf8_string = x11_atom(conn, "UTF8_STRING").ok();
    net_wm_name
        .zip(utf8_string)
        .and_then(|(property, r#type)| read(property, r#type))
        .or_else(|| read(xcb::x::ATOM_WM_NAME, xcb::x::ATOM_STRING))
}

/// Check if an X11 window is mapped and managed (viewable and not override-redirect).
/// Used during QueryTree fallback to filter out unmapped helper windows, popups, and tooltips.
fn x11_window_viewable(conn: &xcb::Connection, window: xcb::x::Window) -> bool {
    let cookie = conn.send_request(&xcb::x::GetWindowAttributes { window });
    conn.wait_for_reply(cookie).is_ok_and(|reply| {
        reply.map_state() == xcb::x::MapState::Viewable && !reply.override_redirect()
    })
}

/// Find the game's window. Errors when Warframe is not running, which the
/// callers surface as "capture failed" rather than as an empty frame.
///
/// Managed top-level windows are enumerated from the window manager's
/// `_NET_CLIENT_LIST_STACKING` rather than by walking the whole window tree:
/// that list holds exactly the client windows, so it cannot return a decoration
/// frame or an unmapped helper window whose title happens to match.
///
/// Window tree traversal via QueryTree is used as a fallback for window managers
/// and compositors (like Niri) that do not publish EWMH client lists.
fn warframe_window(conn: &xcb::Connection) -> Result<xcb::x::Window, String> {
    let client_list = x11_atom(conn, "_NET_CLIENT_LIST_STACKING")?;
    if client_list != xcb::x::ATOM_NONE {
        for screen in conn.get_setup().roots() {
            let cookie = conn.send_request(&xcb::x::GetProperty {
                delete: false,
                window: screen.root(),
                property: client_list,
                r#type: xcb::x::ATOM_WINDOW,
                long_offset: 0,
                long_length: 1024,
            });
            if let Ok(reply) = conn.wait_for_reply(cookie) {
                for &window in reply.value::<xcb::x::Window>() {
                    if x11_window_title(conn, window).as_deref() == Some(WARFRAME_WINDOW_TITLE) {
                        return Ok(window);
                    }
                }
            }
        }
    }

    // Fallback for Xwayland compositors (like Niri) that don't publish _NET_CLIENT_LIST_STACKING.
    // This only scans the top-level since Warframe is always found at this level.
    for screen in conn.get_setup().roots() {
        let tree_cookie = conn.send_request(&xcb::x::QueryTree {
            window: screen.root(),
        });
        if let Ok(reply) = conn.wait_for_reply(tree_cookie) {
            for &window in reply.children().iter().rev() {
                if x11_window_viewable(conn, window)
                    && x11_window_title(conn, window).as_deref() == Some(WARFRAME_WINDOW_TITLE) {
                    return Ok(window);
                }
            }
        }
    }

    Err(WINDOW_NOT_FOUND.into())
}

/// A window's origin in root coordinates plus its size.
///
/// `GetGeometry` reports a position relative to the parent — which, for a
/// reparenting window manager, is the decoration frame rather than the desktop.
/// Translating the window's own `(x, y)` into root space and subtracting it back
/// out yields the origin of the window content itself.
fn x11_window_rect(
    conn: &xcb::Connection,
    window: xcb::x::Window,
) -> Result<(i32, i32, u32, u32), String> {
    let geometry_cookie = conn.send_request(&xcb::x::GetGeometry {
        drawable: xcb::x::Drawable::Window(window),
    });
    let geometry = conn
        .wait_for_reply(geometry_cookie)
        .map_err(|e| format!("Cannot read the Warframe window geometry: {e}"))?;

    let translate_cookie = conn.send_request(&xcb::x::TranslateCoordinates {
        src_window: window,
        dst_window: geometry.root(),
        src_x: geometry.x(),
        src_y: geometry.y(),
    });
    let translated = conn
        .wait_for_reply(translate_cookie)
        .map_err(|e| format!("Cannot translate the Warframe window position: {e}"))?;

    Ok((
        (translated.dst_x() - geometry.x()) as i32,
        (translated.dst_y() - geometry.y()) as i32,
        geometry.width() as u32,
        geometry.height() as u32,
    ))
}

/// Capture the whole game window as BGRA.
///
/// X11 `ZPixmap` data at depth 24/32 is already 4 bytes per pixel in the
/// server's byte order: B, G, R, unused on the little-endian servers this runs
/// on, which is exactly the layout the shared pipeline expects. Only the unused
/// byte needs filling, because `to_bmp` ignores it but `avg_brightness` and the
/// bar detector read whole pixels and an undefined alpha makes captures
/// non-reproducible.
#[tracing::instrument(level = "debug", skip_all)]
pub(super) fn grab_bgra() -> Result<(Vec<u8>, u32, u32), String> {
    let conn = x11_connect()?;
    let window = warframe_window(&conn)?;
    let (_x, _y, width, height) = x11_window_rect(&conn, window)?;
    // A window this small is either minimised or mid-creation, and OCR on it
    // would only waste a frame.
    if width < 100 || height < 100 {
        return Err(format!("Window too small ({width}×{height})"));
    }

    let cookie = conn.send_request(&xcb::x::GetImage {
        format: xcb::x::ImageFormat::ZPixmap,
        drawable: xcb::x::Drawable::Window(window),
        x: 0,
        y: 0,
        width: width as u16,
        height: height as u16,
        plane_mask: u32::MAX,
    });
    let reply = conn
        .wait_for_reply(cookie)
        .map_err(|e| format!("Cannot capture the Warframe window: {e}"))?;

    let depth = reply.depth();
    if depth != 24 && depth != 32 {
        return Err(format!("Unsupported window depth {depth} (expected 24 or 32)"));
    }
    let expected = (width as usize) * (height as usize) * 4;
    let data = reply.data();
    if data.len() < expected {
        return Err(format!(
            "Short capture: got {} bytes for {width}×{height} (expected {expected})",
            data.len()
        ));
    }

    let mut pixels = data[..expected].to_vec();
    // MSB-first servers hand back R, G, B — rare, but a wrong guess would make
    // the rarity-bar colour tests match the wrong hues, so handle both orders.
    if conn.get_setup().image_byte_order() == xcb::x::ImageOrder::MsbFirst {
        for px in pixels.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
    }
    for px in pixels.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    Ok((pixels, width, height))
}


/// The game's window geometry in desktop coordinates, as `[x, y, w, h]`.
/// The overlay is positioned from this, so it must describe the same area the
/// capture covers — for an X11 window the capture is the whole window, and
/// Warframe under Proton is borderless, so window rect == client rect.
pub(super) fn window_rect() -> Result<[i32; 4], String> {
    let conn = x11_connect()?;
    let window = warframe_window(&conn)?;
    let (x, y, width, height) = x11_window_rect(&conn, window)?;
    Ok([x, y, width as i32, height as i32])
}

/// Whether an X11 "Warframe" window exists. False when no X server is reachable.
pub(super) fn window_exists() -> bool {
    x11_connect().is_ok_and(|conn| warframe_window(&conn).is_ok())
}
