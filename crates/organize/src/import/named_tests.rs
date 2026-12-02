//! What copied pages say about fields by name (actions that name a field by text) and in
//! which order copied fields calculate (`/AcroForm /CO`), however the pages are copied: a page
//! spawned from a template, a duplicate, pages of another document, a combine, an extract.

use std::sync::Arc;

use pdfcraft_cos::{Document, ObjRef, Object, SaveOptions, write_full};

use crate::{FieldConflicts, Run, combine_grouped, duplicate_pages, extract_pages, import_pages, import_pages_with, pages, spawn_template};

fn build(bodies: &[&str]) -> Document {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, b) in bodies.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{b}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", bodies.len() + 1).as_bytes());
    for o in offsets {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", bodies.len() + 1).as_bytes());
    Document::open(Arc::new(out)).expect("opens")
}

fn reopen(doc: &Document) -> Document {
    let bytes = write_full(doc, &SaveOptions::default()).expect("writes");
    Document::open(Arc::new(bytes)).expect("reopens")
}

fn full_name(doc: &Document, node: ObjRef) -> String {
    let mut parts = Vec::new();
    let mut at = Some(node);
    while let Some(r) = at {
        let d = doc.get(r).as_dict().cloned().unwrap_or_default();
        if let Some(t) = d.get(b"T").and_then(|t| doc.resolve(t).as_string().map(|s| s.to_text())) {
            parts.push(t);
        }
        at = d.reference(b"Parent");
    }
    parts.reverse();
    parts.join(".")
}

/// What `path` leads to from `from`, each step a dictionary key or (a number) an array index.
fn at(doc: &Document, from: &Object, path: &[&str]) -> Object {
    let mut value = doc.resolve(from).as_ref().clone();
    for step in path {
        let next = match step.parse::<usize>() {
            Ok(index) => value.as_array().and_then(|a| a.get(index)).cloned(),
            Err(_) => value.as_dict().and_then(|d| d.get(step.as_bytes())).cloned(),
        };
        let next = next.unwrap_or_else(|| panic!("no {step} of {path:?} in {value:?}"));
        value = doc.resolve(&next).as_ref().clone();
    }
    value
}

/// What the value at `path` from `from` names, one entry or a list of them, in order: a text
/// as `(text)`, however it is encoded and wherever it is held, and a reference to a field as
/// `<its full name>` (a widget's is its field's).
fn said(doc: &Document, from: &Object, path: &[&str]) -> Vec<String> {
    let (last, before) = path.split_last().expect("a path");
    let holder = at(doc, from, before);
    let value = holder.as_dict().and_then(|d| d.get(last.as_bytes())).cloned().unwrap_or_else(|| panic!("no {last} in {holder:?}"));
    let entries = match doc.resolve(&value).as_ref() {
        Object::Array(entries) => entries.clone(),
        _ => vec![value],
    };
    entries
        .iter()
        .map(|entry| match (entry, doc.resolve(entry).as_ref()) {
            (_, Object::String(text)) => format!("({})", text.to_text()),
            (Object::Ref(field), Object::Dict(_)) => format!("<{}>", full_name(doc, *field)),
            other => panic!("{path:?} holds {other:?}"),
        })
        .collect()
}

fn annots(doc: &Document, page: usize) -> Vec<Object> {
    let page = Object::Ref(pages(doc).unwrap()[page].obj);
    at(doc, &page, &["Annots"]).as_array().cloned().expect("annotations")
}

/// The form's calculation order: each entry that is a field by its full name, one that
/// leads to no object as `nothing` (a full save writes `null` for it), any other as written.
fn order(doc: &Document) -> Vec<String> {
    let catalog = Object::Ref(doc.root().expect("a catalog"));
    let form = at(doc, &catalog, &["AcroForm"]);
    let Some(listed) = form.as_dict().and_then(|f| f.get(b"CO")).map(|order| doc.resolve(order).as_ref().clone()) else { return Vec::new() };
    let listed = listed.as_array().cloned().unwrap_or_else(|| panic!("/CO is {listed:?}"));
    let entry = |entry: &Object| match entry.as_ref().filter(|field| doc.get(*field).as_dict().is_some_and(|d| d.contains(b"T"))) {
        Some(field) => full_name(doc, field),
        None if matches!(doc.resolve(entry).as_ref(), Object::Null) => "nothing".to_owned(),
        None => "no field".to_owned(),
    };
    listed.iter().map(entry).collect()
}

