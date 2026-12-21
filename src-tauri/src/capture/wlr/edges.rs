//! Ported from WFHelper's `services/gameWindowLocate.ts` (MIT, see THIRD_PARTY_NOTICES.md).

use std::cmp::Ordering;
use std::ops::Range;

pub(super) struct Search {
    pub width: u32,
    pub height: u32,
    pub same_size: Option<SameSize>,
    /// The compositor says the game has focus, so the one window with a focus ring is it.
    pub game_focused: bool,
    /// Inclusive `min_x, max_x, min_y, max_y` for the window's top-left corner.
    pub area: Option<[u32; 4]>,
}

/// Windows of the game's size in view order (column, then tile), the game
/// included: the column of each, and the game's place in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SameSize {
    pub columns: Vec<i64>,
    pub index: usize,
}

// The grid is sized so a 1080p frame is sampled every third pixel; the search
// then runs on at most about 640x400 samples whatever the monitor.
const SEARCH_MAX_WIDTH: i64 = 640;
const SEARCH_MAX_HEIGHT: i64 = 400;
// Smallest channel step between neighbours that counts as an edge.
const EDGE_STEP: u8 = 20;
const MIN_SCORE: f64 = 0.6;
const MIN_MARGIN: f64 = 0.15;
const MIN_SEARCH_SAMPLES: i64 = 8;
// niri draws its focus ring (4 px, #7fc8ff by default) in the gap of the focused
// window only; a gap measured in the niri VM reads (53,53,53), the ring (102,161,205).
const RING_MAX_OFFSET: i64 = 6;
const RING_SATURATION: u8 = 40;
const RING_SHARE: f64 = 0.8;
const PLAIN_SHARE: f64 = 0.2;

struct Frame<'a> {
    bgra: &'a [u8],
    width: i64,
    height: i64,
}

impl Frame<'_> {
    fn pixel(&self, x: i64, y: i64) -> &[u8] {
        let at = (y * self.width + x) as usize * 4;
        &self.bgra[at..at + 3]
    }

    fn is_edge(&self, a: (i64, i64), b: (i64, i64)) -> bool {
        let pairs = self.pixel(a.0, a.1).iter().zip(self.pixel(b.0, b.1));
        pairs.map(|(p, q)| p.abs_diff(*q)).any(|d| d >= EDGE_STEP)
    }
}

struct Grid {
    width: i64,
    height: i64,
    step: i64,
    offset: i64,
    /// Per vertical boundary c (between samples c-1 and c): edge rows above r, at c*(height+1)+r.
    cols: Vec<i32>,
    /// Per horizontal boundary r: edge columns left of c, at r*(width+1)+c.
    rows: Vec<i32>,
}

impl Grid {
    fn new(frame: &Frame) -> Grid {
        let ceil_div = |a: i64, b: i64| (a + b - 1) / b;
        let step = ceil_div(frame.width, SEARCH_MAX_WIDTH)
            .max(ceil_div(frame.height, SEARCH_MAX_HEIGHT))
            .max(1);
        let offset = step / 2;
        let width = frame.width / step;
        let height = frame.height / step;
        let mut cols = vec![0; (width * (height + 1)) as usize];
        let mut rows = vec![0; (height * (width + 1)) as usize];
        let at = |i: i64, j: i64| (i * step + offset, j * step + offset);
        for j in 0..height {
            for i in 0..width {
                let here = at(i, j);
                let vertical = i > 0 && frame.is_edge(at(i - 1, j), here);
                let c = (i * (height + 1) + j) as usize;
                cols[c + 1] = cols[c] + i32::from(vertical);
                let horizontal = j > 0 && frame.is_edge(at(i, j - 1), here);
                let r = (j * (width + 1) + i) as usize;
                rows[r + 1] = rows[r] + i32::from(horizontal);
            }
        }
        Grid {
            width,
            height,
            step,
            offset,
            cols,
            rows,
        }
    }

    /// Edge share along boundary c over the given rows, `None` on the frame border.
    fn column_share(&self, c: i64, rows: Range<i64>) -> Option<f64> {
        if c < 1 || c > self.width - 1 || rows.is_empty() {
            return None;
        }
        let base = c * (self.height + 1);
        let hits = self.cols[(base + rows.end) as usize] - self.cols[(base + rows.start) as usize];
        Some(f64::from(hits) / (rows.end - rows.start) as f64)
    }

