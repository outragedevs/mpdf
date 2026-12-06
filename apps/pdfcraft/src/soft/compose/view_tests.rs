//! The real page view, scrolled on the CPU painter: only what scrolled in is drawn.
//!
//! The app's own interface runs in egui's test harness with a document of plain pages, the page
//! view tells the painter where it scrolls (`scroll_shift`), and every frame goes through
//! tessellation into composers that keep their buffers, as the painter does: one told the
//! scroll region, and one not told it, which compares the window's tiles in place as the painter
//! did before pages were moved. The wheel turns as the Remote Desktop measurements turn it, about
//! 20 notches a second at 30 frames a second, and then slowly.
//!
//! A scroll frame moves the pixels already drawn and draws what scrolled in. It never draws more
//! than the painter that compares tiles in place, which leaves the plain backdrop beside the
//! pages alone: what scrolled in there is the backdrop that was there before. And every frame
//! is the frame drawn whole, pixel for pixel.

use std::cell::RefCell;
use std::rc::Rc;

use eframe::App as _;
use egui::TexturesDelta;
use egui_kittest::{Harness, TestRenderer};
use pdfcraft_ui_egui::PdfCraftApp;
use pdfcraft_ui_egui::effects::Renderer;
use pdfcraft_ui_egui::scroll_shift;

use super::{Composer, FrameInput, area};
use crate::soft::damage::ScrollRegion;
use crate::soft::raster::PixelRect;
use crate::soft::stats::Painted;

/// `pages` empty pages of 595×842 points (A4). Without a cross-reference table when `damaged`:
/// the file opens repaired, with a notice above the pages that moves the page view down.
fn pages_pdf(pages: usize, damaged: bool) -> Vec<u8> {
    let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 3 + i)).collect();
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        format!("<< /Type /Pages /Kids [{}] /Count {pages} /MediaBox [0 0 595 842] >>", kids.join(" ")),
    ];
    objects.extend((0..pages).map(|_| "<< /Type /Page /Parent 2 0 R >>".to_owned()));
    let mut pdf = String::from("%PDF-1.7\n");
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.push_str(&format!("{} 0 obj {object} endobj\n", i + 1));
    }
    if damaged {
        pdf.push_str("trailer << /Root 1 0 R >>\n%%EOF");
        return pdf.into_bytes();
    }
    let xref = pdf.len();
    pdf.push_str(&format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1));
    for offset in offsets {
        pdf.push_str(&format!("{offset:010} 00000 n \n"));
    }
    pdf.push_str(&format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF", objects.len() + 1));
    pdf.into_bytes()
}

/// Composers fed the same texture changes.
#[derive(Default)]
struct Painters {
    /// Keeps its buffer and is told the scroll region, as the painter is.
    shifting: Composer,
    /// Keeps its buffer and is told no scroll region: it compares the window's tiles in place.
    in_place: Composer,
    /// Draws every frame whole into a fresh buffer.
    whole: Composer,
    /// Single-painter benchmarks defer texture ingestion to `timed_shifting` instead of
    /// converting textures three times inside `harness.step()`.
    defer_textures: bool,
    /// Texture updates delivered during the last `harness.step()`, kept so `timed_shifting`
    /// feeds `Composer::unchanged` (and `Composer::take_in` when deferred) the same delta the
    /// real runner does.
    last_delta: TexturesDelta,
}

impl Drop for Painters {
    fn drop(&mut self) {
        self.last_delta.clear();
    }
}

/// The harness's renderer: hands every pass's texture changes to the composers.
struct Textures(Rc<RefCell<Painters>>);

impl TestRenderer for Textures {
    fn handle_delta(&mut self, delta: &mut TexturesDelta) {
        let mut painters = self.0.borrow_mut();
        if painters.defer_textures {
            painters.last_delta.append(std::mem::take(delta));
            return;
        }
        painters.last_delta.append(delta.clone());
        let Painters { shifting, in_place, whole, .. } = &mut *painters;
        for composer in [whole, in_place] {
            let mut copy = delta.clone();
            composer.take_in(&mut copy, |_| ());
        }
        shifting.take_in(delta, |_| ());
    }

    fn render(&mut self, _ctx: &egui::Context, _output: &egui::FullOutput) -> Result<image::RgbaImage, String> {
        Err("this harness only counts the CPU painter's pixels".to_owned())
    }
}

/// What one frame of the page view did.
struct ViewFrame {
    /// What the painter told the scroll region did.
    painted: Painted,
    /// What the painter that compares tiles in place drew.
    in_place: u64,
    /// The pixels of the scroll region, when the page view published one.
    region: Option<u64>,
    /// Pixels where the painter's buffer differs from the frame drawn whole.
    mismatched: usize,
    /// Pixels where the window, handed each frame as the painter says (moving its own pixels
    /// when they moved, on every other such frame copying them instead), differs from the buffer.
    on_screen: usize,
}