/// The top-level fields the form lists, by name, in order.
fn listed(doc: &Document) -> Vec<String> {
    let catalog = Object::Ref(doc.root().expect("a catalog"));
    at(doc, &catalog, &["AcroForm", "Fields"]).as_array().into_iter().flatten().filter_map(Object::as_ref).map(|r| full_name(doc, r)).collect()
}

/// One page with the field `Other`, and a hidden template `T` whose page holds `Extra` (its
/// own widget), `Group.Item` (a field with a widget below it), the button `Go` and two
/// signature fields, and names its fields by text every way a PDF can: in a reset action
/// among references, in PDFDocEncoding and in UTF-16, written in the list and held in an
/// object of its own; in a submit action's list held in an object of its own; in what a Hide
/// action hides, one name and a list; in a list of fields to leave out; in the button's `/AA`
/// and the page's; in a signature field's `/Lock`, with and without its `/Type`, written in
/// the field and held in an object of its own. The script names `Extra` in its text.
fn texting() -> Document {
    build(&[
        "<< /Type /Catalog /Pages 2 0 R /Names << /Templates << /Names [(T) 4 0 R] >> >> /AcroForm << /Fields [5 0 R 6 0 R 9 0 R 13 0 R 15 0 R 17 0 R] >> >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R /Annots [13 0 R] >>",
        "<< /Type /Template /MediaBox [0 0 200 300] /Annots [5 0 R 8 0 R 9 0 R 10 0 R 15 0 R 17 0 R] \
         /AA << /O << /S /ResetForm /Flags 1 /Fields [(Go) (Other)] >> >> >>",
        "<< /FT /Tx /T (Extra) /Subtype /Widget /Rect [20 100 180 120] /P 4 0 R >>",
        "<< /T (Group) /Kids [7 0 R] >>",
        "<< /FT /Tx /T (Item) /Parent 6 0 R /Kids [8 0 R] >>",
        "<< /Type /Annot /Subtype /Widget /Parent 7 0 R /Rect [20 130 180 150] /P 4 0 R >>",
        "<< /FT /Btn /Ff 65536 /T (Go) /Subtype /Widget /Rect [20 200 180 220] /P 4 0 R \
         /A << /S /ResetForm /Fields [(Extra) 7 0 R (Group) (Other) <FEFF00450078007400720061> 14 0 R] \
         /Next << /S /SubmitForm /F (x) /Fields 11 0 R \
         /Next << /S /Hide /T (Group.Item) \
         /Next << /S /Hide /T [(Extra) 5 0 R] \
         /Next << /S /JavaScript /JS (this.getField\\(\"Extra\"\\).value = 1;) >> >> >> >> >> \
         /AA << /U << /S /ResetForm /Fields [(Group.Item)] >> >> >>",
        "<< /Type /Annot /Subtype /Link /Rect [10 10 50 30] /A 12 0 R >>",
        "[(Extra) (Group.Item) (Nobody)]",
        "<< /S /Hide /T 14 0 R >>",
        "<< /FT /Tx /T (Other) /Subtype /Widget /Rect [20 100 180 120] /P 3 0 R >>",
        "(Extra)",
        "<< /FT /Sig /T (Sign) /Subtype /Widget /Rect [20 230 180 250] /P 4 0 R /Lock 16 0 R >>",
        "<< /Action /Include /Fields [(Extra) (Other)] >>",
        "<< /FT /Sig /T (Twice) /Subtype /Widget /Rect [20 260 180 280] /P 4 0 R /Lock << /Type /SigFieldLock /Action /Exclude /Fields [(Group)] >> >>",
    ])
}

/// The field a widget on a page belongs to.
fn field_of(doc: &Document, widget: &Object) -> Object {
    let widget = widget.as_ref().expect("a widget");
    let d = doc.get(widget).as_dict().cloned().expect("a dictionary");
    if d.contains(b"T") { Object::Ref(widget) } else { Object::Ref(d.reference(b"Parent").expect("a field above the widget")) }
}

