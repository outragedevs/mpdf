use super::{Composed, Composer};
use crate::soft::raster::PixelRect;

/// A small egui window to compose: fixed contents and a fixed clock, so the same scene gives the
/// same meshes.
pub(crate) mod scene {
    use egui::epaint::ClippedPrimitive;
    use egui::{Color32, TextureHandle, TexturesDelta};

    use super::super::{Composed, Composer, FrameInput};

    /// The colour of the square image the scene shows.
    pub(crate) const IMAGE_COLOR: Color32 = Color32::from_rgb(200, 30, 40);
    /// Where the image is, in points from the window's top left corner, and its side.
    pub(crate) const IMAGE_AT: (f32, f32) = (8.0, 30.0);
    pub(crate) const IMAGE_SIDE: f32 = 12.0;

    /// One frame of the scene, ready to compose.
    pub(crate) struct FrameData {
        pub primitives: Vec<ClippedPrimitive>,
        /// Texture changes not yet taken in by a composer.
        pub textures: TexturesDelta,
        /// Width and height, in pixels.
        pub size: (usize, usize),
        pub scale: f32,
        pub clear: Color32,
    }

    impl FrameData {
        pub(crate) fn frame(&self) -> FrameInput<'_> {
            FrameInput { primitives: &self.primitives, scale: self.scale, clear: self.clear, scroll: None }
        }

        /// Composes the frame into `buffer`, taking its texture changes into `composer` around it.
        pub(crate) fn compose(&mut self, composer: &mut Composer, buffer: &mut [u32], kept: bool) -> Composed {
            let mut textures = core::mem::take(&mut self.textures);
            let composed = composer.take_in(&mut textures, |c| c.compose(buffer, self.size, kept, &self.frame()));
            self.textures = textures;
            composed
        }

        /// A zeroed buffer of this frame's size.
        pub(crate) fn buffer(&self) -> Vec<u32> {
            vec![0; self.size.0.saturating_mul(self.size.1)]
        }
    }

    pub(crate) struct Scene {
        pub ctx: egui::Context,
        /// Width and height, in pixels.
        pub size: (u32, u32),
        pub scale: f32,
        /// Seconds on the scene's clock.
        pub time: f64,
        pub text: String,
        image: Option<TextureHandle>,
    }

    impl Scene {
        pub(crate) fn new(width: u32, height: u32) -> Self {
            let ctx = egui::Context::default();
            ctx.set_visuals(egui::Visuals::light());
            Self { ctx, size: (width, height), scale: 1.0, time: 0.0, text: String::from("mPDF"), image: None }
        }

        /// Runs one pass of the scene with `events` and tessellates it. Texture changes pile up
        /// in the result until a composer takes them in.
        pub(crate) fn run(&mut self, events: Vec<egui::Event>) -> FrameData {
            let (width, height) = self.size;
            let points = egui::vec2(width as f32, height as f32) / self.scale;
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, points)),
                time: Some(self.time),
                events,
                ..egui::RawInput::default()
            };
            if let Some(viewport) = input.viewports.get_mut(&input.viewport_id) {
                viewport.native_pixels_per_point = Some(self.scale);
            }
            let image = self.image.get_or_insert_with(|| {
                let pixels = egui::ColorImage::new([4, 4], vec![IMAGE_COLOR; 16]);
                self.ctx.load_texture("scene image", pixels, egui::TextureOptions::NEAREST)
            });
            let image_id = image.id();
            let text = &mut self.text;
            let output = self.ctx.run_ui(input, |ui| {
                ui.label("Scene");
                ui.add_space(4.0);
                let (x, y) = IMAGE_AT;
                let rect = egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(IMAGE_SIDE, IMAGE_SIDE));
                ui.painter().image(image_id, rect, egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)), Color32::WHITE);
                ui.add_space(IMAGE_SIDE + 8.0);
                ui.text_edit_singleline(text);
                let _ = ui.button("Open");
            });
            let pixels_per_point = output.pixels_per_point;
            let primitives = self.ctx.tessellate(output.shapes, pixels_per_point);
            let clear = self.ctx.global_style().visuals.panel_fill;
            FrameData { primitives, textures: output.textures_delta, size: (width as usize, height as usize), scale: pixels_per_point, clear }
        }
    }

    /// A composer, a zeroed buffer of `width` × `height` pixels and the scene's first frame,
    /// whose textures the composer has already taken in.
    pub(crate) fn setup(width: u32, height: u32) -> (Composer, Vec<u32>, FrameData) {
        let mut scene = Scene::new(width, height);
        let mut frame = scene.run(Vec::new());
        let mut composer = Composer::default();
        composer.take_in(&mut frame.textures, |_| ());
        let buffer = frame.buffer();
        (composer, buffer, frame)
    }
}

