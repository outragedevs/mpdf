//! The CPU painter's pictures against wgpu's, from the same egui output.
//!
//! egui's test harness runs each scene and hands every frame's texture changes and its last
//! output to one renderer, which passes them on to both painters: wgpu (the harness's own
//! renderer, on a software adapter such as lavapipe where there is no graphics processor) and a
//! [`Composer`] drawing the whole frame into a fresh buffer. The two antialias edges differently,
//! so the pictures are compared within limits: a small mean difference, few pixels that differ
//! much, and next to nothing where wgpu's picture is one flat colour.
//!
//! If wgpu can't start, the test fails and says why, as the repository's other render tests do.

use std::cell::RefCell;
use std::rc::Rc;

use egui::{Color32, TextureHandle, TexturesDelta};
use egui_kittest::kittest::Queryable;
use egui_kittest::{Harness, LazyRenderer, TestRenderer};

use super::{Composer, FrameInput, to_color_image};

/// How far the CPU painter's picture is from wgpu's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Diff {
    /// The mean difference of a colour channel, of 255.
    pub mean_abs: f64,
    /// The share of pixels (0 to 1) where a channel differs by more than 48.
    pub over_48: f64,
    /// The largest channel difference at a pixel whose 3×3 neighbourhood in wgpu's picture is one
    /// colour: away from every edge, where antialiasing can't explain a difference.
    pub flat_max: u8,
}

/// Compares the CPU painter's opaque picture with wgpu's (premultiplied alpha, so a pixel that is
/// not opaque counts as drawn over black). Pictures of different sizes are as far apart as can be.
pub(crate) fn compare(cpu: &egui::ColorImage, gpu: &image::RgbaImage) -> Diff {
    let (width, height) = (gpu.width() as usize, gpu.height() as usize);
    let pixels = width.saturating_mul(height);
    if cpu.size != [width, height] || pixels == 0 || cpu.pixels.len() != pixels {
        return Diff { mean_abs: f64::INFINITY, over_48: 1.0, flat_max: u8::MAX };
    }
    let wgpu = |x: usize, y: usize| {
        let [r, g, b, _] = gpu.get_pixel(x as u32, y as u32).0;
        [r, g, b]
    };
    let (mut sum, mut over, mut flat_max) = (0_u64, 0_u64, 0_u8);
    for y in 0..height {
        for x in 0..width {
            let want = wgpu(x, y);
            let got = cpu.pixels[y * width + x];
            let differences = [got.r().abs_diff(want[0]), got.g().abs_diff(want[1]), got.b().abs_diff(want[2])];
            let largest = differences.into_iter().max().unwrap_or(0);
            sum += differences.into_iter().map(u64::from).sum::<u64>();
            if largest > 48 {
                over += 1;
            }
            let flat = (y.saturating_sub(1)..=(y + 1).min(height - 1))
                .all(|ny| (x.saturating_sub(1)..=(x + 1).min(width - 1)).all(|nx| wgpu(nx, ny) == want));
            if flat {
                flat_max = flat_max.max(largest);
            }
        }
    }
    Diff { mean_abs: sum as f64 / (pixels as f64 * 3.0), over_48: over as f64 / pixels as f64, flat_max }
}

/// The scenes compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImageScene {
    /// Buttons, labels, a checkbox, a slider, a text field and an open menu.
    Gallery,
    /// A page's picture drawn at its own size, at half and at one and a half times it.
    PageScales,
    /// A page in a scrolled view, with its shadow and a text selection over it.
    PageView,
}

/// What the CPU painter drew of the last frame rendered.
#[derive(Default)]
struct CpuSide {
    composer: Composer,
    picture: Option<egui::ColorImage>,
}

/// The harness's renderer: hands every frame's texture changes and output to wgpu and to the CPU
/// painter alike.
struct BothPainters {
    gpu: LazyRenderer,
    cpu: Rc<RefCell<CpuSide>>,
}

