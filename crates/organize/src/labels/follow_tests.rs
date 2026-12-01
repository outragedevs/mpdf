//! The page labels after each edit of the page tree ([`super::follow_pages`]).

use std::sync::Arc;

use pdfcraft_cos::{Document, ObjRef, Object, SaveOptions, write_full};

use super::*;
use crate::{delete_pages, duplicate_pages, import_pages, insert_blank_page, move_pages, page_labels, pages, replace_pages, reverse_pages};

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

/// Six pages, `a` to `f` (objects 3 to 8), labelled 1, i, ii, A-1, A-2, C by a number tree
/// with kids: the first page has no range and shows its number, the ranges start at pages 1, 3
/// and 5, and the root, a kid and the label dictionaries carry keys this crate does not know.
fn six() -> Document {
    build(&[
        "<< /Type /Catalog /Pages 2 0 R /PageLabels 9 0 R >>",
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R 7 0 R 8 0 R] /Count 6 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Kids [10 0 R 11 0 R] /Mine (root) >>",
        "<< /Limits [1 1] /Nums [1 12 0 R] >>",
        "<< /Limits [3 5] /Nums [3 << /S /D /P (A-) /Mine true >> 5 13 0 R] >>",
        "<< /S /r /Mine 7 >>",
        "<< /S /A /St 3 >>",
    ])
}

/// Two more pages, `x` and `y`, of another document (with labels of its own, which an insert
/// does not bring along).
fn two() -> Document {
    build(&[
        "<< /Type /Catalog /Pages 2 0 R /PageLabels << /Nums [0 << /S /a >>] >> >>",
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
    ])
}

/// Each page with its label: the pages of [`six`] by their letters, any other page as `+`.
fn labelled(doc: &Document) -> String {
    let labels = page_labels(doc).unwrap();
    let pages = pages(doc).unwrap();
    let name = |page: ObjRef| match page.num {
        n @ 3..=8 => char::from(b'a' + u8::try_from(n - 3).unwrap()).to_string(),
        _ => "+".to_string(),
    };
    pages.iter().zip(labels).map(|(page, label)| format!("{}={label}", name(page.obj))).collect::<Vec<_>>().join(" ")
}

/// The catalog's `/PageLabels` root node.
fn tree(doc: &Document) -> pdfcraft_cos::Dict {
    let catalog = doc.get(doc.root().unwrap()).as_dict().cloned().unwrap();
    doc.resolve(catalog.get(b"PageLabels").unwrap()).as_dict().cloned().unwrap()
}

/// The tree was written again, flat, and lost nothing but its shape: the root's own key, the
/// very label objects (the indirect ones still indirect) and their unknown keys.
fn assert_rewritten_whole(doc: &Document) {
    let root = tree(doc);
    assert!(!root.contains(b"Kids") && !root.contains(b"Limits"), "{root:?}");
    assert!(root.get(b"Mine").is_some(), "the root keeps its own key: {root:?}");
    let nums = root.get(b"Nums").and_then(Object::as_array).cloned().unwrap();
    let values: Vec<&Object> = nums.iter().skip(1).step_by(2).collect();
    assert!(values.contains(&&Object::Ref(ObjRef::new(12, 0))), "{nums:?}");
    assert_eq!(doc.get(ObjRef::new(12, 0)).as_dict().and_then(|d| d.int(b"Mine")), Some(7));
    let direct = values.iter().find_map(|v| v.as_dict()).expect("the label dictionary written in the tree");
    assert_eq!((direct.name(b"S"), direct.get(b"Mine")), (Some(&b"D"[..]), Some(&Object::Bool(true))));
    // Saved in full (the old kid nodes go) and read again, the labels are the same.
    let saved = Document::open(Arc::new(write_full(doc, &SaveOptions::default()).unwrap())).unwrap();
    assert_eq!(page_labels(&saved).unwrap(), page_labels(doc).unwrap());
}

