//! Tiled text detection for large pages.
//!
//! The detection model reads a fixed-size image, so ocrs shrinks a larger page to that size first.
//! On a dense page (a newspaper, small print, a blurred photo) the shrunk letters become too small
//! to find. A page at least twice the model's input along an axis is therefore cut in two along it
//! (2 × 2 tiles for a full page at 300 dpi), each tile reaching a little into its neighbours so
//! that a word on a cut is whole in one of them. Words are detected tile by tile. A word seen
//! twice in an overlap counts once: the tile whose core cell holds its centre keeps it, and
//! what another tile found of the same word is dropped ([`kept`]). A word that only the other
//! tile found stays. Where two tiles each place the centre of one word in their own cell, the
//! larger of their boxes stays. Lines are then formed and recognised on the whole page, as
//! without tiles.
//! Only a page whose text is small once shrunk is tiled; [`crate::pitch`] decides.

/// How far a tile reaches past its core cell into each neighbour, as a fraction of the page along
/// that axis. MDPBench (de/es/fr) was measured with 4 %.
const OVERLAP: f64 = 0.04;

/// One tile of a page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Tile {
    /// The pixels the tile crops from the page, `[left, top, right, bottom]`, right and bottom
    /// exclusive. Always within the page and never empty.
    pub crop: [u32; 4],
    /// The cell the tile owns, in page pixels, `[left, top, right, bottom]`, right and bottom
    /// exclusive. The cells of the page's edge tiles reach to infinity, so the cells cover the
    /// plane without gaps or overlaps: every finite point lies in exactly one.
    pub core: [f32; 4],
}

impl Tile {
    /// Whether a word centred at `(x, y)` (page pixels) belongs to this tile. Never true for a
    /// non-finite point.
    pub fn owns(&self, x: f32, y: f32) -> bool {
        let [l, t, r, b] = self.core;
        x.is_finite() && y.is_finite() && l <= x && x < r && t <= y && y < b
    }

    pub fn width(&self) -> u32 {
        self.crop[2].saturating_sub(self.crop[0])
    }

    pub fn height(&self) -> u32 {
        self.crop[3].saturating_sub(self.crop[1])
    }
}

/// How much of the smaller of two boxes the other has to cover for both to be the same word.
///
/// Measured against the smaller box, not against both together, because what two tiles find of
/// one word often differs in size: a word cut by a tile's edge is a piece of the whole one, and
/// one tile may find as one box what the other finds as two. Each of those lies within the other
/// box, which both together would not show. Half is far from both cases that occur: boxes of
/// the same ink cover each other almost wholly, and boxes of neighbouring words or lines share
/// at most the few pixels the detector pads them with.
pub(crate) const SAME_WORD: f32 = 0.5;

/// A word box a tile found, in page pixels.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Seen {
    /// Its corners, in order round the box.
    pub corners: [[f32; 2]; 4],
    /// Which of the page's tiles found it: its place among them.
    pub tile: usize,
    /// Whether the tile that found it owns its centre ([`Tile::owns`]).
    pub owned: bool,
}

/// The area of the polygon `p`, negative if its points run the other way round.
fn area(p: &[[f32; 2]]) -> f32 {
    let next = p.iter().cycle().skip(1);
    p.iter().zip(next).map(|(a, b)| a[0] * b[1] - b[0] * a[1]).sum::<f32>() / 2.0
}

/// The area two boxes share: `a` clipped by each edge of `b` in turn (both are convex).
fn shared(a: &[[f32; 2]; 4], b: &[[f32; 2]; 4]) -> f32 {
    let turn = if area(b) < 0.0 { -1.0 } else { 1.0 };
    let mut inside: Vec<[f32; 2]> = a.to_vec();
    for (p, q) in b.iter().zip(b.iter().cycle().skip(1)) {
        // Positive on the side of the edge the box lies on.
        let side = |v: &[f32; 2]| turn * ((q[0] - p[0]) * (v[1] - p[1]) - (q[1] - p[1]) * (v[0] - p[0]));
        let Some(mut before) = inside.last().copied() else {
            return 0.0;
        };
        // An edge cuts a convex polygon in at most two places, so it gains at most one point.
        let mut cut = Vec::with_capacity(inside.len() + 1);
        for point in &inside {
            let (here, there) = (side(point), side(&before));
            if (here >= 0.0) != (there >= 0.0) {
                let t = there / (there - here);
                cut.push([before[0] + t * (point[0] - before[0]), before[1] + t * (point[1] - before[1])]);
            }
            if here >= 0.0 {
                cut.push(*point);
            }
            before = *point;
        }
        inside = cut;
    }
    area(&inside).abs()
}