/// The app with a document in one continuous page view, drawn by the CPU painter.
struct View {
    harness: Harness<'static, PdfCraftApp>,
    painters: Rc<RefCell<Painters>>,
    shifting: Vec<u32>,
    in_place: Vec<u32>,
    /// What the window shows of the painter's frames (`show`).
    window: Vec<u32>,
    /// Frames handed to the window by moving its pixels so far.
    scrolled: usize,
    size: (usize, usize),
}

impl View {
    /// `pages` pages at `scale` pixels per point in a window of `size` points.
    fn new(pages: usize, layout: Layout) -> Self {
        let Layout { scale, size, left, panel, damaged, ui } = layout;
        let painters = Rc::new(RefCell::new(Painters::default()));
        let harness = Harness::builder()
            .with_size(size)
            .with_pixels_per_point(scale)
            .with_step_dt(1.0 / 30.0)
            .renderer(Textures(Rc::clone(&painters)))
            .build_eframe(move |_cc| {
                let mut app = PdfCraftApp::new();
                app.set_option("language", "en").expect("a known option");
                app.effects.renderer = Some(Renderer::Software);
                app.effects.use_cpu_painter();
                app.open_bytes("pages.pdf", None, pages_pdf(pages, damaged)).expect("the document opens");
                for (k, v) in [("ui-layout", ui), ("left", left), ("panel", panel), ("layout", "continuous"), ("zoom", "100")] {
                    app.set_option(k, v).expect("a known option");
                }
                app
            });
        let pixels = size * scale;
        let size = (pixels.x.round() as usize, pixels.y.round() as usize);
        let len = size.0 * size.1;
        Self { harness, painters, shifting: vec![0; len], in_place: vec![0; len], window: vec![0; len], scrolled: 0, size }
    }

    /// Runs one pass with `events` and composes it on the last frame.
    fn frame(&mut self, events: Vec<egui::Event>) -> ViewFrame {
        self.harness.input_mut().events.extend(events);
        self.harness.step();
        let ctx = self.harness.ctx.clone();
        let scale = ctx.pixels_per_point();
        let shapes = self.harness.output().shapes.clone();
        let scroll = scroll_shift::take(&ctx).and_then(|shift| ScrollRegion::from_published(shift, scale, self.size));
        let floating: Vec<PixelRect> = scroll_shift::take_floating(&ctx).into_iter().map(|rect| PixelRect::from_points(rect, scale)).collect();
        let primitives = ctx.tessellate(shapes, scale);
        let [r, g, b, _] = self.harness.state().clear_color(&ctx.global_style().visuals);
        let channel = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let clear = egui::Color32::from_rgb(channel(r), channel(g), channel(b));
        let input = FrameInput { primitives: &primitives, scale, clear, scroll, floating: &floating };
        let mut painters = self.painters.borrow_mut();
        painters.last_delta.clear();
        let composed = painters.shifting.compose(&mut self.shifting, self.size, true, &input);
        let in_place = painters.in_place.compose(&mut self.in_place, self.size, true, &FrameInput { scroll: None, ..input });
        let mut whole = vec![0; self.shifting.len()];
        painters.whole.compose(&mut whole, self.size, false, &input);
        let mismatched = whole.iter().zip(&self.shifting).filter(|(a, b)| a != b).count();
        let copy_moved = composed.scroll.is_some() && {
            self.scrolled += 1;
            self.scrolled.is_multiple_of(2)
        };
        super::tests::show(&mut self.window, &self.shifting, self.size.0, &composed, copy_moved);
        let on_screen = self.window.iter().zip(&self.shifting).filter(|(a, b)| a != b).count();
        ViewFrame { painted: composed.painted, in_place: in_place.painted.pixels, region: scroll.map(|s| area(s.rect)), mismatched, on_screen }
    }

