//! A document's XFA form (`/AcroForm /XFA`), which mPDF does not support: it neither lays the
//! form out nor runs its scripts, and keeps its packets as they are. What is left here is telling
//! the user so, and taking the XFA out where an edit has to (flattening the fields, making the
//! form static).

use crate::edit::EditCtx;
use crate::{Document, EditError};

/// What a document's XFA form gives in mPDF: the one classification the notices, Document
/// Properties, the tools and the command line all go by. Whether the XFA can be taken out
/// (flattening, making the form static) is a question of its own ([`XfaShape::strippable`]).
///
/// [`XfaShape::strippable`]: pdfcraft_forms::xfa::XfaShape::strippable
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XfaForm {
    /// The file's pages are the form (a static form, or one an earlier PdfCraft laid out), and
    /// its AcroForm fields, if it has any, work as an ordinary form. The XFA data is kept as it is.
    Static,
    /// A dynamic form that also carries a fallback AcroForm: its fields work, but the form its
    /// XFA template lays out (pages, fields) may hold more.
    Dynamic,
    /// A dynamic form with nothing but its template: what shows is the file's placeholder page.
    Placeholder,
}

impl XfaForm {
    /// The name the tools and the command line give it.
    pub fn name(self) -> &'static str {
        match self {
            XfaForm::Static => "static",
            XfaForm::Dynamic => "dynamic",
            XfaForm::Placeholder => "placeholder",
        }
    }
}

/// What a document whose form is a dynamic XFA form with a fallback AcroForm is told
/// ([`XfaForm::Dynamic`]).
pub const XFA_DYNAMIC_NOTICE: &str = "This is a dynamic XFA form, and mPDF does not support XFA forms: the fields here are the file's fallback form, not the form its XFA template lays out, so pages and fields only the template holds are missing. Saving keeps the form's XFA data unchanged.";

/// What a document whose form is only a dynamic XFA template is told ([`XfaForm::Placeholder`]).
pub const XFA_PLACEHOLDER_NOTICE: &str = "This is a dynamic XFA form, and mPDF does not support XFA forms: its pages and fields are in its XFA template, which mPDF does not read, so what you see is the file's placeholder page. Saving keeps the form's XFA data unchanged.";

/// What a document whose form also holds XFA data is told ([`XfaForm::Static`]).
pub const XFA_STATIC_NOTICE: &str = "This form also holds XFA data, which mPDF does not support: its fields work as an ordinary form, and saving keeps the XFA data unchanged, so a viewer that reads XFA may show the values that data holds rather than what you fill in here.";

/// Most decoded bytes of an XFA config packet read.
const MAX_CONFIG_BYTES: usize = 16 << 20;

/// Whether `cos`'s XFA config packet says the form is static (`dynamicRender` forbidden).
fn config_says_static(cos: &pdfcraft_cos::Document) -> bool {
    use pdfcraft_cos::Object;
    let Some(root) = cos.root() else { return false };
    let catalog = cos.get(root);
    let Some(acro) = catalog.as_dict().and_then(|c| c.get(b"AcroForm")).map(|a| cos.resolve(a)) else { return false };
    let Some(xfa) = acro.as_dict().and_then(|a| a.get(b"XFA")).cloned() else { return false };
    let packet = match &*cos.resolve(&xfa) {
        Object::Array(items) => {
            items.chunks(2).find(|p| p.first().and_then(Object::as_string).is_some_and(|n| n.to_text() == "config")).and_then(|p| p.get(1)).cloned()
        }
        Object::Stream(_) => Some(xfa),
        _ => None,
    };
    let bytes = packet.and_then(|p| match &*cos.resolve(&p) {
        Object::Stream(s) => s.decoded_within(MAX_CONFIG_BYTES).ok(),
        _ => None,
    });
    bytes.is_some_and(|b| pdfcraft_render::xfa_config_says_static(&b))
}

