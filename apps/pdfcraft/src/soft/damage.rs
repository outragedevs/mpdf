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
//! same pixels, only moved by how far the content scrolled. What floats over the region without
//! scrolling with it (a tooltip, the page view's edges) is noted per content tile as the pixels it
//! painted there, which are drawn again wherever the tile moves; a plain fill behind the content
//! is folded into the hash instead, as it looks the same wherever the content is.
//!
//! Where content scrolled in, and all over the region when it didn't move, the buffer still holds
//! the last frame's pixels at the same place: there the window's tiles judge, with the content
//! marked in them where it is on screen, so the plain backdrop beside the pages is not drawn
//! again when it scrolls in, just as it isn't when nothing scrolls.

use super::raster::PixelRect;

/// A part of the window whose pixels moved since the last frame, as when pages scroll: `rect` in
/// the window's pixels, and how far its content is scrolled, in pixels. Window pixel `p` inside
/// `rect` shows content pixel `p - rect.min + offset`, so two frames' offsets differ by exactly
/// how far the content moved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ScrollRegion {
    pub rect: PixelRect,
    pub offset: [i32; 2],
    /// Identifies the content's view, zoom and layout mode. A change between frames disables
    /// pixel shifting and compares tiles in place instead.
    pub layout_key: u64,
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

    /// The smallest rectangle holding both; an empty one adds nothing.
    fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self { x0: self.x0.min(other.x0), y0: self.y0.min(other.y0), x1: self.x1.max(other.x1), y1: self.y1.max(other.y1) }
    }
}

impl ScrollRegion {
    /// The region a page view published (`ScrollShift`) at `scale` pixels per point, clipped to a
    /// window of `window` (width, height) pixels.
    pub(crate) fn from_published(shift: pdfcraft_ui_egui::scroll_shift::ScrollShift, scale: f32, window: (usize, usize)) -> Option<Self> {
        let mut region = Self::from_shift(shift.viewport, shift.offset_px, scale, window)?;
        region.layout_key = shift.layout_key;
        Some(region)
    }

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
        Self { rect: whole, offset: offset_px, layout_key: 0 }.within(window)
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
        Some(Self { rect, offset: [x, y], layout_key: self.layout_key })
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
        PixelRect::new(
            pixel(rect.x0.saturating_sub(dx)),
            pixel(rect.y0.saturating_sub(dy)),
            pixel(rect.x1.saturating_sub(dx)),
            pixel(rect.y1.saturating_sub(dy)),
        )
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

/// More rectangles than this are not merged pair by pair, which costs the cube of their number,
/// but into the one that holds them all, as before the pairs were weighed: a frame changed in
/// hundreds of scattered tiles (a large window) would otherwise take seconds to plan.
const MAX_WEIGHED: usize = 64;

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
    /// Per tile, what something drawn where egui put it painted there, other than a plain fill
    /// over all of it (content pixels): those pixels show it at a place on screen, not in the
    /// content, so where the tile moves they are drawn again.
    floating: Vec<ContentRect>,
}

/// The tile `v` (content pixels) is in.
fn tile_of(v: i64) -> i64 {
    v.div_euclid(i64::from(TILE))
}

impl RegionGrid {
    /// The tiles `region` shows, each starting from `seed`.
    fn new(region: ScrollRegion, seed: u64) -> Self {
        let mut grid = Self { region, first: [0, 0], columns: 0, rows: 0, hashes: Vec::new(), floating: Vec::new() };
        grid.reset(region, seed);
        grid
    }

    /// Reuses this grid's backing buffers for `region` and `seed`.
    fn reset(&mut self, region: ScrollRegion, seed: u64) {
        let visible = region.visible();
        let first = [tile_of(visible.x0), tile_of(visible.y0)];
        // The region is no larger than the window, so the counts are small.
        let count = |from: i64, last: i64| usize::try_from(last - from + 1).unwrap_or(0);
        let columns = count(first[0], tile_of(visible.x1 - 1));
        let rows = count(first[1], tile_of(visible.y1 - 1));
        let tiles = columns.saturating_mul(rows);
        self.region = region;
        self.first = first;
        self.columns = columns;
        self.rows = rows;
        self.hashes.clear();
        self.hashes.resize(tiles, seed);
        self.floating.clear();
        self.floating.resize(tiles, ContentRect::default());
    }

    /// The content pixels of tile (`column`, `row`) of the grid.
    fn tile_box(&self, column: usize, row: usize) -> ContentRect {
        let x = (self.first[0] + i64::try_from(column).unwrap_or(0)) * i64::from(TILE);
        let y = (self.first[1] + i64::try_from(row).unwrap_or(0)) * i64::from(TILE);
        ContentRect::new(x, y, x + i64::from(TILE), y + i64::from(TILE))
    }

    /// Where the grid keeps the content tile (`x`, `y`), if it holds it.
    fn at(&self, x: i64, y: i64) -> Option<usize> {
        let column = usize::try_from(x.checked_sub(self.first[0])?).ok().filter(|c| *c < self.columns)?;
        let row = usize::try_from(y.checked_sub(self.first[1])?).ok().filter(|r| *r < self.rows)?;
        row.checked_mul(self.columns)?.checked_add(column)
    }

