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

/// Minimal A4 PDF with a paragraph spanning the middle of the page where a placed stamp lands.
fn text_under_stamp_pdf() -> Vec<u8> {
    let content = b"BT /F1 18 Tf 260 420 Td (Invoice total due right here on the page) Tj ET";
    let objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        [format!("<< /Length {} >>\nstream\n", content.len()).as_bytes(), content.as_slice(), b"\nendstream"].concat(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![0usize];
    for (idx, obj) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", idx + 1).as_bytes());
        out.extend_from_slice(obj);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());
    out
}

/// Dragging a selected stamp from a point overlapping a text paragraph (including the paragraph's
/// edge) must move the stamp rather than grabbing or rewrapping the paragraph.
#[test]
fn a_selected_stamp_over_text_drags_the_stamp_not_the_paragraph() {
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).with_step_dt(0.25).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.templates = synthetic();
        app.open_bytes("invoice.pdf", None, text_under_stamp_pdf()).unwrap();
        app
    });
    crate::support::settle(&mut h);

    h.get_by_label(STAMP_TIP).click();
    h.run_steps(2);
    h.get_by_label("Anna Muster").click();
    h.run_steps(4);
    crate::support::settle(&mut h);

    let stamp_rect = |h: &Harness<'static, PdfCraftApp>| {
        let s = h.state();
        s.session.get(s.views[0].id).unwrap().added()[0].content.rect()
    };
    let para_rect = |h: &Harness<'static, PdfCraftApp>| {
        let s = h.state();
        s.session.get(s.views[0].id).unwrap().text_blocks(0)[0].rect
    };

    let before_stamp = stamp_rect(&h);
    let before_para = para_rect(&h);
    // Find a point inside both the stamp and the text paragraph (near the paragraph's left edge
    // if it overlaps, or the overlap center).
    let ox0 = before_stamp[0].max(before_para[0]);
    let oy0 = before_stamp[1].max(before_para[1]);
    let ox1 = before_stamp[2].min(before_para[2]);
    let oy1 = before_stamp[3].min(before_para[3]);
    assert!(ox1 > ox0 && oy1 > oy0, "stamp {before_stamp:?} must overlap text paragraph {before_para:?}");

    let to_screen = |h: &Harness<'static, PdfCraftApp>, x: f64, y: f64| {
        let s = h.state();
        let ph = s.session.get(s.views[0].id).unwrap().info.pages[0].height;
        let pw = s.session.get(s.views[0].id).unwrap().info.pages[0].width;
        let page = s.views[0].page_screen_rect(0).expect("on screen");
        let k = page.width() / pw;
        page.min + egui::vec2(x as f32 * k, (ph - y as f32) * k)
    };

    let drag = |h: &mut Harness<'static, PdfCraftApp>, grab: egui::Pos2, delta: egui::Vec2| {
        let to = grab + delta;
        h.hover_at(grab);
        h.run_steps(1);
        h.drag_at(grab);
        h.run_steps(1);
        for k in 1..=6 {
            h.hover_at(grab + delta * (k as f32 / 6.0));
            h.run_steps(1);
        }
        h.drop_at(to);
        h.run_steps(4);
    };

    // First drag starting in the middle of the paragraph body overlapping the stamp.
    let body_grab = to_screen(&h, (ox0 + ox1) * 0.5, (oy0 + oy1) * 0.5);
    drag(&mut h, body_grab, egui::vec2(-30.0, 20.0));
    let mid_stamp = stamp_rect(&h);
    assert!(
        mid_stamp[0] < before_stamp[0] - 5.0 && mid_stamp[1] < before_stamp[1] - 5.0,
        "selected stamp must move when dragged from paragraph body: {before_stamp:?} -> {mid_stamp:?}"
    );
    assert_eq!(para_rect(&h), before_para, "text paragraph must stay untouched when dragging from its body");

    // Second drag starting right on the paragraph's left edge (`Layer::Handle` rewrap grip).
    let edge_ox0 = mid_stamp[0].max(before_para[0]);
    let edge_oy0 = mid_stamp[1].max(before_para[1]);
    let edge_oy1 = mid_stamp[3].min(before_para[3]);
    assert!(edge_oy1 > edge_oy0 && edge_ox0 < mid_stamp[2], "stamp {mid_stamp:?} still overlaps paragraph edge {before_para:?}");
    let edge_grab = to_screen(&h, edge_ox0 + 1.0, (edge_oy0 + edge_oy1) * 0.5);
    drag(&mut h, edge_grab, egui::vec2(-25.0, 20.0));
    let after_stamp = stamp_rect(&h);
    assert!(
        after_stamp[0] < mid_stamp[0] - 5.0 && after_stamp[1] < mid_stamp[1] - 5.0,
        "selected stamp must move when dragged from paragraph edge: {mid_stamp:?} -> {after_stamp:?}"
    );
    assert_eq!(para_rect(&h), before_para, "text paragraph must stay untouched when dragging from its edge");

    // Once the stamp is unselected by clicking empty page, clicking on the text paragraph still opens it.
    let blank = to_screen(&h, 60.0, 750.0);
    h.hover_at(blank);
    h.run_steps(1);
    h.drag_at(blank);
    h.run_steps(1);
    h.drop_at(blank);
    h.run_steps(2);
    assert!(h.state().views[0].image_selection.is_none());
    let text_pt = to_screen(&h, (before_para[0] + before_para[2]) * 0.5, (before_para[1] + before_para[3]) * 0.5);
    h.hover_at(text_pt);
    h.run_steps(1);
    h.drag_at(text_pt);
    h.run_steps(1);
    h.drop_at(text_pt);
    h.run_steps(3);
    assert!(h.state().views[0].line_editor.is_some(), "unselected stamp must still let text above it be edited");
}

