//! Draws egui's output into a pixel buffer and decides what of it to present, without a window.
//!
//! The buffer is the window's pixels as the system keeps them between frames. A frame draws the
//! rectangles [`Damage`] found changed and names one rectangle that holds them all
//! ([`present_bounds`]): the part of the buffer to hand to the window. Handing it over is the
//! platform's painter's job; everything up to it lives here, so it runs, and is tested, anywhere.

use std::collections::HashMap;

use egui::epaint::{ClippedPrimitive, ClippedShape, ImageData, Primitive};
use egui::{TextureId, TexturesDelta};

use super::damage::{Damage, ScrollRegion, area, mix, present_bounds};
use super::marks::{content_anchor, mark, mark_content, mesh_seed, texture_seed};
use super::raster::{MeshJob, PixelRect, SUBPIXEL, Target, Texture, blit_exact, draw_mesh, pack};
use super::stats::Painted;
use pdfcraft_ui_egui::scroll_shift::{self, ContentMark};

/// What one frame draws.
pub(crate) struct FrameInput<'a> {
    /// egui's tessellated output.
    pub primitives: &'a [ClippedPrimitive],
    /// Pixels per point.
    pub scale: f32,
    /// The colour behind everything.
    pub clear: egui::Color32,
    /// Where content scrolls this frame (the page view's region), if anywhere: its meshes are
    /// compared and drawn in the content's own coordinates.
    pub scroll: Option<ScrollRegion>,
    /// What floats over the scroll region without scrolling (the quick-action bar), in pixels: a
    /// mesh wholly inside one is drawn where egui put it, not moved with the content.
    pub floating: &'a [PixelRect],
}

/// What a frame drew, and what of it is to be shown.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Composed {
    /// The rectangles drawn again, which don't overlap. Empty when nothing changed.
    pub redrawn: Vec<PixelRect>,
    /// The one rectangle to hand to the window; `None` leaves the window's picture as it is.
    pub present: Option<PixelRect>,
    pub painted: Painted,
}

struct Stored {
    texture: Texture,
    /// Changes whenever the pixels do, so what is drawn with the texture is redrawn.
    version: u64,
}

/// One mesh of a frame, with what the two passes over it share.
struct Item<'a> {
    mesh: &'a egui::Mesh,
    /// The mesh's clip rectangle, in pixels.
    clip: PixelRect,
    /// The pixels the mesh may touch.
    bounds: PixelRect,
    /// For content of the scroll region: the anchor it is drawn from (`content_anchor`).
    anchor: Option<[i64; 2]>,
}

pub(crate) struct Composer {
    /// The size of the last frame drawn.
    size: (usize, usize),
    textures: HashMap<TextureId, Stored>,
    versions: u64,
    damage: Damage,
    /// A paint callback was skipped and said so in the log.
    warned_callback: bool,
    /// Pixels the system says lost their picture since the last frame, to be presented again.
    exposed: Option<PixelRect>,
    /// What the last frame took from `exposed`. Kept until the next frame, so a frame whose
    /// present failed does not lose it.
    taken: Option<PixelRect>,
    /// egui's comparison of a frame's shapes with the last painted frame's, so a frame that looks
    /// the same is neither tessellated nor painted.
    tracker: egui::epaint::DamageTracker,
    /// What the buffer holds is not to be relied on until a frame is drawn whole.
    invalidated: bool,
    /// Tests: every move of the scroll region's pixels is refused, as by a buffer not as wide
    /// as the window.
    #[cfg(test)]
    pub refuse_shift: bool,
    /// Tests: how long the last `compose` spent in each phase (`Phases`).
    #[cfg(test)]
    pub phases: Phases,
}

/// Tests: how long one `compose` spent in each of its phases.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Phases {
    /// Starting the damage and moving the scroll region's pixels.
    pub shift: std::time::Duration,
    /// Hashing the meshes into the tiles.
    pub mark: std::time::Duration,
    /// Turning the tiles into rectangles.
    pub finish: std::time::Duration,
    /// Drawing the rectangles.
    pub raster: std::time::Duration,
}

