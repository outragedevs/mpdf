//! XFA forms, which mPDF does not support: a dynamic form shows the file's placeholder page, or
//! its fallback form, and says why; a static one fills as an ordinary form and says that its XFA
//! data stays as it was.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use pdfcraft_ui_egui::PdfCraftApp;

/// A one-page PDF with a proper xref; `acroform` is the catalog's /AcroForm (or empty), `extra`
/// more catalog entries, `objects` extra objects numbered from 5.
fn pdf(acroform: &str, extra: &str, objects: &[&str]) -> Vec<u8> {
    let mut objs: Vec<String> = vec![
        format!("<< /Type /Catalog /Pages 2 0 R {acroform} {extra} >>"),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R >>".into(),
        "<< /Length 0 >>\nstream\n\nendstream".into(),
    ];
    objs.extend(objects.iter().map(ToString::to_string));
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

const XFA_PACKET: &str = "<< /Length 52 >>\nstream\n<xdp:xdp xmlns:xdp=\"http://ns.adobe.com/xdp/\"></xdp:xdp>\nendstream";

fn open(bytes: Vec<u8>) -> Harness<'static, PdfCraftApp> {
    open_in("en", bytes)
}

fn open_in(language: &'static str, bytes: Vec<u8>) -> Harness<'static, PdfCraftApp> {
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 800.0)).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", language).unwrap();
        app.open_bytes("form.pdf", None, bytes).expect("opens");
        app
    });
    h.run_steps(4);
    h
}

fn xfa(h: &Harness<'static, PdfCraftApp>) -> Option<pdfcraft_engine::XfaForm> {
    let s = h.state();
    s.session.get(s.views[0].id).unwrap().xfa_form()
}

#[test]
fn a_dynamic_xfa_form_says_it_is_not_supported_and_shows_its_placeholder() {
    let h = open(pdfcraft_testkit::xfa::dynamic_form("<form1><name>Ada</name></form1>"));
    assert_eq!(xfa(&h), Some(pdfcraft_engine::XfaForm::Placeholder));
    h.get_by_label_contains("mPDF does not support XFA forms, so what you see is the file's placeholder page");
    let s = h.state();
    let doc = s.session.get(s.views[0].id).unwrap();
    assert_eq!(doc.info.pages.len(), 1, "the template is not laid out");
    assert!(doc.form.is_empty());
    assert!(!doc.dirty, "opening changes nothing");
    // Nothing to fill in, so no highlight toggle.
    assert!(h.query_by_label("Hide field highlights").is_none());
}

#[test]
fn a_dynamic_xfa_form_says_so_in_german() {
    if crate::support::skip_without_catalogs("a_dynamic_xfa_form_says_so_in_german") {
        return;
    }
    let h = open_in("de", pdfcraft_testkit::xfa::dynamic_form(""));
    h.get_by_label_contains("mPDF unterstützt keine XFA-Formulare");
}

#[test]
fn a_dynamic_xfa_form_without_a_template_says_the_same() {
    // No fields, the form lives in the XFA packets (an array of name/stream pairs here), but
    // the packets hold no template: the placeholder page stays, with the notice.
    let h = open(pdf("/AcroForm << /Fields [] /XFA [(template) 5 0 R] >>", "/NeedsRendering true", &[XFA_PACKET]));
    assert_eq!(xfa(&h), Some(pdfcraft_engine::XfaForm::Placeholder));
    h.get_by_label_contains("dynamic XFA form");
    // Without /NeedsRendering, no fields still means nothing to fill but the placeholder.
    let h = open(pdf("/AcroForm << /Fields [] /XFA 5 0 R >>", "", &[XFA_PACKET]));
    assert_eq!(xfa(&h), Some(pdfcraft_engine::XfaForm::Placeholder));
}

