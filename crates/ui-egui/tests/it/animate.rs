//! LaTeX `animate` PDFs (#169): every field is a push button holding a frame and a Screen
//! annotation drives the player. Nothing there can be filled in, so the form-fields bar stays
//! away, and the Screen annotation is not a comment.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use pdfcraft_ui_egui::PdfCraftApp;

/// A one-page PDF whose page has `/Annots [6 0 R …]` for each of `annots` (objects from 6 on)
/// and whose AcroForm lists the widgets among them.
fn pdf(annots: &[&str]) -> Vec<u8> {
    let refs: Vec<String> = (0..annots.len()).map(|i| format!("{} 0 R", i + 6)).collect();
    let fields: Vec<String> = annots.iter().enumerate().filter(|(_, a)| a.contains("/Widget")).map(|(i, _)| format!("{} 0 R", i + 6)).collect();
    let mut objs: Vec<String> = vec![
        format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{}] >> >>", fields.join(" ")),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R /Annots [{}] >>", refs.join(" ")),
        "<< /Length 0 >>\nstream\n\nendstream".into(),
        "<< /Type /XObject /Subtype /Form /BBox [0 0 200 100] /Length 0 >>\nstream\n\nendstream".into(),
    ];
    objs.extend(annots.iter().map(ToString::to_string));
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in offsets {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

fn open(bytes: Vec<u8>) -> Harness<'static, PdfCraftApp> {
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 800.0)).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.open_bytes("animate.pdf", None, bytes).expect("opens");
        app
    });
    h.run_steps(4);
    h
}

/// A frame of the player: a read-only push button (`/Ff 65537`), hidden unless `shown`.
fn frame(name: &str, shown: bool) -> String {
    let hidden = if shown { 4 } else { 6 };
    format!("<< /Type /Annot /Subtype /Widget /FT /Btn /Ff 65537 /T ({name}) /F {hidden} /Rect [50 50 250 150] /P 3 0 R /AP << /N 5 0 R >> >>")
}

const SCREEN: &str = "<< /Type /Annot /Subtype /Screen /Rect [50 50 250 150] /P 3 0 R \
     /AA << /PO << /S /JavaScript /JS (app.setInterval\\('a0_gotoNext\\(\\)', 500\\);) >> >> >>";

#[test]
fn push_buttons_alone_show_no_form_bar_and_a_screen_annotation_is_not_a_comment() {
    let (a, b, c) = (frame("0.0", true), frame("0.1", false), frame("0.2", false));
    let h = open(pdf(&[&a, &b, &c, SCREEN]));
    {
        let s = h.state();
        let doc = s.session.get(s.views[0].id).unwrap();
        assert_eq!(doc.info.fields.len(), 3, "the frames are still fields");
        assert!(doc.info.fields.iter().all(|f| f.kind == pdfcraft_render::FieldKind::PushButton));
        assert!(doc.info.annotations.is_empty(), "no comments: {:?}", doc.info.annotations);
    }
    assert!(h.query_by_label_contains("interactive form fields").is_none(), "nothing to fill in, so no form bar");
    assert!(h.query_by_label("Highlight fields").is_none());
    assert!(h.query_by_label("Hide field highlights").is_none());
}

#[test]
fn a_fillable_field_beside_push_buttons_still_shows_the_form_bar() {
    let button = frame("0.0", true);
    let text = "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /Rect [20 160 200 180] /P 3 0 R >>";
    let h = open(pdf(&[&button, text, SCREEN]));
    h.get_by_label_contains("This document contains 2 interactive form fields.");
    h.get_by_label("Hide field highlights");
}

/// A page action hides one fillable field and shows another the file keeps hidden. Tab stops at
/// the fields on screen, as the pointer does: not at the one the script hid, where typing would
/// edit a field nobody sees, and at the one it showed.
#[test]
fn tab_stops_at_the_fields_a_page_action_shows() {
    let text =
        |name: &str, rect: &str, flags: u32| format!("<< /Type /Annot /Subtype /Widget /FT /Tx /T ({name}) /F {flags} /Rect [{rect}] /P 3 0 R >>");
    let (first, gone) = (text("first", "20 160 200 180", 4), text("gone", "20 130 200 150", 4));
    let (back, last) = (text("back", "20 100 200 120", 6), text("last", "20 70 200 90", 4));
    let screen = "<< /Type /Annot /Subtype /Screen /Rect [220 20 280 60] /P 3 0 R /AA << /PO << /S /JavaScript \
                  /JS (getField\\('gone'\\).display = display.hidden; getField\\('back'\\).display = display.visible;) >> >> >>";
    let bytes = pdf(&[&first, &gone, &back, &last, screen]);
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 800.0)).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.session.set_automatic_scripts(true);
        app.open_bytes("shown.pdf", None, bytes).expect("opens");
        app
    });
    let shown = |app: &PdfCraftApp, name: &str| {
        let doc = app.session.get(app.views[0].id).unwrap();
        doc.shown_by_scripts(doc.form.iter().find(|f| f.name == name).unwrap())
    };
    crate::support::wait_until(&mut h, "the page's open action", |app| shown(app, "gone") == Some(false) && shown(app, "back") == Some(true));
    {
        let app = h.state();
        let doc = app.session.get(app.views[0].id).unwrap();
        let stops = |order: Vec<(usize, usize)>| order.into_iter().map(|(fi, _)| doc.form[fi].name.clone()).collect::<Vec<_>>();
        assert_eq!(stops(pdfcraft_ui_egui::forms_ui::tab_order_shown(doc, &doc.info)), ["first", "back", "last"], "the fields on screen");
        assert_eq!(
            stops(pdfcraft_ui_egui::forms_ui::tab_order(&doc.form, &doc.info)),
            ["first", "gone", "last"],
            "the file's own flags, for Prepare"
        );
    }
    let at = {
        let app = h.state();
        let doc = app.session.get(app.views[0].id).unwrap();
        let f = doc.form.iter().find(|f| f.name == "first").unwrap();
        pdfcraft_ui_egui::forms_ui::field_screen_rect(&app.views[0], &doc.info, f, 0).expect("on screen").center()
    };
    h.hover_at(at);
    h.run_steps(1);
    h.drag_at(at);
    h.run_steps(1);
    h.drop_at(at);
    h.run_steps(3);
    let focused = |h: &Harness<'static, PdfCraftApp>| h.state().views[0].forms.focus.as_ref().map(|f| f.name.clone());
    assert_eq!(focused(&h).as_deref(), Some("first"));
    h.key_press(egui::Key::Tab);
    h.run_steps(3);
    assert_eq!(focused(&h).as_deref(), Some("back"), "past the field the script hid, to the one it showed");
    h.key_press(egui::Key::Tab);
    h.run_steps(3);
    assert_eq!(focused(&h).as_deref(), Some("last"));
}