/// What the copy of [`texting`]'s page at page `copy` says, with its fields under `prefix`.
fn assert_the_copy_names_its_own(doc: &Document, copy: usize, prefix: &str) {
    let page = Object::Ref(pages(doc).unwrap()[copy].obj);
    let annots = annots(doc, copy);
    let (button, link) = (&annots[2], &annots[3]);
    let own = |names: &[&str]| -> Vec<String> {
        names
            .iter()
            .map(|name| match name.strip_prefix('+') {
                Some(text) => format!("({prefix}{text})"),
                None => (*name).to_owned(),
            })
            .collect()
    };
    let item = format!("<{prefix}Group.Item>");
    // Each name of a copied field is the copy's name, in whatever encoding it was written
    // and wherever it was held; the field on the other page keeps its own.
    assert_eq!(said(doc, button, &["A", "Fields"]), own(&["+Extra", &item, "+Group", "(Other)", "+Extra", "+Extra"]));
    assert_eq!(said(doc, button, &["A", "Next", "Fields"]), own(&["+Extra", "+Group.Item", "(Nobody)"]));
    assert_eq!(said(doc, button, &["A", "Next", "Next", "T"]), own(&["+Group.Item"]));
    let extra = format!("<{prefix}Extra>");
    assert_eq!(said(doc, button, &["A", "Next", "Next", "Next", "T"]), own(&["+Extra", &extra]));
    assert_eq!(said(doc, button, &["AA", "U", "Fields"]), own(&["+Group.Item"]));
    // The fields to leave out are the copy's own, as the template leaves out its own.
    assert_eq!(said(doc, &page, &["AA", "O", "Fields"]), own(&["+Go", "(Other)"]));
    assert_eq!(at(doc, &page, &["AA", "O", "Flags"]), Object::Int(1));
    assert_eq!(said(doc, link, &["A", "T"]), own(&["+Extra"]));
    assert_eq!(said(doc, &field_of(doc, &annots[4]), &["Lock", "Fields"]), own(&["+Extra", "(Other)"]));
    assert_eq!(said(doc, &field_of(doc, &annots[5]), &["Lock", "Fields"]), own(&["+Group"]));
    // A script is copied as it is written.
    let script = at(doc, button, &["A", "Next", "Next", "Next", "Next", "JS"]);
    assert_eq!(script.as_string().map(|s| s.to_text()).as_deref(), Some("this.getField(\"Extra\").value = 1;"));
    // Every renamed name is a field the form has.
    let fields = super::fields::field_names(doc);
    for name in ["Extra", "Group", "Group.Item", "Go"] {
        assert!(fields.values().any(|field| *field == format!("{prefix}{name}")), "{prefix}{name} is a field: {fields:?}");
    }
}

/// A page spawned with renaming names its own fields in the actions that name fields by
/// text. They named `Extra`, which is the template's field: the copy's Reset button cleared
/// what was typed on the template's page and left its own page as it was.
#[test]
fn a_spawned_page_with_fields_of_its_own_names_them_by_text() {
    let mut doc = texting();
    assert_eq!(spawn_template(&mut doc, "T", 1, true), Ok(1));
    assert_the_copy_names_its_own(&reopen(&doc), 1, "P1.T.");
    assert_the_copy_names_its_own(&doc, 1, "P1.T.");
    // The template says what it said.
    let template = Object::Ref(ObjRef::new(4, 0));
    let button = Object::Ref(ObjRef::new(9, 0));
    assert_eq!(said(&doc, &button, &["A", "Fields"]), ["(Extra)", "<Group.Item>", "(Group)", "(Other)", "(Extra)", "(Extra)"]);
    assert_eq!(said(&doc, &button, &["A", "Next", "Fields"]), ["(Extra)", "(Group.Item)", "(Nobody)"]);
    assert_eq!(said(&doc, &button, &["A", "Next", "Next", "T"]), ["(Group.Item)"]);
    assert_eq!(said(&doc, &template, &["AA", "O", "Fields"]), ["(Go)", "(Other)"]);
    assert_eq!(said(&doc, &Object::Ref(ObjRef::new(15, 0)), &["Lock", "Fields"]), ["(Extra)", "(Other)"]);
    // A second copy at the same page, whose `P1` is taken, names the fields it was given.
    assert_eq!(spawn_template(&mut doc, "T", 1, true), Ok(1));
    assert_the_copy_names_its_own(&reopen(&doc), 1, "P1-1.T.");
    assert_the_copy_names_its_own(&doc, 2, "P1.T.");
}