impl Default for Composer {
    fn default() -> Self {
        Self {
            size: (0, 0),
            textures: HashMap::new(),
            versions: 0,
            damage: Damage::default(),
            warned_callback: false,
            exposed: None,
            taken: None,
            tracker: egui::epaint::DamageTracker::default(),
            invalidated: true,
            #[cfg(test)]
            refuse_shift: false,
            #[cfg(test)]
            phases: Phases::default(),
        }
    }
}

impl Composer {
    /// Takes in a frame's texture changes around `draw`: the new and changed textures before it,
    /// the freed ones after it (the frame's meshes may still show them). The changes are taken in
    /// whatever `draw` does, also when it draws nothing: egui checks that none is dropped unseen.
    pub(crate) fn take_in<R>(&mut self, delta: &mut TexturesDelta, draw: impl FnOnce(&mut Self) -> R) -> R {
        self.set_textures(delta);
        let result = draw(self);
        for id in &delta.free {
            self.textures.remove(id);
        }
        delta.clear();
        result
    }

    /// Whether `shapes` look the same as the last frame's, by egui's [`DamageTracker`]
    /// (`textures` are the changes to be taken in before they are drawn, `feathering` how far the
    /// tessellator paints beyond an edge, in pixels). Remembers them for the next frame.
    ///
    /// [`DamageTracker`]: egui::epaint::DamageTracker
    ///
    /// The page view's marks (`scroll_shift::ContentMark`) are left out: they paint nothing, and
    /// the tracker counts every paint callback as changed, so with them no frame would ever be
    /// the same as the last.
    pub(crate) fn unchanged(&mut self, shapes: &[ClippedShape], pixels_per_point: f32, textures: &TexturesDelta, feathering: f32) -> bool {
        let is_mark =
            |clipped: &ClippedShape| matches!(&clipped.shape, egui::Shape::Callback(callback) if scroll_shift::content_mark(callback).is_some());
        self.tracker.set_feathering(feathering);
        let damage = if shapes.iter().any(is_mark) {
            let painting: Vec<ClippedShape> = shapes.iter().filter(|clipped| !is_mark(clipped)).cloned().collect();
            self.tracker.update(&painting, pixels_per_point, textures)
        } else {
            self.tracker.update(shapes, pixels_per_point, textures)
        };
        damage == egui::epaint::Damage::None
    }

    /// The window was resized, uncovered or restored, or a frame wasn't presented: what the buffer
    /// holds is not to be relied on, and the next frame is drawn and presented whole. What the
    /// last frame took of the exposed area is asked for again, in case it never reached the window.
    pub(crate) fn invalidate(&mut self) {
        self.damage.invalidate();
        self.tracker.reset();
        self.invalidated = true;
        if let Some(taken) = self.taken.take() {
            self.expose(taken);
        }
    }

    /// Presenting the last frame's `present` failed: the window may show anything, so the next
    /// frame is drawn whole, and what it should have shown again is still owed.
    pub(crate) fn present_failed(&mut self) {
        self.invalidate();
    }

    /// The system lost what the window showed in `rect` (it was uncovered, or the Remote Desktop
    /// session reconnected) and asked for it again. The buffer still holds those pixels, so the
    /// next frame presents them even if nothing in them changed; otherwise that part would stay
    /// blank until something there moved.
    pub(crate) fn expose(&mut self, rect: PixelRect) {
        self.exposed = Some(self.exposed.map_or(rect, |earlier| earlier.union(rect)));
    }

    /// Whether part of the window was asked for again since the last frame.
    pub(crate) fn has_exposed(&self) -> bool {
        self.exposed.is_some()
    }

    /// Whether the buffer can't be kept from the last frame: it was invalidated, or the window's
    /// size (`width`, `height`) is not the one last drawn. A window without pixels keeps it.
    pub(crate) fn needs_whole(&self, size: (u32, u32)) -> bool {
        let (width, height) = (usize::try_from(size.0).unwrap_or(usize::MAX), usize::try_from(size.1).unwrap_or(usize::MAX));
        self.invalidated || (width > 0 && height > 0 && (width, height) != self.size)
    }

