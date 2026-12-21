//! Screen capture + OCR for Warframe relic reward detection.
//!
//! This module separates the Tesseract engine (`tesseract.rs`) from
//! platform-agnostic domain logic (preprocessing, BMP encoding, word matching,
//! catalog matching, and reward item extraction).

mod tesseract;

pub use tesseract::*;

// ─── Domain logic (platform-agnostic) ────────────────────────────────────────

/// Compute average pixel brightness from a BGRA buffer (sampled every 64 pixels).
pub fn avg_brightness(pixels: &[u8]) -> u32 {
    let sum: u32 = pixels.as_chunks::<4>().0.iter().step_by(64)
        .map(|p| (p[0] as u32 + p[1] as u32 + p[2] as u32) / 3)
        .sum();
    sum / (pixels.len() / 4 / 64).max(1) as u32
}

/// Crop a BGRA rectangle out of a full frame. All coordinates are 0.0–1.0
/// fractions.
///
/// Returns `None` when the rectangle is under four pixels on a side.
fn crop_bgra(
    pixels: &[u8], full_w: u32, full_h: u32,
    x_start: f32, x_end: f32, y_start: f32, y_end: f32,
) -> Option<(Vec<u8>, u32, u32)> {
    let col_s = (full_w as f32 * x_start.clamp(0.0, 1.0)) as usize;
    let col_e = ((full_w as f32 * x_end.clamp(0.0, 1.0)) as usize).min(full_w as usize);
    let row_s = (full_h as f32 * y_start.clamp(0.0, 1.0)) as usize;
    let row_e = ((full_h as f32 * y_end.clamp(0.0, 1.0)) as usize).min(full_h as usize);
    let rect_w = (col_e - col_s) as u32;
    let rect_h = (row_e - row_s) as u32;
    if rect_w < 4 || rect_h < 4 {
        return None;
    }
    let src_stride = full_w as usize * 4;
    let dst_stride = rect_w as usize * 4;
    let mut cropped = vec![0u8; dst_stride * rect_h as usize];
    for row in 0..rect_h as usize {
        let src = (row_s + row) * src_stride + col_s * 4;
        let dst = row * dst_stride;
        cropped[dst..dst + dst_stride].copy_from_slice(&pixels[src..src + dst_stride]);
    }
    Some((cropped, rect_w, rect_h))
}


/// Grayscale + contrast stretch on BGRA pixels.
/// Converting to grayscale is the key step: element icons (❄ Cold, 🔥 Heat, ☠ Toxin)
/// are colored glyphs — OCR rejects these lines as graphics. After grayscale
/// they become neutral-brightness shapes, so OCR reads the white text on either
/// side of the icon instead of dropping the whole line.
pub fn preprocess_for_ocr(pixels: &[u8], width: u32, height: u32) -> (Vec<u8>, u32, u32) {
    let mut out = pixels.to_vec();
    for px in out.chunks_mut(4) {
        // Standard luminance: 0.299 R + 0.587 G + 0.114 B (BGRA order)
        let gray = ((px[2] as u32 * 299 + px[1] as u32 * 587 + px[0] as u32 * 114) / 1000)
            .min(255) as u8;
        // Mild contrast stretch [20, 235] → [0, 255]
        let v = ((gray as i32 - 20) * 255 / 215).clamp(0, 255) as u8;
        px[0] = v;
        px[1] = v;
        px[2] = v;
    }
    (out, width, height)
}


// ─── BMP encoding ─────────────────────────────────────────────────────────────

/// Encode BGRA pixels as a 24-bit BGR BMP.
pub fn to_bmp(pixels_bgra: &[u8], width: u32, height: u32) -> Vec<u8> {
    let row_bytes = width * 3;
    let padding   = (4 - row_bytes % 4) % 4;
    let row_stride = row_bytes + padding;
    let image_size = row_stride * height;
    let file_size  = 54 + image_size;

    let mut bmp = Vec::with_capacity(file_size as usize);
    // File header
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&file_size.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&54u32.to_le_bytes());
    // Info header
    bmp.extend_from_slice(&40u32.to_le_bytes());
    bmp.extend_from_slice(&(width as i32).to_le_bytes());
    bmp.extend_from_slice(&(-(height as i32)).to_le_bytes()); // top-down
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&24u16.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    bmp.extend_from_slice(&image_size.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    // Pixel rows (BGRA → BGR + padding)
    for row in 0..height {
        for col in 0..width {
            let i = ((row * width + col) * 4) as usize;
            bmp.push(pixels_bgra[i]);
            bmp.push(pixels_bgra[i + 1]);
            bmp.push(pixels_bgra[i + 2]);
        }
        bmp.extend(std::iter::repeat_n(0, padding as usize));
    }
    bmp
}

// ─── Word matching helpers ────────────────────────────────────────────────────

fn lev_dist(a: &str, b: &str) -> usize {
    let a = a.as_bytes();
    let b = b.as_bytes();
    let (m, n) = (a.len(), b.len());
    if m.abs_diff(n) > 3 { return 99; }
    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0usize; n + 1];
    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            curr[j] = if a[i-1] == b[j-1] { prev[j-1] }
                      else { 1 + prev[j].min(curr[j-1]).min(prev[j-1]) };
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

/// Check whether `catalog_word` appears in `ocr_words` via:
///   1. Exact match
///   2. Prefix match: OCR truncated ("prime"→"pri", "voruna"→"vor")
///   3. Suffix substring: "neuroptics" → OCR gives "rüroptics"/"tearoptics" which
///      both contain "optics" — the distinctive suffix is preserved even when the
///      prefix is garbled. Check last 5+ chars as a substring in any OCR word.
///   4. Levenshtein ≤ 1 (or ≤ 2 for ≥8-char words) for single-char typos
///   5. Sliding-window inside longer merged tokens ("Sevagotfirime")
pub fn word_found_in_set(
    catalog_word: &str,
    ocr_words: &std::collections::HashSet<String>,
) -> bool {
    if ocr_words.contains(catalog_word) { return true; }
    if catalog_word.len() < 4 { return false; }

    // Prefix: OCR word is the leading portion of the catalog word
    for ocr_w in ocr_words {
        if ocr_w.len() >= 3 && catalog_word.starts_with(ocr_w.as_str()) { return true; }
    }

    // Suffix substring: check if last N chars of catalog word appear inside any OCR word
    // Handles "neuroptics" → "rüroptics" because both contain "optics"
    // Guard: reject when the suffix appears at exactly position 1 — that means an OCR
    // word is a prefix-stripped version of the catalog word (e.g. "bronco" contains
    // suffix "ronco" of "akbronco" at position 1, which is a false positive).
    if catalog_word.len() >= 6 {
        let suffix_len = (catalog_word.len() / 2).max(5); // half the word, min 5 chars
        let suffix = &catalog_word[catalog_word.len() - suffix_len..];
        if ocr_words.iter().any(|w| w.find(suffix).is_some_and(|p| p != 1)) { return true; }
    }

    // Edit budget by word length. 4 chars is the shortest word this fuzzy-matches
    // at all; below that the guard above has already returned. One edit in a 4-char
    // word is a quarter of it, enough to land on a different real catalog word
    // instead of a damaged read of this one: "limb" reaches "limbo", "gara" reaches
    // "galatine", "khra" reaches "khora", "star" reaches "stars". Those short words
    // are usually the only part of a reward name that identifies it, so a wrong hit
    // scores a full catalog entry for an item that was never on screen.
    let max_dist = if catalog_word.len() >= 8 {
        2
    } else if catalog_word.len() >= 5 {
        1
    } else {
        0
    };
    let wb = catalog_word.as_bytes();
    for ocr_w in ocr_words {
        // Full-word Levenshtein — reject pure prefix/suffix insertions (len_diff == dist && >= 2)
        // e.g. dist("akbronco","bronco")=2 with len_diff=2 is just "ak" prepended, not a typo.
        // Also require OCR word ≥4 chars: 3-char HUD noise ("RAM","FPS","GPU") must not
        // fuzzy-match 4-char catalog words ("gram","fang"…) regardless of screen position.
        if ocr_w.len() >= 4 {
            let dist = lev_dist(catalog_word, ocr_w);
            let len_diff = (catalog_word.len() as isize - ocr_w.len() as isize).unsigned_abs();
            if dist <= max_dist && !(len_diff == dist && len_diff >= 2) { return true; }
        }
        // Sliding window (merged tokens — e.g. OCR reads "SevagothPrime" as one word).
        // Require the OCR token to be at least 4 chars longer than the catalog word so
        // standalone words that differ by 1 char (e.g. "band" ↔ "hand" inside "handle")
        // don't produce false matches. Genuine merges are always 4+ chars longer.
        let ob = ocr_w.as_bytes();
        if ob.len() >= wb.len() + 4 {
            for (win_start, win) in ob.windows(wb.len()).enumerate() {
                let errs = wb.iter().zip(win.iter()).filter(|(a, b)| a != b).count();
                // Guard: reject exact suffix matches where the catalog word cleanly
                // terminates a longer OCR word (e.g. "fang" ending "sarofang").
                // "Sarofang" is a single correctly-read word; "fang" appearing at its
                // tail is a lexical coincidence, not an OCR merge artifact.
                // Only guard exact matches (errs == 0) — fuzzy matches are always valid.
                // win_start >= 3 avoids blocking short prefixes like "ak" in "akbronco".
                if errs == 0 && win_start + wb.len() == ob.len() && win_start >= 3 { continue; }
                if errs <= max_dist { return true; }
            }
        }
    }
    false
}

/// True when OCR read every word of `display_name`. Words are cut the way
/// `build_word_set` cuts them, since a word it drops ("&" in "Silva & Aegis")
/// can never be read.
fn every_word_seen(display_name: &str, words: &std::collections::HashSet<String>) -> bool {
    let norm = normalise(display_name);
    let mut name_words = norm.split(|c: char| !c.is_ascii_alphabetic()).filter(|w| w.len() >= 3).peekable();
    name_words.peek().is_some() && name_words.all(|w| word_found_in_set(w, words))
}

// ─── Catalog matching ─────────────────────────────────────────────────────────

/// Normalise OCR text for catalog matching.
/// ASCII letters are lowercased. Common diacritics are mapped to their ASCII
/// base (é→e, ü→u, …) so fuzzy matching still works when OCR returns
/// accented surrogates instead of plain letters. Everything else → space.
pub fn normalise(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii() { return c.to_ascii_lowercase(); }
            match c {
                'À'|'Á'|'Â'|'Ã'|'Ä'|'Å'|'à'|'á'|'â'|'ã'|'ä'|'å' => 'a',
                'È'|'É'|'Ê'|'Ë'|'è'|'é'|'ê'|'ë' => 'e',
                'Ì'|'Í'|'Î'|'Ï'|'ì'|'í'|'î'|'ï' => 'i',
                'Ò'|'Ó'|'Ô'|'Õ'|'Ö'|'ò'|'ó'|'ô'|'õ'|'ö' => 'o',
                'Ù'|'Ú'|'Û'|'Ü'|'ù'|'ú'|'û'|'ü' => 'u',
                'Ñ'|'ñ' => 'n',
                'Ç'|'ç' => 'c',
                'Ý'|'ý'|'ÿ' => 'y',
                _ => ' ',
            }
        })
        .collect()
}

// ─── Rarity bar detection ─────────────────────────────────────────────────────

// At UI scale 100 the bars sit at 55% of the capture on 1080p and 4K alike.
// The margin either side is for UI scales without a recorded frame.
const BAR_BAND_Y_LO_FRAC: f32 = 0.45;
const BAR_BAND_Y_HI_FRAC: f32 = 0.97;

// A bar is a coloured band about 0.006 of the capture height thick, edged by a
// dark outline above and below. This is the distance from the band's middle
// row to the outline (7 rows at 4K, 3 at 1080p).
const BAR_OUTLINE_FRAC: f32 = 0.0038;