/// The tree is as the file has it: no edit wrote it again.
fn assert_untouched(doc: &Document) {
    assert_eq!(tree(doc), tree(&six()));
}

#[test]
fn the_fixture_reads_as_described() {
    assert_eq!(labelled(&six()), "a=1 b=i c=ii d=A-1 e=A-2 f=C");
}

/// An inserted page joins the range it lands in and the ranges after it move on with their
/// pages. The ranges used to stay at their indices, so every page from the insert on took the
/// label of the page before it.
#[test]
fn an_inserted_blank_page_joins_the_range_it_lands_in() {
    for (at, expected) in [
        // Before the first page, which has no range: no range for the new one either.
        (0, "+=1 a=2 b=i c=ii d=A-1 e=A-2 f=C"),
        // Where a range starts: at the end of the range before, whose pages keep their labels.
        (1, "a=1 +=2 b=i c=ii d=A-1 e=A-2 f=C"),
        (3, "a=1 b=i c=ii +=iii d=A-1 e=A-2 f=C"),
        // Inside a range: it takes the next number and the range's later pages count on.
        (2, "a=1 b=i +=ii c=iii d=A-1 e=A-2 f=C"),
        (4, "a=1 b=i c=ii d=A-1 +=A-2 e=A-3 f=C"),
    ] {
        let mut doc = six();
        insert_blank_page(&mut doc, at, 200.0, 300.0).unwrap();
        assert_eq!(labelled(&doc), expected, "inserted at {at}");
        assert_rewritten_whole(&doc);
    }
    // After the last page no range moves, and the tree is left alone.
    let mut doc = six();
    insert_blank_page(&mut doc, 6, 200.0, 300.0).unwrap();
    assert_eq!(labelled(&doc), "a=1 b=i c=ii d=A-1 e=A-2 f=C +=D");
    assert_untouched(&doc);
}

/// Pages put before the first page join the first range when it starts there: the tree keeps
/// its range for page 0, and the ranges after it move on.
#[test]
fn a_page_inserted_before_page_one_joins_the_first_range() {
    let mut doc = six();
    delete_pages(&mut doc, &[0]).unwrap();
    assert_eq!(labelled(&doc), "b=i c=ii d=A-1 e=A-2 f=C");
    insert_blank_page(&mut doc, 0, 200.0, 300.0).unwrap();
    assert_eq!(labelled(&doc), "+=i b=ii c=iii d=A-1 e=A-2 f=C");
}

#[test]
fn duplicated_pages_join_the_range_they_land_in() {
    let mut doc = six();
    duplicate_pages(&mut doc, &[1], None).unwrap();
    assert_eq!(labelled(&doc), "a=1 b=i +=ii c=iii d=A-1 e=A-2 f=C");
    assert_rewritten_whole(&doc);
    let mut doc = six();
    duplicate_pages(&mut doc, &[4, 5], Some(0)).unwrap();
    assert_eq!(labelled(&doc), "+=1 +=2 a=3 b=i c=ii d=A-1 e=A-2 f=C");
}

#[test]
fn imported_pages_join_the_range_they_land_in() {
    let mut doc = six();
    import_pages(&mut doc, &two(), &[0, 1], 3).unwrap();
    assert_eq!(labelled(&doc), "a=1 b=i c=ii +=iii +=iv d=A-1 e=A-2 f=C");
    assert_rewritten_whole(&doc);
    let mut doc = six();
    crate::insert_file_pages(&mut doc, &two(), "two.pdf", &[1], 5, crate::FieldConflicts::Rename).unwrap();
    assert_eq!(labelled(&doc), "a=1 b=i c=ii d=A-1 e=A-2 +=A-3 f=C");
}

/// Replacing pages adds none and takes none: the labels and the tree stay as they are, though
/// the new content is brought in as pages at the end and those are deleted again.
#[test]
fn replaced_pages_keep_their_labels() {
    let mut doc = six();
    replace_pages(&mut doc, &[3, 0], &two(), &[0, 1]).unwrap();
    assert_eq!(labelled(&doc), "a=1 b=i c=ii d=A-1 e=A-2 f=C");
    assert_untouched(&doc);
}