    fn row_share(&self, r: i64, cols: Range<i64>) -> Option<f64> {
        if r < 1 || r > self.height - 1 || cols.is_empty() {
            return None;
        }
        let base = r * (self.width + 1);
        let hits = self.rows[(base + cols.end) as usize] - self.rows[(base + cols.start) as usize];
        Some(f64::from(hits) / (cols.end - cols.start) as f64)
    }
}

/// Mean of four side scores. A side on the frame border cannot be seen, so it
/// counts as the weakest visible side instead of as a free edge.
fn combine_sides(sides: [Option<f64>; 4]) -> f64 {
    let mut sum = 0.0;
    let mut seen = 0;
    let mut weakest: f64 = 1.0;
    for side in sides.into_iter().flatten() {
        sum += side;
        seen += 1;
        weakest = weakest.min(side);
    }
    if seen < 2 {
        return 0.0;
    }
    (sum + f64::from(4 - seen) * weakest) / 4.0
}

/// Window size in grid samples, rounded down and up.
struct Span {
    w_lo: i64,
    w_hi: i64,
    h_lo: i64,
    h_hi: i64,
}

/// Inclusive grid range of top-left corners.
struct Corners {
    c0: i64,
    c1: i64,
    r0: i64,
    r1: i64,
}

#[derive(Clone, Copy)]
struct Peak {
    c: i64,
    r: i64,
    score: f64,
}

// A match is scored on all four sides; the span skips one sample at each end so
// rounded corners and the focus ring's corners do not count against it.
fn score_grid(grid: &Grid, span: &Span, range: &Corners) -> Vec<f32> {
    let across = range.c1 - range.c0 + 1;
    let mut scores = Vec::with_capacity((across * (range.r1 - range.r0 + 1)) as usize);
    for r in range.r0..=range.r1 {
        for c in range.c0..=range.c1 {
            let rows = r + 1..r + span.h_lo - 1;
            let cols = c + 1..c + span.w_lo - 1;
            let left = grid.column_share(c, rows.clone());
            let far_x = (c + span.w_hi <= grid.width)
                .then(|| grid.column_share(c + span.w_hi, rows.clone()))
                .flatten();
            // `None` orders below every share.
            let right = grid
                .column_share(c + span.w_lo, rows)
                .into_iter()
                .chain(far_x)
                .reduce(f64::max);
            let top = grid.row_share(r, cols.clone());
            let far_y = (r + span.h_hi <= grid.height)
                .then(|| grid.row_share(r + span.h_hi, cols.clone()))
                .flatten();
            let bottom = grid
                .row_share(r + span.h_lo, cols)
                .into_iter()
                .chain(far_y)
                .reduce(f64::max);
            // Single precision, so that equal-looking scores tie and the first wins.
            scores.push(combine_sides([left, right, top, bottom]) as f32);
        }
    }
    scores
}

// Greedy non-maximum suppression: a quarter of the window either way is the
// same match nudged, not a second window.
fn find_peaks(scores: &[f32], range: &Corners, radius: (i64, i64), count: usize) -> Vec<Peak> {
    let across = range.c1 - range.c0 + 1;
    let mut peaks: Vec<Peak> = Vec::new();
    while peaks.len() < count {
        let mut best: Option<Peak> = None;
        for (index, &score) in scores.iter().enumerate() {
            let score = f64::from(score);
            if best.is_some_and(|b| score <= b.score) {
                continue;
            }
            let c = range.c0 + index as i64 % across;
            let r = range.r0 + index as i64 / across;
            let suppressed = peaks
                .iter()
                .any(|p| (p.c - c).abs() <= radius.0 && (p.r - r).abs() <= radius.1);
            if !suppressed {
                best = Some(Peak { c, r, score });
            }
        }
        match best {
            Some(peak) => peaks.push(peak),
            None => break,
        }
    }
    peaks
}