/// Whether two boxes are the same word: one covers [`SAME_WORD`] of the smaller. Never true for
/// a box without an area.
pub(crate) fn same_word(a: &[[f32; 2]; 4], b: &[[f32; 2]; 4]) -> bool {
    let smaller = area(a).abs().min(area(b).abs());
    // Boxes whose bounds are apart share nothing.
    let apart = (0..2).any(|axis| {
        let ((a0, a1), (b0, b1)) = (span(a, axis), span(b, axis));
        a1 < b0 || b1 < a0
    });
    smaller > 0.0 && !apart && shared(a, b) >= SAME_WORD * smaller
}

/// From where to where a box reaches along `axis` (0: across, 1: down): its upright bounds.
fn span(c: &[[f32; 2]; 4], axis: usize) -> (f32, f32) {
    c.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), p| (lo.min(p[axis]), hi.max(p[axis])))
}

/// How many cells of [`Near`] a box may cover along an axis and still be filed by cell. A box
/// longer than that (a rule across the page, a whole column found as one word) is compared
/// with every box instead, which a page has few of: the cells are as large as its average box.
const WIDE: i64 = 8;

/// The boxes kept so far, filed by where they lie, so that a box is compared only with the
/// kept ones its upright bounds touch. [`same_word`] is never true of two boxes whose bounds
/// are apart, so leaving those out changes no answer; a page of words far from one another
/// costs one look-up a word, where comparing each with every kept box cost the square of
/// their number.
///
/// The page is divided into square cells, and a kept box is listed in each cell its bounds
/// touch. Two boxes whose bounds touch share a point, and the cell holding it lists both.
/// Boxes this cannot be said of are compared with every box, as before: a box over more than
/// [`WIDE`] cells, and a kept box with a corner that is no number.
struct Near<'a> {
    seen: &'a [Seen],
    /// The side of a cell, in page pixels: the average longer side of the boxes' bounds.
    cell: f64,
    cells: std::collections::HashMap<(i64, i64), Vec<usize>>,
    /// Kept boxes compared with every box.
    everywhere: Vec<usize>,
    /// Every kept box, for a box that is compared with all of them.
    all: Vec<usize>,
    /// For each box, the box it was last compared with, so that a pair listed in several
    /// cells is compared once.
    last: Vec<usize>,
    /// How many pairs were compared ([`same_word`]).
    compared: usize,
}

impl<'a> Near<'a> {
    fn new(seen: &'a [Seen]) -> Self {
        let sides = seen.iter().filter(|s| finite(s)).map(|s| {
            let ((x0, x1), (y0, y1)) = (span(&s.corners, 0), span(&s.corners, 1));
            (f64::from(x1) - f64::from(x0)).max(f64::from(y1) - f64::from(y0))
        });
        let (sum, n) = sides.fold((0.0f64, 0usize), |(sum, n), side| (sum + side, n.saturating_add(1)));
        let mean = if n == 0 { 1.0 } else { sum / n as f64 };
        // Never zero and always a number: every cell index below is a division by it.
        let cell = if mean.is_finite() && mean >= 1.0 { mean } else { 1.0 };
        Self { seen, cell, cells: Default::default(), everywhere: Vec::new(), all: Vec::new(), last: vec![usize::MAX; seen.len()], compared: 0 }
    }

    /// The cells the box's bounds touch, `(first, last)` along each axis; `None` for a box with
    /// a corner that is no number or over more than [`WIDE`] cells.
    fn range(&self, s: &Seen) -> Option<[(i64, i64); 2]> {
        if !finite(s) {
            return None;
        }
        let along = |axis: usize| {
            let (lo, hi) = span(&s.corners, axis);
            // `as` saturates for floats and never goes down as its operand goes up, so a point
            // two spans share lies in a cell of both, however far out.
            let (lo, hi) = ((f64::from(lo) / self.cell).floor() as i64, (f64::from(hi) / self.cell).floor() as i64);
            (hi.saturating_sub(lo) < WIDE).then_some((lo, hi))
        };
        Some([along(0)?, along(1)?])
    }

    /// Lists box `at` as kept.
    fn keep(&mut self, at: usize) {
        let Some(s) = self.seen.get(at) else { return };
        self.all.push(at);
        match self.range(s) {
            Some([(x0, x1), (y0, y1)]) => {
                for x in x0..=x1 {
                    for y in y0..=y1 {
                        self.cells.entry((x, y)).or_default().push(at);
                    }
                }
            }
            None => self.everywhere.push(at),
        }
    }

    /// Whether a kept box that `counts` is the same word as box `at`.
    fn known(&mut self, at: usize, counts: impl Fn(&Seen) -> bool) -> bool {
        let Some(this) = self.seen.get(at) else { return false };
        let range = self.range(this);
        let (seen, last, compared) = (self.seen, &mut self.last, &mut self.compared);
        let mut same = |other: &usize| {
            let (Some(o), Some(mark)) = (seen.get(*other), last.get_mut(*other)) else { return false };
            if *mark == at || !counts(o) {
                return false;
            }
            *mark = at;
            *compared = compared.saturating_add(1);
            same_word(&this.corners, &o.corners)
        };
        match range {
            Some([(x0, x1), (y0, y1)]) => {
                self.everywhere.iter().any(&mut same)
                    || (x0..=x1).any(|x| (y0..=y1).any(|y| self.cells.get(&(x, y)).is_some_and(|listed| listed.iter().any(&mut same))))
            }
            None => self.all.iter().any(&mut same),
        }
    }
}