use scene::{IMAGE_AT, IMAGE_COLOR, IMAGE_SIDE, Scene, setup};

fn whole(width: i32, height: i32) -> Option<PixelRect> {
    Some(PixelRect::new(0, 0, width, height))
}

#[test]
fn an_unchanged_second_frame_redraws_and_presents_nothing() {
    let (mut c, mut buf, scene) = setup(64, 48);
    let first = c.compose(&mut buf, (64, 48), true, &scene.frame());
    assert_eq!(first.present, whole(64, 48), "the first frame is drawn whole");
    assert!(first.painted.pixels > 0);
    let second = c.compose(&mut buf, (64, 48), true, &scene.frame());
    assert_eq!(second.redrawn, Vec::new());
    assert_eq!(second.present, None);
    assert_eq!(second.painted.pixels, 0);
}

#[test]
fn a_failed_present_paints_the_whole_next_frame() {
    let (mut c, mut buf, scene) = setup(64, 48);
    c.compose(&mut buf, (64, 48), true, &scene.frame());
    c.present_failed();
    assert!(c.needs_whole((64, 48)));
    let next = c.compose(&mut buf, (64, 48), true, &scene.frame());
    assert_eq!(next.present, Some(PixelRect::new(0, 0, 64, 48)));
    assert!(!c.needs_whole((64, 48)), "a frame drawn whole is relied on again");
}

#[test]
fn an_exposed_area_whose_present_failed_is_asked_for_again() {
    let (mut c, mut buf, scene) = setup(64, 48);
    c.compose(&mut buf, (64, 48), true, &scene.frame());
    let rect = PixelRect::new(4, 4, 20, 20);
    c.expose(rect);
    assert!(c.has_exposed());
    let answered = c.compose(&mut buf, (64, 48), true, &scene.frame());
    assert_eq!(answered.present, Some(rect), "nothing changed: the kept pixels are presented");
    assert!(!c.has_exposed());
    c.present_failed();
    assert!(c.has_exposed(), "the area never reached the window");
    c.compose(&mut buf, (64, 48), true, &scene.frame());
    assert!(!c.has_exposed());
}

#[test]
fn a_buffer_the_system_did_not_keep_is_painted_whole() {
    let (mut c, mut buf, scene) = setup(64, 48);
    c.compose(&mut buf, (64, 48), true, &scene.frame());
    let full = buf.clone();
    buf.fill(0x00DE_ADBE);
    let next = c.compose(&mut buf, (64, 48), false, &scene.frame());
    assert_eq!(next.present, whole(64, 48));
    assert_eq!(next.redrawn, vec![PixelRect::new(0, 0, 64, 48)]);
    assert!(buf == full, "the lost pixels are all drawn again");
}

#[test]
fn a_resized_window_is_painted_whole() {
    let mut scene = Scene::new(64, 48);
    let mut c = Composer::default();
    let mut frame = scene.run(Vec::new());
    let mut buf = frame.buffer();
    frame.compose(&mut c, &mut buf, true);
    assert!(!c.needs_whole((64, 48)));
    assert!(!c.needs_whole((0, 0)), "a minimised window keeps its pixels");
    assert!(c.needs_whole((80, 48)));
    scene.size = (80, 48);
    let mut frame = scene.run(Vec::new());
    let mut buf = frame.buffer();
    let next = frame.compose(&mut c, &mut buf, true);
    assert_eq!(next.present, whole(80, 48));
}

