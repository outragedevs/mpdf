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
    // A page of the last range but not its first: no range moves, and the tree is left alone.
    let mut doc = six();
    delete_pages(&mut doc, &[4]).unwrap();
    assert_eq!(labelled(&doc), "a=1 b=i c=ii d=A-1 f=C");
    assert_rewritten_whole(&doc);
    let mut doc = six();
    insert_blank_page(&mut doc, 6, 200.0, 300.0).unwrap();
    delete_pages(&mut doc, &[6]).unwrap();
    assert_eq!(labelled(&doc), "a=1 b=i c=ii d=A-1 e=A-2 f=C");
    assert_untouched(&doc);
}

/// The keys of the tree's `/Nums`, as written.
fn keys(doc: &Document) -> Vec<i64> {
    let nums = tree(doc).get(b"Nums").and_then(Object::as_array).cloned().unwrap_or_default();
    nums.iter().step_by(2).filter_map(Object::as_int).collect()
}

/// A tree an edit wrote is one a number tree may be: keys ascending, each once, the first of
/// them page 0, none at or past the page count. (A pair with a negative key, which labels
/// nothing and which the file had, is kept before them.)
fn assert_valid(doc: &Document, what: &str) {
    let keys = keys(doc);
    assert!(keys.windows(2).all(|pair| pair[0] <= pair[1]), "{what}: keys ascend: {keys:?}");
    let keys: Vec<i64> = keys.into_iter().filter(|key| *key >= 0).collect();
    let count = i64::try_from(pages(doc).unwrap().len()).unwrap();
    assert!(keys.windows(2).all(|pair| pair[0] < pair[1]), "{what}: keys ascend: {keys:?}");
    assert!(keys.first().is_none_or(|first| *first == 0), "{what}: the first range is page 0's: {keys:?}");
    assert!(keys.iter().all(|key| *key < count), "{what}: no range past the {count} pages: {keys:?}");
}

/// Moved pages keep the labels they show, and so does every other page. They used to leave
/// their ranges and take the numbers of the range they landed in.
#[test]
fn moved_pages_keep_their_labels() {
    for (moved, to, expected) in [
        (&[1][..], 2, "a=1 c=ii b=i d=A-1 e=A-2 f=C"),
        (&[4], 2, "a=1 b=i e=A-2 c=ii d=A-1 f=C"),
        (&[1], 4, "a=1 c=ii d=A-1 e=A-2 b=i f=C"),
        // To the front, before the first page, which has no range and shows its number.
        (&[4], 0, "e=A-2 a=1 b=i c=ii d=A-1 f=C"),
        (&[3], 0, "d=A-1 a=1 b=i c=ii e=A-2 f=C"),
        // All of a range's pages, and the last page, whose range starts on it.
        (&[1, 2], 4, "a=1 d=A-1 e=A-2 f=C b=i c=ii"),
        (&[5], 0, "f=C a=1 b=i c=ii d=A-1 e=A-2"),
        (&[5, 0], 2, "b=i c=ii a=1 f=C d=A-1 e=A-2"),
    ] {
        let mut doc = six();
        move_pages(&mut doc, moved, to).unwrap();
        assert_eq!(labelled(&doc), expected, "moved {moved:?} to {to}");
        assert_valid(&doc, &format!("moved {moved:?} to {to}"));
        assert_rewritten_whole(&doc);
    }
}

/// A move that leaves the pages in the order they have changes no label and does not write the
/// tree. Moving the first page of a range to where it was used to push the range on by a page
/// (`b=2 c=i`).
#[test]
fn a_move_that_changes_no_order_leaves_the_labels_and_the_tree() {
    for (moved, to) in [(&[1][..], 1), (&[0], 0), (&[5], 5), (&[5], 9), (&[2, 3], 2), (&[0, 1, 2, 3, 4, 5], 0), (&[3, 4, 5], 3)] {
        let mut doc = six();
        move_pages(&mut doc, moved, to).unwrap();
        assert_eq!(labelled(&doc), "a=1 b=i c=ii d=A-1 e=A-2 f=C", "moved {moved:?} to {to}");
        assert_untouched(&doc);
    }
}

