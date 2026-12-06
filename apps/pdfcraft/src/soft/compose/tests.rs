use super::{Composed, Composer};
use crate::soft::raster::PixelRect;

/// A small egui window to compose: fixed contents and a fixed clock, so the same scene gives the
/// same meshes.
pub(crate) mod scene {
    use egui::epaint::ClippedPrimitive;
    use egui::{Color32, TextureHandle, TexturesDelta};

    use super::super::{Composed, Composer, FrameInput};
    use crate::soft::damage::ScrollRegion;
    use crate::soft::raster::PixelRect;
    use pdfcraft_ui_egui::scroll_shift::{self, ContentMark};

    /// One thing that happens to the window between two frames.
    #[derive(Clone, Debug, PartialEq)]
    pub(crate) enum Step {
        /// The window's new width and height, in pixels; either may be 0 (minimised).
        Resize(u32, u32),
        /// New pixels per point (the window moved to a screen of another scale).
        Scale(f32),
        /// The list scrolled by this many points (down when positive), without telling the
        /// painter: its region is not published from now on.
        Scroll(f32),
        /// The list's content moved this many points on screen (up when negative, as when
        /// scrolling down), and from now on every frame publishes the list's scroll region and
        /// offset, as the page view does for the CPU painter.
        ScrollShifted(f32),
        /// The list's content moved this many points across the screen (left when negative, as
        /// when scrolling right), and from now on every frame publishes the list's scroll region.
        /// Only a [`Scene::wide`] list scrolls across.
        ScrollShiftedAcross(f32),
        /// The menu opens, or closes.
        ToggleMenu,
        /// The pointer moved here, in points.
        Hover(f32, f32),
        /// The pointer moved onto the middle of the button with the tooltip, where the last pass
        /// put it (nowhere before the first pass).
        HoverButton,
        /// A character typed into the focused field.
        Type(char),
        /// The clock moves on this many milliseconds (the caret blinks, a tooltip shows).
        Tick(u32),
        /// The system lost this part of the window's picture and asks for it again. The scene
        /// itself does not change.
        Expose(PixelRect),
        /// The image's pixels change.
        TextureEdit,
        /// A frame where nothing happened.
        Nothing,
    }

