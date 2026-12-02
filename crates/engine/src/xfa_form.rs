//! A document's XFA form (`/AcroForm /XFA`), which mPDF does not support: it neither lays the
//! form out nor runs its scripts, and keeps its packets as they are. What is left here is telling
//! the user so, and taking the XFA out where an edit has to (flattening the fields, making the
//! form static).

use crate::edit::EditCtx;
use crate::xfa_note::{XFA_EDIT_PREFIX, XFA_LAYOUT_PREFIX, XFA_REMOVED_PREFIX};
use crate::{Document, EditError, XfaEdit, XfaNote};

/// What a document's XFA form gives in mPDF: the one classification the notices, Document
/// Properties, the tools and the command line all go by. Whether the XFA can be taken out
/// (flattening, making the form static) is a question of its own ([`XfaFlatten`]).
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

/// What a document's XFA config packet said of dynamic rendering, kept with what it was read from
/// (the `/XFA` entry and the packet object, its stream bytes still compressed), so an edit that
/// leaves both alone (a field value, a widget's appearance) decodes nothing.
#[derive(Clone, Debug, Default)]
pub(crate) struct XfaConfigCache(Option<(pdfcraft_cos::Object, std::sync::Arc<pdfcraft_cos::Object>, Option<String>)>);

/// What `cos`'s XFA config packet says of dynamic rendering (`forbidden`, `required`), if
/// anything: from `cache` while the `/XFA` entry and the packet object are the same as when it
/// was read, decoded again otherwise.
fn config_dynamic_render(cos: &pdfcraft_cos::Document, cache: &mut XfaConfigCache) -> Option<String> {
    use pdfcraft_cos::Object;
    let root = cos.root()?;
    let catalog = cos.get(root);
    let acro = cos.resolve(catalog.as_dict()?.get(b"AcroForm")?);
    let xfa = acro.as_dict()?.get(b"XFA")?.clone();
    // The config packet of an array (its name resolved when indirect), or the one XDP stream.
    let wanted: &[u8] = if matches!(&*cos.resolve(&xfa), Object::Stream(_)) { b"xdp" } else { b"config" };
    let packet = pdfcraft_forms::xfa::xfa_packet(cos, &xfa, wanted)?;
    let packet = cos.resolve(&packet);
    if let Some((entry, read, said)) = &cache.0
        && *entry == xfa
        && (std::sync::Arc::ptr_eq(read, &packet) || **read == *packet)
    {
        return said.clone();
    }
    let said = match &*packet {
        Object::Stream(s) => pdfcraft_render::xfa_config_bytes(&s.raw, s.dict.contains(b"Filter"), |max| s.decoded_within(max).ok())
            .and_then(|bytes| pdfcraft_render::xfa_config_dynamic_render_of(&bytes)),
        _ => None,
    };
    cache.0 = Some((xfa, packet, said.clone()));
    said
}

/// What `cos`'s XFA form is, read once for both questions below: the signals its XFA entry gives
/// (as the page inspector reports them for a document that can't be edited), and whether the app
/// has fields to show.
struct Reading {
    signals: pdfcraft_render::XfaSignals,
    has_fields: bool,
}

impl Reading {
    /// `/NeedsRendering true`, or a config saying `dynamicRender` is `required`.
    fn explicitly_dynamic(&self) -> bool {
        self.signals.needs_rendering || self.signals.dynamic_render.as_deref() == Some("required")
    }
}

/// The XFA form of `cos`, if any, as [`xfa_form_of`] and [`xfa_strip`] read it. The config packet
/// is decoded only without `/NeedsRendering` (which already says the form is dynamic), and only
/// when the kind is (re)computed: on opening, after an edit and before a strip, never while drawing.
fn reading(cos: &pdfcraft_cos::Document) -> Option<Reading> {
    reading_cached(cos, &mut XfaConfigCache::default())
}

/// [`reading`], the config packet read through `cache` ([`XfaConfigCache`]).
fn reading_cached(cos: &pdfcraft_cos::Document, cache: &mut XfaConfigCache) -> Option<Reading> {
    let shape = pdfcraft_forms::xfa::xfa_shape(cos)?;
    let dynamic_render = if shape.needs_rendering { None } else { config_dynamic_render(cos, cache) };
    let signals = pdfcraft_render::XfaSignals {
        needs_rendering: shape.needs_rendering,
        dynamic_render,
        own_fields: shape.own_fields,
        laid_out: shape.laid_out,
    };
    Some(Reading { signals, has_fields: shape.has_fields })
}

/// The one classification ([`XfaForm`]). Static: an earlier PdfCraft layout is saved in the file
/// (its pages are the form, even where it kept `/NeedsRendering` for Adobe's viewers), or nothing
/// says the form is dynamic and its pages are the form (fields of its own, or Designer's static
/// config). Otherwise dynamic when the app has fields to show (fallback widgets, adopted from the
/// pages too), else only a placeholder.
fn classify(r: &Reading) -> XfaForm {
    let config_static = r.signals.dynamic_render.as_deref() == Some("forbidden");
    if r.signals.laid_out || (!r.explicitly_dynamic() && (r.signals.own_fields || config_static)) {
        XfaForm::Static
    } else if r.has_fields {
        XfaForm::Dynamic
    } else {
        XfaForm::Placeholder
    }
}