/// Edge share over every `stride`th position of `along`, `None` when it is empty.
fn line_share(along: Range<i64>, stride: i64, is_edge: impl Fn(i64) -> bool) -> Option<f64> {
    let (mut hits, mut total) = (0u32, 0u32);
    for at in along.step_by(stride as usize) {
        hits += u32::from(is_edge(at));
        total += 1;
    }
    (total > 0).then(|| f64::from(hits) / f64::from(total))
}

/// Best start in [from, to] for an edge pair `length` apart; a tie keeps the
/// first, and the far edge may sit one pixel off from scale rounding.
fn refine_axis(from: i64, to: i64, length: i64, share: impl Fn(i64) -> Option<f64>) -> i64 {
    let mut best = from;
    let mut best_score = -1.0;
    for at in from..=to {
        let far = (length - 1..=length + 1)
            .filter_map(|d| share(at + d))
            .reduce(f64::max);
        let score = match (share(at), far) {
            (Some(near), Some(far)) => (near + far) / 2.0,
            (near, far) => near.or(far).unwrap_or(0.0),
        };
        if score > best_score {
            best = at;
            best_score = score;
        }
    }
    best
}

// The sampled grid places an edge only to within one grid step, and a focus ring
// wider than a step ties its outer edge with the window's; the pick is settled
// against full-resolution pixels two steps either way.
fn refine_peak(frame: &Frame, grid: &Grid, peak: Peak, width: i64, height: i64) -> [i64; 4] {
    let step = grid.step;
    let stride = (step / 2).max(1);
    let approx_y = peak.r * step + grid.offset;
    let clamp_x = |at: i64| at.max(0).min(frame.width - width);
    let clamp_y = |at: i64| at.max(0).min(frame.height - height);
    let rows = (approx_y + step * 2).max(0)..(approx_y + height - step * 2).min(frame.height);
    let x = refine_axis(
        clamp_x((peak.c - 2) * step + grid.offset),
        clamp_x((peak.c + 2) * step + grid.offset),
        width,
        |x| {
            if x < 1 || x > frame.width - 1 {
                return None;
            }
            line_share(rows.clone(), stride, |y| frame.is_edge((x - 1, y), (x, y)))
        },
    );
    let cols = (x + step).max(0)..(x + width - step).min(frame.width);
    let y = refine_axis(
        clamp_y((peak.r - 2) * step + grid.offset),
        clamp_y((peak.r + 2) * step + grid.offset),
        height,
        |y| {
            if y < 1 || y > frame.height - 1 {
                return None;
            }
            line_share(cols.clone(), stride, |x| frame.is_edge((x, y - 1), (x, y)))
        },
    );
    [x, y, width, height]
}

/// Same-size windows in view order: columns left to right, tiles top to bottom.
fn view_order(a: &Peak, b: &Peak, window_samples: i64) -> Ordering {
    if 2 * (a.c - b.c).abs() < window_samples {
        a.r.cmp(&b.r)
    } else {
        a.c.cmp(&b.c)
    }
}

/// Whether a lone match must be the game: were it any same-size neighbour, the
/// game would have to sit past it in view order, and the frame has no room.
fn only_the_game_fits(rect: [i64; 4], frame: &Frame, same_size: &SameSize) -> bool {
    let [x, y, width, height] = rect;
    let Some(&game_column) = same_size.columns.get(same_size.index) else {
        return false;
    };
    same_size.columns.iter().enumerate().all(|(k, &column)| {
        let same_column = column == game_column;
        match k.cmp(&same_size.index) {
            Ordering::Equal => true,
            Ordering::Less if same_column => y + 2 * height > frame.height,
            Ordering::Less => x + 2 * width > frame.width,
            Ordering::Greater if same_column => y < height,
            Ordering::Greater => x < width,
        }
    })
}

/// Best share, over the offsets a ring can sit at, of saturated pixels in a
/// one-pixel frame just outside the rect; sides past the frame border are skipped.
fn ring_share(frame: &Frame, [x, y, width, height]: [i64; 4]) -> f64 {
    let mut best: f64 = 0.0;
    for offset in 1..=RING_MAX_OFFSET {
        let (mut saturated, mut total) = (0u32, 0u32);
        let mut sample = |x: i64, y: i64| {
            if x < 0 || y < 0 || x >= frame.width || y >= frame.height {
                return;
            }
            let p = frame.pixel(x, y);
            let high = p[0].max(p[1]).max(p[2]);
            let low = p[0].min(p[1]).min(p[2]);
            total += 1;
            saturated += u32::from(high - low >= RING_SATURATION);
        };
        let (left, right) = (x - offset, x + width - 1 + offset);
        let (top, bottom) = (y - offset, y + height - 1 + offset);
        for x in (left..=right).step_by(4) {
            sample(x, top);
            sample(x, bottom);
        }
        for y in (top..=bottom).step_by(4) {
            sample(left, y);
            sample(right, y);
        }
        if total > 0 {
            best = best.max(f64::from(saturated) / f64::from(total));
        }
    }
    best
}