// How much brighter the band must be than its outline. Every value tried from
// 6 to 16 counts the labelled corpus right. From 18 up, the dim outer end of a
// bronze bar starts to drop out.
const BAR_CONTRAST: i32 = 12;

fn lum_at(pixels: &[u8], pix_w: u32, x: u32, y: u32) -> i32 {
    let i = ((y * pix_w + x) * 4) as usize;
    pixels.get(i..i + 3).map_or(0, |p| (p[0] as i32 + p[1] as i32 + p[2] as i32) / 3)
}

/// Marks the columns of row `y` where a band at least `d` rows thick is
/// brighter than the outline `d` rows above and below. Text strokes are too
/// thin to pass, and out-of-focus scenery has no outline whatever its colour.
fn bar_stripe(pixels: &[u8], pix_w: u32, y: u32, d: u32) -> Vec<bool> {
    let half = (d / 2).max(1);
    (0..pix_w)
        .map(|x| {
            let lum = |y| lum_at(pixels, pix_w, x, y);
            let band = lum(y - half).min(lum(y)).min(lum(y + half));
            let outline = |c: u32| (c - 1..=c + 1).map(lum).min().unwrap_or(0);
            band >= outline(y - d).max(outline(y + d)) + BAR_CONTRAST
        })
        .collect()
}

fn lit_runs(mask: &[bool]) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut start = None;
    for (x, &lit) in mask.iter().chain([&false]).enumerate() {
        match (lit, start) {
            (true, None) => start = Some(x),
            (false, Some(s)) => { runs.push((s, x)); start = None; }
            _ => {}
        }
    }
    runs
}

/// Finds the row through the middle of the rarity bars and returns it with its
/// `bar_stripe` mask. Only runs of 2% of the width count toward a row's score,
/// so text and specks lose to the bars, which are about 12% each.
fn find_bar_row(pixels: &[u8], pix_w: u32, pix_h: u32) -> Option<(u32, Vec<bool>)> {
    if pixels.len() < (pix_w * pix_h * 4) as usize { return None; }
    let d = ((pix_h as f32 * BAR_OUTLINE_FRAC).round() as u32).max(2);
    let y_lo = ((pix_h as f32 * BAR_BAND_Y_LO_FRAC) as u32).max(d + 1);
    let y_hi = ((pix_h as f32 * BAR_BAND_Y_HI_FRAC) as u32).min(pix_h.saturating_sub(d + 1));
    let min_run = (pix_w / 50) as usize;
    (y_lo..y_hi)
        .map(|y| {
            let mask = bar_stripe(pixels, pix_w, y, d);
            let covered: usize = lit_runs(&mask).iter()
                .map(|(s, e)| e - s)
                .filter(|&len| len >= min_run)
                .sum();
            (covered, y, mask)
        })
        .filter(|(covered, _, _)| *covered > 0)
        .max_by_key(|(covered, _, _)| *covered)
        .map(|(_, y, mask)| (y, mask))
}

/// Direct card-count check on the bar row: is the *outermost* card's known
/// x-position for an N-card layout inside a bar? Checked from 4 cards down. A
/// layout's outer slot only lights up when that many cards are actually
/// present, so the first hit is the true count.
fn probe_card_count(pixels: &[u8], pix_w: u32, pix_h: u32) -> Option<usize> {
    const HALF_WIDTH: f32 = 0.03;
    let (_, mask) = find_bar_row(pixels, pix_w, pix_h)?;
    (1..=4usize).rev().find(|&n| {
        let center = hardcoded_card_centers(n)[0];
        let lo = ((center - HALF_WIDTH) * pix_w as f32).max(0.0) as usize;
        let hi = (((center + HALF_WIDTH) * pix_w as f32) as usize).min(mask.len());
        // Requiring 60% of the window allows for the diamond's break at the
        // slot centre, and the next layout's outer slot covers less than half.
        lo < hi && mask[lo..hi].iter().filter(|&&lit| lit).count() * 10 >= (hi - lo) * 6
    })
}

/// Locates the coloured rarity bars below the reward cards.
/// Returns `(Some((centers, bar_y_frac)), diagnostic_string)`, where `centers`
/// are card centres as fractions of image width and `bar_y_frac` is the bar
/// row as a fraction of image height. The diagnostic string is always
/// populated for session log inclusion.
pub fn find_rarity_bars(pixels: &[u8], pix_w: u32, pix_h: u32) -> (Option<(Vec<f32>, f32)>, String) {
    let Some((y, mask)) = find_bar_row(pixels, pix_w, pix_h) else {
        return (None, format!(
            "no bars — no outlined bar row in y={:.0}–{:.0}%",
            BAR_BAND_Y_LO_FRAC * 100.0, BAR_BAND_Y_HI_FRAC * 100.0,
        ));
    };

    // Each bar is broken by its diamond, and a dim stretch of a bronze bar can
    // break it again, by up to about 1.2% of the width. Runs further apart
    // than that do not belong to the same row of cards.
    let min_piece = (pix_w as usize / 1000).max(2);
    let max_break = pix_w as usize * 15 / 1000;
    let mut groups: Vec<(usize, usize, usize)> = Vec::new(); // start, end, lit
    for (s, e) in lit_runs(&mask).into_iter().filter(|(s, e)| e - s >= min_piece) {
        match groups.last_mut() {
            Some(g) if s - g.1 <= max_break => { g.1 = e; g.2 += e - s; }
            _ => groups.push((s, e, e - s)),
        }
    }
    let Some(&(x0, x1, _)) = groups.iter().max_by_key(|g| g.2) else {
        return (None, format!("no bars — bar row y={:.3} has no runs", y as f32 / pix_h as f32));
    };

    // Cards are equal-width and abut, and each bar is broken by its diamond at
    // the card centre. The count is the largest N whose N equal slices of the
    // span all have a break at their centre, because the gap between two bars
    // is about as narrow as a diamond and splitting on gaps cannot tell them
    // apart. A wrong N puts some slice centre on solid bar. Cutting a 2-card
    // row in four, for example, puts its quarter centres there.
    let tol = ((pix_w as f32 * 0.004).round() as usize).max(2);
    let unlit_near = |c: usize| {
        let lo = c.saturating_sub(tol).max(x0);
        let hi = (c + tol + 1).min(x1);
        mask[lo..hi].iter().any(|&lit| !lit)
    };
    let span = (x1 - x0) as f32;
    let Some(centers) = (1..=4usize).rev().find_map(|n| {
        let centers: Vec<f32> = (0..n).map(|k| x0 as f32 + (k as f32 + 0.5) * span / n as f32).collect();
        centers.iter().all(|&c| unlit_near(c as usize)).then_some(centers)
    }) else {
        return (None, format!(
            "no bars — bar row y={:.3}, span x={:.3}–{:.3} has no diamond at any slice centre",
            y as f32 / pix_h as f32, x0 as f32 / pix_w as f32, x1 as f32 / pix_w as f32,
        ));
    };
    let centers: Vec<f32> = centers.iter().map(|c| c / pix_w as f32).collect();

    let bar_y = y as f32 / pix_h as f32;
    let diag = format!(
        "{} bars — centers x=[{}], bar_y={:.3} ({:.0}%), span x={:.3}–{:.3}",
        centers.len(),
        centers.iter().map(|x| format!("{:.3}", x)).collect::<Vec<_>>().join(", "),
        bar_y, bar_y * 100.0, x0 as f32 / pix_w as f32, x1 as f32 / pix_w as f32,
    );
    (Some((centers, bar_y)), diag)
}

// ─── Icon component classifier ────────────────────────────────────────────────

