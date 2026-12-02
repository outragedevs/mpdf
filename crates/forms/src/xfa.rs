//! What is left of XFA forms (`/AcroForm /XFA`) after mPDF stopped reading them: telling that a
//! document has one ([`xfa_shape`]) and taking it out ([`strip`]) where a feature has to (applying
//! redactions, flattening fields, making the form static). mPDF neither lays an XFA form out nor
//! runs its scripts; everything else keeps the packets as they are.
//!
//! Files that PdfCraft laid out before carry private keys (the `PCXfa*` and `PCSom` names below)
//! on their AcroForm, fields, widgets and layers. The forms layer still reads a few of them
//! (round check boxes, date fields, image buttons), and [`strip`] removes them all.

use pdfcraft_cos::{CosError, Dict, Document, ObjRef, Object, PdfString};

/// Private key on fields PdfCraft generated from a template: the template's SOM path.
pub const SOM_KEY: &[u8] = b"PCSom";
/// Private key on the AcroForm of a form PdfCraft laid out: what the layout produced.
pub const LAYOUT_KEY: &[u8] = b"PCXfaLayout";
/// Private key on generated push buttons whose template had a click script.
pub const CLICK_KEY: &[u8] = b"PCXfaClick";
/// Private key on generated date fields (the forms layer reads it, see `af::Field::xfa_date`).
pub const DATE_KEY: &[u8] = b"PCXfaDate";
/// Private key on the fields generated to name a signature field by its SOM path.
pub const NODE_KEY: &[u8] = b"PCXfaNode";
/// Private key on a push button generated for an XFA image field (the forms layer reads it).
pub const IMAGE_FIELD_KEY: &[u8] = b"PCXfaImage";
/// Private key on the optional content groups a layout made for screen-only and print-only parts.
pub const RELEVANT_KEY: &[u8] = b"PCXfaRelevant";
/// Private key on the AcroForm holding what a form's scripts changed in its template.
pub const OVERRIDES_KEY: &[u8] = b"PCXfaOverrides";
/// Private key on generated choice fields (their items' export values).
const ITEMS_KEY: &[u8] = b"PCItems";

/// The values the screen-only and print-only groups carry under [`RELEVANT_KEY`].
const GROUPS: [&str; 2] = ["Screen", "Print"];

/// Most optional content groups looked at for an earlier layout's.
const MAX_GROUPS_SEARCHED: usize = 10_000;

/// Most field dictionaries walked for their private keys.
const MAX_STRIP_FIELDS: usize = 1_000_000;

/// Most packet names a strip keeps for its report, and most bytes of them in all.
pub const MAX_NAMES_KEPT: usize = 64;
pub const MAX_NAME_BYTES: usize = 4096;

/// Most bytes of one stored layout warning read.
const MAX_WARNING_BYTES: usize = 512;

/// Most warnings read back from an earlier layout's mark.
const MAX_LAYOUT_WARNINGS: usize = 100;

/// What a document's XFA entry says, from its dictionaries alone (no packet decoded).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct XfaShape {
    /// `/NeedsRendering true`: the form expects to be laid out from the template.
    pub needs_rendering: bool,
    /// The document has fields the app shows and fills: the AcroForm's own, or widgets adopted
    /// from the page annotations ([`crate::fields`]). For telling what kind of form it is, not
    /// whether its XFA may go: adopted widgets alone never decide that.
    pub has_fields: bool,
    /// The AcroForm's own `/Fields` array lists fields.
    pub own_fields: bool,
    /// PdfCraft laid the form out in an earlier version (the layout mark is there).
    pub laid_out: bool,
}

/// The document's XFA entry, if any, without decoding a packet (the fields are read as the form
/// overlay reads them, and that reading is cached).
pub fn xfa_shape(doc: &Document) -> Option<XfaShape> {
    let root = doc.root()?;
    let catalog = doc.get(root);
    let catalog = catalog.as_dict()?;
    let acro = doc.resolve(catalog.get(b"AcroForm")?);
    let acro = acro.as_dict()?;
    acro.get(b"XFA")?;
    let bool_of = |v: Option<&Object>| matches!(v.map(|v| doc.resolve(v)).as_deref(), Some(Object::Bool(true)));
    let needs_rendering = bool_of(catalog.get(b"NeedsRendering")) || bool_of(acro.get(b"NeedsRendering"));
    let has_fields = !crate::fields(doc).is_empty();
    let own_fields = acro.get(b"Fields").map(|f| doc.resolve(f)).and_then(|f| f.as_array().map(|a| !a.is_empty())).unwrap_or(false);
    // A saved layout's mark is a dictionary, as the layout wrote it; anything else (null, a
    // number) is not one.
    let laid_out = acro.get(LAYOUT_KEY).is_some_and(|m| doc.resolve(m).as_dict().is_some());
    Some(XfaShape { needs_rendering, has_fields, own_fields, laid_out })
}