/// A range that is split is copied with every key it has and the number its part starts at;
/// one whose pages stay together keeps its value, the very object. Moved back, the parts are
/// one range again.
#[test]
fn a_split_range_keeps_its_keys_and_joins_again() {
    let mut doc = six();
    move_pages(&mut doc, &[4], 2).unwrap();
    assert_eq!(labelled(&doc), "a=1 b=i e=A-2 c=ii d=A-1 f=C");
    let nums = tree(&doc).get(b"Nums").and_then(Object::as_array).cloned().unwrap();
    assert_eq!(keys(&doc), [0, 1, 2, 3, 4, 5]);
    let spec = |at: usize| doc.resolve(&nums[at * 2 + 1]).as_dict().cloned().unwrap();
    // `b` alone is still the range object, `c` a copy of it that starts at ii.
    assert_eq!(nums[3], Object::Ref(ObjRef::new(12, 0)));
    assert_eq!((spec(3).name(b"S"), spec(3).int(b"Mine"), spec(3).int(b"St")), (Some(&b"r"[..]), Some(7), Some(2)));
    assert_ne!(nums[7], Object::Ref(ObjRef::new(12, 0)));
    assert_eq!(doc.get(ObjRef::new(12, 0)).as_dict().and_then(|d| d.int(b"St")), None, "the original is not written to");
    // `e` is a copy of the A- range that starts at 2, `d` the dictionary as written.
    assert_eq!((spec(2).get(b"Mine"), spec(2).int(b"St")), (Some(&Object::Bool(true)), Some(2)));
    assert_eq!((spec(4).get(b"Mine"), spec(4).int(b"St")), (Some(&Object::Bool(true)), None));
    assert_eq!(spec(5).int(b"St"), Some(3));
    move_pages(&mut doc, &[2], 4).unwrap();
    assert_eq!(labelled(&doc), "a=1 b=i c=ii d=A-1 e=A-2 f=C");
    assert_eq!(keys(&doc), [0, 1, 3, 5], "the parts of a range are one range again");
}

/// Reversed pages keep the labels they show, as moved pages do: the labels used to stay with
/// the places.
#[test]
fn reversed_pages_keep_their_labels() {
    let mut doc = six();
    reverse_pages(&mut doc, &[0, 1, 2, 3, 4, 5]).unwrap();
    assert_eq!(labelled(&doc), "f=C e=A-2 d=A-1 c=ii b=i a=1");
    assert_valid(&doc, "reversed");
    assert_rewritten_whole(&doc);
    // Reversed again, the tree has the four ranges it had (and one for page 0).
    reverse_pages(&mut doc, &[0, 1, 2, 3, 4, 5]).unwrap();
    assert_eq!(labelled(&doc), "a=1 b=i c=ii d=A-1 e=A-2 f=C");
    assert_eq!(keys(&doc), [0, 1, 3, 5]);
    // Some of the pages, among the places they hold.
    let mut doc = six();
    reverse_pages(&mut doc, &[1, 3, 5]).unwrap();
    assert_eq!(labelled(&doc), "a=1 f=C c=ii d=A-1 e=A-2 b=i");
    assert_valid(&doc, "reversed 1, 3, 5");
    // Pages that all show one label trade places and the tree is the same: not written.
    let mut doc = build(&[
        "<< /Type /Catalog /Pages 2 0 R /PageLabels << /Nums [0 << /P (Cover) /Mine 1 >> 2 << /S /D >>] >> >>",
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
    ]);
    let before = tree(&doc);
    reverse_pages(&mut doc, &[0, 1]).unwrap();
    assert_eq!(page_labels(&doc).unwrap(), ["Cover", "Cover", "1"]);
    assert_eq!(pages(&doc).unwrap().iter().map(|p| p.obj.num).collect::<Vec<_>>(), [4, 3, 5]);
    assert_eq!(tree(&doc), before);
}