/// Whether every corner of the box is a number.
fn finite(s: &Seen) -> bool {
    s.corners.iter().flatten().all(|v| v.is_finite())
}

/// Which of the boxes the tiles of a page found are kept, one answer for each of `seen`.
///
/// A box its tile owns is kept, unless another tile owns the same word ([`same_word`]) too.
/// Two tiles are different pictures to the detector, and their boxes of one word differ: where
/// the centre of one lies left of the cut and the centre of the other right of it, each tile
/// owns its own, and both went on to be recognised, the word twice on the page. Of such boxes
/// the larger is kept, which is the whole word where the other is a piece of it or one word of
/// two that the other tile found as one; of two of the same size, the one of the earlier tile,
/// then the earlier in `seen`, so the answer never depends on anything but the boxes. Boxes of
/// one tile are never compared with each other: what the detector finds in one picture stays
/// as it is, as on a page read whole.
///
/// A box found in a tile's reach into its neighbour was dropped, on the grounds that the
/// neighbour finds the word too. It does not always, and a word that only the reaching tile
/// found was lost. So such a box is a candidate, and dropped only if a kept box is the same
/// word and of another tile. Of two candidates for one word (two tiles reach into a third at a
/// corner of the page's cuts) the larger is kept. A candidate with a corner that is no number
/// is dropped.
///
/// In one sentence, for owned boxes and candidates alike: a box is dropped only when a kept
/// box from a different tile is the same word.
pub(crate) fn kept(seen: &[Seen]) -> Vec<bool> {
    kept_counting(seen).0
}

/// [`kept`], with how many pairs of boxes were compared for it.
///
/// A box is compared only with the kept boxes its bounds touch ([`Near`]), which gives the
/// answers comparing it with every kept box gives.
fn kept_counting(seen: &[Seen]) -> (Vec<bool>, usize) {
    // Largest first, then by tile; the sort is stable, so the boxes of one size that one tile
    // found stay in the order of `seen`.
    let largest_first = |owned: bool| {
        let mut boxes: Vec<(usize, &Seen)> = seen.iter().enumerate().filter(|(_, s)| s.owned == owned && finite(s)).collect();
        boxes.sort_by(|a, b| area(&b.1.corners).abs().total_cmp(&area(&a.1.corners).abs()).then(a.1.tile.cmp(&b.1.tile)));
        boxes
    };
    // An owned box with a corner that is no number is the same word as nothing, and is kept as
    // it was: the lines formed from the words leave it out.
    let mut keep: Vec<bool> = seen.iter().map(|s| s.owned && !finite(s)).collect();
    let mut near = Near::new(seen);
    for (at, _) in keep.iter().enumerate().filter(|(_, kept)| **kept) {
        near.keep(at);
    }
    for (at, owned) in largest_first(true) {
        let known = near.known(at, |other| other.tile != owned.tile);
        if let (false, Some(keep)) = (known, keep.get_mut(at)) {
            *keep = true;
            near.keep(at);
        }
    }
    // Of another tile here too: a tile's reach and its cell are one picture, and a box in the
    // reach that lies on a kept box of the same tile is what the detector found there.
    for (at, candidate) in largest_first(false) {
        let known = near.known(at, |other| other.tile != candidate.tile);
        if let (false, Some(keep)) = (known, keep.get_mut(at)) {
            *keep = true;
            near.keep(at);
        }
    }
    (keep, near.compared)
}

/// How many pieces an axis of `len` pixels is cut into for a detector that reads `input` pixels
/// along it: two once each half still fills the detector's input (the detector would shrink the
/// page by at least half), otherwise one, so a smaller page is read as before at no extra cost.
fn pieces(len: u32, input: u32) -> u32 {
    if input > 0 && len / 2 >= input { 2 } else { 1 }
}

/// The cells and crops of one axis of `len` pixels cut into `n` pieces: `(crop start, crop end,
/// core start, core end)` for each piece.
fn axis(len: u32, n: u32) -> Vec<(u32, u32, f32, f32)> {
    let total = f64::from(len);
    let margin = (OVERLAP * total).max(0.0);
    (0..n)
        .map(|i| {
            let c0 = total * f64::from(i) / f64::from(n);
            let c1 = total * f64::from(i + 1) / f64::from(n);
            // `as` saturates for floats; both values lie in 0..=len.
            let from = (c0 - margin).max(0.0).floor() as u32;
            let to = ((c1 + margin).min(total).ceil() as u32).min(len);
            let core0 = if i == 0 { f32::NEG_INFINITY } else { c0 as f32 };
            let core1 = if i + 1 == n { f32::INFINITY } else { c1 as f32 };
            (from, to, core0, core1)
        })
        .collect()
}