/// What a strip says of the form's data: it went with the packets, whatever it held. mPDF does
/// not read the data, so it cannot say which values differed from the fields.
pub const XFA_DATA_GONE: &str = "The form's XFA data is gone with them: any values in it that differed from the visible fields are lost";

/// What [`strip`] took out, for the user to be told.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stripped {
    /// The packets removed, by name (`template`, `datasets`, `config`, …; `xdp` for a form
    /// given as one stream): at most [`MAX_NAMES_KEPT`] names and [`MAX_NAME_BYTES`] bytes of
    /// them, the rest counted in `more_packets`.
    pub packets: Vec<String>,
    /// Named packets removed past what `packets` keeps.
    pub more_packets: usize,
    /// Buttons whose click ran an XFA script, and image fields an earlier layout made: they do
    /// nothing from now on.
    pub script_buttons: usize,
    pub image_fields: usize,
    /// What an earlier layout left out (pictures, rows past the cap), now for good.
    pub layout_warnings: Vec<String>,
    /// Reader usage rights (`/Perms /UR3`) were removed: changing the form voids them anyway.
    pub usage_rights: bool,
    /// Private keys removed from field dictionaries (`/PCSom`, `/PCXfaClick`, …).
    pub field_keys: usize,
    /// The `/XFA` entry was taken out, and the form's XFA data with it, whether or not its
    /// packets had names ([`Stripped::packets`] lists only the named ones).
    pub xfa_removed: bool,
}

impl Stripped {
    /// What was dropped, as lines for the user (empty when nothing worth saying).
    pub fn notes(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.xfa_removed {
            out.push(if self.packets.is_empty() {
                "The XFA was taken out of the form: its packets are gone from the saved file".to_string()
            } else {
                let more = if self.more_packets > 0 { format!(" and {} more", self.more_packets) } else { String::new() };
                format!("The XFA was taken out of the form: its {}{more} packet(s) are gone from the saved file", self.packets.join(", "))
            });
            out.push(XFA_DATA_GONE.into());
        }
        if self.script_buttons + self.image_fields > 0 {
            out.push(format!("{} button(s) that ran XFA scripts and {} image field(s) do nothing now", self.script_buttons, self.image_fields));
        }
        for w in &self.layout_warnings {
            out.push(format!("Kept as laid out: {w}"));
        }
        if self.usage_rights {
            out.push("Adobe Reader extended features were removed (changing the form voids them)".into());
        }
        out
    }
}

