//! OCR over captured frames: Tesseract with bundled tessdata.

use super::{crop_bgra, preprocess_for_ocr};
use crate::capture::capture_warframe_pixels;

/// Which page-segmentation mode a rectangle wants from Tesseract.
///
/// The hint is derived from the rectangle rather than passed in, so the shared
/// OCR entry signature stays as upstream defines it. Full width means the
/// caller handed us a whole game frame — the only case that wants sparse mode.
/// Every cropped region is a panel.
///
/// shortcut: heuristic stands in for an explicit parameter. It holds while
/// "full width" and "whole frame" mean the same thing. A future caller that
/// crops vertically but keeps the full width would read as `Scattered` and get
/// nothing back; if that case appears, thread the layout through a Linux-only
/// entry point rather than widening upstream's signature.
fn layout_for(x_start: f32, x_end: f32) -> OcrLayout {
    if x_end - x_start >= 0.99 {
        OcrLayout::Scattered
    } else {
        OcrLayout::Block
    }
}

/// OCR a rectangle from a pre-captured frame, after greyscale plus a mild
/// contrast stretch. No upscaling: it distorts numerals.
pub fn ocr_pixels_rect(
    pixels: &[u8], full_w: u32, full_h: u32,
    x_start: f32, x_end: f32, y_start: f32, y_end: f32,
) -> Result<String, String> {
    let (cropped, rect_w, rect_h) =
        crop_bgra(pixels, full_w, full_h, x_start, x_end, y_start, y_end)
            .ok_or_else(|| "Region too small".to_string())?;
    let (enhanced, ew, eh) = preprocess_for_ocr(&cropped, rect_w, rect_h);
    run_ocr(&enhanced, ew, eh, layout_for(x_start, x_end)).map(|(text, _)| text)
}

/// As `ocr_pixels_rect`, but on the untouched colour pixels.
pub fn ocr_pixels_rect_raw(
    pixels: &[u8], full_w: u32, full_h: u32,
    x_start: f32, x_end: f32, y_start: f32, y_end: f32,
) -> Result<String, String> {
    let (cropped, rect_w, rect_h) =
        crop_bgra(pixels, full_w, full_h, x_start, x_end, y_start, y_end)
            .ok_or_else(|| "Region too small".to_string())?;
    run_ocr(&cropped, rect_w, rect_h, layout_for(x_start, x_end)).map(|(text, _)| text)
}

/// Detect the void fissure era from the relic selection screen.
/// The era label ("LITH ERA", "MESO ERA", etc.) is displayed in the top-left quarter
/// of the screen. Returns the era key ("LITH", "MESO", "NEO", "AXI", "ALL") or None.
pub fn detect_fissure_era() -> Option<String> {
    let (pixels, w, h) = capture_warframe_pixels().ok()?;
    let text = ocr_pixels_rect(&pixels, w, h, 0.0, 0.5, 0.0, 0.25).ok()?;
    let upper = text.to_uppercase();
    // Prefer the full "LITH ERA" pattern for specificity
    for era in &["LITH", "MESO", "NEO", "AXI"] {
        if upper.contains(&format!("{} ERA", era)) {
            return Some(era.to_string());
        }
    }
    if upper.contains("ALL ERA") || upper.contains("ALL ERAS") {
        return Some("ALL".to_string());
    }
    // Fallback: bare era word (OCR might drop "ERA")
    for era in &["LITH", "MESO", "NEO", "AXI"] {
        if upper.contains(era) {
            return Some(era.to_string());
        }
    }
    if upper.contains("ALL") {
        return Some("ALL".to_string());
    }
    None
}

// ─── OCR line assembly (Linux/Tesseract) ─────────────────────────────────────
//
// Tesseract reports geometry per word in TSV. Assembling words into lines here
// yields the same (line text, position) shape the reward extractor expects.

/// One recognised word, with its horizontal extent and vertical centre already
/// expressed as fractions of the source image. Tesseract reports pixel
/// bounding boxes; normalising at the engine boundary lets the card-column
/// logic downstream stay resolution-agnostic.
pub struct OcrWord {
    pub text: String,
    pub x_left: f32,
    pub x_right: f32,
    pub cy: f32,
}

