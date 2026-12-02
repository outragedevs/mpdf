use std::sync::Arc;

use pdfcraft_cos::{Dict, Document, ObjRef, Object, SaveOptions, write_full};

use super::*;
use crate::pages;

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

/// One visible page and a hidden template, `More`, whose page holds the text field `Extra`
/// (a field that is its own widget, as forms write it) and has no media box of its own.
fn form() -> Document {
    build(&form_bodies())
}

/// The objects of [`form`], numbered from 1.
fn form_bodies() -> [&'static str; 9] {
    [
        "<< /Type /Catalog /Pages 2 0 R /Names << /Templates 6 0 R >> /AcroForm << /Fields [7 0 R] >> >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F1 9 0 R >> >> >>",
        "<< /Length 40 >>\nstream\nBT /F1 12 Tf 20 20 Td (Visible) Tj ET\nendstream",
        "<< /Type /Template /Contents 8 0 R /Resources << /Font << /F1 9 0 R >> >> /Annots [7 0 R] >>",
        "<< /Names [(More) 5 0 R] >>",
        "<< /FT /Tx /T (Extra) /V (x) /Subtype /Widget /Rect [20 100 180 120] /P 5 0 R >>",
        "<< /Length 41 >>\nstream\nBT /F1 12 Tf 20 20 Td (Template) Tj ET\nendstream",
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ]
}

/// What each page says, through its content stream.
fn texts(doc: &Document) -> Vec<String> {
    pages(doc)
        .unwrap()
        .iter()
        .map(|p| {
            let contents = doc.get(p.obj).as_dict().and_then(|d| d.get(b"Contents").cloned()).expect("contents");
            let Object::Stream(s) = doc.resolve(&contents).as_ref().clone() else { panic!("a stream") };
            let data = s.decoded().unwrap();
            let t = String::from_utf8_lossy(&data).into_owned();
            t.split('(').nth(1).and_then(|x| x.split(')').next()).unwrap_or_default().to_string()
        })
        .collect()
}

/// The fully-qualified names of the form's fields that have a widget on page `page` (0-based).
fn fields_on(doc: &Document, page: usize) -> Vec<String> {
    let page = pages(doc).unwrap()[page].obj;
    let annots = doc.get(page).as_dict().and_then(|d| d.get(b"Annots").cloned()).map(|a| doc.resolve(&a).as_ref().clone());
    let mut out = Vec::new();
    for w in annots.as_ref().and_then(Object::as_array).into_iter().flatten().filter_map(Object::as_ref) {
        out.push(full_name(doc, w));
    }
    out.sort();
    out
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

/// The top-level fields the form lists, by name.
fn listed_fields(doc: &Document) -> Vec<String> {
    let catalog = doc.get(doc.root().unwrap()).as_dict().cloned().unwrap();
    let form = doc.resolve(catalog.get(b"AcroForm").unwrap()).as_dict().cloned().unwrap();
    let fields = doc.resolve(form.get(b"Fields").unwrap()).as_array().cloned().unwrap();
    let mut names: Vec<String> = fields.iter().filter_map(Object::as_ref).map(|r| full_name(doc, r)).collect();
    names.sort();
    names
}

fn reopen(doc: &Document) -> Document {
    let bytes = write_full(doc, &SaveOptions::default()).expect("writes");
    let independent = hayro_syntax::Pdf::new(bytes.clone()).expect("another reader opens it");
    let reopened = Document::open(Arc::new(bytes)).expect("reopens");
    assert_eq!(independent.pages().len(), page_count(&reopened).unwrap(), "the readers agree on the pages");
    reopened
}

#[test]
fn hidden_templates_and_named_pages_are_listed() {
    assert_eq!(templates(&form()), [Template { name: "More".into(), hidden: true }]);
    let mut doc = form();
    set_template_hidden(&mut doc, "More", false).unwrap();
    assert_eq!(templates(&doc), [Template { name: "More".into(), hidden: false }]);
}

/// `spawn(1, false, false)`: a copy of the template's page, whose widget joins the template's
/// own field, so the two share the value, as in Acrobat.
#[test]
fn a_spawned_page_without_renaming_shares_the_templates_fields() {
    let mut doc = form();
    assert_eq!(spawn_template(&mut doc, "More", 1, false).unwrap(), 1);
    let doc = reopen(&doc);
    assert_eq!(texts(&doc), ["Visible", "Template"]);
    assert_eq!(fields_on(&doc, 1), ["Extra"]);
    assert_eq!(listed_fields(&doc), ["Extra"], "no second field of the same name");
    let page = pages(&doc).unwrap()[1].obj;
    let media = doc.get(page).as_dict().and_then(|d| d.get(b"MediaBox").cloned());
    assert!(media.is_some(), "a template without a media box takes the first page's");
    assert_eq!(templates(&doc), [Template { name: "More".into(), hidden: true }], "the template stays");
}

/// `spawn(0, true, false)`: the copy's fields are its own, named `P0.More.Extra`.
#[test]
fn a_spawned_page_with_renaming_has_fields_of_its_own() {
    let mut doc = form();
    assert_eq!(spawn_template(&mut doc, "More", 0, true).unwrap(), 0);
    let doc = reopen(&doc);
    assert_eq!(texts(&doc), ["Template", "Visible"]);
    assert_eq!(fields_on(&doc, 0), ["P0.More.Extra"]);
    assert_eq!(listed_fields(&doc), ["Extra", "P0"]);
}

/// A position past the end appends the page.
#[test]
fn spawning_past_the_end_appends() {
    let mut doc = form();
    assert_eq!(spawn_template(&mut doc, "More", 99, false).unwrap(), 1);
    assert_eq!(texts(&reopen(&doc)), ["Visible", "Template"]);
}

/// `hidden = false` moves the template's own page into the document, so its fields have a page;
/// `hidden = true` takes it out again, with what it inherited.
#[test]
fn showing_and_hiding_a_template_moves_its_own_page() {
    let mut doc = form();
    set_template_hidden(&mut doc, "More", false).unwrap();
    assert_eq!(pages(&doc).unwrap()[1].obj, ObjRef::new(5, 0), "the template's own page, not a copy");
    let shown = reopen(&doc);
    assert_eq!(texts(&shown), ["Visible", "Template"]);
    assert_eq!(fields_on(&shown, 1), ["Extra"]);

    // Showing it again changes nothing.
    set_template_hidden(&mut doc, "More", false).unwrap();
    assert_eq!(page_count(&doc).unwrap(), 2);

    set_template_hidden(&mut doc, "More", true).unwrap();
    let page: Dict = doc.get(ObjRef::new(5, 0)).as_dict().cloned().unwrap();
    assert_eq!(page.name(b"Type"), Some(&b"Template"[..]));
    assert!(page.get(b"MediaBox").is_some() && page.get(b"Parent").is_none(), "{page:?}");
    let hidden = reopen(&doc);
    assert_eq!(texts(&hidden), ["Visible"]);
    assert_eq!(templates(&hidden), [Template { name: "More".into(), hidden: true }]);
}

#[test]
fn unknown_templates_and_the_last_page_are_refused() {
    let mut doc = form();
    assert!(spawn_template(&mut doc, "Nope", 0, true).is_err());
    assert!(set_template_hidden(&mut doc, "Nope", false).is_err());
    // A document whose only page is named in /Pages can't hide it.
    let mut only = build(&[
        "<< /Type /Catalog /Pages 2 0 R /Names << /Pages << /Names [(Only) 3 0 R] >> >> >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R >>",
    ]);
    assert!(matches!(set_template_hidden(&mut only, "Only", true), Err(OrganizeError::WouldRemoveAllPages)));
    assert_eq!(page_count(&only).unwrap(), 1);
}

/// A name tree that lists itself, and one whose entry is not a page, list nothing usable.
#[test]
fn hostile_template_trees_end() {
    let mut doc = build(&[
        "<< /Type /Catalog /Pages 2 0 R /Names << /Templates 4 0 R >> >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Kids [4 0 R 5 0 R] >>",
        "<< /Names [(Broken) 42] >>",
    ]);
    assert_eq!(templates(&doc), []);
    assert!(spawn_template(&mut doc, "Broken", 0, false).is_err());
    assert!(set_template_hidden(&mut doc, "Broken", false).is_err());
}

/// Two copies without renaming: still one field, now with the template's widget and both copies'
/// as its kids, and its value held once, by the field.
#[test]
fn every_unrenamed_copy_is_one_more_widget_of_the_one_field() {
    let mut doc = form();
    spawn_template(&mut doc, "More", 1, false).unwrap();
    spawn_template(&mut doc, "More", 2, false).unwrap();
    let doc = reopen(&doc);
    assert_eq!(listed_fields(&doc), ["Extra"]);
    let catalog = doc.get(doc.root().unwrap()).as_dict().cloned().unwrap();
    let form = doc.resolve(catalog.get(b"AcroForm").unwrap()).as_dict().cloned().unwrap();
    let field = doc.resolve(form.get(b"Fields").unwrap()).as_array().cloned().unwrap()[0].as_ref().unwrap();
    let field = doc.get(field).as_dict().cloned().unwrap();
    assert_eq!(field.get(b"V").and_then(|v| v.as_string()).map(|s| s.to_text()).as_deref(), Some("x"), "the value is the field's");
    let kids = doc.resolve(field.get(b"Kids").unwrap()).as_array().cloned().unwrap();
    assert_eq!(kids.len(), 3, "{field:?}");
    for kid in kids.iter().filter_map(Object::as_ref) {
        let w = doc.get(kid).as_dict().cloned().unwrap();
        assert!(w.name(b"Subtype") == Some(&b"Widget"[..]) && !w.contains(b"T") && !w.contains(b"V"), "a plain widget: {w:?}");
    }
    assert_eq!(fields_on(&doc, 1), ["Extra"]);
    assert_eq!(fields_on(&doc, 2), ["Extra"]);
}

/// A visible named page that inherits its media box from the page tree keeps it when hidden:
/// out of the tree, nothing would give it one.
#[test]
fn a_hidden_page_keeps_what_it_inherited() {
    let mut doc = build(&[
        "<< /Type /Catalog /Pages 2 0 R /Names << /Pages << /Names [(Cover) 4 0 R] >> >> >>",
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 210 297] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
    ]);
    set_template_hidden(&mut doc, "Cover", true).unwrap();
    assert_eq!(page_count(&doc).unwrap(), 1);
    let page: Dict = doc.get(ObjRef::new(4, 0)).as_dict().cloned().unwrap();
    let media = page.get(b"MediaBox").and_then(|m| m.as_array().cloned()).expect("its media box, inherited before");
    assert_eq!(media.len(), 4);
    assert_eq!(templates(&doc), [Template { name: "Cover".into(), hidden: true }]);
}

