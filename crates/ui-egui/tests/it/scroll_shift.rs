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

#[test]
fn the_page_view_scrolls_by_whole_device_pixels_on_the_cpu_painter() {
    let mut h = harness_pages_with_renderer(40, Renderer::Software, 1.25);
    // 37.3 points are 46.625 device pixels: not a whole number unless the view snaps.
    wheel(&mut h, -37.3);
    let s = scroll_shift::take(&h.ctx).expect("published");
    let offset = h.state().views[0].scroll_offset();
    assert!(offset.y > 0.0, "the wheel scrolled: {offset:?}");
    assert_eq!(((offset.y * 1.25) - s.offset_px[1] as f32).abs(), 0.0, "{offset:?} {s:?}");
    assert_eq!(((offset.x * 1.25) - s.offset_px[0] as f32).abs(), 0.0, "{offset:?} {s:?}");
    let viewport = h.state().views[0].viewport_rect();
    assert!(viewport.contains_rect(s.viewport) && s.viewport.area() > 0.0, "{:?} within {viewport:?}", s.viewport);
    // A frame later the same region is published again, for that frame alone.
    h.step();
    assert_eq!(scroll_shift::take(&h.ctx).map(|s| s.offset_px), Some(s.offset_px));
    assert_eq!(scroll_shift::take(&h.ctx), None, "taken once");
}

#[test]
fn no_shift_is_published_for_wgpu_or_split_views() {
    let mut h = harness_pages_with_renderer(40, Renderer::Wgpu, 1.25);
    wheel(&mut h, -37.3);
    assert_eq!(scroll_shift::take(&h.ctx), None, "wgpu repaints as it always did");
    let offset = h.state().views[0].scroll_offset();
    assert_ne!((offset.y * 1.25).fract(), 0.0, "wgpu keeps the offset as the wheel left it: {offset:?}");

    let mut h = harness_pages_with_renderer(40, Renderer::Software, 1.25);
    h.step();
    assert!(scroll_shift::take(&h.ctx).is_some(), "one page view publishes");
    h.state_mut().split_tab(0, false);
    h.run_steps(4);
    assert_eq!(h.state().views.len(), 2, "split view shows the document twice");
    assert_eq!(scroll_shift::take(&h.ctx), None, "two page views publish nothing");
}

#[test]
fn snapping_keeps_whole_device_pixels() {
    assert_eq!(snap(10.3, 1.25), 10.4);
    assert_eq!(snap(0.0, 2.0), 0.0);
}