/// What `cos`'s XFA form gives, if it has one: the same reading as the page inspector's
/// ([`pdfcraft_render::Xfa`]), with a dynamic form told apart by whether it has fallback fields.
pub(crate) fn xfa_form_of(cos: &pdfcraft_cos::Document) -> Option<XfaForm> {
    let shape = pdfcraft_forms::xfa::xfa_shape(cos)?;
    Some(if shape.laid_out || (!shape.needs_rendering && (shape.has_fields || config_says_static(cos))) {
        XfaForm::Static
    } else if shape.has_fields {
        XfaForm::Dynamic
    } else {
        XfaForm::Placeholder
    })
}

/// The notice for an XFA form of kind `form`.
pub(crate) fn xfa_notice(form: XfaForm) -> &'static str {
    match form {
        XfaForm::Static => XFA_STATIC_NOTICE,
        XfaForm::Dynamic => XFA_DYNAMIC_NOTICE,
        XfaForm::Placeholder => XFA_PLACEHOLDER_NOTICE,
    }
}

/// What a document with an XFA form of kind `form` is told: the notice; for a static form, the
/// fields that show something other than the XFA data (flattening or making the form static
/// keeps only what they show); and what an earlier PdfCraft layout recorded it left out. Only the
/// datasets packet and the layout's mark are read: no template, no script.
pub(crate) fn xfa_notes(cos: &pdfcraft_cos::Document, form: XfaForm) -> Vec<String> {
    let mut out = vec![xfa_notice(form).to_string()];
    out.extend(differing_note(cos, form));
    out.extend(pdfcraft_forms::xfa::stored_layout_warnings(cos).into_iter().map(|w| format!("{XFA_LAYOUT_PREFIX}{w}")));
    out.truncate(MAX_XFA_WARNINGS);
    out
}

/// For a static form, the note that some fields show something other than the XFA data holds
/// for them, which flattening or making the form static would lose for good.
fn differing_note(cos: &pdfcraft_cos::Document, form: XfaForm) -> Option<String> {
    if form != XfaForm::Static {
        return None;
    }
    let differing = pdfcraft_forms::xfa::differing_values(cos);
    (!differing.is_empty()).then(|| {
        format!(
            "{XFA_DIFFERING_PREFIX}{} field(s) ({}): flattening the fields or making the form static keeps only what the fields show, and the XFA data's values are lost",
            differing.len(),
            pdfcraft_forms::xfa::listed_names(&differing)
        )
    })
}

/// How the note of [`differing_note`] starts.
const XFA_DIFFERING_PREFIX: &str = "Values differ from the form's XFA data in ";

/// How a warning an earlier layout recorded starts.
const XFA_LAYOUT_PREFIX: &str = "An earlier layout of this XFA form left out: ";

/// What an opening document is told about its XFA form, if it has one.
pub(crate) fn opening_xfa_notes(doc: &Document) -> Vec<String> {
    match doc.editor.as_ref() {
        Some(e) => xfa_form_of(&e.cos).map(|form| xfa_notes(&e.cos, form)).unwrap_or_default(),
        None => doc.xfa_form().map(|form| vec![xfa_notice(form).to_string()]).unwrap_or_default(),
    }
}

/// Most XFA warnings kept per document.
const MAX_XFA_WARNINGS: usize = 50;

/// Add `new` to `list` (no repeats, at most [`MAX_XFA_WARNINGS`]).
pub(crate) fn note_warnings(list: &mut Vec<String>, new: &[String]) {
    for w in new {
        if !list.contains(w) && list.len() < MAX_XFA_WARNINGS {
            list.push(w.clone());
        }
    }
}

/// Take the XFA out of `doc` and note what went with it: the packets, the data no field shows,
/// the values the fields showed otherwise (`differing`, when the caller found them before an
/// edit that removed the fields; else found now), buttons an earlier layout made that did
/// nothing but run scripts.
pub(crate) fn strip_xfa(doc: &mut pdfcraft_cos::Document, cx: &mut EditCtx, differing: Option<Vec<String>>) -> Result<(), EditError> {
    let mut r = pdfcraft_forms::xfa::strip(doc).map_err(|e| EditError::Write(e.to_string()))?;
    if let Some(differing) = differing {
        r.differing_fields = differing;
    }
    cx.xfa_removed.extend(r.notes());
    Ok(())
}