#[test]
fn a_target_of_the_wrong_length_paints_nothing() {
    let (mut c, _, scene) = setup(64, 48);
    let mut short = vec![0_u32; 10];
    assert_eq!(c.compose(&mut short, (64, 48), true, &scene.frame()), Composed::default());
    assert_eq!(short, vec![0; 10]);
    let mut none: Vec<u32> = Vec::new();
    assert_eq!(c.compose(&mut none, (0, 48), true, &scene.frame()), Composed::default(), "a window without pixels");
    assert_eq!(c.compose(&mut none, (usize::MAX, 2), true, &scene.frame()), Composed::default(), "a size too large to hold");
    assert!(c.needs_whole((64, 48)), "nothing was drawn, so nothing is relied on");
}

#[test]
fn texture_changes_are_taken_in_even_when_nothing_is_drawn() {
    let mut scene = Scene::new(64, 48);
    let mut frame = scene.run(Vec::new());
    let mut c = Composer::default();
    let mut buf = frame.buffer();
    // Without the textures the image draws nothing.
    let mut bare = Composer::default();
    bare.compose(&mut buf, (64, 48), true, &frame.frame());
    let (x, y) = (IMAGE_AT.0 as usize + IMAGE_SIDE as usize / 2, IMAGE_AT.1 as usize + IMAGE_SIDE as usize / 2);
    let at = y * 64 + x;
    let image = crate::soft::raster::pack(IMAGE_COLOR) | 0xFF00_0000;
    assert_ne!(buf.get(at).copied(), Some(image), "a mesh whose texture is unknown is not drawn");

    c.take_in(&mut frame.textures, |_| ());
    assert!(frame.textures.is_empty(), "the changes are cleared once taken in");
    // The next pass has no texture changes; the image still comes from the ones taken in.
    let mut next = scene.run(Vec::new());
    assert!(next.textures.set.is_empty());
    let mut buf = next.buffer();
    next.compose(&mut c, &mut buf, true);
    assert_eq!(buf.get(at).copied(), Some(image));
}

#[test]
fn a_texture_freed_in_a_frame_is_still_drawn_by_that_frame() {
    let (mut c, _, mut frame) = setup(64, 48);
    let mut buf = frame.buffer();
    let image_id = frame.primitives.iter().find_map(|p| match &p.primitive {
        egui::epaint::Primitive::Mesh(mesh) if mesh.texture_id != egui::TextureId::default() => Some(mesh.texture_id),
        _ => None,
    });
    let Some(image_id) = image_id else { panic!("the scene shows an image") };
    frame.textures.free.insert(image_id);
    let (x, y) = (IMAGE_AT.0 as usize + 2, IMAGE_AT.1 as usize + 2);
    let image = crate::soft::raster::pack(IMAGE_COLOR) | 0xFF00_0000;
    frame.compose(&mut c, &mut buf, true);
    assert_eq!(buf.get(y * 64 + x).copied(), Some(image), "freed after drawing");
    let mut after = frame.buffer();
    c.invalidate();
    c.compose(&mut after, (64, 48), true, &frame.frame());
    assert_ne!(after.get(y * 64 + x).copied(), Some(image), "gone once freed");
}

#[test]
fn a_screenshot_is_the_opaque_picture_or_empty() {
    let image = super::to_color_image(&[0xFF11_2233, 0x0044_5566], (2, 1));
    assert_eq!(image.size, [2, 1]);
    assert_eq!(image.pixels, vec![egui::Color32::from_rgb(0x11, 0x22, 0x33), egui::Color32::from_rgb(0x44, 0x55, 0x66)]);
    assert_eq!(super::to_color_image(&[0; 3], (2, 2)).size, [0, 0]);
    assert_eq!(super::to_color_image(&[], (usize::MAX, 2)).size, [0, 0]);
}