/// A page that is hidden and shown again looks as it did: the first page's rotation and crop
/// box are not its own, though a page without a media box takes the first page's.
#[test]
fn a_shown_page_is_not_turned_or_cropped_like_the_first() {
    let mut doc = build(&[
        "<< /Type /Catalog /Pages 2 0 R /Names << /Pages << /Names [(Cover) 4 0 R] >> /Templates << /Names [(Bare) 5 0 R] >> >> >>",
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R /Rotate 90 /CropBox [10 10 110 210] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Template >>",
    ]);
    let as_first = crate::page_boxes(&doc).unwrap()[1];
    set_template_hidden(&mut doc, "Cover", true).unwrap();
    set_template_hidden(&mut doc, "Cover", false).unwrap();
    assert_eq!(spawn_template(&mut doc, "Bare", 9, true).unwrap(), 2);
    for page in [1, 2] {
        assert_eq!(crate::page_boxes(&doc).unwrap()[page], as_first);
        let turned = pdfcraft_model::pages(&doc)[page].rotation(&doc);
        assert_eq!(turned, 0);
    }
}

/// Hiding a visible page takes it out of the page tree, so the page labels (ranges of page
/// indices) move up with the pages after it, as when a page is deleted: of `i, ii, A-1, A-2`
/// without the second page, the first body page is still `A-1`. Showing it again puts it last,
/// where no range moves.
#[test]
fn hiding_a_page_keeps_the_labels_of_the_pages_after_it() {
    let mut doc = build(&[
        "<< /Type /Catalog /Pages 2 0 R /Names << /Pages << /Names [(Preface) 4 0 R] >> >> \
         /PageLabels << /Nums [0 << /S /r >> 2 << /S /D /P (A-) >>] >> >>",
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R] /Count 4 /MediaBox [0 0 210 297] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
    ]);
    assert_eq!(crate::page_labels(&doc).unwrap(), ["i", "ii", "A-1", "A-2"]);
    set_template_hidden(&mut doc, "Preface", true).unwrap();
    assert_eq!(crate::page_labels(&doc).unwrap(), ["i", "A-1", "A-2"]);
    assert_eq!(crate::page_labels(&reopen(&doc)).unwrap(), ["i", "A-1", "A-2"], "and in the saved file");
    set_template_hidden(&mut doc, "Preface", false).unwrap();
    assert_eq!(crate::page_labels(&doc).unwrap(), ["i", "A-1", "A-2", "A-3"], "shown again it goes last");
}

/// A hidden page that was the only page of the last label range takes the range's pages with
/// it: the range goes, where it used to stay in the tree at a page index the document no
/// longer has.
#[test]
fn hiding_the_only_page_of_a_range_drops_the_range() {
    let mut doc = build(&[
        "<< /Type /Catalog /Pages 2 0 R /Names << /Pages << /Names [(Back) 5 0 R] >> >> \
         /PageLabels << /Nums [0 << /S /r >> 2 << /P (Back cover) >>] >> >>",
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 /MediaBox [0 0 210 297] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
    ]);
    assert_eq!(crate::page_labels(&doc).unwrap(), ["i", "ii", "Back cover"]);
    set_template_hidden(&mut doc, "Back", true).unwrap();
    assert_eq!(crate::page_labels(&doc).unwrap(), ["i", "ii"]);
    let starts: Vec<usize> = crate::page_label_ranges(&doc).iter().map(|r| r.start).collect();
    assert_eq!(starts, [0], "no range starts past the two pages left");
    // Shown again it goes last, into the range that is there.
    set_template_hidden(&mut doc, "Back", false).unwrap();
    assert_eq!(crate::page_labels(&doc).unwrap(), ["i", "ii", "iii"]);
}

/// Showing or hiding a template finds its name among every entry, not among the first
/// [`MAX_NAMES`] the listing reads, and a long `/Pages` tree loses no name by it.
#[test]
fn showing_and_hiding_keep_every_name_of_a_long_tree() {
    let names: String = (0..MAX_NAMES + 10).map(|i| format!("(N{i:05}) 3 0 R ")).collect();
    let pages_tree = format!("<< /Names [{names}] >>");
    let mut bodies =
        vec!["<< /Type /Catalog /Pages 2 0 R /Names << /Templates 6 0 R /Pages 10 0 R >> /AcroForm << /Fields [7 0 R] >> >>".to_string()];

    bodies.extend(form_bodies().iter().skip(1).map(|b| b.to_string()));
    bodies.push(pages_tree);
    let mut doc = build(&bodies.iter().map(String::as_str).collect::<Vec<_>>());
    let count = |doc: &Document, tree: &[u8]| all_entries(doc, tree).0.len();
    assert_eq!(count(&doc, b"Pages"), MAX_NAMES + 10);
    set_template_hidden(&mut doc, "More", false).unwrap();
    assert_eq!((count(&doc, b"Pages"), count(&doc, b"Templates")), (MAX_NAMES + 11, 0));
    set_template_hidden(&mut doc, "More", true).unwrap();
    let doc = reopen(&doc);
    assert_eq!((count(&doc, b"Pages"), count(&doc, b"Templates")), (MAX_NAMES + 10, 1));
}

/// Two renamed copies spawned at the same page get fields of their own, not two fields with one
/// name: the second takes the first free variant of `P0`.
#[test]
fn renamed_copies_at_the_same_page_never_share_a_name() {
    let mut doc = form();
    spawn_template(&mut doc, "More", 0, true).unwrap();
    spawn_template(&mut doc, "More", 0, true).unwrap();
    let doc = reopen(&doc);
    let listed = listed_fields(&doc);
    let mut unique = listed.clone();
    unique.dedup();
    assert_eq!(listed, unique, "{listed:?}");
    assert_eq!(listed.len(), 3, "the template's field and one per copy: {listed:?}");
    assert_ne!(fields_on(&doc, 0), fields_on(&doc, 1));
}

/// Every field that lists a kid is that kid's `/Parent`: no widget has two parents.
fn every_kid_names_its_parent(doc: &Document) {
    for r in doc.object_numbers().into_iter().map(|n| ObjRef::new(n, 0)) {
        let obj = doc.get(r);
        let Some(d) = obj.as_dict() else { continue };
        let kids = d.get(b"Kids").map(|k| doc.resolve(k).as_ref().clone());
        for kid in kids.as_ref().and_then(Object::as_array).into_iter().flatten().filter_map(Object::as_ref) {
            let parent = doc.get(kid).as_dict().and_then(|k| k.reference(b"Parent"));
            assert!(parent.is_none_or(|p| p == r), "{kid:?} is listed by {r:?} but its parent is {parent:?}");
        }
    }
}