/// The tiles to detect text in on a `width` × `height` page, for a detector whose input is
/// `input` = (width, height) pixels. One tile covering the whole page when no axis is worth
/// cutting.
pub(crate) fn tiles(width: u32, height: u32, input: (u32, u32)) -> Vec<Tile> {
    let columns = axis(width, pieces(width, input.0));
    let rows = axis(height, pieces(height, input.1));
    rows.iter()
        .flat_map(|&(top, bottom, core_top, core_bottom)| {
            columns.iter().map(move |&(left, right, core_left, core_right)| Tile {
                crop: [left, top, right, bottom],
                core: [core_left, core_top, core_right, core_bottom],
            })
        })
        .filter(|t| t.width() > 0 && t.height() > 0)
        .collect()
}

/// The pixels of `crop` from an image `width` pixels wide with `channels` bytes per pixel, row
/// by row. `None` if the crop reaches outside `pixels`.
pub(crate) fn crop(pixels: &[u8], width: u32, channels: usize, crop: [u32; 4]) -> Option<Vec<u8>> {
    let [left, top, right, bottom] = crop.map(|v| v as usize);
    let width = width as usize;
    if right > width || left >= right || top >= bottom {
        return None;
    }
    let row_len = (right - left).checked_mul(channels)?;
    let mut out = Vec::with_capacity(row_len.checked_mul(bottom - top)?);
    for y in top..bottom {
        let start = y.checked_mul(width)?.checked_add(left)?.checked_mul(channels)?;
        out.extend_from_slice(pixels.get(start..start.checked_add(row_len)?)?);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The detector of the ocrs models reads 600 × 800 pixels.
    const INPUT: (u32, u32) = (600, 800);

    #[test]
    fn small_pages_are_read_whole() {
        // US Letter at 72 and 150 dpi, a screenshot, a page twice as wide as the input but not
        // twice as tall: no axis is cut, and the one tile is the page.
        for (w, h) in [(612, 792), (1275, 1599), (1199, 3000), (1, 1)] {
            let t = tiles(w, h, INPUT);
            let expect_cols = if w >= 1200 { 2 } else { 1 };
            let expect_rows = if h >= 1600 { 2 } else { 1 };
            assert_eq!(t.len(), expect_cols * expect_rows, "{w}x{h}: {t:?}");
        }
        let one = tiles(612, 792, INPUT);
        assert_eq!(one, vec![Tile { crop: [0, 0, 612, 792], core: [f32::NEG_INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::INFINITY] }]);
    }

    #[test]
    fn a_page_at_300_dpi_is_cut_into_four_overlapping_tiles() {
        // A4 at 300 dpi.
        let (w, h) = (2480, 3508);
        let t = tiles(w, h, INPUT);
        assert_eq!(t.len(), 4, "{t:?}");
        // 4 % of 2480 is 99.2 pixels, of 3508 140.32.
        assert_eq!(t[0].crop, [0, 0, 1340, 1895]);
        assert_eq!(t[1].crop, [1140, 0, 2480, 1895]);
        assert_eq!(t[2].crop, [0, 1613, 1340, 3508]);
        assert_eq!(t[3].crop, [1140, 1613, 2480, 3508]);
        // Each tile still fills the detector's input.
        assert!(t.iter().all(|t| t.width() >= INPUT.0 && t.height() >= INPUT.1), "{t:?}");
        // The cores meet at the middle of the page.
        assert_eq!(t[0].core[2], 1240.0);
        assert_eq!(t[3].core[0], 1240.0);
        assert_eq!(t[0].core[3], 1754.0);
        // Each core lies inside its crop, wherever it does not run off the page.
        for tile in &t {
            let [l, tp, r, b] = tile.core.map(|v| v.clamp(0.0, 4000.0));
            let [cl, ct, cr, cb] = tile.crop.map(|v| v as f32);
            assert!(cl <= l && ct <= tp && r.min(w as f32) <= cr && b.min(h as f32) <= cb, "{tile:?}");
        }
    }

    /// Each axis is cut at most once, so no page costs more than four detector runs: A0 at
    /// 300 dpi, a long receipt and the largest page the types allow are cut like A4.
    #[test]
    fn no_page_is_cut_into_more_than_four_tiles() {
        for (w, h, expect) in [(9933, 14043, 4), (14043, 9933, 4), (800, 60_000, 2), (u32::MAX, u32::MAX, 4)] {
            let t = tiles(w, h, INPUT);
            assert_eq!(t.len(), expect, "{w}x{h}: {t:?}");
            assert!(t.iter().all(|t| t.width() > 0 && t.height() > 0 && t.crop[2] <= w && t.crop[3] <= h), "{w}x{h}: {t:?}");
        }
    }

    /// A word in an overlap is seen by two tiles; exactly one keeps it. Every point of the page,
    /// on the cuts and on the edges included, belongs to exactly one tile.
    #[test]
    fn every_word_centre_belongs_to_exactly_one_tile() {
        let (w, h) = (2480, 3508);
        let t = tiles(w, h, INPUT);
        let points = [
            (0.0, 0.0),
            (1239.9, 1753.9),
            (1240.0, 1754.0),
            (1240.0, 0.0),
            (1200.0, 1700.0), // in the overlap of all four crops
            (w as f32, h as f32),
            (-3.0, 5000.0), // a box that runs off the page
        ];
        for (x, y) in points {
            let owners = t.iter().filter(|tile| tile.owns(x, y)).count();
            assert_eq!(owners, 1, "({x}, {y})");
        }
        assert!(t.iter().all(|tile| !tile.owns(f32::NAN, 10.0) && !tile.owns(10.0, f32::INFINITY)));
    }

    /// An upright box: of the tile right of the cut when it owns its centre, of the left one,
    /// reaching over the cut, when it does not.
    fn upright(l: f32, t: f32, r: f32, b: f32, owned: bool) -> Seen {
        Seen { corners: [[l, t], [r, t], [r, b], [l, b]], tile: usize::from(owned), owned }
    }

    /// Two tiles each find a word that lies on the cut between them (at 1240), and each puts
    /// its centre on its own side: both boxes were owned, both kept, and the word was
    /// recognised twice. The larger is kept, whichever tile found it and whichever comes first.
    #[test]
    fn a_word_two_tiles_both_own_is_kept_once() {
        let of = |tile: usize, l: f32, r: f32| Seen { tile, ..upright(l, 100.0, r, 130.0, true) };
        // Centres at 1235 and 1247: one word, 4 pixels apart at each end bar the left's reach.
        let (left, right) = (of(0, 1180.0, 1290.0), of(1, 1190.0, 1304.0));
        assert_eq!(kept(&[left, right]), [false, true]);
        assert_eq!(kept(&[right, left]), [true, false]);
        // The left tile finds two words as one box, the right one only the second of them.
        let (pair, second) = (of(0, 1100.0, 1300.0), of(1, 1210.0, 1300.0));
        assert_eq!(kept(&[pair, second]), [true, false]);
        // The same size: the earlier tile's, in either order.
        let (a, b) = (of(0, 1180.0, 1290.0), of(1, 1185.0, 1295.0));
        assert_eq!(kept(&[a, b]), [true, false]);
        assert_eq!(kept(&[b, a]), [false, true]);
        // What a third tile found of the word from across a cut is dropped against the one kept.
        let reach = Seen { tile: 2, owned: false, ..of(2, 1186.0, 1296.0) };
        assert_eq!(kept(&[left, reach, right]), [false, false, true]);
        // Neighbouring words on the line, one each side of the cut, their padding touching:
        // two words. And overlapping boxes of one tile stay as the detector found them.
        assert_eq!(kept(&[of(0, 1150.0, 1242.0), of(1, 1238.0, 1330.0)]), [true, true]);
        assert_eq!(kept(&[of(0, 1180.0, 1290.0), of(0, 1190.0, 1304.0)]), [true, true]);
        // A box with a corner that is no number matches nothing and is kept as it was.
        let broken = Seen { corners: [[0.0, 0.0], [f32::NAN, 0.0], [10.0, 10.0], [0.0, 10.0]], tile: 1, owned: true };
        assert_eq!(kept(&[left, broken]), [true, true]);
    }

    /// What one tile found stays as the detector found it, in its reach as in its cell: a box
    /// in the reach was dropped against a kept box of its own tile that it lies on, which a
    /// page read whole never does.
    #[test]
    fn a_box_in_a_tiles_reach_is_not_dropped_for_a_box_of_the_same_tile() {
        // Tile 0 finds a line's last word (its centre left of the cut at 1240) and, lying on
        // it, a box centred right of the cut. Nothing of tile 1 is near.
        let own = Seen { tile: 0, ..upright(1180.0, 100.0, 1290.0, 130.0, true) };
        let reach = Seen { tile: 0, ..upright(1196.0, 100.0, 1300.0, 130.0, false) };
        assert!(same_word(&own.corners, &reach.corners));
        assert_eq!(kept(&[own, reach]), [true, true]);
        assert_eq!(kept(&[reach, own]), [true, true]);
        // Two boxes of one tile, both in its reach: both stay.
        let other = Seen { tile: 0, ..upright(1250.0, 100.0, 1330.0, 130.0, false) };
        let again = Seen { tile: 0, ..upright(1254.0, 100.0, 1334.0, 130.0, false) };
        assert_eq!(kept(&[other, again]), [true, true]);
        // The same box from another tile is still one word.
        assert_eq!(kept(&[own, Seen { tile: 2, ..reach }]), [true, false]);
    }

    /// A word only the tile reaching over the cut found was dropped, because its centre lies in
    /// the neighbour's cell: it is kept unless the neighbour found the same word.
    #[test]
    fn a_word_only_the_neighbouring_tile_found_is_kept() {
        // Alone in the overlap.
        assert_eq!(kept(&[upright(1250.0, 100.0, 1330.0, 130.0, false)]), [true]);
        // The owner found it too, a few pixels off: once.
        let both = [upright(1250.0, 100.0, 1330.0, 130.0, false), upright(1252.0, 99.0, 1333.0, 131.0, true)];
        assert_eq!(kept(&both), [false, true]);
        // The owner found other words, on the same line and on the lines above and below, their
        // padding running into this one: still kept.
        let neighbours = [
            upright(1250.0, 100.0, 1330.0, 130.0, false),
            upright(1160.0, 100.0, 1254.0, 130.0, true),
            upright(1326.0, 100.0, 1400.0, 130.0, true),
            upright(1250.0, 66.0, 1330.0, 104.0, true),
            upright(1250.0, 126.0, 1330.0, 160.0, true),
        ];
        assert_eq!(kept(&neighbours), [true; 5]);
    }

    /// What two tiles find of one word often differs in size, which is why the smaller box is
    /// the measure: a piece of a word cut by a tile's edge, one box where the owner has two,
    /// and two where it has one are all the owner's words again.
    #[test]
    fn a_piece_of_a_word_the_owner_has_whole_is_dropped() {
        let whole = upright(1300.0, 100.0, 1420.0, 130.0, true);
        // The other tile's crop ends at 1340: a third of the word, wholly within it.
        assert_eq!(kept(&[whole, upright(1301.0, 101.0, 1340.0, 129.0, false)]), [true, false]);
        // Two the owner has, one box here.
        let two = [upright(1200.0, 100.0, 1260.0, 130.0, true), upright(1266.0, 100.0, 1330.0, 130.0, true)];
        assert_eq!(kept(&[two[0], two[1], upright(1200.0, 100.0, 1330.0, 130.0, false)]), [true, true, false]);
        // One the owner has, two boxes here.
        let one = upright(1200.0, 100.0, 1330.0, 130.0, true);
        let halves = [upright(1200.0, 100.0, 1260.0, 130.0, false), upright(1266.0, 100.0, 1330.0, 130.0, false)];
        assert_eq!(kept(&[one, halves[0], halves[1]]), [true, false, false]);
        // Just under and just over half of the smaller box.
        let owner = upright(0.0, 0.0, 100.0, 10.0, true);
        assert_eq!(kept(&[owner, upright(51.0, 0.0, 151.0, 10.0, false)]), [true, true]);
        assert_eq!(kept(&[owner, upright(49.0, 0.0, 149.0, 10.0, false)]), [true, false]);
    }

    /// At the corner of the page's cuts two tiles reach into a third: of what both found of a
    /// word the third missed, the larger box is kept, whichever comes first.
    #[test]
    fn two_neighbours_finding_one_word_keep_it_once() {
        // Of two tiles, as the case is: `upright` gives every box no tile owns the same tile,
        // and two boxes of one tile are not compared.
        let (piece, whole) = (upright(1240.0, 1700.0, 1290.0, 1730.0, false), Seen { tile: 1, ..upright(1200.0, 1700.0, 1290.0, 1730.0, false) });
        assert_eq!(kept(&[piece, whole]), [false, true]);
        assert_eq!(kept(&[whole, piece]), [true, false]);
    }

    /// Text at an angle: the boxes themselves are compared, not their upright bounds, which
    /// overlap from line to line. Boxes without an area or with a corner that is no number
    /// match nothing, and those are dropped.
    #[test]
    fn slanted_and_broken_boxes() {
        // Two lines at 45°, 20 pixels thick and 25 apart, 200 long.
        let line = |shift: f32, owned: bool| {
            let (dx, dy) = (shift * -0.707, shift * 0.707);
            Seen { corners: [[dx, dy], [141.4 + dx, 141.4 + dy], [127.3 + dx, 155.5 + dy], [-14.1 + dx, 14.1 + dy]], tile: usize::from(owned), owned }
        };
        assert_eq!(kept(&[line(0.0, true), line(25.0, false)]), [true, true]);
        assert_eq!(kept(&[line(0.0, true), line(3.0, false)]), [true, false]);
        // The same box listed the other way round is the same word.
        let mut turned = line(3.0, false);
        turned.corners.reverse();
        assert_eq!(kept(&[line(0.0, true), turned]), [true, false]);
        let flat = upright(10.0, 10.0, 60.0, 10.0, false);
        assert_eq!(kept(&[upright(0.0, 0.0, 100.0, 20.0, true), flat]), [true, true]);
        let broken = Seen { corners: [[0.0, 0.0], [f32::NAN, 0.0], [10.0, 10.0], [0.0, f32::INFINITY]], tile: 0, owned: false };
        assert_eq!(kept(&[broken, upright(0.0, 0.0, 100.0, 20.0, true)]), [false, true]);
        assert!(kept(&[]).is_empty());
    }

    /// The rule of [`kept`] as it reads, with nothing of how [`kept`] goes about it: the boxes
    /// are decided in order (those their tile owns first, then the others; in each group the
    /// largest first, then by tile, then as found), and a box is dropped only when a kept box
    /// from a different tile is the same word. A box with a corner that is no number is kept
    /// when its tile owns it and dropped when not. What [`kept`] answers is measured against
    /// this.
    ///
    /// It used to be a copy of [`kept`]'s two loops from before boxes were filed by place, and
    /// so shared their mistake (the second loop let a box of the same tile count).
    fn kept_by_the_rule(seen: &[Seen]) -> Vec<bool> {
        let whole = |s: &Seen| s.corners.iter().flatten().all(|v| v.is_finite());
        let mut order: Vec<usize> = (0..seen.len()).filter(|&i| whole(&seen[i])).collect();
        order.sort_by(|&a, &b| {
            let (a, b) = (&seen[a], &seen[b]);
            b.owned.cmp(&a.owned).then(area(&b.corners).abs().total_cmp(&area(&a.corners).abs())).then(a.tile.cmp(&b.tile))
        });
        let mut keep: Vec<bool> = seen.iter().map(|s| s.owned && !whole(s)).collect();
        for at in order {
            let this = &seen[at];
            let dropped = seen.iter().zip(&keep).any(|(other, &kept)| kept && other.tile != this.tile && same_word(&this.corners, &other.corners));
            keep[at] = !dropped;
        }
        keep
    }

    /// Numbers that look random and are the same on every run (xorshift).
    struct Dice(u64);

    impl Dice {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        /// A number from 0 up to, not including, `n`.
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n.max(1)
        }

        /// A number from `lo` to `hi`.
        fn between(&mut self, lo: f32, hi: f32) -> f32 {
            lo + (hi - lo) * (self.below(10_001) as f32 / 10_000.0)
        }
    }

    /// The boxes four tiles might find on a page `side` pixels square: words of every size and
    /// at every angle, the same word again from another tile a little off, exactly the same
    /// box twice (the tie-breaks), boxes on one spot, boxes across the page, boxes without an
    /// area, far outside the page, and with corners that are no numbers.
    fn boxes(dice: &mut Dice, count: usize, side: f32) -> Vec<Seen> {
        let mut out: Vec<Seen> = Vec::new();
        while out.len() < count {
            let (tile, owned) = (dice.below(4) as usize, dice.below(3) > 0);
            let (x, y) = (dice.between(0.0, side), dice.between(0.0, side));
            let (w, h) = (dice.between(4.0, 120.0), dice.between(4.0, 40.0));
            let upright = |x: f32, y: f32, w: f32, h: f32| [[x, y], [x + w, y], [x + w, y + h], [x, y + h]];
            let corners = match dice.below(20) {
                // The word another tile found, moved and resized a little, or not at all.
                0..=5 if !out.is_empty() => {
                    let of = out[dice.below(out.len() as u64) as usize].corners;
                    let (dx, dy, grow) = match dice.below(3) {
                        0 => (0.0, 0.0, 1.0),
                        1 => (dice.between(-6.0, 6.0), dice.between(-3.0, 3.0), 1.0),
                        _ => (dice.between(-6.0, 6.0), dice.between(-3.0, 3.0), dice.between(0.4, 1.6)),
                    };
                    of.map(|[px, py]| [of[0][0] + (px - of[0][0]) * grow + dx, of[0][1] + (py - of[0][1]) * grow + dy])
                }
                // At an angle, its corners in either order.
                6 | 7 => {
                    let (sin, cos) = dice.between(0.0, 6.3).sin_cos();
                    let mut c = upright(0.0, 0.0, w, h).map(|[px, py]| [x + px * cos - py * sin, y + px * sin + py * cos]);
                    if dice.below(2) == 0 {
                        c.reverse();
                    }
                    c
                }
                // On one spot.
                8 => upright(side / 2.0 + dice.between(-2.0, 2.0), side / 2.0 + dice.between(-2.0, 2.0), w, h),
                // Across the page.
                9 => upright(dice.between(0.0, 50.0), y, side * dice.between(0.5, 1.0), h),
                10 => match dice.below(6) {
                    0 => upright(x, y, w, 0.0),
                    1 => upright(x, y, 0.0, 0.0),
                    2 => upright(x * 1e30, y, w, h),
                    3 => upright(x, y, f32::MAX, f32::MAX),
                    4 => [[x, y], [f32::NAN, y], [x + w, y + h], [x, y + h]],
                    _ => [[x, y], [x + w, y], [f32::INFINITY, y + h], [x, f32::NEG_INFINITY]],
                },
                _ => upright(x, y, w, h),
            };
            out.push(Seen { corners, tile, owned });
        }
        out
    }

    /// Filing the kept boxes by place changes no answer: on thousands of made-up pages, sparse
    /// and crowded, [`kept`] keeps exactly the boxes that comparing each box with every kept
    /// one keeps.
    #[test]
    fn boxes_filed_by_place_are_kept_as_when_all_are_compared() {
        let mut dice = Dice(0x9E37_79B9_7F4A_7C15);
        for round in 0..3000 {
            let count = dice.below(if round % 50 == 0 { 400 } else { 40 }) as usize;
            // From boxes piled on one another to boxes far apart.
            let side = [60.0, 300.0, 2500.0, 40_000.0][dice.below(4) as usize];
            let seen = boxes(&mut dice, count, side);
            assert_eq!(kept(&seen), kept_by_the_rule(&seen), "round {round}: {seen:?}");
        }
    }

    /// The words of a dense page, four tiles of `across` × `down` words each (30 × 12 pixels,
    /// a gap between them). The last two columns of the left tiles are the first two of the
    /// right ones, and so with the rows: every word there is found by two tiles or by all four.
    fn dense_page(across: usize, down: usize) -> Vec<Seen> {
        let mut seen = Vec::new();
        // Where the right and the lower tiles start, and the cuts, in the middle of the reach.
        let (left, top) = ((across - 2) as f32 * 40.0, (down - 2) as f32 * 20.0);
        let (cut_x, cut_y) = (left + 40.0, top + 20.0);
        for tile in 0..4 {
            let (right, lower) = (tile % 2 == 1, tile / 2 == 1);
            for row in 0..down {
                for column in 0..across {
                    let (x, y) = (column as f32 * 40.0 + if right { left } else { 0.0 }, row as f32 * 20.0 + if lower { top } else { 0.0 });
                    let owned = (x + 15.0 >= cut_x) == right && (y + 6.0 >= cut_y) == lower;
                    seen.push(Seen { corners: [[x, y], [x + 30.0, y], [x + 30.0, y + 12.0], [x, y + 12.0]], tile, owned });
                }
            }
        }
        seen
    }

    /// Merging what the tiles found costs a few comparisons a word, however many words the
    /// page has. Each word was compared with every word kept so far, the square of their
    /// number: 250 million comparisons for the 16,000 words of a page of small print, nearly
    /// all of them between words nowhere near each other.
    #[test]
    fn merging_the_tiles_of_a_dense_page_does_not_compare_every_pair() {
        let compared = |across: usize, down: usize| {
            let seen = dense_page(across, down);
            let (keep, compared) = kept_counting(&seen);
            // Comparing each box with every other is the square of their number.
            let (plainly, all_pairs) = (kept_by_the_rule(&seen), seen.len() * seen.len());
            assert_eq!(keep, plainly, "{across} × {down}");
            // Words in two tiles' reach are there twice and kept once.
            assert!(keep.iter().any(|k| !k) && keep.iter().filter(|k| **k).count() > seen.len() * 3 / 4, "{across} × {down}");
            (seen.len(), compared, all_pairs)
        };
        let (words, small, all_pairs) = compared(20, 20);
        assert_eq!(words, 1600);
        assert!(small <= 4 * words, "{small} comparisons for {words} words");
        assert!(all_pairs > 1000 * words, "comparing all pairs: {all_pairs}");
        // Ten times the words, ten times the comparisons (a hundred times, were it every pair).
        let (words, large, _) = compared(200, 20);
        assert_eq!(words, 16_000);
        assert!(large <= 4 * words && large <= 12 * small, "{large} comparisons for {words} words, {small} for a tenth of them");
    }

    #[test]
    fn crops_rows_of_pixels() {
        // 3 × 2 pixels, 2 bytes each.
        let px: Vec<u8> = (0..12).collect();
        assert_eq!(crop(&px, 3, 2, [1, 0, 3, 2]), Some(vec![2, 3, 4, 5, 8, 9, 10, 11]));
        assert_eq!(crop(&px, 3, 2, [0, 1, 1, 2]), Some(vec![6, 7]));
        // Outside the image, empty, or more rows than there are: no crop, no panic.
        assert_eq!(crop(&px, 3, 2, [2, 0, 4, 1]), None);
        assert_eq!(crop(&px, 3, 2, [1, 1, 1, 2]), None);
        assert_eq!(crop(&px, 3, 2, [0, 1, 3, 3]), None);
        assert_eq!(crop(&px, u32::MAX, usize::MAX, [0, 1, u32::MAX, 2]), None);
    }
}
