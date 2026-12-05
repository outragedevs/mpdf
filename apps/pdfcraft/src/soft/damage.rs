//! Which parts of the window changed since the last frame.
//!
//! egui draws the whole window every frame, and a GPU does just that. Drawn on the processor and
//! sent over Remote Desktop, a frame costs what its changed pixels cost, so only those are drawn
//! and presented: a caret that blinks is a few hundred pixels, and scrolling a page leaves the
//! toolbars and panels alone.
//!
//! The window is cut into tiles of [`TILE`] pixels. Every triangle of a frame adds its hash to the
//! tiles it may touch, in drawing order; a tile whose sum differs from the last frame's is redrawn.
//! Anything that changes a pixel changes a triangle over it (a position, a colour, a texture
//! coordinate, the texture's contents, the clip rectangle), so a tile that hashes the same looks
//! the same. The other way round a tile may be redrawn for nothing, which only costs time.
//!
//! Inside a [`ScrollRegion`] (the pages, while they scroll) the tiles sit on a grid anchored to
//! the content rather than to the window, and what is drawn there is hashed in the content's own
//! coordinates. A content tile that was on screen in the last frame and hashes the same holds the
//! same pixels, only moved by how far the content scrolled; a tile that scrolled in has no hash
//! from the last frame and is drawn. What floats over the region without scrolling with it (a
//! tooltip, a menu) is hashed together with the scroll offset, so content moving under it is
//! drawn again.

use super::raster::PixelRect;

/// A part of the window whose pixels moved since the last frame, as when pages scroll: `rect` in
/// the window's pixels, and how far its content is scrolled, in pixels. Window pixel `p` inside
/// `rect` shows content pixel `p - rect.min + offset`, so two frames' offsets differ by exactly
/// how far the content moved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ScrollRegion {
    pub rect: PixelRect,
    pub offset: [i32; 2],
}

/// A rectangle in content coordinates, in pixels: wide enough for any offset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ContentRect {
    pub x0: i64,
    pub y0: i64,
    pub x1: i64,
    pub y1: i64,
}

impl ContentRect {
    pub(crate) const fn new(x0: i64, y0: i64, x1: i64, y1: i64) -> Self {
        Self { x0, y0, x1, y1 }
    }

    pub(crate) const fn is_empty(self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    pub(crate) fn intersect(self, other: Self) -> Self {
        Self { x0: self.x0.max(other.x0), y0: self.y0.max(other.y0), x1: self.x1.min(other.x1), y1: self.y1.min(other.y1) }
    }

    /// Whether every pixel of `other` is in `self`; an empty `other` always is.
    fn contains(self, other: Self) -> bool {
        other.is_empty() || (self.x0 <= other.x0 && self.y0 <= other.y0 && other.x1 <= self.x1 && other.y1 <= self.y1)
    }
}

impl ScrollRegion {
    /// The region a page view published: `viewport` in points at `scale` pixels per point, with
    /// its origin at `(viewport.min * scale).round()` per axis and the content scrolled by
    /// `offset_px` from there, clipped to a window of `window` (width, height) pixels. `None`
    /// when nothing of it is in the window or the numbers are out of range.
    pub(crate) fn from_shift(viewport: egui::Rect, offset_px: [i32; 2], scale: f32, window: (usize, usize)) -> Option<Self> {
        let pixel = |v: f32| -> Option<i32> {
            let v = (v * scale).round();
            // Only what an `i32` holds exactly; anything bigger is no real window.
            (v.is_finite() && v.abs() < 1.0e9).then_some(v as i32)
        };
        if !(scale.is_finite() && scale > 0.0) {
            return None;
        }
        let whole = PixelRect::new(pixel(viewport.min.x)?, pixel(viewport.min.y)?, pixel(viewport.max.x)?, pixel(viewport.max.y)?);
        let window = PixelRect::new(0, 0, i32::try_from(window.0).unwrap_or(i32::MAX), i32::try_from(window.1).unwrap_or(i32::MAX));
        Self { rect: whole, offset: offset_px }.within(window)
    }

    /// The part of the region inside `window`, with the offset counted from its new origin.
    /// `None` when nothing is left or the offset would not fit.
    pub(crate) fn within(self, window: PixelRect) -> Option<Self> {
        let rect = self.rect.intersect(window);
        if rect.is_empty() {
            return None;
        }
        let x = self.offset[0].checked_add(rect.x0.checked_sub(self.rect.x0)?)?;
        let y = self.offset[1].checked_add(rect.y0.checked_sub(self.rect.y0)?)?;
        Some(Self { rect, offset: [x, y] })
    }