/// Without renaming the copy shares the template's fields, whose names stay: so does every
/// text that names one.
#[test]
fn a_spawned_page_that_shares_its_fields_keeps_their_names() {
    let mut doc = texting();
    assert_eq!(spawn_template(&mut doc, "T", 1, false), Ok(1));
    let button = &annots(&doc, 1)[2];
    assert_eq!(said(&doc, button, &["A", "Fields"]), ["(Extra)", "<Group.Item>", "(Group)", "(Other)", "(Extra)", "(Extra)"]);
    assert_eq!(said(&doc, button, &["A", "Next", "Fields"]), ["(Extra)", "(Group.Item)", "(Nobody)"]);
    assert_eq!(said(&doc, button, &["AA", "U", "Fields"]), ["(Group.Item)"]);
    // And a duplicate's fields are the original's by name.
    let mut doc = texting();
    crate::set_template_hidden(&mut doc, "T", false).unwrap();
    duplicate_pages(&mut doc, &[1], None).unwrap();
    let button = &annots(&doc, 2)[2];
    assert_eq!(said(&doc, button, &["A", "Fields"]), ["(Extra)", "<Group.Item>", "(Group)", "(Other)", "(Extra)", "(Extra)"]);
}

/// A file of two pages. Page 1 holds `Left`; page 2 holds `Extra`, `Group.Item`, two fields
/// both named `Twin`, and the button `Go`, whose actions name fields by text: the page's own,
/// the one on page 1, and one no field has.
fn two_pages() -> Document {
    build(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R 6 0 R 9 0 R 10 0 R 11 0 R 12 0 R] >> >>",
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R /Annots [10 0 R] >>",
        "<< /Type /Page /Parent 2 0 R /Annots [5 0 R 8 0 R 9 0 R 11 0 R 12 0 R] /AA << /O << /S /ResetForm /Fields [(Left)] /Next << /S /Hide /T (Extra) >> >> >> >>",
        "<< /FT /Tx /T (Extra) /Subtype /Widget /Rect [20 100 180 120] /P 4 0 R >>",
        "<< /T (Group) /Kids [7 0 R] >>",
        "<< /FT /Tx /T (Item) /Parent 6 0 R /Kids [8 0 R] >>",
        "<< /Type /Annot /Subtype /Widget /Parent 7 0 R /Rect [20 130 180 150] /P 4 0 R >>",
        "<< /FT /Btn /Ff 65536 /T (Go) /Subtype /Widget /Rect [20 200 180 220] /P 4 0 R \
         /A << /S /ResetForm /Fields [(Extra) (Left) (Group.Item) (Twin) (Nobody)] \
         /Next << /S /Hide /T [(Left) (Group)] /Next << /S /SubmitForm /F (x) /Flags 1 /Fields [(Left) <FEFF00450078007400720061>] >> >> >> >>",
        "<< /FT /Tx /T (Left) /Subtype /Widget /Rect [20 100 180 120] /P 3 0 R >>",
        "<< /FT /Tx /T (Twin) /Subtype /Widget /Rect [20 230 180 250] /P 4 0 R >>",
        "<< /FT /Tx /T (Twin) /Subtype /Widget /Rect [20 260 180 280] /P 4 0 R >>",
    ])
}

/// A document with fields of its own named as the ones [`two_pages`] brings: `Extra`,
/// `Group`, `Twin` and `Left`.
fn taken() -> Document {
    build(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R 6 0 R 7 0 R] >> >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 5 0 R 6 0 R 7 0 R] >>",
        "<< /FT /Tx /T (Extra) /V (mine) /Subtype /Widget /Rect [20 100 180 120] /P 3 0 R >>",
        "<< /FT /Tx /T (Group) /V (mine) /Subtype /Widget /Rect [20 130 180 150] /P 3 0 R >>",
        "<< /FT /Tx /T (Twin) /V (mine) /Subtype /Widget /Rect [20 160 180 180] /P 3 0 R >>",
        "<< /FT /Tx /T (Left) /V (mine) /Subtype /Widget /Rect [20 190 180 210] /P 3 0 R >>",
    ])
}