/// A copied group with one widget that joins the template's field and one that doesn't: the
/// copied group no longer lists the widget that left it.
#[test]
fn a_widget_that_joins_its_original_leaves_the_copied_group() {
    let mut doc = build(&[
        "<< /Type /Catalog /Pages 2 0 R /Names << /Templates 6 0 R >> /AcroForm << /Fields [7 0 R] >> >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Length 0 >>\nstream\n\nendstream",
        "<< /Type /Template /Contents 4 0 R /Annots [8 0 R 9 0 R] >>",
        "<< /Names [(More) 5 0 R] >>",
        "<< /FT /Tx /T (G) /Kids [8 0 R] >>",
        "<< /T (a) /Parent 7 0 R /Subtype /Widget /Rect [20 100 180 120] /P 5 0 R >>",
        "<< /T (b) /Parent 7 0 R /Subtype /Widget /Rect [20 140 180 160] /P 5 0 R >>",
    ]);
    spawn_template(&mut doc, "More", 1, false).unwrap();
    every_kid_names_its_parent(&doc);
    every_kid_names_its_parent(&reopen(&doc));
}

/// Showing or hiding a template wrote both name trees again as one list of what was read of
/// them: what the reader can't take in was gone from the file (a branch deeper than it goes, a
/// key that is no string, a list that is no array), and so was every node of the tree with the
/// keys of its own. The pair now leaves the leaf it is in and goes into the leaf it belongs
/// to; the rest of both trees is not touched, readable or not. Only a pair that belongs in a
/// leaf that can't be read is refused, with the document as it was.
#[test]
fn a_template_moves_between_trees_that_stay_as_they_are() {
    // The `/Pages` tree, from object 10 on: a leaf the reader takes in, and beside it `hard`,
    // whose names are for another object than the page `Cover` names (all the names of a page
    // move with it).
    let with_pages_tree = |hard: &[String]| {
        let mut bodies =
            vec!["<< /Type /Catalog /Pages 2 0 R /Names << /Templates 6 0 R /Pages 10 0 R >> /AcroForm << /Fields [7 0 R] >> >>".to_string()];
        bodies.extend(form_bodies().iter().skip(1).map(|b| b.to_string()));
        bodies.push("<< /Kids [11 0 R 12 0 R] /Vendor (root) >>".into());
        bodies.push("<< /Limits [(Cover) (Cover)] /Names [(Cover) 3 0 R] /Vendor (leaf) >>".into());
        bodies.extend(hard.iter().cloned());
        build(&bodies.iter().map(String::as_str).collect::<Vec<_>>())
    };
    // A chain of `levels` nodes from object 12 on, the name `Zebra` in the last.
    let chain = |levels: usize| {
        let mut nodes: Vec<String> = (0..levels - 1).map(|i| format!("<< /Kids [{} 0 R] /Vendor (chain) >>", 13 + i)).collect();
        nodes.push("<< /Names [(Zebra) 9 0 R] >>".into());
        nodes
    };
    let objects = |doc: &Document, from: usize, count: usize| -> Vec<Object> {
        (from..from + count).map(|n| doc.get(ObjRef::new(n as u32, 0)).as_ref().clone()).collect()
    };
    let slots = |doc: &Document| {
        let names = names(doc).unwrap();
        (names.get(b"Templates").cloned(), names.get(b"Pages").cloned())
    };
    let vendor = |doc: &Document, n: u32| doc.get(ObjRef::new(n, 0)).as_dict().and_then(|d| d.get(b"Vendor").cloned());
    let listed = |doc: &Document, tree: &[u8]| -> Vec<String> { all_entries(doc, tree).0.iter().map(|(k, _)| text(k)).collect() };
    for (what, hard) in [
        ("a branch deeper than the reader goes", chain(40)),
        ("a key that is no string", vec!["<< /Limits [(Yak) (Zebra)] /Names [(Yak) 9 0 R /Odd 9 0 R (Zebra) 9 0 R] >>".into()]),
        ("a key without a value", vec!["<< /Limits [(Yak) (Zebra)] /Names [(Yak) 9 0 R (Zebra)] >>".into()]),
        ("names that are no array", vec!["<< /Names << /Yak 3 0 R >> >>".into()]),
        ("kids that are no array", vec!["<< /Kids 3 0 R >>".into()]),
        ("a node that is no dictionary", vec!["[(Yak) 3 0 R]".into()]),
    ] {
        let mut doc = with_pages_tree(&hard);
        let unread = objects(&doc, 12, hard.len());
        set_template_hidden(&mut doc, "More", false).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(page_count(&doc).unwrap(), 2, "{what}");
        // `More` is in the leaf it belongs to, which is the object it was, as is the root.
        assert_eq!(slots(&doc), (None, Some(Object::Ref(ObjRef::new(10, 0)))), "{what}: the emptied tree is gone, the other is where it was");
        let leaf = doc.get(ObjRef::new(11, 0)).as_dict().cloned().unwrap();
        let s = |t: &str| Object::String(PdfString::literal(t.as_bytes().to_vec()));
        let (cover, more) = (Object::Ref(ObjRef::new(3, 0)), Object::Ref(ObjRef::new(5, 0)));
        assert_eq!(leaf.get(b"Names"), Some(&Object::Array(vec![s("Cover"), cover, s("More"), more])), "{what}");
        assert_eq!(leaf.get(b"Limits"), Some(&Object::Array(vec![s("Cover"), s("More")])), "{what}");
        assert_eq!([vendor(&doc, 10), vendor(&doc, 11)], [Some(s("root")), Some(s("leaf"))], "{what}: each node keeps its own key");
        assert_eq!(objects(&doc, 12, hard.len()), unread, "{what}: the part that can't be read is as it was");
        // And out of that tree again: a named page is hidden.
        set_template_hidden(&mut doc, "Cover", true).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(listed(&doc, b"Templates"), ["Cover"], "{what}");
        assert_eq!(leaf_names(&doc, 11), ["More"], "{what}");
        assert_eq!([vendor(&doc, 10), vendor(&doc, 11)], [Some(s("root")), Some(s("leaf"))], "{what}");
        assert_eq!(objects(&doc, 12, hard.len()), unread, "{what}");
        let doc = reopen(&doc);
        assert_eq!(page_count(&doc).unwrap(), 1, "{what}");
    }
    // A name that belongs in a leaf whose pairs can't be told apart has no place: refused, and
    // the document is as it was.
    let mut doc = with_pages_tree(&["<< /Limits [(Dog) (Zebra)] /Names [(Dog) 3 0 R /Odd 3 0 R (Zebra) 3 0 R] >>".into()]);
    let before = (slots(&doc), page_count(&doc).unwrap(), objects(&doc, 1, 12));
    let refused = set_template_hidden(&mut doc, "More", false).unwrap_err();
    assert!(matches!(&refused, OrganizeError::Invalid(why) if why.contains("can't be shown or hidden")), "{refused:?}");
    assert_eq!((slots(&doc), page_count(&doc).unwrap(), objects(&doc, 1, 12)), before, "nothing changed");
    // Within the reader's depth every name is read, and all of them are there afterwards.
    let mut doc = with_pages_tree(&chain(20));
    set_template_hidden(&mut doc, "More", false).unwrap();
    assert!((12..31).all(|n| vendor(&doc, n).is_some()), "every node of the chain is there with its key");
    let doc = reopen(&doc);
    assert_eq!(listed(&doc, b"Pages"), ["Cover", "More", "Zebra"]);
    // A kid that isn't in the file holds no names.
    let mut doc = with_pages_tree(&[]);
    set_template_hidden(&mut doc, "More", false).unwrap();
    assert_eq!(all_entries(&doc, b"Pages").0.len(), 2);
}

/// A visible page and a hidden template of one name, for different pages. Showing the template
/// (or hiding the page) put its pair over the other's: the call succeeded, and the other page
/// had no name any more. It is refused with the document as it was. The same name for the same
/// page in both trees is no clash: the pair that moves is the one that goes.
#[test]
fn a_template_never_takes_the_name_of_another_page() {
    let bodies = |pages_tree: &str| {
        let mut bodies = vec![format!("<< /Type /Catalog /Pages 2 0 R /Names << /Templates 6 0 R /Pages << /Names [{pages_tree}] >> >> >>")];
        bodies.push("<< /Type /Pages /Kids [3 0 R 10 0 R] /Count 2 /MediaBox [0 0 200 300] >>".into());
        bodies.extend(form_bodies().iter().skip(2).map(|b| b.to_string()));
        bodies.push("<< /Type /Page /Parent 2 0 R >>".into());
        bodies
    };
    let state = |doc: &Document| {
        let objects: Vec<Object> = (1..=10).map(|n| doc.get(ObjRef::new(n, 0)).as_ref().clone()).collect();
        (all_entries(doc, b"Templates").0, all_entries(doc, b"Pages").0, page_count(doc).unwrap(), objects)
    };
    // `More` is page 3 (visible) and page 5 (hidden); the second spelling is the name in UTF-16.
    for visible in ["(More) 3 0 R", "<FEFF004D006F00720065> 3 0 R"] {
        let mut doc = build(&bodies(visible).iter().map(String::as_str).collect::<Vec<_>>());
        let before = state(&doc);
        for hidden in [false, true] {
            let refused = set_template_hidden(&mut doc, "More", hidden).unwrap_err();
            assert!(matches!(&refused, OrganizeError::Invalid(why) if why.contains("named More") && why.contains("different page")), "{refused:?}");
            assert_eq!(state(&doc), before, "{visible}, hidden {hidden}: nothing changed");
            assert!(!doc.is_modified(), "{visible}, hidden {hidden}");
        }
    }
    // Both trees name page 5, which is not among the pages: showing it leaves one name.
    let mut doc = build(&bodies("(More) 5 0 R").iter().map(String::as_str).collect::<Vec<_>>());
    set_template_hidden(&mut doc, "More", false).unwrap();
    assert_eq!(templates(&doc), [Template { name: "More".into(), hidden: false }]);
    assert_eq!(pages(&doc).unwrap().iter().map(|p| p.obj.num).collect::<Vec<_>>(), [3, 10, 5]);
}