impl TestRenderer for BothPainters {
    fn handle_delta(&mut self, delta: &mut TexturesDelta) {
        let mut copy = delta.clone();
        self.cpu.borrow_mut().composer.take_in(&mut copy, |_| ());
        self.gpu.handle_delta(delta);
    }

    fn render(&mut self, ctx: &egui::Context, output: &egui::FullOutput) -> Result<image::RgbaImage, String> {
        let picture = self.gpu.render(ctx, output)?;
        // The size and scale wgpu's renderer draws at.
        let scale = ctx.pixels_per_point();
        let size = ctx.content_rect().size() * scale;
        let size = (size.x.round() as usize, size.y.round() as usize);
        let primitives = ctx.tessellate(output.shapes.clone(), scale);
        let clear = ctx.global_style().visuals.panel_fill;
        let mut buffer = vec![0_u32; size.0.saturating_mul(size.1)];
        let mut cpu = self.cpu.borrow_mut();
        cpu.composer.compose(&mut buffer, size, false, &FrameInput { primitives: &primitives, scale, clear, scroll: None, floating: &[] });
        cpu.picture = Some(to_color_image(&buffer, size));
        Ok(picture)
    }
}

/// Fills the whole window with the panel colour, under everything else, so wgpu's picture is
/// opaque like the CPU painter's (the harness leaves a transparent margin around its panel).
fn backdrop(ui: &egui::Ui) {
    let ctx = ui.ctx();
    ctx.layer_painter(egui::LayerId::background()).rect_filled(ctx.content_rect(), 0.0, ui.visuals().panel_fill);
}

/// A page's picture: white paper with lines of text, a heading, a coloured picture with a smooth
/// gradient and a thin diagonal line, the details a page view scales.
fn page_image() -> egui::ColorImage {
    let (width, height) = (160_usize, 208_usize);
    let mut pixels = vec![Color32::WHITE; width * height];
    let mut set = |x: usize, y: usize, color: Color32| {
        if let Some(pixel) = pixels.get_mut(y * width + x) {
            *pixel = color;
        }
    };
    for y in 16..21 {
        for x in 14..110 {
            set(x, y, Color32::from_rgb(20, 30, 60));
        }
    }
    for line in 0..14_usize {
        let y = 30 + line * 7;
        let end = 146 - (line * 37) % 60;
        for x in 14..end {
            // Words: gaps every so often, grey glyph strokes in between.
            if (x + line * 3) % 23 < 2 {
                continue;
            }
            let ink = if (x + y) % 3 == 0 { 70 } else { 40 };
            set(x, y, Color32::from_gray(ink));
            set(x, y + 1, Color32::from_gray(ink + 30));
        }
    }
    for y in 132..190 {
        for x in 14..90 {
            let (u, v) = ((x - 14) * 255 / 76, (y - 132) * 255 / 58);
            set(x, y, Color32::from_rgb(u as u8, 120, v as u8));
        }
    }
    for t in 0..56 {
        set(100 + t, 134 + t, Color32::from_rgb(200, 20, 30));
    }
    egui::ColorImage::new([width, height], pixels)
}

/// The page's texture, loaded on the first pass and kept.
fn page_texture<'a>(ui: &egui::Ui, texture: &'a mut Option<TextureHandle>) -> &'a TextureHandle {
    texture.get_or_insert_with(|| ui.ctx().load_texture("page", page_image(), egui::TextureOptions::LINEAR))
}

fn whole_texture() -> egui::Rect {
    egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0))
}