/// Deleted pages: as before this helper, and now without writing the label dictionaries anew.
#[test]
fn deleted_pages_take_no_range_with_them() {
    for (deleted, expected) in [
        (&[0][..], "b=i c=ii d=A-1 e=A-2 f=C"),
        (&[2], "a=1 b=i d=A-1 e=A-2 f=C"),
        // A range's first page: the range starts on the next page left.
        (&[3], "a=1 b=i c=ii e=A-1 f=C"),
        // All of a range's pages: it gives way to the one after it.
        (&[3, 4], "a=1 b=i c=ii f=C"),
        (&[1, 2], "a=1 d=A-1 e=A-2 f=C"),
    ] {
        let mut doc = six();
        delete_pages(&mut doc, deleted).unwrap();
        assert_eq!(labelled(&doc), expected, "deleted {deleted:?}");
    }
    let mut doc = six();
    delete_pages(&mut doc, &[0]).unwrap();
    assert_rewritten_whole(&doc);
    // The last page: no range starts after it.
    let mut doc = six();
    delete_pages(&mut doc, &[5]).unwrap();
    assert_eq!(labelled(&doc), "a=1 b=i c=ii d=A-1 e=A-2");
    assert_untouched(&doc);
}

/// Moved pages leave their ranges and join the one they land in; the other pages stay in
/// theirs. The ranges used to stay at their indices, so a page moved across a range's start
/// pushed a page of one range into the other.
#[test]
fn moved_pages_join_the_range_they_land_in() {
    for (moved, to, expected) in [
        // Within a range, nothing but the order changes.
        (&[1][..], 2, "a=1 c=i b=ii d=A-1 e=A-2 f=C"),
        // Out of one range into another: each keeps its other pages.
        (&[4], 2, "a=1 b=i e=ii c=iii d=A-1 f=C"),
        (&[1], 4, "a=1 c=i d=A-1 e=A-2 b=A-3 f=C"),
        // To the front, before the unlabelled first page.
        (&[4], 0, "e=1 a=2 b=i c=ii d=A-1 f=C"),
        // A range's first page: the range starts on the next page left.
        (&[3], 0, "d=1 a=2 b=i c=ii e=A-1 f=C"),
        // All of a range's pages: the range is left without pages, and they are labelled by
        // the range they land in.
        (&[1, 2], 4, "a=1 d=A-1 e=A-2 f=C b=D c=E"),
    ] {
        let mut doc = six();
        move_pages(&mut doc, moved, to).unwrap();
        assert_eq!(labelled(&doc), expected, "moved {moved:?} to {to}");
    }
    let mut doc = six();
    move_pages(&mut doc, &[4], 2).unwrap();
    assert_rewritten_whole(&doc);
    // A move that crosses no range's start leaves the tree alone.
    let mut doc = six();
    move_pages(&mut doc, &[1], 2).unwrap();
    assert_untouched(&doc);
}

/// A reversal keeps the labels with the places (see [`crate::reverse_pages`]).
#[test]
fn reversed_pages_trade_places_and_the_labels_stay() {
    let mut doc = six();
    reverse_pages(&mut doc, &[0, 1, 2, 3, 4, 5]).unwrap();
    assert_eq!(labelled(&doc), "f=1 e=i d=ii c=A-1 b=A-2 a=C");
    assert_untouched(&doc);
}

