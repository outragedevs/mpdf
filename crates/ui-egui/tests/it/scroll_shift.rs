//! With the desktop app's CPU painter, the page view tells the painter where its pages scroll
//! and how far, in whole device pixels, so the painter can move pixels instead of repainting.

use egui_kittest::Harness;
use pdfcraft_ui_egui::PdfCraftApp;
use pdfcraft_ui_egui::effects::Renderer;
use pdfcraft_ui_egui::scroll_shift::{self, snap};

/// `pages` empty 300×400 pt pages.
fn pages_pdf(pages: usize) -> Vec<u8> {
    let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 3 + i)).collect();
    let mut pdf = format!(
        "%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Kids [{}] /Count {pages} /MediaBox [0 0 300 400] >> endobj\n",
        kids.join(" ")
    );
    for i in 0..pages {
        pdf.push_str(&format!("{} 0 obj << /Type /Page /Parent 2 0 R >> endobj\n", 3 + i));
    }
    pdf.push_str("trailer << /Root 1 0 R >>\n%%EOF");
    pdf.into_bytes()
}

/// A continuous view of `pages` pages at `scale` pixels per point, drawn by `renderer`.
fn harness_pages_with_renderer(pages: usize, renderer: Renderer, scale: f32) -> Harness<'static, PdfCraftApp> {
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).with_pixels_per_point(scale).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.open_bytes("pages.pdf", None, pages_pdf(pages)).expect("opens");
        for (k, v) in [("left", "closed"), ("panel", "none"), ("layout", "continuous"), ("zoom", "100")] {
            app.set_option(k, v).unwrap();
        }
        app.effects.renderer = Some(renderer);
        app
    });
    h.run_steps(4);
    h
}

/// Turns the wheel by `delta` points over the pages and lets the view settle.
fn wheel(h: &mut Harness<'static, PdfCraftApp>, delta: f32) {
    let at = h.state().views[0].viewport_rect().center();
    h.input_mut().events.extend([
        egui::Event::PointerMoved(at),
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, delta),
            modifiers: egui::Modifiers::NONE,
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
        },
    ]);
    h.run_steps(20);
}

/// Several frames of a wheel turned by `delta` points each frame over the pages.
fn wheel_each_frame(h: &mut Harness<'static, PdfCraftApp>, delta: f32, frames: usize) {
    let at = h.state().views[0].viewport_rect().center();
    for _ in 0..frames {
        h.input_mut().events.extend([
            egui::Event::PointerMoved(at),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, delta),
                modifiers: egui::Modifiers::NONE,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
            },
        ]);
        h.step();
    }
}

/// A page on screen and its top-left corner in device pixels, as drawn this frame.
fn drawn_page(h: &Harness<'static, PdfCraftApp>, page: Option<usize>) -> (usize, egui::Pos2) {
    let rects = h.state().views[0].visible_page_rects();
    let (p, r) = match page {
        Some(p) => rects.into_iter().find(|(i, _)| *i == p).expect("the page is still on screen"),
        None => rects.into_iter().next().expect("a page on screen"),
    };
    (p, (r.min.to_vec2() * 1.25).to_pos2())
}

/// The shift published for the last frame, checked against where a page was drawn in the frame
/// before: the page moved by exactly the change in the offset, in whole pixels.
fn check_against(
    h: &Harness<'static, PdfCraftApp>,
    before: &(scroll_shift::ScrollShift, usize, egui::Pos2),
) -> (scroll_shift::ScrollShift, usize, egui::Pos2) {
    let s = scroll_shift::take(&h.ctx).expect("published every frame");
    let (page, at) = drawn_page(h, Some(before.1));
    let moved = at - before.2;
    let shift = [s.offset_px[0] - before.0.offset_px[0], s.offset_px[1] - before.0.offset_px[1]];
    assert!((moved.x + shift[0] as f32).abs() < 0.05 && (moved.y + shift[1] as f32).abs() < 0.05, "page moved {moved:?}, offset by {shift:?}");
    (s, page, at)
}