/// Runs `scene` in a harness and gives what the CPU painter and wgpu drew of its last frame.
fn pictures(scene: ImageScene) -> (egui::ColorImage, image::RgbaImage) {
    let _gpu = crate::tests::gpu();
    let cpu = Rc::new(RefCell::new(CpuSide::default()));
    let builder = Harness::builder().with_pixels_per_point(1.0).renderer(BothPainters { gpu: LazyRenderer::default(), cpu: Rc::clone(&cpu) });
    let gpu = match scene {
        ImageScene::Gallery => {
            let (mut checked, mut value, mut text) = (true, 0.4_f32, String::from("Steuerkanzlei"));
            let mut h = builder.with_size(egui::vec2(360.0, 300.0)).build_ui(move |ui| {
                backdrop(ui);
                ui.heading("Gallery");
                ui.label("A label, and a longer one beside it");
                ui.horizontal(|ui| {
                    let _ = ui.button("Button");
                    let _ = ui.add_enabled(false, egui::Button::new("Disabled"));
                });
                #[expect(clippy::disallowed_methods, reason = "egui's own widget, drawn to compare two painters, not shown in mPDF")]
                ui.checkbox(&mut checked, "A checkbox");
                ui.add(egui::Slider::new(&mut value, 0.0..=1.0).text("A slider"));
                ui.horizontal(|ui| {
                    let name = ui.label("A text field");
                    ui.text_edit_singleline(&mut text).labelled_by(name.id);
                });
                ui.menu_button("Menu", |ui| {
                    let _ = ui.button("Open");
                    let _ = ui.button("Save as");
                    ui.separator();
                    let _ = ui.button("Close");
                });
            });
            h.run_steps(2);
            h.get_by_label("Menu").click();
            // Long enough for the menu to finish opening.
            h.run_steps(12);
            assert!(h.query_by_label("Save as").is_some(), "the menu is open");
            h.render()
        }
        ImageScene::PageScales => {
            let mut texture = None;
            let mut h = builder.with_size(egui::vec2(560.0, 360.0)).build_ui(move |ui| {
                backdrop(ui);
                let id = page_texture(ui, &mut texture).id();
                let painter = ui.painter();
                // At its own size on whole pixels, at half and at one and a half times its size.
                for (x, scale) in [(10.0, 1.0), (180.0, 0.5), (270.0, 1.5)] {
                    let rect = egui::Rect::from_min_size(egui::pos2(x, 10.0), egui::vec2(160.0, 208.0) * scale);
                    painter.image(id, rect, whole_texture(), Color32::WHITE);
                }
            });
            h.run_steps(2);
            h.render()
        }
        ImageScene::PageView => {
            let mut texture = None;
            let mut h = builder.with_size(egui::vec2(420.0, 320.0)).build_ui(move |ui| {
                backdrop(ui);
                let id = page_texture(ui, &mut texture).id();
                let gutter = Color32::from_gray(96);
                egui::Frame::NONE.fill(gutter).show(ui, |ui| {
                    egui::ScrollArea::vertical().max_height(290.0).vertical_scroll_offset(37.5).show(ui, |ui| {
                        ui.set_width(390.0);
                        let (space, _) = ui.allocate_exact_size(egui::vec2(390.0, 300.0), egui::Sense::hover());
                        // A page at 125 %, off whole pixels, as a page view draws it.
                        let page = egui::Rect::from_min_size(space.min + egui::vec2(95.3, 12.0), egui::vec2(200.0, 260.0));
                        let shadow = egui::Shadow { offset: [0, 2], blur: 10, spread: 0, color: Color32::from_black_alpha(90) };
                        let painter = ui.painter();
                        painter.add(shadow.as_shape(page, 0.0));
                        painter.image(id, page, whole_texture(), Color32::WHITE);
                        // A text selection over three lines.
                        let fill = ui.visuals().selection.bg_fill.gamma_multiply(0.45);
                        for (line, length) in [(0.0_f32, 150.0_f32), (1.0, 165.0), (2.0, 90.0)] {
                            let y = page.top() + 37.5 + line * 8.75;
                            painter.rect_filled(egui::Rect::from_min_size(egui::pos2(page.left() + 17.5, y), egui::vec2(length, 8.0)), 1.0, fill);
                        }
                    });
                });
            });
            h.run_steps(2);
            h.render()
        }
    };
    let gpu = gpu.unwrap_or_else(|error| panic!("{scene:?}: wgpu could not render the scene: {error}"));
    let Some(cpu) = cpu.borrow_mut().picture.take() else { panic!("{scene:?}: the CPU painter drew nothing") };
    (cpu, gpu)
}