/// The names in the `/Names` of leaf `n`.
fn leaf_names(doc: &Document, n: u32) -> Vec<String> {
    let leaf = doc.get(ObjRef::new(n, 0));
    let pairs = leaf.as_dict().and_then(|d| d.get(b"Names")).and_then(Object::as_array).cloned().unwrap_or_default();
    pairs.chunks(2).filter_map(|p| p[0].as_string().map(PdfString::to_text)).collect()
}

/// A template's field that calculates, and is its own widget, is split when a copy joins it:
/// the calculation goes to the new parent field, and `/CO` went on naming the widget, which
/// calculates nothing, so the field ran after every listed calculation and a total reading it
/// used its old value. `/CO` names the field now, at the place it had, however it is held.
#[test]
fn a_calculated_field_that_is_split_keeps_its_place_in_the_order() {
    let calculated = "<< /FT /Tx /T (Extra) /V (x) /Subtype /Widget /Rect [20 100 180 120] /P 5 0 R /AA << /C 12 0 R >> >>";
    for (form, order) in [
        ("<< /Fields [10 0 R 7 0 R 11 0 R] /CO [10 0 R 7 0 R 11 0 R] >>", "null"),
        ("<< /Fields [10 0 R 7 0 R 11 0 R] /CO 14 0 R >>", "[10 0 R 7 0 R 11 0 R]"),
    ] {
        for form_object in [false, true] {
            let mut bodies: Vec<String> = form_bodies().iter().map(|b| b.to_string()).collect();
            let entry = if form_object { "13 0 R".to_owned() } else { form.to_owned() };
            bodies[0] = format!("<< /Type /Catalog /Pages 2 0 R /Names << /Templates 6 0 R >> /AcroForm {entry} >>");
            bodies[6] = calculated.to_owned();
            bodies.push("<< /FT /Tx /T (First) /AA << /C 12 0 R >> >>".to_owned());
            bodies.push("<< /FT /Tx /T (Total) /AA << /C 12 0 R >> >>".to_owned());
            bodies.push("<< /S /JavaScript /JS (event.value = 1;) >>".to_owned());
            bodies.push(form.to_owned());
            bodies.push(order.to_owned());
            let bodies: Vec<&str> = bodies.iter().map(String::as_str).collect();
            let mut doc = build(&bodies);
            spawn_template(&mut doc, "More", 1, false).unwrap();
            let doc = reopen(&doc);
            let catalog = doc.get(doc.root().unwrap()).as_dict().cloned().unwrap();
            let form = doc.resolve(catalog.get(b"AcroForm").unwrap()).as_dict().cloned().unwrap();
            let order = doc.resolve(form.get(b"CO").unwrap()).as_array().cloned().unwrap();
            let names: Vec<String> = order.iter().filter_map(Object::as_ref).map(|r| full_name(&doc, r)).collect();
            assert_eq!(names, ["First", "Extra", "Total"], "form object: {form_object}");
            // The entry is the field that holds the calculation, not the widget left of it.
            let field = doc.get(order[1].as_ref().unwrap()).as_dict().cloned().unwrap();
            assert!(field.contains(b"AA") && field.contains(b"Kids") && !field.contains(b"Subtype"), "form object: {form_object}: {field:?}");
            let fields = doc.resolve(form.get(b"Fields").unwrap()).as_array().cloned().unwrap();
            assert_eq!(fields, order, "the form lists the same three fields");
        }
    }
}

/// Two pages and a third, `T`, that links into the document every way a page can: a hidden
/// template (`hidden`), or the document's third page. Page 1 holds the field `Other`.
fn linked(hidden: bool) -> Document {
    let (catalog, kids, kind) = if hidden {
        ("/Templates << /Names [(T) 5 0 R] >>", "[3 0 R 4 0 R] /Count 2", "/Type /Template /MediaBox [0 0 200 300]")
    } else {
        ("", "[3 0 R 4 0 R 5 0 R] /Count 3", "/Type /Page /Parent 2 0 R")
    };
    build(&[
        &format!(
            "<< /Type /Catalog /Pages 2 0 R /Names << {catalog} /Dests << /Names [(two) [4 0 R /Fit]] >> >> /AcroForm << /Fields [11 0 R 12 0 R] >> >>"
        ),
        &format!("<< /Type /Pages /Kids {kids} /MediaBox [0 0 200 300] >>"),
        "<< /Type /Page /Parent 2 0 R /Annots [11 0 R] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        &format!("<< {kind} /Annots [6 0 R 7 0 R 8 0 R 9 0 R 10 0 R 12 0 R] /AA << /O << /S /GoTo /D [3 0 R /Fit] >> >> >>"),
        "<< /Type /Annot /Subtype /Link /Rect [10 10 50 30] /Dest [4 0 R /Fit] >>",
        "<< /Type /Annot /Subtype /Link /Rect [10 40 50 60] /A << /S /GoTo /D [3 0 R /Fit] /Next << /S /GoTo /D [4 0 R /XYZ 0 0 0] /Next << /S /URI /URI (https://example.com) >> >> >> >>",
        "<< /Type /Annot /Subtype /Link /Rect [10 70 50 90] /Dest (two) >>",
        "<< /Type /Annot /Subtype /Link /Rect [10 100 50 120] /Dest [5 0 R /Fit] >>",
        "<< /Type /Annot /Subtype /Link /Rect [10 130 50 150] /A << /S /GoTo /D (two) >> >>",
        "<< /FT /Tx /T (Other) /Subtype /Widget /Rect [20 100 180 120] /P 3 0 R >>",
        "<< /FT /Btn /Ff 65536 /T (Go) /Subtype /Widget /Rect [20 200 180 220] /P 5 0 R /A << /S /Hide /T [11 0 R] /Next << /S /ResetForm /Fields [11 0 R] >> >> /AA << /U << /S /GoTo /D [4 0 R /Fit] >> >> >>",
    ])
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
        // A page is told by its reference: it is not looked into.
        value = if step.parse::<usize>().is_ok() { next } else { doc.resolve(&next).as_ref().clone() };
    }
    value
}

/// The copy of [`linked`]'s page `T` at page `copy` (0-based) goes where `T` goes.
fn assert_copy_links_as_the_original(doc: &Document, copy: usize) {
    let all = pages(doc).unwrap();
    let (one, two, copied) = (Object::Ref(all[0].obj), Object::Ref(all[1].obj), all[copy].obj);
    assert_eq!(
        (one.clone(), two.clone()),
        (Object::Ref(ObjRef::new(3, 0)), Object::Ref(ObjRef::new(4, 0))),
        "the pages linked to are the document's own"
    );
    let page = Object::Ref(copied);
    let annots = at(doc, &page, &["Annots"]).as_array().cloned().expect("annotations");
    assert_eq!(annots.len(), 6);
    let name = Object::String(pdfcraft_cos::PdfString::literal(b"two".to_vec()));
    // A destination written out: the page it names, and the rest of it.
    assert_eq!(at(doc, &annots[0], &["Dest"]), Object::Array(vec![two.clone(), Object::name("Fit")]));
    // A GoTo action keeps its page and the actions after it, each with its own.
    assert_eq!(at(doc, &annots[1], &["A", "S"]), Object::name("GoTo"));
    assert_eq!(at(doc, &annots[1], &["A", "D", "0"]), one);
    assert_eq!(at(doc, &annots[1], &["A", "Next", "D", "0"]), two);
    assert_eq!(at(doc, &annots[1], &["A", "Next", "D", "1"]), Object::name("XYZ"));
    assert_eq!(at(doc, &annots[1], &["A", "Next", "Next", "S"]), Object::name("URI"));
    // A named destination stays a name: the document's name tree says where it goes.
    assert_eq!(at(doc, &annots[2], &["Dest"]), name);
    assert_eq!(at(doc, &annots[4], &["A", "D"]), name);
    // A link from the page to itself goes to the copy, not back to the original.
    assert_eq!(at(doc, &annots[3], &["Dest", "0"]), page);
    // A field's actions: the field on another page they name is that field, not a copy of it.
    let other = Object::Ref(ObjRef::new(11, 0));
    let button = annots.iter().find(|a| at(doc, a, &["Subtype"]) == Object::name("Widget")).expect("the button's widget");
    assert_eq!(at(doc, button, &["A", "T"]), Object::Array(vec![other.clone()]));
    assert_eq!(at(doc, button, &["A", "Next", "Fields"]), Object::Array(vec![other]));
    assert_eq!(at(doc, button, &["AA", "U", "D", "0"]), two);
    // The page's own action.
    assert_eq!(at(doc, &page, &["AA", "O", "D", "0"]), one);
    // No page came along a second time for being pointed at.
    let page_objects = doc
        .object_numbers()
        .into_iter()
        .filter(|n| doc.get(ObjRef::new(*n, doc.generation(*n))).as_dict().is_some_and(|d| d.name(b"Type") == Some(b"Page")))
        .count();
    assert_eq!(page_objects, all.len());
    assert_eq!(one, Object::Ref(all[0].obj));
}