/// Pages inserted from another file whose fields are renamed to stay fields of their own
/// name them in their actions. The copied Reset button named `Extra`, which is the receiving
/// document's field: it cleared that, and not the field it came with. A name that stood for
/// two fields names both; and the name of a field left behind is not copied, as a reference
/// to one is not: in the receiving document it would be that document's field of the name.
#[test]
fn inserted_pages_name_the_fields_they_were_given() {
    let src = two_pages();
    let mut dst = taken();
    let outcome = import_pages_with(&mut dst, &src, &[1], 1, FieldConflicts::Rename).unwrap();
    let renamed: Vec<(&str, &str)> = outcome.renamed_fields.iter().map(|(old, new)| (old.as_str(), new.as_str())).collect();
    assert_eq!(renamed, [("Extra", "Extra-1"), ("Group", "Group-1"), ("Twin", "Twin-1"), ("Twin", "Twin-2")]);
    for dst in [reopen(&dst), dst] {
        let page = Object::Ref(pages(&dst).unwrap()[1].obj);
        let button = &annots(&dst, 1)[2];
        assert_eq!(said(&dst, button, &["A", "Fields"]), ["(Extra-1)", "(Group-1.Item)", "(Twin-1)", "(Twin-2)", "(Nobody)"]);
        assert_eq!(said(&dst, button, &["A", "Next", "T"]), ["(Group-1)"]);
        // The fields to leave out: the one left behind is no field here, the other the copy.
        assert_eq!(said(&dst, button, &["A", "Next", "Next", "Fields"]), ["(Extra-1)"]);
        assert_eq!(at(&dst, button, &["A", "Next", "Next", "Flags"]), Object::Int(1));
        // A reset of nothing but a field left behind is not copied, nor what follows it.
        assert!(doc_has_no(&dst, &page, "AA"), "{:?}", dst.resolve(&page));
        assert_eq!(listed(&dst), ["Extra", "Group", "Twin", "Left", "Extra-1", "Group-1", "Go", "Twin-1", "Twin-2"]);
    }
}

/// Whether the dictionary `from` has no `key`, or one that holds no action.
fn doc_has_no(doc: &Document, from: &Object, key: &str) -> bool {
    match doc.resolve(from).as_dict().and_then(|d| d.get(key.as_bytes())).map(|v| doc.resolve(v).as_ref().clone()) {
        None | Some(Object::Null) => true,
        Some(Object::Dict(actions)) => actions.iter().all(|(_, action)| matches!(doc.resolve(action).as_ref(), Object::Null)),
        Some(_) => false,
    }
}

/// Copied with their names kept (Replace, Extract, a whole file into an empty one), the
/// fields are the ones the texts name: nothing is renamed, and the name of a field left
/// behind is not copied.
#[test]
fn pages_copied_with_their_names_keep_the_texts() {
    let src = two_pages();
    let part = extract_pages(&src, &[1]).unwrap();
    let button = &annots(&part, 0)[2];
    assert_eq!(said(&part, button, &["A", "Fields"]), ["(Extra)", "(Group.Item)", "(Twin)", "(Nobody)"]);
    assert_eq!(said(&part, button, &["A", "Next", "T"]), ["(Group)"]);
    // All of the file: every field comes along, and every name stays.
    let whole = extract_pages(&src, &[0, 1]).unwrap();
    let button = &annots(&whole, 1)[2];
    assert_eq!(said(&whole, button, &["A", "Fields"]), ["(Extra)", "(Left)", "(Group.Item)", "(Twin)", "(Nobody)"]);
    let page = Object::Ref(pages(&whole).unwrap()[1].obj);
    assert_eq!(said(&whole, &page, &["AA", "O", "Fields"]), ["(Left)"]);
}