/// What an edit does to the first page of a range.
#[test]
fn a_range_start_follows_each_kind_of_change() {
    let starts = |change: PageChange| (0..8).map(|start| Shift::new(change).start(start)).collect::<Vec<_>>();
    assert_eq!(starts(PageChange::Inserted { at: 0, count: 2 }), [0, 3, 4, 5, 6, 7, 8, 9]);
    assert_eq!(starts(PageChange::Inserted { at: 3, count: 2 }), [0, 1, 2, 5, 6, 7, 8, 9]);
    assert_eq!(starts(PageChange::Inserted { at: 3, count: 0 }), [0, 1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(starts(PageChange::Removed(&[5, 2, 2])), [0, 1, 2, 2, 3, 4, 4, 5]);
    assert_eq!(starts(PageChange::Removed(&[])), [0, 1, 2, 3, 4, 5, 6, 7]);
    // Pages 1 and 2 to the place after the two pages left before page 5.
    assert_eq!(starts(PageChange::Moved { pages: &[2, 1], to: 2 }), [0, 1, 1, 1, 4, 5, 6, 7]);
    // A start past what a file can hold stays a number.
    assert_eq!(Shift::new(PageChange::Inserted { at: 1, count: usize::MAX }).start(5), usize::MAX);
}

/// A tree written in the catalog itself, a reference to a reference, ranges out of order, a
/// start given twice, a negative key and a value that is no dictionary: only the keys change.
#[test]
fn odd_trees_keep_what_they_hold() {
    let page = "<< /Type /Page /Parent 2 0 R >>";
    let pages = "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 /MediaBox [0 0 200 300] >>";
    // In the catalog, out of order, with a start given twice (the later one stands) and a
    // negative key.
    let mut doc = build(&[
        "<< /Type /Catalog /Pages 2 0 R /PageLabels << /Nums [2 << /S /A >> -4 (odd) 0 << /S /r >> 2 << /S /a /Mine 1 >> 1 7] >> >>",
        pages,
        page,
        page,
        page,
    ]);
    assert_eq!(page_labels(&doc).unwrap(), ["i", "ii", "a"]);
    insert_blank_page(&mut doc, 1, 200.0, 300.0).unwrap();
    assert_eq!(page_labels(&doc).unwrap(), ["i", "ii", "iii", "a"]);
    let literal = |text: &[u8]| Object::String(pdfcraft_cos::PdfString::literal(text.to_vec()));
    let nums = tree(&doc).get(b"Nums").and_then(Object::as_array).cloned().unwrap();
    let keys: Vec<i64> = nums.iter().step_by(2).filter_map(Object::as_int).collect();
    assert_eq!(keys, [-4, 0, 2, 3]);
    assert_eq!((nums.get(1), nums.get(5)), (Some(&literal(b"odd")), Some(&Object::Int(7))));
    assert_eq!(nums.get(7).and_then(Object::as_dict).and_then(|d| d.int(b"Mine")), Some(1));
    // Behind two references.
    let mut doc = build(&[
        "<< /Type /Catalog /Pages 2 0 R /PageLabels 6 0 R >>",
        pages,
        page,
        page,
        page,
        "7 0 R",
        "<< /Nums [0 << /S /r >> 1 << /S /D >>] /Mine 3 >>",
    ]);
    insert_blank_page(&mut doc, 1, 200.0, 300.0).unwrap();
    assert_eq!(page_labels(&doc).unwrap(), ["i", "ii", "1", "2"]);
    assert_eq!(doc.get(ObjRef::new(7, 0)).as_dict().and_then(|d| d.int(b"Mine")), Some(3));
    assert_eq!(doc.get(ObjRef::new(6, 0)).as_ref(), &Object::Ref(ObjRef::new(7, 0)));
}

/// A tree the label reader refuses (a kid that is its own kid) is left as it is, and the edit
/// goes ahead.
#[test]
fn an_unreadable_tree_is_left_alone() {
    let mut doc = build(&[
        "<< /Type /Catalog /Pages 2 0 R /PageLabels 4 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Nums [0 << /S /r >>] /Kids [4 0 R] >>",
    ]);
    let before = tree(&doc);
    insert_blank_page(&mut doc, 0, 200.0, 300.0).unwrap();
    assert_eq!(pages(&doc).unwrap().len(), 2);
    assert_eq!(tree(&doc), before);
}