/// Keep the document's XFA notes in step with its file after an edit: an edit may have taken the
/// XFA out (flattened, or made static) or changed what kind of form it is, or an undo put it back.
pub(crate) fn sync_xfa_state(doc: &mut Document) {
    let Some(cos) = doc.editor.as_ref().map(|e| &e.cos) else { return };
    match xfa_form_of(cos) {
        // Back after an undo, or another kind now: the notes apply afresh, what a strip said
        // doesn't. While the kind stays, the notes do (an edit's own note is added after).
        Some(form) => {
            if doc.xfa_warnings.first().map(String::as_str) != Some(xfa_notice(form)) {
                doc.xfa_warnings = xfa_notes(cos, form);
            } else if form == XfaForm::Static {
                // Filling a field can make it differ from the XFA data, or agree with it again.
                doc.xfa_warnings.retain(|w| !w.starts_with(XFA_DIFFERING_PREFIX));
                if let Some(note) = differing_note(cos, form) {
                    doc.xfa_warnings.insert(1.min(doc.xfa_warnings.len()), note);
                }
            }
        }
        // Only what the strip said stays.
        None => doc.xfa_warnings.retain(|w| w.starts_with(XFA_REMOVED_PREFIX)),
    }
}

/// Whether `w` is one of the notes this module gives (a notice, what a strip said, a note on the
/// XFA data or an earlier layout), so a stale one can be told from other warnings.
pub(crate) fn is_xfa_note(w: &str) -> bool {
    [XFA_STATIC_NOTICE, XFA_DYNAMIC_NOTICE, XFA_PLACEHOLDER_NOTICE].contains(&w)
        || [XFA_REMOVED_PREFIX, XFA_DIFFERING_PREFIX, XFA_LAYOUT_PREFIX].iter().any(|p| w.starts_with(p))
}