    /// What is added to a window pixel inside the region to give its content pixel.
    pub(crate) fn to_content(self) -> [i64; 2] {
        [i64::from(self.offset[0]) - i64::from(self.rect.x0), i64::from(self.offset[1]) - i64::from(self.rect.y0)]
    }

    /// `rect` (window pixels) in content coordinates.
    pub(crate) fn content_of(self, rect: PixelRect) -> ContentRect {
        let [dx, dy] = self.to_content();
        ContentRect::new(i64::from(rect.x0) + dx, i64::from(rect.y0) + dy, i64::from(rect.x1) + dx, i64::from(rect.y1) + dy)
    }

    /// `rect` (content coordinates) in window pixels, clamped to what an `i32` holds.
    pub(crate) fn screen_of(self, rect: ContentRect) -> PixelRect {
        let [dx, dy] = self.to_content();
        let pixel = |v: i64| i32::try_from(v).unwrap_or(if v < 0 { i32::MIN } else { i32::MAX });
        PixelRect::new(pixel(rect.x0 - dx), pixel(rect.y0 - dy), pixel(rect.x1 - dx), pixel(rect.y1 - dy))
    }

    /// The content the region shows, in content coordinates.
    fn visible(self) -> ContentRect {
        self.content_of(self.rect)
    }
}

/// Side of a tile, in pixels.
pub(crate) const TILE: i32 = 64;

/// More rectangles than this to redraw are merged into the one that holds them all: each is a
/// pass over the frame's meshes.
const MAX_RECTS: usize = 12;

/// Marks a content tile as wholly under a plain fill that does not scroll (`Damage::add_covering`).
const UNIFORM: u64 = 0x5EED_F111_0000_0001;

/// The tiles of a scroll region, anchored to its content.
struct RegionGrid {
    region: ScrollRegion,
    /// The content tile (column, row) of the grid's first tile.
    first: [i64; 2],
    columns: usize,
    rows: usize,
    hashes: Vec<u64>,
}

/// The tile `v` (content pixels) is in.
fn tile_of(v: i64) -> i64 {
    v.div_euclid(i64::from(TILE))
}

impl RegionGrid {
    /// The tiles `region` shows, each starting from `seed`.
    fn new(region: ScrollRegion, seed: u64) -> Self {
        let visible = region.visible();
        let first = [tile_of(visible.x0), tile_of(visible.y0)];
        // The region is no larger than the window, so the counts are small.
        let count = |from: i64, last: i64| usize::try_from(last - from + 1).unwrap_or(0);
        let columns = count(first[0], tile_of(visible.x1 - 1));
        let rows = count(first[1], tile_of(visible.y1 - 1));
        Self { region, first, columns, rows, hashes: vec![seed; columns.saturating_mul(rows)] }
    }

    /// The content pixels of tile (`column`, `row`) of the grid.
    fn tile_box(&self, column: usize, row: usize) -> ContentRect {
        let x = (self.first[0] + i64::try_from(column).unwrap_or(0)) * i64::from(TILE);
        let y = (self.first[1] + i64::try_from(row).unwrap_or(0)) * i64::from(TILE);
        ContentRect::new(x, y, x + i64::from(TILE), y + i64::from(TILE))
    }

    /// The hash of the content tile (`x`, `y`), if the grid holds it.
    fn hash(&self, x: i64, y: i64) -> Option<u64> {
        let column = usize::try_from(x.checked_sub(self.first[0])?).ok().filter(|c| *c < self.columns)?;
        let row = usize::try_from(y.checked_sub(self.first[1])?).ok().filter(|r| *r < self.rows)?;
        self.hashes.get(row.checked_mul(self.columns)?.checked_add(column)?).copied()
    }

