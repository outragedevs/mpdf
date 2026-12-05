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
}

/// The harness's renderer: hands every pass's texture changes to the composers.
struct Textures(Rc<RefCell<Painters>>);

impl TestRenderer for Textures {
    fn handle_delta(&mut self, delta: &mut TexturesDelta) {
        let mut painters = self.0.borrow_mut();
        let Painters { shifting, in_place, whole } = &mut *painters;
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

/// What the window shows after `composed` is handed to it from `buffer` (`width` pixels a row):
/// the window moves its own pixels as `ScrollPresent` says (as `ScrollDC` does), then copies the
/// rest from the buffer; or, when `copy_moved`, copies the moved pixels instead, as when the
/// window can't move them; or copies the one `present` rectangle.
fn show(window: &mut [u32], buffer: &[u32], width: usize, composed: &super::Composed, copy_moved: bool) {
    let copy = |window: &mut [u32], rect: PixelRect| {
        for y in rect.y0.max(0)..rect.y1 {
            for x in rect.x0.max(0)..rect.x1 {
                let at = y as usize * width + x as usize;
                if let (Some(to), Some(from)) = (window.get_mut(at), buffer.get(at)) {
                    *to = *from;
                }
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
            if let Some(present) = composed.present {
                copy(window, present);
            }
        }
    }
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
        let Layout { scale, size, left, panel, damaged } = layout;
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
                for (k, v) in [("left", left), ("panel", panel), ("layout", "continuous"), ("zoom", "100")] {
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
        let scroll = scroll_shift::take(&ctx).and_then(|shift| ScrollRegion::from_shift(shift.viewport, shift.offset_px, scale, self.size));
        let floating: Vec<PixelRect> = scroll_shift::take_floating(&ctx).into_iter().map(|rect| PixelRect::from_points(rect, scale)).collect();
        let primitives = ctx.tessellate(shapes, scale);
        let [r, g, b, _] = self.harness.state().clear_color(&ctx.global_style().visuals);
        let channel = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let clear = egui::Color32::from_rgb(channel(r), channel(g), channel(b));
        let input = FrameInput { primitives: &primitives, scale, clear, scroll, floating: &floating };
        let mut painters = self.painters.borrow_mut();
        let composed = painters.shifting.compose(&mut self.shifting, self.size, true, &input);
        let in_place = painters.in_place.compose(&mut self.in_place, self.size, true, &FrameInput { scroll: None, ..input });
        let mut whole = vec![0; self.shifting.len()];
        painters.whole.compose(&mut whole, self.size, false, &input);
        let mismatched = whole.iter().zip(&self.shifting).filter(|(a, b)| a != b).count();
        let copy_moved = composed.scroll.is_some() && {
            self.scrolled += 1;
            self.scrolled.is_multiple_of(2)
        };
        show(&mut self.window, &self.shifting, self.size.0, &composed, copy_moved);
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
}

/// The Remote Desktop measurements' window: 1920×1009 at 100 %, the tools panel open beside the
/// pages and nothing above them, so the page area's backdrop has the scroll region's clip and
/// the region starts at (273, 86), off the tiles.
const BENCH: Layout = Layout { scale: 1.0, size: egui::vec2(1920.0, 1009.0), left: "open", panel: "none", damaged: false };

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
    unchanged: f64,
    shift: f64,
    mark: f64,
    finish: f64,
    raster: f64,
    total: f64,
    pixels: u64,
    presented: u64,
}

impl Spent {
    fn of(composer: &Composer, unchanged: std::time::Duration, total: std::time::Duration, painted: &Painted) -> Self {
        let us = |d: std::time::Duration| d.as_secs_f64() * 1e6;
        let p = composer.phases;
        Self {
            unchanged: us(unchanged),
            shift: us(p.shift),
            mark: us(p.mark),
            finish: us(p.finish),
            raster: us(p.raster),
            total: us(total),
            pixels: painted.pixels,
            presented: painted.presented,
        }
    }
}

/// The median of each field of `frames`.
fn medians(frames: &[Spent]) -> Spent {
    let median = |f: fn(&Spent) -> f64| {
        let mut v: Vec<f64> = frames.iter().map(f).collect();
        v.sort_by(f64::total_cmp);
        v.get(v.len() / 2).copied().unwrap_or(0.0)
    };
    let median_u = |f: fn(&Spent) -> u64| {
        let mut v: Vec<u64> = frames.iter().map(f).collect();
        v.sort_unstable();
        v.get(v.len() / 2).copied().unwrap_or(0)
    };
    Spent {
        unchanged: median(|s| s.unchanged),
        shift: median(|s| s.shift),
        mark: median(|s| s.mark),
        finish: median(|s| s.finish),
        raster: median(|s| s.raster),
        total: median(|s| s.total),
        pixels: median_u(|s| s.pixels),
        presented: median_u(|s| s.presented),
    }
}

impl View {
    /// One pass with `events`, composed by the painter told the scroll region and by the one that
    /// compares tiles in place, each timed: (shifting, in place, whether pixels moved).
    fn timed_frame(&mut self, events: Vec<egui::Event>) -> (Spent, Spent, bool) {
        use std::time::Instant;
        self.harness.input_mut().events.extend(events);
        self.harness.step();
        let ctx = self.harness.ctx.clone();
        let scale = ctx.pixels_per_point();
        let shapes = self.harness.output().shapes.clone();
        let scroll = scroll_shift::take(&ctx).and_then(|shift| ScrollRegion::from_shift(shift.viewport, shift.offset_px, scale, self.size));
        let floating: Vec<PixelRect> = scroll_shift::take_floating(&ctx).into_iter().map(|rect| PixelRect::from_points(rect, scale)).collect();
        // The painter that compares tiles in place never sees the page view's marks, as before them.
        let unmarked: Vec<egui::epaint::ClippedShape> =
            shapes.iter().filter(|c| !matches!(&c.shape, egui::Shape::Callback(cb) if scroll_shift::content_mark(cb).is_some())).cloned().collect();
        let none = TexturesDelta::default();
        let mut painters = self.painters.borrow_mut();
        let t = Instant::now();
        painters.shifting.unchanged(&shapes, scale, &none, 1.0);
        let shifting_unchanged = t.elapsed();
        let t = Instant::now();
        painters.in_place.unchanged(&unmarked, scale, &none, 1.0);
        let in_place_unchanged = t.elapsed();
        let primitives = ctx.tessellate(shapes, scale);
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
            Spent::of(&painters.shifting, shifting_unchanged, shifting_total, &composed.painted),
            Spent::of(&painters.in_place, in_place_unchanged, in_place_total, &in_place.painted),
            composed.painted.shifted > 0,
        )
    }
}

/// Times the painter told the scroll region against the one comparing tiles in place, in the
/// measured window, at 20 and at 5 notches a second. Run with
/// `cargo test --release -p pdfcraft compose_bench -- --ignored --nocapture`.
#[test]
#[ignore = "a benchmark: run it in release with --ignored --nocapture"]
fn compose_bench() {
    let line = |name: &str, s: &Spent| {
        format!(
            "{name:<22} unchanged {:7.1} shift {:7.1} mark {:7.1} finish {:7.1} raster {:7.1} total {:7.1} µs  drawn {:8} presented {:8}",
            s.unchanged, s.shift, s.mark, s.finish, s.raster, s.total, s.pixels, s.presented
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
            let scroll = scroll_shift::take(&ctx).and_then(|shift| ScrollRegion::from_shift(shift.viewport, shift.offset_px, 1.0, view.size));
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