    /// Runs passes until the pages' pictures are in and nothing changes any more.
    fn settle(&mut self) {
        for _ in 0..400 {
            if self.frame(Vec::new()).painted.pixels == 0 && !self.harness.ctx.has_pending_images() {
                // A few more, in case a page picture is still on its way.
                let quiet = (0..10).all(|_| {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    self.frame(Vec::new()).painted.pixels == 0
                });
                if quiet {
                    return;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the page view never settled");
    }

    /// The wheel turned by `delta` over the pages.
    fn wheel(&self, unit: egui::MouseWheelUnit, delta: f32) -> Vec<egui::Event> {
        let at = self.harness.state().views[0].viewport_rect().center();
        vec![
            egui::Event::PointerMoved(at),
            egui::Event::MouseWheel {
                unit,
                delta: egui::vec2(0.0, delta),
                modifiers: egui::Modifiers::NONE,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
            },
        ]
    }

    /// Ctrl+wheel turned by `notches` over the centre of the pages, using egui's 40 pt/notch
    /// zoom rate (matching `ScrollSpeed::apply` on desktop without relying on `raw_input_hook`).
    fn zoom_wheel(&self, notches: f32) -> Vec<egui::Event> {
        let at = self.harness.state().views[0].viewport_rect().center();
        vec![
            egui::Event::PointerMoved(at),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, notches * 40.0),
                modifiers: egui::Modifiers::COMMAND,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
            },
        ]
    }
}

/// Where the page view sits in the window: the window's size in points and its scale, the
/// tools panel on the left (`"open"` or `"closed"`), the panel on the right (`"none"` or one of
/// them), and whether a notice about a repaired file sits above the pages.
#[derive(Clone, Copy, Debug)]
struct Layout {
    scale: f32,
    size: egui::Vec2,
    left: &'static str,
    panel: &'static str,
    damaged: bool,
    /// The window's arrangement: `"modern"` or `"classic"`.
    ui: &'static str,
}

/// The Remote Desktop measurements' window: 1920×1009 at 100 %, the tools panel open beside the
/// pages and nothing above them, so the page area's backdrop has the scroll region's clip and
/// the region starts at (273, 86), off the tiles.
const BENCH: Layout = Layout { scale: 1.0, size: egui::vec2(1920.0, 1009.0), left: "open", panel: "none", damaged: false, ui: "modern" };

/// Scrolls a page view laid out as `layout` by the wheel, fast and then slowly, and checks every
/// frame.
fn scrolls_by_moving_pixels(layout: Layout) {
    let mut view = View::new(30, layout);
    view.settle();
    let window = (view.size.0 * view.size.1) as u64;
    let mut report = Vec::new();
    let (mut fast, mut slow) = (0, 0);
    // 20 notches a second at 30 frames a second: a notch in two frames of three. Then a touchpad's
    // small steps, every frame.
    for i in 0..75 {
        let events = match i {
            0..45 if i % 3 == 2 => Vec::new(),
            0..45 => view.wheel(egui::MouseWheelUnit::Line, -1.0),
            _ => view.wheel(egui::MouseWheelUnit::Point, -24.0),
        };
        let frame = view.frame(events);
        report.push(format!(
            "{i}: painted {} shifted {} (tiles in place: {}) region {:?}",
            frame.painted.pixels, frame.painted.shifted, frame.in_place, frame.region
        ));
        let report = || report.join("\n");
        assert_eq!(frame.mismatched, 0, "{layout:?} frame {i}: the painter's buffer is the frame drawn whole:\n{}", report());
        assert_eq!(frame.on_screen, 0, "{layout:?} frame {i}: the window shows the painter's buffer:\n{}", report());
        if frame.painted.shifted == 0 {
            continue;
        }
        let region = frame.region.expect("pixels move only in a scroll region");
        // Whatever the speed: no more than comparing tiles in place draws.
        assert!(frame.painted.pixels <= frame.in_place, "{layout:?} frame {i} drew more than comparing tiles in place:\n{}", report());
        // Slowly, the strip that scrolled in and the page view's edges: a small part of it.
        // Frames where the font texture grew (a page number's new digit) redraw the window whole
        // with any painter, and say nothing about scrolling.
        if i >= 45 {
            slow += 1;
            // The backdrop beside the pages stays where it is: only the pages' pixels move.
            assert!(
                frame.painted.shifted * 4 <= region * 3,
                "{layout:?} frame {i} moved {} pixels of a {region}-pixel region:\n{}",
                frame.painted.shifted,
                report()
            );
            assert!(
                frame.in_place == window || frame.painted.pixels * 4 <= region,
                "{layout:?} frame {i} drew {} pixels of a {region}-pixel region:\n{}",
                frame.painted.pixels,
                report()
            );
        } else {
            fast += 1;
        }
    }
    assert!(fast >= 20 && slow >= 20, "{layout:?}: the wheel scrolled the pages by moving pixels:\n{}", report.join("\n"));
    assert!(view.scrolled >= fast + slow, "{layout:?}: every frame that moved pixels moved the window's too");
    // Shown with `--nocapture`: the pixels of every frame.
    eprintln!("{layout:?}\n{}", report.join("\n"));
}

#[test]
fn the_real_page_view_scrolls_by_moving_pixels_in_the_measured_window() {
    scrolls_by_moving_pixels(BENCH);
}

/// The region starts wherever the panels and a notice put it, at 100 % and 125 %: on the tiles
/// and off them, across and down.
#[test]
fn the_real_page_view_scrolls_by_moving_pixels_wherever_it_sits() {
    for scale in [1.0, 1.25] {
        for left in ["open", "closed"] {
            for panel in ["none", "bookmarks"] {
                for damaged in [false, true] {
                    scrolls_by_moving_pixels(Layout { scale, left, panel, damaged, ..BENCH });
                }
            }
        }
    }
    scrolls_by_moving_pixels(Layout { scale: 1.25, size: egui::vec2(1400.0, 900.0), left: "closed", ..BENCH });
}

/// What one composer spent on a frame, in microseconds: the phases of `compose` and the whole call.
#[derive(Clone, Copy, Default)]
struct Spent {
    ui: f64,
    unchanged: f64,
    tessellate: f64,
    textures: f64,
    shift: f64,
    mark: f64,
    finish: f64,
    raster: f64,
    total: f64,
    pixels: u64,
    presented: u64,
    shifted: u64,
    /// Pixels copied from the buffer when the window moves its own (`ScrollPresent`), else
    /// `presented`.
    copied: u64,
}

impl Spent {
    fn of(
        composer: &Composer,
        ui: std::time::Duration,
        unchanged: std::time::Duration,
        tessellate: std::time::Duration,
        textures: std::time::Duration,
        total: std::time::Duration,
        composed: &super::Composed,
    ) -> Self {
        let painted = &composed.painted;
        let us = |d: std::time::Duration| d.as_secs_f64() * 1e6;
        let p = composer.phases;
        Self {
            ui: us(ui),
            unchanged: us(unchanged),
            tessellate: us(tessellate),
            textures: us(textures),
            shift: us(p.shift),
            mark: us(p.mark),
            finish: us(p.finish),
            raster: us(p.raster),
            total: us(total),
            pixels: painted.pixels,
            presented: painted.presented,
            shifted: painted.shifted,
            copied: composed.scroll.as_ref().map_or(painted.presented, |scroll| scroll.copy.iter().map(|rect| area(*rect)).sum()),
        }
    }
}

/// The percentile `pct` (0..=100) of each field of `frames`.
fn percentile(frames: &[Spent], pct: usize) -> Spent {
    let pick = |f: fn(&Spent) -> f64| {
        let mut v: Vec<f64> = frames.iter().map(f).collect();
        v.sort_by(f64::total_cmp);
        let idx = v.len().saturating_mul(pct).div_ceil(100).saturating_sub(1).min(v.len().saturating_sub(1));
        v.get(idx).copied().unwrap_or(0.0)
    };
    let pick_u = |f: fn(&Spent) -> u64| {
        let mut v: Vec<u64> = frames.iter().map(f).collect();
        v.sort_unstable();
        let idx = v.len().saturating_mul(pct).div_ceil(100).saturating_sub(1).min(v.len().saturating_sub(1));
        v.get(idx).copied().unwrap_or(0)
    };
    Spent {
        ui: pick(|s| s.ui),
        unchanged: pick(|s| s.unchanged),
        tessellate: pick(|s| s.tessellate),
        textures: pick(|s| s.textures),
        shift: pick(|s| s.shift),
        mark: pick(|s| s.mark),
        finish: pick(|s| s.finish),
        raster: pick(|s| s.raster),
        total: pick(|s| s.total),
        pixels: pick_u(|s| s.pixels),
        presented: pick_u(|s| s.presented),
        shifted: pick_u(|s| s.shifted),
        copied: pick_u(|s| s.copied),
    }
}

/// The median of each field of `frames`.
fn medians(frames: &[Spent]) -> Spent {
    percentile(frames, 50)
}

impl View {
    /// One pass with `events`, composed by the painter told the scroll region and by the one that
    /// compares tiles in place, each timed: (shifting, in place, whether pixels moved).
    fn timed_frame(&mut self, events: Vec<egui::Event>) -> (Spent, Spent, bool) {
        use std::time::Instant;
        self.harness.input_mut().events.extend(events);
        let t = Instant::now();
        self.harness.step();
        let ui = t.elapsed();
        let ctx = self.harness.ctx.clone();
        let scale = ctx.pixels_per_point();
        let mut shapes = self.harness.output().shapes.clone();
        let scroll = scroll_shift::take(&ctx).and_then(|shift| ScrollRegion::from_published(shift, scale, self.size));
        let floating: Vec<PixelRect> = scroll_shift::take_floating(&ctx).into_iter().map(|rect| PixelRect::from_points(rect, scale)).collect();
        // The painter that compares tiles in place never sees the page view's marks, as before them.
        let mut unmarked: Vec<egui::epaint::ClippedShape> =
            shapes.iter().filter(|c| !matches!(&c.shape, egui::Shape::Callback(cb) if scroll_shift::content_mark(cb).is_some())).cloned().collect();
        let mut painters = self.painters.borrow_mut();
        let mut delta = std::mem::take(&mut painters.last_delta);
        let t = Instant::now();
        painters.shifting.unchanged(&mut shapes, scale, &delta, 1.0);
        let shifting_unchanged = t.elapsed();
        let t = Instant::now();
        painters.in_place.unchanged(&mut unmarked, scale, &delta, 1.0);
        let in_place_unchanged = t.elapsed();
        delta.clear();
        let t = Instant::now();
        let primitives = ctx.tessellate(shapes, scale);
        let tessellate = t.elapsed();
        let [r, g, b, _] = self.harness.state().clear_color(&ctx.global_style().visuals);
        let channel = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let clear = egui::Color32::from_rgb(channel(r), channel(g), channel(b));
        let input = FrameInput { primitives: &primitives, scale, clear, scroll, floating: &floating };
        let t = Instant::now();
        let composed = painters.shifting.compose(&mut self.shifting, self.size, true, &input);
        let shifting_total = t.elapsed();
        let unmarked_primitives: Vec<_> = primitives
            .iter()
            .filter(|p| !matches!(&p.primitive, egui::epaint::Primitive::Callback(cb) if scroll_shift::content_mark(cb).is_some()))
            .cloned()
            .collect();
        let input = FrameInput { primitives: &unmarked_primitives, scroll: None, floating: &[], ..input };
        let t = Instant::now();
        let in_place = painters.in_place.compose(&mut self.in_place, self.size, true, &input);
        let in_place_total = t.elapsed();
        (
            Spent::of(&painters.shifting, ui, shifting_unchanged, tessellate, std::time::Duration::ZERO, shifting_total, &composed),
            Spent::of(&painters.in_place, ui, in_place_unchanged, tessellate, std::time::Duration::ZERO, in_place_total, &in_place),
            composed.painted.shifted > 0,
        )
    }