/// What `cos`'s XFA form gives, if it has one ([`classify`]).
pub(crate) fn xfa_form_of(cos: &pdfcraft_cos::Document) -> Option<XfaForm> {
    reading(cos).map(|r| classify(&r))
}

/// What flattening a document's form fields would do to its XFA form ([`Document::xfa_flatten`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XfaFlatten {
    /// The fields are baked in and the XFA taken out, its data (and any value in it that
    /// differs from the fields) with it: the desktop asks first, a batch leaves the file alone.
    TakesXfaOut,
    /// Fallback fields are baked in and the XFA stays (the form is dynamic, or its fields are
    /// only adopted from the pages).
    KeepsXfa,
    /// There is nothing to bake in: the edit changes nothing and says so.
    NothingToBake,
}

/// Whether `cos`'s XFA may be taken out, and what flattening its fields would do: the one
/// decision every caller goes by (Flatten fields on the desktop and in a batch, `doc_flatten`,
/// `xfa_to_static`). The XFA may go for a form an earlier PdfCraft laid out (a saved layout,
/// whatever `/NeedsRendering` still says), or for one nothing marks as dynamic
/// (`/NeedsRendering`, `dynamicRender` required) with fields of its own in `/AcroForm /Fields`:
/// widgets adopted from the pages alone never let it go. An unlaid dynamic form keeps it.
/// Flattening is expected to take it out when it bakes the form's own fields in (the edit decides
/// from what was drawn); an earlier layout with no fields left has nothing to flatten. `None`
/// without XFA.
pub(crate) fn xfa_strip(cos: &pdfcraft_cos::Document) -> Option<XfaStrip> {
    let r = reading(cos)?;
    let may_strip = r.signals.laid_out || (!r.explicitly_dynamic() && r.signals.own_fields);
    let flatten = if may_strip && r.signals.own_fields {
        XfaFlatten::TakesXfaOut
    } else if r.has_fields {
        XfaFlatten::KeepsXfa
    } else {
        XfaFlatten::NothingToBake
    };
    let refusal = match (may_strip, r.explicitly_dynamic()) {
        (true, _) => None,
        (false, true) => Some("this is a dynamic XFA form (it asks to be laid out from its XFA template), so there is no static form to keep"),
        (false, false) => Some("this XFA form has no AcroForm fields of its own, so making it static would leave no form to fill"),
    };
    Some(XfaStrip { flatten, refusal })
}

/// [`xfa_strip`]'s answer.
pub(crate) struct XfaStrip {
    /// What flattening the fields does to the XFA.
    pub(crate) flatten: XfaFlatten,
    /// Why the XFA may not be taken out (making the form static is refused), if it may not.
    pub(crate) refusal: Option<&'static str>,
}

/// The notice for an XFA form of kind `form`.
pub(crate) fn xfa_notice(form: XfaForm) -> &'static str {
    match form {
        XfaForm::Static => XFA_STATIC_NOTICE,
        XfaForm::Dynamic => XFA_DYNAMIC_NOTICE,
        XfaForm::Placeholder => XFA_PLACEHOLDER_NOTICE,
    }
}

/// What flattening the fields or making the form static would do to a static form's XFA data,
/// said before the edit (the desktop asks first; the tools describe it) and in its result.
pub const XFA_DATA_LOSS_WARNING: &str =
    "Flattening the fields or making the form static removes the form's XFA data: any values in it that differ from the visible fields are lost.";

/// What a document with an XFA form of kind `form` is told: the notice, and what an earlier
/// PdfCraft layout recorded it left out. Only the layout's mark is read: no packet, no script.
pub(crate) fn xfa_notes(cos: &pdfcraft_cos::Document, form: XfaForm) -> Vec<XfaNote> {
    let mut out = vec![XfaNote::Notice(form)];
    out.extend(pdfcraft_forms::xfa::stored_layout_warnings(cos).into_iter().map(XfaNote::LayoutLeftOut));
    out.truncate(MAX_XFA_WARNINGS);
    out
}

/// What the page inspector's reading says of a document that can't be read for editing.
/// The signals the inspector reported go through the same [`classify`] as an editable document's.
pub(crate) fn xfa_form_of_info(info: &pdfcraft_render::DocInfo) -> Option<XfaForm> {
    let signals = info.xfa_signals.clone()?;
    Some(classify(&Reading { signals, has_fields: !info.fields.is_empty() }))
}

/// Classify an opening document's XFA form once and note what it is told; [`Document::xfa_form`]
/// returns the kind kept here, so nothing is decoded while the pages are drawn.
pub(crate) fn open_xfa(doc: &mut Document) {
    let (kind, notes) = match doc.editor.as_ref() {
        Some(e) => {
            let kind = reading_cached(&e.cos, &mut doc.xfa_config).map(|r| classify(&r));
            (kind, kind.map(|form| xfa_notes(&e.cos, form)).unwrap_or_default())
        }
        None => {
            let kind = xfa_form_of_info(&doc.info);
            (kind, kind.map(|form| vec![XfaNote::Notice(form)]).unwrap_or_default())
        }
    };
    doc.xfa_kind = kind;
    doc.xfa_placeholder_page = kind == Some(XfaForm::Placeholder);
    doc.xfa_warnings = notes;
    publish_xfa_warnings(doc);
}