    /// The colour of the square image the scene shows.
    pub(crate) const IMAGE_COLOR: Color32 = Color32::from_rgb(200, 30, 40);
    /// The colour of the backdrop (`Scene::backdrop`).
    const BACKDROP: Color32 = Color32::from_rgb(0xE4, 0xE6, 0xEA);
    /// The colour of the fill under the list alone (`Scene::view_backdrop`).
    const VIEW_BACKDROP: Color32 = Color32::from_rgb(0xD8, 0xDC, 0xE2);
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
        /// The list's scroll region, when the scene publishes it.
        pub scroll: Option<ScrollRegion>,
        /// What the scene says floats over the list (`FrameInput::floating`): the open menu, and
        /// the list's left part, so lines that scroll with the list are drawn as floating too.
        pub floating: Vec<PixelRect>,
    }

    impl FrameData {
        pub(crate) fn frame(&self) -> FrameInput<'_> {
            FrameInput { primitives: &self.primitives, scale: self.scale, clear: self.clear, scroll: self.scroll, floating: &self.floating }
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
        /// Points the list is scrolled down by, and right by.
        pub scroll: f32,
        pub scroll_x: f32,
        /// The list's lines are several windows wide, and it scrolls across as well as down.
        pub wide: bool,
        /// Whether the menu is open, and where, in points.
        pub menu: bool,
        pub menu_at: egui::Pos2,
        /// Whether the text field holds the keyboard focus (its caret shows, and blinks).
        pub focused: bool,
        /// Reduced visual effects: no animations, and a caret that does not blink.
        pub reduced_effects: bool,
        /// Where the last pass put the button with the tooltip, in points.
        pub button: Option<egui::Rect>,
        /// Whether each frame publishes the list's scroll region.
        pub publishing: bool,
        /// The most the list is tall, in points, and how many lines it holds.
        pub list_height: f32,
        pub lines: usize,
        /// A stationary fill behind everything, as the page view's pasteboard: it covers the list
        /// but for a strip at the window's left edge.
        pub backdrop: bool,
        /// How far, in points, the list sits right of and below where the layout puts it, so
        /// its region starts anywhere against the tiles.
        pub list_inset: egui::Vec2,
        /// A stationary fill under the list alone, painted before it with the list's own clip, as
        /// the page area's backdrop is when nothing sits above the pages.
        pub view_backdrop: bool,
        /// Whether the list's left part is told as floating while it is published.
        pub floating_left: bool,
        /// How often the image was edited.
        edits: u32,
        image: Option<TextureHandle>,
    }

    impl Scene {
        pub(crate) fn new(width: u32, height: u32) -> Self {
            let ctx = egui::Context::default();
            ctx.set_visuals(egui::Visuals::light());
            Self {
                ctx,
                size: (width, height),
                scale: 1.0,
                time: 0.0,
                text: String::from("mPDF"),
                scroll: 0.0,
                scroll_x: 0.0,
                wide: false,
                menu: false,
                menu_at: egui::pos2(40.0, 20.0),
                focused: false,
                reduced_effects: false,
                button: None,
                publishing: false,
                list_height: 90.0,
                lines: 30,
                backdrop: false,
                list_inset: egui::Vec2::ZERO,
                view_backdrop: false,
                floating_left: true,
                edits: 0,
                image: None,
            }
        }

        /// Lets `step` happen and runs the next pass. A window without pixels gives no frame (the
        /// step still changes the scene).
        pub(crate) fn step(&mut self, step: &Step) -> Option<FrameData> {
            let mut events = Vec::new();
            match step {
                Step::Resize(width, height) => self.size = (*width, *height),
                Step::Scale(scale) => self.scale = *scale,
                Step::Scroll(by) => {
                    self.scroll = (self.scroll + by).clamp(0.0, MAX_SCROLL);
                    self.publishing = false;
                }
                Step::ScrollShifted(by) => {
                    self.scroll = (self.scroll - by).clamp(0.0, MAX_SCROLL);
                    self.publishing = true;
                }
                Step::ScrollShiftedAcross(by) => {
                    self.scroll_x = (self.scroll_x - by).clamp(0.0, MAX_SCROLL);
                    self.publishing = true;
                }
                Step::ToggleMenu => self.menu = !self.menu,
                Step::Hover(x, y) => events.push(egui::Event::PointerMoved(egui::pos2(*x, *y))),
                Step::HoverButton => events.extend(self.button.map(|button| egui::Event::PointerMoved(button.center()))),
                Step::Type(c) => events.push(egui::Event::Text(c.to_string())),
                Step::Tick(ms) => self.time += f64::from(*ms) / 1000.0,
                Step::TextureEdit => self.edit_image(),
                Step::Expose(_) | Step::Nothing => {}
            }
            let (width, height) = self.size;
            (width > 0 && height > 0).then(|| self.run(events))
        }

        /// Changes the image's pixels: mostly a patch of one corner, every third time the whole
        /// image at another size.
        fn edit_image(&mut self) {
            self.edits = self.edits.wrapping_add(1);
            let Some(image) = self.image.as_mut() else { return };
            let shade = (self.edits.wrapping_mul(53) % 256) as u8;
            let color = Color32::from_rgb(shade, 255 - shade, 90);
            if self.edits.is_multiple_of(3) {
                let side = 2 + (self.edits % 5) as usize;
                image.set(egui::ColorImage::new([side, side], vec![color; side * side]), egui::TextureOptions::LINEAR);
            } else {
                let at = (self.edits % 2) as usize;
                image.set_partial([at, at], egui::ColorImage::new([2, 2], vec![color; 4]), egui::TextureOptions::NEAREST);
            }
        }

        /// Runs one pass of the scene with `events` and tessellates it. Texture changes pile up
        /// in the result until a composer takes them in.
        pub(crate) fn run(&mut self, events: Vec<egui::Event>) -> FrameData {
            let reduced = self.reduced_effects;
            let animation_time = egui::Style::default().animation_time;
            self.ctx.all_styles_mut(|style| {
                style.visuals.text_cursor.blink = !reduced;
                style.animation_time = if reduced { 0.0 } else { animation_time };
            });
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
            let (text, scroll, scroll_x, wide, menu, focused) = (&mut self.text, self.scroll, self.scroll_x, self.wide, self.menu, self.focused);
            let menu_at = self.menu_at;
            let (backdrop, list_inset, view_backdrop) = (self.backdrop, self.list_inset, self.view_backdrop);
            let (list_height, lines) = (self.list_height, self.lines);
            let mut button = None;
            // Where the list is on screen and where its content was placed, in points.
            let mut list = None;
            let mut menu_rect = None;
            let output = self.ctx.run_ui(input, |ui| {
                if backdrop {
                    let screen = ui.ctx().content_rect();
                    ui.painter().rect_filled(egui::Rect::from_min_max(egui::pos2(screen.min.x + 3.0, screen.min.y), screen.max), 0.0, BACKDROP);
                }
                ui.label("Scene");
                ui.add_space(4.0);
                let (x, y) = IMAGE_AT;
                let rect = egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(IMAGE_SIDE, IMAGE_SIDE));
                ui.painter().image(image_id, rect, egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)), Color32::WHITE);
                ui.add_space(IMAGE_SIDE + 8.0);
                let field = ui.text_edit_singleline(text);
                if focused && !field.has_focus() {
                    field.request_focus();
                }
                button = Some(ui.button("Open").on_hover_text("Opens a document").rect);
                let mut content_origin = None;
                ui.add_space(list_inset.y);
                let behind = ui.painter().add(egui::Shape::Noop);
                let mut room = ui.available_rect_before_wrap();
                room.min.x += list_inset.x;
                let area = if wide { egui::ScrollArea::both().horizontal_scroll_offset(scroll_x) } else { egui::ScrollArea::vertical() };
                let area = area.max_height(list_height).vertical_scroll_offset(scroll);
                // Clipped to where it was put, as a panel clips what it holds: the list's own clip
                // starts where the list does.
                let out = ui
                    .scope_builder(egui::UiBuilder::new().max_rect(room), |ui| {
                        ui.set_clip_rect(room.intersect(ui.clip_rect()));
                        area.show_viewport(ui, |ui, _| {
                            content_origin = Some(ui.max_rect().min);
                            // As the page view marks its own shapes (`scroll_shift::ContentMark`).
                            scroll_shift::mark_content(ui, ContentMark::Start);
                            for line in 0..lines {
                                if wide {
                                    // Never wrapped, so the line is as wide as its words.
                                    ui.add(
                                        egui::Label::new(format!("Line {line} of the list, {}", "and it goes on to the right, ".repeat(12))).extend(),
                                    );
                                } else {
                                    ui.label(format!("Line {line} of the list"));
                                }
                            }
                            scroll_shift::mark_content(ui, ContentMark::End);
                        })
                    })
                    .inner;
                let viewport = out.inner_rect.intersect(ui.clip_rect());
                if view_backdrop {
                    ui.painter().with_clip_rect(viewport).set(behind, egui::Shape::rect_filled(viewport, 0.0, VIEW_BACKDROP));
                }
                list = content_origin.map(|origin| (viewport, origin));
                if menu {
                    let shown =
                        egui::Area::new(egui::Id::unique("scene menu")).order(egui::Order::Foreground).fixed_pos(menu_at).show(ui.ctx(), |ui| {
                            egui::Frame::menu(ui.style()).show(ui, |ui| {
                                let _ = ui.button("Save");
                                let _ = ui.button("Print");
                                ui.separator();
                                let _ = ui.button("Close");
                            });
                        });
                    menu_rect = Some(shown.response.rect.expand(8.0));
                }
            });
            self.button = button;
            let pixels_per_point = output.pixels_per_point;
            let primitives = self.ctx.tessellate(output.shapes, pixels_per_point);
            let clear = self.ctx.global_style().visuals.panel_fill;
            let size = (width as usize, height as usize);
            let scroll = list
                .filter(|_| self.publishing)
                .and_then(|(viewport, origin)| Some((viewport, published_offset(viewport, origin, pixels_per_point)?)))
                .and_then(|(viewport, offset)| ScrollRegion::from_shift(viewport, offset, pixels_per_point, size));
            let left = list
                .filter(|_| self.publishing && self.floating_left)
                .map(|(viewport, _)| egui::Rect::from_min_max(viewport.min, egui::pos2(viewport.min.x + viewport.width() * 0.4, viewport.max.y)));
            let floating = menu_rect.into_iter().chain(left).map(|rect| PixelRect::from_points(rect, pixels_per_point)).collect();
            FrameData { primitives, textures: output.textures_delta, size, scale: pixels_per_point, clear, scroll, floating }
        }
    }

    /// The most the list scrolls, in points.
    const MAX_SCROLL: f32 = 2000.0;

    /// The offset the page view publishes for content placed at `origin` in `viewport` (both in
    /// points), measured as it measures it: `None` when the content is off the pixel grid.
    fn published_offset(viewport: egui::Rect, origin: egui::Pos2, scale: f32) -> Option<[i32; 2]> {
        let axis = |region: f32, content: f32| {
            let exact = content * scale;
            ((exact - exact.round()).abs() <= 1.0 / 16.0).then(|| ((region * scale).round() - exact.round()) as i32)
        };
        Some([axis(viewport.min.x, origin.x)?, axis(viewport.min.y, origin.y)?])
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

fn whole(width: i32, height: i32) -> Vec<PixelRect> {
    vec![PixelRect::new(0, 0, width, height)]
}

#[test]
fn an_unchanged_second_frame_redraws_and_presents_nothing() {
    let (mut c, mut buf, scene) = setup(64, 48);
    let first = c.compose(&mut buf, (64, 48), true, &scene.frame());
    assert_eq!(first.present, whole(64, 48), "the first frame is drawn whole");
    assert!(first.painted.pixels > 0);
    let second = c.compose(&mut buf, (64, 48), true, &scene.frame());
    assert_eq!(second.redrawn, Vec::new());
    assert_eq!(second.present, Vec::new());
    assert_eq!(second.painted.pixels, 0);
}

#[test]
fn a_failed_present_paints_the_whole_next_frame() {
    let (mut c, mut buf, scene) = setup(64, 48);
    c.compose(&mut buf, (64, 48), true, &scene.frame());
    c.present_failed();
    assert!(c.needs_whole((64, 48)));
    let next = c.compose(&mut buf, (64, 48), true, &scene.frame());
    assert_eq!(next.present, vec![PixelRect::new(0, 0, 64, 48)]);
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
    assert_eq!(answered.present, vec![rect], "nothing changed: the kept pixels are presented");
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

/// `rect` of a `width`-wide buffer of numbered pixels, moved by (`dx`, `dy`) as `shift_rows` should:
/// a pixel whose source was inside the region takes it, anything else keeps what it held.
fn shifted_by_hand(before: &[u32], width: usize, rect: PixelRect, dx: i32, dy: i32) -> Vec<u32> {
    let mut after = before.to_vec();
    for y in rect.y0..rect.y1 {
        for x in rect.x0..rect.x1 {
            let (sx, sy) = (x - dx, y - dy);
            if (rect.x0..rect.x1).contains(&sx) && (rect.y0..rect.y1).contains(&sy) {
                after[y as usize * width + x as usize] = before[sy as usize * width + sx as usize];
            }
        }
    }
    after
}

#[test]
fn rows_move_by_the_scroll_and_nothing_outside_the_region_changes() {
    let (width, height) = (8_usize, 6_usize);
    let before: Vec<u32> = (0..(width * height) as u32).collect();
    for (rect, dx, dy) in [
        (PixelRect::new(0, 1, 8, 5), 0, -2),
        (PixelRect::new(0, 1, 8, 5), 0, 2),
        (PixelRect::new(0, 1, 8, 5), 1, 0),
        (PixelRect::new(2, 1, 7, 5), 1, -2),
        (PixelRect::new(2, 1, 7, 5), -3, 1),
        (PixelRect::new(1, 0, 8, 6), -1, 5),
    ] {
        let mut buffer = before.clone();
        assert!(super::shift_rows(&mut buffer, width, rect, dx, dy), "{rect:?} by ({dx}, {dy}) moves");
        assert_eq!(buffer, shifted_by_hand(&before, width, rect, dx, dy), "{rect:?} by ({dx}, {dy})");
    }
}

#[test]
fn pixels_kept_in_place_neither_move_nor_are_overwritten() {
    let (width, height) = (8_usize, 6_usize);
    let before: Vec<u32> = (0..(width * height) as u32).collect();
    let keep = [PixelRect::new(0, 0, 2, 6), PixelRect::new(5, 2, 8, 4), PixelRect::new(6, 3, 8, 6)];
    let kept = |x: usize, y: usize| keep.iter().any(|k| (k.x0..k.x1).contains(&(x as i32)) && (k.y0..k.y1).contains(&(y as i32)));
    for (rect, dx, dy) in [(PixelRect::new(0, 1, 8, 5), 0, -2), (PixelRect::new(0, 1, 8, 6), 0, 2), (PixelRect::new(1, 0, 8, 6), 0, 1)] {
        let mut buffer = before.clone();
        let (written, count) = super::shift_rows_except(&mut buffer, width, rect, dx, dy, &keep).expect("the move fits");
        let moved = shifted_by_hand(&before, width, rect, dx, dy);
        let mut expected_count = 0;
        for y in 0..height {
            for x in 0..width {
                let at = y * width + x;
                let (inside, from) = ((rect.y0..rect.y1).contains(&(y as i32)), (rect.y0..rect.y1).contains(&(y as i32 - dy)));
                let written_here = inside && from && (rect.x0..rect.x1).contains(&(x as i32)) && !kept(x, y);
                if written_here {
                    expected_count += 1;
                    assert_eq!(buffer[at], moved[at], "{rect:?} by ({dx}, {dy}): pixel ({x}, {y}) moved");
                    assert!(
                        !written.intersect(PixelRect::new(x as i32, y as i32, x as i32 + 1, y as i32 + 1)).is_empty(),
                        "({x}, {y}) is in {written:?}"
                    );
                } else {
                    assert_eq!(buffer[at], before[at], "{rect:?} by ({dx}, {dy}): pixel ({x}, {y}) kept");
                }
            }
        }
        assert_eq!(count, expected_count, "{rect:?} by ({dx}, {dy})");
    }
    // A move across moves every pixel, kept or not: pixels left in a row could be overwritten.
    let rect = PixelRect::new(0, 1, 8, 5);
    let mut buffer = before.clone();
    assert!(super::shift_rows_except(&mut buffer, width, rect, 1, -1, &keep).is_some());
    assert_eq!(buffer, shifted_by_hand(&before, width, rect, 1, -1));
}

#[test]
fn a_shift_larger_than_the_region_moves_nothing() {
    let (width, height) = (8_usize, 6_usize);
    let before: Vec<u32> = (0..(width * height) as u32).collect();
    let rect = PixelRect::new(2, 1, 7, 5);
    for (dx, dy) in [(0, 4), (0, -4), (5, 0), (-5, 1), (i32::MIN, 0), (0, i32::MIN), (i32::MAX, i32::MAX), (0, 0)] {
        let mut buffer = before.clone();
        assert!(!super::shift_rows(&mut buffer, width, rect, dx, dy), "by ({dx}, {dy}) is refused");
        assert_eq!(buffer, before, "by ({dx}, {dy})");
    }
    // Regions that aren't inside the buffer, and buffers that aren't `width` wide: nothing moves.
    for (rect, width) in [
        (PixelRect::new(-1, 1, 7, 5), 8),
        (PixelRect::new(2, 1, 9, 5), 8),
        (PixelRect::new(2, 1, 7, 7), 8),
        (PixelRect::new(i32::MIN, i32::MIN, i32::MAX, i32::MAX), 8),
        (PixelRect::new(5, 1, 2, 5), 8),
        (PixelRect::new(2, 1, 7, 5), 0),
        (PixelRect::new(2, 1, 7, 5), 7),
        (PixelRect::new(2, 1, 7, 5), usize::MAX),
    ] {
        let mut buffer = before.clone();
        assert!(!super::shift_rows(&mut buffer, width, rect, 1, 1), "{rect:?} in a buffer {width} wide is refused");
        assert_eq!(buffer, before, "{rect:?} in a buffer {width} wide");
    }
}

#[test]
fn the_page_views_marks_leave_a_frame_unchanged() {
    use egui::epaint::ClippedShape;
    use pdfcraft_ui_egui::scroll_shift::ContentMark;
    let clip = egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(100.0, 80.0));
    let mark = |mark: ContentMark| ClippedShape {
        clip_rect: clip,
        shape: egui::Shape::Callback(egui::PaintCallback { rect: clip, callback: std::sync::Arc::new(mark) }),
        transform_after_tessellation: Default::default(),
    };
    let fill = ClippedShape {
        clip_rect: clip,
        shape: egui::Shape::rect_filled(clip.shrink(5.0), 0.0, egui::Color32::WHITE),
        transform_after_tessellation: Default::default(),
    };
    let mut shapes = vec![mark(ContentMark::Start), fill.clone(), mark(ContentMark::End)];
    let mut composer = Composer::default();
    let textures = egui::TexturesDelta::default();
    assert!(!composer.unchanged(&mut shapes, 1.0, &textures, 1.0), "the first frame is new");
    assert!(composer.unchanged(&mut shapes, 1.0, &textures, 1.0), "the same frame again, marks and all, is unchanged");
    // Marks must be restored intact in place so tessellation still sees them.
    assert!(matches!(&shapes[0].shape, egui::Shape::Callback(cb) if pdfcraft_ui_egui::scroll_shift::content_mark(cb) == Some(ContentMark::Start)));
    assert!(matches!(&shapes[2].shape, egui::Shape::Callback(cb) if pdfcraft_ui_egui::scroll_shift::content_mark(cb) == Some(ContentMark::End)));
    // Any other callback still counts as changed, as egui's tracker has it.
    let other = ClippedShape {
        clip_rect: clip,
        shape: egui::Shape::Callback(egui::PaintCallback { rect: clip, callback: std::sync::Arc::new(()) }),
        transform_after_tessellation: Default::default(),
    };
    let mut with_other = vec![fill.clone(), other];
    composer.unchanged(&mut with_other, 1.0, &textures, 1.0);
    assert!(!composer.unchanged(&mut with_other, 1.0, &textures, 1.0), "a callback that paints counts as changed");
}

/// What the window shows after `composed` is handed to it from `buffer` (`width` pixels a row):
/// the window moves its own pixels as `ScrollPresent` says (as `ScrollDC` does), then copies the
/// rest from the buffer; or, when `copy_moved`, copies the moved pixels instead, as when the
/// window can't move them; or copies the one `present` rectangle.
pub(super) fn show(window: &mut [u32], buffer: &[u32], width: usize, composed: &super::Composed, copy_moved: bool) {
    let copy = |window: &mut [u32], rect: PixelRect| {
        let (x0, x1) = (rect.x0.max(0) as usize, (rect.x1.max(0) as usize).min(width));
        for y in rect.y0.max(0) as usize..rect.y1.max(0) as usize {
            let row = y * width + x0..y * width + x1.max(x0);
            if let (Some(to), Some(from)) = (window.get_mut(row.clone()), buffer.get(row)) {
                to.copy_from_slice(from);
            }
        }
    };
    match (&composed.scroll, copy_moved) {
        (Some(scroll), false) => {
            let before = window.to_vec();
            let area = scroll.area;
            for y in scroll.moved.y0..scroll.moved.y1 {
                for x in scroll.moved.x0..scroll.moved.x1 {
                    let (sx, sy) = (x - scroll.dx, y - scroll.dy);
                    if (area.x0..area.x1).contains(&sx) && (area.y0..area.y1).contains(&sy) {
                        window[y as usize * width + x as usize] = before[sy as usize * width + sx as usize];
                    }
                }
            }
            scroll.copy.iter().for_each(|rect| copy(window, *rect));
        }
        (Some(scroll), true) => {
            copy(window, scroll.moved);
            scroll.copy.iter().for_each(|rect| copy(window, *rect));
        }
        (None, _) => {
            for rect in &composed.present {
                copy(window, *rect);
            }
        }
    }
}

#[test]
fn patching_one_atlas_block_only_redraws_shapes_sampling_that_block() {
    use egui::epaint::{ClippedPrimitive, ImageDelta, Mesh, Primitive};
    use egui::{Color32, ColorImage, Rect, TextureId, TextureOptions, TexturesDelta, pos2};

    let size = (256_usize, 256_usize);
    let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(256.0, 256.0));
    let id = TextureId::Managed(0);

    let build_primitives = || {
        let mut mesh = Mesh::with_texture(id);
        // Solid fill at UV (0, 0) in top-left tile (0..64, 0..64).
        mesh.add_rect_with_uv(Rect::from_min_max(pos2(8.0, 8.0), pos2(40.0, 40.0)), Rect::ZERO, Color32::from_rgb(200, 180, 160));
        // Textured quad sampling block (0, 0) in top-right tile (128..192, 0..64).
        mesh.add_rect_with_uv(
            Rect::from_min_max(pos2(136.0, 8.0), pos2(168.0, 40.0)),
            Rect::from_min_max(pos2(10.0 / 256.0, 10.0 / 128.0), pos2(30.0 / 256.0, 30.0 / 128.0)),
            Color32::WHITE,
        );
        // Textured quad sampling block (2, 1) in bottom-right tile (128..192, 128..192).
        mesh.add_rect_with_uv(
            Rect::from_min_max(pos2(136.0, 136.0), pos2(168.0, 168.0)),
            Rect::from_min_max(pos2(140.0 / 256.0, 70.0 / 128.0), pos2(170.0 / 256.0, 100.0 / 128.0)),
            Color32::WHITE,
        );
        vec![ClippedPrimitive { clip_rect: screen, primitive: Primitive::Mesh(mesh) }]
    };

    let primitives = build_primitives();
    let frame = super::FrameInput { primitives: &primitives, scale: 1.0, clear: Color32::from_rgb(240, 240, 240), scroll: None, floating: &[] };
    let mut composer = Composer::default();
    let mut buffer = vec![0_u32; size.0 * size.1];

    let delta_with = |update: ImageDelta| {
        let mut delta = TexturesDelta::default();
        delta.set.entry(id).or_default().push(update);
        delta
    };

    // Frame 1: initial 256x128 atlas.
    let mut init = delta_with(ImageDelta::full(ColorImage::new([256, 128], vec![Color32::WHITE; 256 * 128]), TextureOptions::LINEAR));
    composer.take_in(&mut init, |c| c.compose(&mut buffer, size, true, &frame));

    // Frame 2: partial patch in block (2, 1) only.
    let mut patch_c =
        delta_with(ImageDelta::partial([140, 70], ColorImage::new([30, 30], vec![Color32::from_rgb(20, 120, 220); 30 * 30]), TextureOptions::LINEAR));
    let composed = composer.take_in(&mut patch_c, |c| c.compose(&mut buffer, size, true, &frame));
    let touches = |rect: PixelRect| composed.redrawn.iter().any(|r| !r.intersect(rect).is_empty());
    assert!(touches(PixelRect::new(136, 136, 168, 168)), "patched block's quad must redraw: {:?}", composed.redrawn);
    assert!(!touches(PixelRect::new(8, 8, 40, 40)), "unrelated solid fill must not redraw: {:?}", composed.redrawn);
    assert!(!touches(PixelRect::new(136, 8, 168, 40)), "unrelated textured quad must not redraw: {:?}", composed.redrawn);
    let mut full = vec![0_u32; size.0 * size.1];
    composer.compose(&mut full, size, false, &frame);
    assert_eq!(buffer, full, "incremental block patch matches full repaint");

    // Frame 3: partial patch in block (0, 0) only; quad C in block (2, 1) stays untouched.
    let mut patch_b =
        delta_with(ImageDelta::partial([10, 10], ColorImage::new([20, 20], vec![Color32::from_rgb(220, 40, 60); 20 * 20]), TextureOptions::LINEAR));
    let composed = composer.take_in(&mut patch_b, |c| c.compose(&mut buffer, size, true, &frame));
    let touches = |rect: PixelRect| composed.redrawn.iter().any(|r| !r.intersect(rect).is_empty());
    assert!(touches(PixelRect::new(136, 8, 168, 40)), "quad in patched block (0, 0) must redraw: {:?}", composed.redrawn);
    assert!(!touches(PixelRect::new(136, 136, 168, 168)), "quad in unpatched block (2, 1) must not redraw: {:?}", composed.redrawn);
    composer.compose(&mut full, size, false, &frame);
    assert_eq!(buffer, full, "incremental block (0, 0) patch matches full repaint");

    // Frame 4: partial patch that changes TextureOptions must invalidate the whole texture.
    let mut opts_change = delta_with(ImageDelta::partial([140, 70], ColorImage::new([2, 2], vec![Color32::BLACK; 4]), TextureOptions::NEAREST));
    let composed = composer.take_in(&mut opts_change, |c| c.compose(&mut buffer, size, true, &frame));
    let touches = |rect: PixelRect| composed.redrawn.iter().any(|r| !r.intersect(rect).is_empty());
    assert!(touches(PixelRect::new(136, 8, 168, 40)), "options change must invalidate all quads: {:?}", composed.redrawn);
    assert!(touches(PixelRect::new(136, 136, 168, 168)), "options change must invalidate all quads: {:?}", composed.redrawn);
    composer.compose(&mut full, size, false, &frame);
    assert_eq!(buffer, full, "options-change patch matches full repaint");
}