/// What the card icon looks like, used to constrain catalog matching.
#[derive(Debug, Clone, PartialEq)]
pub enum IconType {
    /// Generic REUSED component shape — same icon appears across many primes.
    /// e.g. all neuroptics share the same helmet silhouette, all barrels look alike.
    /// The TEXT below identifies WHICH prime it belongs to.
    Component(&'static str), // "neuroptics" | "systems" | "chassis" |
                              // "barrel" | "stock" | "receiver" | "handle" |
                              // "blade" | "grip" | "upper limb" | "lower limb"
    /// Full 3D model of a unique warframe or weapon.
    /// Every prime has its own unique render → card always shows "[Name] Prime Blueprint".
    /// The TEXT (or partial text) gives us the [Name].
    FullModel,
    /// Forma spiral (distinctively blue)
    Forma,
    /// Could not classify
    Unknown,
}

/// Classify the reward card icon using an 8×8 spatial brightness grid.
///
/// Features extracted:
///   fill_ratio — fraction of grid cells above threshold (dense = full model)
///   aspect     — bounding-box width / height (> 1 wide, < 1 tall)
///   cm_y       — vertical centre-of-mass (0 = top, 1 = bottom)
///   symmetry   — left / right balance (1 = symmetric)
///   blue_dom   — blue channel dominance (Forma indicator)
///
/// Rule set (in priority order):
///   ① Forma        — blue channel dominates → blue spiral icon
///   ② FullModel    — high fill + even spread → complete warframe/weapon render;
///                    text gives "[Name] Prime Blueprint"
///   ③ neuroptics   — bright top half, symmetric, roughly square (helmet shape)
///   ④ systems      — bright central region, compact, somewhat circular (gear)
///   ⑤ chassis      — large central region, wider, lower CoM (torso)
///   ⑥ barrel       — wide aspect ratio (elongated horizontal part)
///   ⑦ handle       — tall aspect ratio (elongated vertical / melee handle)
///   ⑧ blade        — low symmetry, moderate aspect (flat asymmetric part)
///   ⑨ upper/lower limb — low fill, arc-shaped (bow components)
///   Unknown        — ambiguous; fall back to text-only matching
pub fn classify_card_icon(
    pixels: &[u8], pix_w: u32, pix_h: u32,
    x_left: f32, x_right: f32, bar_y: f32,
) -> IconType {
    // Card icon sits between the card top and the rarity bar.
    // In the capture buffer the icon occupies roughly bar_y-0.28 → bar_y-0.04.
    let iy_top = ((bar_y - 0.28).max(0.0) * pix_h as f32) as u32;
    let iy_bot = ((bar_y - 0.04).min(1.0) * pix_h as f32) as u32;
    let ix_lo  = (x_left  * pix_w as f32) as u32;
    let ix_hi  = (x_right * pix_w as f32).min(pix_w as f32) as u32;
    if ix_hi <= ix_lo || iy_bot <= iy_top { return IconType::Unknown; }

    const G: usize = 8;
    let mut lum  = [[0.0f32; G]; G];
    let mut blue = [[0.0f32; G]; G];
    let mut cnt  = [[0u32;  G]; G];

    for y in iy_top..iy_bot {
        let gy = (((y - iy_top) as f32 / (iy_bot - iy_top) as f32) * G as f32)
                     .min(G as f32 - 1.0) as usize;
        for x in ix_lo..ix_hi {
            let gx = (((x - ix_lo) as f32 / (ix_hi - ix_lo) as f32) * G as f32)
                         .min(G as f32 - 1.0) as usize;
            let i = ((y * pix_w + x) * 4) as usize;
            if i + 2 >= pixels.len() { continue; }
            let b = pixels[i]     as f32;
            let g = pixels[i + 1] as f32;
            let r = pixels[i + 2] as f32;
            lum [gy][gx] += (r + g + b) / 3.0;
            blue[gy][gx] += b;
            cnt [gy][gx] += 1;
        }
    }
    for gy in 0..G { for gx in 0..G {
        let c = cnt[gy][gx];
        if c > 0 { lum[gy][gx] /= c as f32; blue[gy][gx] /= c as f32; }
    }}

    let avg_lum  = lum.iter().flatten().sum::<f32>()  / (G*G) as f32;
    let avg_blue = blue.iter().flatten().sum::<f32>() / (G*G) as f32;

    // ① Forma: blue channel clearly stronger than average luminance
    if avg_blue > 75.0 && avg_blue > avg_lum * 1.35 { return IconType::Forma; }

    // Threshold: cells are "bright" if > 40 % of the peak cell
    let peak = lum.iter().flatten().cloned().fold(0.0f32, f32::max);
    let thr  = peak * 0.40;

    let mut bright_rows = [false; G];
    let mut bright_cols = [false; G];
    let mut n_bright = 0usize;
    let mut cx_sum   = 0.0f32;
    let mut cy_sum   = 0.0f32;

    for gy in 0..G { for gx in 0..G {
        if lum[gy][gx] > thr {
            bright_rows[gy] = true;
            bright_cols[gx] = true;
            n_bright += 1;
            cx_sum += gx as f32;
            cy_sum += gy as f32;
        }
    }}
    if n_bright == 0 { return IconType::Unknown; }

    // Centre-of-mass (0 = top/left, 1 = bottom/right)
    let cm_x = cx_sum / n_bright as f32 / (G-1) as f32;
    let cm_y = cy_sum / n_bright as f32 / (G-1) as f32;

    // Bounding box of bright region
    let row_lo = bright_rows.iter().position(|&b| b).unwrap_or(0)    as f32 / (G-1) as f32;
    let row_hi = bright_rows.iter().rposition(|&b| b).unwrap_or(G-1) as f32 / (G-1) as f32;
    let col_lo = bright_cols.iter().position(|&b| b).unwrap_or(0)    as f32 / (G-1) as f32;
    let col_hi = bright_cols.iter().rposition(|&b| b).unwrap_or(G-1) as f32 / (G-1) as f32;

    let bb_h   = (row_hi - row_lo).max(0.01);
    let bb_w   = (col_hi - col_lo).max(0.01);
    let aspect = bb_w / bb_h;            // > 1 wide,  < 1 tall
    let fill   = n_bright as f32 / (G*G) as f32;  // 0 – 1

    // Left / right symmetry score
    let l: f32 = (0..G).map(|gy| (0..G/2).map(|gx| lum[gy][gx]).sum::<f32>()).sum();
    let r: f32 = (0..G).map(|gy| (G/2..G).map(|gx| lum[gy][gx]).sum::<f32>()).sum();
    let symmetry = 1.0 - (l - r).abs() / (l + r + 0.001);

    let _ = cm_x; // reserved for future use

    // ② FullModel — complete warframe pose or full weapon render.
    //    Fills the card frame densely and relatively evenly.
    //    Text below gives "[Name]" → result is "[Name] Prime Blueprint".
    if fill > 0.55 && avg_lum > 70.0 { return IconType::FullModel; }

    // ③ Neuroptics — helmet silhouette, rounded top.
    //    CoM upper half, symmetric left/right, roughly square bounding box.
    if cm_y < 0.45 && symmetry > 0.72 && (0.5..=2.0).contains(&aspect) {
        return IconType::Component("neuroptics");
    }

    // ④ Systems — round mechanical ring / gear.
    //    Central CoM, compact, relatively symmetric and circular.
    if cm_y > 0.35 && cm_y < 0.65 && symmetry > 0.68 && (0.6..=1.7).contains(&aspect) && fill > 0.20 {
        return IconType::Component("systems");
    }

    // ⑤ Chassis — larger torso / body piece.
    //    CoM centre-to-low, more filled, wider than neuroptics.
    if cm_y > 0.42 && fill > 0.28 && (0.7..=2.2).contains(&aspect) {
        return IconType::Component("chassis");
    }

    // ⑥ Barrel / Stock / Receiver — elongated horizontal.
    //    Bounding box much wider than tall (aspect > 2).
    if aspect > 2.0 { return IconType::Component("barrel"); }

    // ⑦ Handle / Grip — elongated vertical (melee handle).
    //    Bounding box much taller than wide (aspect < 0.5).
    if aspect < 0.5 { return IconType::Component("handle"); }

    // ⑧ Blade — flat, angular, asymmetric.
    //    Moderate aspect but low left/right symmetry.
    if symmetry < 0.60 && (0.7..=3.0).contains(&aspect) {
        return IconType::Component("blade");
    }

    // ⑨ Upper / Lower Limb — curved bow piece (arc = low fill, hollow centre).
    if fill < 0.22 && (0.7..=2.5).contains(&aspect) {
        return if cm_y < 0.50 {
            IconType::Component("upper limb")
        } else {
            IconType::Component("lower limb")
        };
    }

    IconType::Unknown
}

/// Given a word set from OCR text, extract the most likely item NAME
/// (strip known non-name words: "prime", "blueprint", component names, "owned", etc.)
fn extract_item_name_words(words: &std::collections::HashSet<String>) -> Vec<String> {
    const SKIP: &[&str] = &[
        "prime", "blueprint", "owned", "crafted", "bl", "neuroptics", "systems",
        "chassis", "barrel", "stock", "receiver", "handle", "blade", "grip",
        "limb", "upper", "lower", "string", "link", "carapace", "cerebrum",
        "forma", "riven", "sliver", "ayatan",
    ];
    words.iter()
        .filter(|w| w.len() >= 3 && !SKIP.contains(&w.as_str()))
        .cloned()
        .collect()
}

/// Sanity-check detected bar centers.
/// Rejects detections caused by card artwork (orange forma gear, gold weapons)
/// which produce centers that are bunched together or out of range.
/// Valid 4-card centers span ~0.52 (e.g. 0.24→0.76); false-positive clusters
/// span much less (e.g. 0.372→0.706 = 0.334, seen with forma-heavy rewards).
fn bar_centers_are_valid(centers: &[f32]) -> bool {
    let n = centers.len();
    if n == 0 { return false; }
    // Outermost centers must be in a plausible screen zone.
    // Upper bound raised to 0.90 — at 2560×1440 the rightmost card genuinely
    // lands past 0.85 (observed at x=0.862 in a live session log).
    if centers[0] < 0.15 || centers[n - 1] > 0.90 { return false; }
    if n < 2 { return true; }
    // Reject if any two adjacent bars are closer than 0.08.
    // The expected gap between cards is ~0.17 (4-card layout).
    // Bars within 0.08 of each other are a double-detection of the same bar
    // or a false positive from card artwork — they'd leave one column with no
    // OCR text and another column absorbing text from two cards at once.
    for pair in centers.windows(2) {
        if pair[1] - pair[0] < 0.08 { return false; }
    }
    // Cards sit on a fixed pitch, so the gaps between real bars are equal to within
    // a pixel or two. The span check below only looks at the outermost pair, so a
    // lopsided set gets through whenever its two ends happen to land the right
    // distance apart. [0.204, 0.316, 0.655] spans 0.451 against the 0.46 expected
    // of three cards, but its gaps differ threefold. The columns built from it put
    // two cards' text into a single column and cross their component names.
    if n >= 3 {
        let gaps: Vec<f32> = centers.windows(2).map(|p| p[1] - p[0]).collect();
        let mean = gaps.iter().sum::<f32>() / gaps.len() as f32;
        // A third of the ~0.13 card pitch. Wide enough for the jitter of locating
        // the small rarity arrows, and well under a card's width.
        if gaps.iter().any(|g| (g - mean).abs() > 0.04) { return false; }
    }
    let span = centers[n - 1] - centers[0];
    // Expected spans per card count (measured from real captures)
    let expected = match n {
        2 => 0.34f32,
        3 => 0.46,
        _ => 0.52, // 4 cards
    };
    (span - expected).abs() < 0.10
}

/// Evenly-distributed card X centers (fraction of image width) for N cards.
/// Calibrated from bar-detected centers on 1920×1080 captures: 4-card spread
/// is 0.31→0.69 (spacing ≈0.127), not the old 0.24→0.76.
/// `probe_card_count` looks for a bar at the outermost of these per layout.
fn hardcoded_card_centers(n: usize) -> Vec<f32> {
    match n {
        1 => vec![0.50],
        2 => vec![0.435, 0.565],
        3 => vec![0.37, 0.50, 0.63],
        _ => vec![0.31, 0.44, 0.56, 0.69], // 4 cards (default / full squad)
    }
}

/// Groups OCR text entries into card candidates by 2D proximity: two entries
/// join the same cluster when both their x-gap and y-gap are within
/// tolerance. This is what lets a wrapped 2-line title ("Lavos Prime Chassis"
/// / "Blueprint" — same x, one line-height apart) join one card, while two
/// different cards sitting on the same visual row (same y, card-width x-gap)
/// stay separate. Union-find over all pairs, since a title can in principle
/// wrap to a middle line that bridges top and bottom fragments.
/// Returns clusters sorted left-to-right by mean x.
fn cluster_title_entries(
    entries: &[(String, f32, f32)],
    x_tol: f32,
    y_tol: f32,
) -> Vec<(Vec<String>, f32)> {
    let n = entries.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], i: usize) -> usize {
        if parent[i] != i {
            let root = find(parent, parent[i]);
            parent[i] = root;
        }
        parent[i]
    }
    for i in 0..n {
        for j in (i + 1)..n {
            let (_, xi, yi) = &entries[i];
            let (_, xj, yj) = &entries[j];
            if (xi - xj).abs() <= x_tol && (yi - yj).abs() <= y_tol {
                let (ri, rj) = (find(&mut parent, i), find(&mut parent, j));
                if ri != rj { parent[ri] = rj; }
            }
        }
    }
    let mut groups: std::collections::HashMap<usize, (Vec<String>, Vec<f32>)> =
        std::collections::HashMap::new();
    for (i, (text, x, _y)) in entries.iter().enumerate() {
        let root = find(&mut parent, i);
        let entry = groups.entry(root).or_default();
        entry.0.push(text.clone());
        entry.1.push(*x);
    }
    let mut clusters: Vec<(Vec<String>, f32)> = groups.into_values()
        .map(|(texts, xs)| {
            let cx = xs.iter().sum::<f32>() / xs.len() as f32;
            (texts, cx)
        })
        .collect();
    clusters.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
    clusters
}

/// A squad can never produce more reward cards than it has members — if
/// clustering (run with no knowledge of squad size) finds more candidates
/// than that hard cap, two of them are really one card whose title split
/// across a wider gap than `cluster_title_entries`'s tolerance expected.
/// Repeatedly merge whichever adjacent pair (clusters are x-sorted) has the
/// smallest x-gap until the cap is met — the smallest gap is the one most
/// likely to be a single over-split card rather than two real neighbours.
fn merge_clusters_to_cap(mut clusters: Vec<(Vec<String>, f32)>, cap: usize) -> Vec<(Vec<String>, f32)> {
    while clusters.len() > cap && clusters.len() > 1 {
        let mut best_i = 0usize;
        let mut best_gap = f32::MAX;
        for i in 0..clusters.len() - 1 {
            let gap = clusters[i + 1].1 - clusters[i].1;
            if gap < best_gap { best_gap = gap; best_i = i; }
        }
        let (texts_b, cx_b) = clusters.remove(best_i + 1);
        let (texts_a, cx_a) = &mut clusters[best_i];
        let n_a = texts_a.len() as f32;
        let n_b = texts_b.len() as f32;
        *cx_a = (*cx_a * n_a + cx_b * n_b) / (n_a + n_b);
        texts_a.extend(texts_b);
    }
    clusters
}

// ─── Matching helpers (standalone fns — no closure capture issues) ────────────

/// Builds the OCR vocabulary with one (unique name, card text) entry per text a
/// reward card can print. Entries are keyed by text because Forma prints two
/// texts for one unique name, "Forma Blueprint" and "2 X Forma Blueprint".
pub fn reward_cards(rewards: impl IntoIterator<Item = (String, String)>) -> Vec<(String, String)> {
    let mut cards: Vec<(String, String)> = rewards.into_iter()
        .filter(|(_, name)| !name.is_empty())
        .map(|(unique, name)| (unique, card_text(&name)))
        .collect();
    // Some relic tables leave the unique name empty, so an entry for the same text that has one is kept.
    cards.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.is_empty().cmp(&b.0.is_empty())));
    cards.dedup_by(|a, b| a.1 == b.1);
    cards
}