/// Most XFA warnings kept per document.
const MAX_XFA_WARNINGS: usize = 50;

/// Add `new` to `list` (no repeats, at most [`MAX_XFA_WARNINGS`]).
pub(crate) fn note_warnings<T: PartialEq + Clone>(list: &mut Vec<T>, new: &[T]) {
    for w in new {
        if !list.contains(w) && list.len() < MAX_XFA_WARNINGS {
            list.push(w.clone());
        }
    }
}

/// Make the document's warnings carry its XFA notes as they are now: the one list of them is
/// `xfa_warnings`, and `info.warnings` follows it (stale notes out, current ones in).
pub(crate) fn publish_xfa_warnings(doc: &mut Document) {
    let notes: Vec<String> = doc.xfa_warnings.iter().map(ToString::to_string).collect();
    doc.info.warnings.retain(|w| !is_xfa_note(w) || notes.contains(w));
    note_warnings(&mut doc.info.warnings, &notes);
}

/// Take the XFA out of `doc` and note what went with it: the packets, the form's XFA data (and
/// with it any value that differed from the fields), buttons an earlier layout made that did
/// nothing but run scripts.
pub(crate) fn strip_xfa(doc: &mut pdfcraft_cos::Document, cx: &mut EditCtx) -> Result<(), EditError> {
    let r = pdfcraft_forms::xfa::strip(doc).map_err(|e| EditError::Write(e.to_string()))?;
    cx.xfa_removed.extend(XfaEdit::of_strip(&r));
    Ok(())
}

/// Keep the document's XFA form and notes in step with its file after an edit that may change
/// the form's shape: one may have taken the XFA out (flattened, made static, redacted), added or
/// removed fields, or an undo put the XFA back. The kind is classified again here and kept.
pub(crate) fn sync_xfa_state(doc: &mut Document) {
    let Some(cos) = doc.editor.as_ref().map(|e| &e.cos) else { return };
    let kind = reading_cached(cos, &mut doc.xfa_config).map(|r| settled(classify(&r), doc.xfa_placeholder_page));
    match kind {
        // Back after an undo, or another kind now: the notes apply afresh, what a strip said
        // doesn't. While the kind stays, the notes do (an edit's own note is added after).
        Some(form) => {
            if kind != doc.xfa_kind || doc.xfa_warnings.first() != Some(&XfaNote::Notice(form)) {
                doc.xfa_warnings = xfa_notes(cos, form);
            }
        }
        // Only what the strip said stays.
        None => doc.xfa_warnings.retain(|w| matches!(w, XfaNote::Edit(_))),
    }
    doc.xfa_kind = kind;
    publish_xfa_warnings(doc);
}

/// What an edited document's form is called, from what [`classify`] says of its file now and
/// whether it opened showing the file's placeholder page: a dynamic form left without fields by an
/// edit (its fallback fields flattened into the pages, or deleted) shows the pages it had, so it
/// stays dynamic; only one that opened as a placeholder is called one. A file opened afresh has
/// no history and is classified from what it holds.
fn settled(kind: XfaForm, placeholder_page: bool) -> XfaForm {
    if kind == XfaForm::Placeholder && !placeholder_page { XfaForm::Dynamic } else { kind }
}

/// Whether `w` is one of the notes this module gives (a notice, what a strip said, a note on an
/// earlier layout), so a stale one can be told from other warnings.
pub(crate) fn is_xfa_note(w: &str) -> bool {
    [XFA_STATIC_NOTICE, XFA_DYNAMIC_NOTICE, XFA_PLACEHOLDER_NOTICE].contains(&w)
        || [XFA_REMOVED_PREFIX, XFA_EDIT_PREFIX, XFA_LAYOUT_PREFIX].iter().any(|p| w.starts_with(p))
}

/// After an undo or redo, forget what the last edit said about the XFA (as its other notes are
/// forgotten): it described an edit that is no longer the document's latest.
pub(crate) fn forget_edit_xfa_notes(doc: &mut Document) {
    doc.xfa_warnings.retain(|w| !matches!(w, XfaNote::Edit(_)));
    publish_xfa_warnings(doc);
}