/// A combine renames the later file's fields, and its actions with them; the first file's
/// say what they said.
#[test]
fn combined_files_name_the_fields_they_were_given() {
    let (a, b) = (two_pages(), two_pages());
    let runs: Vec<Run<'_>> = vec![(0, "a", &a, None), (1, "b", &b, None)];
    let out = combine_grouped(&runs).unwrap();
    let first = &annots(&out, 1)[2];
    assert_eq!(said(&out, first, &["A", "Fields"]), ["(Extra)", "(Left)", "(Group.Item)", "(Twin)", "(Twin-1)", "(Nobody)"]);
    let second = &annots(&out, 3)[2];
    assert_eq!(said(&out, second, &["A", "Fields"]), ["(Extra-1)", "(Left-1)", "(Group-1.Item)", "(Twin-2)", "(Twin-3)", "(Nobody)"]);
    assert_eq!(said(&out, second, &["A", "Next", "T"]), ["(Left-1)", "(Group-1)"]);
    let combined = crate::combine(&[("a", &a), ("b", &b)]).unwrap();
    let second = &annots(&combined, 3)[2];
    assert_eq!(said(&combined, second, &["A", "Fields"]), ["(Extra-1)", "(Left-1)", "(Group-1.Item)", "(Twin-2)", "(Twin-3)", "(Nobody)"]);
}

/// Hostile lists end: a list that holds itself, lists nested deeper than they are read, and
/// a field tree that leads back to itself.
#[test]
fn hostile_lists_of_names_end() {
    let deep = format!("{}(Extra){}", "[".repeat(80), "]".repeat(80));
    let mut doc = build(&[
        "<< /Type /Catalog /Pages 2 0 R /Names << /Templates << /Names [(T) 4 0 R] >> >> /AcroForm << /Fields [5 0 R 7 0 R] >> >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Template /MediaBox [0 0 200 300] /Annots [5 0 R 9 0 R] /AA << /O << /S /ResetForm /Fields 6 0 R >> >> >>",
        &format!("<< /FT /Tx /T (Extra) /Subtype /Widget /Rect [20 100 180 120] /P 4 0 R /A << /S /SubmitForm /F (x) /Fields {deep} >> >>"),
        "[(Extra) 6 0 R]",
        "<< /T (Loop) /Kids [8 0 R] >>",
        "<< /T (Back) /Parent 7 0 R /Kids [7 0 R 9 0 R] >>",
        "<< /Type /Annot /Subtype /Widget /Parent 8 0 R /Rect [20 130 180 150] /P 4 0 R >>",
    ]);
    crate::take_work();
    assert_eq!(spawn_template(&mut doc, "T", 1, true), Ok(1));
    assert!(crate::take_work() < 10_000);
    let page = Object::Ref(pages(&doc).unwrap()[1].obj);
    let list = at(&doc, &page, &["AA", "O", "Fields"]);
    assert_eq!(list.as_array().and_then(|l| l.first()).and_then(Object::as_string).map(|s| s.to_text()).as_deref(), Some("P1.T.Extra"));
}

/// A form whose fields are listed `Total` before `Price`, and calculate `Price` first:
/// `/CO`, written in the form or in an array of its own (`indirect`), in a form that is an
/// object of its own or written in the catalog (`form_object`), names `Price`, an object that
/// isn't there, `Total`, an object that is no field, and `Tax`. `Price` and `Total` are on the
/// hidden template `T`'s page, `Tax` is on page 1.
fn calculating(indirect: bool, form_object: bool) -> Document {
    let listed = "[6 0 R 99 0 R 5 0 R 2 0 R 9 0 R]";
    let form = format!("<< /Fields [5 0 R 6 0 R 9 0 R] /CO {} /DA (/Helv 0 Tf) >>", if indirect { "7 0 R" } else { listed });
    let catalog = format!(
        "<< /Type /Catalog /Pages 2 0 R /Names << /Templates << /Names [(T) 4 0 R] >> >> /AcroForm {} >>",
        if form_object { "10 0 R" } else { form.as_str() }
    );
    build(&[
        &catalog,
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R /Annots [9 0 R] >>",
        "<< /Type /Template /MediaBox [0 0 200 300] /Annots [5 0 R 6 0 R] >>",
        "<< /FT /Tx /T (Total) /Subtype /Widget /Rect [20 100 180 120] /P 4 0 R /AA << /C 8 0 R >> >>",
        "<< /FT /Tx /T (Price) /Subtype /Widget /Rect [20 130 180 150] /P 4 0 R /AA << /C 8 0 R >> >>",
        listed,
        "<< /S /JavaScript /JS (event.value = 1;) >>",
        "<< /FT /Tx /T (Tax) /Subtype /Widget /Rect [20 100 180 120] /P 3 0 R /AA << /C 8 0 R >> >>",
        &form,
    ])
}

