//! Capture of the Warframe window as packed BGRA. A backend supplies two
//! operations, `grab_bgra` and `window_rect`; the crops and diagnostics frames
//! below are written once on top of the grab.

pub(crate) mod x11;

use crate::ocr::avg_brightness;

/// Grab the whole game window as BGRA.
fn grab_bgra() -> Result<(Vec<u8>, u32, u32), String> {
    x11::grab_bgra()
}

/// The game's window geometry in XWayland pixels, as `[x, y, w, h]`.
pub fn warframe_window_rect() -> Result<[i32; 4], String> {
    x11::window_rect()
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
    let info =
        format!("xcb/X11  {width}×{full_h}px (top 80%, cap {cap_h}px)  avg_brightness={avg}");
    Some((pixels, width, cap_h, full_h, info))
}