/// One page with the field `Other`, and a hidden template `T` whose page holds `Extra` (its
/// own widget), `Group.Item` (a field with a widget below it) and the button `Go`, and names
/// its own fields by their objects every way an action can: in a link's action, in a `/Next`
/// chain, in the button's `/AA` and the page's, in lists written in place and one held in an
/// object of its own, in a list of fields to leave out, and as what a Hide action hides.
fn acting() -> Document {
    build(&[
        "<< /Type /Catalog /Pages 2 0 R /Names << /Templates << /Names [(T) 4 0 R] >> >> /AcroForm << /Fields [5 0 R 6 0 R 9 0 R 13 0 R] >> >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R /Annots [13 0 R] >>",
        "<< /Type /Template /MediaBox [0 0 200 300] /Annots [5 0 R 8 0 R 9 0 R 10 0 R] /AA << /O << /S /ResetForm /Fields [5 0 R 7 0 R] >> >> >>",
        "<< /FT /Tx /T (Extra) /Subtype /Widget /Rect [20 100 180 120] /P 4 0 R >>",
        "<< /T (Group) /Kids [7 0 R] >>",
        "<< /FT /Tx /T (Item) /Parent 6 0 R /Kids [8 0 R] >>",
        "<< /Type /Annot /Subtype /Widget /Parent 7 0 R /Rect [20 130 180 150] /P 4 0 R >>",
        "<< /FT /Btn /Ff 65536 /T (Go) /Subtype /Widget /Rect [20 200 180 220] /P 4 0 R \
         /A << /S /ResetForm /Fields [5 0 R 7 0 R 6 0 R 13 0 R] /Next << /S /SubmitForm /F (x) /Fields 11 0 R \
         /Next << /S /Hide /T [7 0 R 5 0 R] /Next << /S /Hide /T 6 0 R >> >> >> >> /AA << /U << /S /ResetForm /Fields [7 0 R] >> >> >>",
        "<< /Type /Annot /Subtype /Link /Rect [10 10 50 30] /A 12 0 R >>",
        "[5 0 R 7 0 R]",
        "<< /S /ResetForm /Flags 1 /Fields [9 0 R 5 0 R] >>",
        "<< /FT /Tx /T (Other) /Subtype /Widget /Rect [20 100 180 120] /P 3 0 R >>",
    ])
}

/// Every field of the form: what its `/Fields` lists, and their `/Kids` that have a name.
fn form_fields(doc: &Document) -> HashSet<ObjRef> {
    let catalog = Object::Ref(doc.root().expect("a catalog"));
    let mut pending: Vec<ObjRef> = at(doc, &catalog, &["AcroForm", "Fields"]).as_array().into_iter().flatten().filter_map(Object::as_ref).collect();
    let mut fields = HashSet::new();
    while let Some(node) = pending.pop() {
        let d = doc.get(node).as_dict().cloned().unwrap_or_default();
        if d.contains(b"T") && fields.insert(node) {
            pending
                .extend(d.get(b"Kids").map(|k| doc.resolve(k)).and_then(|k| k.as_array().cloned()).into_iter().flatten().filter_map(|k| k.as_ref()));
        }
    }
    fields
}

/// The fields the list at `path` from `from` names, each by its full name, in order: every
/// entry is a field of the form, and no object left out of it.
fn names_listed(doc: &Document, from: &Object, path: &[&str]) -> Vec<String> {
    let fields = form_fields(doc);
    let listed = at(doc, from, path);
    let entries = listed.as_array().cloned().unwrap_or_else(|| panic!("{path:?} is no list: {listed:?}"));
    entries
        .iter()
        .map(|entry| {
            let field = entry.as_ref().unwrap_or_else(|| panic!("{path:?} lists {entry:?}"));
            assert!(fields.contains(&field), "{path:?} lists {field:?}, which is no field of the form: {:?}", doc.get(field));
            full_name(doc, field)
        })
        .collect()
}

/// A page spawned without renaming shares the template's fields, and its actions name those
/// fields. The copied actions named the copies of the fields, which leave the form when
/// their widgets join the originals: the copied page's Reset button reset nothing. And where
/// an original that was its own widget is split, the template's own lists name the field it
/// became, not the widget left of it.
#[test]
fn a_spawned_page_acts_on_the_fields_it_shares() {
    let mut doc = acting();
    assert_eq!(spawn_template(&mut doc, "T", 1, false), Ok(1));
    for doc in [reopen(&doc), doc] {
        assert_eq!(listed_fields(&doc), ["Extra", "Go", "Group", "Other"]);
        let copy = Object::Ref(pages(&doc).unwrap()[1].obj);
        let template = Object::Ref(template_page(&doc, "T").unwrap());
        for (page, which) in [(&copy, "the copy"), (&template, "the template")] {
            let annots = at(&doc, page, &["Annots"]).as_array().cloned().expect("annotations");
            let (button, link) = (&annots[2], &annots[3]);
            assert_eq!(names_listed(&doc, button, &["A", "Fields"]), ["Extra", "Group.Item", "Group", "Other"], "{which}");
            assert_eq!(names_listed(&doc, button, &["A", "Next", "Fields"]), ["Extra", "Group.Item"], "{which}");
            assert_eq!(names_listed(&doc, button, &["AA", "U", "Fields"]), ["Group.Item"], "{which}");
            assert_eq!(names_listed(&doc, page, &["AA", "O", "Fields"]), ["Extra", "Group.Item"], "{which}");
            assert_eq!(names_listed(&doc, link, &["A", "Fields"]), ["Go", "Extra"], "{which}");
            // What a Hide action hides: a field with widgets below it is the shared field,
            // and a widget is the widget on the action's own page.
            let hidden = at(&doc, button, &["A", "Next", "Next", "T"]).as_array().cloned().expect("a list");
            let item = hidden.first().and_then(Object::as_ref).expect("a field");
            assert!(form_fields(&doc).contains(&item), "{which}");
            assert_eq!(full_name(&doc, item), "Group.Item", "{which}");
            assert_eq!(hidden.get(1), annots.first(), "{which}: the widget of Extra on this page");
            // A lone field is one reference in the template, and a list of one in the copy.
            let group = at(&doc, button, &["A", "Next", "Next", "Next"]).as_dict().and_then(|hide| hide.get(b"T").cloned()).expect("what is hidden");
            let group = group.as_array().and_then(|list| list.first().cloned()).unwrap_or(group).as_ref().expect("a field");
            assert!(form_fields(&doc).contains(&group), "{which}");
            assert_eq!(full_name(&doc, group), "Group", "{which}");
        }
        // One field each, with a widget on both pages.
        for field in form_fields(&doc) {
            let d = doc.get(field).as_dict().cloned().unwrap();
            let widgets = d.get(b"Kids").map(|k| doc.resolve(k)).and_then(|k| k.as_array().map(Vec::len));
            match full_name(&doc, field).as_str() {
                "Extra" | "Group.Item" | "Go" => assert_eq!(widgets, Some(2), "{d:?}"),
                "Group" => assert_eq!(widgets, Some(1), "{d:?}"),
                _ => assert_eq!(widgets, None, "{d:?}"),
            }
        }
    }
}