#[test]
fn a_static_xfa_form_fills_as_an_ordinary_form_and_says_its_xfa_data_stays() {
    let mut h = open(pdfcraft_testkit::xfa::static_form("<form1><page1><name>Ada</name><agree>1</agree></page1></form1>"));
    assert_eq!(xfa(&h), Some(pdfcraft_engine::XfaForm::Static));
    h.get_by_label_contains("This form also holds XFA data, which mPDF does not support");
    // The highlight toggle (on by default, so it reads "Hide") is in the notice: it is a form.
    h.get_by_label("Hide field highlights");
    let name = "form1[0].page1[0].name[0]";
    {
        let s = h.state();
        let doc = s.session.get(s.views[0].id).unwrap();
        // The XFA data is not read into the fields.
        assert!(doc.form.iter().find(|f| f.name == name).unwrap().value.is_empty());
        assert!(!doc.dirty);
    }
    let id = h.state().views[0].id;
    h.state_mut()
        .session
        .apply(id, pdfcraft_engine::Edit::SetFieldValue { name: name.into(), value: pdfcraft_engine::FieldValue::Text("Grace".into()) })
        .unwrap();
    h.run_steps(2);
    let s = h.state();
    let doc = s.session.get(id).unwrap();
    assert_eq!(doc.form.iter().find(|f| f.name == name).unwrap().value, vec!["Grace".to_string()]);
    assert_eq!(doc.xfa_form(), Some(pdfcraft_engine::XfaForm::Static), "filling keeps the XFA");
    h.get_by_label_contains("This form also holds XFA data");
}

#[test]
fn ordinary_forms_and_documents_have_no_xfa_notice() {
    let field = "<< /FT /Tx /T (name) /Rect [20 20 200 40] /Type /Annot /Subtype /Widget /P 3 0 R >>";
    let h = open(pdf("/AcroForm << /Fields [5 0 R] >>", "", &[field]));
    assert_eq!(xfa(&h), None);
    assert!(h.query_by_label_contains("XFA").is_none());
    h.get_by_label_contains("interactive form fields");
    // A malformed /XFA (a number) still counts as XFA; it never crashes the open.
    let h = open(pdf("/AcroForm << /Fields [] /XFA 42 >>", "", &[]));
    assert_eq!(xfa(&h), Some(pdfcraft_engine::XfaForm::Placeholder));
}

#[test]
fn a_dynamic_xfa_form_with_a_fallback_form_says_its_fields_are_the_fallback() {
    let h = open(pdfcraft_testkit::xfa::dynamic_form_with_fallback(""));
    assert_eq!(xfa(&h), Some(pdfcraft_engine::XfaForm::Dynamic));
    h.get_by_label_contains("what you see is the file's fallback form: pages and fields only its XFA template holds are missing");
    assert!(h.query_by_label_contains("placeholder page").is_none());
    // Its fallback fields fill in, so the highlight toggle is there.
    h.get_by_label("Hide field highlights");
}

#[test]
fn a_static_xfa_form_without_fields_is_not_called_a_placeholder() {
    let h = open(pdfcraft_testkit::xfa::static_form_without_fields());
    assert_eq!(xfa(&h), Some(pdfcraft_engine::XfaForm::Static));
    h.get_by_label_contains("This form also holds XFA data, which mPDF does not support");
    assert!(h.query_by_label_contains("placeholder page").is_none());
    assert!(h.query_by_label_contains("dynamic XFA form").is_none());
    // Its pages are the form: no fields to highlight.
    assert!(h.query_by_label("Hide field highlights").is_none());
}

/// Flatten fields on a static XFA form asks first: the form's XFA data goes, and any values in
/// it that differ from the visible fields are lost. Cancel changes nothing; Flatten bakes the
/// fields in and takes the XFA out.
#[test]
fn flattening_a_static_xfa_form_asks_first_that_its_xfa_data_is_lost() {
    let mut h = open(pdfcraft_testkit::xfa::static_form("<form1><page1><name>Ada</name></page1></form1>"));
    assert!(h.state_mut().execute("form.flatten"));
    h.run_steps(2);
    assert!(matches!(h.state().dialog, Some(pdfcraft_ui_egui::Dialog::FlattenXfa { takes_xfa_out: true, .. })));
    h.get_by_label_contains("Any values in it that differ from the visible fields are lost");
    h.get_by_label("Cancel").click();
    h.run_steps(2);
    assert!(h.state().dialog.is_none());
    assert_eq!(xfa(&h), Some(pdfcraft_engine::XfaForm::Static), "nothing flattened");
    assert!(h.state_mut().execute("form.flatten"));
    h.run_steps(2);
    h.get_by_label("Flatten form fields").click();
    h.run_steps(3);
    assert_eq!(xfa(&h), None, "the XFA went with the flattened fields");
    let s = h.state();
    assert!(s.session.get(s.views[0].id).unwrap().form.is_empty());
}