#[cfg(test)]
mod tests {
    /// The document's XFA notes in their English form.
    fn notes(d: &crate::Document) -> Vec<String> {
        d.xfa_warnings.iter().map(ToString::to_string).collect()
    }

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
        assert!(notes(d).iter().any(|w| w == XFA_PLACEHOLDER_NOTICE), "{:?}", d.xfa_warnings);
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
    /// packets stay, and the form, its fallback baked into the pages, is still called dynamic.
    #[test]
    fn flattening_a_dynamic_forms_fallback_fields_says_what_was_baked_and_keeps_the_xfa() {
        let bytes = Arc::new(pdfcraft_testkit::xfa::dynamic_form_with_fallback("<form1><name>Ada</name></form1>"));
        let mut s = Session::new().with_clock(|| 1_700_000_000);
        let id = s.open("dynamic.pdf", None, bytes.clone(), None).unwrap();
        let d = s.get(id).unwrap();
        assert_eq!(d.xfa_form(), Some(XfaForm::Dynamic));
        assert_eq!(d.form.len(), 1);
        assert!(d.info.warnings.iter().any(|w| w == XFA_DYNAMIC_NOTICE), "{:?}", d.info.warnings);
        assert!(s.apply(id, Edit::XfaToStatic).unwrap_err().to_string().contains("dynamic XFA form"));
        s.apply(id, Edit::Flatten { comments: false, fields: true }).unwrap();
        let d = s.get(id).unwrap();
        assert!(d.form.is_empty(), "the fallback field was baked in");
        let w = &d.info.warnings;
        assert!(w.iter().any(|n| n.contains("1 fallback field widget(s) were drawn into the pages")), "{w:?}");
        assert!(!w.iter().any(|n| n.contains("could not be drawn")), "{w:?}");
        // The baked fallback form shows: still dynamic, never a placeholder, which only a form
        // that opened showing the file's placeholder page is.
        assert_eq!(d.xfa_form(), Some(XfaForm::Dynamic));
        assert!(w.iter().any(|n| n == XFA_DYNAMIC_NOTICE) && !w.iter().any(|n| n == XFA_PLACEHOLDER_NOTICE), "{w:?}");
        for saved in [s.save_bytes(id).unwrap(), s.save_full_bytes(id).unwrap()] {
            assert_eq!(packets(&saved), packets(&bytes));
        }
        s.undo(id).unwrap();
        assert_eq!(s.get(id).unwrap().xfa_form(), Some(XfaForm::Dynamic));
    }

    /// The XFA notes of the edit's result (what a tool returns with the edit), for `id`.
    fn xfa_notices(s: &Session, id: DocId) -> Vec<String> {
        s.get(id).unwrap().edit_notices.iter().filter(|n| matches!(n, crate::EditNotice::Xfa(_))).map(ToString::to_string).collect()
    }

    /// Whether the XFA notes of `id`'s warnings are exactly its XFA warnings: one source.
    fn one_source(s: &Session, id: DocId) {
        let d = s.get(id).unwrap();
        let in_info: Vec<String> = d.info.warnings.iter().filter(|w| crate::xfa_form::is_xfa_note(w)).cloned().collect();
        assert_eq!(in_info, notes(d));
    }

    /// Flattening a static form's fields, or making it static, says in the edit's own result that
    /// the form's XFA data went, and any value in it that differed from the fields with it; the
    /// form's data is not read to say so. Redaction and sanitizing say the same when they take the XFA out.
    #[test]
    fn taking_the_xfa_out_says_in_the_result_that_its_data_is_lost() {
        let bytes = Arc::new(pdfcraft_testkit::xfa::static_form("<form1><page1><name>Ada</name></page1></form1>"));
        let mut s = Session::new().with_clock(|| 1_700_000_000);
        for edit in [Edit::Flatten { comments: false, fields: true }, Edit::XfaToStatic] {
            let id = s.open("static.pdf", None, bytes.clone(), None).unwrap();
            assert!(xfa_notices(&s, id).is_empty());
            s.apply(id, edit.clone()).unwrap();
            let said = xfa_notices(&s, id);
            assert!(said.iter().any(|n| n == pdfcraft_forms::xfa::XFA_DATA_GONE), "{edit:?}: {said:?}");
            assert!(said.iter().any(|n| n.starts_with("The XFA was taken out")), "{said:?}");
            one_source(&s, id);
            s.undo(id).unwrap();
            assert_eq!(s.get(id).unwrap().xfa_form(), Some(XfaForm::Static));
            one_source(&s, id);
        }
        let id = s.open("redact.pdf", None, bytes, None).unwrap();
        let shape = crate::Shape::Redact {
            quads: vec![pdfcraft_annot::rect_quad([72.0, 650.0, 300.0, 725.0])],
            overlay: String::new(),
            look: Default::default(),
        };
        let mark = Edit::AddAnnotation(crate::NewAnnotation {
            page: 0,
            style: crate::Style::default_for(&shape),
            shape,
            contents: String::new(),
            author: "Ada".into(),
        });
        s.apply(id, mark).unwrap();
        s.apply(id, Edit::ApplyRedactions { pages: None }).unwrap();
        let said = xfa_notices(&s, id);
        assert!(said.iter().any(|n| n.starts_with("Applying redactions took the XFA out") && n.contains("values in that data")), "{said:?}");
        assert_eq!(s.get(id).unwrap().xfa_form(), None);
        one_source(&s, id);
        // Packets without names are the form's XFA data all the same: redaction says it went.
        let unnamed = String::from_utf8_lossy(&pdfcraft_testkit::xfa::static_form(""))
            .replacen("[(template) 5 0 R (datasets) 6 0 R]", "[5 0 R 6 0 R]                      ", 1)
            .into_bytes();
        let id = s.open("unnamed.pdf", None, Arc::new(unnamed), None).unwrap();
        let shape = crate::Shape::Redact {
            quads: vec![pdfcraft_annot::rect_quad([72.0, 650.0, 300.0, 725.0])],
            overlay: String::new(),
            look: Default::default(),
        };
        let mark = Edit::AddAnnotation(crate::NewAnnotation {
            page: 0,
            style: crate::Style::default_for(&shape),
            shape,
            contents: String::new(),
            author: "Ada".into(),
        });
        s.apply(id, mark).unwrap();
        s.apply(id, Edit::ApplyRedactions { pages: None }).unwrap();
        assert!(xfa_notices(&s, id).iter().any(|n| n.starts_with("Applying redactions took the XFA out")), "{:?}", xfa_notices(&s, id));
        // Sanitizing removes the form fields, and the XFA with the AcroForm.
        let id = s.open("sanitize.pdf", None, Arc::new(pdfcraft_testkit::xfa::static_form("")), None).unwrap();
        s.apply(id, Edit::Sanitize).unwrap();
        let said = xfa_notices(&s, id);
        assert!(said.iter().any(|n| n.starts_with("Removing the form fields took the XFA out")), "{said:?}");
        assert_eq!(s.get(id).unwrap().xfa_form(), None);
        one_source(&s, id);
    }

