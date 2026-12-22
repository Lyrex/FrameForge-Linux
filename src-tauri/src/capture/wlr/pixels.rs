//! `wl_shm` frames to the packed BGRA the X11 grab returns.

use wayland_client::protocol::wl_shm::Format;
use wayland_client::WEnum;

/// One 4-byte pixel to B, G, R, 255. The X or A byte is dropped: compositors
/// leave it undefined for X formats, and Wine windows come through as 0.
fn converter(format: Format) -> Option<fn([u8; 4]) -> [u8; 4]> {
    fn ten(word: u32, shift: u32) -> u8 {
        ((word >> shift & 0x3ff) >> 2) as u8
    }
    Some(match format {
        // Little-endian words: memory order is already B, G, R, X.
        Format::Argb8888 | Format::Xrgb8888 => |p| [p[0], p[1], p[2], 255],
        Format::Abgr8888 | Format::Xbgr8888 => |p| [p[2], p[1], p[0], 255],
        Format::Argb2101010 | Format::Xrgb2101010 => |p| {
            let w = u32::from_le_bytes(p);
            [ten(w, 0), ten(w, 10), ten(w, 20), 255]
        },
        Format::Abgr2101010 | Format::Xbgr2101010 => |p| {
            let w = u32::from_le_bytes(p);
            [ten(w, 20), ten(w, 10), ten(w, 0), 255]
        },
        _ => return None,
    })
}

fn accepts(format: Format) -> bool {
    converter(format).is_some()
}

fn format_name(format: WEnum<Format>) -> String {
    match format {
        WEnum::Value(f) => format!("{f:?}"),
        WEnum::Unknown(raw) => format!("{raw:#x}"),
    }
}

pub(super) fn first_accepted(offered: &[WEnum<Format>]) -> Result<Format, String> {
    offered
        .iter()
        .find_map(|f| match *f {
            WEnum::Value(f) if accepts(f) => Some(f),
            _ => None,
        })
        .ok_or_else(|| {
            let names: Vec<_> = offered.iter().copied().map(format_name).collect();
            format!(
                "The compositor offers no usable pixel format: {}",
                names.join(", ")
            )
        })
}

/// Packed BGRA with alpha 255. The stride may exceed `width × 4`; the padding
/// is dropped.
pub(super) fn to_bgra(
    raw: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    format: Format,
) -> Result<Vec<u8>, String> {
    let convert =
        converter(format).ok_or_else(|| format!("Unsupported pixel format {format:?}"))?;
    if width == 0 || height == 0 || u64::from(stride) < u64::from(width) * 4 {
        return Err(format!(
            "Unusable frame: {width}×{height} with stride {stride}"
        ));
    }
    let (row, stride) = (width as usize * 4, stride as usize);
    if raw.len() < stride * (height as usize - 1) + row {
        return Err(format!(
            "Frame of {} bytes does not fit {width}×{height} with stride {stride}",
            raw.len()
        ));
    }
    let mut out = Vec::with_capacity(row * height as usize);
    for line in raw.chunks(stride).take(height as usize) {
        for &px in line[..row].as_chunks::<4>().0 {
            out.extend_from_slice(&convert(px));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACCEPTED: [Format; 8] = [
        Format::Argb8888,
        Format::Xrgb8888,
        Format::Abgr8888,
        Format::Xbgr8888,
        Format::Argb2101010,
        Format::Xrgb2101010,
        Format::Abgr2101010,
        Format::Xbgr2101010,
    ];

    /// One pixel with red 0x40, green 0x80, blue 0xC0 in `format`, and the
    /// given garbage in the X or alpha position.
    fn pixel(format: Format, junk: u8) -> [u8; 4] {
        let ten = |v: u32| v << 2 | 1; // low bits that the shift must drop
        match format {
            Format::Argb8888 | Format::Xrgb8888 => [0xC0, 0x80, 0x40, junk],
            Format::Abgr8888 | Format::Xbgr8888 => [0x40, 0x80, 0xC0, junk],
            Format::Argb2101010 | Format::Xrgb2101010 => {
                let w = ten(0xC0) | ten(0x80) << 10 | ten(0x40) << 20 | u32::from(junk & 3) << 30;
                w.to_le_bytes()
            }
            _ => {
                let w = ten(0x40) | ten(0x80) << 10 | ten(0xC0) << 20 | u32::from(junk & 3) << 30;
                w.to_le_bytes()
            }
        }
    }

    #[test]
    fn every_accepted_format_gives_bgra_with_alpha_forced() {
        for format in ACCEPTED {
            assert!(accepts(format));
            let raw: Vec<u8> = [0, 255].iter().flat_map(|&j| pixel(format, j)).collect();
            assert_eq!(
                to_bgra(&raw, 2, 1, 8, format).unwrap(),
                [0xC0, 0x80, 0x40, 255, 0xC0, 0x80, 0x40, 255],
                "{format:?}"
            );
        }
    }

    #[test]
    fn stride_padding_is_dropped() {
        for format in ACCEPTED {
            let px = pixel(format, 0);
            // Two rows of one pixel, each followed by eight bytes of padding.
            let mut raw = Vec::new();
            for _ in 0..2 {
                raw.extend_from_slice(&px);
                raw.extend_from_slice(&[9; 8]);
            }
            assert_eq!(
                to_bgra(&raw, 1, 2, 12, format).unwrap(),
                [0xC0, 0x80, 0x40, 255, 0xC0, 0x80, 0x40, 255],
                "{format:?}"
            );
        }
    }

    #[test]
    fn ten_bit_extremes_map_to_the_full_8_bit_range() {
        let white: u32 = 0x3ff | 0x3ff << 10 | 0x3ff << 20;
        let out = to_bgra(&white.to_le_bytes(), 1, 1, 4, Format::Xrgb2101010).unwrap();
        assert_eq!(out, [255; 4]);
    }

    #[test]
    fn an_unknown_format_is_refused_by_name() {
        assert!(!accepts(Format::Rgb565));
        let err = to_bgra(&[0; 4], 1, 1, 4, Format::Rgb565).unwrap_err();
        assert!(err.contains("Rgb565"), "{err}");
    }

    #[test]
    fn the_first_convertible_format_is_used() {
        use Format::{Abgr8888, Rgb565, Xrgb8888};
        let offered = [
            WEnum::Unknown(0x1234),
            WEnum::Value(Rgb565),
            WEnum::Value(Xrgb8888),
            WEnum::Value(Abgr8888),
        ];
        assert_eq!(first_accepted(&offered), Ok(Xrgb8888));
        let err = first_accepted(&offered[..2]).unwrap_err();
        assert!(err.contains("0x1234, Rgb565"), "{err}");
    }

    #[test]
    fn an_unusable_layout_is_refused() {
        let f = Format::Xrgb8888;
        assert!(to_bgra(&[0; 8], 0, 1, 0, f).is_err());
        assert!(to_bgra(&[0; 8], 1, 0, 4, f).is_err());
        assert!(to_bgra(&[0; 8], 2, 1, 4, f).is_err(), "stride under a row");
        assert!(to_bgra(&[0; 4], 2, 1, 8, f).is_err(), "buffer too short");
    }
}
