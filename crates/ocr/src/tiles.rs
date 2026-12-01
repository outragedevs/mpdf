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
    let bounds = |c: &[[f32; 2]; 4], axis: usize| c.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), p| (lo.min(p[axis]), hi.max(p[axis])));
    let apart = (0..2).any(|axis| {
        let ((a0, a1), (b0, b1)) = (bounds(a, axis), bounds(b, axis));
        a1 < b0 || b1 < a0
    });
    smaller > 0.0 && !apart && shared(a, b) >= SAME_WORD * smaller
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
/// word. Of two candidates for one word (two tiles reach into a third at a corner of the
/// page's cuts) the larger is kept. A candidate with a corner that is no number is dropped.
pub(crate) fn kept(seen: &[Seen]) -> Vec<bool> {
    // Largest first, then by tile; the sort is stable, so the boxes of one size that one tile
    // found stay in the order of `seen`.
    let largest_first = |owned: bool| {
        let mut boxes: Vec<(usize, &Seen)> =
            seen.iter().enumerate().filter(|(_, s)| s.owned == owned && s.corners.iter().flatten().all(|v| v.is_finite())).collect();
        boxes.sort_by(|a, b| area(&b.1.corners).abs().total_cmp(&area(&a.1.corners).abs()).then(a.1.tile.cmp(&b.1.tile)));
        boxes
    };
    // An owned box with a corner that is no number is the same word as nothing, and is kept as
    // it was: the lines formed from the words leave it out.
    let mut keep: Vec<bool> = seen.iter().map(|s| s.owned && !s.corners.iter().flatten().all(|v| v.is_finite())).collect();
    for (at, owned) in largest_first(true) {
        let known = seen.iter().zip(&keep).any(|(other, &kept)| kept && other.tile != owned.tile && same_word(&owned.corners, &other.corners));
        if let (false, Some(keep)) = (known, keep.get_mut(at)) {
            *keep = true;
        }
    }
    for (at, candidate) in largest_first(false) {
        let known = seen.iter().zip(&keep).any(|(other, &kept)| kept && same_word(&candidate.corners, &other.corners));
        if let (false, Some(keep)) = (known, keep.get_mut(at)) {
            *keep = true;
        }
    }
    keep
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
        let (piece, whole) = (upright(1240.0, 1700.0, 1290.0, 1730.0, false), upright(1200.0, 1700.0, 1290.0, 1730.0, false));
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