    /// Draws `frame` into `target`, `size` (width, height) pixels in rows, and says what to
    /// present. `kept` is whether `target` still holds the last frame drawn; a buffer the system
    /// did not keep is drawn whole. A window without pixels, or a target that is not `size`, is
    /// not drawn into at all.
    pub(crate) fn compose(&mut self, target: &mut [u32], size: (usize, usize), kept: bool, frame: &FrameInput<'_>) -> Composed {
        let (width, height) = size;
        if width == 0 || height == 0 || width.checked_mul(height) != Some(target.len()) {
            return Composed::default();
        }
        if !kept || size != self.size {
            self.damage.invalidate();
        }
        self.size = size;
        #[cfg(test)]
        let mut lap = {
            let mut last = std::time::Instant::now();
            move || {
                let now = std::time::Instant::now();
                core::mem::replace(&mut last, now).elapsed()
            }
        };
        let window = PixelRect::new(0, 0, i32::try_from(width).unwrap_or(i32::MAX), i32::try_from(height).unwrap_or(i32::MAX));
        let clear = pack(frame.clear) | 0xFF00_0000;
        let scale = frame.scale;

        // First pass: what does each tile of the window show?
        self.damage.begin(width, height, mix(u64::from(clear), u64::from(scale.to_bits())), frame.scroll);
        // The buffer holds the region's content where the last frame drew it. Content that
        // scrolled is moved along with it, and only what scrolled in is drawn; content that moved
        // farther than the region is big is drawn whole.
        let region = self.damage.region();
        let mut moved = None;
        let mut shifted = 0_u64;
        if let (Some(shift), Some(region)) = (self.damage.region_shift(), region)
            && shift != [0, 0]
        {
            // The offset grows as content scrolls up, so the pixels move the other way.
            #[cfg(test)]
            let width = if self.refuse_shift { 0 } else { width };
            // A move `shift_rows` refuses leaves the pixels where they were: the region is then
            // drawn whole, never assumed moved.
            if let (Ok(dx), Ok(dy)) = (i32::try_from(shift[0].saturating_neg()), i32::try_from(shift[1].saturating_neg()))
                && let Some((_, count)) = moves(region.rect, dx, dy)
                && shift_rows(target, width, region.rect, dx, dy)
            {
                shifted = u64::try_from(count).unwrap_or(u64::MAX);
                moved = Some(region.rect);
            } else {
                self.damage.forget_region();
            }
        }
        #[cfg(test)]
        {
            self.phases.shift = lap();
        }
        let mut items: Vec<Item<'_>> = Vec::with_capacity(frame.primitives.len());
        // Whether the page view's own shapes are being read (`scroll_shift::ContentMark`).
        let mut in_view = false;
        for primitive in frame.primitives {
            let mesh = match &primitive.primitive {
                Primitive::Mesh(mesh) => mesh,
                Primitive::Callback(callback) if let Some(mark) = scroll_shift::content_mark(callback) => {
                    in_view = mark == ContentMark::Start;
                    continue;
                }
                Primitive::Callback(_) => {
                    if !core::mem::replace(&mut self.warned_callback, true) {
                        log::warn!("a paint callback was skipped: the software renderer has no GPU to run it on");
                    }
                    continue;
                }
            };
            let clip = PixelRect::from_points(primitive.clip_rect, scale).intersect(window);
            let version = self.textures.get(&mesh.texture_id).map_or(0, |stored| stored.version);
            // Content of the scroll region is what the page view paints in its scroll area and
            // its clip keeps inside the region. Anything else over it floats and is drawn where
            // egui put it: the backdrop behind the pages and the scroll bars over them, which
            // stay put although they share the region's clip, and a tooltip or a menu.
            let content =
                region.filter(|region| in_view && !clip.is_empty() && clip.intersect(region.rect) == clip && !floats(mesh, scale, frame.floating));
            let (bounds, anchor) = match content {
                Some(region) => {
                    let anchor = content_anchor(mesh, scale, region);
                    (mark_content(&mut self.damage, mesh, clip, scale, texture_seed(mesh.texture_id, version), region, anchor), Some(anchor))
                }
                None => (mark(&mut self.damage, mesh, clip, scale, mesh_seed(mesh.texture_id, version, clip)), None),
            };
            items.push(Item { mesh, clip, bounds, anchor });
        }
        #[cfg(test)]
        {
            self.phases.mark = lap();
        }
        let redrawn = self.damage.finish();
        #[cfg(test)]
        {
            self.phases.finish = lap();
        }

        // Second pass: draw the tiles that differ from the last frame.
        let mut target = Target { pixels: target, width, height, origin: [0, 0] };
        let mut pixels = 0_u64;
        for rect in &redrawn {
            target.fill(*rect, clear);
            pixels = pixels.saturating_add(area(*rect));
            for item in &items {
                if item.bounds.intersect(*rect).is_empty() {
                    continue;
                }
                let Some(stored) = self.textures.get(&item.mesh.texture_id) else { continue };
                let clip = item.clip.intersect(*rect);
                let job = MeshJob { mesh: item.mesh, texture: &stored.texture, clip, scale, local: None };
                match (item.anchor, region) {
                    (Some(anchor), Some(region)) => draw_content(&mut target, &job, region, anchor),
                    _ => {
                        if !blit_exact(&mut target, &job, [0, 0]) {
                            draw_mesh(&mut target, &job);
                        }
                    }
                }
            }
        }

        #[cfg(test)]
        {
            self.phases.raster = lap();
        }
        // One rectangle, or nothing: the window then keeps its picture. Pixels that moved are shown
        // where they are now.
        self.taken = self.exposed.take();
        let present = present_bounds(&redrawn, [self.taken, moved].into_iter().flatten().reduce(PixelRect::union), window);
        self.invalidated = false;
        Composed { painted: Painted { pixels, presented: present.map_or(0, area), shifted }, redrawn, present }
    }