/// A copied page's action that lists a field which is its own widget lists the field. The
/// widget's copy is split into a field and its widget, and the copied list went on naming
/// the widget, which is no field: the copy's Reset button reset nothing. Copied into another
/// document or within its own, the list names the field the widget was given.
#[test]
fn a_copied_action_lists_the_field_a_widget_was_split_into() {
    let bodies = [
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R] >> >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 5 0 R] /AA << /O << /S /ResetForm /Fields 6 0 R >> >> >>",
        "<< /FT /Tx /T (Extra) /Subtype /Widget /Rect [20 100 180 120] /P 3 0 R >>",
        "<< /FT /Btn /Ff 65536 /T (Go) /Subtype /Widget /Rect [20 200 180 220] /P 3 0 R \
         /A << /S /ResetForm /Fields [4 0 R] /Next << /S /SubmitForm /F (x) /Fields [5 0 R 4 0 R] /Next << /S /Hide /T 4 0 R >> >> >> >>",
        "[4 0 R 5 0 R]",
    ];
    let check = |doc: &Document, at_page: usize, first_copy: usize| {
        let page = Object::Ref(pages(doc).unwrap()[at_page].obj);
        let annots = at(doc, &page, &["Annots"]).as_array().cloned().expect("annotations");
        assert_eq!(names_listed(doc, &annots[1], &["A", "Fields"]), ["Extra"]);
        assert_eq!(names_listed(doc, &annots[1], &["A", "Next", "Fields"]), ["Go", "Extra"]);
        assert_eq!(names_listed(doc, &page, &["AA", "O", "Fields"]), ["Extra", "Go"]);
        // What is hidden is a widget still: the one on the page, or on the page's first copy
        // when it is copied twice at once.
        let first = Object::Ref(pages(doc).unwrap()[first_copy].obj);
        let widget = at(doc, &first, &["Annots"]).as_array().and_then(|annots| annots.first().cloned()).expect("a widget");
        let hide = at(doc, &annots[1], &["A", "Next", "Next"]).as_dict().and_then(|hide| hide.get(b"T").cloned()).expect("what is hidden");
        assert_eq!(hide.as_array().and_then(|list| list.first()).unwrap_or(&hide), &widget);
    };
    // Into another document.
    let src = build(&bodies);
    let mut dst = build(&[
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R >>",
    ]);
    crate::import_pages(&mut dst, &src, &[0], 1).unwrap();
    check(&dst, 1, 1);
    check(&reopen(&dst), 1, 1);
    // Twice into it: the second page's widgets join the first copy's fields.
    let mut twice = build(&[
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 9 9] >>",
    ]);
    crate::import_pages(&mut twice, &src, &[0, 0], 1).unwrap();
    check(&twice, 1, 1);
    check(&twice, 2, 1);
    // And within its own.
    let mut doc = build(&bodies);
    crate::duplicate_pages(&mut doc, &[0], None).unwrap();
    check(&doc, 1, 1);
}

/// Renamed, the copy's fields are fields of their own, and its actions name those.
#[test]
fn a_spawned_page_with_fields_of_its_own_acts_on_them() {
    let mut doc = acting();
    assert_eq!(spawn_template(&mut doc, "T", 1, true), Ok(1));
    let copy = Object::Ref(pages(&doc).unwrap()[1].obj);
    let annots = at(&doc, &copy, &["Annots"]).as_array().cloned().expect("annotations");
    assert_eq!(names_listed(&doc, &annots[2], &["A", "Fields"]), ["P1.T.Extra", "P1.T.Group.Item", "P1.T.Group", "Other"]);
    assert_eq!(names_listed(&doc, &copy, &["AA", "O", "Fields"]), ["P1.T.Extra", "P1.T.Group.Item"]);
    // The template's own actions are as they were.
    let template = Object::Ref(template_page(&doc, "T").unwrap());
    assert_eq!(names_listed(&doc, &template, &["AA", "O", "Fields"]), ["Extra", "Group.Item"]);
}

/// Two pages, `A` (object 3) and `T` (object 4: a hidden template, or the second page), that
/// link to each other and to themselves by name, every way a named destination is written:
/// the name tree and the catalog's `/Dests`, a link's `/Dest` and a GoTo action's `/D`, alone,
/// in a `/Next` chain, in a widget's `/AA` and in the page's. `far` names page 5, which the
/// tests leave alone.
fn named(hidden: bool) -> Document {
    let (templates, kids, kind) = if hidden {
        ("/Templates << /Names [(T) 4 0 R] >>", "[3 0 R 5 0 R] /Count 2", "/Type /Template /MediaBox [0 0 200 300]")
    } else {
        ("", "[3 0 R 4 0 R 5 0 R] /Count 3", "/Type /Page /Parent 2 0 R")
    };
    build(&[
        &format!(
            "<< /Type /Catalog /Pages 2 0 R /Dests << /old [4 0 R /FitH 250] >> /AcroForm << /Fields [11 0 R] >> \
             /Names << {templates} /Dests << /Names [(a) [3 0 R /Fit] (far) [5 0 R /Fit] (t) << /D [4 0 R /XYZ 10 20 0] >>] >> >> >>"
        ),
        &format!("<< /Type /Pages /Kids {kids} /MediaBox [0 0 200 300] >>"),
        "<< /Type /Page /Parent 2 0 R /Annots [6 0 R] >>",
        &format!("<< {kind} /Annots [7 0 R 8 0 R 9 0 R 10 0 R 11 0 R] /AA << /O << /S /GoTo /D (t) >> >> >>"),
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Annot /Subtype /Link /Rect [10 10 50 30] /Dest (t) >>",
        "<< /Type /Annot /Subtype /Link /Rect [10 10 50 30] /Dest (t) >>",
        "<< /Type /Annot /Subtype /Link /Rect [10 40 50 60] /A << /S /GoTo /D (a) /Next << /S /GoTo /D /old /Next 12 0 R >> >> >>",
        "<< /Type /Annot /Subtype /Link /Rect [10 70 50 90] /Dest (far) >>",
        "<< /Type /Annot /Subtype /Link /Rect [10 100 50 120] /Dest /old >>",
        "<< /FT /Btn /Ff 65536 /T (Go) /Subtype /Widget /Rect [20 200 180 220] /P 4 0 R /AA << /U << /S /GoTo /D (t) >> >> >>",
        "<< /S /GoTo /D (far) /Next << /S /GoTo /D (missing) >> >>",
    ])
}

/// The copy of [`named`]'s page `T` at page `copy` (0-based): a name for a page copied with
/// it (`T` itself, and `A` when its copy is page `a_copy`) is written out to that copy, and
/// any other name stays the name.
fn assert_names_follow_the_copies(doc: &Document, copy: usize, a_copy: Option<usize>) {
    let all = pages(doc).unwrap();
    let page = Object::Ref(all[copy].obj);
    let string = |name: &[u8]| Object::String(pdfcraft_cos::PdfString::literal(name.to_vec()));
    let annots = at(doc, &page, &["Annots"]).as_array().cloned().expect("annotations");
    assert_eq!(annots.len(), 5);
    // The page's own name: the destination written out to the copy, fit and coordinates kept.
    let own = Object::Array(vec![page.clone(), Object::name("XYZ"), Object::Int(10), Object::Int(20), Object::Int(0)]);
    assert_eq!(at(doc, &annots[0], &["Dest"]), own);
    assert_eq!(at(doc, &annots[4], &["AA", "U", "D"]), own);
    assert_eq!(at(doc, &page, &["AA", "O", "D"]), own);
    // By the catalog's `/Dests`, from a link and from an action in a chain.
    let old = Object::Array(vec![page.clone(), Object::name("FitH"), Object::Int(250)]);
    assert_eq!(at(doc, &annots[3], &["Dest"]), old);
    assert_eq!(at(doc, &annots[1], &["A", "Next", "D"]), old);
    // The other page's name: to its copy when it is copied too, and the name when it is not.
    match a_copy {
        Some(a) => assert_eq!(at(doc, &annots[1], &["A", "D"]), Object::Array(vec![Object::Ref(all[a].obj), Object::name("Fit")])),
        None => assert_eq!(at(doc, &annots[1], &["A", "D"]), string(b"a")),
    }
    // A page that is not copied, and a name the document does not have: the names stay.
    assert_eq!(at(doc, &annots[2], &["Dest"]), string(b"far"));
    assert_eq!(at(doc, &annots[1], &["A", "Next", "Next", "D"]), string(b"far"));
    assert_eq!(at(doc, &annots[1], &["A", "Next", "Next", "Next", "D"]), string(b"missing"));
}