/// Take the XFA out of a document, leaving what every viewer shows: the pages and, when the
/// fields were kept, an ordinary AcroForm. The packets (template, data and all),
/// `/NeedsRendering`, an earlier layout's mark and overrides, and Reader usage rights go, and the
/// fields lose the private keys an earlier PdfCraft gave them. A flattened form (no fields left)
/// becomes a plain PDF; one with its fields becomes a static form that Adobe's viewers no longer
/// lay out. The caller decides whether the form is one to strip (the engine's `xfa_strip`). A
/// document without XFA is left as it is.
pub fn strip(doc: &mut Document) -> Result<Stripped, CosError> {
    let mut out = Stripped::default();
    let Some(root) = doc.root() else { return Ok(out) };
    let Some(mut catalog) = doc.get(root).as_dict().cloned() else { return Ok(out) };
    let Some(acro_obj) = catalog.get(b"AcroForm").cloned() else { return Ok(out) };
    let Some(mut acro) = doc.resolve(&acro_obj).as_dict().cloned() else { return Ok(out) };
    let Some(xfa) = acro.get(b"XFA").cloned() else { return Ok(out) };
    out.layout_warnings = layout_warnings(doc, &acro);
    out.xfa_removed = true;
    // The streams to free, one reference each, and the packet names for the report, bounded:
    // at most MAX_NAMES_KEPT of them and MAX_NAME_BYTES in all, the rest only counted.
    let mut streams: Vec<ObjRef> = Vec::new();
    let mut name_bytes = 0usize;
    walk_packets(doc, &xfa, |name, entry| {
        if let Some(name) = name {
            let fits = out.packets.len() < MAX_NAMES_KEPT && name_bytes.saturating_add(name.len()) <= MAX_NAME_BYTES;
            if fits {
                name_bytes += name.len();
                out.packets.push(PdfString::literal(name.to_vec()).to_text());
            } else {
                out.more_packets += 1;
            }
        }
        streams.extend(entry.and_then(Object::as_ref));
        true
    });
    for key in [b"XFA".as_slice(), b"NeedsRendering", LAYOUT_KEY, OVERRIDES_KEY] {
        acro.remove(key);
    }
    // The private keys on every field and widget, down the tree (each dictionary once).
    let fields = acro.get(b"Fields").map(|f| doc.resolve(f)).and_then(|f| f.as_array().cloned()).unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    let mut todo: Vec<ObjRef> = Vec::new();
    let mut kids_seen = std::collections::HashSet::new();
    for r in fields.iter().filter_map(Object::as_ref) {
        if seen.insert(r) && seen.len() <= MAX_STRIP_FIELDS {
            todo.push(r);
        }
    }
    while let Some(r) = todo.pop() {
        let Some(d) = doc.get(r).as_dict().cloned() else { continue };
        if d.contains(CLICK_KEY) {
            out.script_buttons += 1;
        }
        if d.contains(IMAGE_FIELD_KEY) {
            out.image_fields += 1;
        }
        let private: Vec<Vec<u8>> =
            [SOM_KEY, CLICK_KEY, IMAGE_FIELD_KEY, DATE_KEY, NODE_KEY, ITEMS_KEY].iter().filter(|k| d.contains(k)).map(|k| k.to_vec()).collect();
        if !private.is_empty() {
            out.field_keys += private.len();
            doc.update_dict(r, |d| {
                for k in &private {
                    d.remove(k);
                }
            })?;
        }
        // An indirect /Kids array several fields share is read once: its entries are already queued.
        let shared_seen = d.get(b"Kids").and_then(Object::as_ref).is_some_and(|k| !kids_seen.insert(k));
        if !shared_seen && let Some(kids) = d.get(b"Kids").map(|k| doc.resolve(k)).and_then(|k| k.as_array().cloned()) {
            for k in kids.iter().filter_map(Object::as_ref) {
                if seen.insert(k) && seen.len() <= MAX_STRIP_FIELDS {
                    todo.push(k);
                }
            }
        }
    }
    match acro_obj.as_ref() {
        Some(r) => doc.set(r, Object::Dict(acro)),
        None => catalog.set(b"AcroForm".to_vec(), Object::Dict(acro)),
    }
    catalog.remove(b"NeedsRendering");
    // The screen-only and print-only layers stay, as the pages use them; only their key goes.
    for r in earlier_groups(doc, &catalog) {
        doc.update_dict(r, |d| {
            d.remove(RELEVANT_KEY);
        })?;
    }
    out.usage_rights = drop_usage_rights(doc, &mut catalog);
    doc.set(root, Object::Dict(catalog));
    // The packet streams are referenced from nowhere else: freed, so an incremental save
    // doesn't carry an unreachable copy of the data.
    for r in streams {
        doc.free(r);
    }
    doc.require_full_save();
    Ok(out)
}

/// Walk the packets of an `/XFA` entry in order, without collecting them: `visit` gets each
/// packet's name as stored bytes (resolved when the file stores it as an indirect string; `xdp`
/// for a form given as one stream; `None` for a stream without a name before it) and its entry as
/// stored (usually a reference to the packet's stream), and returns whether to go on. Nothing is
/// copied: one long indirect name that many entries share costs nothing per entry.
fn walk_packets(doc: &Document, xfa: &Object, mut visit: impl FnMut(Option<&[u8]>, Option<&Object>) -> bool) {
    match &*doc.resolve(xfa) {
        Object::Array(items) => {
            let mut i = 0;
            while i < items.len() {
                let name_obj = items.get(i).map(|n| doc.resolve(n));
                let name = name_obj.as_deref().and_then(Object::as_string).map(|s| s.bytes.as_slice());
                let (entry, step) = if name.is_some() { (items.get(i + 1), 2) } else { (items.get(i), 1) };
                if !visit(name, entry) {
                    return;
                }
                i += step;
            }
        }
        // One XML Data Package holding every packet.
        Object::Stream(_) => {
            visit(Some(b"xdp"), Some(xfa));
        }
        _ => {}
    }
}