/// The catalogue spells a count as "2X Forma Blueprint", and the card prints it as "2 X Forma Blueprint".
fn card_text(name: &str) -> String {
    match name.split_once("X ") {
        Some((n, rest)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => format!("{n} X {rest}"),
        _ => name.to_string(),
    }
}

pub fn split_count(text: &str) -> (u32, &str) {
    text.split_once(" X ")
        .and_then(|(n, name)| Some((n.parse().ok()?, name)))
        .unwrap_or((1, text))
}

/// OCR often joins the owned/crafted ribbon to the title, as in
/// "17 Crafted 2 X Forma Blueprint", where the count is 2.
fn read_count(texts: &[String]) -> Option<u32> {
    let joined = texts.join(" ");
    let tokens: Vec<&str> = joined.split_whitespace().collect();
    tokens.iter().enumerate().find_map(|(i, token)| {
        let digits = token.strip_suffix(['x', 'X']).filter(|d| !d.is_empty())
            .or_else(|| tokens.get(i + 1).filter(|t| t.eq_ignore_ascii_case("x")).map(|_| *token))?;
        digits.parse().ok()
    })
}

/// The penalty is small enough that it only decides between cards whose names
/// score the same, which are the two Forma cards.
fn count_penalty(card: &str, read: Option<u32>) -> f32 {
    if split_count(card).0 == read.unwrap_or(1) { 0.0 } else { 0.01 }
}

fn score_card(card: &str, words: &std::collections::HashSet<String>, read: Option<u32>) -> f32 {
    score_item(split_count(card).1, words) - count_penalty(card, read)
}

fn build_word_set(texts: &[String]) -> std::collections::HashSet<String> {
    let corrected = texts.join(" ")
        .replace('@', "bl").replace(')', "d").replace('&', " p");
    normalise(&corrected).chars()
        .map(|c| if c.is_ascii_alphabetic() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .filter(|w| w.len() >= 3)
        .map(|s| s.to_string())
        .collect()
}

fn score_item(display_name: &str, words: &std::collections::HashSet<String>) -> f32 {
    let norm = normalise(display_name);
    // Deduplicate so repeated words (e.g. "prime" twice in "Kavasa Prime Kubrow Collar Kavasa
    // Prime Band") don't inflate the matched/n_ocr ratio and outscore shorter correct matches.
    let mut seen = std::collections::HashSet::new();
    let item_words: Vec<&str> = norm.split_whitespace()
        .filter(|&w| seen.insert(w))
        .collect();
    if item_words.is_empty() { return 0.0; }
    let n_catalog = item_words.len() as f32;
    let n_ocr = words.len() as f32;
    let matched = item_words.iter()
        .filter(|&&w| word_found_in_set(w, words))
        .count();

    // Use max of two coverage ratios:
    //  • matched/n_catalog — what fraction of the catalog item's words appear in OCR
    //  • matched/n_ocr     — what fraction of the OCR words the catalog item explains
    // This prevents long item names from being penalised when they explain ALL the OCR
    // words. E.g. OCR {assis, blueprint}: "Xaku Prime Chassis Blueprint" (4 words)
    // matches both via suffix and exact → max(2/4, 2/2) = 1.0, beating "Forma Blueprint"
    // (2 words, matches 1/2) whose pure catalog-coverage score 0.50 previously won.
    //
    // A full catalog match scores 1.0. A partial match is capped at 0.9, so an
    // extra unmatched catalog word (e.g. "Chassis" on "Lavos Prime Chassis
    // Blueprint") can't beat the exact name via the length bonus below.
    let base = if matched == item_words.len() {
        1.0
    } else {
        (matched as f32 / n_catalog)
            .max(if n_ocr > 0.0 { matched as f32 / n_ocr } else { 0.0 })
            * 0.9
    };

    // Length-affinity bonus for unmatched catalog words.
    // OCR almost always preserves word length (substitutes chars, not inserts them),
    // so prefer catalog words whose length is close to the OCR word length.
    // Max bonus per unmatched word is 0.08/n — always less than one matched word (1/n).
    let len_bonus: f32 = item_words.iter()
        .filter(|&&w| !word_found_in_set(w, words))
        .map(|&cw| {
            words.iter()
                .map(|ow| {
                    let diff = (cw.len() as isize - ow.len() as isize).unsigned_abs();
                    if diff == 0 { 0.08_f32 } else if diff == 1 { 0.04 } else { 0.0 }
                })
                .fold(0.0_f32, f32::max)
        })
        .sum::<f32>() / n_catalog;

    base + len_bonus
}

// ─── Reward item extraction ───────────────────────────────────────────────────

pub struct MatchParams<'a> {
    pub pixels: &'a [u8],
    pub pix_w: u32,
    pub pix_h: u32,
    pub raw_full: &'a str,
    pub ocr_lines: &'a [(String, f32, f32)],
    /// (unique name, card text) pairs from `reward_cards`. A matched card is
    /// reported by its text, which also tells the two Forma cards apart.
    pub catalog: &'a [(String, String)],
    pub capture_info: &'a str,
    pub hint_squad_size: Option<crate::log_watcher::SquadHint>,
    pub player_names: &'a [String],
}

/// Relic reward detection.
///
/// 1. Full-frame raw OCR → text with line X/Y positions.
/// 2. Cluster title lines by X/Y proximity → one column per card.
/// 3. Per-card word set → prefix + fuzzy match against relic catalog.
/// 4. Full-frame fill for cards no column matched.
#[tracing::instrument(level = "info", skip_all)]
pub fn extract_reward_items_twophase(
    params: super::OcrParams<'_>,
) -> (bool, bool, Vec<String>, Vec<f32>, String) {
    let super::OcrParams { pixels, pix_w, pix_h, game_h: _game_h, catalog, capture_info, hint_squad_size, player_names, debug_dir } = params;

    // ── 1. Raw OCR ────────────────────────────────────────────────────────────
    // Reward screens average 30–40 even on their dark backgrounds, so a frame
    // below 10 is an unmapped or obscured window. Reading one costs a 4K frame
    // two empty Tesseract passes.
    const NEAR_BLACK: u32 = 10;
    let avg = avg_brightness(pixels);
    let engine_output = if avg < NEAR_BLACK {
        Ok(Default::default())
    } else {
        run_ocr(pixels, pix_w, pix_h, OcrLayout::Scattered)
    };

    let (raw_full, ocr_lines) =
        match engine_output {
            Ok(r) => r,
            Err(e) => return (false, false, vec![], vec![],
                format!("├─ Capture  : {}\n└─ OCR error: {}", capture_info, e)),
        };
    if raw_full.len() < 4 {
        // Save the captured BMP — open in photo viewer to diagnose:
        //   Black image  → capture grabbed an unmapped or obscured window
        //   Game content → OCR engine issue (tessdata missing/language)
        let debug_bmp = debug_dir.join("frameforge_capture_debug.bmp");
        let _ = std::fs::write(&debug_bmp, to_bmp(pixels, pix_w, pix_h));
        let kind = if avg < 30 { "dark-frame" } else { "ocr-empty" };
        return (false, false, vec![], vec![], format!(
            "├─ Capture  : {}\n└─ OCR      : returned no text ({}, avg={})\n   Saved: {}",
            capture_info, kind, avg, debug_bmp.display()
        ));
    }

    // Relic selection screens show relics named with a quality tier
    // ("Axi N9 Intact Relic", "Neo R3 Flawless Relic", etc.). Endless missions
    // show "1 Relic Opened" in the Endless Bonus tracker, which a bare " relic"
    // check incorrectly matched, causing every reward-screen attempt to be
    // skipped. The reward screen's own header also names the cracked relic once
    // ("Axi D6 Intact"); the picker lists several, so it takes two quality words.
    {
        let lower = raw_full.to_lowercase();
        const QUALITY: &[&str] = &["intact", "exceptional", "flawless", "radiant"];
        let quality_hits: usize = QUALITY.iter()
            .map(|q| lower.matches(q).count())
            .sum();
        if lower.contains(" relic") && quality_hits >= 2 {
            return (false, true, vec![], vec![], format!(
                "├─ Capture  : {}\n└─ OCR      : relic selection screen detected (skipped)",
                capture_info
            ));
        }
    }

    match_reward_items(MatchParams {
        pixels, pix_w, pix_h, raw_full: &raw_full, ocr_lines: &ocr_lines,
        catalog, capture_info, hint_squad_size, player_names,
    })
}

/// Post-OCR reward matching: title clusters → card columns → catalog match → fill.
///
/// Split out from `extract_reward_items_twophase` so the pure text logic can be
/// driven with recorded OCR lines, independent of the platform-specific capture
/// and OCR path. `pixels` is still needed for the rarity-bar and card-icon
/// probes; pass the captured frame, or an empty slice when replaying recorded
/// lines (bar detection then returns no bars and the text path is exercised).
pub fn match_reward_items(
    params: MatchParams<'_>,
) -> (bool, bool, Vec<String>, Vec<f32>, String) {
    let MatchParams { pixels, pix_w, pix_h, raw_full, ocr_lines, catalog, capture_info, hint_squad_size: hint, player_names } = params;
    let hint_squad_size = hint.map(|hint| hint.size);

    // Rarity bars and the outer-slot probe are diagnostic-only — logged in the
    // debug output below, but never used to decide card count or column
    // position. Real debug sessions showed bars firing confidently on the
    // wrong screen (mission-end HUD) before the reward screen even rendered,
    // and flip-flopping attempt-to-attempt even once the real screen was up.
    let (bar_result, bar_diag) = find_rarity_bars(pixels, pix_w, pix_h);
    let probed_card_count = probe_card_count(pixels, pix_w, pix_h);
    let bars_look_valid = bar_result.as_ref()
        .is_some_and(|(centers, _)| bar_centers_are_valid(centers));
    let have_bars = bar_result.is_some();
    let _bar_y_frac = bar_result.as_ref().map(|(_, by)| *by).unwrap_or(0.0);

    // Fixed cutoff near the bottom of the capture.
    // is_player_name handles name filtering; the bar-based cutoff was unreliable
    // (bar detection often placed bar_y too high, deleting valid item text).
    let ocr_y_max: f32 = 0.57;

    // Returns true if `text` resembles a known player name (≥80% char similarity).
    // Handles typical OCR garbling: "Dragonivan65" → "Dragonivan650", trailing symbols, etc.
    let is_player_name = |text: &str| -> bool {
        let t = text.trim().to_lowercase();
        if t.is_empty() { return false; }
        for name in player_names {
            let n = name.to_lowercase();
            // Fast path: exact substring in either direction
            if t.contains(&n) || n.contains(&t) { return true; }
            // Fuzzy path: Levenshtein ≤ 20% of the longer string
            let max_len = t.len().max(n.len());
            let threshold = (max_len / 5).max(1);
            if lev_dist(&t, &n) <= threshold { return true; }
        }
        false
    };

    // Returns true if the line is a card UI badge (ownership/craft status), not an item name.
    // Matches "Owned", "Crafted", "@ 4 Owned", "8 Crafted", "Unranked", etc.
    // Strips "@", numbers, and symbols — if only stopwords remain, it's a badge line.
    let is_ui_badge = |text: &str| -> bool {
        const BADGE_WORDS: &[&str] = &["owned", "crafted", "unranked", "mastered"];
        let meaningful: Vec<&str> = text.split_whitespace()
            .filter(|w| !w.starts_with('@') && w.parse::<u32>().is_err()
                    && w.len() > 1  // single chars like "O" (OCR mis-read of "0") are not meaningful
                    && w.chars().any(|c| c.is_alphabetic()))
            .collect();
        !meaningful.is_empty()
            && meaningful.iter().all(|w| BADGE_WORDS.contains(&w.to_lowercase().as_str()))
    };

    // Every fissure reward is a prime item ("Prime" in name) or Forma Blueprint.
    // OCR frequently garbles "Prime" into "+rime", "Prtme", or merges it with the
    // next word ("Primeteüroptics").  Count any word that is "prime"-like:
    //   • starts with "prim"         → catches merged tokens like "primete..."
    //   • within edit-distance 1     → catches "+rime", "pnme", "prlme" etc.
    //   • "forma" or ≤1 edit of it  → catches "rorma", "torma" etc.
    let is_prime_like = |w: &str| -> bool {
        if w.starts_with("prim") && w.len() >= 4 { return true; }
        if w == "pri" { return true; }  // OCR truncation: "Lavos Prime" → "Lavos Pri"
        if w.len() >= 3 && w.len() <= 9 { return lev_dist(w, "prime") <= 1; }
        false
    };
    let is_forma_like = |w: &str| -> bool {
        if w == "forma" { return true; }
        if w.len() >= 3 && w.len() <= 7 { return lev_dist(w, "forma") <= 1; }
        false
    };

    // Title-band entries (text, x, y) that survive the y/badge/player-name
    // filters — card count and column position now emerge from clustering
    // these by (x, y) proximity, instead of being decided before looking at
    // them. A wrapped 2-line title ("Lavos Prime Chassis" / "Blueprint" —
    // same x, one line-height apart) joins one cluster; two different cards
    // on the same row (same y, card-width x-gap) stay in separate clusters.
    let title_entries: Vec<(String, f32, f32)> = ocr_lines.iter()
        .filter(|(t, _, y)| t.trim().len() >= 3 && *y >= 0.10 && *y < ocr_y_max && !is_player_name(t) && !is_ui_badge(t))
        .map(|(t, x, y)| (t.clone(), *x, *y))
        .collect();
    let title_lines: Vec<&str> = title_entries.iter().map(|(t, _, _)| t.as_str()).collect();

    // Prime/Forma keyword count is logged as a cross-check against the
    // cluster-derived card count below, not used to drive it — every Prime
    // part and every Forma card says one of these words, so a big mismatch
    // is a useful diagnostic even though it no longer picks the count.
    let raw_norm = normalise(&title_lines.join(" "));
    let prime_count = raw_norm.split_whitespace().filter(|&w| is_prime_like(w)).count();
    let forma_count  = raw_norm.split_whitespace().filter(|&w| is_forma_like(w)).count();

    // x-gap tolerance tight enough to keep two adjacent cards' titles apart
    // while tolerating normal OCR jitter within one card's own title.
    const CLUSTER_X_TOL: f32 = 0.06;
    // y-gap tolerance wide enough to join a wrapped title's second line (one
    // line-height below, same x) to its first, but well short of the gap to
    // an unrelated row further down (e.g. a leaked "N Owned/Crafted" badge).
    const CLUSTER_Y_TOL: f32 = 0.08;
    let raw_clusters = cluster_title_entries(&title_entries, CLUSTER_X_TOL, CLUSTER_Y_TOL);
    let raw_cluster_count = raw_clusters.len();
    // hint_squad_size is a hard ceiling (a squad can never produce more cards
    // than members) but NOT a floor: DE's client-side EE.log never reveals
    // whether another squad member's reward was null, so a squad of 4 with
    // one empty-handed member still only shows 3 cards. If clustering found
    // more candidates than the ceiling allows, merge the closest adjacent
    // pair(s) back together — the smallest x-gap is the one most likely to
    // be a single over-split title rather than two real neighbouring cards.
    let squad_cap = hint_squad_size.unwrap_or(4).clamp(1, 4);
    let columns: Vec<(Vec<String>, f32)> = merge_clusters_to_cap(raw_clusters, squad_cap);

    // ── Raw OCR lines log (all lines, accepted + skipped with reason) ────────
    let raw_ocr_log: String = {
        let mut lines_log = Vec::new();
        for (i, (text, x, y)) in ocr_lines.iter().enumerate() {
            let tl = text.to_lowercase();
            let skip = if *y < 0.10 {
                Some(format!("y={:.2} < 0.10 top-HUD cutoff", y))
            } else if *y >= ocr_y_max {
                Some(format!("y={:.2} >= {:.2} below-bar cutoff", y, ocr_y_max))
            } else if is_player_name(text) {
                Some("player name".into())
            } else if is_ui_badge(text) {
                Some("UI badge".into())
            } else if tl.contains("booster") || tl.contains("relic opened") || tl.contains("endless bonus") {
                Some("endless bonus UI".into())
            } else {
                None
            };
            let entry = match skip {
                Some(r) => format!("  [{:>2}] {:>4} x={:.2} y={:.2}  ✗ {} — \"{}\"",
                    i, "", x, y, r, text.trim()),
                None    => format!("  [{:>2}] {:>4} x={:.2} y={:.2}  ✓ \"{}\"",
                    i, "", x, y, text.trim()),
            };
            lines_log.push(entry);
        }
        lines_log.join("\n")
    };

    let mut items: Vec<String> = Vec::new();
    let mut positions: Vec<f32> = Vec::new();

    let mut col_match_log: Vec<String> = Vec::new();
    let mut any_low_confidence = false;

    for (col_idx, (col_texts, cx)) in columns.iter().enumerate() {
        if items.len() >= squad_cap { break; }
        let words = build_word_set(col_texts);
        let col_read = read_count(col_texts);

        // Log what OCR text this column contains
        let col_preview: Vec<&str> = col_texts.iter().take(4).map(|s| s.trim()).collect();
        if words.is_empty() {
            col_match_log.push(format!(
                "  Col[{}] x={:.2}: (no words) — skipped\n    OCR: {:?}",
                col_idx, cx, col_preview));
            continue;
        }

        // An "Owned"/"Crafted" ribbon sitting near this column's title is
        // the clearest known OCR-corruption case (the ribbon's pixels bleed
        // into the title read — real case: "Calibaäl Prime@ueprint" instead
        // of "Caliban Prime Blueprint"). Loose x tolerance on purpose: the
        // ribbon isn't always x-aligned with the title the way wrapped
        // title lines are.
        let badge_nearby = ocr_lines.iter()
            .any(|(t, x, y)| is_ui_badge(t) && (*x - *cx).abs() < 0.15 && *y < ocr_y_max);

        // ── Text-based scoring ───────────────────────────────────────────────
        let mut best_score = 0.0f32;
        let mut best_word_count = 0usize;
        let mut best_card: Option<String> = None;
        let mut top3: Vec<(f32, String)> = Vec::new(); // for logging
        for (_, card) in catalog {
            if card.len() < 5 { continue; }
            let s = score_card(card, &words, col_read);
            let wc = normalise(split_count(card).1).split_whitespace().count();
            if s > best_score || (s >= best_score - 1e-6 && wc > best_word_count) {
                best_score = s;
                best_word_count = wc;
                best_card = Some(card.clone());
            }
            // Collect top-3 for logging (keep sorted, max 3)
            if s > 0.0 {
                top3.push((s, card.clone()));
                top3.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
                top3.truncate(3);
            }
        }
        let top3_str = top3.iter()
            .map(|(s, n)| format!("{:.2} \"{}\"", s, n))
            .collect::<Vec<_>>().join(" · ");
        // A garbled OCR word (e.g. "uepqint" for "blueprint") can fall
        // outside the Levenshtein tolerance and get dropped from scoring
        // entirely, leaving only generic words ("prime") to discriminate —
        // that's how an unrelated item won a 3-way tie over the real
        // "Saryn Prime Blueprint" (real case, below the 0.67 floor anyway,
        // but the same tie shape can land above it too). A near-tie in the
        // raw text score is treated as "not actually confident" even when
        // the top score alone clears the floor.
        let text_tied = top3.len() >= 2 && (top3[0].0 - top3[1].0) < 0.05;

        // ── Icon-based fallback when text match is weak ──────────────────────
        let mut icon_log = String::new();
        let mut icon_accepted = false;
        if best_score < 0.67 && have_bars {
            let bar_y = _bar_y_frac;
            // Columns are no longer evenly spaced, so size the icon crop from
            // this column's actual gap to its nearest neighbour rather than
            // an assumed fixed grid width.
            let half_w = {
                let left_gap = columns.get(col_idx.wrapping_sub(1))
                    .filter(|_| col_idx > 0)
                    .map(|(_, ocx)| (cx - ocx).abs());
                let right_gap = columns.get(col_idx + 1).map(|(_, ocx)| (ocx - cx).abs());
                let gaps: Vec<f32> = [left_gap, right_gap].into_iter().flatten().collect();
                match gaps.into_iter().fold(None, |acc: Option<f32>, g| Some(acc.map_or(g, |a| a.min(g)))) {
                    Some(min_gap) => (min_gap / 2.0).clamp(0.05, 0.14),
                    None => 0.10,
                }
            };
            let icon_type = classify_card_icon(
                pixels, pix_w, pix_h,
                (cx - half_w).max(0.0), (cx + half_w).min(1.0), bar_y
            );
            let name_words = extract_item_name_words(&words);
            let component_filter: Option<&str> = match &icon_type {
                IconType::Component(c) => Some(c),
                IconType::Forma        => Some("forma"),
                IconType::FullModel    => Some("blueprint"),
                IconType::Unknown      => None,
            };
            icon_log = format!("\n    Icon: text={:.2} < 0.67 → classifier={:?}{}",
                best_score, icon_type,
                component_filter.map(|c| format!(" suffix=\"{}\"", c)).unwrap_or_default());

            if let Some(comp) = component_filter {
                let comp_norm = normalise(comp);
                let mut icon_best_score = 0.0f32;
                let mut icon_best_card: Option<String> = None;
                let mut icon_top3: Vec<(f32, String)> = Vec::new();
                for (_, card) in catalog {
                    if card.len() < 5 { continue; }
                    let dn = normalise(card);
                    if !dn.contains(comp_norm.as_str()) { continue; }
                    let name_matched = name_words.iter()
                        .filter(|nw| dn.contains(nw.as_str()))
                        .count();
                    let s = (if name_words.is_empty() { 0.5 }
                            else { name_matched as f32 / name_words.len() as f32 })
                        - count_penalty(card, col_read);
                    if s > icon_best_score {
                        icon_best_score = s;
                        icon_best_card = Some(card.clone());
                    }
                    if s > 0.0 {
                        icon_top3.push((s, card.clone()));
                        icon_top3.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
                        icon_top3.truncate(3);
                    }
                }
                let icon_top3_str = icon_top3.iter()
                    .map(|(s, n)| format!("{:.2} \"{}\"", s, n))
                    .collect::<Vec<_>>().join(" · ");
                icon_log += &format!("\n    Icon top3: {}", icon_top3_str);
                if icon_best_score >= 0.4 {
                    icon_log += &format!("\n    Icon accepted: {:.2} → \"{}\"",
                        icon_best_score,
                        icon_best_card.as_deref().unwrap_or("?"));
                    best_score = icon_best_score;
                    best_card = icon_best_card;
                    icon_accepted = true;
                } else {
                    icon_log += "\n    Icon rejected (score < 0.40)";
                }
            }
        }

        // ── Log this column ──────────────────────────────────────────────────
        let best_display = best_card.as_deref().unwrap_or("—");
        let col_preview: Vec<&str> = col_texts.iter().map(|s| s.trim()).collect();
        let words_str: String = {
            let mut ws: Vec<&str> = words.iter().map(|s| s.as_str()).collect();
            ws.sort();
            ws.join(", ")
        };
        col_match_log.push(format!(
            "  Col[{}] x={:.2}: score={:.2} → \"{}\"\n    OCR: {:?}\n    Words: {{{}}}\n    Top3: {}{}",
            col_idx, cx, best_score, best_display, col_preview, words_str, top3_str, icon_log
        ));

        // A passing score can come from a read of only one or two words, which
        // cannot tell "Wisp Prime Neuroptics" from "Wisp Prime Chassis". Unless
        // the icon confirmed the card, trust it only when every word was read.
        let full_word_match = best_card.as_ref()
            .is_some_and(|card| every_word_seen(split_count(card).1, &words));

        // A near-tie in the raw text score is only a red flag when the winner
        // itself isn't a full word match — two genuinely different candidates
        // scoring the same with weak evidence (the "Pride Mesa..." vs "Saryn
        // Prime Blueprint" 3-way tie, real case) is not confidence, it's luck.
        // A tie between a short name and a longer superset of it that both
        // happen to score 1.0 ("Lavos Prime Blueprint" vs "...Chassis
        // Blueprint") is already resolved correctly by the word-count
        // tiebreak above and must not be re-flagged here.
        //
        // Require 0.67 per column. Two OCR words that are both generic ("prime",
        // "blueprint") already score about 0.93 against every "X Prime
        // Blueprint", so the threshold does not reject them; the tie rule
        // below does, because all those names score the same. One extra
        // garbled word drops the score to about 0.63, which the threshold
        // rejects. A rejected column falls back to raw text instead of
        // borrowing words from other columns.
        if best_score < 0.67 || (!icon_accepted && text_tied && !full_word_match) {
            // Unknown item (WFCD not yet updated or OCR garbled).
            // Emit raw OCR text with a "?:" prefix so the overlay can still show something.
            // No truncation here: a debug sample truncated to 3 fragments was
            // exactly what hid the evidence needed to diagnose merged-column
            // bugs in real user reports.
            let raw = col_texts.iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            if !raw.is_empty() {
                items.push(format!("?:{}", raw));
                positions.push(*cx);
                // A retry may read the card properly. Counting it as confident
                // would also let it replace a matched read of the same size.
                any_low_confidence = true;
            }
            continue;
        }
        let card = match best_card { Some(c) => c, None => continue };

        if !icon_accepted && !full_word_match {
            any_low_confidence = true;
        }

        // A badge-flagged column without an EE.log override (handled above)
        // and without a full word match is exactly the unreliable-OCR case
        // this is guarding against — don't lock in a possibly-wrong identity
        // (Pattern B: a ribbon-corrupted "Calibaäl Prime@ueprint" confidently
        // matched the wrong item). Demote to low-confidence instead so the
        // retry loop gets another frame to read it cleanly.
        if badge_nearby && !full_word_match && !icon_accepted {
            col_match_log.push(format!(
                "  Col[{}] x={:.2}: badge-flagged column without full word match — demoted to low-confidence",
                col_idx, cx));
            let raw = col_texts.iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            if !raw.is_empty() {
                items.push(format!("?:{}", raw));
                positions.push(*cx);
                any_low_confidence = true;
            }
            continue;
        }

        // Split-detection: the x/y clustering above can still under-split two
        // real cards into one bucket (e.g. unusually wide OCR jitter on that
        // attempt). After accounting for every word of the chosen match,
        // check whether the leftover words independently point at a second
        // catalog item — if so, recover it as its own card instead of
        // silently discarding it. This is exactly how "Atlas Prime Chassis
        // Blueprint" got lost merging into a forced "Braton Prime Blueprint"
        // bucket before this redesign (real debug log, Voltar test 3).
        let chosen_words: std::collections::HashSet<String> =
            normalise(split_count(&card).1).split_whitespace().map(|s| s.to_string()).collect();
        let leftover_words: std::collections::HashSet<String> = words.iter()
            .filter(|w| !chosen_words.contains(w.as_str()))
            .cloned()
            .collect();
        let mut split_item: Option<String> = None;
        if !badge_nearby && leftover_words.len() >= 2 && items.len() + 1 < squad_cap {
            let mut split_best_score = 0.0f32;
            let mut split_best_card: Option<String> = None;
            for (_, card2) in catalog {
                if card2.len() < 5 || *card2 == card { continue; }
                let s2 = score_card(card2, &leftover_words, None);
                if s2 > split_best_score {
                    split_best_score = s2;
                    split_best_card = Some(card2.clone());
                }
            }
            if split_best_score >= 0.55 {
                if let Some(card2) = split_best_card {
                    col_match_log.push(format!(
                        "  Col[{}] split: leftover {{{}}} → \"{}\" ({:.2}) — recovered as separate card",
                        col_idx,
                        { let mut lw: Vec<&str> = leftover_words.iter().map(|s| s.as_str()).collect(); lw.sort(); lw.join(", ") },
                        card2, split_best_score
                    ));
                    split_item = Some(card2);
                }
            }
        }

        // No dedup here — each column is a distinct physical card.
        // Two players cracking the same relic legitimately show the same reward twice.
        // The `seen` set is only used in section 3b (full-frame fallback) where we
        // don't have column separation.
        items.push(card);
        positions.push(*cx);
        if let Some(card2) = split_item {
            items.push(card2);
            positions.push(*cx);
        }
        let _ = col_idx;
    }

    // ── 3b. Full-frame fill ───────────────────────────────────────────────────
    // The card count is the (squad-capped) cluster count itself — there is
    // no separate bar/word-driven estimate left to reconcile it against.
    let estimated_cards = columns.len().max(1);

    // The fill may only recover cards the OCR actually saw. Every real card
    // leaves text in its column, so the number of columns that carried text is
    // the ceiling on how many items can exist. estimated_cards can exceed it when
    // a signal over-counts — a hovered card's description tooltip adds a stray
    // "Prime" token, or item artwork trips a phantom rarity bar — and the fill was
    // padding that surplus with a catalog item assembled from the other cards'
    // shared "prime"/"chassis"/"blueprint" words (fuzzy matching even lets an
    // absent model name like "trinity" register), inventing a reward for a column
    // that showed nothing. Cap the fill at the columns with text; estimated_cards
    // is left untouched so is_complete still waits for every card to be read
    // across retries rather than locking on a partial frame.
    //
    // Trade-off: a card whose text collapsed into a neighbour's column is no
    // longer recovered by guessing from the whole frame. That is rare once the
    // columns are spread apart, and a fabricated reward is the worse outcome.
    let fill_limit = estimated_cards.min(
        columns.iter().filter(|(t, _)| !build_word_set(t).is_empty()).count()
    );

    if items.len() < fill_limit {
        // Apply the same y-range filter used in column matching: exclude top-HUD
        // lines (y < 0.10) AND lines below the rarity bars (y >= ocr_y_max).
        // Without the bar cutoff, player names just below the bars (e.g. "HAR180::")
        // leak into the word set and produce false item matches like "Harrow Prime Blueprint".
        let fill_lines: Vec<String> = ocr_lines.iter()
            .filter(|(_, _, y)| *y >= 0.10 && *y < ocr_y_max)
            .map(|(t, _, _)| t.clone())
            .collect();
        let all_words = build_word_set(&fill_lines);
        let fill_read = read_count(&fill_lines);

        // Words that appear in almost every reward and carry no item-specific
        // information. Excluded when finding which OCR line "anchors" each item
        // (for left-to-right ordering), but still used in scoring.
        const GENERIC: &[&str] = &["prime", "owned", "crafted", "blueprint"];

        // Find candidates with score ≥ 0.80 and sort by their first OCR line index.
        // OCR reads left-to-right, so line index approximates screen position.
        // Example: "Dual Zoren Prime Blueprint" → key word "zoren" → OCR line 1
        //          "Forma Blueprint"             → key word "forma"  → OCR line 4
        //          "Venato Prime Handle"         → key word "venato" → OCR line 6
        // Sorting by these indices gives the correct left→right overlay order
        // without requiring accurate X positions from OCR bounding rects.
        let mut candidates: Vec<(usize, f32, usize, String)> = Vec::new(); // (line_idx, score, name_len, card)
        for (_, card) in catalog {
            if card.len() < 5 { continue; }
            let s = score_card(card, &all_words, fill_read);
            if s < 0.80 { continue; }

            let norm_dn = normalise(split_count(card).1);
            let key_words: Vec<&str> = norm_dn.split_whitespace()
                .filter(|w| w.len() >= 4 && !GENERIC.contains(w))
                .collect();

            // Find the earliest OCR line that contains one of this item's key words
            let first_line = if key_words.is_empty() {
                500usize // no unique identifier → sort after items with known positions
            } else {
                ocr_lines.iter().enumerate()
                    .find(|(_, (line_text, _, _))| {
                        let lt = normalise(line_text);
                        key_words.iter().any(|&w| lt.contains(w))
                    })
                    .map(|(i, _)| i)
                    .unwrap_or(999) // not found in OCR → last priority
            };

            candidates.push((first_line, s, card.len(), card.clone()));
        }
        // Primary: OCR line order (left → right). Secondary: score. Tertiary: name length.
        candidates.sort_by(|a, b|
            a.0.cmp(&b.0)
                .then(b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
                .then(b.2.cmp(&a.2))
        );

        // Seed base-name dedup from items already found by per-column matching.
        // Also track per-column duplicate counts: an item that appeared in N different
        // columns is legitimately repeated N times (4 players cracking the same relic).
        // We only re-allow it in the fill if it genuinely appeared multiple times.
        let mut seen_bases: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut per_col_counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for card in &items {
            *per_col_counts.entry(card.clone()).or_insert(0) += 1;
            if !card.starts_with("?:") {
                let norm = normalise(split_count(card).1);
                let ws: Vec<&str> = norm.split_whitespace().collect();
                if ws.len() >= 2 { seen_bases.insert(ws[..ws.len()-1].join(" ")); }
            }
        }

        for (_, _, _, card) in candidates {
            if items.len() >= fill_limit { break; }
            let dk = normalise(split_count(&card).1);
            let current_count = items.iter().filter(|c| *c == &card).count();
            let col_count = per_col_counts.get(&card).copied().unwrap_or(0);
            let is_exact_duplicate = current_count > 0;
            let ws: Vec<&str> = dk.split_whitespace().collect();

            if is_exact_duplicate {
                // Only allow adding another copy if per-column matching confirmed
                // the same item in ≥2 columns (genuine multi-player duplicate).
                // Prevents filling missing-column gaps with re-copies of already-found items.
                if col_count < 2 || current_count >= col_count { continue; }
            } else {
                // Sibling dedup: block a DIFFERENT item from the same base name
                // (e.g. "Dual Zoren Prime Handle" blocked if "Dual Zoren Prime Blueprint" found)
                if ws.len() >= 2 {
                    let base = ws[..ws.len()-1].join(" ");
                    if seen_bases.contains(&base) { continue; }
                    seen_bases.insert(base);
                }
            }
            items.push(card);
        }

        // Assign positions using the estimated card count for even spacing.
        // Cards are evenly distributed across the central ~70% of the screen.
        if !items.is_empty() {
            let n = estimated_cards.max(items.len());
            let spacing = 0.70 / (n as f32 + 1.0);
            positions = (0..items.len())
                .map(|i| 0.15 + spacing * (i as f32 + 1.0))
                .collect();
        }
    }

    // ── Diagnostic string ─────────────────────────────────────────────────────
    let col_mode = "clustered (x/y proximity)";
    // is_complete = true means "found all cards expected for this squad size".
    // lib.rs uses this to decide when to stop retrying OCR.
    // Only confirmed catalog matches count toward completion — "?:" unknowns are
    // noise or garbled text and must not trigger an early lock-in.
    let n_confirmed = items.iter().filter(|s| !s.starts_with("?:")).count();
    let is_complete = n_confirmed > 0 && n_confirmed >= estimated_cards;
    let expected_src = if raw_cluster_count > squad_cap {
        "clusters, capped to squad size"
    } else {
        "clusters"
    };
    let bars_str = match &bar_result {
        Some(_) => format!("{} ({}, diagnostic only)", bar_diag,
            if bars_look_valid { "geometrically valid" } else { "geometrically invalid" }),
        None => format!("{} (diagnostic only)", bar_diag),
    };
    let probe_str = match probed_card_count {
        Some(n) => format!("{} cards (outer-slot bar present, diagnostic only)", n),
        None    => "no confident slot (diagnostic only)".into(),
    };
    let ee_hint_str = match hint {
        Some(hint) => hint.describe(),
        None    => "(not available — VoidProjections sequence not seen yet)".into(),
    };
    let debug = format!(
        "├─ Capture  : {}\n\
         ├─ OCR      : {} chars, {} lines\n\
         ├─ Bars     : {}\n\
         ├─ Bar probe: {}\n\
         ├─ Prime/Forma cross-check: {}p + {}f (raw clusters: {})\n\
         ├─ EE hint  : {}\n\
         ├─ Expected : {} cards (from {}){}{}\n\
         ├─ Raw lines:\n{}\n\
         ├─ Match    : {} — {} formed\n\
         {}\n\
         └─ Items    : {:?}",
        capture_info,
        raw_full.len(), ocr_lines.len(),
        bars_str,
        probe_str,
        prime_count, forma_count, raw_cluster_count,
        ee_hint_str,
        estimated_cards, expected_src,
        if is_complete { " ✅ complete" } else { " ⚡ partial" },
        if any_low_confidence { " ⚠ low-confidence card(s) — retrying" } else { "" },
        raw_ocr_log,
        col_mode, columns.len(),
        col_match_log.join("\n"),
        items,
    );

    (is_complete, any_low_confidence, items, positions, debug)
}

#[cfg(test)]
mod corpus_tests {
    use super::*;

    // ==========================================================================
    // Reward extraction corpus
    // ==========================================================================
    //
    // Everything above this line pins one component in isolation. This runs the
    // whole reward pipeline — capture-shaped pixels in, item names out — over
    // labelled screenshots of real reward screens, which is the only way to tell
    // whether a change to bar detection or catalog scoring actually helps.

    /// Images the pipeline currently gets wrong, with the reason. Listed rather
    /// than ignored so the test fails in BOTH directions: a regression adds an
    /// entry, and fixing a bug without deleting its entry is also a failure.
    const KNOWN_MISSES: &[(&str, &str)] = &[];

    /// Loads a full-window screenshot as the live capture hands it to the
    /// pipeline: BGRA for the top 80% of the game window. Bar detection reads
    /// absolute proportions, so a full-height frame would not exercise the real
    /// geometry. Returns the pixels, width, capture height and window height.
    fn reward_capture(path: &std::path::Path) -> (Vec<u8>, u32, u32, u32) {
        let image = match tauri::image::Image::from_path(path) {
            Ok(i) => i,
            Err(e) => panic!("corpus image {} does not decode: {e}", path.display()),
        };
        let (width, full_h) = (image.width(), image.height());
        let mut bgra = image.rgba().to_vec();
        for px in bgra.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        let cap_h = ((full_h as f32 * 0.80) as u32).max(1);
        bgra.truncate((width * cap_h * 4) as usize);
        (bgra, width, cap_h, full_h)
    }

    /// End-to-end reward extraction against the labelled corpus.
    ///
    /// The corpus is not vendored: it is megabytes of real reward screens that
    /// already live in the sibling `wfinfo-ng` checkout, so the test skips when
    /// it is missing unless `FRAMEFORGE_REQUIRE_CORPUS=1`. `WFINFO_TEST_IMAGES`
    /// overrides the location. Expect roughly one OCR pass per image — this is
    /// the slow test.
    #[test]
    fn reward_extraction_matches_the_labelled_corpus() {
        let Some(dir) = crate::test_corpus::find(
            "WFINFO_TEST_IMAGES",
            "wfinfo-ng/test-images",
            "manifest.json",
        ) else {
            return;
        };
        let manifest = std::fs::read_to_string(dir.join("manifest.json"))
            .expect("corpus manifest is readable");
        let manifest: serde_json::Value =
            serde_json::from_str(&manifest).expect("corpus manifest is JSON we generated");
        let images = manifest["images"]
            .as_object()
            .expect("corpus manifest always has an images object");

        // The pipeline names a card by its text, so each name doubles as its
        // key, except the two Forma cards, which share one unique name.
        let catalog = reward_cards(
            include_str!("../../tests/fixtures/relic_rewards.txt")
                .lines()
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(|n| {
                    let unique = if n.ends_with("Forma Blueprint") { "/Lotus/Types/Recipes/Components/FormaBlueprint" } else { n };
                    (unique.to_string(), n.to_string())
                }),
        );

        // The corpus labels a 2× Forma card "Forma Blueprint" while the pipeline
        // reads its "2 X " prefix. Fold the two together instead of recording a
        // miss for an answer that is more precise than the label.
        let fold = |n: &str| n.trim_start_matches("2 X ").to_string();

        let scratch = tempfile::tempdir().expect("system temp dir is writable");
        let mut misses: Vec<(String, String)> = Vec::new();
        let mut bar_misses: Vec<String> = Vec::new();
        for (file, spec) in images {
            let (bgra, width, cap_h, full_h) = reward_capture(&dir.join(file));

            // The squad size is what the live path gets from EE.log; the corpus
            // has no player names to filter out.
            let hint_squad = spec["reward_count"].as_u64().map(|n| n as usize);

            // Every corpus screen shows one card per reward.
            let (bars, bar_diag) = find_rarity_bars(&bgra, width, cap_h);
            let bar_count = bars.map(|(centers, _)| centers.len());
            let probed = probe_card_count(&bgra, width, cap_h);
            if bar_count != hint_squad || probed != hint_squad {
                bar_misses.push(format!(
                    "{file}: {hint_squad:?} cards, probe says {probed:?}, bars: {bar_diag}"
                ));
            }
            let (_, _, items, _, diag) = extract_reward_items_twophase(crate::OcrParams {
                pixels: &bgra, pix_w: width, pix_h: cap_h, game_h: full_h,
                catalog: &catalog, capture_info: file, hint_squad_size: hint_squad.map(crate::log_watcher::SquadHint::handshake), player_names: &[],
                debug_dir: scratch.path(),
            });

            let mut got: Vec<String> = items.iter().map(|n| fold(n)).collect();
            let mut want: Vec<String> = spec["items"]
                .as_array()
                .expect("every corpus entry lists its items")
                .iter()
                .map(|v| fold(v.as_str().expect("item names are strings")))
                .collect();
            // Compare as a multiset: which column a name landed in is a separate
            // concern, and a crossed pair still changes the names themselves.
            got.sort();
            want.sort();
            if got != want {
                misses.push((
                    file.clone(),
                    format!("wanted {want:?}, got {got:?}\n{diag}"),
                ));
            }
        }

        let mut missed: Vec<&str> = misses.iter().map(|(f, _)| f.as_str()).collect();
        let mut known: Vec<&str> = KNOWN_MISSES.iter().map(|(f, _)| *f).collect();
        missed.sort();
        known.sort();
        for (file, detail) in &misses {
            eprintln!("── {file}\n{detail}");
        }
        assert_eq!(
            missed, known,
            "corpus results moved; see the per-image detail above. \
             Known misses and their causes: {KNOWN_MISSES:?}"
        );
        assert!(bar_misses.is_empty(), "rarity bars miscount cards:\n{}", bar_misses.join("\n"));
    }

    /// A two-card 4K reward screen at UI scale 100. Text below the cards and
    /// scenery either side share the bar rows, and the gap between the two
    /// bars is about as narrow as a diamond.
    #[test]
    fn rarity_bars_are_found_at_4k_ui_scale_100() {
        let frame = "20261004T213801Z/frames/585000057.png";
        let Some(dir) =
            crate::test_corpus::find("FRAMEFORGE_CORPUS", "FrameForge-workspace/corpus", frame)
        else {
            return;
        };
        let (bgra, width, cap_h, _) = reward_capture(&dir.join(frame));

        let (bars, diag) = find_rarity_bars(&bgra, width, cap_h);
        let (centers, bar_y) = bars.unwrap_or_else(|| panic!("no bars: {diag}"));
        // Card centres measured on the frame.
        assert_eq!(centers.len(), 2, "{diag}");
        assert_eq!(probe_card_count(&bgra, width, cap_h), Some(2));
        for (got, want) in centers.iter().zip([0.435, 0.56]) {
            assert!((got - want).abs() < 0.02, "{diag}");
        }
        // The bar's coloured band is rows 951 to 960 of the 1728-row capture. The
        // card frame's bottom edge at 0.533 is a bright line of its own and
        // must not be taken for the bar.
        assert!((bar_y - 0.553).abs() < 0.005, "{diag}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ocr_words(words: &[&str]) -> std::collections::HashSet<String> {
        words.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn generic_words_alone_pass_the_threshold_but_tie_across_names() {
        let words = ocr_words(&["prime", "blueprint"]);
        let saryn = score_item("Saryn Prime Blueprint", &words);
        let rhino = score_item("Rhino Prime Blueprint", &words);
        assert!((saryn - 0.927).abs() < 0.001, "{saryn}");
        assert_eq!(saryn, rhino);
    }

    #[test]
    fn a_garbled_third_word_drops_generic_words_below_the_threshold() {
        let words = ocr_words(&["prime", "blueprint", "xqzvk"]);
        let s = score_item("Saryn Prime Blueprint", &words);
        assert!((s - 0.627).abs() < 0.001, "{s}");
    }

    #[test]
    fn one_specific_word_and_one_generic_word_score_like_two_generic_words() {
        let words = ocr_words(&["saryn", "blueprint"]);
        let s = score_item("Saryn Prime Blueprint", &words);
        assert!((s - 0.927).abs() < 0.001, "{s}");
    }

    #[test]
    fn an_empty_read_saves_the_frame_to_the_debug_dir() {
        let dir = tempfile::tempdir().expect("system temp dir is writable");
        let (w, h) = (64, 32);
        let black = vec![0u8; (w * h * 4) as usize];
        let (_, _, items, _, diag) = extract_reward_items_twophase(crate::OcrParams {
            pixels: &black, pix_w: w, pix_h: h, game_h: h,
            catalog: &[], capture_info: "test", hint_squad_size: None, player_names: &[],
            debug_dir: dir.path(),
        });
        let bmp = dir.path().join("frameforge_capture_debug.bmp");
        assert!(items.is_empty());
        assert!(bmp.is_file(), "no bitmap in {}", dir.path().display());
        assert!(diag.contains(&format!("Saved: {}", bmp.display())), "{diag}");
    }

    #[test]
    fn each_forma_card_resolves_to_its_own_entry() {
        let forma = "/Lotus/Types/Recipes/Components/FormaBlueprint";
        let catalog = reward_cards([
            (forma, "Forma Blueprint"), (forma, "2X Forma Blueprint"),
            ("/Lotus/LexBarrel", "Lex Prime Barrel"), ("/Lotus/LavosBp", "Lavos Prime Blueprint"),
        ].map(|(u, n)| (u.to_string(), n.to_string())));
        for (read, want) in [
            ("Forma Blueprint", "Forma Blueprint"),
            ("2 X Forma Blueprint", "2 X Forma Blueprint"),
            ("17 Crafted 2 X Forma Blueprint", "2 X Forma Blueprint"),
        ] {
            let ocr_lines = vec![(read.to_string(), 0.50, 0.52)];
            let (_, _, items, _, diag) = match_reward_items(MatchParams {
                pixels: &[], pix_w: 0, pix_h: 0, raw_full: read, ocr_lines: &ocr_lines,
                catalog: &catalog, capture_info: "replay", hint_squad_size: Some(crate::log_watcher::SquadHint::handshake(1)), player_names: &[],
            });
            assert_eq!(items, vec![want.to_string()], "read {read:?}\n{diag}");
        }
    }

    #[test]
    fn a_black_frame_is_reported_dark_without_being_read() {
        let dir = tempfile::tempdir().expect("system temp dir is writable");
        let (w, h) = (64, 32);
        let read = |grey: u8| {
            let frame = vec![grey; (w * h * 4) as usize];
            let before = TESSERACT_RUNS.with(|n| n.get());
            let (_, _, _, _, diag) = extract_reward_items_twophase(crate::OcrParams {
                pixels: &frame, pix_w: w, pix_h: h, game_h: h,
                catalog: &[], capture_info: "test", hint_squad_size: None, player_names: &[],
                debug_dir: dir.path(),
            });
            (TESSERACT_RUNS.with(|n| n.get()) - before, diag)
        };

        let (runs, diag) = read(0);
        assert_eq!(runs, 0, "{diag}");
        assert!(diag.contains("dark-frame"), "{diag}");

        // Reward screens average 30–40, so a frame this dim may still hold text.
        let (runs, diag) = read(20);
        assert!(runs > 0, "{diag}");
    }

    #[test]
    fn a_sparse_read_does_not_see_every_word_of_either_part() {
        let sparse = ocr_words(&["wisp", "prime"]);
        assert!(!every_word_seen("Wisp Prime Neuroptics", &sparse));
        assert!(!every_word_seen("Wisp Prime Chassis", &sparse));

        let full = ocr_words(&["wisp", "prime", "neuroptics"]);
        assert!(every_word_seen("Wisp Prime Neuroptics", &full));
        assert!(!every_word_seen("Wisp Prime Chassis", &full));

        assert!(every_word_seen("Silva & Aegis Prime Guard", &ocr_words(&["silva", "aegis", "prime", "guard"])));
    }

    #[test]
    fn four_character_words_must_be_read_exactly() {
        for (catalog_word, on_screen) in [
            ("limb", "limbo"),
            ("gara", "galatine"),
            ("khra", "khora"),
            ("star", "stars"),
        ] {
            assert!(
                !word_found_in_set(catalog_word, &ocr_words(&[on_screen])),
                "{catalog_word:?} must not match {on_screen:?}"
            );
        }
    }

    #[test]
    fn longer_words_keep_their_edit_tolerance() {
        assert!(word_found_in_set("blueprint", &ocr_words(&["bluepnnt"])));
        assert!(word_found_in_set("tenora", &ocr_words(&["tenova"])));
        assert!(word_found_in_set("limb", &ocr_words(&["lim"])));
    }

    #[test]
    fn bar_centers_must_be_evenly_spaced() {
        assert!(!bar_centers_are_valid(&[0.204, 0.316, 0.655]));
        assert!(bar_centers_are_valid(&[0.27, 0.50, 0.73]));
        assert!(bar_centers_are_valid(&[0.24, 0.41, 0.59, 0.76]));
    }

    /// Hovering a reward card makes the game render its description tooltip
    /// ("A prime weapon-crafting component.") and repeat the card title in caps.
    /// Those lines add stray "Prime" tokens that push the card-count estimate to
    /// four on a three-card screen, and the full-frame fill then fabricates a
    /// catalog item — a reward that was never on screen — to reach that count.
    ///
    /// The OCR lines below are the exact ones the live pipeline read from a
    /// three-player run whose overlay showed a phantom "Trinity Prime Chassis
    /// Blueprint" alongside the three real rewards.
    #[test]
    fn a_hovered_card_tooltip_does_not_fabricate_a_fourth_reward() {
        let lines: &[(&str, f32, f32)] = &[
            ("0", 0.05, 0.01),
            ("99%", 0.09, 0.01),
            ("C", 0.11, 0.01),
            ("15%", 0.15, 0.01),
            ("53\"", 0.16, 0.01),
            ("——— = VOID FISSURE/REWARDS", 0.19, 0.08),
            ("3", 0.50, 0.19),
            ("& Crafted", 0.59, 0.28),
            ("® Owned", 0.34, 0.28),
            ("® Owned", 0.46, 0.28),
            ("Lavos Prime Chassis", 0.50, 0.49),
            ("Lex Prime Barrel", 0.37, 0.52),
            ("Blueprint", 0.50, 0.52),
            ("2 X Forma Blueprint", 0.61, 0.52),
            ("LEX PRIME BARREL", 0.32, 0.57),
            ("teOwl12 5a", 0.52, 0.59),
            ("Falcon1719+", 0.62, 0.59),
            ("N", 0.47, 0.64),
            ("©@ 1 Owned", 0.30, 0.63),
            ("A prime weapon-crafting component.", 0.34, 0.70),
            ("Can be exchanged for", 0.33, 0.76),
            ("15 Ducats", 0.43, 0.76),
            ("Steel Path Bonus", 0.53, 0.77),
            ("+1 Steel Essence", 0.53, 0.80),
            ("Endless Bonus Affinity Booster | 1 Relic Opened", 0.51, 0.89),
        ];
        let ocr_lines: Vec<(String, f32, f32)> =
            lines.iter().map(|(t, x, y)| (t.to_string(), *x, *y)).collect();
        // prime_count scans the whole-frame text, so raw_full must carry every token.
        let raw_full = lines.iter().map(|(t, _, _)| *t).collect::<Vec<_>>().join(" ");

        // The three real rewards, plus the sibling and look-alike families that
        // share their component words — enough for the full-frame fill to prefer a
        // fabricated fourth (as the live catalog did).
        let catalog = reward_cards([
            "Lex Prime Barrel", "Lex Prime Blueprint", "Lex Prime Receiver",
            "Lavos Prime Blueprint", "Lavos Prime Chassis Blueprint",
            "Lavos Prime Neuroptics Blueprint", "Lavos Prime Systems Blueprint",
            "Forma Blueprint", "2X Forma Blueprint",
            "Trinity Prime Blueprint", "Trinity Prime Chassis Blueprint",
            "Trinity Prime Neuroptics Blueprint", "Trinity Prime Systems Blueprint",
            "Atlas Prime Chassis Blueprint", "Acceltra Prime Barrel",
            "Afuris Prime Barrel", "Boltor Prime Barrel",
        ]
        .map(|n| (n.to_string(), n.to_string())));

        let player_names: Vec<String> = [
            "Vireo_", "q-lox", "grimlo1994", "Duo-vertex",
            "yubblenix", "TheVortexKnave1", "Falcon1719", "PrivateOwl12",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();

        // A small black frame yields no rarity bars, so matching takes the same
        // hardcoded-column path the live capture used after its (bunched) bars
        // were rejected. The phantom is produced by the text fill, not the bars.
        let pixels = vec![0u8; 8 * 8 * 4];

        let (_complete, _skip, items, _positions, diag) = match_reward_items(MatchParams {
            pixels: &pixels, pix_w: 8, pix_h: 8, raw_full: &raw_full, ocr_lines: &ocr_lines,
            catalog: &catalog, capture_info: "replay", hint_squad_size: None, player_names: &player_names,
        });

        let mut got = items.clone();
        got.sort();
        assert_eq!(
            got,
            vec![
                "2 X Forma Blueprint".to_string(),
                "Lavos Prime Chassis Blueprint".to_string(),
                "Lex Prime Barrel".to_string(),
            ],
            "expected exactly the three real rewards, no fabricated fourth\n{diag}"
        );
    }

    /// Real OCR capture from a friend's play session ("Voltar test 3", attempt #6)
    /// where the old force-bucketed-into-N-slots matcher merged "assis"/"Blueprint"
    /// (a garbled "Chassis Blueprint") into the same bucket as "Acceltra Prime
    /// Blueprint" and silently dropped the chassis card entirely. The emergent
    /// clustering redesign must keep them as separate cards.
    #[test]
    fn a_squad_mates_blueprint_does_not_swallow_a_neighboring_chassis_card() {
        let lines: &[(&str, f32, f32)] = &[
            ("@ Owned", 0.27, 0.28),
            ("Braton Prime Barrel", 0.31, 0.52),
            ("Volatarian", 0.30, 0.59),
            ("B,\" 140 Crafted", 0.41, 0.28),
            ("Forma Blueprint", 0.43, 0.52),
            ("Obituator::", 0.44, 0.59),
            ("@ 3 Owned", 0.53, 0.28),
            ("FPS 118166 T168 'CPU 92« 4.12/t4.23GH21GPU 65 4.9/7.868 1 RAM 27.5/31.968", 0.82, 0.01),
            ("Crafted", 0.67, 0.28),
            ("Acceltra Prime Blueprint", 0.69, 0.52),
            ("TransCatGir1551 e", 0.70, 0.59),
            ("assis", 0.60, 0.49),
            ("Blueprint", 0.56, 0.52),
            ("Azuline501 e:", 0.57, 0.59),
            ("Steel Path Bonus", 0.53, 0.77),
            ("+1 Steel Essence", 0.53, 0.80),
            ("Endless Bonus Resource Drop Chance Booster | 4 Relics Opened", 0.51, 0.89),
        ];
        let ocr_lines: Vec<(String, f32, f32)> =
            lines.iter().map(|(t, x, y)| (t.to_string(), *x, *y)).collect();
        let raw_full = lines.iter().map(|(t, _, _)| *t).collect::<Vec<_>>().join(" ");

        let catalog: Vec<(String, String)> = [
            "Braton Prime Barrel", "Braton Prime Blueprint",
            "Forma Blueprint", "2X Forma Blueprint",
            "Atlas Prime Chassis Blueprint", "Ember Prime Chassis Blueprint",
            "Frost Prime Chassis Blueprint", "Acceltra Prime Blueprint",
            "Afuris Prime Barrel", "Landslide Fists Prime Blueprint",
            "Titan Extractor Prime Blueprint",
        ]
        .iter()
        .map(|n| (n.to_string(), n.to_string()))
        .collect();

        let player_names: Vec<String> = [
            "ConicalAtol1", "Volatarian", "Klaxsh", "CallMeLszy", "lv255",
            "ChuckTesta000", "Obituator", "Azuline501", "TransCatGirl551",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();

        let pixels = vec![0u8; 8 * 8 * 4];

        let (_complete, _skip, items, _positions, diag) = match_reward_items(MatchParams {
            pixels: &pixels, pix_w: 8, pix_h: 8, raw_full: &raw_full, ocr_lines: &ocr_lines,
            catalog: &catalog, capture_info: "replay", hint_squad_size: Some(crate::log_watcher::SquadHint::handshake(4)), player_names: &player_names,
        });

        let mut got = items.clone();
        got.sort();
        // "assis Blueprint" ties 0.94 three ways (Atlas/Ember/Frost Prime Chassis
        // Blueprint all score equally and none is a full word match — the
        // warframe name itself never appears in OCR) with no icon data in this
        // synthetic test to break the tie, so the matcher correctly refuses to
        // guess rather than confidently showing a possibly-wrong identity (see
        // Pattern C). What matters for this test is that the chassis card stays
        // its own card instead of being swallowed into the neighboring Acceltra
        // column — accept either a specific chassis guess or the low-confidence
        // placeholder.
        let chassis_card = got.iter().find(|n| n.contains("ssis") || n.contains("Chassis"));
        assert!(
            chassis_card.is_some(),
            "chassis card must not be swallowed by the neighboring Acceltra card\n{diag}"
        );
        let mut rest: Vec<String> = got.iter().filter(|n| *n != chassis_card.unwrap()).cloned().collect();
        rest.sort();
        assert_eq!(
            rest,
            vec![
                "Acceltra Prime Blueprint".to_string(),
                "Braton Prime Barrel".to_string(),
                "Forma Blueprint".to_string(),
            ],
            "expected the other 3 real rewards unaffected\n{diag}"
        );
    }
}