/// [`named`]'s names still lead to the original page `T`, whose own links are as they were.
fn assert_the_original_keeps_its_names(doc: &Document, original: ObjRef) {
    let string = |name: &[u8]| Object::String(pdfcraft_cos::PdfString::literal(name.to_vec()));
    let catalog = Object::Ref(doc.root().expect("a catalog"));
    assert_eq!(at(doc, &catalog, &["Names", "Dests", "Names", "5", "D", "0"]), Object::Ref(original));
    assert_eq!(at(doc, &catalog, &["Dests", "old", "0"]), Object::Ref(original));
    let annots = at(doc, &Object::Ref(original), &["Annots"]).as_array().cloned().expect("annotations");
    assert_eq!(at(doc, &annots[0], &["Dest"]), string(b"t"));
    assert_eq!(at(doc, &annots[1], &["A", "D"]), string(b"a"));
    assert_eq!(at(doc, &annots[3], &["Dest"]), Object::name("old"));
    assert_eq!(at(doc, &Object::Ref(original), &["AA", "O", "D"]), string(b"t"));
}

/// Duplicated pages that link to each other, or to themselves, by name: the copies link to
/// the copies. They were copied with the names as they are, which the document resolves to
/// the originals, so every such link on a copy went back to the page it was copied from.
#[test]
fn duplicated_pages_follow_named_links_to_their_copies() {
    // Both pages: `a` and `t` go to the copies.
    let mut doc = named(false);
    crate::duplicate_pages(&mut doc, &[0, 1], None).unwrap();
    assert_eq!(pages(&doc).unwrap().len(), 5);
    assert_names_follow_the_copies(&doc, 3, Some(2));
    assert_the_original_keeps_its_names(&doc, ObjRef::new(4, 0));
    // The copy of `A` links to the copy of `T`.
    let a = Object::Ref(pages(&doc).unwrap()[2].obj);
    let link = at(&doc, &a, &["Annots", "0"]);
    assert_eq!(at(&doc, &link, &["Dest", "0"]), Object::Ref(pages(&doc).unwrap()[3].obj));
    // `T` alone: `a` names a page that stays where it is.
    let mut doc = named(false);
    crate::duplicate_pages(&mut doc, &[1], None).unwrap();
    assert_names_follow_the_copies(&doc, 2, None);
    // Saved and read again, the copy's links are there.
    let saved = Document::open(Arc::new(write_full(&doc, &SaveOptions::default()).unwrap())).unwrap();
    assert_names_follow_the_copies(&saved, 2, None);
    assert_the_original_keeps_its_names(&saved, pages(&saved).unwrap()[1].obj);
}

/// A page spawned from a template that links to itself by name links to itself, as a
/// duplicated page does: the two are one copy.
#[test]
fn a_spawned_page_follows_named_links_to_itself() {
    for rename in [false, true] {
        let mut doc = named(true);
        assert_eq!(spawn_template(&mut doc, "T", 1, rename), Ok(1));
        assert_names_follow_the_copies(&doc, 1, None);
        assert_the_original_keeps_its_names(&doc, ObjRef::new(4, 0));
    }
}

/// A page spawned from a template links where the template does. The copy used to be made as
/// a page of another document is, for which the document's other pages are left behind: every
/// destination to one of them was dropped, and the link did nothing.
#[test]
fn a_spawned_page_keeps_its_links_into_the_document() {
    for rename in [false, true] {
        let mut doc = linked(true);
        assert_eq!(spawn_template(&mut doc, "T", 2, rename), Ok(2));
        assert_copy_links_as_the_original(&doc, 2);
        // And saved, the document reads the same.
        let saved = Document::open(Arc::new(write_full(&doc, &SaveOptions::default()).unwrap())).unwrap();
        assert_eq!(pages(&saved).unwrap().len(), 3);
    }
}

/// So does a duplicated page, which is copied the same way.
#[test]
fn a_duplicated_page_keeps_its_links_into_the_document() {
    let mut doc = linked(false);
    crate::duplicate_pages(&mut doc, &[2], None).unwrap();
    assert_copy_links_as_the_original(&doc, 3);
    // The original still goes where it went.
    let original = Object::Ref(pages(&doc).unwrap()[2].obj);
    assert_eq!(at(&doc, &original, &["Annots", "0"]), Object::Ref(ObjRef::new(6, 0)));
    assert_eq!(at(&doc, &Object::Ref(ObjRef::new(9, 0)), &["Dest", "0"]), original);
}

/// A page spawned from a template joins the label range it lands in, and the ranges after it
/// move on with their pages. They used to stay at their indices: a copy put before the first
/// page left `Appendix-1` on the page that had been `i`.
#[test]
fn a_spawned_page_moves_the_label_ranges_after_it() {
    use crate::{LabelRange, LabelStyle};
    let labelled = || {
        let mut doc = linked(true);
        let ranges = [
            LabelRange { start: 0, style: LabelStyle::LowerRoman, prefix: String::new(), first: 1 },
            LabelRange { start: 1, style: LabelStyle::Decimal, prefix: "Appendix-".into(), first: 1 },
        ];
        crate::set_page_label_ranges(&mut doc, &ranges).unwrap();
        assert_eq!(crate::page_labels(&doc).unwrap(), ["i", "Appendix-1"]);
        doc
    };
    for (at, expected) in [(0, ["i", "ii", "Appendix-1"]), (1, ["i", "ii", "Appendix-1"]), (2, ["i", "Appendix-1", "Appendix-2"])] {
        for rename in [false, true] {
            let mut doc = labelled();
            let (first, second) = (pages(&doc).unwrap()[0].obj, pages(&doc).unwrap()[1].obj);
            assert_eq!(spawn_template(&mut doc, "T", at, rename), Ok(at));
            let labels = crate::page_labels(&doc).unwrap();
            assert_eq!(labels, expected, "spawned at {at}");
            // The page that was Appendix-1 still is.
            let now = pages(&doc).unwrap().iter().position(|p| p.obj == second).unwrap();
            assert_eq!(labels[now], "Appendix-1");
            assert_eq!(pages(&doc).unwrap().iter().position(|p| p.obj == first), Some(usize::from(at == 0)));
        }
    }
    // A template shown goes last and joins the last range; hidden again, the labels are back.
    let mut doc = labelled();
    set_template_hidden(&mut doc, "T", false).unwrap();
    assert_eq!(crate::page_labels(&doc).unwrap(), ["i", "Appendix-1", "Appendix-2"]);
    set_template_hidden(&mut doc, "T", true).unwrap();
    assert_eq!(crate::page_labels(&doc).unwrap(), ["i", "Appendix-1"]);
}

/// Two visible pages, the second named `Cover`, `Front` and (in UTF-16) `Title` in `/Pages`,
/// among names of the first page; `templates` is the catalog's `/Templates` entry, if any.
fn aliased(templates: &str) -> Document {
    build(&[
        &format!("<< /Type /Catalog /Pages 2 0 R /Names << /Pages 5 0 R {templates} >> >>"),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Kids [6 0 R 7 0 R] >>",
        "<< /Limits [(Alpha) (Cover)] /Names [(Alpha) 3 0 R (Cover) 4 0 R] >>",
        "<< /Limits [(Front) (Zed)] /Names [(Front) 4 0 R <FEFF005400690074006C0065> 4 0 R (Zed) 3 0 R] >>",
        "<< /Names [(Hidden) 9 0 R] >>",
        "<< /Type /Template >>",
    ])
}

/// The names each tree has, as text, with the number of the object each names.
fn named_in(doc: &Document, tree: &[u8]) -> Vec<(String, u32)> {
    all_entries(doc, tree).0.iter().map(|(key, value)| (text(key), value.as_ref().map_or(0, |r| r.num))).collect()
}

fn names_of(pairs: &[(&str, u32)]) -> Vec<(String, u32)> {
    pairs.iter().map(|(name, num)| ((*name).to_string(), *num)).collect()
}

/// A page with several names moves with all of them. Hiding it moved the one name that was
/// asked for: the others stayed in `/Pages` for a page that was no page any more, so the
/// template was listed as hidden and as visible at once. Showing it again brings all back.
#[test]
fn every_name_of_a_page_moves_with_it() {
    for asked in ["Cover", "Front", "Title"] {
        let mut doc = aliased("");
        set_template_hidden(&mut doc, asked, true).unwrap();
        assert_eq!(named_in(&doc, b"Pages"), names_of(&[("Alpha", 3), ("Zed", 3)]), "hiding {asked}");
        assert_eq!(named_in(&doc, b"Templates"), names_of(&[("Cover", 4), ("Front", 4), ("Title", 4)]), "hiding {asked}");
        assert_eq!(pages(&doc).unwrap().iter().map(|p| p.obj.num).collect::<Vec<_>>(), [3]);
        let listed = templates(&doc);
        assert_eq!(listed.iter().filter(|t| t.hidden).count(), 3, "{listed:?}");
        assert!(template_pages(&doc).iter().take(3).all(|page| page.as_ref().is_some_and(|page| page.at.is_none())));
        assert_eq!(page_count(&reopen(&doc)).unwrap(), 1);
        // And back, by any of its names.
        set_template_hidden(&mut doc, "Front", false).unwrap();
        assert_eq!(named_in(&doc, b"Templates"), [], "showing after hiding {asked}");
        let mut visible = named_in(&doc, b"Pages");
        visible.sort();
        assert_eq!(visible, names_of(&[("Alpha", 3), ("Cover", 4), ("Front", 4), ("Title", 4), ("Zed", 3)]));
        assert_eq!(pages(&doc).unwrap().iter().map(|p| p.obj.num).collect::<Vec<_>>(), [3, 4]);
        assert_eq!(page_count(&reopen(&doc)).unwrap(), 2);
    }
}