#[test]
fn growing_atlas_preserving_prefix_keeps_solid_fills_and_redraws_textured_quads() {
    use egui::epaint::{ClippedPrimitive, ImageDelta, Mesh, Primitive};
    use egui::{Color32, ColorImage, Rect, TextureId, TextureOptions, TexturesDelta, pos2};

    let size = (256_usize, 256_usize);
    let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(256.0, 256.0));
    let id = TextureId::Managed(0);
    let delta_with = |update: ImageDelta| {
        let mut delta = TexturesDelta::default();
        delta.set.entry(id).or_default().push(update);
        delta
    };

    let mut mesh = Mesh::with_texture(id);
    // Solid fill at UV (0, 0) (`v == 0.0`).
    mesh.add_rect_with_uv(Rect::from_min_max(pos2(8.0, 8.0), pos2(40.0, 40.0)), Rect::ZERO, Color32::from_rgb(50, 90, 180));
    // Textured quad with `v > 0.0` whose sampled texels shift when height doubles.
    mesh.add_rect_with_uv(
        Rect::from_min_max(pos2(136.0, 136.0), pos2(168.0, 168.0)),
        Rect::from_min_max(pos2(0.1, 0.25), pos2(0.3, 0.75)),
        Color32::WHITE,
    );
    let primitives = vec![ClippedPrimitive { clip_rect: screen, primitive: Primitive::Mesh(mesh) }];
    let frame = super::FrameInput { primitives: &primitives, scale: 1.0, clear: Color32::WHITE, scroll: None, floating: &[] };
    let mut composer = Composer::default();
    let mut buffer = vec![0_u32; size.0 * size.1];

    // Frame 1: 256x64 atlas.
    let top_rows = vec![Color32::WHITE; 256 * 64];
    let mut init = delta_with(ImageDelta::full(ColorImage::new([256, 64], top_rows.clone()), TextureOptions::LINEAR));
    composer.take_in(&mut init, |c| c.compose(&mut buffer, size, true, &frame));

    // Frame 2: grow to 256x128 preserving the top 64 rows verbatim.
    let mut grown = top_rows;
    grown.extend(vec![Color32::from_rgb(20, 160, 80); 256 * 64]);
    let mut grow_delta = delta_with(ImageDelta::full(ColorImage::new([256, 128], grown), TextureOptions::LINEAR));
    let composed = composer.take_in(&mut grow_delta, |c| c.compose(&mut buffer, size, true, &frame));
    let touches = |rect: PixelRect| composed.redrawn.iter().any(|r| !r.intersect(rect).is_empty());
    assert!(!touches(PixelRect::new(8, 8, 40, 40)), "solid fill at v == 0 must not redraw on prefix-preserving growth: {:?}", composed.redrawn);
    assert!(touches(PixelRect::new(136, 136, 168, 168)), "textured quad with v > 0 must redraw on height growth: {:?}", composed.redrawn);
    let mut full = vec![0_u32; size.0 * size.1];
    composer.compose(&mut full, size, false, &frame);
    assert_eq!(buffer, full, "prefix-preserving growth matches full repaint");

    // Frame 3: full replacement changing row 0 must redraw the solid fill too.
    let mut changed_top = vec![Color32::from_rgb(10, 20, 30); 256 * 256];
    changed_top[0] = Color32::from_rgb(255, 0, 0);
    let mut replace_delta = delta_with(ImageDelta::full(ColorImage::new([256, 256], changed_top), TextureOptions::LINEAR));
    let composed = composer.take_in(&mut replace_delta, |c| c.compose(&mut buffer, size, true, &frame));
    let touches = |rect: PixelRect| composed.redrawn.iter().any(|r| !r.intersect(rect).is_empty());
    assert!(touches(PixelRect::new(8, 8, 40, 40)), "changing row 0 must redraw solid fill: {:?}", composed.redrawn);
    composer.compose(&mut full, size, false, &frame);
    assert_eq!(buffer, full, "changed-prefix replacement matches full repaint");
}