/// The one tied match wearing the focus ring, or `None` when that is not clear cut.
fn ringed_match(frame: &Frame, rects: &[[i64; 4]]) -> Option<[i64; 4]> {
    let mut ringed = None;
    for &rect in rects {
        let share = ring_share(frame, rect);
        if share >= RING_SHARE {
            if ringed.replace(rect).is_some() {
                return None;
            }
        } else if share > PLAIN_SHARE {
            return None;
        }
    }
    ringed
}

/// Finds a window of known size in a BGRA frame by the edges its four sides make
/// against a gap, a focus ring or a neighbour. Only a clear winner is returned,
/// as `[x, y, width, height]` in frame pixels.
pub(super) fn find_window(bgra: &[u8], frame: (u32, u32), search: &Search) -> Result<[i32; 4], String> {
    if search.width > frame.0 || search.height > frame.1 {
        return Err("window larger than the frame".into());
    }
    let bytes = (frame.0 as usize)
        .checked_mul(frame.1 as usize)
        .and_then(|pixels| pixels.checked_mul(4));
    if bytes.is_none_or(|bytes| bgra.len() < bytes) {
        return Err("short frame buffer".into());
    }
    let frame = Frame {
        bgra,
        width: frame.0.into(),
        height: frame.1.into(),
    };
    let (width, height) = (i64::from(search.width), i64::from(search.height));

    let grid = Grid::new(&frame);
    let step = grid.step;
    let span = Span {
        w_lo: width / step,
        w_hi: (width + step - 1) / step,
        h_lo: height / step,
        h_hi: (height + step - 1) / step,
    };
    if span.w_lo < MIN_SEARCH_SAMPLES || span.h_lo < MIN_SEARCH_SAMPLES {
        return Err("window too small to search for".into());
    }
    let to_grid = |px: u32| (i64::from(px) - grid.offset + step - 1).div_euclid(step);
    let (last_c, last_r) = (grid.width - span.w_lo, grid.height - span.h_lo);
    let range = match search.area {
        Some([min_x, max_x, min_y, max_y]) => Corners {
            c0: to_grid(min_x).max(0),
            c1: to_grid(max_x).min(last_c),
            r0: to_grid(min_y).max(0),
            r1: to_grid(max_y).min(last_r),
        },
        None => Corners {
            c0: 0,
            c1: last_c,
            r0: 0,
            r1: last_r,
        },
    };
    if range.c1 < range.c0 || range.r1 < range.r0 {
        return Err("no room for the window".into());
    }

    let scores = score_grid(&grid, &span, &range);
    let same_size = search.same_size.as_ref();
    let count = same_size.map_or(1, |s| s.columns.len().max(1));
    let radius = ((span.w_lo / 4).max(2), (span.h_lo / 4).max(2));
    let peaks = find_peaks(&scores, &range, radius, count.saturating_add(1));
    let refine = |peak: Peak| refine_peak(&frame, &grid, peak, width, height);
    // The window fits the frame, so every value is at most the frame's size.
    let out = |rect: [i64; 4]| rect.map(|v| i32::try_from(v).unwrap_or(i32::MAX));

    let runner_up = peaks.get(count).map_or(0.0, |p| p.score);
    if let Some(found) = peaks.get(..count) {
        let weakest = found.iter().map(|p| p.score).fold(1.0, f64::min);
        if weakest >= MIN_SCORE && runner_up <= weakest - MIN_MARGIN {
            // Not `sort_by`: view order need not be total, and std may panic on that.
            let mut ordered: Vec<Peak> = Vec::with_capacity(count);
            for &peak in found {
                let at = ordered
                    .partition_point(|p| view_order(p, &peak, span.w_lo) != Ordering::Greater);
                ordered.insert(at, peak);
            }
            let index = same_size.filter(|_| count > 1).map_or(0, |s| s.index);
            return ordered
                .get(index)
                .map(|&peak| out(refine(peak)))
                .ok_or_else(|| format!("no place {index} among {count} same-size windows"));
        }
    }

    let best = peaks.first().map_or(0.0, |p| p.score);
    let second = peaks.get(1).map_or(0.0, |p| p.score);
    if best < MIN_SCORE {
        return Err("no window edges".into());
    }
    if search.game_focused {
        let threshold = MIN_SCORE.max(best - MIN_MARGIN);
        let tied: Vec<Peak> = peaks
            .iter()
            .copied()
            .filter(|p| p.score >= threshold)
            .collect();
        let below = peaks
            .iter()
            .find(|p| p.score < threshold)
            .map_or(0.0, |p| p.score);
        let weakest_tied = tied.iter().map(|p| p.score).fold(1.0, f64::min);
        if below <= weakest_tied - MIN_MARGIN {
            let rects: Vec<_> = tied.into_iter().map(refine).collect();
            if let Some(rect) = ringed_match(&frame, &rects) {
                return Ok(out(rect));
            }
        }
    }
    let no_winner = || Err("no clear winner".into());
    if second > best - MIN_MARGIN {
        return no_winner();
    }
    let (Some(same_size), Some(&first)) = (same_size, peaks.first()) else {
        return no_winner();
    };
    // Only focus keeps the game in view; unfocused, niri may have scrolled it off
    // and left a same-size neighbour where the game would be.
    if !search.game_focused {
        return Err(format!(
            "one clear match of {count} same-size windows, game not focused"
        ));
    }
    let rect = refine(first);
    if !only_the_game_fits(rect, &frame, same_size) {
        return Err(format!(
            "one clear match, which may be any of {count} same-size windows"
        ));
    }
    Ok(out(rect))
}

