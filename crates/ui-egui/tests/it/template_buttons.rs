//! The office template buttons in the real shell (egui_kittest), with synthetic pictures: hidden
//! in a build without them, the cover sheet in one click, a stamp in two.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use pdfcraft_engine::templates::{TemplatePicture, Templates};
use pdfcraft_ui_egui::PdfCraftApp;

const COVER_TIP: &str = "Cover sheet: put it behind this page";
const STAMP_TIP: &str = "Stamp: put a signature under this page's text";

fn png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let img = craft_image_codecs::Image::from_u8(w, h, craft_image_codecs::ChannelLayout::Rgba, rgba.repeat((w * h) as usize)).unwrap();
    craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &craft_image_codecs::EncodeOptions::default()).unwrap()
}

fn synthetic() -> Templates {
    Templates {
        cover: Some(TemplatePicture::new("cover", "cover.png", png(4, 6, [30, 90, 200, 255]))),
        stamps: vec![
            TemplatePicture::new("Anna Muster", "Anna Muster.png", png(20, 10, [200, 30, 30, 255])),
            TemplatePicture::new("Bert Probe", "Bert Probe.png", png(10, 10, [0, 0, 0, 0])),
        ],
    }
}

fn harness(templates: Option<Templates>) -> Harness<'static, PdfCraftApp> {
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).with_step_dt(0.25).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        if let Some(t) = templates.clone() {
            app.templates = t;
        }
        app.open_bytes("form.pdf", None, include_bytes!("../data/form.pdf").to_vec()).unwrap();
        app
    });
    crate::support::settle(&mut h);
    h
}

fn undo_label(h: &Harness<'static, PdfCraftApp>) -> Option<String> {
    let s = h.state();
    s.session.get(s.views[0].id).unwrap().can_undo().map(str::to_string)
}

/// A build without template pictures (every CI build) shows neither button.
#[test]
fn the_buttons_are_hidden_without_template_pictures() {
    let h = harness(Some(Templates::default()));
    assert!(h.query_by_label(COVER_TIP).is_none());
    assert!(h.query_by_label(STAMP_TIP).is_none());
    // Only the stamps: only their button.
    let h = harness(Some(Templates { cover: None, ..synthetic() }));
    assert!(h.query_by_label(COVER_TIP).is_none());
    assert!(h.query_by_label(STAMP_TIP).is_some());
}

/// One click puts the cover behind the page; a second replaces it, so one undo leaves the first
/// cover and a second leaves the page as it was.
#[test]
fn the_cover_sheet_goes_behind_the_page_in_one_click_and_replaces_itself() {
    let mut h = harness(Some(synthetic()));
    assert_eq!(undo_label(&h), None);
    h.get_by_label(COVER_TIP).click();
    h.run_steps(3);
    assert_eq!(undo_label(&h).as_deref(), Some("Update background"));
    h.get_by_label(COVER_TIP).click();
    h.run_steps(3);
    let s = h.state();
    let doc = s.session.get(s.views[0].id).unwrap();
    assert!(doc.added().is_empty(), "a background, not an added picture");
    assert!(h.state_mut().execute("edit.undo"));
    h.run_steps(2);
    assert_eq!(undo_label(&h).as_deref(), Some("Update background"), "the first cover is still there");
    assert!(h.state_mut().execute("edit.undo"));
    h.run_steps(2);
    assert_eq!(undo_label(&h), None);
}

