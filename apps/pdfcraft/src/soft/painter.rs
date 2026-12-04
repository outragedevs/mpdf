//! Paints egui's output into the window without a GPU, and presents only what changed.
//!
//! The window's pixels live in a buffer that Windows keeps between frames (softbuffer's GDI
//! backend), so a frame draws the rectangles [`Damage`] found changed and hands the system one
//! rectangle that holds them all ([`present_bounds`]): one copy to the window per frame. Remote
//! Desktop then encodes and sends that rectangle, not the window.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::Arc;

use egui::epaint::{ClippedPrimitive, ClippedShape, ImageData, Primitive};
use egui::{TextureId, TexturesDelta};
use winit::window::Window;

use super::damage::{Damage, mix, present_bounds};
use super::marks::{mark, mesh_seed};
use super::raster::{MeshJob, PixelRect, Target, Texture, draw_mesh};
use super::stats::Painted;

/// The longest side of a texture egui may ask for. Nothing here limits it; this is what Direct3D
/// offers, so pages are cut into tiles the same way as on a GPU.
pub(crate) const MAX_TEXTURE_SIDE: usize = 16384;

struct Stored {
    texture: Texture,
    /// Changes whenever the pixels do, so what is drawn with the texture is redrawn.
    version: u64,
}

pub(crate) struct Painter {
    surface: softbuffer::Surface<Arc<Window>, Arc<Window>>,
    /// The size the surface was last given.
    size: (u32, u32),
    textures: HashMap<TextureId, Stored>,
    versions: u64,
    damage: Damage,
    /// A paint callback was skipped and said so in the log.
    warned_callback: bool,
    /// Pixels Windows says lost their picture since the last frame, to be presented again.
    exposed: Option<PixelRect>,
    /// egui's comparison of a frame's shapes with the last painted frame's, so a frame that looks
    /// the same is neither tessellated nor painted.
    tracker: egui::epaint::DamageTracker,
    /// What the window shows is not to be relied on until a frame is painted whole.
    invalidated: bool,
}

/// One mesh of a frame, with what the two passes over it share.
struct Item<'a> {
    mesh: &'a egui::Mesh,
    /// The mesh's clip rectangle, in pixels.
    clip: PixelRect,
    /// The pixels the mesh may touch.
    bounds: PixelRect,
}

impl Painter {
    pub(crate) fn new(window: &Arc<Window>) -> Result<Self, String> {
        let context = softbuffer::Context::new(Arc::clone(window)).map_err(|e| format!("no drawing context for the window: {e}"))?;
        let surface = softbuffer::Surface::new(&context, Arc::clone(window)).map_err(|e| format!("no drawing surface for the window: {e}"))?;
        Ok(Self {
            surface,
            size: (0, 0),
            textures: HashMap::new(),
            versions: 0,
            damage: Damage::default(),
            warned_callback: false,
            exposed: None,
            tracker: egui::epaint::DamageTracker::default(),
            invalidated: true,
        })
    }

    /// Sizes the surface to the window and reaches its pixels once, without presenting anything,
    /// so a window that can't be drawn this way (no device context, no bitmap for its pixels)
    /// shows before the app starts in it, while another renderer can still be chosen.
    pub(crate) fn probe(&mut self, window: &Window) -> Result<(), String> {
        let size = window.inner_size();
        // A window with no pixels yet still needs a surface to show anything: probe with one pixel.
        let width = NonZeroU32::new(size.width).unwrap_or(NonZeroU32::MIN);
        let height = NonZeroU32::new(size.height).unwrap_or(NonZeroU32::MIN);
        self.resize(width, height)?;
        // Borrowed and let go at once: nothing is drawn or presented yet.
        self.surface.buffer_mut().map(|_buffer| ()).map_err(|e| format!("the window's pixels can't be reached: {e}"))
    }

    /// The window was resized, uncovered or restored, or a frame wasn't presented: what was drawn
    /// is not to be relied on, and the next frame is painted and presented whole.
    pub(crate) fn invalidate(&mut self) {
        self.damage.invalidate();
        self.tracker.reset();
        self.invalidated = true;
    }

    /// Whether `shapes` look the same as the last frame's, by egui's [`DamageTracker`]
    /// (`textures` are the changes to be taken in before they are drawn, `feathering` how far the
    /// tessellator paints beyond an edge, in pixels). Remembers them for the next frame.
    ///
    /// [`DamageTracker`]: egui::epaint::DamageTracker
    pub(crate) fn unchanged(&mut self, shapes: &[ClippedShape], pixels_per_point: f32, textures: &TexturesDelta, feathering: f32) -> bool {
        self.tracker.set_feathering(feathering);
        self.tracker.update(shapes, pixels_per_point, textures) == egui::epaint::Damage::None
    }

    /// Whether the window's pixels can't be kept from the last frame: they were invalidated, or the
    /// window's size is not the one last painted.
    pub(crate) fn needs_whole(&self, window: &Window) -> bool {
        let size = window.inner_size();
        self.invalidated || (size.width > 0 && size.height > 0 && (size.width, size.height) != self.size)
    }

    /// Whether Windows asked for part of the window again since the last frame.
    pub(crate) fn has_exposed(&self) -> bool {
        self.exposed.is_some()
    }

    /// A frame that isn't painted still takes in its texture changes, so the textures stay those
    /// egui knows of and none of its changes is dropped unseen.
    pub(crate) fn skip(&mut self, textures: &mut TexturesDelta) {
        self.set_textures(textures);
        for id in &textures.free {
            self.textures.remove(id);
        }
        textures.clear();
    }