fn cpu_image(pixels: &[[u8; 3]], width: usize) -> egui::ColorImage {
    egui::ColorImage::new([width, pixels.len() / width], pixels.iter().map(|&[r, g, b]| Color32::from_rgb(r, g, b)).collect())
}

fn gpu_image(pixels: &[[u8; 4]], width: u32) -> image::RgbaImage {
    let raw = pixels.iter().flatten().copied().collect();
    let Some(image) = image::RgbaImage::from_raw(width, pixels.len() as u32 / width, raw) else { panic!("whole rows") };
    image
}

#[test]
fn a_difference_on_an_edge_counts_but_not_as_flat() {
    let gpu: Vec<[u8; 4]> = (0..16).map(|at| if at % 4 < 2 { [255, 255, 255, 255] } else { [0, 0, 0, 255] }).collect();
    let mut cpu: Vec<[u8; 3]> = gpu.iter().map(|&[r, g, b, _]| [r, g, b]).collect();
    assert_eq!(compare(&cpu_image(&cpu, 4), &gpu_image(&gpu, 4)), Diff { mean_abs: 0.0, over_48: 0.0, flat_max: 0 });
    // Row 1, column 1 borders the black half: an edge, where antialiasing differs.
    cpu[5] = [195, 255, 255];
    let edge = compare(&cpu_image(&cpu, 4), &gpu_image(&gpu, 4));
    assert_eq!(edge.flat_max, 0, "{edge:?}");
    assert!((edge.over_48 - 1.0 / 16.0).abs() < 1e-9, "{edge:?}");
    assert!((edge.mean_abs - 60.0 / 48.0).abs() < 1e-9, "{edge:?}");
}

#[test]
fn a_difference_inside_a_flat_area_is_flat() {
    let gpu = vec![[10, 20, 30, 255]; 9];
    let mut cpu = vec![[10, 20, 30]; 9];
    cpu[4] = [10, 23, 30];
    assert_eq!(compare(&cpu_image(&cpu, 3), &gpu_image(&gpu, 3)).flat_max, 3);
    // A corner's neighbourhood is what of it lies inside the picture.
    cpu[4] = [10, 20, 30];
    cpu[0] = [10, 20, 35];
    assert_eq!(compare(&cpu_image(&cpu, 3), &gpu_image(&gpu, 3)).flat_max, 5);
}

#[test]
fn pictures_of_different_sizes_are_as_far_apart_as_can_be() {
    let far = compare(&cpu_image(&[[0, 0, 0]; 4], 2), &gpu_image(&[[0, 0, 0, 255]; 6], 3));
    assert_eq!(far.flat_max, u8::MAX);
    assert_eq!(far.over_48, 1.0);
    assert!(far.mean_abs.is_infinite());
    let empty = compare(&egui::ColorImage::new([0, 0], Vec::new()), &gpu_image(&[], 1));
    assert_eq!(empty.flat_max, u8::MAX, "nothing to compare is no match");
}

#[test]
fn the_cpu_painter_matches_wgpu_within_antialiasing() {
    for scene in [ImageScene::Gallery, ImageScene::PageScales, ImageScene::PageView] {
        let (cpu, gpu) = pictures(scene);
        let d = compare(&cpu, &gpu);
        // Measured on lavapipe: mean at most 0.09, nothing over 48, flat at most 1. The limits
        // leave about twice that, and fail a page texture sampled a quarter texel off (mean 0.4).
        // Printed so a passing run still shows how close the painters are.
        println!("{scene:?} ({}×{} pixels): {d:?}", gpu.width(), gpu.height());
        assert!(d.mean_abs <= 0.2, "{scene:?}: {d:?}");
        assert!(d.over_48 <= 0.001, "{scene:?}: {d:?}");
        assert!(d.flat_max <= 1, "{scene:?}: {d:?}");
    }
}