/// On a dynamic form with a fallback form, Flatten fields asks first too: only the fallback
/// fields are baked in, the template's fields and the XFA data stay.
#[test]
fn flattening_a_dynamic_xfa_forms_fallback_fields_asks_first() {
    let mut h = open(pdfcraft_testkit::xfa::dynamic_form_with_fallback(""));
    assert!(h.state_mut().execute("form.flatten"));
    h.run_steps(2);
    h.get_by_label_contains("Only this dynamic XFA form's fallback fields are baked in");
    h.get_by_label("Flatten form fields").click();
    h.run_steps(3);
    // The XFA stays, and the form, its fallback baked into the page, is still dynamic: it is
    // not called a placeholder.
    assert_eq!(xfa(&h), Some(pdfcraft_engine::XfaForm::Dynamic), "the XFA stays");
    h.get_by_label_contains("what you see is the file's fallback form");
}

/// Applying redactions to an XFA form takes its XFA out (its data mirrors the redacted values),
/// and the summary after Apply says so: the form's XFA data went too.
#[test]
fn applying_redactions_to_an_xfa_form_says_its_xfa_data_went() {
    let mut h = open(pdfcraft_testkit::xfa::static_form("<form1><page1><name>Ada</name></page1></form1>"));
    let shape = pdfcraft_engine::Shape::Redact {
        quads: vec![pdfcraft_engine::rect_quad([72.0, 650.0, 300.0, 725.0])],
        overlay: String::new(),
        look: Default::default(),
    };
    let mark = pdfcraft_engine::Edit::AddAnnotation(pdfcraft_engine::NewAnnotation {
        page: 0,
        style: pdfcraft_engine::Style::default_for(&shape),
        shape,
        contents: String::new(),
        author: "Ada".into(),
    });
    assert!(h.state_mut().apply_edit(mark));
    h.state_mut().dialog = Some(pdfcraft_ui_egui::Dialog::RedactApply);
    h.run_steps(2);
    h.get_by_label("Apply").click();
    h.run_steps(4);
    assert_eq!(xfa(&h), None, "the XFA went with the redaction");
    h.get_by_label_contains("The form's XFA data was removed too");
}

/// The Flatten fields question is bound to the document it was asked of, as it was then: when
/// the document changed before Flatten is clicked (or another tab is active, or it was closed),
/// nothing is flattened and a short notice says so.
#[test]
fn a_stale_flatten_confirmation_flattens_nothing() {
    let mut h = open(pdfcraft_testkit::xfa::static_form("<form1><page1><name>Ada</name></page1></form1>"));
    assert!(h.state_mut().execute("form.flatten"));
    h.run_steps(2);
    assert!(matches!(h.state().dialog, Some(pdfcraft_ui_egui::Dialog::FlattenXfa { takes_xfa_out: true, .. })));
    let id = h.state().views[0].id;
    // The document changes while the question is open.
    let name = "form1[0].page1[0].name[0]";
    h.state_mut()
        .session
        .apply(id, pdfcraft_engine::Edit::SetFieldValue { name: name.into(), value: pdfcraft_engine::FieldValue::Text("Grace".into()) })
        .unwrap();
    h.get_by_label("Flatten form fields").click();
    h.run_steps(3);
    assert_eq!(xfa(&h), Some(pdfcraft_engine::XfaForm::Static), "nothing flattened");
    assert!(!h.state().session.get(id).unwrap().form.is_empty());
    h.get_by_label_contains("nothing was flattened");
    // Asked again, on the document as it is now, it flattens.
    assert!(h.state_mut().execute("form.flatten"));
    h.run_steps(2);
    h.get_by_label("Flatten form fields").click();
    h.run_steps(3);
    assert_eq!(xfa(&h), None);
}