/// How the warnings of a strip start, so they can be told from the notice.
pub(crate) const XFA_REMOVED_PREFIX: &str = "XFA removed: ";

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::{DocId, Edit, FieldValue, Session, XFA_DYNAMIC_NOTICE, XFA_PLACEHOLDER_NOTICE, XFA_STATIC_NOTICE, XfaForm};

    /// The packets the latest revision of `bytes` lists in its `/XFA` entry, by name, each with
    /// its decoded bytes; empty without XFA.
    fn packets(bytes: &Arc<Vec<u8>>) -> Vec<(String, Vec<u8>)> {
        let cos = pdfcraft_cos::Document::open(bytes.clone()).unwrap();
        let catalog = cos.get(cos.root().unwrap());
        let Some(acro) = catalog.as_dict().unwrap().get(b"AcroForm").map(|a| cos.resolve(a)) else { return Vec::new() };
        let Some(xfa) = acro.as_dict().unwrap().get(b"XFA").map(|x| cos.resolve(x)) else { return Vec::new() };
        let decoded = |o: &pdfcraft_cos::Object| match &*cos.resolve(o) {
            pdfcraft_cos::Object::Stream(s) => s.decoded_within(1 << 24).unwrap(),
            other => panic!("not a stream: {other:?}"),
        };
        match &*xfa {
            pdfcraft_cos::Object::Array(items) => items.chunks(2).map(|pair| (pair[0].as_string().unwrap().to_text(), decoded(&pair[1]))).collect(),
            _ => vec![("xdp".into(), decoded(acro.as_dict().unwrap().get(b"XFA").unwrap()))],
        }
    }

    fn value(s: &Session, id: DocId, name: &str) -> Vec<String> {
        s.get(id).unwrap().form.iter().find(|f| f.name == name).map(|f| f.value.clone()).unwrap_or_default()
    }

    const NAME: &str = "form1[0].page1[0].name[0]";

    /// A dynamic XFA form opens as the file is: its placeholder page, no fields, and the notice
    /// that mPDF does not support it, in Document Properties and for the tools. Nothing runs and
    /// nothing changes.
    #[test]
    fn a_dynamic_xfa_form_opens_with_its_placeholder_page_and_the_notice() {
        let bytes = Arc::new(pdfcraft_testkit::xfa::dynamic_form("<form1><name>Ada</name></form1>"));
        let mut s = Session::new();
        let id = s.open("dynamic.pdf", None, bytes.clone(), None).unwrap();
        let d = s.get(id).unwrap();
        assert_eq!(d.xfa_form(), Some(XfaForm::Placeholder));
        assert_eq!(d.info.pages.len(), 1);
        assert!(d.form.is_empty());
        assert!(!d.dirty);
        assert!(d.info.warnings.iter().any(|w| w == XFA_PLACEHOLDER_NOTICE), "{:?}", d.info.warnings);
        assert!(d.xfa_warnings.iter().any(|w| w == XFA_PLACEHOLDER_NOTICE), "{:?}", d.xfa_warnings);
        assert!(s.take_js_output(id).is_empty(), "no script ran");
        assert_eq!(s.save_bytes(id).unwrap(), bytes, "nothing to write");
    }

    /// A dynamic form has nothing to keep without its XFA: making it static is refused, and
    /// flattening its fields keeps the XFA and says so. Saving keeps its packets as they were.
    #[test]
    fn a_dynamic_xfa_form_keeps_its_xfa_through_flattening_and_saving() {
        let bytes = Arc::new(pdfcraft_testkit::xfa::dynamic_form("<form1><name>Ada</name></form1>"));
        let mut s = Session::new().with_clock(|| 1_700_000_000);
        let id = s.open("dynamic.pdf", None, bytes.clone(), None).unwrap();
        assert!(s.apply(id, Edit::XfaToStatic).is_err(), "only the placeholder page would stay");
        s.apply(id, Edit::Flatten { comments: false, fields: true }).unwrap();
        let d = s.get(id).unwrap();
        assert_eq!(d.xfa_form(), Some(XfaForm::Placeholder));
        assert!(d.info.warnings.iter().any(|w| w.contains("The XFA was kept")), "{:?}", d.info.warnings);
        assert!(d.info.warnings.iter().any(|w| w == XFA_PLACEHOLDER_NOTICE), "the notice stays: {:?}", d.info.warnings);
        for saved in [s.save_bytes(id).unwrap(), s.save_full_bytes(id).unwrap()] {
            assert_eq!(packets(&saved), packets(&bytes));
        }
    }

    /// A static XFA form fills as an ordinary form: its XFA data is not read into the fields, nor
    /// written from them, and saving, incrementally or in full, keeps every packet byte for byte.
    #[test]
    fn a_static_xfa_form_fills_as_an_ordinary_form_and_saving_keeps_its_xfa_data() {
        let bytes = Arc::new(pdfcraft_testkit::xfa::static_form("<form1><page1><name>Ada</name><agree>1</agree></page1></form1>"));
        let original = packets(&bytes);
        assert_eq!(original.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["template", "datasets"]);
        let mut s = Session::new().with_clock(|| 1_700_000_000);
        let id = s.open("static.pdf", None, bytes, None).unwrap();
        assert_eq!(s.get(id).unwrap().xfa_form(), Some(XfaForm::Static));
        assert!(s.get(id).unwrap().info.warnings.iter().any(|w| w == XFA_STATIC_NOTICE));
        assert!(value(&s, id, NAME).is_empty(), "the XFA data is not read into the field");
        s.apply(id, Edit::SetFieldValue { name: NAME.into(), value: FieldValue::Text("Grace".into()) }).unwrap();
        assert_eq!(value(&s, id, NAME), ["Grace"]);
        assert!(s.get(id).unwrap().info.warnings.iter().any(|w| w == XFA_STATIC_NOTICE), "the notice stays after an edit");
        for saved in [s.save_bytes(id).unwrap(), s.save_full_bytes(id).unwrap()] {
            assert_eq!(packets(&saved), original, "the XFA packets are kept as they were");
            let mut again = Session::new();
            let reopened = again.open("saved.pdf", None, saved, None).unwrap();
            assert_eq!(value(&again, reopened, NAME), ["Grace"]);
            assert_eq!(again.get(reopened).unwrap().xfa_form(), Some(XfaForm::Static));
        }
    }

    /// Making a static form static for every viewer takes its XFA out and says what went; the
    /// notice goes with it. Undo brings the XFA and the notice back.
    #[test]
    fn an_xfa_form_made_static_loses_its_packets_and_keeps_its_fields() {
        let bytes = Arc::new(pdfcraft_testkit::xfa::static_form("<form1><page1><name>Ada</name></page1></form1>"));
        let mut s = Session::new().with_clock(|| 1_700_000_000);
        let id = s.open("static.pdf", None, bytes, None).unwrap();
        s.apply(id, Edit::SetFieldValue { name: NAME.into(), value: FieldValue::Text("Grace".into()) }).unwrap();
        let fields = s.get(id).unwrap().form.len();
        s.apply(id, Edit::XfaToStatic).unwrap();
        let d = s.get(id).unwrap();
        assert_eq!(d.xfa_form(), None);
        assert_eq!(d.info.xfa, None);
        assert_eq!(d.form.len(), fields, "the fields stay");
        assert_eq!(d.can_undo(), Some("Convert to a static form"));
        let w = &d.info.warnings;
        assert!(w.iter().any(|n| n.starts_with("XFA removed: The XFA was taken out") && n.contains("template, datasets")), "{w:?}");
        assert!(!w.iter().any(|n| n == XFA_STATIC_NOTICE), "{w:?}");
        assert_eq!(value(&s, id, NAME), ["Grace"]);
        let saved = s.save_bytes(id).unwrap();
        assert!(packets(&saved).is_empty());
        assert!(s.apply(id, Edit::XfaToStatic).is_err(), "not an XFA form any more");
        s.undo(id).unwrap();
        let d = s.get(id).unwrap();
        assert_eq!(d.xfa_form(), Some(XfaForm::Static));
        assert!(d.info.warnings.iter().any(|n| n == XFA_STATIC_NOTICE), "{:?}", d.info.warnings);
        assert!(!d.info.warnings.iter().any(|n| n.starts_with("XFA removed")), "{:?}", d.info.warnings);
    }

    /// Flattening a static form's fields bakes them into the page and takes the XFA out, or a
    /// viewer reading XFA would draw the form over the baked page.
    #[test]
    fn flattening_a_static_xfa_form_takes_the_xfa_out() {
        let bytes = Arc::new(pdfcraft_testkit::xfa::static_form(""));
        let mut s = Session::new().with_clock(|| 1_700_000_000);
        let id = s.open("static.pdf", None, bytes, None).unwrap();
        s.apply(id, Edit::SetFieldValue { name: NAME.into(), value: FieldValue::Text("Grace".into()) }).unwrap();
        s.apply(id, Edit::Flatten { comments: false, fields: true }).unwrap();
        let d = s.get(id).unwrap();
        assert!(d.form.is_empty());
        assert_eq!(d.xfa_form(), None);
        assert!(packets(&s.save_bytes(id).unwrap()).is_empty());
        // Flattening comments alone leaves the XFA as it is.
        let other = s.open("other.pdf", None, Arc::new(pdfcraft_testkit::xfa::static_form("")), None).unwrap();
        s.apply(other, Edit::Flatten { comments: true, fields: false }).unwrap();
        assert_eq!(s.get(other).unwrap().xfa_form(), Some(XfaForm::Static));
    }

    /// A form an earlier PdfCraft laid out from its XFA template keeps the PDF container's
    /// document scripts out of its script realm (they were for viewers without XFA), as it did.
    #[test]
    fn a_form_laid_out_earlier_keeps_its_container_scripts_out_of_the_realm() {
        let bytes = Arc::new(pdfcraft_testkit::xfa::static_form(""));
        let mut cos = pdfcraft_cos::Document::open(bytes).unwrap();
        pdfcraft_forms::set_document_script(&mut cos, "fallback", Some("app.alert('needs a newer viewer');")).unwrap();
        assert_eq!(crate::js::JsRunner::new(&cos, "form.pdf", false).doc_scripts.len(), 1);
        let root = cos.root().unwrap();
        let catalog = cos.get(root).as_dict().cloned().unwrap();
        let acro_ref = catalog.get(b"AcroForm").unwrap().clone();
        let mut acro = cos.resolve(&acro_ref).as_dict().cloned().unwrap();
        acro.set(pdfcraft_forms::xfa::LAYOUT_KEY.to_vec(), pdfcraft_cos::Object::Dict(pdfcraft_cos::Dict::new()));
        let mut catalog = catalog;
        catalog.set(b"AcroForm".to_vec(), pdfcraft_cos::Object::Dict(acro));
        cos.set(root, pdfcraft_cos::Object::Dict(catalog));
        assert!(crate::js::JsRunner::new(&cos, "form.pdf", false).doc_scripts.is_empty());
    }

    /// A static form without AcroForm fields, its pages alone being the form (Designer's
    /// `dynamicRender` forbidden), is a static form everywhere: the kind, the notice, and no word
    /// of a placeholder page. Making it static is refused for what it is: no fields to keep.
    #[test]
    fn a_static_form_without_fields_is_static_and_not_a_placeholder() {
        let bytes = Arc::new(pdfcraft_testkit::xfa::static_form_without_fields());
        let mut s = Session::new();
        let id = s.open("designer.pdf", None, bytes.clone(), None).unwrap();
        let d = s.get(id).unwrap();
        assert_eq!(d.xfa_form(), Some(XfaForm::Static));
        assert_eq!(d.info.xfa, Some(pdfcraft_render::Xfa::Static), "the page inspector reads it the same way");
        assert!(d.info.warnings.iter().any(|w| w == XFA_STATIC_NOTICE), "{:?}", d.info.warnings);
        assert!(!d.info.warnings.iter().any(|w| w == XFA_PLACEHOLDER_NOTICE || w == XFA_DYNAMIC_NOTICE), "{:?}", d.info.warnings);
        let e = s.apply(id, Edit::XfaToStatic).unwrap_err().to_string();
        assert!(e.contains("no AcroForm fields"), "{e}");
        assert_eq!(s.save_bytes(id).unwrap(), bytes);
    }

    /// A dynamic form with a fallback AcroForm says its fields are that fallback. Flattening bakes
    /// the fallback fields in and says how many, and that the template's fields were not; the XFA
    /// packets stay, and the form is now only its template.
    #[test]
    fn flattening_a_dynamic_forms_fallback_fields_says_what_was_baked_and_keeps_the_xfa() {
        let bytes = Arc::new(pdfcraft_testkit::xfa::dynamic_form_with_fallback("<form1><name>Ada</name></form1>"));
        let mut s = Session::new().with_clock(|| 1_700_000_000);
        let id = s.open("dynamic.pdf", None, bytes.clone(), None).unwrap();
        let d = s.get(id).unwrap();
        assert_eq!(d.xfa_form(), Some(XfaForm::Dynamic));
        assert_eq!(d.form.len(), 1);
        assert!(d.info.warnings.iter().any(|w| w == XFA_DYNAMIC_NOTICE), "{:?}", d.info.warnings);
        assert!(s.apply(id, Edit::XfaToStatic).unwrap_err().to_string().contains("fallback AcroForm"));
        s.apply(id, Edit::Flatten { comments: false, fields: true }).unwrap();
        let d = s.get(id).unwrap();
        assert!(d.form.is_empty(), "the fallback field was baked in");
        let w = &d.info.warnings;
        assert!(w.iter().any(|n| n.contains("1 field(s) of this dynamic form's fallback AcroForm were baked into the pages")), "{w:?}");
        assert!(!w.iter().any(|n| n.contains("none were baked in")), "{w:?}");
        assert_eq!(d.xfa_form(), Some(XfaForm::Placeholder));
        assert!(w.iter().any(|n| n == XFA_PLACEHOLDER_NOTICE) && !w.iter().any(|n| n == XFA_DYNAMIC_NOTICE), "the notice follows the form: {w:?}");
        for saved in [s.save_bytes(id).unwrap(), s.save_full_bytes(id).unwrap()] {
            assert_eq!(packets(&saved), packets(&bytes));
        }
    }

    /// A static form whose field shows something other than its XFA data says so on opening,
    /// before anything takes the XFA out, and keeps saying it while the values differ. Making the
    /// form static then says which field's XFA value went; flattening does too.
    #[test]
    fn values_that_differ_from_the_xfa_data_are_warned_about_before_and_after_a_strip() {
        let bytes = Arc::new(pdfcraft_testkit::xfa::static_form("<form1><page1><name>Ada</name></page1></form1>"));
        let differs = |s: &Session, id: DocId| {
            s.get(id)
                .unwrap()
                .info
                .warnings
                .iter()
                .filter(|w| w.starts_with("Values differ from the form's XFA data in 1 field(s)") && w.contains(NAME))
                .count()
        };
        let mut s = Session::new().with_clock(|| 1_700_000_000);
        let id = s.open("static.pdf", None, bytes.clone(), None).unwrap();
        assert_eq!(differs(&s, id), 1, "{:?}", s.get(id).unwrap().info.warnings);
        assert!(s.get(id).unwrap().xfa_warnings.iter().any(|w| w.contains("keeps only what the fields show")));
        s.apply(id, Edit::SetFieldValue { name: NAME.into(), value: FieldValue::Text("Ada".into()) }).unwrap();
        assert_eq!(differs(&s, id), 0, "the field agrees with the data now: {:?}", s.get(id).unwrap().info.warnings);
        s.apply(id, Edit::SetFieldValue { name: NAME.into(), value: FieldValue::Text("Grace".into()) }).unwrap();
        assert_eq!(differs(&s, id), 1, "{:?}", s.get(id).unwrap().info.warnings);
        s.apply(id, Edit::XfaToStatic).unwrap();
        let w = &s.get(id).unwrap().info.warnings;
        assert_eq!(differs(&s, id), 0, "the warning before goes with the XFA: {w:?}");
        assert!(
            w.iter().any(|n| n.starts_with("XFA removed: 1 field(s) showed a value other than the one the XFA data held") && n.contains(NAME)),
            "{w:?}"
        );

        let id = s.open("again.pdf", None, bytes, None).unwrap();
        s.apply(id, Edit::Flatten { comments: false, fields: true }).unwrap();
        let w = &s.get(id).unwrap().info.warnings;
        assert!(
            w.iter().any(|n| n.starts_with("XFA removed: 1 field(s) showed a value other than") && n.contains(NAME)),
            "found before the fields were baked in: {w:?}"
        );
    }

    /// A form an earlier PdfCraft laid out opens with what that layout recorded it left out,
    /// read from its mark alone, beside the notice; taking the XFA out says them as kept for good.
    #[test]
    fn a_form_laid_out_earlier_opens_with_the_warnings_its_layout_stored() {
        let bytes = Arc::new(pdfcraft_testkit::xfa::laid_out_form("", &["an image in the logo field", "rows past 500 in the table"]));
        let mut s = Session::new().with_clock(|| 1_700_000_000);
        let id = s.open("laid-out.pdf", None, bytes, None).unwrap();
        let d = s.get(id).unwrap();
        assert_eq!(d.xfa_form(), Some(XfaForm::Static));
        for warned in [&d.info.warnings, &d.xfa_warnings] {
            assert!(warned.iter().any(|w| w == "An earlier layout of this XFA form left out: an image in the logo field"), "{warned:?}");
            assert!(warned.iter().any(|w| w == "An earlier layout of this XFA form left out: rows past 500 in the table"), "{warned:?}");
        }
        assert!(s.take_js_output(id).is_empty(), "no script ran");
        s.apply(id, Edit::XfaToStatic).unwrap();
        let w = &s.get(id).unwrap().info.warnings;
        assert!(w.iter().any(|n| n == "XFA removed: Kept as laid out: an image in the logo field"), "{w:?}");
        assert!(!w.iter().any(|n| n.starts_with("An earlier layout")), "{w:?}");
    }
}