/// How much page structure the OCR engine should assume.
///
/// Tesseract picks up nothing at all on the wrong setting — a cropped riven card reads
/// perfectly as one block and returns empty as scattered text, and a full reward
/// frame does the opposite.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OcrLayout {
    /// Text scattered anywhere in a full game frame.
    Scattered,
    /// A single block of text filling a cropped region.
    Block,
}

/// Inter-card gap: reward cards are separated by ~10–12% of image width.
/// Word gaps within a single item name are ≤ 3%. Splitting at 7% cleanly
/// divides "Daikyu Prime Upper Limb Nautilus Prime Systems" (which Tesseract
/// merges into one line when the two names share a baseline Y) into the
/// two separate card entries the column-assignment logic expects.
const WORD_GAP: f32 = 0.07;

/// Turn engine lines into the `(full_text, positions)` pair the reward pipeline
/// consumes, splitting any line whose internal word gap exceeds `WORD_GAP`.
///
/// Each returned entry is `(text, x_centre, y_centre)`, averaged over the words
/// that make up that sub-line.
/// Full recognised text plus `(text, centre x, centre y)` per line segment.
pub type OcrResult = (String, Vec<(String, f32, f32)>);

fn assemble_ocr_lines(engine_lines: &[Vec<OcrWord>]) -> OcrResult {
    let mut full = String::new();
    let mut lines_out: Vec<(String, f32, f32)> = Vec::new();

    for words in engine_lines {
        // Walk words left-to-right; flush a sub-line whenever the horizontal
        // gap to the next word exceeds WORD_GAP.
        let mut seg_texts: Vec<&str> = Vec::new();
        let mut seg_sx = 0.0f32;
        let mut seg_sy = 0.0f32;
        let mut seg_n = 0u32;
        let mut prev_right = -1.0f32;
        for w in words {
            if prev_right >= 0.0 && (w.x_left - prev_right) > WORD_GAP && !seg_texts.is_empty() {
                let sub = seg_texts.join(" ");
                full.push_str(&sub);
                full.push('\n');
                lines_out.push((sub, seg_sx / seg_n as f32, seg_sy / seg_n as f32));
                seg_texts.clear();
                seg_sx = 0.0;
                seg_sy = 0.0;
                seg_n = 0;
            }
            seg_texts.push(&w.text);
            seg_sx += (w.x_left + w.x_right) / 2.0;
            seg_sy += w.cy;
            seg_n += 1;
            prev_right = w.x_right;
        }
        if !seg_texts.is_empty() {
            let sub = seg_texts.join(" ");
            full.push_str(&sub);
            full.push('\n');
            lines_out.push((sub, seg_sx / seg_n as f32, seg_sy / seg_n as f32));
        }
    }

    (full, lines_out)
}


/// Tesseract OCR entry point for a full frame. Contract: a BGRA buffer in,
/// `(full_text, per-line (text, x_centre, y_centre))` out.
///
/// Two reductions to one byte per pixel are available and the better one is
/// chosen by result, not by guesswork: the UI-colour mask is tried first and
/// plain luminance is used when it comes back empty. See `ui_text_mask`.
///
/// Word boxes come from Tesseract's TSV output, the only one of its report
/// formats that carries both per-word geometry and the block/paragraph/line
/// grouping the gap-splitting logic needs.
#[tracing::instrument(level = "debug", skip_all)]
pub fn run_ocr(
    pixels_bgra: &[u8],
    img_w: u32,
    img_h: u32,
    layout: OcrLayout,
) -> Result<OcrResult, String> {
    let expected = (img_w as usize) * (img_h as usize);
    if pixels_bgra.len() < expected * 4 {
        return Err(format!(
            "OCR buffer is {} bytes, short of the {img_w}×{img_h} BGRA claimed",
            pixels_bgra.len()
        ));
    }

    // The mask is right for interface text and blind to everything else — riven
    // card stats are drawn in an item colour no theme table can list, and callers
    // that pre-convert to greyscale (`ocr_pixels_rect`) have no colour left to
    // match. Rather than guess which case a buffer is from, read it masked and
    // keep that only if it produced text.
    if let Some(mask) = ui_text_mask(&pixels_bgra[..expected * 4]) {
        let masked = recognize_samples(&mask, img_w, img_h, layout)?;
        if reads_as_words(&masked.0) {
            return Ok(masked);
        }
    }

    let luminance: Vec<u8> = pixels_bgra[..expected * 4]
        .as_chunks::<4>().0.iter()
        .map(|px| {
            ((px[2] as u32 * 299 + px[1] as u32 * 587 + px[0] as u32 * 114) / 1000).min(255) as u8
        })
        .collect();
    recognize_samples(&luminance, img_w, img_h, layout)
}