    /// Folds `hash` into the tiles `area` (content pixels) touches, `per_tile` giving what each
    /// tile gets.
    fn add(&mut self, area: ContentRect, mut per_tile: impl FnMut(ContentRect) -> u64) {
        let area = area.intersect(self.region.visible());
        if area.is_empty() {
            return;
        }
        let index = |v: i64, first: i64| usize::try_from(tile_of(v) - first).unwrap_or(0);
        let (first_column, last_column) = (index(area.x0, self.first[0]), index(area.x1 - 1, self.first[0]));
        for row in index(area.y0, self.first[1])..=index(area.y1 - 1, self.first[1]) {
            for column in first_column..=last_column {
                let tile = self.tile_box(column, row);
                let value = per_tile(tile);
                if let Some(hash) = row.checked_mul(self.columns).and_then(|at| at.checked_add(column)).and_then(|at| self.hashes.get_mut(at)) {
                    *hash = mix(*hash, value);
                }
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct Damage {
    width: i32,
    height: i32,
    columns: usize,
    rows: usize,
    /// The last frame's tile hashes; empty when everything must be redrawn.
    previous: Vec<u64>,
    current: Vec<u64>,
    /// This frame's scroll region and its tiles.
    region: Option<RegionGrid>,
    /// The last frame's, when this frame's region is the same rectangle.
    last_region: Option<RegionGrid>,
    /// Window pixels redrawn whatever their tiles hash: where the last frame's region was, when
    /// this frame has none there. Its tiles left out what the region drew.
    forced: Option<PixelRect>,
}

/// Folds `value` into `hash`. The order matters, as the order of drawing does.
#[inline]
pub(crate) fn mix(hash: u64, value: u64) -> u64 {
    (hash.rotate_left(5) ^ value).wrapping_mul(0x517c_c1b7_2722_0a95)
}

/// `hash` with a content rectangle folded in.
fn mix_rect(hash: u64, rect: ContentRect) -> u64 {
    [rect.x0, rect.y0, rect.x1, rect.y1].into_iter().fold(hash, |hash, v| mix(hash, v as u64))
}

impl Damage {
    /// Starts a frame of `width` × `height` pixels. `seed` is what the whole frame depends on
    /// (the background colour, the scale); `region` is where content scrolls this frame.
    pub(crate) fn begin(&mut self, width: usize, height: usize, seed: u64, region: Option<ScrollRegion>) {
        let (width, height) = (i32::try_from(width).unwrap_or(i32::MAX), i32::try_from(height).unwrap_or(i32::MAX));
        if (width, height) != (self.width, self.height) {
            self.previous.clear();
            self.last_region = None;
        }
        (self.width, self.height) = (width, height);
        self.columns = usize::try_from((width.saturating_add(TILE - 1)) / TILE).unwrap_or(0);
        self.rows = usize::try_from((height.saturating_add(TILE - 1)) / TILE).unwrap_or(0);
        self.current.clear();
        self.current.resize(self.columns.saturating_mul(self.rows), seed);
        let region = region.and_then(|region| region.within(PixelRect::new(0, 0, width, height)));
        // Another rectangle, or none: the last frame's content tiles say nothing about this one,
        // and the window's tiles where the old region was never saw what it drew.
        if let Some(last) = self.last_region.take_if(|last| region.is_none_or(|region| region.rect != last.region.rect)) {
            self.forced = Some(self.forced.map_or(last.region.rect, |forced| forced.union(last.region.rect)));
        }
        self.region = region.map(|region| RegionGrid::new(region, seed));
    }

    /// The next frame redraws everything: the pixels kept from the last one are gone or stale.
    pub(crate) fn invalidate(&mut self) {
        self.previous.clear();
        self.last_region = None;
    }

    /// This frame's scroll region, inside the window.
    pub(crate) fn region(&self) -> Option<ScrollRegion> {
        self.region.as_ref().map(|grid| grid.region)
    }

    /// How far the region's content moved since the last frame, in pixels (right and up are
    /// positive, as the offset grows when content scrolls up): `None` when the last frame had no
    /// region there.
    pub(crate) fn region_shift(&self) -> Option<[i64; 2]> {
        let (now, last) = (self.region.as_ref()?.region.offset, self.last_region.as_ref()?.region.offset);
        Some([i64::from(now[0]) - i64::from(last[0]), i64::from(now[1]) - i64::from(last[1])])
    }

    /// The region is drawn whole this frame: what the buffer holds there is not the last frame's
    /// content tiles where this frame expects them.
    pub(crate) fn forget_region(&mut self) {
        self.last_region = None;
    }

    /// Something with the hash `hash` is drawn within `area` (window pixels), not scrolling with
    /// the region's content. Over the region it marks the content tiles under it too, together
    /// with the scroll offset: content moving under it changes what those tiles show.
    #[cfg(test)]
    pub(crate) fn add(&mut self, area: PixelRect, hash: u64) {
        self.add_covering(area, hash, None);
    }

    /// As [`add`](Self::add), for something that paints every pixel of `uniform` (window pixels)
    /// alike, such as a plain fill behind the region's content. A content tile whose part on
    /// screen lies inside `uniform` shows the same of it wherever the content scrolled, so it is
    /// marked without the scroll offset; only tiles across its edges are marked with it.
    pub(crate) fn add_covering(&mut self, area: PixelRect, hash: u64, uniform: Option<PixelRect>) {
        let area = area.intersect(PixelRect::new(0, 0, self.width, self.height));
        if area.is_empty() {
            return;
        }
        let tile = |v: i32| usize::try_from(v / TILE).unwrap_or(0);
        let (first_column, last_column) = (tile(area.x0), tile(area.x1 - 1));
        for row in tile(area.y0)..=tile(area.y1 - 1) {
            let start = row.saturating_mul(self.columns);
            let Some(tiles) = self.current.get_mut(start.saturating_add(first_column)..=start.saturating_add(last_column)) else { continue };
            for tile in tiles {
                *tile = mix(*tile, hash);
            }
        }
        if let Some(grid) = self.region.as_mut() {
            let region = grid.region;
            let over = area.intersect(region.rect);
            if !over.is_empty() {
                let moving = mix(mix(hash, u64::from(region.offset[0] as u32)), u64::from(region.offset[1] as u32));
                // Told apart from every offset's mark, so a tile covered now and one half covered
                // in the last frame never compare equal.
                let still = mix(hash, UNIFORM);
                grid.add(region.content_of(over), |tile| {
                    let shown = region.screen_of(tile).intersect(region.rect);
                    if uniform.is_some_and(|cover| !shown.is_empty() && cover.intersect(shown) == shown) { still } else { moving }
                });
            }
        }
    }

    /// Something with the hash `hash`, worked out from its content coordinates, is drawn within
    /// `area` (content pixels) of the scroll region. `clip` is its clip rectangle in content
    /// coordinates, or `None` when it is the region's own: what a tile shows of it then changes
    /// only with what of the tile is on screen, which [`finish`](Self::finish) looks at anyway.
    pub(crate) fn add_content(&mut self, area: ContentRect, hash: u64, clip: Option<ContentRect>) {
        if let Some(grid) = self.region.as_mut() {
            grid.add(area, |tile| clip.map_or(hash, |clip| mix_rect(hash, clip.intersect(tile))));
        }
    }

    /// Ends the frame: the rectangles to redraw, which don't overlap. Empty when nothing changed.
    pub(crate) fn finish(&mut self) -> Vec<PixelRect> {
        let everything = self.previous.len() != self.current.len();
        let forced = self.forced.take().map(|rect| rect.intersect(PixelRect::new(0, 0, self.width, self.height)));
        let region = self.region.as_ref().map(|grid| grid.region.rect);
        let mut rects: Vec<PixelRect> = Vec::new();
        // Rectangles that reach the row above, to grow down while the row below has the same run.
        let mut open: Vec<usize> = Vec::new();
        for row in 0..self.rows {
            let (y0, y1) = (self.edge(row, self.height), self.edge(row + 1, self.height));
            let runs: Vec<PixelRect> = self
                .runs(row, everything, forced)
                .into_iter()
                .map(|(first, end)| PixelRect::new(self.edge(first, self.width), y0, self.edge(end, self.width), y1))
                .collect();
            grow(&mut rects, &mut open, runs);
        }
        // The region's own tiles draw what is inside it.
        if let Some(region) = region {
            rects = rects.into_iter().flat_map(|rect| subtract(rect, region)).collect();
        }
        rects.extend(self.region_rects());
        core::mem::swap(&mut self.previous, &mut self.current);
        self.last_region = self.region.take();
        if rects.len() > MAX_RECTS {
            let all = rects.iter().fold(PixelRect::default(), |all, rect| all.union(*rect));
            return vec![all];
        }
        rects
    }

    /// The parts of the region to redraw: the content tiles that hash differently from the last
    /// frame, that it didn't have, or of which more is on screen now than then.
    fn region_rects(&self) -> Vec<PixelRect> {
        let Some(grid) = self.region.as_ref() else { return Vec::new() };
        let (region, visible) = (grid.region, grid.region.visible());
        let last = self.last_region.as_ref();
        let changed = |column: usize, row: usize| {
            let Some(last) = last else { return true };
            let tile = grid.tile_box(column, row);
            let now = grid.hashes.get(row.saturating_mul(grid.columns).saturating_add(column)).copied();
            let then = last.hash(tile_of(tile.x0), tile_of(tile.y0));
            then.is_none() || now != then || !last.region.visible().intersect(tile).contains(visible.intersect(tile))
        };
        let mut rects = Vec::new();
        let mut open = Vec::new();
        for row in 0..grid.rows {
            let mut runs = Vec::new();
            let mut first = None;
            for column in 0..=grid.columns {
                match (column < grid.columns && changed(column, row), first) {
                    (true, None) => first = Some(column),
                    (false, Some(from)) => {
                        let (left, right) = (grid.tile_box(from, row), grid.tile_box(column.saturating_sub(1), row));
                        let content = ContentRect::new(left.x0, left.y0, right.x1, right.y1).intersect(visible);
                        runs.push(region.screen_of(content).intersect(region.rect));
                        first = None;
                    }
                    _ => {}
                }
            }
            grow(&mut rects, &mut open, runs);
        }
        rects
    }

    /// The runs of changed tiles in `row`, as `first..end` columns. Tiles over `forced` count as
    /// changed.
    fn runs(&self, row: usize, everything: bool, forced: Option<PixelRect>) -> Vec<(usize, usize)> {
        let start = row.saturating_mul(self.columns);
        let row_y = (self.edge(row, self.height), self.edge(row + 1, self.height));
        let forced_at = |column: usize| {
            forced.is_some_and(|forced| {
                let tile = PixelRect::new(self.edge(column, self.width), row_y.0, self.edge(column + 1, self.width), row_y.1);
                !tile.intersect(forced).is_empty()
            })
        };
        let changed = |column: usize| everything || forced_at(column) || self.previous.get(start + column) != self.current.get(start + column);
        let mut runs = Vec::new();
        let mut first = None;
        for column in 0..self.columns {
            match (changed(column), first) {
                (true, None) => first = Some(column),
                (false, Some(from)) => {
                    runs.push((from, column));
                    first = None;
                }
                _ => {}
            }
        }
        if let Some(from) = first {
            runs.push((from, self.columns));
        }
        runs
    }

    /// The pixel where tile number `tile` starts, no further than `limit`.
    fn edge(&self, tile: usize, limit: i32) -> i32 {
        i32::try_from(tile).unwrap_or(i32::MAX).saturating_mul(TILE).min(limit)
    }
}

/// Adds one row's rectangles (`row`, left to right, all of the same height) to `rects`, each
/// growing a rectangle of the row above with the same sides instead where there is one. `open`
/// holds the rectangles that reach the row above, and then those that reach this one.
fn grow(rects: &mut Vec<PixelRect>, open: &mut Vec<usize>, row: Vec<PixelRect>) {
    let mut still_open = Vec::new();
    for rect in row {
        if rect.is_empty() {
            continue;
        }
        let above = open.iter().copied().find(|at| rects.get(*at).is_some_and(|r| r.x0 == rect.x0 && r.x1 == rect.x1 && r.y1 == rect.y0));
        match above.and_then(|at| rects.get_mut(at).map(|grown| (at, grown))) {
            Some((at, grown)) => {
                grown.y1 = rect.y1;
                still_open.push(at);
            }
            None => {
                still_open.push(rects.len());
                rects.push(rect);
            }
        }
    }
    *open = still_open;
}

/// The parts of `rect` outside `hole`: up to four rectangles that don't overlap.
fn subtract(rect: PixelRect, hole: PixelRect) -> Vec<PixelRect> {
    let inside = rect.intersect(hole);
    if inside.is_empty() {
        return vec![rect];
    }
    [
        PixelRect::new(rect.x0, rect.y0, rect.x1, inside.y0),
        PixelRect::new(rect.x0, inside.y0, inside.x0, inside.y1),
        PixelRect::new(inside.x1, inside.y0, rect.x1, inside.y1),
        PixelRect::new(rect.x0, inside.y1, rect.x1, rect.y1),
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect()
}

/// The pixels in `rect`; 0 for an empty one.
pub(crate) fn area(rect: PixelRect) -> u64 {
    if rect.is_empty() {
        return 0;
    }
    u64::from(rect.x1.abs_diff(rect.x0)).saturating_mul(u64::from(rect.y1.abs_diff(rect.y0)))
}

/// What a frame hands to the system: the one rectangle holding everything it redrew (`redrawn`)
/// and what Windows asked to have shown again (`exposed`), clipped to `window`. `None` when that is
/// empty; the window then keeps its picture, and a window without pixels is never presented.
///
/// One rectangle rather than many: upstream presented each redrawn rectangle on its own, which is a
/// copy to the window per rectangle, and a frame shown in parts tears.
pub(crate) fn present_bounds(redrawn: &[PixelRect], exposed: Option<PixelRect>, window: PixelRect) -> Option<PixelRect> {
    let all = redrawn.iter().copied().chain(exposed).fold(PixelRect::default(), PixelRect::union);
    let presented = all.intersect(window);
    (!presented.is_empty()).then_some(presented)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(damage: &mut Damage, marks: &[(PixelRect, u64)]) -> Vec<PixelRect> {
        damage.begin(640, 320, 7, None);
        for (area, hash) in marks {
            damage.add(*area, *hash);
        }
        damage.finish()
    }

    #[test]
    fn the_first_frame_and_a_resized_one_redraw_everything() {
        let mut damage = Damage::default();
        assert_eq!(frame(&mut damage, &[]), vec![PixelRect::new(0, 0, 640, 320)]);
        assert_eq!(frame(&mut damage, &[]), vec![], "the same frame again changes nothing");
        damage.begin(700, 320, 7, None);
        assert_eq!(damage.finish(), vec![PixelRect::new(0, 0, 700, 320)], "the last tile ends at the window's edge");
        // The same size, and the same frame twice: only the lost pixels make it a whole redraw.
        frame(&mut damage, &[]);
        assert_eq!(frame(&mut damage, &[]), vec![]);
        damage.invalidate();
        assert_eq!(frame(&mut damage, &[]), vec![PixelRect::new(0, 0, 640, 320)], "pixels the system lost are all redrawn");
    }

    #[test]
    fn only_the_tiles_under_what_changed_are_redrawn() {
        let mut damage = Damage::default();
        let caret = PixelRect::new(70, 70, 72, 90);
        let page = PixelRect::new(128, 64, 512, 320);
        frame(&mut damage, &[(page, 1)]);
        assert_eq!(frame(&mut damage, &[(page, 1), (caret, 9)]), vec![PixelRect::new(64, 64, 128, 128)], "the caret's tile");
        assert_eq!(frame(&mut damage, &[(page, 1)]), vec![PixelRect::new(64, 64, 128, 128)], "and again when it goes");
        assert_eq!(frame(&mut damage, &[(page, 2)]), vec![PixelRect::new(128, 64, 512, 320)], "a scrolled page is one rectangle");
    }

    #[test]
    fn the_order_of_drawing_is_part_of_the_picture() {
        let mut damage = Damage::default();
        let area = PixelRect::new(0, 0, 10, 10);
        frame(&mut damage, &[(area, 1), (area, 2)]);
        assert_eq!(frame(&mut damage, &[(area, 2), (area, 1)]), vec![PixelRect::new(0, 0, 64, 64)]);
    }

    #[test]
    fn scattered_changes_become_one_rectangle_and_nothing_outside_the_window_counts() {
        let mut damage = Damage::default();
        frame(&mut damage, &[]);
        let dots: Vec<(PixelRect, u64)> =
            (0..5).flat_map(|row| (0..5).map(move |column| (PixelRect::new(column * 128, row * 128, column * 128 + 1, row * 128 + 1), 3))).collect();
        assert_eq!(frame(&mut damage, &dots), vec![PixelRect::new(0, 0, 576, 320)], "more than the limit: their bounding rectangle");
        frame(&mut damage, &[]);
        assert_eq!(frame(&mut damage, &[(PixelRect::new(-500, -500, -1, -1), 5), (PixelRect::new(640, 0, 900, 10), 5)]), vec![]);
        assert_eq!(frame(&mut damage, &[(PixelRect::new(i32::MIN, 0, i32::MAX, 1), 5)]), vec![PixelRect::new(0, 0, 640, 64)]);
    }

    #[test]
    fn one_rectangle_holds_everything_redrawn_and_exposed() {
        let w = PixelRect::new(0, 0, 100, 100);
        let r = |a, b, c, d| PixelRect::new(a, b, c, d);
        assert_eq!(present_bounds(&[r(0, 0, 10, 10), r(50, 60, 70, 80)], None, w), Some(r(0, 0, 70, 80)));
        assert_eq!(present_bounds(&[], Some(r(90, 90, 120, 120)), w), Some(r(90, 90, 100, 100)));
        assert_eq!(present_bounds(&[], None, w), None);
    }

    #[test]
    fn the_area_of_a_rectangle_is_its_pixels() {
        assert_eq!(area(PixelRect::new(2, 3, 12, 8)), 50);
        assert_eq!(area(PixelRect::new(5, 5, 5, 9)), 0);
    }

    #[test]
    fn nothing_is_presented_for_a_window_without_pixels() {
        let empty = PixelRect::new(0, 0, 0, 0);
        assert_eq!(present_bounds(&[PixelRect::new(0, 0, 10, 10)], Some(PixelRect::new(5, 5, 9, 9)), empty), None);
    }

    /// The window of the region tests: 640 × 320, the region below a 64-pixel toolbar.
    const REGION: PixelRect = PixelRect::new(0, 64, 640, 320);

    fn scrolled(y: i32) -> Option<ScrollRegion> {
        Some(ScrollRegion { rect: REGION, offset: [0, y] })
    }

    /// Lines of content every 50 pixels, 30 high, the same content whatever the offset.
    fn lines(damage: &mut Damage, moved: Option<(usize, i64)>) {
        for line in 0..40_i64 {
            let shift = moved.filter(|(at, _)| *at as i64 == line).map_or(0, |(_, by)| by);
            let y = line * 50 + shift;
            // Hashed from where it is in the content, as `mark_content` hashes a mesh.
            damage.add_content(ContentRect::new(10, y, 600, y + 30), mix(line as u64, y as u64), None);
        }
    }

    fn region_frame(damage: &mut Damage, region: Option<ScrollRegion>, content: impl FnOnce(&mut Damage)) -> Vec<PixelRect> {
        damage.begin(640, 320, 7, region);
        content(damage);
        damage.finish()
    }

    fn covers(rects: &[PixelRect], rect: PixelRect) -> bool {
        rects.iter().any(|r| !r.intersect(rect).is_empty())
    }

    #[test]
    fn a_pure_scroll_redraws_only_what_scrolled_in_and_the_edge_tiles() {
        let mut damage = Damage::default();
        let first = region_frame(&mut damage, scrolled(0), |d| lines(d, None));
        assert_eq!(first.iter().map(|r| area(*r)).sum::<u64>(), 640 * 320, "the first frame is drawn whole: {first:?}");
        assert_eq!(region_frame(&mut damage, scrolled(0), |d| lines(d, None)), vec![], "nothing moved");
        let rects = region_frame(&mut damage, scrolled(40), |d| lines(d, None));
        let painted: u64 = rects.iter().map(|r| area(*r)).sum();
        assert!(painted <= (40 + 2 * TILE as u64) * 640, "{rects:?}");
        assert!(rects.iter().all(|r| r.intersect(REGION) == *r), "only inside the region: {rects:?}");
        assert!(covers(&rects, PixelRect::new(0, 280, 640, 320)), "the strip that scrolled in: {rects:?}");
        assert!(!covers(&rects, PixelRect::new(0, 128, 640, 256)), "content kept from the last frame: {rects:?}");
        // Scrolling back: the strip at the top.
        let rects = region_frame(&mut damage, scrolled(13), |d| lines(d, None));
        assert!(covers(&rects, PixelRect::new(0, 64, 640, 91)) && !covers(&rects, PixelRect::new(0, 128, 640, 256)), "{rects:?}");
    }

    #[test]
    fn content_that_lands_a_pixel_off_a_pure_shift_is_redrawn() {
        let mut damage = Damage::default();
        region_frame(&mut damage, scrolled(0), |d| lines(d, None));
        // Line 4 (content 200..230, on screen at 224..254 after the scroll) is drawn a pixel lower.
        let rects = region_frame(&mut damage, scrolled(40), |d| lines(d, Some((4, 1))));
        assert!(rects.iter().any(|r| r.intersect(PixelRect::new(10, 225, 600, 255)) == PixelRect::new(10, 225, 600, 255)), "{rects:?}");
        assert!(!covers(&rects, PixelRect::new(0, 100, 640, 210)), "the rest is kept: {rects:?}");
    }

    #[test]
    fn content_tiles_scrolled_into_view_are_drawn_even_when_empty() {
        let mut damage = Damage::default();
        // Content 10..266 shows, the last tile (256..320) only in part; then 40..296, more of it.
        region_frame(&mut damage, scrolled(10), |_| {});
        let rects = region_frame(&mut damage, scrolled(40), |_| {});
        let strip = PixelRect::new(0, 290, 640, 320);
        assert!(rects.iter().any(|r| r.intersect(strip) == strip), "{rects:?}");
        assert!(!covers(&rects, PixelRect::new(0, 64, 640, 256)), "{rects:?}");
    }

    #[test]
    fn what_floats_over_the_region_is_redrawn_when_content_moves_under_it() {
        let tooltip = PixelRect::new(100, 150, 300, 170);
        let mut damage = Damage::default();
        let with_tooltip = |d: &mut Damage| {
            lines(d, None);
            d.add(tooltip, 55);
        };
        region_frame(&mut damage, scrolled(0), with_tooltip);
        assert_eq!(region_frame(&mut damage, scrolled(0), with_tooltip), vec![], "the same frame again");
        let rects = region_frame(&mut damage, scrolled(40), with_tooltip);
        assert!(rects.iter().any(|r| r.intersect(tooltip) == tooltip), "under the tooltip: {rects:?}");
        assert!(!covers(&rects, PixelRect::new(0, 224, 640, 270)), "{rects:?}");
        let rects = region_frame(&mut damage, scrolled(40), lines_only);
        assert!(rects.iter().any(|r| r.intersect(tooltip) == tooltip), "where it was, once it goes: {rects:?}");
    }

    fn lines_only(damage: &mut Damage) {
        lines(damage, None);
    }

    #[test]
    fn a_region_that_ends_or_moves_redraws_where_it_was() {
        let mut damage = Damage::default();
        region_frame(&mut damage, scrolled(0), lines_only);
        // The region's meshes drew in its rectangle, which the window's tiles never saw.
        let rects = region_frame(&mut damage, None, |_| {});
        let painted: u64 = rects.iter().map(|r| area(*r)).sum();
        assert!(painted >= area(REGION) && rects.iter().all(|r| r.intersect(REGION) == *r || r.y1 <= 128), "{rects:?}");
        region_frame(&mut damage, scrolled(0), lines_only);
        let moved = Some(ScrollRegion { rect: PixelRect::new(0, 100, 640, 320), offset: [0, 0] });
        let rects = region_frame(&mut damage, moved, lines_only);
        assert!(rects.iter().map(|r| area(*r)).sum::<u64>() >= area(REGION), "the old rectangle and the new: {rects:?}");
        assert_eq!(damage.region_shift(), None, "nothing to shift from another rectangle");
    }

    #[test]
    fn forgetting_the_region_draws_it_whole() {
        let mut damage = Damage::default();
        region_frame(&mut damage, scrolled(0), lines_only);
        damage.begin(640, 320, 7, scrolled(40));
        assert_eq!(damage.region_shift(), Some([0, 40]), "measured against the frame before");
        damage.forget_region();
        assert_eq!(damage.region_shift(), None);
        lines(&mut damage, None);
        assert_eq!(damage.finish(), vec![REGION]);
    }

    #[test]
    fn a_published_viewport_becomes_the_region_in_window_pixels() {
        // 134 points at 1.25 is pixel 167.5, counted as 168.
        let viewport = egui::Rect::from_min_max(egui::pos2(0.0, 134.0), egui::pos2(400.0, 600.0));
        let region = ScrollRegion::from_shift(viewport, [0, 65], 1.25, (800, 600));
        assert_eq!(region, Some(ScrollRegion { rect: PixelRect::new(0, 168, 500, 600), offset: [0, 65] }), "clipped to the window");
        // Starting above the window: the offset is counted from the window's edge.
        let above = egui::Rect::from_min_max(egui::pos2(0.0, -20.0), egui::pos2(100.0, 100.0));
        assert_eq!(
            ScrollRegion::from_shift(above, [0, 5], 1.0, (800, 600)),
            Some(ScrollRegion { rect: PixelRect::new(0, 0, 100, 100), offset: [0, 25] })
        );
        let outside = egui::Rect::from_min_max(egui::pos2(900.0, 0.0), egui::pos2(1000.0, 100.0));
        assert_eq!(ScrollRegion::from_shift(outside, [0, 0], 1.0, (800, 600)), None);
        for scale in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert_eq!(ScrollRegion::from_shift(viewport, [0, 0], scale, (800, 600)), None, "{scale}");
        }
        let huge = egui::Rect::from_min_max(egui::pos2(-1.0e30, 0.0), egui::pos2(100.0, 100.0));
        assert_eq!(ScrollRegion::from_shift(huge, [0, 0], 1.0, (800, 600)), None);
        let far = egui::Rect::from_min_max(egui::pos2(-100.0, 0.0), egui::pos2(100.0, 100.0));
        assert_eq!(ScrollRegion::from_shift(far, [i32::MAX, 0], 1.0, (800, 600)), None, "an offset that no longer fits");
    }

    #[test]
    fn hostile_regions_neither_crash_nor_draw_outside_the_window() {
        let window = PixelRect::new(0, 0, 640, 320);
        let regions = [
            ScrollRegion { rect: REGION, offset: [i32::MAX, i32::MAX] },
            ScrollRegion { rect: REGION, offset: [i32::MIN, i32::MIN] },
            ScrollRegion { rect: PixelRect::new(i32::MIN, i32::MIN, i32::MAX, i32::MAX), offset: [i32::MAX, i32::MIN] },
            ScrollRegion { rect: PixelRect::new(5, 5, 5, 400), offset: [0, 0] },
            ScrollRegion { rect: PixelRect::new(700, 0, 800, 100), offset: [0, 0] },
        ];
        let mut damage = Damage::default();
        for region in regions.into_iter().chain(regions) {
            let rects = region_frame(&mut damage, Some(region), |d| {
                lines(d, None);
                d.add_content(ContentRect::new(i64::MIN, i64::MIN, i64::MAX, i64::MAX), 3, Some(ContentRect::new(i64::MIN, 0, i64::MAX, i64::MAX)));
                d.add(PixelRect::new(i32::MIN, i32::MIN, i32::MAX, i32::MAX), 4);
            });
            assert!(rects.iter().all(|r| r.intersect(window) == *r && !r.is_empty()), "{region:?}: {rects:?}");
        }
    }
}