    /// A fallback field without an appearance to bake stays a field when the rest is flattened,
    /// and the result says so rather than calling the form's fields template-only.
    #[test]
    fn a_fallback_field_that_cannot_be_baked_in_is_said_to_stay() {
        let bytes =
            String::from_utf8_lossy(&pdfcraft_testkit::xfa::dynamic_form_with_fallback("")).replace("/BBox [0 0 228 20]", "/BBox [0 0 0 0]   ");
        let mut s = Session::new().with_clock(|| 1_700_000_000);
        let id = s.open("no-appearance.pdf", None, Arc::new(bytes.into_bytes()), None).unwrap();
        assert_eq!(s.get(id).unwrap().xfa_form(), Some(XfaForm::Dynamic));
        s.apply(id, Edit::Flatten { comments: false, fields: true }).unwrap();
        assert_eq!(s.get(id).unwrap().form.len(), 1, "the field without an appearance stays a field");
        let said = xfa_notices(&s, id);
        assert!(said.iter().any(|n| n.contains("1 field widget(s) could not be drawn") && !n.contains("were drawn into")), "{said:?}");
    }

    /// Fallback widgets a dynamic form lists only on its page (not in `/AcroForm /Fields`) are
    /// fields the app shows and fills, so the form is dynamic, not a placeholder.
    #[test]
    fn fallback_widgets_adopted_from_the_page_make_a_dynamic_form() {
        let bytes = String::from_utf8_lossy(&pdfcraft_testkit::xfa::dynamic_form_with_fallback("")).replace("/Fields [6 0 R]", "/Fields []     ");
        let mut s = Session::new();
        let id = s.open("adopted.pdf", None, Arc::new(bytes.into_bytes()), None).unwrap();
        let d = s.get(id).unwrap();
        assert_eq!(d.form.len(), 1, "the widget is adopted");
        assert_eq!(d.xfa_form(), Some(XfaForm::Dynamic));
        assert!(d.info.warnings.iter().any(|w| w == XFA_DYNAMIC_NOTICE), "{:?}", d.info.warnings);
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
        for warned in [&d.info.warnings, &notes(d)] {
            assert!(warned.iter().any(|w| w == "An earlier layout of this XFA form left out: an image in the logo field"), "{warned:?}");
            assert!(warned.iter().any(|w| w == "An earlier layout of this XFA form left out: rows past 500 in the table"), "{warned:?}");
        }
        assert!(s.take_js_output(id).is_empty(), "no script ran");
        s.apply(id, Edit::XfaToStatic).unwrap();
        let w = &s.get(id).unwrap().info.warnings;
        assert!(w.iter().any(|n| n == "XFA removed: Kept as laid out: an image in the logo field"), "{w:?}");
        assert!(!w.iter().any(|n| n.starts_with("An earlier layout")), "{w:?}");
    }