/// When flattening keeps the XFA after the question said it would go (a field with a value but
/// no appearance stays a field), the desktop says what it actually did.
#[test]
fn flattening_that_keeps_the_xfa_says_so_after_the_question() {
    let bytes = String::from_utf8_lossy(&pdfcraft_testkit::xfa::static_form("<form1/>"))
        .replacen("/MK << /BC [0 0 0] >>", "/V (Ada)             ", 1)
        .replacen("/BBox [0 0 228 20]", "/BBox [0 0 0 0]   ", 1)
        .into_bytes();
    let mut h = open(bytes);
    assert!(h.state_mut().execute("form.flatten"));
    h.run_steps(2);
    assert!(matches!(h.state().dialog, Some(pdfcraft_ui_egui::Dialog::FlattenXfa { takes_xfa_out: true, .. })));
    h.get_by_label("Flatten form fields").click();
    h.run_steps(3);
    assert_eq!(xfa(&h), Some(pdfcraft_engine::XfaForm::Static), "the field without an appearance stays, and so does the XFA");
    h.get_by_label_contains("The XFA was kept: 1 of the form's own field widget(s) were drawn into the pages; 1 field widget(s) could not be drawn");
}

/// What the engine says of the XFA is worded in the interface's language: the toast after a
/// flatten that kept it, and the notes Document Properties lists. What the document itself
/// recorded (an earlier layout's warnings) stays as the file has it.
#[test]
fn the_xfa_notes_are_said_in_german() {
    if crate::support::skip_without_catalogs("the_xfa_notes_are_said_in_german") {
        return;
    }
    let bytes = String::from_utf8_lossy(&pdfcraft_testkit::xfa::laid_out_form("", &["rows past 500 in the table"]))
        .replacen("/MK << /BC [0 0 0] >>", "/V (Ada)             ", 1)
        .replacen("/BBox [0 0 228 20]", "/BBox [0 0 0 0]   ", 1)
        .into_bytes();
    let mut h = open_in("de", bytes);
    assert!(h.state_mut().apply_edit(pdfcraft_engine::Edit::Flatten { comments: false, fields: true }));
    h.run_steps(3);
    h.get_by_label_contains(
        "XFA blieb erhalten: 1 eigene Feldelement(e) des Formulars wurden in die Seiten übernommen; 1 Feldelement(e) konnten nicht übernommen werden",
    );
    h.state_mut().dialog = Some(pdfcraft_ui_egui::Dialog::Properties(pdfcraft_ui_egui::PropsTab::Advanced));
    h.run_steps(3);
    assert!(h.query_all_by_label_contains("Hinweise zum XFA-Formular").count() >= 1);
    h.get_by_label_contains("hat ausgelassen: rows past 500 in the table");
    assert!(h.query_all_by_label_contains("XFA blieb erhalten").count() >= 1);
    assert!(h.query_all_by_label_contains("The XFA was kept").next().is_none(), "no English note is shown");
}

/// What an earlier layout of the form left out shows in the notice bar (the first few) and, with
/// the support notice, in Document Properties.
#[test]
fn an_earlier_layouts_warnings_show_in_the_bar_and_document_properties() {
    let mut h = open(pdfcraft_testkit::xfa::laid_out_form("", &["an image in the logo field", "rows past 500 in the table"]));
    h.get_by_label_contains("An earlier layout of this form left out: an image in the logo field; rows past 500 in the table");
    h.state_mut().dialog = Some(pdfcraft_ui_egui::Dialog::Properties(pdfcraft_ui_egui::PropsTab::Advanced));
    h.run_steps(3);
    assert!(h.query_all_by_label_contains("XFA form notes").count() >= 1);
    h.get_by_label_contains("left out: rows past 500 in the table");
    // The notice, in the bar and in the list.
    assert!(h.query_all_by_label_contains("This form also holds XFA data, which mPDF does not support. Its fields work").count() >= 2);
}