/// No edit leaves a range without pages in the tree: one that starts at or past the page count
/// (its pages deleted, hidden or moved away) is dropped. Deleting the last page of the fixture
/// used to leave its range at key 5 of five pages, and moving it away at key 6 of six.
#[test]
fn a_range_left_without_pages_is_dropped() {
    let mut doc = six();
    delete_pages(&mut doc, &[5]).unwrap();
    assert_eq!(labelled(&doc), "a=1 b=i c=ii d=A-1 e=A-2");
    assert_valid(&doc, "deleted the last page");
    assert_eq!(keys(&doc), [0, 1, 3]);
    assert_rewritten_whole(&doc);
    let mut doc = six();
    delete_pages(&mut doc, &[3, 4, 5]).unwrap();
    assert_eq!(labelled(&doc), "a=1 b=i c=ii");
    assert_eq!(keys(&doc), [0, 1]);
    // Two ranges on one page: the one that still has pages stands, the other goes.
    let mut doc = six();
    delete_pages(&mut doc, &[3, 4]).unwrap();
    assert_eq!(labelled(&doc), "a=1 b=i c=ii f=C");
    assert_eq!(keys(&doc), [0, 1, 3]);
    for (moved, to) in [(&[5][..], 0), (&[5], 2), (&[3, 4, 5], 0), (&[1, 2], 6)] {
        let mut doc = six();
        move_pages(&mut doc, moved, to).unwrap();
        assert_valid(&doc, &format!("moved {moved:?} to {to}"));
    }
    let mut doc = six();
    reverse_pages(&mut doc, &[0, 5]).unwrap();
    assert_eq!(labelled(&doc), "f=C b=i c=ii d=A-1 e=A-2 a=1");
    assert_valid(&doc, "reversed the first and last page");
    // A range the file already has past its pages goes with the next edit that changes the
    // page count, wherever that is.
    let mut doc = build(&[
        "<< /Type /Catalog /Pages 2 0 R /PageLabels << /Nums [0 << /S /r >> 2 << /S /A >> 7 << /S /a >>] >> >>",
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
    ]);
    insert_blank_page(&mut doc, 2, 200.0, 300.0).unwrap();
    assert_eq!(page_labels(&doc).unwrap(), ["i", "ii", "iii"]);
    assert_eq!(keys(&doc), [0]);
}

/// Out of key order in the file, two ranges that come to one page: the one that started later
/// stands, whichever the file wrote last.
#[test]
fn of_two_ranges_on_one_page_the_one_with_pages_stands() {
    let mut doc = build(&[
        "<< /Type /Catalog /Pages 2 0 R /PageLabels << /Nums [3 << /S /A >> 1 << /S /r >> 0 << /S /D >>] >> >>",
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R] /Count 4 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
    ]);
    assert_eq!(page_labels(&doc).unwrap(), ["1", "i", "ii", "A"]);
    delete_pages(&mut doc, &[1, 2]).unwrap();
    assert_eq!(page_labels(&doc).unwrap(), ["1", "A"]);
    assert_eq!(keys(&doc), [0, 1]);
}

/// A page that shows its physical number (no range, an empty label, a label too long to show)
/// keeps that number when it is moved; a range written past 32 bits refuses the move with the
/// reason, and nothing changes.
#[test]
fn pages_that_show_their_number_keep_it_and_an_overflow_is_refused() {
    let page = "<< /Type /Page /Parent 2 0 R >>";
    let pages = "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R] /Count 4 /MediaBox [0 0 200 300] >>";
    // Page 2 has an empty label, page 3 a Roman numeral of over a thousand letters.
    let labels = "<< /Nums [0 << /S /D /P (p) >> 1 << /P () >> 2 << /S /r /St 2000000 >> 3 << /S /a >>] >>";
    let mut doc = build(&[&format!("<< /Type /Catalog /Pages 2 0 R /PageLabels {labels} >>"), pages, page, page, page, page]);
    assert_eq!(page_labels(&doc).unwrap(), ["p1", "2", "3", "a"]);
    reverse_pages(&mut doc, &[0, 1, 2, 3]).unwrap();
    assert_eq!(page_labels(&doc).unwrap(), ["a", "3", "2", "p1"]);
    assert_valid(&doc, "reversed");
    assert_eq!(keys(&doc), [0, 1, 2, 3], "the numbers 3 and 2 take a range each, having no order");
    let labels = "<< /Nums [0 << /S /D /St 4294967294 >>] >>";
    let mut doc = build(&[&format!("<< /Type /Catalog /Pages 2 0 R /PageLabels {labels} >>"), pages, page, page, page, page]);
    let before = (tree(&doc), crate::pages(&doc).unwrap());
    let refused = move_pages(&mut doc, &[3], 0).unwrap_err();
    assert!(refused.to_string().contains("a page number is larger than a label can hold"), "{refused}");
    assert_eq!((tree(&doc), crate::pages(&doc).unwrap()), before, "nothing changed");
}