/// Whether OCR output looks like it read text rather than shapes.
///
/// A mask that isolated nothing still leaves stray marks — panel borders, an icon
/// edge — and Tesseract reports those as one- and two-character fragments. Real
/// interface text always yields at least one run of three or more letters or
/// digits, which is also the shortest token the catalog matcher will consider.
fn reads_as_words(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|token| token.len() >= 3)
}

/// Directory holding the language model shipped with the app, when there is one.
///
/// Empty for a `cargo run` build, which falls back to whatever model the system
/// has installed. Every bundle carries its own copy, so this is only unset when
/// the app is run straight out of the build directory.
static BUNDLED_TESSDATA: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Point Tesseract at the app's own copy of the language model.
///
/// Without this, OCR fails to initialise on any host that has not installed
/// Tesseract's English data separately, which no Linux bundle can guarantee.
/// Called once at startup with the bundle's resource directory; a
/// directory without the model in it is ignored, so a build that skipped the
/// fetch still runs against the system copy rather than failing outright.
pub fn use_bundled_tessdata(resource_dir: &std::path::Path) {
    let dir = resource_dir.join("tessdata");
    if dir.join("eng.traineddata").is_file() {
        if let Some(dir) = dir.to_str() {
            let _ = BUNDLED_TESSDATA.set(dir.to_string());
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Counts Tesseract runs per thread, so a test running in parallel with others can
    /// tell whether its own frame was read.
    pub static TESSERACT_RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Run Tesseract over one 8-bit sample per pixel.
#[tracing::instrument(level = "debug", skip_all)]
fn recognize_samples(
    samples: &[u8],
    img_w: u32,
    img_h: u32,
    layout: OcrLayout,
) -> Result<OcrResult, String> {
    use tesseract::{PageSegMode, Tesseract};

    #[cfg(test)]
    TESSERACT_RUNS.with(|n| n.set(n.get() + 1));

    let mut engine = Tesseract::new(BUNDLED_TESSDATA.get().map(String::as_str), Some("eng"))
        .map_err(|e| format!("Cannot initialise Tesseract (is eng.traineddata installed?): {e}"))?;

    engine.set_page_seg_mode(match layout {
        OcrLayout::Scattered => PageSegMode::PsmSparseText,
        OcrLayout::Block => PageSegMode::PsmSingleBlock,
    });

    let mut engine = engine
        .set_frame(samples, img_w as i32, img_h as i32, 1, img_w as i32)
        .map_err(|e| format!("Tesseract rejected the captured frame: {e}"))?
        // Without a source resolution Tesseract estimates one on every call and
        // prints the estimate to stderr.
        .set_source_resolution(300)
        .recognize()
        .map_err(|e| format!("Tesseract recognition failed: {e}"))?;
    let tsv = engine
        .get_tsv_text(0)
        .map_err(|e| format!("Cannot read Tesseract TSV output: {e}"))?;

    Ok(assemble_ocr_lines(&parse_tesseract_tsv(&tsv, img_w, img_h)))
}

/// Warframe's UI text colours: the `primary` and `secondary` of every built-in
/// interface theme, as RGB. Mirrors WFInfo's ThemeCatalog.cs.
///
/// The game draws interface text in exactly one of these colours, unblended, so
/// an equality test against the whole set isolates text without having to know
/// which theme the player has selected.
const UI_TEXT_COLOURS: &[(u8, u8, u8)] = &[
    (190, 169, 102), (245, 227, 173), // Vitruvian
    (153, 31, 35),   (255, 61, 51),   // Stalker
    (238, 193, 105), (236, 211, 162), // Baruuk
    (35, 201, 245),  (111, 229, 253), // Corpus
    (57, 105, 192),  (255, 115, 230), // Fortuna
    (255, 189, 102), (255, 224, 153), // Grineer
    (36, 184, 242),  (255, 241, 191), // Lotus
    (140, 38, 92),   (245, 73, 93),   // Nidus
    (20, 41, 29),    (178, 125, 5),   // Orokin
    (9, 78, 106),    (6, 106, 74),    // Tenno
    (102, 176, 255), (255, 255, 0),   // High Contrast
    (255, 255, 255), (232, 213, 93),  // Legacy
    (158, 159, 167), (232, 227, 227), // Equinox
    (140, 119, 147), (200, 169, 237), // Dark Lotus
    (253, 132, 2),   (255, 53, 0),    // Zephyr
    (200, 100, 200), (255, 215, 0),   // Conquera
    (25, 35, 60),    (255, 255, 255), // Deadlock
    (160, 40, 40),   (255, 200, 100), // Lunar Renewal
    (105, 185, 140), (100, 255, 100), // Pom 2
    (224, 80, 80),   (240, 144, 144), // Drippy
];

/// Isolate interface text: pixels that exactly match a theme text colour become
/// black, everything else white. `None` when no pixel matched, so the caller can
/// skip an OCR pass it knows will come back blank.
///
/// Tesseract is a document OCR engine — handed a raw game frame it tries to read
/// the artwork too, and on a 4K reward screen that buries four item names in
/// ~200 lines of noise. Deleting everything that is not interface text is the
/// difference between mostly-garbage and near-perfect names on real captures.
fn ui_text_mask(pixels_bgra: &[u8]) -> Option<Vec<u8>> {
    let mut matched = false;
    let mask: Vec<u8> = pixels_bgra
        .as_chunks::<4>().0.iter()
        .map(|px| {
            let is_ui_text = UI_TEXT_COLOURS
                .iter()
                .any(|&(r, g, b)| px[2] == r && px[1] == g && px[0] == b);
            matched |= is_ui_text;
            if is_ui_text { 0 } else { 255 }
        })
        .collect();
    matched.then_some(mask)
}

/// Group Tesseract's TSV rows into per-line word lists.
///
/// Columns are `level page block paragraph line word left top width height conf
/// text`; level 5 is a word and every coarser level repeats the same geometry
/// with `conf` = -1, so filtering on level keeps each word exactly once.
///
/// Lines are emitted in top-to-bottom, left-to-right order and their words in
/// left-to-right order; the full-frame fallback in
/// `extract_reward_items_twophase` uses line index as a stand-in for screen
/// position — sparse-text mode makes no ordering promise, so the order is
/// imposed here instead.
/// `(top, left, word)` in pixels, so sorting orders words within a line.
type PlacedWord = (i32, i32, OcrWord);

fn parse_tesseract_tsv(tsv: &str, img_w: u32, img_h: u32) -> Vec<Vec<OcrWord>> {
    // Zero dimensions would make every fraction a division by zero; the callers
    // reject sub-4-pixel rects, so this only guards against a degenerate BMP.
    if img_w == 0 || img_h == 0 {
        return Vec::new();
    }

    // Keyed by (block, paragraph, line) so words from two different text regions
    // that happen to share a baseline stay in separate lines.
    let mut lines: std::collections::BTreeMap<(i32, i32, i32), Vec<PlacedWord>> =
        std::collections::BTreeMap::new();

    for row in tsv.lines() {
        let fields: Vec<&str> = row.split('\t').collect();
        if fields.len() < 12 || fields[0] != "5" {
            continue;
        }
        let num = |i: usize| fields[i].parse::<i32>().ok();
        let (Some(block), Some(par), Some(line)) = (num(2), num(3), num(4)) else {
            continue;
        };
        let (Some(left), Some(top), Some(width), Some(height)) =
            (num(6), num(7), num(8), num(9))
        else {
            continue;
        };
        // Tesseract emits empty words for regions it segmented but could not
        // read; they carry no text for matching and would only widen word gaps.
        let text = fields[11].trim();
        if text.is_empty() {
            continue;
        }
        lines.entry((block, par, line)).or_default().push((
            top,
            left,
            OcrWord {
                text: text.to_owned(),
                x_left: left as f32 / img_w as f32,
                x_right: (left + width) as f32 / img_w as f32,
                cy: (top as f32 + height as f32 / 2.0) / img_h as f32,
            },
        ));
    }

    let mut ordered: Vec<(i32, i32, Vec<OcrWord>)> = lines
        .into_values()
        .filter_map(|mut words| {
            words.sort_by_key(|(_, left, _)| *left);
            let top = words.iter().map(|(top, _, _)| *top).min()?;
            let left = words.first().map(|(_, left, _)| *left)?;
            Some((top, left, words.into_iter().map(|(_, _, w)| w).collect()))
        })
        .collect();
    ordered.sort_by_key(|(top, left, _)| (*top, *left));
    ordered.into_iter().map(|(_, _, words)| words).collect()
}

#[cfg(test)]
mod tesseract_tests {
    use super::*;

    /// Two reward cards whose names share a baseline land in one Tesseract line.
    /// The pipeline downstream assigns text to cards by X position, so the
    /// gap-splitting in `assemble_ocr_lines` is what keeps the two names from
    /// being scored as a single item — and the TSV parser is what gives it the
    /// geometry to split on.
    #[test]
    fn tsv_words_split_into_one_sub_line_per_card() {
        // level page block par line word left top width height conf text
        // 1000 px wide: "Daikyu Prime" sits at x 100–300, "Nautilus Prime" at
        // 700–950 — a 40% gap, far beyond the 7% inter-card threshold.
        let tsv = "\
1\t1\t0\t0\t0\t0\t0\t0\t1000\t500\t-1\t\n\
5\t1\t1\t1\t1\t1\t100\t200\t80\t20\t92\tDaikyu\n\
5\t1\t1\t1\t1\t2\t200\t200\t100\t20\t90\tPrime\n\
5\t1\t1\t1\t1\t3\t700\t200\t110\t20\t88\tNautilus\n\
5\t1\t1\t1\t1\t4\t830\t200\t120\t20\t91\tPrime\n";

        let lines = parse_tesseract_tsv(tsv, 1000, 500);
        assert_eq!(lines.len(), 1, "all four words share one TSV line");

        let (full, positions) = assemble_ocr_lines(&lines);
        assert_eq!(full, "Daikyu Prime\nNautilus Prime\n");
        assert_eq!(positions.len(), 2);
        assert_eq!(positions[0].0, "Daikyu Prime");
        assert_eq!(positions[1].0, "Nautilus Prime");
        // Left card centres in the left half, right card in the right half.
        assert!(positions[0].1 < 0.4, "left centre was {}", positions[0].1);
        assert!(positions[1].1 > 0.6, "right centre was {}", positions[1].1);
        // Both baselines are at y 200–220 of 500 → ~0.42.
        assert!((positions[0].2 - 0.42).abs() < 0.01);
    }

    #[test]
    fn the_ui_colour_mask_covers_the_newer_themes() {
        // Conquera primary (200,100,200), Pom 2 secondary (100,255,100); BGRA.
        let pixels = [200u8, 100, 200, 255, 100, 255, 100, 255];
        assert_eq!(ui_text_mask(&pixels), Some(vec![0, 0]));
    }

    /// The mask is what makes Tesseract usable on a game frame, and the word
    /// check is what stops a mask that isolated nothing from being trusted over
    /// the greyscale fallback. Both directions matter, so both are pinned here.
    #[test]
    fn the_ui_colour_mask_keeps_interface_text_and_drops_artwork() {
        // Two pixels of Zephyr-theme text, one of artwork that is merely close to
        // it, and one unrelated. BGRA order, so the tuples read blue-first.
        let pixels: Vec<u8> = [
            [2u8, 132, 253, 255],  // Zephyr primary  (253,132,2) → text
            [0, 53, 255, 255],     // Zephyr secondary (255,53,0) → text
            [3, 133, 252, 255],    // one off in every channel → artwork
            [40, 30, 20, 255],     // dark background → artwork
        ]
        .concat();
        assert_eq!(ui_text_mask(&pixels), Some(vec![0, 0, 255, 255]));

        // Nothing to isolate: the caller must not waste an OCR pass on a blank.
        assert_eq!(ui_text_mask(&[40, 30, 20, 255, 41, 31, 21, 255]), None);

        // Stray marks from a mask that caught only a panel border read as
        // one- and two-character fragments; real interface text does not.
        assert!(!reads_as_words("| - \n{ ,\n1,"));
        assert!(reads_as_words("| Gauss Prime Chassis"));
        assert!(reads_as_words("MR11"));
    }
}