#[test]
fn repeat_texture_patch_still_redraws_wrapped_triangles() {
    use egui::epaint::{ClippedPrimitive, ImageDelta, Mesh, Primitive};
    use egui::{Color32, ColorImage, Rect, TextureId, TextureOptions, TextureWrapMode, TexturesDelta, pos2};

    let size = (128_usize, 128_usize);
    let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(128.0, 128.0));
    let id = TextureId::User(7);
    let opts = TextureOptions { wrap_mode: TextureWrapMode::Repeat, ..TextureOptions::LINEAR };
    let delta_with = |update: ImageDelta| {
        let mut delta = TexturesDelta::default();
        delta.set.entry(id).or_default().push(update);
        delta
    };

    let mut mesh = Mesh::with_texture(id);
    // Samples right at u = 0.0 with bilinear filtering, which wraps to x = width - 1 under Repeat.
    mesh.add_rect_with_uv(Rect::from_min_max(pos2(8.0, 8.0), pos2(40.0, 40.0)), Rect::from_min_max(pos2(0.0, 0.0), pos2(0.1, 0.1)), Color32::WHITE);
    let primitives = vec![ClippedPrimitive { clip_rect: screen, primitive: Primitive::Mesh(mesh) }];
    let frame = super::FrameInput { primitives: &primitives, scale: 1.0, clear: Color32::WHITE, scroll: None, floating: &[] };
    let mut composer = Composer::default();
    let mut buffer = vec![0_u32; size.0 * size.1];

    let mut init = delta_with(ImageDelta::full(ColorImage::new([128, 128], vec![Color32::WHITE; 128 * 128]), opts));
    composer.take_in(&mut init, |c| c.compose(&mut buffer, size, true, &frame));

    // Patch the far-right border x = 120..128; Repeat wraps u = 0.0's bilinear tap onto x = 127.
    let mut border_patch = delta_with(ImageDelta::partial([120, 0], ColorImage::new([8, 16], vec![Color32::from_rgb(200, 30, 30); 8 * 16]), opts));
    let composed = composer.take_in(&mut border_patch, |c| c.compose(&mut buffer, size, true, &frame));
    assert!(!composed.redrawn.is_empty(), "Repeat texture patch must invalidate wrapped quad");
    let mut full = vec![0_u32; size.0 * size.1];
    composer.compose(&mut full, size, false, &frame);
    assert_eq!(buffer, full, "Repeat texture patch matches full repaint");
}