    fn set_textures(&mut self, delta: &TexturesDelta) {
        for (id, updates) in &delta.set {
            for update in updates {
                let ImageData::Color(image) = &update.image;
                self.versions += 1;
                let version = self.versions;
                match (update.pos, self.textures.get_mut(id)) {
                    (Some(pos), Some(stored)) => {
                        stored.texture.patch(pos, image);
                        stored.texture.options = update.options;
                        stored.version = version;
                    }
                    // A patch of a texture that was never set whole has nothing to patch.
                    (Some(_), None) => log::debug!("a partial update of the unknown texture {id:?} was dropped"),
                    (None, _) => {
                        self.textures.insert(*id, Stored { texture: Texture::new(image, update.options), version });
                    }
                }
            }
        }
    }
}

/// Whether `mesh` lies wholly inside one of `floating` (pixels) at `scale`. A mesh with a corner
/// that is not a number lies nowhere.
fn floats(mesh: &egui::Mesh, scale: f32, floating: &[PixelRect]) -> bool {
    if floating.is_empty() || mesh.vertices.is_empty() {
        return false;
    }
    let (mut min, mut max) = (egui::pos2(f32::INFINITY, f32::INFINITY), egui::pos2(f32::NEG_INFINITY, f32::NEG_INFINITY));
    for vertex in &mesh.vertices {
        min = min.min(vertex.pos);
        max = max.max(vertex.pos);
    }
    let (min, max) = (min * scale, max * scale);
    floating.iter().any(|rect| {
        f64::from(min.x) >= f64::from(rect.x0)
            && f64::from(min.y) >= f64::from(rect.y0)
            && f64::from(max.x) <= f64::from(rect.x1)
            && f64::from(max.y) <= f64::from(rect.y1)
    })
}

/// Draws `job`'s mesh, content of `region`, in the content's coordinates relative to `anchor`
/// (content pixels): the same numbers whatever the offset, so a tile drawn in an earlier frame and
/// one drawn now agree pixel for pixel where their hashes do. A mesh too far away to say where
/// it lands on screen is not drawn.
fn draw_content(target: &mut Target<'_>, job: &MeshJob<'_>, region: ScrollRegion, anchor: [i64; 2]) {
    let [dx, dy] = region.to_content();
    // Where the anchor is on screen: content pixel `c` is window pixel `c - to_content`.
    let (Ok(x), Ok(y)) = (i32::try_from(anchor[0].saturating_sub(dx)), i32::try_from(anchor[1].saturating_sub(dy))) else { return };
    let local = [dx.saturating_sub(anchor[0]).saturating_mul(SUBPIXEL), dy.saturating_sub(anchor[1]).saturating_mul(SUBPIXEL)];
    let clip =
        PixelRect::new(job.clip.x0.saturating_sub(x), job.clip.y0.saturating_sub(y), job.clip.x1.saturating_sub(x), job.clip.y1.saturating_sub(y));
    let job = MeshJob { clip, local: Some(local), ..*job };
    if !blit_exact(target, &job, [x, y]) {
        draw_mesh(&mut target.at([x, y]), &job);
    }
}