const FIXED_TIP: &str = "Save as non-editable PDF";

/// Clicking the 3rd button opens Save as non-editable PDF with permissions lock off by default,
/// bakes Deckblatt + Stempel into a flat PDF with zero text/fields, and leaves the open tab untouched.
#[test]
fn save_fixed_pdf_button_dialog_defaults_and_writes_flat_pdf() {
    let dir = std::env::temp_dir().join(format!("pdfcraft-ui-fixed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("form_fixiert.pdf");

    let mut h = harness(Some(synthetic()));
    // Place cover + stamp first, matching the office workflow.
    h.get_by_label(COVER_TIP).click();
    h.run_steps(3);
    h.get_by_label(STAMP_TIP).click();
    h.run_steps(2);
    h.get_by_label("Anna Muster").click();
    h.run_steps(3);
    assert_eq!(undo_label(&h).as_deref(), Some("Add image"));

    // Open the non-editable PDF dialog from the 3rd button.
    h.state_mut().fixed_pdf_path_override = Some(out.to_string_lossy().into_owned());
    h.get_by_label(FIXED_TIP).click();
    h.run_steps(3);
    assert_eq!(h.state().dialog, Some(pdfcraft_ui_egui::Dialog::SaveFixed));
    assert!(!h.state().fixed_pdf_draft.lock_permissions, "permissions lock must be off by default");
    assert!(h.query_by_label_contains("Not required").is_some(), "helper note must explain that permissions password is not required");

    // Click "Save as…" and verify the generated PDF is flat and the open tab stays untouched.
    h.get_by_label("Save as…").click();
    h.run_steps(4);
    assert!(out.exists(), "fixed PDF must be written to {}", out.display());
    assert_eq!(undo_label(&h).as_deref(), Some("Add image"), "open document must remain untouched");
    assert!(h.state().session.get(h.state().views[0].id).unwrap().dirty, "open document stays dirty");

    let bytes = std::fs::read(&out).unwrap();
    let mut check = pdfcraft_engine::Session::new();
    let id = check.open("form_fixiert.pdf", None, std::sync::Arc::new(bytes.clone()), None).unwrap();
    let doc = check.get(id).unwrap();
    assert!(!doc.info.encrypted);
    assert!(doc.info.fields.is_empty(), "form fields must be baked away");
    assert!(doc.info.annotations.is_empty(), "annotations must be baked away");
    let mut renderer = pdfcraft_render::PageRenderer::new(std::sync::Arc::new(bytes), Default::default());
    let txt = renderer.render(pdfcraft_render::RenderRequest { page: 0, kind: pdfcraft_render::RequestKind::Text, scale: 1.0, ..Default::default() });
    assert!(txt.text.is_none_or(|t| t.plain_text().trim().is_empty()), "fixed PDF must contain no extractable text");

    let _ = std::fs::remove_dir_all(&dir);
}

/// Enabling the optional permissions checkbox writes an AES-256 permissions-locked PDF that opens
/// without a password, forbids edits/copying, and immediately clears the typed password draft.
#[test]
fn save_fixed_pdf_optional_permissions_lock_encrypts_and_clears_password() {
    let dir = std::env::temp_dir().join(format!("pdfcraft-ui-fixed-lock-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("form_locked_fixiert.pdf");

    let mut h = harness(Some(Templates::default()));
    // Even without template pictures compiled in, the fixed-PDF button is available.
    h.state_mut().fixed_pdf_path_override = Some(out.to_string_lossy().into_owned());
    h.get_by_label(FIXED_TIP).click();
    h.run_steps(3);
    assert_eq!(h.state().dialog, Some(pdfcraft_ui_egui::Dialog::SaveFixed));

    h.get_by_label("Also lock document permissions (permissions password)").click();
    h.run_steps(2);
    assert!(h.state().fixed_pdf_draft.lock_permissions);
    h.state_mut().fixed_pdf_draft.permissions_password = "kanzlei-secret".into();
    h.run_steps(2);

    h.get_by_label("Save as…").click();
    h.run_steps(4);
    assert!(h.state().fixed_pdf_draft.permissions_password.is_empty(), "password draft must be cleared after saving");
    assert!(!h.state().fixed_pdf_draft.lock_permissions, "checkbox resets after closing");

    let bytes = std::fs::read(&out).unwrap();
    let mut check = pdfcraft_engine::Session::new();
    let id = check.open("form_locked_fixiert.pdf", None, std::sync::Arc::new(bytes), None).unwrap();
    let doc = check.get(id).unwrap();
    assert!(doc.info.encrypted);
    let perms = doc.permissions().expect("must have permissions");
    assert!(!perms.owner);
    assert!(perms.print_high_quality());
    assert!(!perms.modify());
    assert!(!perms.copy());

    let _ = std::fs::remove_dir_all(&dir);
}

/// Overwriting an open document's source path with a non-editable copy is refused cleanly and
/// leaves the original file on disk untouched.
#[test]
fn save_fixed_pdf_refuses_to_overwrite_open_source_document() {
    let dir = std::env::temp_dir().join(format!("pdfcraft-ui-fixed-overwrite-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let src_path = dir.join("original.pdf");
    let orig_bytes = include_bytes!("../data/form.pdf").to_vec();
    std::fs::write(&src_path, &orig_bytes).unwrap();
    let src_str = src_path.to_string_lossy().into_owned();

    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).with_step_dt(0.25).build_eframe({
        let src_str = src_str.clone();
        let orig_bytes = orig_bytes.clone();
        move |_cc| {
            let mut app = PdfCraftApp::new();
            app.set_option("language", "en").unwrap();
            app.open_bytes("original.pdf", Some(src_str), orig_bytes).unwrap();
            app
        }
    });
    crate::support::settle(&mut h);

    h.state_mut().fixed_pdf_path_override = Some(src_str);
    h.get_by_label(FIXED_TIP).click();
    h.run_steps(3);
    h.get_by_label("Save as…").click();
    h.run_steps(4);

    assert_eq!(std::fs::read(&src_path).unwrap(), orig_bytes, "open source file must never be overwritten");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Selecting Compact (200 DPI) produces a lower-pixel raster than Standard (300 DPI) while baking
/// unsaved form field values into the flat image.
#[test]
fn save_fixed_pdf_compact_preset_and_unsaved_form_value() {
    let dir = std::env::temp_dir().join(format!("pdfcraft-ui-fixed-compact-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out_before = dir.join("form_before_fixiert.pdf");
    let out_std = dir.join("form_std_fixiert.pdf");
    let out_cmp = dir.join("form_cmp_fixiert.pdf");
    let out_small = dir.join("form_small_fixiert.pdf");

    let mut h = harness(Some(Templates::default()));
    // Capture a baseline Compact fixed PDF before filling the text field.
    let (field_name, field_rect, page_height) = {
        let app = h.state();
        let (_, id) = app.active_ids().unwrap();
        let doc = app.session.get(id).unwrap();
        let f = doc.info.fields.iter().find(|f| f.kind == pdfcraft_render::FieldKind::Text).unwrap();
        (f.name.clone(), f.rect.unwrap(), doc.info.pages[f.page.unwrap()].height)
    };
    h.state_mut().fixed_pdf_path_override = Some(out_before.to_string_lossy().into_owned());
    h.get_by_label(FIXED_TIP).click();
    h.run_steps(3);
    h.get_by_label("Compact (200 DPI — usually smaller file for portals)").click();
    h.run_steps(2);
    h.get_by_label("Save as…").click();
    h.run_steps(4);

    // Fill the text field without saving the open document.
    assert!(
        h.state_mut()
            .apply_edit(pdfcraft_engine::Edit::SetFieldValue { name: field_name, value: pdfcraft_engine::FieldValue::Text("998877".into()) })
    );
    h.run_steps(2);

    // Save Standard (300 DPI).
    h.state_mut().fixed_pdf_path_override = Some(out_std.to_string_lossy().into_owned());
    h.get_by_label(FIXED_TIP).click();
    h.run_steps(3);
    assert_eq!(h.state().fixed_pdf_draft.preset, pdfcraft_ui_egui::FixedPdfPreset::Standard, "Standard (300 DPI) must be the default");
    h.get_by_label("Save as…").click();
    h.run_steps(4);

    // Save Compact (200 DPI).
    h.state_mut().fixed_pdf_path_override = Some(out_cmp.to_string_lossy().into_owned());
    h.get_by_label(FIXED_TIP).click();
    h.run_steps(3);
    h.get_by_label("Compact (200 DPI — usually smaller file for portals)").click();
    h.run_steps(2);
    assert_eq!(h.state().fixed_pdf_draft.preset, pdfcraft_ui_egui::FixedPdfPreset::Compact);
    h.get_by_label("Save as…").click();
    h.run_steps(4);

    // Save Small (150 DPI).
    h.state_mut().fixed_pdf_path_override = Some(out_small.to_string_lossy().into_owned());
    h.get_by_label(FIXED_TIP).click();
    h.run_steps(3);
    h.get_by_label("Small (150 DPI — usually smallest file, e.g. for email)").click();
    h.run_steps(2);
    assert_eq!(h.state().fixed_pdf_draft.preset, pdfcraft_ui_egui::FixedPdfPreset::Small);
    h.get_by_label("Save as…").click();
    h.run_steps(4);

    let image_width = |path: &std::path::Path| {
        let cos = pdfcraft_cos::Document::open(std::sync::Arc::new(std::fs::read(path).unwrap())).unwrap();
        let root = cos.root().unwrap();
        let pages_ref = cos.get(root).as_dict().unwrap().reference(b"Pages").unwrap();
        let pages_obj = cos.get(pages_ref);
        let page_ref = pages_obj.as_dict().unwrap().get(b"Kids").unwrap().as_array().unwrap()[0].as_ref().unwrap();
        let page_obj = cos.get(page_ref);
        let res_obj = cos.resolve(page_obj.as_dict().unwrap().get(b"Resources").unwrap());
        let xobj_obj = cos.resolve(res_obj.as_dict().unwrap().get(b"XObject").unwrap());
        let im_ref = xobj_obj.as_dict().unwrap().reference(b"Im0").unwrap();
        match cos.get(im_ref).as_ref() {
            pdfcraft_cos::Object::Stream(s) => s.dict.int(b"Width").unwrap(),
            other => panic!("expected image stream, got {other:?}"),
        }
    };
    let w_std = image_width(&out_std);
    let w_cmp = image_width(&out_cmp);
    let w_small = image_width(&out_small);
    assert!(w_small < w_cmp && w_cmp < w_std, "widths must order Small ({w_small}) < Compact ({w_cmp}) < Standard ({w_std})");

    // Verify form fields are baked (none remain interactive) AND the unsaved "998877" glyphs
    // actually appear as dark pixels inside the field rectangle in the Compact output.
    let cmp_bytes = std::sync::Arc::new(std::fs::read(&out_cmp).unwrap());
    let mut check = pdfcraft_engine::Session::new();
    let cid = check.open("cmp.pdf", None, cmp_bytes.clone(), None).unwrap();
    assert!(check.get(cid).unwrap().info.fields.is_empty());

    let dark_pixels_in_field = |bytes: std::sync::Arc<Vec<u8>>| {
        let mut r = pdfcraft_render::PageRenderer::new(bytes, Default::default());
        let img = r.render(pdfcraft_render::RenderRequest { page: 0, scale: 1.0, ..Default::default() });
        let x0 = (field_rect[0].floor().max(0.0) as u32).min(img.width);
        let x1 = (field_rect[2].ceil().max(0.0) as u32).min(img.width);
        let y0 = ((page_height - field_rect[3]).floor().max(0.0) as u32).min(img.height);
        let y1 = ((page_height - field_rect[1]).ceil().max(0.0) as u32).min(img.height);
        let mut dark = 0usize;
        for y in y0..y1 {
            for x in x0..x1 {
                let i = (y * img.width + x) as usize * 4;
                if img.rgba[i] < 128 && img.rgba[i + 1] < 128 && img.rgba[i + 2] < 128 {
                    dark += 1;
                }
            }
        }
        dark
    };
    let before_bytes = std::sync::Arc::new(std::fs::read(&out_before).unwrap());
    let dark_before = dark_pixels_in_field(before_bytes);
    let dark_after = dark_pixels_in_field(cmp_bytes);
    assert!(
        dark_after > dark_before + 10,
        "unsaved form text '998877' must be baked into Compact raster (dark pixels before={dark_before}, after={dark_after})"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