/// When one of a page's names can't move, none does: the other tree has that name for another
/// page, or has no one place for it. The document is as it was, not with some names moved.
#[test]
fn names_that_cannot_all_move_stay_where_they_are() {
    let state = |doc: &Document| {
        let objects: Vec<Object> = doc.object_numbers().into_iter().map(|n| doc.get(ObjRef::new(n, 0)).as_ref().clone()).collect();
        (named_in(doc, b"Templates"), named_in(doc, b"Pages"), page_count(doc).unwrap(), objects)
    };
    // `/Templates` has `Title` for another page (the last of the page's names to be moved),
    // and then a leaf whose pairs can't be told apart, where `Front` would belong.
    for (what, templates, why) in [
        ("a name taken", "/Templates << /Names [(Title) 9 0 R] >>", "named Title"),
        (
            "a name without a place",
            "/Templates << /Kids [<< /Limits [(Dog) (Zebra)] /Names [(Dog) 9 0 R /Odd 9 0 R (Zebra) 9 0 R] >>] >>",
            "can't be shown or hidden",
        ),
    ] {
        let mut doc = aliased(templates);
        let before = state(&doc);
        let refused = set_template_hidden(&mut doc, "Cover", true).unwrap_err();
        assert!(matches!(&refused, OrganizeError::Invalid(said) if said.contains(why)), "{what}: {refused:?}");
        assert_eq!(state(&doc), before, "{what}: nothing changed");
        assert!(!doc.is_modified(), "{what}");
    }
}

/// A hostile file names one page in both trees at once, under different names. Hiding it by
/// its visible name moves that name to the hidden ones, where the other is already. Showing it
/// by its hidden name is refused, as it is a page of the document already, and changes
/// nothing; hiding by the hidden name changes nothing either.
#[test]
fn a_page_named_in_both_trees_is_never_left_worse() {
    let both = || aliased("/Templates << /Names [(Other) 4 0 R] >>");
    let mut doc = both();
    let before = (named_in(&doc, b"Templates"), named_in(&doc, b"Pages"));
    let refused = set_template_hidden(&mut doc, "Other", false).unwrap_err();
    assert!(refused.to_string().contains("already a page of the document"), "{refused}");
    set_template_hidden(&mut doc, "Other", true).unwrap();
    assert_eq!((named_in(&doc, b"Templates"), named_in(&doc, b"Pages")), before);
    assert!(!doc.is_modified());
    set_template_hidden(&mut doc, "Cover", true).unwrap();
    assert_eq!(named_in(&doc, b"Pages"), names_of(&[("Alpha", 3), ("Zed", 3)]));
    let mut hidden = named_in(&doc, b"Templates");
    hidden.sort();
    assert_eq!(hidden, names_of(&[("Cover", 4), ("Front", 4), ("Other", 4), ("Title", 4)]));
    assert_eq!(page_count(&reopen(&doc)).unwrap(), 1);
    // A copy of it is still made by any of its names.
    assert_eq!(spawn_template(&mut doc, "Other", 1, false).unwrap(), 1);
    assert_eq!(page_count(&doc).unwrap(), 2);
}

/// A deleted page takes its names in `/Pages` with it: they named a visible page that was
/// none, listed as a template that could be neither hidden nor found among the pages. Hidden
/// templates and the names of the pages that stay are as they were.
#[test]
fn a_deleted_page_takes_its_names_with_it() {
    let mut doc = aliased("/Templates 8 0 R");
    crate::delete_pages(&mut doc, &[1]).unwrap();
    assert_eq!(named_in(&doc, b"Pages"), names_of(&[("Alpha", 3), ("Zed", 3)]));
    assert_eq!(named_in(&doc, b"Templates"), names_of(&[("Hidden", 9)]));
    assert_eq!(templates(&doc).iter().filter(|t| !t.hidden).count(), 2);
    assert!(template_pages(&doc).iter().skip(1).all(|page| page.as_ref().is_some_and(|page| page.at == Some(0))));
    let saved = reopen(&doc);
    let page_objects =
        saved.object_numbers().into_iter().filter(|n| saved.get(ObjRef::new(*n, 0)).as_dict().is_some_and(|d| d.name(b"Type") == Some(b"Page")));
    assert_eq!(page_objects.count(), 1, "the deleted page is not in the saved file");
}

/// A listing ends at what it lists: the tree is gone through to the last name listed and no
/// further, and no more of the names is copied than that. The whole tree used to be read,
/// every name and value of it copied, and the result cut afterwards.
#[test]
fn a_listing_reads_no_more_of_a_tree_than_it_lists() {
    // Leaves of 100 names each, 500 of them: 50 000 names.
    let leaves = 500;
    let mut bodies = vec![
        "<< /Type /Catalog /Pages 2 0 R /Names << /Pages 4 0 R >> >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".to_string(),
        "<< /Type /Page /Parent 2 0 R >>".to_string(),
        format!("<< /Kids [{}] >>", (0..leaves).map(|leaf| format!("{} 0 R", leaf + 5)).collect::<Vec<_>>().join(" ")),
    ];
    bodies.extend(
        (0..leaves).map(|leaf| format!("<< /Names [{}] >>", (0..100).map(|i| format!("(N{:05}) 3 0 R ", leaf * 100 + i)).collect::<String>())),
    );
    let doc = build(&bodies.iter().map(String::as_str).collect::<Vec<_>>());
    crate::take_work();
    let listed = templates(&doc);
    assert_eq!(listed.len(), MAX_NAMES);
    assert_eq!(crate::take_work(), MAX_NAMES, "as many names are copied as are listed");
    assert_eq!(listed.last().map(|t| t.name.as_str()), Some("N04095"));
    assert_eq!(template_pages(&doc).len(), MAX_NAMES);
    // A name past the listing is still found, without a copy of the tree.
    crate::take_work();
    let mut doc = doc;
    assert_eq!(spawn_template(&mut doc, "N49999", 1, false).unwrap(), 1);

    // Names of a megabyte each: the listing ends with the bytes it may copy.
    let long = "x".repeat(600 << 10);
    let doc = build(&[
        &format!("<< /Type /Catalog /Pages 2 0 R /Names << /Pages << /Names [(a{long}) 3 0 R (b{long}) 3 0 R (c) 3 0 R] >> >> >>"),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R >>",
    ]);
    assert_eq!(templates(&doc).len(), 1, "the second name is past a megabyte of names");
}

/// A tree whose nodes are written in the array that is their own `/Kids`: every level comes by
/// every node again, which the seen-set (of objects) does not see. Listing and looking up end
/// after a bounded count of nodes, and an edit says the tree is too large.
#[test]
fn a_tree_of_nodes_that_are_their_own_kids_ends() {
    let mut doc = build(&[
        "<< /Type /Catalog /Pages 2 0 R /Names << /Templates << /Kids 5 0 R >> >> >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Template >>",
        "[<< /Kids 5 0 R >> << /Kids 5 0 R >> << /Kids 5 0 R >> << /Kids 5 0 R /Names [(Deep) 4 0 R] >>]",
    ]);
    assert!(templates(&doc).len() <= MAX_NAMES);
    assert!(spawn_template(&mut doc, "Nope", 0, false).is_err());
    // The reader that takes a whole tree in ends too, and says it has not got all of it.
    let (read, whole) = all_entries(&doc, b"Templates");
    assert!(!whole && read.len() < 1 << 22, "{} pairs", read.len());
    let refused = set_template_hidden(&mut doc, "Nope", false).unwrap_err();
    assert!(refused.to_string().contains("too large to go through"), "{refused}");
    assert!(!doc.is_modified());
}

/// More names for one page than are moved at once: refused, with nothing changed.
#[test]
fn a_page_with_too_many_names_is_not_moved() {
    let names: String = (0..MAX_NAMES + 1).map(|i| format!("(N{i:05}) 4 0 R ")).collect();
    let mut doc = build(&[
        &format!("<< /Type /Catalog /Pages 2 0 R /Names << /Pages << /Names [{names}] >> >> >>"),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
    ]);
    let refused = set_template_hidden(&mut doc, "N00007", true).unwrap_err();
    assert!(refused.to_string().contains("more than 4096 names"), "{refused}");
    assert!(!doc.is_modified());
    assert_eq!(page_count(&doc).unwrap(), 2);
}