#[test]
fn saturated_quad_step_falls_back_to_whole_texture_version() {
    use egui::epaint::{ClippedPrimitive, ImageDelta, Mesh, Primitive};
    use egui::{Color32, ColorImage, Rect, TextureId, TextureOptions, TexturesDelta, pos2};

    let size = (128_usize, 128_usize);
    let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(128.0, 128.0));
    let id = TextureId::User(9);
    let delta_with = |update: ImageDelta| {
        let mut delta = TexturesDelta::default();
        delta.set.entry(id).or_default().push(update);
        delta
    };

    // Ultra-thin quad covering pixel column 10 (`10.4999..10.5001`) with UVs in blocks (2..3, 1):
    // `step_x = (0.4 * 256) / 0.0002 = 512_000` exceeds `draw_quad`'s fixed-point `MAX_STEP`
    // (65,536 texels/pixel), so the saturated step samples texel `x = 0` in block (0, 1) instead.
    let mut mesh = Mesh::with_texture(id);
    mesh.add_rect_with_uv(
        Rect::from_min_max(pos2(10.4999, 8.0), pos2(10.5001, 40.0)),
        Rect::from_min_max(pos2(0.5, 0.5), pos2(0.9, 0.9)),
        Color32::WHITE,
    );
    let primitives = vec![ClippedPrimitive { clip_rect: screen, primitive: Primitive::Mesh(mesh) }];
    let frame = super::FrameInput { primitives: &primitives, scale: 1.0, clear: Color32::WHITE, scroll: None, floating: &[] };
    let mut composer = Composer::default();
    let mut buffer = vec![0_u32; size.0 * size.1];

    let mut init = delta_with(ImageDelta::full(ColorImage::new([256, 128], vec![Color32::WHITE; 256 * 128]), TextureOptions::LINEAR));
    composer.take_in(&mut init, |c| c.compose(&mut buffer, size, true, &frame));

    // Patch block (0, 1) — outside the quad's nominal UV blocks (2..3, 1), but actually sampled
    // after `draw_quad` clamps `u_step`.
    let mut patch =
        delta_with(ImageDelta::partial([0, 64], ColorImage::new([32, 64], vec![Color32::from_rgb(20, 40, 200); 32 * 64]), TextureOptions::LINEAR));
    let composed = composer.take_in(&mut patch, |c| c.compose(&mut buffer, size, true, &frame));
    assert!(!composed.redrawn.is_empty(), "saturated-step quad must invalidate on block (0, 1) patch");
    let mut full = vec![0_u32; size.0 * size.1];
    composer.compose(&mut full, size, false, &frame);
    assert_eq!(buffer, full, "saturated-step quad incremental repaint matches full repaint");
}