/// The entry of the first packet of an `/XFA` entry named `name` (its name resolved when stored
/// indirectly, compared as bytes; `xdp` is the one stream of a form given as one), stopping there.
pub fn xfa_packet(doc: &Document, xfa: &Object, name: &[u8]) -> Option<Object> {
    let mut found = None;
    walk_packets(doc, xfa, |n, entry| {
        if n == Some(name) {
            found = entry.cloned();
            return false;
        }
        true
    });
    found
}

/// The warnings an earlier PdfCraft layout recorded in its mark on the AcroForm (what it left
/// out: pictures, rows past a cap), at most [`MAX_LAYOUT_WARNINGS`]. Only the mark is read.
pub fn stored_layout_warnings(doc: &Document) -> Vec<String> {
    let Some(root) = doc.root() else { return Vec::new() };
    let catalog = doc.get(root);
    let Some(acro) = catalog.as_dict().and_then(|c| c.get(b"AcroForm")).map(|a| doc.resolve(a)) else { return Vec::new() };
    acro.as_dict().map(|acro| layout_warnings(doc, acro)).unwrap_or_default()
}

/// The warnings an earlier layout recorded in its mark on the AcroForm, if any.
fn layout_warnings(doc: &Document, acro: &Dict) -> Vec<String> {
    let Some(mark) = acro.get(LAYOUT_KEY).map(|m| doc.resolve(m)) else { return Vec::new() };
    let Some(mark) = mark.as_dict() else { return Vec::new() };
    let Some(list) = mark.get(b"Warnings").map(|w| doc.resolve(w)) else { return Vec::new() };
    let Some(list) = list.as_array() else { return Vec::new() };
    // Each warning read from at most MAX_WARNING_BYTES of its string: a file can make one long
    // string many warnings share.
    list.iter()
        .filter_map(|w| {
            let w = doc.resolve(w);
            let s = w.as_string()?;
            Some(PdfString::literal(s.bytes.get(..s.bytes.len().min(MAX_WARNING_BYTES)).unwrap_or_default().to_vec()).to_text())
        })
        .take(MAX_LAYOUT_WARNINGS)
        .collect()
}

/// The screen-only and print-only groups an earlier layout of the form made ([`RELEVANT_KEY`]),
/// found among the document's optional content groups.
fn earlier_groups(doc: &Document, catalog: &Dict) -> Vec<ObjRef> {
    let ocgs = catalog
        .get(b"OCProperties")
        .map(|p| doc.resolve(p))
        .and_then(|p| p.as_dict().and_then(|p| p.get(b"OCGs").map(|o| doc.resolve(o))))
        .and_then(|o| o.as_array().cloned())
        .unwrap_or_default();
    ocgs.iter()
        .filter_map(Object::as_ref)
        .take(MAX_GROUPS_SEARCHED)
        .filter(|r| doc.get(*r).as_dict().and_then(|d| d.name(RELEVANT_KEY).map(|k| GROUPS.iter().any(|g| g.as_bytes() == k))).unwrap_or(false))
        .collect()
}