/// Hostile sizes: as many pages as a page tree is read to, each a range of its own, reversed.
/// The new tree would need more ranges than a reader accepts: the reversal is refused before
/// anything changes, and the work is one pass over the pages. Within the limit it is done.
#[test]
fn a_reorder_is_bounded_by_what_a_reader_accepts() {
    let many = |count: usize, labels: &str| {
        let mut bodies = vec![format!("<< /Type /Catalog /Pages 2 0 R /PageLabels {labels} >>")];
        let kids = (0..count).map(|i| format!("{} 0 R", i + 3)).collect::<Vec<_>>().join(" ");
        bodies.push(format!("<< /Type /Pages /Kids [{kids}] /Count {count} /MediaBox [0 0 200 300] >>"));
        bodies.extend((0..count).map(|_| "<< /Type /Page /Parent 2 0 R >>".to_string()));
        build(&bodies.iter().map(String::as_str).collect::<Vec<_>>())
    };
    // One decimal range over 250,000 pages: reversed, every page needs its own.
    let count = 250_000;
    let mut doc = many(count, "<< /Nums [0 << /S /D >>] >>");
    let before = tree(&doc);
    let all: Vec<usize> = (0..count).collect();
    let refused = reverse_pages(&mut doc, &all).unwrap_err();
    assert!(refused.to_string().contains("more label ranges than a document can hold"), "{refused}");
    assert_eq!(tree(&doc), before);
    assert_eq!(pages(&doc).unwrap().first().map(|p| p.obj.num), Some(3), "the pages stay as they are");
    // A long prefix repeated for every page of a reversed run is refused too.
    let count = 5_000;
    let mut doc = many(count, &format!("<< /Nums [0 << /S /D /P ({}) >>] >>", "x".repeat(1000)));
    let all: Vec<usize> = (0..count).collect();
    let refused = reverse_pages(&mut doc, &all).unwrap_err();
    assert!(refused.to_string().contains("repeats the label prefixes"), "{refused}");
    // 60,000 ranges, one a page, each a dictionary of its own with a key of its own: moved
    // and moved back, every page shows what it showed.
    let count = 60_000;
    let nums = (0..count).map(|i| format!("{i} << /S /D /St {} /Mine {i} >>", (i * 7) % 1000 + 1)).collect::<Vec<_>>().join(" ");
    let mut doc = many(count, &format!("<< /Nums [{nums}] >>"));
    let labels = page_labels(&doc).unwrap();
    move_pages(&mut doc, &[0, 1, 2], count).unwrap();
    let moved = page_labels(&doc).unwrap();
    assert_eq!(moved[..count - 3], labels[3..]);
    assert_eq!(moved[count - 3..], labels[..3]);
    assert_valid(&doc, "moved three pages to the end");
}