    /// Windows lost what the window showed in `rect` (it was uncovered, or the Remote Desktop
    /// session reconnected) and asked for it again. The buffer still holds those pixels, so the
    /// next frame presents them even if nothing in them changed; otherwise that part would stay
    /// blank until something there moved.
    pub(crate) fn expose(&mut self, rect: PixelRect) {
        self.exposed = Some(self.exposed.map_or(rect, |earlier| earlier.union(rect)));
    }

    /// Draws a frame and presents the part that changed. `screenshot` asks for the whole window's
    /// pixels as well.
    pub(crate) fn paint(
        &mut self,
        window: &Window,
        scale: f32,
        clear: egui::Color32,
        primitives: &[ClippedPrimitive],
        textures: &mut TexturesDelta,
        screenshot: bool,
    ) -> Result<(Painted, Option<egui::ColorImage>), String> {
        self.set_textures(textures);
        let painted = self.draw(window, scale, clear, primitives, screenshot);
        // Freed after painting: this frame's meshes may still show them.
        for id in &textures.free {
            self.textures.remove(id);
        }
        // The changes are taken in whether or not the window could be drawn: egui checks that
        // none is dropped unseen.
        textures.clear();
        painted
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

    fn resize(&mut self, width: NonZeroU32, height: NonZeroU32) -> Result<(), String> {
        if self.size != (width.get(), height.get()) {
            self.surface.resize(width, height).map_err(|e| format!("the window's {width}×{height} pixels couldn't be allocated: {e}"))?;
            self.size = (width.get(), height.get());
            self.damage.invalidate();
        }
        Ok(())
    }

    fn draw(
        &mut self,
        window: &Window,
        scale: f32,
        clear: egui::Color32,
        primitives: &[ClippedPrimitive],
        screenshot: bool,
    ) -> Result<(Painted, Option<egui::ColorImage>), String> {
        let size = window.inner_size();
        // A minimized window has no pixels.
        let (Some(width), Some(height)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else { return Ok((Painted::default(), None)) };
        self.resize(width, height)?;
        let mut buffer = self.surface.buffer_mut().map_err(|e| format!("the window's pixels can't be reached: {e}"))?;
        if buffer.age() == 0 {
            // A new buffer, or one the system didn't keep.
            self.damage.invalidate();
        }
        let (width, height) = (usize::try_from(size.width).unwrap_or(0), usize::try_from(size.height).unwrap_or(0));
        let window_rect = PixelRect::new(0, 0, i32::try_from(width).unwrap_or(i32::MAX), i32::try_from(height).unwrap_or(i32::MAX));
        let clear = super::raster::pack(clear) | 0xFF00_0000;

        // First pass: what does each tile of the window show?
        self.damage.begin(width, height, mix(u64::from(clear), u64::from(scale.to_bits())));
        let mut items: Vec<Item<'_>> = Vec::with_capacity(primitives.len());
        for primitive in primitives {
            let mesh = match &primitive.primitive {
                Primitive::Mesh(mesh) => mesh,
                Primitive::Callback(_) => {
                    if !core::mem::replace(&mut self.warned_callback, true) {
                        log::warn!("a paint callback was skipped: the software renderer has no GPU to run it on");
                    }
                    continue;
                }
            };
            let clip = PixelRect::from_points(primitive.clip_rect, scale).intersect(window_rect);
            let version = self.textures.get(&mesh.texture_id).map_or(0, |stored| stored.version);
            let seed = mesh_seed(mesh.texture_id, version, clip);
            let bounds = mark(&mut self.damage, mesh, clip, scale, seed);
            items.push(Item { mesh, clip, bounds });
        }
        let rects = self.damage.finish();

        // Second pass: draw the tiles that differ from the last frame.
        let mut target = Target { pixels: &mut buffer, width, height };
        let mut pixels = 0_u64;
        for rect in &rects {
            target.fill(*rect, clear);
            pixels = pixels.saturating_add(area(*rect));
            for item in &items {
                if item.bounds.intersect(*rect).is_empty() {
                    continue;
                }
                let Some(stored) = self.textures.get(&item.mesh.texture_id) else { continue };
                draw_mesh(&mut target, &MeshJob { mesh: item.mesh, texture: &stored.texture, clip: item.clip.intersect(*rect), scale });
            }
        }
        let image = screenshot.then(|| {
            egui::ColorImage::new(
                [width, height],
                buffer.iter().map(|p| egui::Color32::from_rgb((p >> 16) as u8, (p >> 8) as u8, *p as u8)).collect(),
            )
        });
        // One rectangle, or nothing: the window then keeps its picture.
        let bounds = present_bounds(&rects, self.exposed.take(), window_rect);
        let mut presented = 0_u64;
        if let Some(rect) = bounds.and_then(present_rect) {
            buffer.present_with_damage(&[rect]).map_err(|e| format!("the window couldn't be updated: {e}"))?;
            presented = bounds.map_or(0, area);
        }
        self.invalidated = false;
        Ok((Painted { pixels, presented }, image))
    }
}

/// The pixels in `rect`.
fn area(rect: PixelRect) -> u64 {
    u64::from(rect.x1.abs_diff(rect.x0)).saturating_mul(u64::from(rect.y1.abs_diff(rect.y0)))
}

fn present_rect(rect: PixelRect) -> Option<softbuffer::Rect> {
    Some(softbuffer::Rect {
        x: u32::try_from(rect.x0).ok()?,
        y: u32::try_from(rect.y0).ok()?,
        width: NonZeroU32::new(u32::try_from(rect.x1.checked_sub(rect.x0)?).ok()?)?,
        height: NonZeroU32::new(u32::try_from(rect.y1.checked_sub(rect.y0)?).ok()?)?,
    })
}