/// Take the usage rights (`/Perms /UR3`, or the older `/UR`) off a catalog, keeping the rest of
/// `/Perms` (a certification's `/DocMDP`). They are signed over the form as it was: once its
/// pages or fields change they are void, and a viewer may lock every field of a form whose usage
/// rights are void, so they go, and the caller says so. Whether there were any.
fn drop_usage_rights(doc: &mut Document, catalog: &mut Dict) -> bool {
    let Some(entry) = catalog.get(b"Perms").cloned() else { return false };
    let Some(mut perms) = doc.resolve(&entry).as_dict().cloned() else { return false };
    if !perms.contains(b"UR3") && !perms.contains(b"UR") {
        return false;
    }
    perms.remove(b"UR3");
    perms.remove(b"UR");
    match entry.as_ref() {
        _ if perms.is_empty() => {
            catalog.remove(b"Perms");
        }
        Some(r) => doc.set(r, Object::Dict(perms)),
        None => catalog.set(b"Perms".to_vec(), Object::Dict(perms)),
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfcraft_cos::{PdfString, Stream};

    /// A document whose AcroForm is `acro` (and `catalog_extra` set on the catalog).
    fn with_acroform(doc: &mut Document, acro: Dict, catalog_extra: &[(&[u8], Object)]) {
        let root = doc.root().unwrap();
        let mut catalog = doc.get(root).as_dict().cloned().unwrap();
        catalog.set(b"AcroForm".to_vec(), Object::Dict(acro));
        for (k, v) in catalog_extra {
            catalog.set(k.to_vec(), v.clone());
        }
        doc.set(root, Object::Dict(catalog));
    }

    fn acroform(doc: &Document) -> Dict {
        let root = doc.root().unwrap();
        let catalog = doc.get(root).as_dict().cloned().unwrap();
        doc.resolve(catalog.get(b"AcroForm").unwrap()).as_dict().cloned().unwrap()
    }

    /// Many packet entries named by one long indirect string: finding `config` stops at it
    /// without copying the names before it, and the strip's report keeps at most
    /// MAX_NAMES_KEPT names and MAX_NAME_BYTES bytes of them, counting the rest.
    #[test]
    fn many_entries_sharing_one_long_name_keep_the_report_bounded() {
        let mut doc = Document::new_empty();
        let long = doc.add(Object::String(PdfString::literal(vec![b'n'; 100_000])));
        let stream = doc.add(Object::Stream(Stream::from_raw(Dict::new(), b"<x/>".to_vec())));
        let config = doc.add(Object::Stream(Stream::from_raw(Dict::new(), b"<config/>".to_vec())));
        let short = doc.add(Object::String(PdfString::literal(b"datasets".to_vec())));
        let mut items = Vec::new();
        for _ in 0..10_000 {
            items.push(Object::Ref(long));
            items.push(Object::Ref(stream));
        }
        for _ in 0..100 {
            items.push(Object::Ref(short));
            items.push(Object::Ref(stream));
        }
        items.push(Object::String(PdfString::literal(b"config".to_vec())));
        items.push(Object::Ref(config));
        let mut acro = Dict::new();
        acro.set(b"XFA".to_vec(), Object::Array(items));
        with_acroform(&mut doc, acro, &[]);
        let xfa = acroform(&doc).get(b"XFA").cloned().unwrap();
        assert_eq!(xfa_packet(&doc, &xfa, b"config"), Some(Object::Ref(config)));
        let out = strip(&mut doc).unwrap();
        let kept: usize = out.packets.iter().map(String::len).sum();
        assert!(out.packets.len() <= MAX_NAMES_KEPT && kept <= MAX_NAME_BYTES, "{} names, {kept} bytes", out.packets.len());
        assert_eq!(out.packets.len() + out.more_packets, 10_101, "every named packet is kept or counted");
        assert!(out.notes().iter().any(|n| n.contains(" more packet(s) are gone")), "{:?}", out.notes().first());
    }

    #[test]
    fn fields_sharing_a_kids_array_still_lose_their_private_keys_once() {
        let mut doc = Document::new_empty();
        let mut kid = Dict::new();
        kid.set(CLICK_KEY.to_vec(), Object::Int(1));
        let kid = doc.add(Object::Dict(kid));
        let kids = doc.add(Object::Array(vec![Object::Ref(kid)]));
        let parents: Vec<Object> = (0..3)
            .map(|_| {
                let mut p = Dict::new();
                p.set(b"Kids".to_vec(), Object::Ref(kids));
                Object::Ref(doc.add(Object::Dict(p)))
            })
            .collect();
        let mut acro = Dict::new();
        acro.set(b"XFA".to_vec(), Object::Array(Vec::new()));
        acro.set(b"Fields".to_vec(), Object::Array(parents));
        with_acroform(&mut doc, acro, &[]);
        let out = strip(&mut doc).unwrap();
        assert_eq!(out.script_buttons, 1);
        assert!(!doc.get(kid).as_dict().unwrap().contains(CLICK_KEY));
    }

    #[test]
    fn strip_takes_the_packets_marks_and_usage_rights_out_and_keeps_the_fields() {
        let mut doc = Document::new_empty();
        let template = doc.add(Object::Stream(Stream::from_raw(Dict::new(), b"<template/>".to_vec())));
        let datasets = doc.add(Object::Stream(Stream::from_raw(Dict::new(), b"<xfa:datasets/>".to_vec())));
        let mut field = Dict::new();
        field.set(b"T".to_vec(), Object::String(PdfString::text("name")));
        field.set(b"FT".to_vec(), Object::Name(b"Tx".to_vec()));
        field.set(SOM_KEY.to_vec(), Object::String(PdfString::text("form1[0].name[0]")));
        field.set(DATE_KEY.to_vec(), Object::Bool(true));
        let field = doc.add(Object::Dict(field));
        let mut mark = Dict::new();
        mark.set(b"Warnings".to_vec(), Object::Array(vec![Object::String(PdfString::text("a picture was left out"))]));
        let mut acro = Dict::new();
        acro.set(
            b"XFA".to_vec(),
            Object::Array(vec![
                Object::String(PdfString::text("template")),
                Object::Ref(template),
                Object::String(PdfString::text("datasets")),
                Object::Ref(datasets),
            ]),
        );
        acro.set(b"Fields".to_vec(), Object::Array(vec![Object::Ref(field)]));
        acro.set(LAYOUT_KEY.to_vec(), Object::Dict(mark));
        let mut group = Dict::new();
        group.set(b"Type".to_vec(), Object::Name(b"OCG".to_vec()));
        group.set(RELEVANT_KEY.to_vec(), Object::Name(b"Screen".to_vec()));
        let group = doc.add(Object::Dict(group));
        let mut oc = Dict::new();
        oc.set(b"OCGs".to_vec(), Object::Array(vec![Object::Ref(group)]));
        let mut perms = Dict::new();
        perms.set(b"UR3".to_vec(), Object::Dict(Dict::new()));
        with_acroform(
            &mut doc,
            acro,
            &[(b"NeedsRendering", Object::Bool(true)), (b"OCProperties", Object::Dict(oc)), (b"Perms", Object::Dict(perms))],
        );
        let shape = xfa_shape(&doc).unwrap();
        assert!(shape.laid_out && shape.has_fields && shape.own_fields && shape.needs_rendering, "{shape:?}");

        let out = strip(&mut doc).unwrap();
        assert_eq!(out.packets, ["template", "datasets"]);
        assert_eq!(out.layout_warnings, ["a picture was left out"]);
        assert_eq!(out.field_keys, 2);
        assert!(out.usage_rights);
        assert!(out.notes().iter().any(|n| n.contains("template, datasets")), "{:?}", out.notes());

        let acro = acroform(&doc);
        assert!(acro.get(b"XFA").is_none() && acro.get(LAYOUT_KEY).is_none());
        assert_eq!(acro.get(b"Fields").and_then(|f| f.as_array()).map(Vec::len), Some(1), "the field stays");
        let catalog = doc.get(doc.root().unwrap()).as_dict().cloned().unwrap();
        assert!(catalog.get(b"NeedsRendering").is_none() && catalog.get(b"Perms").is_none());
        let field = doc.get(field).as_dict().cloned().unwrap();
        assert!(!field.contains(SOM_KEY) && !field.contains(DATE_KEY) && field.contains(b"T"));
        assert!(!doc.get(group).as_dict().unwrap().contains(RELEVANT_KEY), "the layer stays, its key goes");
        assert!(matches!(&*doc.get(template), Object::Null), "the packet streams are freed");
        assert!(xfa_shape(&doc).is_none());
    }

    #[test]
    fn a_form_given_as_one_stream_loses_it_and_a_document_without_xfa_is_left_alone() {
        let mut doc = Document::new_empty();
        let xdp = doc.add(Object::Stream(Stream::from_raw(Dict::new(), b"<xdp:xdp><template/></xdp:xdp>".to_vec())));
        let mut acro = Dict::new();
        acro.set(b"XFA".to_vec(), Object::Ref(xdp));
        with_acroform(&mut doc, acro, &[]);
        let shape = xfa_shape(&doc).unwrap();
        assert!(!shape.own_fields && !shape.has_fields && !shape.laid_out, "no fields and no layout: only placeholders: {shape:?}");
        assert_eq!(strip(&mut doc).unwrap().packets, ["xdp"]);
        assert!(xfa_shape(&doc).is_none());

        let mut plain = Document::new_empty();
        assert_eq!(strip(&mut plain).unwrap(), Stripped::default());
        assert!(xfa_shape(&plain).is_none());
    }

    #[test]
    fn a_certification_stays_when_the_usage_rights_go() {
        let mut doc = Document::new_empty();
        let mut acro = Dict::new();
        acro.set(b"XFA".to_vec(), Object::Array(Vec::new()));
        let mut perms = Dict::new();
        perms.set(b"UR3".to_vec(), Object::Dict(Dict::new()));
        perms.set(b"DocMDP".to_vec(), Object::Dict(Dict::new()));
        with_acroform(&mut doc, acro, &[(b"Perms", Object::Dict(perms))]);
        assert!(strip(&mut doc).unwrap().usage_rights);
        let catalog = doc.get(doc.root().unwrap()).as_dict().cloned().unwrap();
        let perms = catalog.get(b"Perms").and_then(|p| p.as_dict()).cloned().unwrap();
        assert!(perms.contains(b"DocMDP") && !perms.contains(b"UR3"));
    }
}
