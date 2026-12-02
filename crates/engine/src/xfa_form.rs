//! A document's XFA form (`/AcroForm /XFA`), which mPDF does not support: it neither lays the
//! form out nor runs its scripts, and keeps its packets as they are. What is left here is telling
//! the user so, and taking the XFA out where an edit has to (flattening the fields, making the
//! form static).

use crate::edit::EditCtx;
use crate::{Document, EditError};

/// What a document's XFA form gives in mPDF.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XfaForm {
    /// The form has pages and AcroForm fields of its own (a static form, or one an earlier
    /// PdfCraft laid out): they work as an ordinary form, and the XFA data is kept as it is.
    Static,
    /// Only the XFA template holds the form (a dynamic form): what shows is the file's
    /// placeholder page.
    Dynamic,
}

/// What a document whose form is a dynamic XFA form is told ([`XfaForm::Dynamic`]).
pub const XFA_DYNAMIC_NOTICE: &str = "This is a dynamic XFA form, and mPDF does not support XFA forms: its pages and fields are in its XFA template, which mPDF does not read, so what you see is the file's placeholder page. Saving keeps the form's XFA data unchanged.";

/// What a document whose form also holds XFA data is told ([`XfaForm::Static`]).
pub const XFA_STATIC_NOTICE: &str = "This form also holds XFA data, which mPDF does not support: its fields work as an ordinary form, and saving keeps the XFA data unchanged, so a viewer that reads XFA may show the values that data holds rather than what you fill in here.";

/// What `cos`'s XFA form gives, if it has one.
pub(crate) fn xfa_form_of(cos: &pdfcraft_cos::Document) -> Option<XfaForm> {
    pdfcraft_forms::xfa::xfa_shape(cos).map(|shape| if shape.strippable() { XfaForm::Static } else { XfaForm::Dynamic })
}

/// The notice for an XFA form of kind `form`.
pub(crate) fn xfa_notice(form: XfaForm) -> &'static str {
    match form {
        XfaForm::Static => XFA_STATIC_NOTICE,
        XfaForm::Dynamic => XFA_DYNAMIC_NOTICE,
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
/// buttons an earlier layout made that did nothing but run scripts.
pub(crate) fn strip_xfa(doc: &mut pdfcraft_cos::Document, cx: &mut EditCtx) -> Result<(), EditError> {
    let r = pdfcraft_forms::xfa::strip(doc).map_err(|e| EditError::Write(e.to_string()))?;
    cx.xfa_removed.extend(r.notes());
    Ok(())
}

/// Keep the document's XFA notes in step with its file after an edit: an edit may have taken the
/// XFA out (flattened, or made static), or an undo put it back.
pub(crate) fn sync_xfa_state(doc: &mut Document) {
    let Some(cos) = doc.editor.as_ref().map(|e| &e.cos) else { return };
    match xfa_form_of(cos) {
        Some(form) => {
            // Back after an undo: the notice applies again, what the strip said doesn't.
            doc.xfa_warnings.retain(|w| !w.starts_with(XFA_REMOVED_PREFIX) && w != XFA_STATIC_NOTICE && w != XFA_DYNAMIC_NOTICE);
            doc.xfa_warnings.insert(0, xfa_notice(form).to_string());
        }
        // Only what the strip said stays.
        None => doc.xfa_warnings.retain(|w| w.starts_with(XFA_REMOVED_PREFIX)),
    }
}

/// How the warnings of a strip start, so they can be told from the notice.
pub(crate) const XFA_REMOVED_PREFIX: &str = "XFA removed: ";

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::{DocId, Edit, FieldValue, Session, XFA_DYNAMIC_NOTICE, XFA_STATIC_NOTICE, XfaForm};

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
        assert_eq!(d.xfa_form(), Some(XfaForm::Dynamic));
        assert_eq!(d.info.pages.len(), 1);
        assert!(d.form.is_empty());
        assert!(!d.dirty);
        assert!(d.info.warnings.iter().any(|w| w == XFA_DYNAMIC_NOTICE), "{:?}", d.info.warnings);
        assert!(d.xfa_warnings.iter().any(|w| w == XFA_DYNAMIC_NOTICE), "{:?}", d.xfa_warnings);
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
        assert_eq!(d.xfa_form(), Some(XfaForm::Dynamic));
        assert!(d.info.warnings.iter().any(|w| w.contains("The XFA was kept")), "{:?}", d.info.warnings);
        assert!(d.info.warnings.iter().any(|w| w == XFA_DYNAMIC_NOTICE), "the notice stays: {:?}", d.info.warnings);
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
}