    /// The hash of the content tile (`x`, `y`), if the grid holds it.
    fn hash(&self, x: i64, y: i64) -> Option<u64> {
        self.hashes.get(self.at(x, y)?).copied()
    }

    /// What floated over the content tile (`x`, `y`); empty when nothing did or the grid doesn't
    /// hold it.
    fn floating(&self, x: i64, y: i64) -> ContentRect {
        self.at(x, y).and_then(|at| self.floating.get(at)).copied().unwrap_or_default()
    }

    /// Visits the tiles `area` (content pixels) touches: `per_tile` gives what to fold into each
    /// tile's hash, if anything, and what of it to add to what floated over it.
    fn add(&mut self, area: ContentRect, mut per_tile: impl FnMut(ContentRect) -> (Option<u64>, ContentRect)) {
        // All of each tile, also what of it is off screen: a tile that hashes the same shows the
        // same, however much of it is on screen.
        let (first, last) = (self.tile_box(0, 0), self.tile_box(self.columns.saturating_sub(1), self.rows.saturating_sub(1)));
        let area = area.intersect(ContentRect::new(first.x0, first.y0, last.x1, last.y1));
        if area.is_empty() {
            return;
        }
        let index = |v: i64, first: i64| usize::try_from(tile_of(v) - first).unwrap_or(0);
        let (first_column, last_column) = (index(area.x0, self.first[0]), index(area.x1 - 1, self.first[0]));
        for row in index(area.y0, self.first[1])..=index(area.y1 - 1, self.first[1]) {
            for column in first_column..=last_column {
                let tile = self.tile_box(column, row);
                let (value, floating) = per_tile(tile);
                let Some(at) = row.checked_mul(self.columns).and_then(|at| at.checked_add(column)) else { continue };
                if let (Some(value), Some(hash)) = (value, self.hashes.get_mut(at)) {
                    *hash = mix(*hash, value);
                }
                if let Some(rect) = self.floating.get_mut(at) {
                    *rect = rect.union(floating.intersect(tile));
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
    /// The same tiles with the scroll region's content in them too, where it is on screen: they
    /// judge the part of the region that scrolled in, while `current` judges what is outside it
    /// (a tile across the region's edge would otherwise be redrawn outside it whenever the
    /// content moved).
    ///
    /// While a frame is marked, `inside` holds only the content's marks, each folded in with the
    /// tile's `current` hash at that moment (what was drawn there before it), so everything else
    /// is hashed once, not twice. [`finish`](Self::finish) folds in `current` as it ends: the
    /// result tells apart the same things in another order as well as hashing them all in turn.
    previous_inside: Vec<u64>,
    inside: Vec<u64>,
    /// Of the part of the region whose pixels moved, the window's pixels that look the same
    /// where they are as in the last frame (`still`): they keep their pixels, neither moved nor
    /// drawn again.
    still: Vec<PixelRect>,
    /// This frame's scroll region and its tiles.
    region: Option<RegionGrid>,
    /// The last frame's, when this frame's region is the same rectangle.
    last_region: Option<RegionGrid>,
    /// Recycled `RegionGrid` whose backing vectors are reused on the next `begin` instead of
    /// allocating and freeing tile arrays on every frame.
    spare_region: Option<RegionGrid>,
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
            self.previous_inside.clear();
            self.last_region = None;
        }
        (self.width, self.height) = (width, height);
        self.columns = usize::try_from((width.saturating_add(TILE - 1)) / TILE).unwrap_or(0);
        self.rows = usize::try_from((height.saturating_add(TILE - 1)) / TILE).unwrap_or(0);
        self.current.clear();
        self.current.resize(self.columns.saturating_mul(self.rows), seed);
        self.inside.clear();
        self.inside.resize(self.columns.saturating_mul(self.rows), seed);
        let region = region.and_then(|region| region.within(PixelRect::new(0, 0, width, height)));
        // Another rectangle, or none: the last frame's content tiles say nothing about this one,
        // and the window's tiles where the old region was never saw what it drew.
        if let Some(old) = self.region.take() {
            self.spare_region = Some(old);
        }
        if let Some(last) = self.last_region.take_if(|last| region.is_none_or(|region| region.rect != last.region.rect)) {
            self.forced = Some(self.forced.map_or(last.region.rect, |forced| forced.union(last.region.rect)));
            self.spare_region = Some(last);
        }
        self.region = region.map(|region| match self.spare_region.take() {
            Some(mut grid) => {
                grid.reset(region, seed);
                grid
            }
            None => RegionGrid::new(region, seed),
        });
    }

    /// The next frame redraws everything: the pixels kept from the last one are gone or stale.
    pub(crate) fn invalidate(&mut self) {
        self.previous.clear();
        self.previous_inside.clear();
        self.last_region = None;
    }

    /// This frame's scroll region, inside the window.
    pub(crate) fn region(&self) -> Option<ScrollRegion> {
        self.region.as_ref().map(|grid| grid.region)
    }

    /// How far the region's content moved since the last frame, in pixels (right and up are
    /// positive, as the offset grows when content scrolls up): `None` when the last frame had no
    /// region there, and `[0, 0]` when the content's `layout_key` changed (e.g. zoom or tab
    /// switch) so tiles are compared in place instead of shifting pixels from another scale.
    pub(crate) fn region_shift(&self) -> Option<[i64; 2]> {
        let (now, last) = (&self.region.as_ref()?.region, &self.last_region.as_ref()?.region);
        if now.layout_key != last.layout_key {
            return Some([0, 0]);
        }
        Some([i64::from(now.offset[0]) - i64::from(last.offset[0]), i64::from(now.offset[1]) - i64::from(last.offset[1])])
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
    /// alike, such as a plain fill behind the region's content.
    ///
    /// Over the region, what floats is drawn at a place on screen while the content moves: the
    /// pixels of a content tile under it show it where the tile was. They are noted as what
    /// floated over the tile, to be drawn again wherever the tile moves. A plain fill over part of
    /// a content tile shows the same wherever the content is, as long as the content stays under
    /// it: the tile is marked with the fill (so another fill, or none, is told apart), and only
    /// what of the tile's part on screen lies outside it is noted as floating.
    pub(crate) fn add_covering(&mut self, area: PixelRect, hash: u64, uniform: Option<PixelRect>) {
        let area = area.intersect(PixelRect::new(0, 0, self.width, self.height));
        if area.is_empty() {
            return;
        }
        self.add_screen(area, hash, false);
        if let Some(grid) = self.region.as_mut() {
            let region = grid.region;
            let over = area.intersect(region.rect);
            if !over.is_empty() {
                let still = mix(hash, UNIFORM);
                grid.add(region.content_of(over), |tile| {
                    let shown = region.screen_of(tile).intersect(region.rect);
                    match uniform.filter(|cover| !cover.intersect(shown).is_empty()) {
                        Some(cover) => {
                            let outside = subtract(shown, cover).into_iter().fold(PixelRect::default(), PixelRect::union);
                            (Some(still), region.content_of(outside))
                        }
                        None => (None, region.content_of(over.intersect(shown))),
                    }
                });
            }
        }
    }

    /// As [`add_covering`](Self::add_covering) for something that doesn't paint its pixels alike,
    /// but of the region's content tiles under it nothing is noted yet: what floated over them
    /// is noted afterwards for all of a mesh at once ([`add_floating`](Self::add_floating)), as
    /// it carries no hash and the order doesn't matter.
    pub(crate) fn add_window(&mut self, area: PixelRect, hash: u64) {
        self.add_screen(area, hash, false);
    }

    /// Notes `area` (window pixels) as what floated over the region's content tiles under it, as
    /// [`add_covering`](Self::add_covering) does for what doesn't paint its pixels alike.
    pub(crate) fn add_floating(&mut self, area: PixelRect) {
        let area = area.intersect(PixelRect::new(0, 0, self.width, self.height));
        if let Some(grid) = self.region.as_mut() {
            let region = grid.region;
            let over = area.intersect(region.rect);
            if !over.is_empty() {
                grid.add(region.content_of(over), |tile| (None, region.content_of(over.intersect(region.screen_of(tile).intersect(region.rect)))));
            }
        }
    }

    /// Whether `area` (window pixels) reaches into this frame's scroll region.
    pub(crate) fn over_region(&self, area: PixelRect) -> bool {
        self.region.as_ref().is_some_and(|grid| !area.intersect(grid.region.rect).is_empty())
    }

    /// Marks the window's tiles alone for something with the hash `hash` drawn within `area`
    /// (window pixels): `current`, or when it is `content` of the region only the tiles that see
    /// the region's content (`inside`).
    fn add_screen(&mut self, area: PixelRect, hash: u64, content: bool) {
        let area = area.intersect(PixelRect::new(0, 0, self.width, self.height));
        if area.is_empty() {
            return;
        }
        let tile = |v: i32| usize::try_from(v / TILE).unwrap_or(0);
        let (first_column, last_column) = (tile(area.x0), tile(area.x1 - 1));
        for row in tile(area.y0)..=tile(area.y1 - 1) {
            let start = row.saturating_mul(self.columns);
            let range = start.saturating_add(first_column)..=start.saturating_add(last_column);
            if content {
                // With what was drawn under it so far, as the order matters.
                if let (Some(tiles), Some(under)) = (self.inside.get_mut(range.clone()), self.current.get(range)) {
                    tiles.iter_mut().zip(under).for_each(|(tile, under)| *tile = mix(*tile, mix(hash, *under)));
                }
            } else if let Some(tiles) = self.current.get_mut(range) {
                tiles.iter_mut().for_each(|tile| *tile = mix(*tile, hash));
            }
        }
    }

    /// Something with the hash `hash`, worked out from its content coordinates, is drawn within
    /// `area` (content pixels) of the scroll region. `clip` is its clip rectangle in content
    /// coordinates, or `None` when it is the region's own: what a tile shows of it then changes
    /// only with what of the tile is on screen, and the part of a tile its hash judges was on
    /// screen in both frames ([`finish`](Self::finish)).
    ///
    /// The window's tiles under it are marked too, with where on screen the content is: where
    /// content scrolled in, the buffer holds the last frame's pixels in place, and those tiles
    /// say whether they still show the same.
    pub(crate) fn add_content(&mut self, area: ContentRect, hash: u64, clip: Option<ContentRect>) {
        if let Some(grid) = self.region.as_mut() {
            let region = grid.region;
            grid.add(area, |tile| (Some(clip.map_or(hash, |clip| mix_rect(hash, clip.intersect(tile)))), ContentRect::default()));
            let [dx, dy] = region.to_content();
            let rect = region.rect;
            let placed = [dx as u64, dy as u64, rect.x0 as u64, rect.y0 as u64, rect.x1 as u64, rect.y1 as u64].into_iter().fold(hash, mix);
            let placed = clip.map_or(placed, |clip| mix_rect(placed, clip));
            self.add_screen(region.screen_of(area.intersect(region.visible())).intersect(rect), placed, true);
        }
    }

    /// Ends the frame: the rectangles to redraw, which don't overlap. Empty when nothing changed.
    pub(crate) fn finish(&mut self) -> Vec<PixelRect> {
        // The content's marks with everything else drawn in the tile (see `inside`).
        self.inside.iter_mut().zip(&self.current).for_each(|(inside, current)| *inside = mix(*current, *inside));
        let everything = self.previous.len() != self.current.len();
        let everything_inside = self.previous_inside.len() != self.inside.len();
        let forced = self.forced.take().map(|rect| rect.intersect(PixelRect::new(0, 0, self.width, self.height)));
        let region = self.region.as_ref().map(|grid| grid.region.rect);
        let mut rects: Vec<PixelRect> = Vec::new();
        // Rectangles that reach the row above, to grow down while the row below has the same run.
        let mut open: Vec<usize> = Vec::new();
        for row in 0..self.rows {
            let (y0, y1) = (self.edge(row, self.height), self.edge(row + 1, self.height));
            let runs: Vec<PixelRect> = self
                .runs(row, (&self.previous, &self.current), everything, forced)
                .into_iter()
                .map(|(first, end)| PixelRect::new(self.edge(first, self.width), y0, self.edge(end, self.width), y1))
                .collect();
            grow(&mut rects, &mut open, runs);
        }
        // The region's own tiles draw what is inside it.
        if let Some(region) = region {
            rects = rects.into_iter().flat_map(|rect| subtract(rect, region)).collect();
        }
        self.still = self.still_rects(everything_inside, forced);
        rects.extend(self.region_rects(everything_inside, forced));
        core::mem::swap(&mut self.previous, &mut self.current);
        core::mem::swap(&mut self.previous_inside, &mut self.inside);
        if let Some(old) = self.last_region.take() {
            self.spare_region = Some(old);
        }
        self.last_region = self.region.take();
        merge(rects)
    }

    /// Window pixel `p` of `region` shows what the last frame showed at `p + shift`: the moved
    /// pixels are those whose old place was inside the region. All of it without a last region
    /// there, none when the content didn't move.
    fn moved(&self, region: ScrollRegion) -> PixelRect {
        match self.region_shift() {
            Some([0, 0]) => PixelRect::default(),
            Some([sx, sy]) => {
                let back = |v: i32, by: i64| i32::try_from(i64::from(v) - by).unwrap_or(if by > 0 { i32::MIN } else { i32::MAX });
                region.rect.intersect(PixelRect::new(
                    back(region.rect.x0, sx),
                    back(region.rect.y0, sy),
                    back(region.rect.x1, sx),
                    back(region.rect.y1, sy),
                ))
            }
            None => region.rect,
        }
    }

    /// The window's pixels in the part of the region that moved straight up or down which look
    /// the same where they are as in the last frame, by the window's tiles with the content in
    /// them (`inside`): the plain backdrop beside the pages. The buffer already holds them, so
    /// they are neither moved nor drawn again, and the moved pixels to present are fewer. Their
    /// tiles hash the content where it is on screen, so a tile the content scrolled through is
    /// never among them. None when the content moved across: pixels left in place there could be
    /// overwritten by others moving along the same row.
    fn still_rects(&self, everything: bool, forced: Option<PixelRect>) -> Vec<PixelRect> {
        let Some(grid) = self.region.as_ref() else { return Vec::new() };
        if everything || !matches!(self.region_shift(), Some([0, sy]) if sy != 0) {
            return Vec::new();
        }
        let moved = self.moved(grid.region);
        let mut rects = Vec::new();
        let mut open = Vec::new();
        for row in 0..self.rows {
            let (y0, y1) = (self.edge(row, self.height), self.edge(row + 1, self.height));
            if y1 <= moved.y0 || y0 >= moved.y1 {
                continue;
            }
            // The tiles between the runs that changed.
            let mut from = 0;
            let mut runs = Vec::new();
            for (first, end) in self.runs(row, (&self.previous_inside, &self.inside), false, forced).into_iter().chain([(self.columns, self.columns)])
            {
                if first > from {
                    runs.push(PixelRect::new(self.edge(from, self.width), y0, self.edge(first, self.width), y1).intersect(moved));
                }
                from = end;
            }
            grow(&mut rects, &mut open, runs);
        }
        rects
    }

    /// What of the moved part of this frame's region keeps its pixels (see `still`), as the
    /// last [`finish`](Self::finish) found it.
    pub(crate) fn still(&self) -> &[PixelRect] {
        &self.still
    }

    /// The parts of the region to redraw.
    ///
    /// Where content that was on screen in the last frame is now (the pixels moved along with
    /// it): the content tiles that hash differently from the last frame or that it didn't have,
    /// and in the others what floated over them, then or now. Where content scrolled in, and all
    /// over the region when it didn't move, the buffer holds the last frame's pixels at the same
    /// place: the window's tiles that hash differently, as outside the region, so a plain
    /// backdrop that scrolled in is not drawn again. Without a last frame's region all of it is
    /// drawn.
    fn region_rects(&self, everything: bool, forced: Option<PixelRect>) -> Vec<PixelRect> {
        let Some(grid) = self.region.as_ref() else { return Vec::new() };
        let (region, visible) = (grid.region, grid.region.visible());
        let last = self.last_region.as_ref();
        let moved = self.moved(region);
        let scrolled_in = if last.is_some() { subtract(region.rect, moved) } else { Vec::new() };
        // Of a tile in the moved part: everything, when its content changed; else what floated
        // over it then and now (content pixels), which may be nothing.
        enum Redraw {
            Whole,
            Part(ContentRect),
        }
        let redraw = |column: usize, row: usize| {
            let Some(last) = last else { return Redraw::Whole };
            let tile = grid.tile_box(column, row);
            let at = row.saturating_mul(grid.columns).saturating_add(column);
            let (x, y) = (tile_of(tile.x0), tile_of(tile.y0));
            let then = last.hash(x, y);
            // Only the part of the tile that was on screen then is judged here (`moved`); the
            // rest scrolled in and is judged by the window's tiles.
            if then.is_none() || grid.hashes.get(at).copied() != then {
                return Redraw::Whole;
            }
            Redraw::Part(grid.floating.get(at).copied().unwrap_or_default().union(last.floating(x, y)))
        };
        let mut rects = Vec::new();
        let mut open = Vec::new();
        let rows = if moved.is_empty() { 0 } else { grid.rows };
        for row in 0..rows {
            let mut runs = Vec::new();
            let mut first = None;
            for column in 0..=grid.columns {
                let part = if column < grid.columns { Some(redraw(column, row)) } else { None };
                if let (Some(from), false) = (first, matches!(part, Some(Redraw::Whole))) {
                    let (left, right) = (grid.tile_box(from, row), grid.tile_box(column.saturating_sub(1), row));
                    let content = ContentRect::new(left.x0, left.y0, right.x1, right.y1).intersect(visible);
                    runs.push(region.screen_of(content).intersect(moved));
                    first = None;
                }
                match part {
                    Some(Redraw::Whole) if first.is_none() => first = Some(column),
                    Some(Redraw::Part(floating)) => {
                        let rect = region.screen_of(floating.intersect(visible)).intersect(moved);
                        // Floating things across tiles (an edge, a line) become one rectangle.
                        match runs.last_mut() {
                            Some(left) if !rect.is_empty() && left.x1 == rect.x0 && left.y0 == rect.y0 && left.y1 == rect.y1 => left.x1 = rect.x1,
                            _ => runs.push(rect),
                        }
                    }
                    _ => {}
                }
            }
            grow(&mut rects, &mut open, runs);
        }
        // What looks the same where it is keeps its pixels (`still_rects`).
        for hole in &self.still {
            rects = rects.into_iter().flat_map(|rect| subtract(rect, *hole)).collect();
        }
        if scrolled_in.is_empty() {
            return rects;
        }
        let mut open = Vec::new();
        for row in 0..self.rows {
            let (y0, y1) = (self.edge(row, self.height), self.edge(row + 1, self.height));
            let runs = self
                .runs(row, (&self.previous_inside, &self.inside), everything, forced)
                .into_iter()
                .map(|(first, end)| PixelRect::new(self.edge(first, self.width), y0, self.edge(end, self.width), y1))
                .flat_map(|run| scrolled_in.iter().map(move |part| run.intersect(*part)))
                .collect();
            grow(&mut rects, &mut open, runs);
        }
        rects
    }

    /// The runs of tiles in `row` whose hash in `tiles` (the last frame's, this frame's) changed,
    /// as `first..end` columns. Tiles over `forced` count as changed.
    fn runs(&self, row: usize, tiles: (&[u64], &[u64]), everything: bool, forced: Option<PixelRect>) -> Vec<(usize, usize)> {
        let start = row.saturating_mul(self.columns);
        let row_y = (self.edge(row, self.height), self.edge(row + 1, self.height));
        let forced_at = |column: usize| {
            forced.is_some_and(|forced| {
                let tile = PixelRect::new(self.edge(column, self.width), row_y.0, self.edge(column + 1, self.width), row_y.1);
                !tile.intersect(forced).is_empty()
            })
        };
        let changed = |column: usize| everything || forced_at(column) || tiles.0.get(start + column) != tiles.1.get(start + column);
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

/// `rects`, which don't overlap, as at most [`MAX_RECTS`] that don't overlap and hold them all:
/// the two whose holding rectangle adds the fewest pixels are merged, and with them whatever
/// that rectangle then overlaps, until few enough are left. More than [`MAX_WEIGHED`] become the
/// one rectangle that holds them all.
fn merge(mut rects: Vec<PixelRect>) -> Vec<PixelRect> {
    if rects.len() > MAX_WEIGHED {
        return vec![rects.iter().fold(PixelRect::default(), |all, rect| all.union(*rect))];
    }
    while rects.len() > MAX_RECTS {
        let mut best: Option<(u64, usize, usize)> = None;
        for (i, a) in rects.iter().enumerate() {
            for (j, b) in rects.iter().enumerate().skip(i + 1) {
                let added = area(a.union(*b)).saturating_sub(area(*a)).saturating_sub(area(*b));
                if best.is_none_or(|(least, ..)| added < least) {
                    best = Some((added, i, j));
                }
            }
        }
        let Some((_, i, j)) = best else { break };
        let mut held = rects.swap_remove(j).union(rects.swap_remove(i));
        // Whatever the new rectangle overlaps goes into it, until it overlaps nothing.
        while let Some(at) = rects.iter().position(|rect| !rect.intersect(held).is_empty()) {
            held = held.union(rects.swap_remove(at));
        }
        rects.push(held);
    }
    rects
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

/// Maximum number of disjoint rectangles handed to the window in one frame.
const MAX_PRESENT_RECTS: usize = 8;

/// Two disjoint rectangles whose union adds at most this many extra pixels (about four 64×64
/// tiles) are merged into one copy to avoid splitting nearby UI regions.
const PRESENT_MERGE_SLACK: u64 = 16_384;

/// What a frame hands to the system: non-overlapping rectangles clipped to `window` that cover
/// every pixel in `redrawn` and `extra` (exposed or scrolled areas). Empty when nothing inside
/// `window` needs presenting; the window then keeps its picture.
///
/// Far-apart regions (such as opposite toolbar corners or a text field and status bar) stay
/// separate so GDI and Remote Desktop copy only the dirty regions instead of the whole bounding
/// box between them; nearby regions or a bounding box with at most 25% wasted area collapse into
/// one rectangle.
pub(crate) fn present_rects(redrawn: &[PixelRect], extra: &[PixelRect], window: PixelRect) -> Vec<PixelRect> {
    let mut rects: Vec<PixelRect> = Vec::new();
    for rect in redrawn.iter().copied().chain(extra.iter().copied()) {
        let mut held = rect.intersect(window);
        if held.is_empty() {
            continue;
        }
        while let Some(at) = rects.iter().position(|other| !other.intersect(held).is_empty()) {
            held = held.union(rects.swap_remove(at));
        }
        rects.push(held);
    }
    if rects.len() <= 1 {
        return rects;
    }
    if rects.len() > MAX_WEIGHED {
        return vec![rects.iter().copied().fold(PixelRect::default(), PixelRect::union)];
    }
    loop {
        if rects.len() <= 1 {
            break;
        }
        let mut best: Option<(u64, usize, usize)> = None;
        for (i, a) in rects.iter().enumerate() {
            for (j, b) in rects.iter().enumerate().skip(i + 1) {
                let added = area(a.union(*b)).saturating_sub(area(*a)).saturating_sub(area(*b));
                if best.is_none_or(|(least, ..)| added < least) {
                    best = Some((added, i, j));
                }
            }
        }
        let Some((added, i, j)) = best else { break };
        if rects.len() <= MAX_PRESENT_RECTS && added > PRESENT_MERGE_SLACK {
            break;
        }
        let mut held = rects.swap_remove(j).union(rects.swap_remove(i));
        while let Some(at) = rects.iter().position(|other| !other.intersect(held).is_empty()) {
            held = held.union(rects.swap_remove(at));
        }
        rects.push(held);
    }
    if rects.len() > 1 {
        let total: u64 = rects.iter().copied().map(area).fold(0_u64, u64::saturating_add);
        let bounds = rects.iter().copied().fold(PixelRect::default(), PixelRect::union);
        if area(bounds).saturating_mul(4) <= total.saturating_mul(5) {
            return vec![bounds];
        }
    }
    rects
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
    fn scattered_changes_become_few_rectangles_and_nothing_outside_the_window_counts() {
        let mut damage = Damage::default();
        frame(&mut damage, &[]);
        let dots: Vec<(PixelRect, u64)> =
            (0..5).flat_map(|row| (0..5).map(move |column| (PixelRect::new(column * 128, row * 128, column * 128 + 1, row * 128 + 1), 3))).collect();
        let rects = frame(&mut damage, &dots);
        assert!(rects.len() <= MAX_RECTS, "no more than the limit: {rects:?}");
        let all = PixelRect::new(0, 0, 576, 320);
        assert_eq!(rects.iter().fold(PixelRect::default(), |held, r| held.union(*r)), all, "every dot's tile held: {rects:?}");
        assert!(rects.iter().map(|r| area(*r)).sum::<u64>() < area(all), "not merged into one: {rects:?}");
        for (i, a) in rects.iter().enumerate() {
            assert!(rects.iter().skip(i + 1).all(|b| a.intersect(*b).is_empty()), "none overlap: {rects:?}");
        }
        frame(&mut damage, &[]);
        assert_eq!(frame(&mut damage, &[(PixelRect::new(-500, -500, -1, -1), 5), (PixelRect::new(640, 0, 900, 10), 5)]), vec![]);
        assert_eq!(frame(&mut damage, &[(PixelRect::new(i32::MIN, 0, i32::MAX, 1), 5)]), vec![PixelRect::new(0, 0, 640, 64)]);
    }

    #[test]
    fn hundreds_of_scattered_changes_become_one_rectangle_without_weighing_every_pair() {
        // Every other tile of a 5120×2880 window, as no row or column run can join them.
        let dots: Vec<PixelRect> = (0..45)
            .flat_map(|row| (0..80).filter(move |column| (row + column) % 2 == 0).map(move |column| (row, column)))
            .map(|(row, column)| PixelRect::new(column * TILE, row * TILE, (column + 1) * TILE, (row + 1) * TILE))
            .collect();
        assert!(dots.len() > MAX_WEIGHED);
        let started = std::time::Instant::now();
        let rects = merge(dots);
        assert_eq!(rects, vec![PixelRect::new(0, 0, 80 * TILE, 45 * TILE)], "one rectangle holding them all");
        assert!(started.elapsed() < std::time::Duration::from_secs(1), "planned at once: {:?}", started.elapsed());
    }

    #[test]
    fn present_rects_keeps_far_apart_regions_separate_and_merges_nearby_ones() {
        let w = PixelRect::new(0, 0, 1000, 1000);
        let r = PixelRect::new;
        // Nearby rectangles (union adds <= PRESENT_MERGE_SLACK) collapse into one.
        assert_eq!(present_rects(&[r(0, 0, 10, 10), r(50, 60, 70, 80)], &[], w), vec![r(0, 0, 70, 80)]);
        // Far-apart opposite corners stay disjoint instead of presenting the whole window.
        let far = present_rects(&[r(0, 0, 64, 64), r(900, 900, 964, 964)], &[], w);
        assert_eq!(far.len(), 2, "opposite corners must stay separate: {far:?}");
        assert!(far.contains(&r(0, 0, 64, 64)) && far.contains(&r(900, 900, 964, 964)));
        // Exposed rect clipped to window.
        assert_eq!(present_rects(&[], &[r(950, 950, 1200, 1200)], w), vec![r(950, 950, 1000, 1000)]);
        assert_eq!(present_rects(&[], &[], w), Vec::new());
        // Overlapping redrawn and exposed coalesce into one disjoint rect.
        assert_eq!(present_rects(&[r(10, 10, 40, 40)], &[r(30, 30, 60, 60)], w), vec![r(10, 10, 60, 60)]);
        // Over the cap: never exceeds MAX_PRESENT_RECTS and stays pairwise disjoint.
        let many: Vec<PixelRect> = (0..12).map(|i| r(i * 80, i * 80, i * 80 + 32, i * 80 + 32)).collect();
        let capped = present_rects(&many, &[], w);
        assert!(capped.len() <= MAX_PRESENT_RECTS, "{capped:?}");
        for (i, a) in capped.iter().enumerate() {
            for b in capped.iter().skip(i + 1) {
                assert!(a.intersect(*b).is_empty(), "present rects must not overlap: {a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn the_area_of_a_rectangle_is_its_pixels() {
        assert_eq!(area(PixelRect::new(2, 3, 12, 8)), 50);
        assert_eq!(area(PixelRect::new(5, 5, 5, 9)), 0);
    }

    #[test]
    fn nothing_is_presented_for_a_window_without_pixels() {
        let empty = PixelRect::new(0, 0, 0, 0);
        assert_eq!(present_rects(&[PixelRect::new(0, 0, 10, 10)], &[PixelRect::new(5, 5, 9, 9)], empty), Vec::new());
    }

    /// The window of the region tests: 640 × 320, the region below a 64-pixel toolbar.
    const REGION: PixelRect = PixelRect::new(0, 64, 640, 320);

    fn scrolled(y: i32) -> Option<ScrollRegion> {
        Some(ScrollRegion { rect: REGION, offset: [0, y], layout_key: 0 })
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
    fn what_scrolled_in_is_judged_by_the_window_tiles_it_is_drawn_into() {
        let mut damage = Damage::default();
        // Nothing drawn: what scrolled in looks as what was there before.
        region_frame(&mut damage, scrolled(10), |_| {});
        assert_eq!(region_frame(&mut damage, scrolled(40), |_| {}), vec![]);
        // A plain backdrop all over the region, and a column of content in the middle.
        let column = |d: &mut Damage| {
            d.add_covering(REGION, 9, Some(REGION));
            for line in 0..40_i64 {
                let y = line * 50;
                d.add_content(ContentRect::new(200, y, 400, y + 30), mix(line as u64, y as u64), None);
            }
        };
        region_frame(&mut damage, scrolled(0), column);
        let rects = region_frame(&mut damage, scrolled(40), column);
        assert!(covers(&rects, PixelRect::new(200, 280, 400, 320)), "the content that scrolled in: {rects:?}");
        assert!(
            !covers(&rects, PixelRect::new(0, 64, 192, 320)) && !covers(&rects, PixelRect::new(448, 64, 640, 320)),
            "the backdrop beside it: {rects:?}"
        );
        assert!(!covers(&rects, PixelRect::new(0, 64, 640, 256)), "content kept from the last frame: {rects:?}");
    }

    #[test]
    fn an_edge_that_floats_over_moving_content_is_redrawn_alone() {
        // A backdrop whose last two rows are an edge drawn on their own, as egui feathers a fill.
        let frame = |d: &mut Damage| {
            d.add_covering(REGION, 9, Some(PixelRect::new(0, 64, 640, 318)));
            d.add_covering(PixelRect::new(0, 317, 640, 320), 10, None);
            lines(d, None);
        };
        let mut damage = Damage::default();
        region_frame(&mut damage, scrolled(0), frame);
        let rects = region_frame(&mut damage, scrolled(10), frame);
        // The rows the edge darkened moved up by 10 with the content; they are drawn again, and
        // not the whole row of tiles they were in.
        assert!(covers(&rects, PixelRect::new(10, 307, 600, 310)), "where the edge moved: {rects:?}");
        let painted: u64 = rects.iter().map(|r| area(*r)).sum();
        assert!(painted <= 640 * (10 + 3 + 3), "the strip that scrolled in, the edge and where it moved: {rects:?}");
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
        let moved = Some(ScrollRegion { rect: PixelRect::new(0, 100, 640, 320), offset: [0, 0], layout_key: 0 });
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
        assert_eq!(region, Some(ScrollRegion { rect: PixelRect::new(0, 168, 500, 600), offset: [0, 65], layout_key: 0 }), "clipped to the window");
        // Starting above the window: the offset is counted from the window's edge.
        let above = egui::Rect::from_min_max(egui::pos2(0.0, -20.0), egui::pos2(100.0, 100.0));
        assert_eq!(
            ScrollRegion::from_shift(above, [0, 5], 1.0, (800, 600)),
            Some(ScrollRegion { rect: PixelRect::new(0, 0, 100, 100), offset: [0, 25], layout_key: 0 })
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
            ScrollRegion { rect: REGION, offset: [i32::MAX, i32::MAX], layout_key: 0 },
            ScrollRegion { rect: REGION, offset: [i32::MIN, i32::MIN], layout_key: 0 },
            ScrollRegion { rect: PixelRect::new(i32::MIN, i32::MIN, i32::MAX, i32::MAX), offset: [i32::MAX, i32::MIN], layout_key: 0 },
            ScrollRegion { rect: PixelRect::new(5, 5, 5, 400), offset: [0, 0], layout_key: 0 },
            ScrollRegion { rect: PixelRect::new(700, 0, 800, 100), offset: [0, 0], layout_key: 0 },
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

    #[test]
    fn changing_layout_key_disables_pixel_shift_and_compares_in_place() {
        let mut damage = Damage::default();
        let zoom1 = Some(ScrollRegion { rect: REGION, offset: [0, 0], layout_key: 1 });
        region_frame(&mut damage, zoom1, lines_only);
        // Zoom changes both layout_key and offset (pointer-anchored zoom): no pixel shift.
        let zoom2 = Some(ScrollRegion { rect: REGION, offset: [40, 80], layout_key: 2 });
        damage.begin(640, 320, 7, zoom2);
        assert_eq!(damage.region_shift(), Some([0, 0]));
        lines(&mut damage, None);
        let rects = damage.finish();
        assert!(!rects.is_empty(), "content moved in window space so tiles that changed redraw");
        // Scrolling immediately afterwards at the new zoom shifts normally again.
        let scrolled = Some(ScrollRegion { rect: REGION, offset: [40, 120], layout_key: 2 });
        damage.begin(640, 320, 7, scrolled);
        assert_eq!(damage.region_shift(), Some([0, 40]));
    }
}