fn start(h: &Harness<'static, PdfCraftApp>) -> (scroll_shift::ScrollShift, usize, egui::Pos2) {
    let s = scroll_shift::take(&h.ctx).expect("published");
    let (page, at) = drawn_page(h, None);
    (s, page, at)
}

#[test]
fn the_page_view_scrolls_by_whole_device_pixels_on_the_cpu_painter() {
    let mut h = harness_pages_with_renderer(40, Renderer::Software, 1.25);
    h.step();
    let first = start(&h);
    // 37.3 points are 46.625 device pixels: the content still moves by whole pixels.
    wheel(&mut h, -37.3);
    let s = check_against(&h, &first).0;
    let offset = h.state().views[0].scroll_offset();
    assert!(offset.y > 0.0, "the wheel scrolled: {offset:?}");
    assert!((offset.y * 1.25 - s.offset_px[1] as f32).abs() <= 1.0, "{offset:?} {s:?}");
    let viewport = h.state().views[0].viewport_rect();
    assert!(viewport.contains_rect(s.viewport) && s.viewport.area() > 0.0, "{:?} within {viewport:?}", s.viewport);
    // A frame later the same region is published again, for that frame alone.
    h.step();
    assert_eq!(scroll_shift::take(&h.ctx).map(|s| s.offset_px), Some(s.offset_px));
    assert_eq!(scroll_shift::take(&h.ctx), None, "taken once");
}

#[test]
fn every_frame_of_a_wheel_glide_shifts_by_what_was_drawn() {
    let mut h = harness_pages_with_renderer(40, Renderer::Software, 1.25);
    h.step();
    let mut last = start(&h);
    wheel_each_frame(&mut h, -23.7, 1);
    for _ in 0..30 {
        last = check_against(&h, &last);
        h.step();
    }
    assert!(h.state().views[0].scroll_offset().y > 20.0);
}

/// The scroll offsets of `frames` frames of `drive` on each renderer.
fn offsets_on_both(drive: impl Fn(&mut Harness<'static, PdfCraftApp>) -> Vec<f32>) -> (Vec<f32>, Vec<f32>) {
    let mut gpu = harness_pages_with_renderer(40, Renderer::Wgpu, 1.25);
    let mut cpu = harness_pages_with_renderer(40, Renderer::Software, 1.25);
    (drive(&mut gpu), drive(&mut cpu))
}

#[test]
fn motion_under_a_pixel_a_frame_adds_up_as_on_wgpu() {
    let (gpu, cpu) = offsets_on_both(|h| {
        let mut seen = vec![h.state().views[0].scroll_offset().y];
        for _ in 0..10 {
            wheel_each_frame(h, -0.3, 1);
            seen.push(h.state().views[0].scroll_offset().y);
        }
        h.run_steps(10);
        seen.push(h.state().views[0].scroll_offset().y);
        seen
    });
    let moved = cpu.last().unwrap() - cpu[0];
    assert!(moved > 2.5, "ten 0.3-point turns move about 3 points or more: {cpu:?}");
    assert_eq!(cpu, gpu, "the CPU painter scrolls exactly as wgpu does");
}

#[test]
fn a_touch_pan_and_what_follows_the_lift_move_as_on_wgpu() {
    let (gpu, cpu) = offsets_on_both(|h| {
        h.state_mut().quick_tool = pdfcraft_ui_egui::QuickTool::Hand;
        h.run_steps(2);
        let v = h.state().views[0].viewport_rect();
        let touch = |phase, pos| egui::Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), phase, pos, force: None };
        let button =
            |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        let mut at = egui::pos2(v.center().x, v.center().y + 200.0);
        h.input_mut().events.extend([touch(egui::TouchPhase::Start, at), egui::Event::PointerMoved(at), button(at, true)]);
        h.step();
        let mut seen = vec![];
        // A digitizer's fractional steps, some under a device pixel.
        for dy in [13.3, 0.3, 0.3, 27.9, 0.6, 41.1] {
            at.y -= dy;
            h.input_mut().events.extend([touch(egui::TouchPhase::Move, at), egui::Event::PointerMoved(at)]);
            h.step();
            seen.push(h.state().views[0].scroll_offset().y);
        }
        h.input_mut().events.extend([touch(egui::TouchPhase::End, at), button(at, false), egui::Event::PointerGone]);
        for _ in 0..8 {
            h.step();
            seen.push(h.state().views[0].scroll_offset().y);
        }
        seen
    });
    assert!(cpu[5] - cpu[0] > 60.0, "the pan scrolled: {cpu:?}");
    assert_eq!(cpu, gpu, "the CPU painter pans, and goes on after the lift, exactly as wgpu does");
}