    /// One pass with `events`, timed on the shifting painter alone (for zoom and Klassisch
    /// benchmarks where the in-place comparison is not needed). Mirrors `soft/runner.rs`:
    /// texture ingestion is deferred out of `harness.step()` and timed on the single shifting
    /// composer, and an unchanged frame skips tessellation and composition.
    fn timed_shifting(&mut self, events: Vec<egui::Event>) -> Spent {
        use std::time::{Duration, Instant};
        self.painters.borrow_mut().defer_textures = true;
        self.harness.input_mut().events.extend(events);
        let t = Instant::now();
        self.harness.step();
        let ui = t.elapsed();
        let ctx = self.harness.ctx.clone();
        let scale = ctx.pixels_per_point();
        let mut shapes = self.harness.output().shapes.clone();
        let scroll = scroll_shift::take(&ctx).and_then(|shift| ScrollRegion::from_published(shift, scale, self.size));
        let floating: Vec<PixelRect> = scroll_shift::take_floating(&ctx).into_iter().map(|rect| PixelRect::from_points(rect, scale)).collect();
        let mut painters = self.painters.borrow_mut();
        let mut delta = std::mem::take(&mut painters.last_delta);
        let t = Instant::now();
        let unchanged = painters.shifting.unchanged(&mut shapes, scale, &delta, 1.0);
        let unchanged_time = t.elapsed();
        let size_u32 = (self.size.0 as u32, self.size.1 as u32);
        if unchanged && !painters.shifting.needs_whole(size_u32) {
            let t = Instant::now();
            painters.shifting.take_in(&mut delta, |_| ());
            let textures = t.elapsed();
            return Spent {
                ui: ui.as_secs_f64() * 1e6,
                unchanged: unchanged_time.as_secs_f64() * 1e6,
                textures: textures.as_secs_f64() * 1e6,
                ..Spent::default()
            };
        }
        let t = Instant::now();
        let primitives = ctx.tessellate(shapes, scale);
        let tessellate = t.elapsed();
        let [r, g, b, _] = self.harness.state().clear_color(&ctx.global_style().visuals);
        let channel = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let clear = egui::Color32::from_rgb(channel(r), channel(g), channel(b));
        let input = FrameInput { primitives: &primitives, scale, clear, scroll, floating: &floating };
        let t_all = Instant::now();
        let mut compose_time = Duration::ZERO;
        let composed = painters.shifting.take_in(&mut delta, |composer| {
            let t = Instant::now();
            let composed = composer.compose(&mut self.shifting, self.size, true, &input);
            compose_time = t.elapsed();
            composed
        });
        let textures = t_all.elapsed().saturating_sub(compose_time);
        Spent::of(&painters.shifting, ui, unchanged_time, tessellate, textures, compose_time, &composed)
    }
}

fn format_spent(name: &str, s: &Spent) -> String {
    format!(
        "{name:<22} ui {:7.1} unchanged {:6.1} tess {:6.1} tex {:7.1} shift {:6.1} mark {:6.1} finish {:5.1} raster {:7.1} compose {:7.1} µs  drawn {:8} presented {:8} copied {:8} shifted {:8}",
        s.ui, s.unchanged, s.tessellate, s.textures, s.shift, s.mark, s.finish, s.raster, s.total, s.pixels, s.presented, s.copied, s.shifted
    )
}

/// Times zooming 100 % → deep tiled zoom (~1000 %) → back to 100 % in a maximised 2560×1377
/// Klassisch window at 30 fps (the Remote Desktop cadence). Run with
/// `cargo test --release -p pdfcraft zoom_bench -- --ignored --nocapture`.
#[test]
#[ignore = "a benchmark: run it in release with --ignored --nocapture"]
fn zoom_bench() {
    let layout = Layout { size: egui::vec2(2560.0, 1377.0), ui: "classic", left: "open", panel: "pages", ..BENCH };
    let mut view = View::new(30, layout);
    view.settle();
    let mut zoom_frames = Vec::new();
    let mut peak_zoom = 1.0_f32;
    // 12 notches in (1.2214^12 ≈ 11.0x, crossing TILE_THRESHOLD into deep tiled zoom), then 12
    // notches back out to ~100 %, with one settle frame after each notch.
    for delta in std::iter::repeat_n(1.0_f32, 12).chain(std::iter::repeat_n(-1.0_f32, 12)) {
        zoom_frames.push(view.timed_shifting(view.zoom_wheel(delta)));
        peak_zoom = peak_zoom.max(view.harness.state().views[0].zoom);
        std::thread::sleep(std::time::Duration::from_millis(20));
        zoom_frames.push(view.timed_shifting(Vec::new()));
    }
    // Drain any remaining wheel-zoom easing before checking the settled scale.
    let mut final_zoom = view.harness.state().views[0].zoom;
    for _ in 0..15 {
        view.timed_shifting(Vec::new());
        let next = view.harness.state().views[0].zoom;
        if (next - final_zoom).abs() < 1e-4 {
            final_zoom = next;
            break;
        }
        final_zoom = next;
    }
    assert!(peak_zoom > 5.0 && peak_zoom < 20.0, "peak zoom {peak_zoom} should cross into tiled zoom without hitting the 64x cap");
    assert!((final_zoom - 1.0).abs() < 0.05, "final zoom {final_zoom} should return near 100 %");
    eprintln!(
        "zoom_bench 2560x1377 Klassisch 30 fps ({} frames, peak {:.0}%, final {:.0}%)",
        zoom_frames.len(),
        peak_zoom * 100.0,
        final_zoom * 100.0
    );
    eprintln!("{}", format_spent("zoom p50", &percentile(&zoom_frames, 50)));
    eprintln!("{}", format_spent("zoom p95", &percentile(&zoom_frames, 95)));
}

/// Times Klassisch with the left Pages panel open on a 200-page document at 2560×1377 and 30 fps
/// (the Remote Desktop cadence: one notch every 6 frames = 5/s): scrolling, pointer hover over
/// the page, and alternating top-toolbar / left-panel hover.
/// Run with `cargo test --release -p pdfcraft classic_bench -- --ignored --nocapture`.
#[test]
#[ignore = "a benchmark: run it in release with --ignored --nocapture"]
fn classic_bench() {
    let layout = Layout { size: egui::vec2(2560.0, 1377.0), ui: "classic", left: "open", panel: "pages", ..BENCH };
    let mut view = View::new(200, layout);
    view.settle();
    let mut scroll = Vec::new();
    let mut quiet = Vec::new();
    for i in 0..120 {
        let notch = i % 6 == 0;
        let events = if notch { view.wheel(egui::MouseWheelUnit::Line, -1.0) } else { Vec::new() };
        let s = view.timed_shifting(events);
        if notch || s.shifted > 0 || s.pixels > 0 {
            scroll.push(s);
        } else {
            quiet.push(s);
        }
    }
    assert!(!scroll.is_empty(), "scroll frames recorded");
    assert!(!quiet.is_empty(), "quiet frames recorded");
    let center = view.harness.state().views[0].viewport_rect().center();
    let hover: Vec<Spent> =
        (0..60).map(|i| view.timed_shifting(vec![egui::Event::PointerMoved(center + egui::vec2((i % 20) as f32 * 4.0, 0.0))])).collect();
    let top_btn = egui::pos2(80.0, 48.0);
    let bottom_left = egui::pos2(120.0, 1300.0);
    let opposite_hover: Vec<Spent> =
        (0..40).map(|i| view.timed_shifting(vec![egui::Event::PointerMoved(if i % 2 == 0 { top_btn } else { bottom_left })])).collect();
    eprintln!("classic_bench 2560x1377 Klassisch 30 fps 200 pages ({} scroll, {} quiet)", scroll.len(), quiet.len());
    eprintln!("{}", format_spent("scroll 5/s p50", &percentile(&scroll, 50)));
    eprintln!("{}", format_spent("scroll 5/s p95", &percentile(&scroll, 95)));
    eprintln!("{}", format_spent("quiet p50", &percentile(&quiet, 50)));
    eprintln!("{}", format_spent("hover page p50", &percentile(&hover, 50)));
    eprintln!("{}", format_spent("hover corners p50", &percentile(&opposite_hover, 50)));
    eprintln!("{}", format_spent("hover corners p95", &percentile(&opposite_hover, 95)));
}

/// Times the painter told the scroll region against the one comparing tiles in place, in the
/// measured window, at 20 and at 5 notches a second. Run with
/// `cargo test --release -p pdfcraft compose_bench -- --ignored --nocapture`.
#[test]
#[ignore = "a benchmark: run it in release with --ignored --nocapture"]
fn compose_bench() {
    let line = |name: &str, s: &Spent| {
        format!(
            "{name:<22} unchanged {:7.1} shift {:7.1} mark {:7.1} finish {:7.1} raster {:7.1} total {:7.1} µs  drawn {:8} presented {:8} copied {:8}",
            s.unchanged, s.shift, s.mark, s.finish, s.raster, s.total, s.pixels, s.presented, s.copied
        )
    };
    let maximised = Layout { size: egui::vec2(2560.0, 1377.0), ..BENCH };
    for (layout, (speed, every)) in [BENCH, maximised].into_iter().flat_map(|layout| [("20/s", 3_usize), ("5/s", 6)].map(|speed| (layout, speed))) {
        eprintln!("{:?}", layout.size);
        let mut view = View::new(30, layout);
        view.settle();
        {
            view.harness.step();
            let ctx = view.harness.ctx.clone();
            let shapes = view.harness.output().shapes.clone();
            let scroll = scroll_shift::take(&ctx).and_then(|shift| ScrollRegion::from_published(shift, 1.0, view.size));
            let floating: Vec<PixelRect> = scroll_shift::take_floating(&ctx).into_iter().map(|rect| PixelRect::from_points(rect, 1.0)).collect();
            let primitives = ctx.tessellate(shapes, 1.0);
            for (name, scroll) in [("step4", scroll), ("in-place", None)] {
                let input =
                    FrameInput { primitives: &primitives, scale: 1.0, clear: egui::Color32::from_rgb(30, 30, 30), scroll, floating: &floating };
                let mut painters = view.painters.borrow_mut();
                let c = &mut painters.in_place;
                let mut v: Vec<(f64, f64)> = (0..60)
                    .map(|_| {
                        c.invalidate();
                        c.compose(&mut view.in_place, view.size, true, &input);
                        (c.phases.mark.as_secs_f64() * 1e6, c.phases.raster.as_secs_f64() * 1e6)
                    })
                    .collect();
                v.sort_by(|a, b| a.1.total_cmp(&b.1));
                let raster = v[30].1;
                v.sort_by(|a, b| a.0.total_cmp(&b.0));
                eprintln!("{speed}: whole-window redraw x60 ({name}): mark {:.1} raster {:.1} µs", v[30].0, raster);
            }
        }
        let (mut scroll, mut quiet) = ((Vec::new(), Vec::new()), (Vec::new(), Vec::new()));
        for i in 0..300 {
            // 20 a second: a notch in two frames of three; 5 a second: one in six.
            let notch = if every == 3 { i % 3 != 2 } else { i % 6 == 0 };
            let events = if notch { view.wheel(egui::MouseWheelUnit::Line, -1.0) } else { Vec::new() };
            let (shifting, in_place, moved) = view.timed_frame(events);
            if moved {
                scroll.0.push(shifting);
                scroll.1.push(in_place);
            } else if in_place.pixels == 0 && shifting.pixels == 0 {
                quiet.0.push(shifting);
                quiet.1.push(in_place);
            }
        }
        eprintln!("{speed}: {} scroll frames, {} quiet frames", scroll.0.len(), quiet.0.len());
        eprintln!("{}", line("scroll step4", &medians(&scroll.0)));
        eprintln!("{}", line("scroll in-place", &medians(&scroll.1)));
        eprintln!("{}", line("quiet step4", &medians(&quiet.0)));
        eprintln!("{}", line("quiet in-place", &medians(&quiet.1)));
    }
}

/// Klassisch's fixed toolbar, tool row and side strips draw nothing while nothing changes: a quiet
/// window stays at 0 drawn pixels, at 100 % and 125 %, with the tool pane expanded or collapsed and
/// a panel open beside the navigation strip.
#[test]
fn a_quiet_classic_window_draws_nothing() {
    for scale in [1.0, 1.25] {
        for (left, panel) in [("open", "none"), ("closed", "bookmarks")] {
            let layout = Layout { scale, left, panel, ui: "classic", ..BENCH };
            let mut view = View::new(30, layout);
            view.settle();
            for i in 0..30 {
                let frame = view.frame(Vec::new());
                assert_eq!(frame.painted.pixels, 0, "{layout:?} quiet frame {i} drew pixels");
            }
        }
    }
}

/// Klassisch's page view scrolls by moving pixels, as Modern's does.
#[test]
fn the_classic_page_view_scrolls_by_moving_pixels() {
    scrolls_by_moving_pixels(Layout { ui: "classic", ..BENCH });
    scrolls_by_moving_pixels(Layout { scale: 1.25, left: "closed", panel: "bookmarks", ui: "classic", ..BENCH });
}

/// Counts non-font textured meshes (`TextureId != Managed(0)`) painted inside the page view's
/// `ContentMark::Start..End` range in the last harness pass.
fn page_content_image_meshes(shapes: &[egui::epaint::ClippedShape]) -> usize {
    let mut in_view = false;
    let mut count = 0;
    for clipped in shapes {
        match &clipped.shape {
            egui::Shape::Callback(cb) if let Some(mark) = scroll_shift::content_mark(cb) => {
                in_view = mark == scroll_shift::ContentMark::Start;
            }
            egui::Shape::Mesh(mesh) if in_view && mesh.texture_id != egui::TextureId::Managed(0) => {
                count += 1;
            }
            _ => {}
        }
    }
    count
}

/// Deep tiled zoom on the CPU painter shows flat paper instead of stretching the low-res backdrop
/// every frame, never shifts pixels on zoom-change frames, skips the paper fill and backdrop once
/// all visible tiles arrive, and stays bit-for-bit equal to a full repaint (including scrolling
/// at deep tiled zoom afterwards).
#[test]
fn deep_tiled_zoom_skips_backdrop_and_pixel_shifts_and_matches_full_repaint() {
    let layout = Layout { size: egui::vec2(1280.0, 800.0), ui: "classic", left: "closed", panel: "none", ..BENCH };
    let mut view = View::new(10, layout);
    view.settle();
    // Zoom in 10 notches (~7.4x on A4, crossing TILE_THRESHOLD into tiled zoom).
    let mut saw_tiled_paper_only = false;
    for step in 0..10 {
        let before = view.harness.state().views[0].zoom;
        let frame = view.frame(view.zoom_wheel(1.0));
        let after = view.harness.state().views[0].zoom;
        assert!(after > before, "step {step} zoomed in ({before} -> {after})");
        assert_eq!(frame.mismatched, 0, "zoom-in step {step} matched full repaint");
        assert_eq!(frame.on_screen, 0, "zoom-in step {step} matched on screen");
        assert_eq!(frame.painted.shifted, 0, "zoom-in step {step} must not shift pixels while zooming");
        // Past TILE_THRESHOLD (> 5.0x on A4), the newly zoomed scale has no tiles yet and
        // `zoom_shows_paper` must suppress the stretched low-res backdrop.
        if after > 5.0 {
            let images = page_content_image_meshes(&view.harness.output().shapes);
            assert_eq!(images, 0, "tiled zoom step {step} at {after:.2}x must not paint stretched backdrop");
            saw_tiled_paper_only = true;
        }
    }
    assert!(saw_tiled_paper_only, "reached tiled zoom");
    // Let sharp tiles at the deep zoom arrive and settle.
    view.settle();
    let settled_images = page_content_image_meshes(&view.harness.output().shapes);
    assert!(settled_images > 0, "sharp tiles painted once settled");
    // Once all visible tiles are loaded, no white paper rectangle is left underneath them.
    let mut in_view = false;
    let mut has_paper_rect = false;
    for clipped in &view.harness.output().shapes {
        match &clipped.shape {
            egui::Shape::Callback(cb) if let Some(mark) = scroll_shift::content_mark(cb) => {
                in_view = mark == scroll_shift::ContentMark::Start;
            }
            egui::Shape::Rect(rect) if in_view && rect.fill == egui::Color32::WHITE && rect.rect.area() > 10_000.0 => {
                has_paper_rect = true;
            }
            _ => {}
        }
    }
    assert!(!has_paper_rect, "paper fill under fully loaded tiles must be suppressed with reduced effects");
    // Scrolling at fixed deep tiled zoom preserves the backdrop preview when entering an
    // unloaded tile region, shifts pixels cleanly, and matches a full repaint bit-for-bit.
    let mut scrolled = false;
    for step in 0..4 {
        let frame = view.frame(view.wheel(egui::MouseWheelUnit::Line, -1.0));
        assert_eq!(frame.mismatched, 0, "deep-zoom scroll step {step} matched full repaint");
        assert_eq!(frame.on_screen, 0, "deep-zoom scroll step {step} matched on screen");
        if frame.painted.shifted > 0 {
            scrolled = true;
        }
    }
    assert!(scrolled, "scrolling after zoom still shifts pixels");
    // Jump far down the same zoomed page into an area with no sharp tiles yet: at fixed zoom
    // (`zooming == false`), the page backdrop preview stays visible rather than showing blank paper.
    let jump = view.frame(view.wheel(egui::MouseWheelUnit::Line, -40.0));
    assert_eq!(jump.mismatched, 0, "fixed-zoom jump matched full repaint");
    assert_eq!(jump.on_screen, 0, "fixed-zoom jump matched on screen");
    assert!(
        page_content_image_meshes(&view.harness.output().shapes) > 0,
        "scrolling at fixed deep zoom must keep the backdrop preview visible while new tiles render"
    );
    // Zoom back out: no pixel shifts and bit-for-bit equality throughout.
    for step in 0..10 {
        let frame = view.frame(view.zoom_wheel(-1.0));
        assert_eq!(frame.mismatched, 0, "zoom-out step {step} matched full repaint");
        assert_eq!(frame.on_screen, 0, "zoom-out step {step} matched on screen");
        assert_eq!(frame.painted.shifted, 0, "zoom-out step {step} must not shift pixels while zooming");
    }
}