#[cfg(test)]
mod tests {
    use super::*;

    type Rgb = [u8; 3];
    const GAP: Rgb = [38, 38, 38];
    const HALF_LEFT: [i64; 4] = [16, 16, 936, 1048];
    const HALF_RIGHT: [i64; 4] = [968, 16, 936, 1048];

    struct Canvas {
        bgra: Vec<u8>,
        width: u32,
        height: u32,
    }

    impl Canvas {
        fn new(width: u32, height: u32, background: Rgb) -> Self {
            let mut canvas = Canvas {
                bgra: vec![0; (width * height * 4) as usize],
                width,
                height,
            };
            canvas.fill([0, 0, width.into(), height.into()], background);
            canvas
        }

        fn fill(&mut self, [x, y, w, h]: [i64; 4], [r, g, b]: Rgb) {
            for row in y.max(0)..(y + h).min(self.height.into()) {
                for col in x.max(0)..(x + w).min(self.width.into()) {
                    let at = (row * i64::from(self.width) + col) as usize * 4;
                    self.bgra[at..at + 4].copy_from_slice(&[b, g, r, 255]);
                }
            }
        }

        fn game(&mut self, [x, y, w, h]: [i64; 4]) {
            for row in 0..h {
                let shade = (row as f64 / h as f64 * 12.0).round() as u8;
                self.fill([x, y + row, w, 1], [11, 24 + shade, 42]);
            }
            let part = |of: i64, share: f64| (of as f64 * share).round() as i64;
            for card in 0..4 {
                let left = x + part(w, 0.16 + f64::from(card) * 0.18);
                let rect = [left, y + part(h, 0.3), part(w, 0.15), part(h, 0.3)];
                self.fill(rect, [190, 170, 120]);
            }
        }

        fn terminal(&mut self, [x, y, w, h]: [i64; 4]) {
            self.fill([x, y, w, h], [29, 31, 33]);
            let mut state = 7u64;
            let mut next = move || {
                state = (state * 1103515245 + 12345) & 0x7fff_ffff;
                state as f64 / f64::from(i32::MAX)
            };
            for line in (y + 8..y + h - 12).step_by(18) {
                let mut at = x + 8;
                let end = x + (w as f64 * (0.3 + next() * 0.6)).round() as i64;
                while at < end {
                    let word = 10 + (next() * 50.0).round() as i64;
                    self.fill([at, line, word.min(end - at), 10], [200, 200, 200]);
                    at += word + 9;
                }
            }
        }