    /// Every way to flatten or convert an XFA form, over every kind of XFA form, goes by the one
    /// decision (`xfa_strip`): the desktop's question (`Document::xfa_flatten`: asks before taking
    /// the XFA out or before baking fallback fields in, not at all when there is nothing to bake),
    /// a batch's Flatten form fields (skips a file whose XFA it would take out), `xfa_to_static`
    /// and `doc_flatten` (`Edit::Flatten`).
    #[test]
    fn every_flatten_and_convert_path_takes_the_xfa_out_only_when_allowed() {
        use crate::XfaFlatten::{KeepsXfa, NothingToBake, TakesXfaOut};
        let same_length = |bytes: Vec<u8>, pairs: &[(&str, &str)]| {
            let mut text = String::from_utf8_lossy(&bytes).into_owned();
            for (from, to) in pairs {
                assert_eq!(from.len(), to.len());
                assert!(text.contains(from), "{from}");
                text = text.replacen(from, to, 1);
            }
            text.into_bytes()
        };
        let adopted = same_length(
            pdfcraft_testkit::xfa::dynamic_form_with_fallback(""),
            &[("/NeedsRendering true", "                    "), ("/Fields [6 0 R]", "/Fields []     ")],
        );
        let marker_only = same_length(
            pdfcraft_testkit::xfa::laid_out_form("", &[]),
            &[("/Fields [7 0 R]", "/Fields []     "), ("/Annots [9 0 R 10 0 R]", "                      ")],
        );
        // A static form whose text field holds a value but whose appearance can't be placed (a
        // degenerate /BBox): the check box is drawn, the text field can't be, so it stays and so
        // does the XFA.
        let valued_unplaceable = same_length(
            pdfcraft_testkit::xfa::static_form("<form1/>"),
            &[("/MK << /BC [0 0 0] >>", "/V (Ada)             "), ("/BBox [0 0 228 20]", "/BBox [0 0 0 0]   ")],
        );
        // A dynamic form's fallback field, empty and with an appearance that can't be placed: it
        // stays, nothing drawn.
        let empty_fallback = same_length(
            pdfcraft_testkit::xfa::dynamic_form_with_fallback(""),
            &[(" /V (Ada)", "         "), ("/BBox [0 0 228 20]", "/BBox [0 0 0 0]   ")],
        );
        // A fieldless static form given as one unfiltered XDP stream past the 16 MiB read cap,
        // its config (dynamicRender forbidden) near the start: read from the stream's first bytes.
        let large_xdp = {
            let xdp = format!(
                "<xdp:xdp xmlns:xdp=\"http://ns.adobe.com/xdp/\">{}{}{}</xdp:xdp>",
                pdfcraft_testkit::xfa::STATIC_CONFIG,
                " ".repeat(17 << 20),
                pdfcraft_testkit::xfa::STATIC_TEMPLATE
            );
            pdfcraft_testkit::Pdf::new()
                .obj("<< /Type /Catalog /Pages 2 0 R /AcroForm << /XFA 5 0 R /Fields [] >> >>")
                .obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
                .obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>")
                .stream("", "BT /F1 12 Tf 72 700 Td (Name:) Tj ET")
                .stream("", xdp)
                .build()
        };
        // A config packet saying dynamicRender is required, named by an indirect string, with a
        // fallback field of the form's own and no /NeedsRendering: dynamic all the same.
        let indirect_config_name = {
            let config = pdfcraft_testkit::xfa::STATIC_CONFIG.replace("forbidden", "required");
            pdfcraft_testkit::Pdf::new()
                .obj("<< /Type /Catalog /Pages 2 0 R /AcroForm << /XFA [7 0 R 5 0 R] /Fields [6 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> >> >>")
                .obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
                .obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Annots [6 0 R] >>")
                .stream("", "")
                .stream("", config)
                .obj("<< /Type /Annot /Subtype /Widget /FT /Tx /T (fallback) /V (Ada) /Rect [72 700 300 720] /P 3 0 R /DA (/Helv 10 Tf 0 g) /AP << /N 8 0 R >> >>")
                .obj("(config)")
                .stream("/Type /XObject /Subtype /Form /BBox [0 0 228 20]", "BT 2 6 Td (Ada) Tj ET")
                .build()
        };
        // (case, file, kind, what flattening is expected to do, batch skips, flattening takes the
        // XFA out, xfa_to_static allowed)
        // A layout mark that is no dictionary (null) on an unlaid form with /NeedsRendering: no
        // saved layout, so a dynamic form whose fields are its fallback.
        let null_mark =
            same_length(pdfcraft_testkit::xfa::laid_out_form_needing_rendering("<form1/>"), &[("<< /Warnings [] >>", "null              ")]);
        // A packet array of streams without names.
        let unnamed = same_length(
            pdfcraft_testkit::xfa::static_form("<form1/>"),
            &[("[(template) 5 0 R (datasets) 6 0 R]", "[5 0 R 6 0 R]                      ")],
        );
        type Case = (&'static str, Vec<u8>, XfaForm, crate::XfaFlatten, bool, bool, bool);
        let cases: [Case; 13] = [
            ("static", pdfcraft_testkit::xfa::static_form("<form1/>"), XfaForm::Static, TakesXfaOut, true, true, true),
            (
                "static, no fields, dynamicRender forbidden",
                pdfcraft_testkit::xfa::static_form_without_fields(),
                XfaForm::Static,
                NothingToBake,
                false,
                false,
                false,
            ),
            ("dynamicRender required", pdfcraft_testkit::xfa::dynamic_config_form(), XfaForm::Dynamic, KeepsXfa, false, false, false),
            ("NeedsRendering", pdfcraft_testkit::xfa::dynamic_form_with_fallback(""), XfaForm::Dynamic, KeepsXfa, false, false, false),
            ("empty /Fields, adopted widget", adopted, XfaForm::Dynamic, KeepsXfa, false, false, false),
            ("earlier layout's mark only", marker_only, XfaForm::Static, NothingToBake, false, false, true),
            ("static, a valued field whose appearance can't be placed", valued_unplaceable, XfaForm::Static, TakesXfaOut, true, false, true),
            ("dynamic, an empty fallback field whose appearance can't be placed", empty_fallback, XfaForm::Dynamic, KeepsXfa, false, false, false),
            ("static, one large unfiltered XDP stream", large_xdp, XfaForm::Static, NothingToBake, false, false, false),
            ("config named by an indirect string, dynamicRender required", indirect_config_name, XfaForm::Dynamic, KeepsXfa, false, false, false),
            ("a null layout mark with /NeedsRendering", null_mark, XfaForm::Dynamic, KeepsXfa, false, false, false),
            ("packets without names", unnamed, XfaForm::Static, TakesXfaOut, true, true, true),
            (
                "an earlier layout saved with /NeedsRendering kept",
                pdfcraft_testkit::xfa::laid_out_form_needing_rendering("<form1/>"),
                XfaForm::Static,
                TakesXfaOut,
                true,
                true,
                true,
            ),
        ];
        let flatten = crate::actions::Action {
            name: "Flatten".into(),
            description: String::new(),
            steps: vec![crate::actions::Step::FlattenFields],
            builtin: false,
        };
        for (case, bytes, kind, plan, batch_skips, flatten_strips, converts) in cases {
            let bytes = Arc::new(bytes);
            let mut s = Session::new().with_clock(|| 1_700_000_000);
            let id = s.open("form.pdf", None, bytes.clone(), None).unwrap();
            let d = s.get(id).unwrap();
            assert_eq!(d.xfa_form(), Some(kind), "{case}: kind");
            // Desktop: Flatten fields asks first unless there is nothing to bake.
            assert_eq!(d.xfa_flatten(), Some(plan), "{case}: what flattening does");
            // doc_flatten.
            s.apply(id, Edit::Flatten { comments: false, fields: true }).unwrap();
            let after = s.get(id).unwrap();
            assert_eq!(
                after.xfa_form().is_none(),
                flatten_strips,
                "{case}: flattening takes the XFA out only when allowed: {:?}",
                xfa_notices(&s, id)
            );
            if !flatten_strips {
                assert!(xfa_notices(&s, id).iter().any(|n| n.starts_with("The XFA was kept")), "{case}: {:?}", xfa_notices(&s, id));
            }
            if plan == NothingToBake {
                assert!(!after.dirty, "{case}: nothing to bake, nothing changed");
            }
            // xfa_to_static.
            let id = s.open("form.pdf", None, bytes.clone(), None).unwrap();
            assert_eq!(s.apply(id, Edit::XfaToStatic).is_ok(), converts, "{case}: xfa_to_static");
            assert_eq!(s.get(id).unwrap().xfa_form().is_none(), converts, "{case}: the XFA after xfa_to_static");
            if converts {
                let said = xfa_notices(&s, id);
                assert!(said.iter().any(|n| n == pdfcraft_forms::xfa::XFA_DATA_GONE), "{case}: the data loss is said: {said:?}");
            }
            // A batch's Flatten form fields.
            let r = crate::actions::run_on(&flatten, "form.pdf", bytes, false, |_, _| {}).unwrap();
            assert_eq!(r.log.iter().any(|l| l.contains(crate::actions::XFA_FLATTEN_SKIPPED)), batch_skips, "{case}: {:?}", r.log);
            let mut again = Session::new();
            let out = again.open("out.pdf", None, r.bytes, None).unwrap();
            assert!(again.get(out).unwrap().xfa_form().is_some(), "{case}: a batch never takes the XFA out");
        }
    }

    /// The notes come from what the flattener did, not from how many fields went: a drawn check
    /// box, a text field without an appearance left as a field, whatever its value, and so is one
    /// whose appearance can't be placed. Its note is not called a removal.
    #[test]
    fn a_kept_xfa_note_counts_what_was_drawn_and_left() {
        let same_length = |bytes: Vec<u8>, from: &str, to: &str| String::from_utf8_lossy(&bytes).replacen(from, to, 1).into_bytes();
        let mut s = Session::new().with_clock(|| 1_700_000_000);
        let valued = same_length(
            same_length(pdfcraft_testkit::xfa::static_form("<form1/>"), "/MK << /BC [0 0 0] >>", "/V (Ada)             "),
            "/BBox [0 0 228 20]",
            "/BBox [0 0 0 0]   ",
        );
        let id = s.open("valued.pdf", None, Arc::new(valued), None).unwrap();
        s.apply(id, Edit::Flatten { comments: false, fields: true }).unwrap();
        let said = xfa_notices(&s, id).join(" | ");
        assert!(said.contains("1 of the form's own field widget(s) were drawn") && said.contains("1 field widget(s) could not be drawn"), "{said}");
        assert!(said.contains("some of the form's own fields are still there"), "{said}");
        let warned = notes(s.get(id).unwrap());
        assert!(warned.iter().any(|w| w.starts_with("XFA form, last edit: The XFA was kept")), "{warned:?}");
        assert!(!warned.iter().any(|w| w.starts_with("XFA removed:")), "the XFA was not removed: {warned:?}");
        // What the flatten said goes with it on undo, from the notes and the document's warnings.
        s.undo(id).unwrap();
        let d = s.get(id).unwrap();
        assert!(!notes(d).iter().chain(&d.info.warnings).any(|w| w.contains("The XFA was kept")), "{:?}", d.info.warnings);
        assert!(notes(d).iter().any(|w| w == XFA_STATIC_NOTICE), "the notice stays");
        let empty = String::from_utf8_lossy(&pdfcraft_testkit::xfa::dynamic_form_with_fallback(""))
            .replacen(" /V (Ada)", "         ", 1)
            .replacen("/BBox [0 0 228 20]", "/BBox [0 0 0 0]   ", 1)
            .into_bytes();
        let id = s.open("empty.pdf", None, Arc::new(empty), None).unwrap();
        s.apply(id, Edit::Flatten { comments: false, fields: true }).unwrap();
        let said = xfa_notices(&s, id).join(" | ");
        assert_eq!(s.get(id).unwrap().form.len(), 1, "the empty field stays: nothing was drawn for it");
        assert!(said.contains("1 field widget(s) could not be drawn") && !said.contains("drawn into"), "{said}");
        // A fallback field whose appearance can't be placed (a degenerate /BBox) stays a field.
        let degenerate = String::from_utf8_lossy(&pdfcraft_testkit::xfa::dynamic_form_with_fallback(""))
            .replacen("/BBox [0 0 228 20]", "/BBox [0 0 0 0]   ", 1)
            .into_bytes();
        let id = s.open("degenerate.pdf", None, Arc::new(degenerate), None).unwrap();
        s.apply(id, Edit::Flatten { comments: false, fields: true }).unwrap();
        assert_eq!(s.get(id).unwrap().form.len(), 1, "the field stays");
        let said = xfa_notices(&s, id).join(" | ");
        assert!(said.contains("1 field widget(s) could not be drawn") && !said.contains("removed"), "{said}");
    }

    /// The config packet is read once per packet: a field edit leaves the `/XFA` entry and the
    /// packet alone, so the cached answer stands (here a planted one, which a fresh read would
    /// overwrite); a changed packet is read again.
    #[test]
    fn the_config_signal_is_cached_until_the_xfa_packet_changes() {
        let mut s = Session::new().with_clock(|| 1_700_000_000);
        let id = s.open("config.pdf", None, Arc::new(pdfcraft_testkit::xfa::dynamic_config_form()), None).unwrap();
        let cos = |s: &Session| s.get(id).unwrap().editor.as_ref().unwrap().cos.clone();
        let mut cache = s.get(id).unwrap().xfa_config.clone();
        assert_eq!(super::config_dynamic_render(&cos(&s), &mut cache).as_deref(), Some("required"));
        if let Some((_, _, said)) = cache.0.as_mut() {
            *said = Some("planted".into());
        }
        s.apply(id, Edit::SetFieldValue { name: NAME.into(), value: FieldValue::Text("Grace".into()) }).unwrap();
        assert_eq!(super::config_dynamic_render(&cos(&s), &mut cache).as_deref(), Some("planted"), "a field edit reads no packet");
        let mut changed = cos(&s);
        let packet = pdfcraft_forms::xfa::xfa_packet(&changed, &acro_xfa(&changed), b"config").and_then(|p| p.as_ref()).unwrap();
        let raw = pdfcraft_testkit::xfa::STATIC_CONFIG.as_bytes().to_vec();
        changed.set(packet, pdfcraft_cos::Object::Stream(pdfcraft_cos::Stream { dict: pdfcraft_cos::Dict::new(), raw: raw.into() }));
        assert_eq!(super::config_dynamic_render(&changed, &mut cache).as_deref(), Some("forbidden"), "a changed packet is read again");
    }

    /// The `/XFA` entry of `cos`'s AcroForm.
    fn acro_xfa(cos: &pdfcraft_cos::Document) -> pdfcraft_cos::Object {
        let catalog = cos.get(cos.root().unwrap());
        cos.resolve(catalog.as_dict().unwrap().get(b"AcroForm").unwrap()).as_dict().unwrap().get(b"XFA").unwrap().clone()
    }

    /// Revert forgets what the last edit said about the XFA, as undo does.
    #[test]
    fn revert_forgets_the_last_edits_xfa_notes() {
        let valued = String::from_utf8_lossy(&pdfcraft_testkit::xfa::static_form("<form1/>"))
            .replacen("/MK << /BC [0 0 0] >>", "/V (Ada)             ", 1)
            .replacen("/BBox [0 0 228 20]", "/BBox [0 0 0 0]   ", 1)
            .into_bytes();
        let mut s = Session::new().with_clock(|| 1_700_000_000);
        let id = s.open("valued.pdf", None, Arc::new(valued), None).unwrap();
        s.apply(id, Edit::Flatten { comments: false, fields: true }).unwrap();
        assert!(notes(s.get(id).unwrap()).iter().any(|w| w.contains("The XFA was kept")));
        s.revert(id).unwrap();
        let d = s.get(id).unwrap();
        assert!(!notes(d).iter().chain(&d.info.warnings).any(|w| w.contains("The XFA was kept")), "{:?}", d.info.warnings);
        assert!(notes(d).iter().any(|w| w == XFA_STATIC_NOTICE));
    }

    /// A document that can't be opened for editing is classified by the same rules from what the
    /// page inspector reports: a config saying dynamicRender is required makes a form with
    /// fields of its own dynamic, an earlier layout's mark makes one static.
    #[test]
    fn a_read_only_document_is_classified_by_the_same_rules() {
        let info = |bytes: Vec<u8>| pdfcraft_render::inspect(Arc::new(bytes), None).unwrap();
        let dynamic = info(pdfcraft_testkit::xfa::dynamic_config_form());
        assert_eq!(dynamic.xfa, Some(pdfcraft_render::Xfa::Static), "the inspector's own reading has no word for it");
        assert_eq!(super::xfa_form_of_info(&dynamic), Some(XfaForm::Dynamic));
        let laid_out = info(pdfcraft_testkit::xfa::laid_out_form_needing_rendering(""));
        assert_eq!(super::xfa_form_of_info(&laid_out), Some(XfaForm::Static));
        assert_eq!(super::xfa_form_of_info(&info(pdfcraft_testkit::xfa::dynamic_form(""))), Some(XfaForm::Placeholder));
    }
}