#[test]
fn no_shift_is_published_for_wgpu_or_split_views() {
    let mut h = harness_pages_with_renderer(40, Renderer::Wgpu, 1.25);
    wheel(&mut h, -37.3);
    assert_eq!(scroll_shift::take(&h.ctx), None, "wgpu repaints as it always did");

    let mut h = harness_pages_with_renderer(40, Renderer::Software, 1.25);
    h.step();
    assert!(scroll_shift::take(&h.ctx).is_some(), "one page view publishes");
    h.state_mut().split_tab(0, false);
    h.run_steps(4);
    assert_eq!(h.state().views.len(), 2, "split view shows the document twice");
    assert_eq!(scroll_shift::take(&h.ctx), None, "two page views publish nothing");
    h.state_mut().unsplit();
    h.run_steps(4);
    assert_eq!(h.state().views.len(), 1, "split view ended");
    assert!(scroll_shift::take(&h.ctx).is_some(), "one page view publishes again");
}

#[test]
fn the_quick_bar_is_told_as_floating_over_the_pages_on_the_cpu_painter_only() {
    let mut h = harness_pages_with_renderer(40, Renderer::Software, 1.25);
    h.step();
    let floating = scroll_shift::take_floating(&h.ctx);
    let viewport = h.state().views[0].viewport_rect();
    assert_eq!(floating.len(), 1, "the quick-action bar: {floating:?}");
    assert!(floating[0].intersects(viewport) && floating[0].width() < viewport.width() / 4.0, "a small part of the pages: {floating:?} {viewport:?}");

    let mut h = harness_pages_with_renderer(40, Renderer::Wgpu, 1.25);
    h.step();
    assert_eq!(scroll_shift::take_floating(&h.ctx), vec![], "wgpu is told nothing");
}

/// The marks around the page view's own shapes in one pass's output, in order.
fn content_marks(output: &egui::FullOutput) -> Vec<(scroll_shift::ContentMark, egui::Rect)> {
    output
        .shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            egui::Shape::Callback(callback) => scroll_shift::content_mark(callback).map(|mark| (mark, clipped.clip_rect)),
            _ => None,
        })
        .collect()
}

#[test]
fn the_page_view_marks_its_own_shapes_on_the_cpu_painter_only() {
    use scroll_shift::ContentMark::{End, Start};
    let mut h = harness_pages_with_renderer(40, Renderer::Software, 1.25);
    h.step();
    let marks = content_marks(h.output());
    let viewport = h.state().views[0].viewport_rect();
    assert_eq!(marks.iter().map(|(mark, _)| *mark).collect::<Vec<_>>(), vec![Start, End], "one start and one end: {marks:?}");
    // Both carry the clip the pages are drawn with: the scroll region the painter is told.
    for (mark, clip) in &marks {
        assert!(clip.intersects(viewport) && viewport.contains_rect(clip.shrink(0.5)), "{mark:?}: {clip:?} in {viewport:?}");
    }

    let mut h = harness_pages_with_renderer(40, Renderer::Wgpu, 1.25);
    h.step();
    assert_eq!(content_marks(h.output()), vec![], "wgpu gets no callbacks it cannot run");
}

#[test]
fn snapping_keeps_whole_device_pixels() {
    assert_eq!(snap(10.3, 1.25), 10.4);
    assert_eq!(snap(0.0, 2.0), 0.0);
}