        fn ring(&mut self, [x, y, w, h]: [i64; 4], t: i64) {
            let ring = [127, 200, 255];
            self.fill([x - t, y - t, w + 2 * t, t], ring);
            self.fill([x - t, y + h, w + 2 * t, t], ring);
            self.fill([x - t, y - t, t, h + 2 * t], ring);
            self.fill([x + w, y - t, t, h + 2 * t], ring);
        }

        fn find(&self, search: &Search) -> Result<[i32; 4], String> {
            find_window(&self.bgra, (self.width, self.height), search)
        }
    }

    fn sized(width: u32, height: u32) -> Search {
        Search {
            width,
            height,
            same_size: None,
            game_focused: false,
            area: None,
        }
    }

    fn twins(columns: &[i64], index: usize, game_focused: bool) -> Search {
        Search {
            same_size: Some(SameSize {
                columns: columns.to_vec(),
                index,
            }),
            game_focused,
            ..sized(936, 1048)
        }
    }

    fn assert_near(found: Result<[i32; 4], String>, expected: [i64; 4]) {
        let [x, y, w, h] = found.expect("a window").map(i64::from);
        assert!((x - expected[0]).abs() <= 1 && (y - expected[1]).abs() <= 1);
        assert_eq!([w, h], [expected[2], expected[3]]);
    }

    fn assert_miss(found: Result<[i32; 4], String>, part: &str) {
        let verdict = found.expect_err("a miss");
        assert!(verdict.contains(part), "{verdict}");
    }

    #[test]
    fn tiled_game_beside_a_terminal() {
        let mut canvas = Canvas::new(1920, 1080, GAP);
        let game = [632, 46, 1272, 1018];
        canvas.fill([0, 0, 1920, 30], [51, 51, 51]);
        canvas.terminal([16, 46, 600, 1018]);
        canvas.game(game);
        assert_near(canvas.find(&sized(1272, 1018)), game);
    }

    #[test]
    fn inner_edge_of_the_focus_ring() {
        let mut canvas = Canvas::new(1920, 1080, GAP);
        let game = [664, 16, 1240, 1048];
        canvas.terminal([16, 16, 632, 1048]);
        canvas.game(game);
        canvas.ring(game, 4);
        assert_near(canvas.find(&sized(1240, 1048)), game);
    }

    #[test]
    fn maximized_window_inside_an_area() {
        let mut canvas = Canvas::new(1920, 1080, GAP);
        let game = [16, 46, 1888, 1018];
        canvas.fill([0, 0, 1920, 30], [51, 51, 51]);
        canvas.game(game);
        let search = Search {
            area: Some([0, 32, 0, 62]),
            ..sized(1888, 1018)
        };
        assert_near(canvas.find(&search), game);
    }

    #[test]
    fn same_size_neighbours_by_view_order() {
        let mut canvas = Canvas::new(1920, 1080, GAP);
        canvas.terminal(HALF_LEFT);
        canvas.ring(HALF_LEFT, 4);
        canvas.game(HALF_RIGHT);
        assert_near(canvas.find(&twins(&[1, 2], 1, false)), HALF_RIGHT);
        assert_near(canvas.find(&twins(&[1, 2], 0, false)), HALF_LEFT);
        assert_miss(canvas.find(&twins(&[1, 2, 3], 1, false)), "no clear winner");
    }

    #[test]
    fn focus_ring_picks_among_twins() {
        let mut canvas = Canvas::new(1920, 1080, GAP);
        canvas.game(HALF_LEFT);
        canvas.game(HALF_RIGHT);
        canvas.ring(HALF_RIGHT, 4);
        assert!(canvas.find(&twins(&[1, 2, 3, 4], 3, false)).is_err());
        assert_near(canvas.find(&twins(&[1, 2, 3, 4], 3, true)), HALF_RIGHT);
    }