/// The stamp button lists the names; a name puts that picture under the text, selected.
#[test]
fn a_stamp_goes_under_the_text_in_two_clicks_and_is_selected() {
    let mut h = harness(Some(synthetic()));
    h.get_by_label(STAMP_TIP).click();
    h.run_steps(2);
    assert!(h.query_by_label("Bert Probe").is_some(), "the list shows every name");
    h.get_by_label("Anna Muster").click();
    h.run_steps(4);
    let s = h.state();
    let doc = s.session.get(s.views[0].id).unwrap();
    let added = doc.added();
    assert_eq!(added.len(), 1);
    let pdfcraft_engine::AddedContent::Image(img) = &added[0].content else { panic!("an image") };
    assert!(img.behind, "under the page's text");
    let page = &doc.info.pages[0];
    let r = img.rect;
    assert!(((r[2] - r[0]) - 0.35 * f64::from(page.width)).abs() < 0.5, "{r:?}");
    assert!((r[0] + r[2]) / 2.0 > f64::from(page.width) / 2.0, "right of the middle: {r:?}");
    assert_eq!(s.views[0].content.selected, Some((0, 0)), "selected, ready to drag");
    assert_eq!(undo_label(&h).as_deref(), Some("Add image"));
    assert!(h.query_by_label("Bert Probe").is_none(), "the list closed");
    assert!(h.state_mut().execute("edit.undo"));
    h.run_steps(2);
    let s = h.state();
    assert!(s.session.get(s.views[0].id).unwrap().added().is_empty());
}

/// A stamp just placed is dragged straight away, like any picture added behind the text.
#[test]
fn a_placed_stamp_drags_at_once() {
    let mut h = harness(Some(synthetic()));
    h.get_by_label(STAMP_TIP).click();
    h.run_steps(2);
    h.get_by_label("Anna Muster").click();
    h.run_steps(4);
    crate::support::settle(&mut h);
    let rect = |h: &Harness<'static, PdfCraftApp>| {
        let s = h.state();
        s.session.get(s.views[0].id).unwrap().added()[0].content.rect()
    };
    let before = rect(&h);
    let (screen, page_w) = {
        let s = h.state();
        let ph = s.session.get(s.views[0].id).unwrap().info.pages[0].height;
        let pw = s.session.get(s.views[0].id).unwrap().info.pages[0].width;
        let page = s.views[0].page_screen_rect(0).expect("on screen");
        let k = page.width() / pw;
        let p = |x: f64, y: f64| page.min + egui::vec2(x as f32 * k, (ph - y as f32) * k);
        (egui::Rect::from_two_pos(p(before[0], before[1]), p(before[2], before[3])), pw)
    };
    let grab = screen.center();
    let to = grab + egui::vec2(-60.0, 40.0);
    h.hover_at(grab);
    h.run_steps(1);
    h.drag_at(grab);
    h.run_steps(1);
    for k in 1..=6 {
        h.hover_at(grab + (to - grab) * (k as f32 / 6.0));
        h.run_steps(1);
    }
    h.drop_at(to);
    h.run_steps(3);
    let after = rect(&h);
    assert!(after[0] < before[0] - 5.0 && after[1] < before[1] - 5.0, "moved left and down: {before:?} -> {after:?} on a {page_w} pt page");
    assert!(((after[2] - after[0]) - (before[2] - before[0])).abs() < 0.01, "same size");
}

/// A long list of names stays inside the window and scrolls to its last name.
#[test]
fn a_long_stamp_list_scrolls_inside_the_window() {
    let names: Vec<String> = (0..60).map(|i| format!("Person {i:02}")).collect();
    let stamps = names.iter().map(|n| TemplatePicture::new(n, &format!("{n}.png"), png(4, 2, [0, 0, 0, 255]))).collect();
    let mut h = harness(Some(Templates { cover: None, stamps }));
    h.get_by_label(STAMP_TIP).click();
    h.run_steps(2);
    let window = 900.0;
    let first = h.get_by_label("Person 00").rect();
    assert!(first.max.y < window, "{first:?}");
    let last = h.get_by_label("Person 59").rect();
    assert!(last.min.y > window, "the last name starts below the window before scrolling: {last:?}");
    h.hover_at(egui::pos2(first.center().x, first.center().y));
    h.run_steps(1);
    for _ in 0..20 {
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -400.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
            source: egui::MouseWheelSource::Unknown,
        });
        h.run_steps(1);
    }
    h.run_steps(4);
    let last = h.get_by_label("Person 59").rect();
    assert!(last.max.y <= window, "scrolled into the window: {last:?}");
}