/// Moves the pixels of `rect`, in `target` of `width` pixels a row, by `dx` across and `dy` down
/// (negative is left and up), as the content of a scroll region moves when it scrolls. What would
/// move out of `rect` is dropped, and what the move leaves behind keeps its old pixels, to be drawn
/// again. A move as far as `rect` is wide or tall, or a `rect` not inside the buffer, moves
/// nothing: the region is then to be drawn whole. Says whether the pixels moved.
#[must_use]
pub(crate) fn shift_rows(target: &mut [u32], width: usize, rect: PixelRect, dx: i32, dy: i32) -> bool {
    let Some(([across, down], _)) = moves(rect, dx, dy) else { return false };
    let Some(height) = target.len().checked_div(width).filter(|height| width.checked_mul(*height) == Some(target.len())) else { return false };
    let (Ok(x0), Ok(y0), Ok(x1), Ok(y1)) = (usize::try_from(rect.x0), usize::try_from(rect.y0), usize::try_from(rect.x1), usize::try_from(rect.y1))
    else {
        return false;
    };
    if x1 > width || y1 > height {
        return false;
    }
    // Every row's ranges are checked before any moves, so a refusal leaves the buffer as it was.
    let rows = (y1 - y0) - down;
    let len = (x1 - x0) - across;
    let fits = |y: usize, x: usize| {
        y.checked_mul(width).and_then(|at| at.checked_add(x)).and_then(|at| at.checked_add(len)).is_some_and(|end| end <= target.len())
    };
    if !fits(y1 - 1, x1 - len) {
        return false;
    }
    // Where each row's moved part starts, before and after.
    let (from_x, to_x) = if dx >= 0 { (x0, x0 + across) } else { (x0 + across, x0) };
    for i in 0..rows {
        // Moving down, the rows below are written first, so none is overwritten before it moves.
        let i = if dy > 0 { rows - 1 - i } else { i };
        let (from_y, to_y) = if dy >= 0 { (y0 + i, y0 + i + down) } else { (y0 + down + i, y0 + i) };
        let at = |y: usize, x: usize| y.checked_mul(width)?.checked_add(x);
        let (Some(from), Some(to)) = (at(from_y, from_x), at(to_y, to_x)) else { return false };
        let within = |start: usize| start.checked_add(len).is_some_and(|end| end <= target.len());
        if within(from) && within(to) {
            target.copy_within(from..from + len, to);
        }
    }
    true
}

/// How far (`dx`, `dy`) moves the pixels of `rect`, as whole pixels across and down, and how many
/// pixels stay inside it: `None` when nothing moves, or nothing of `rect` stays in it.
fn moves(rect: PixelRect, dx: i32, dy: i32) -> Option<([usize; 2], usize)> {
    if rect.is_empty() || (dx == 0 && dy == 0) {
        return None;
    }
    let (width, height) = (usize::try_from(rect.x1.abs_diff(rect.x0)).ok()?, usize::try_from(rect.y1.abs_diff(rect.y0)).ok()?);
    let (across, down) = (usize::try_from(dx.unsigned_abs()).ok()?, usize::try_from(dy.unsigned_abs()).ok()?);
    if across >= width || down >= height {
        return None;
    }
    Some(([across, down], (width - across).checked_mul(height - down)?))
}

/// The opaque picture in `target`, `size` (width, height) pixels in rows, as egui's image: what a
/// screenshot shows. A target that is not `size` gives an empty image.
pub(crate) fn to_color_image(target: &[u32], size: (usize, usize)) -> egui::ColorImage {
    let (width, height) = size;
    if width.checked_mul(height) != Some(target.len()) {
        return egui::ColorImage::new([0, 0], Vec::new());
    }
    egui::ColorImage::new([width, height], target.iter().map(|p| egui::Color32::from_rgb((p >> 16) as u8, (p >> 8) as u8, *p as u8)).collect())
}

#[cfg(test)]
mod image_tests;
#[cfg(test)]
mod property_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod view_tests;