    #[test]
    fn colourful_gaps_defeat_the_focus_ring() {
        let mut canvas = Canvas::new(1920, 1080, [40, 120, 200]);
        canvas.game(HALF_LEFT);
        canvas.game(HALF_RIGHT);
        canvas.ring(HALF_RIGHT, 4);
        assert!(canvas.find(&twins(&[1, 2, 3, 4], 3, true)).is_err());
    }

    #[test]
    fn lone_match_needs_focus_and_no_room_for_a_twin() {
        let mut canvas = Canvas::new(1920, 1080, GAP);
        canvas.game(HALF_RIGHT);
        assert_near(canvas.find(&twins(&[1, 2], 1, true)), HALF_RIGHT);
        assert_miss(canvas.find(&twins(&[1, 2], 1, false)), "not focused");

        let mut canvas = Canvas::new(1920, 1080, GAP);
        canvas.terminal(HALF_LEFT);
        canvas.ring(HALF_LEFT, 4);
        assert_miss(canvas.find(&twins(&[1, 2], 1, false)), "same-size");
    }

    #[test]
    fn scaled_frame() {
        let mut canvas = Canvas::new(2880, 1620, GAP);
        let game = [1452, 24, 1404, 1572];
        canvas.terminal([24, 24, 1404, 1572]);
        canvas.game(game);
        canvas.ring(game, 6);
        let search = Search {
            width: 1404,
            height: 1572,
            ..twins(&[1, 2], 1, true)
        };
        assert_near(canvas.find(&search), game);
    }

    #[test]
    fn misses() {
        let mut noise = Canvas::new(1920, 1080, GAP);
        let mut state = 3u64;
        for pixel in noise.bgra.chunks_mut(4) {
            state = (state * 1103515245 + 12345) & 0x7fff_ffff;
            let v = state as u8;
            pixel[..3].copy_from_slice(&[v, v.wrapping_mul(7), v.wrapping_mul(13)]);
        }
        assert!(noise.find(&sized(936, 917)).is_err());

        let mut lattice = Canvas::new(1920, 1080, [240, 240, 240]);
        for x in (0..1920).step_by(24) {
            lattice.fill([x, 0, 1, 1080], [90, 90, 90]);
        }
        for y in (0..1080).step_by(24) {
            lattice.fill([0, y, 1920, 1], [90, 90, 90]);
        }
        assert!(lattice.find(&sized(960, 720)).is_err());

        let mut other = Canvas::new(1920, 1080, GAP);
        other.terminal([16, 16, 1888, 1048]);
        assert!(other.find(&sized(936, 917)).is_err());
    }

    #[test]
    fn hostile_input_is_a_verdict() {
        let frame = vec![0; 100 * 100 * 4];
        let find = |len: usize, size, search: &Search| find_window(&frame[..len], size, search);
        let full = frame.len();
        assert_miss(find(full - 1, (100, 100), &sized(80, 80)), "short frame");
        assert_miss(find(full, (100, 100), &sized(101, 80)), "larger");
        assert_miss(find(full, (100, 100), &sized(7, 80)), "too small");
        assert_miss(find(0, (0, 0), &sized(0, 0)), "too small");
        assert_miss(find(0, (u32::MAX, 0), &sized(100, 0)), "too small");
        assert_miss(find(0, (u32::MAX, u32::MAX), &sized(1, 1)), "short frame");
        let outside = Search {
            area: Some([u32::MAX, u32::MAX, u32::MAX, u32::MAX]),
            ..sized(80, 80)
        };
        assert_miss(find(full, (100, 100), &outside), "no room");
        assert!(find(full, (100, 100), &sized(100, 100)).is_err());
        assert!(find(full, (100, 100), &twins(&[], 9, true)).is_err());
    }

    #[test]
    fn a_4k_frame_is_quick() {
        let mut canvas = Canvas::new(3840, 2160, GAP);
        let game = [1936, 32, 1872, 2096];
        canvas.terminal([32, 32, 1872, 2096]);
        canvas.game(game);
        canvas.ring(game, 8);
        let search = Search {
            width: 1872,
            height: 2096,
            ..twins(&[1, 2, 3, 4], 3, true)
        };
        let start = std::time::Instant::now();
        let found = canvas.find(&search);
        eprintln!("4k focus-ring search: {:?}", start.elapsed());
        assert_near(found, game);
    }
}