/// Random trees, random edits: after a move or a reversal every page shows the label it
/// showed; after an insert or a delete the labels are what the documented rule gives (a range
/// keeps its first number and counts over the pages it has); and the tree written is valid.
#[test]
fn random_edits_keep_the_labels_and_a_valid_tree() {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = |bound: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        usize::try_from((seed >> 33) % bound.max(1) as u64).unwrap_or_default()
    };
    let specs = [
        "<< /S /D >>",
        "<< /S /D /St 5 >>",
        "<< /S /r >>",
        "<< /S /r /St 3 /Mine 1 >>",
        "<< /S /R /P (R-) >>",
        "<< /S /A /St 25 >>",
        "<< /S /a /P (app ) /Mine (x) >>",
        "<< /P (Cover) >>",
        "<< /P () >>",
        "<< >>",
        "<< /S /D /P (A-) /Type /PageLabel >>",
        "<< /S /r /St 1012880 >>",
    ];
    for round in 0..600 {
        let count = 1 + next(9);
        // Ranges: some before page 0's, some twice on a page, some past the pages, out of order.
        let mut nums = String::new();
        let mut objects = Vec::new();
        for _ in 0..next(6) {
            let key = next(count + 2);
            let spec = specs[next(specs.len())];
            if next(3) == 0 {
                objects.push(spec.to_string());
                nums.push_str(&format!("{key} {} 0 R ", count + 2 + objects.len()));
            } else {
                nums.push_str(&format!("{key} {spec} "));
            }
        }
        if next(8) == 0 {
            nums.push_str("-3 (odd) ");
        }
        let mut bodies = vec![format!("<< /Type /Catalog /Pages 2 0 R /PageLabels << /Nums [{nums}] /Mine 1 >> >>")];
        let kids = (0..count).map(|i| format!("{} 0 R", i + 3)).collect::<Vec<_>>().join(" ");
        bodies.push(format!("<< /Type /Pages /Kids [{kids}] /Count {count} /MediaBox [0 0 200 300] >>"));
        bodies.extend((0..count).map(|_| "<< /Type /Page /Parent 2 0 R >>".to_string()));
        bodies.extend(objects);
        let original = build(&bodies.iter().map(String::as_str).collect::<Vec<_>>());
        let what = format!("round {round}: {count} pages, /Nums [{nums}]");
        let labels = page_labels(&original).unwrap();
        let ranges = page_label_ranges(&original);
        let page_numbers = |doc: &Document| pages(doc).unwrap().iter().map(|p| p.obj.num).collect::<Vec<_>>();
        let was = page_numbers(&original);
        // A tree with no range for any page labels nothing, as a document without one: there
        // is no label to keep, and the pages show their places.
        let labelled = ranges.iter().any(|r| r.start < count);
        let label_of = |num: u32| was.iter().position(|n| *n == num).map(|at| labels[at].clone());
        // The pages of `doc` that the original has, each with the label it shows now.
        let surviving = |doc: &Document| -> Vec<(u32, String)> {
            page_numbers(doc).into_iter().zip(page_labels(doc).unwrap()).filter(|(num, _)| was.contains(num)).collect()
        };
        let check_tree = |doc: &Document, edit: &str| {
            if tree(doc) != tree(&original) {
                assert_valid(doc, &format!("{what}, {edit}"));
                assert_eq!(tree(doc).int(b"Mine"), Some(1), "{what}, {edit}: the root keeps its key");
            }
            let saved = Document::open(Arc::new(write_full(doc, &SaveOptions::default()).unwrap())).unwrap();
            assert_eq!(page_labels(&saved).unwrap(), page_labels(doc).unwrap(), "{what}, {edit}: saved and read again");
        };
        // A move and a reversal: every page keeps its label.
        let picked: Vec<usize> = (0..count).filter(|_| next(3) == 0).collect();
        let picked = if picked.is_empty() { vec![next(count)] } else { picked };
        let to = next(count + 1);
        let mut doc = original.clone();
        move_pages(&mut doc, &picked, to).unwrap();
        for (at, (num, label)) in surviving(&doc).into_iter().enumerate() {
            let kept = if labelled { label_of(num) } else { Some((at + 1).to_string()) };
            assert_eq!(Some(label), kept, "{what}, moved {picked:?} to {to}: page object {num}");
        }
        check_tree(&doc, &format!("moved {picked:?} to {to}"));
        if page_numbers(&doc) == was {
            assert_eq!(tree(&doc), tree(&original), "{what}, moved {picked:?} to {to}: the order is the same, the tree untouched");
        }
        if picked.len() >= 2 {
            let mut doc = original.clone();
            reverse_pages(&mut doc, &picked).unwrap();
            for (at, (num, label)) in surviving(&doc).into_iter().enumerate() {
                let kept = if labelled { label_of(num) } else { Some((at + 1).to_string()) };
                assert_eq!(Some(label), kept, "{what}, reversed {picked:?}: page object {num}");
            }
            check_tree(&doc, &format!("reversed {picked:?}"));
        }
        // The documented rule for a delete and an insert, worked out apart from the tree: each
        // page is in the range it was in (a new page in the one it lands in), and a range
        // counts from its first number over the pages it has.
        let range_of = |page: usize| ranges.iter().rposition(|r| r.start <= page);
        let expected = |members: &[Option<usize>]| -> Vec<String> {
            let mut labels = Vec::new();
            for (at, range) in members.iter().enumerate() {
                let label = range.and_then(|range| {
                    let offset = members[..at].iter().filter(|other| **other == Some(range)).count();
                    let r = &ranges[range];
                    LabelRange { start: at - offset, ..r.clone() }.label(at).ok()
                });
                labels.push(label.filter(|label| !label.is_empty()).unwrap_or_else(|| (at + 1).to_string()));
            }
            labels
        };
        if picked.len() < count {
            let mut doc = original.clone();
            delete_pages(&mut doc, &picked).unwrap();
            let members: Vec<Option<usize>> = (0..count).filter(|page| !picked.contains(page)).map(range_of).collect();
            assert_eq!(page_labels(&doc).unwrap(), expected(&members), "{what}, deleted {picked:?}");
            check_tree(&doc, &format!("deleted {picked:?}"));
        }
        let mut doc = original.clone();
        insert_blank_page(&mut doc, to, 200.0, 300.0).unwrap();
        let mut members: Vec<Option<usize>> = (0..count).map(range_of).collect();
        // It lands in the range of the page before it; before page 0, in the range of page 0.
        let joins = if to == 0 { ranges.first().filter(|r| r.start == 0).map(|_| 0) } else { range_of(to - 1) };
        members.insert(to, joins);
        assert_eq!(page_labels(&doc).unwrap(), expected(&members), "{what}, inserted at {to}");
        check_tree(&doc, &format!("inserted at {to}"));
    }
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