const AS_WRITTEN: [&str; 5] = ["Price", "nothing", "Total", "no field", "Tax"];

/// A page spawned with renaming calculates its fields in the template's order. The copies
/// were left out of `/CO`, and fields it leaves out run last, in the order of the field tree:
/// the copy's total, listed before the price it reads, was worked out from the old price.
#[test]
fn a_spawned_page_calculates_in_the_templates_order() {
    for indirect in [false, true] {
        for form_object in [false, true] {
            let which = format!("indirect {indirect}, form object {form_object}");
            let mut doc = calculating(indirect, form_object);
            assert_eq!(order(&doc), AS_WRITTEN, "{which}");
            assert_eq!(spawn_template(&mut doc, "T", 1, true), Ok(1));
            let mut expected: Vec<&str> = AS_WRITTEN.to_vec();
            expected.extend(["P1.T.Price", "P1.T.Total"]);
            assert_eq!(order(&reopen(&doc)), expected, "{which}");
            // An order held in an object of its own is still held there.
            let catalog = Object::Ref(doc.root().unwrap());
            let held = at(&doc, &catalog, &["AcroForm"]).as_dict().and_then(|f| f.get(b"CO").cloned());
            assert_eq!(held.as_ref().and_then(Object::as_ref).is_some(), indirect, "{which}");
            assert_eq!(at(&doc, &catalog, &["AcroForm", "DA"]).as_string().map(|s| s.to_text()).as_deref(), Some("/Helv 0 Tf"), "{which}");
            // A second copy follows the first.
            assert_eq!(spawn_template(&mut doc, "T", 2, true), Ok(2));
            expected.extend(["P2.T.Price", "P2.T.Total"]);
            assert_eq!(order(&reopen(&doc)), expected, "{which}");
        }
    }
}

/// Copies that share the original's fields add nothing to the order: a page spawned without
/// renaming, and a duplicate.
#[test]
fn shared_fields_are_in_the_order_once() {
    for indirect in [false, true] {
        let mut doc = calculating(indirect, true);
        assert_eq!(spawn_template(&mut doc, "T", 1, false), Ok(1));
        assert_eq!(order(&reopen(&doc)), AS_WRITTEN, "indirect {indirect}");
        duplicate_pages(&mut doc, &[0, 1], None).unwrap();
        assert_eq!(order(&reopen(&doc)), AS_WRITTEN, "indirect {indirect}");
    }
}

/// A file of two pages whose fields calculate `Price`, `Total`, `Left`: listed in the form
/// the other way round. `Price` and `Total` are on page 2, `Left` is on page 1.
fn calculating_file(indirect: bool) -> Document {
    let listed = "[6 0 R 5 0 R 7 0 R]";
    build(&[
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [7 0 R 5 0 R 6 0 R] /CO {} >> >>", if indirect { "9 0 R" } else { listed }),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R /Annots [7 0 R] >>",
        "<< /Type /Page /Parent 2 0 R /Annots [5 0 R 6 0 R] >>",
        "<< /FT /Tx /T (Total) /Subtype /Widget /Rect [20 100 180 120] /P 4 0 R /AA << /C 8 0 R >> >>",
        "<< /FT /Tx /T (Price) /Subtype /Widget /Rect [20 130 180 150] /P 4 0 R /AA << /C 8 0 R >> >>",
        "<< /FT /Tx /T (Left) /Subtype /Widget /Rect [20 100 180 120] /P 3 0 R /AA << /C 8 0 R >> >>",
        "<< /S /JavaScript /JS (event.value = 1;) >>",
        listed,
    ])
}

/// Pages of another file bring their calculation order: after the receiving document's own,
/// in the order the file has, under the names the fields got. They brought none, so a copied
/// total ran before the price it reads.
#[test]
fn imported_pages_bring_their_calculation_order() {
    for indirect in [false, true] {
        let src = calculating_file(indirect);
        // Into a document with an order of its own, and a `Total` of its own.
        let mut dst = calculating(indirect, !indirect);
        crate::set_template_hidden(&mut dst, "T", false).unwrap();
        import_pages_with(&mut dst, &src, &[1, 0], 2, FieldConflicts::Rename).unwrap();
        let mut expected: Vec<&str> = AS_WRITTEN.to_vec();
        expected.extend(["Price-1", "Total-1", "Left"]);
        assert_eq!(order(&reopen(&dst)), expected, "indirect {indirect}");
        // With names kept, a copy that is one field with a field already there has that
        // field's place: only the new field joins.
        let mut dst = calculating(indirect, !indirect);
        crate::set_template_hidden(&mut dst, "T", false).unwrap();
        import_pages(&mut dst, &src, &[1, 0], 2).unwrap();
        let mut expected: Vec<&str> = AS_WRITTEN.to_vec();
        expected.push("Left");
        assert_eq!(order(&reopen(&dst)), expected, "indirect {indirect}");
        // Into a document with no form.
        let mut plain = build(&[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
            "<< /Type /Page /Parent 2 0 R >>",
        ]);
        import_pages_with(&mut plain, &src, &[1], 1, FieldConflicts::Rename).unwrap();
        assert_eq!(order(&reopen(&plain)), ["Price", "Total"], "indirect {indirect}");
        // The same page twice is one field each, once in the order.
        let mut twice = build(&[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
            "<< /Type /Page /Parent 2 0 R >>",
        ]);
        import_pages(&mut twice, &src, &[1, 1], 1).unwrap();
        assert_eq!(order(&reopen(&twice)), ["Price", "Total"], "indirect {indirect}");
    }
}

/// Extract, Split and Combine keep the order: a part has the fields of its pages in the
/// file's order, and a combined file each file's order after the one before.
#[test]
fn extracted_and_combined_files_keep_their_calculation_order() {
    for indirect in [false, true] {
        let src = calculating_file(indirect);
        assert_eq!(order(&extract_pages(&src, &[1]).unwrap()), ["Price", "Total"]);
        assert_eq!(order(&extract_pages(&src, &[0, 1]).unwrap()), ["Price", "Total", "Left"]);
        let parts = crate::split(&src, &crate::SplitBy::PageCount(1)).unwrap();
        assert_eq!(parts.iter().map(order).collect::<Vec<_>>(), [vec!["Left"], vec!["Price", "Total"]]);
        let combined = crate::combine(&[("a", &src), ("b", &src)]).unwrap();
        assert_eq!(order(&reopen(&combined)), ["Price", "Total", "Left", "Price-1", "Total-1", "Left-1"]);
        let runs: Vec<Run<'_>> = vec![(0, "a", &src, Some(&[1])), (1, "b", &src, None), (0, "a", &src, Some(&[0]))];
        let grouped = combine_grouped(&runs).unwrap();
        assert_eq!(order(&reopen(&grouped)), ["Price", "Total", "Left", "Price-1", "Total-1", "Left-1"]);
    }
}

/// A field that leaves the form with its page leaves the calculation order; every other
/// entry stays, also one that names no field. And Replace Pages, which brings pages in and
/// takes them out again, leaves the order as it was.
#[test]
fn a_deleted_field_leaves_the_calculation_order() {
    for indirect in [false, true] {
        for form_object in [false, true] {
            let which = format!("indirect {indirect}, form object {form_object}");
            let mut doc = calculating(indirect, form_object);
            crate::set_template_hidden(&mut doc, "T", false).unwrap();
            let mut replaced = doc.clone();
            crate::delete_pages(&mut doc, &[1]).unwrap();
            assert_eq!(order(&reopen(&doc)), ["nothing", "no field", "Tax"], "{which}");
            assert_eq!(listed(&doc), ["Tax"], "{which}");
            let src = calculating_file(indirect);
            crate::replace_pages(&mut replaced, &[0], &src, &[1]).unwrap();
            assert_eq!(order(&reopen(&replaced)), AS_WRITTEN, "{which}");
            // The fields a replacement brings are new to this form: they join the order, and
            // leave it again with the pages they came on.
            crate::replace_pages(&mut doc, &[0], &src, &[1]).unwrap();
            assert_eq!(order(&reopen(&doc)), ["nothing", "no field", "Tax"], "{which}");
        }
    }
}
