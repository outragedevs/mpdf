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
/// and 5, and the root, both kids and the label dictionaries carry keys this crate does not know.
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
        "<< /Limits [1 1] /Nums [1 12 0 R] /Mine (left) >>",
        "<< /Limits [3 5] /Nums [3 << /S /D /P (A-) /Mine true >> 5 13 0 R] /Mine (right) >>",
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

/// Each page with its label: the pages of [`six`] and [`eight`] by their letters, any other
/// page as `+`.
fn labelled(doc: &Document) -> String {
    let labels = page_labels(doc).unwrap();
    let pages = pages(doc).unwrap();
    let name = |page: ObjRef| match page.num {
        n @ 3..=10 => char::from(b'a' + u8::try_from(n - 3).unwrap()).to_string(),
        _ => "+".to_string(),
    };
    pages.iter().zip(labels).map(|(page, label)| format!("{}={label}", name(page.obj))).collect::<Vec<_>>().join(" ")
}

/// The labels the viewer shows for `doc` saved in full, read by the viewer's own reader of
/// `/PageLabels`; the warning when it refuses the tree and shows page numbers.
fn viewer(doc: &Document) -> Result<Vec<String>, String> {
    let saved = write_full(doc, &SaveOptions::default()).unwrap();
    let info = pdfcraft_render::inspect(Arc::new(saved), None).unwrap();
    match info.warnings.iter().find(|warning| warning.starts_with("Page labels were skipped")) {
        Some(refused) => Err(refused.clone()),
        None => Ok(info.pages.iter().map(|page| page.label.clone()).collect()),
    }
}

/// The catalog's `/PageLabels` root node.
fn tree(doc: &Document) -> pdfcraft_cos::Dict {
    let catalog = doc.get(doc.root().unwrap()).as_dict().cloned().unwrap();
    doc.resolve(catalog.get(b"PageLabels").unwrap()).as_dict().cloned().unwrap()
}

/// Every node of the label tree in the order a reader goes through it (a node, then its
/// kids): the object it is (`None` for one written in its parent), how deep it is, and what
/// it is.
fn nodes(doc: &Document) -> Vec<(Option<ObjRef>, usize, pdfcraft_cos::Dict)> {
    fn go(doc: &Document, slot: &Object, depth: usize, out: &mut Vec<(Option<ObjRef>, usize, pdfcraft_cos::Dict)>) {
        let Some(node) = doc.resolve(slot).as_dict().cloned() else { return };
        out.push((slot.as_ref(), depth, node.clone()));
        let kids = node.get(b"Kids").map(|kids| doc.resolve(kids)).and_then(|kids| kids.as_array().cloned()).unwrap_or_default();
        for kid in &kids {
            go(doc, kid, depth + 1, out);
        }
    }
    let catalog = doc.get(doc.root().unwrap()).as_dict().cloned().unwrap();
    let mut out = Vec::new();
    go(doc, catalog.get(b"PageLabels").unwrap(), 0, &mut out);
    out
}

/// What a node's own `/Nums` holds, as written.
fn own_nums(doc: &Document, node: &pdfcraft_cos::Dict) -> Vec<Object> {
    node.get(b"Nums").map(|nums| doc.resolve(nums)).and_then(|nums| nums.as_array().cloned()).unwrap_or_default()
}

/// The `/Nums` of every node of the tree, one after the other in the tree's order.
fn nums(doc: &Document) -> Vec<Object> {
    nodes(doc).iter().flat_map(|(_, _, node)| own_nums(doc, node)).collect()
}

/// The nodes of the tree as text, in the tree's order: each with the key of its own the
/// fixture gave it (`/Mine`), its `/Limits` and the keys it holds.
fn shape(doc: &Document) -> Vec<String> {
    nodes(doc)
        .iter()
        .map(|(_, _, node)| {
            let mine = node.get(b"Mine").and_then(Object::as_string).map(|s| s.to_text()).unwrap_or_else(|| "?".to_string());
            let limits = match node.get(b"Limits").and_then(Object::as_array).map(Vec::as_slice) {
                Some([low, high]) => format!("{}..{}", low.as_int().unwrap(), high.as_int().unwrap()),
                Some(other) => panic!("limits {other:?}"),
                None => "-".to_string(),
            };
            let keys: Vec<String> = own_nums(doc, node).iter().step_by(2).filter_map(Object::as_int).map(|key| key.to_string()).collect();
            format!("{mine} {limits} [{}]", keys.join(" "))
        })
        .collect()
}

/// The tree was written where it stands and lost nothing: the root has its own key and the
/// kids it had, each the object it was, and the ranges are the very label objects (the
/// indirect ones still indirect) with their unknown keys. Edits used to write the tree again
/// as one flat `/Nums` array in its root, without the kids and what they held.
fn assert_kept_whole(doc: &Document) {
    let root = tree(doc);
    assert!(!root.contains(b"Nums") && !root.contains(b"Limits"), "the root is the node it was: {root:?}");
    assert!(root.get(b"Mine").is_some(), "the root keeps its own key: {root:?}");
    let kids = root.get(b"Kids").and_then(Object::as_array).cloned().expect("the root keeps its kids");
    assert!(!kids.is_empty() && kids.iter().all(|kid| [10, 11].contains(&kid.as_ref().unwrap().num)), "the kids are the objects they were: {kids:?}");
    for (object, _, node) in nodes(doc).iter().skip(1) {
        assert!(node.get(b"Mine").is_some(), "node {object:?} keeps its own key: {node:?}");
    }
    let nums = nums(doc);
    let values: Vec<&Object> = nums.iter().skip(1).step_by(2).collect();
    assert!(values.contains(&&Object::Ref(ObjRef::new(12, 0))), "{nums:?}");
    assert_eq!(doc.get(ObjRef::new(12, 0)).as_dict().and_then(|d| d.int(b"Mine")), Some(7));
    let direct = values.iter().find_map(|v| v.as_dict()).expect("the label dictionary written in the tree");
    assert_eq!((direct.name(b"S"), direct.get(b"Mine")), (Some(&b"D"[..]), Some(&Object::Bool(true))));
    assert_valid(doc, "kept whole");
    // Saved in full and read again, the labels are the same.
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
        assert_kept_whole(&doc);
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
    assert_kept_whole(&doc);
    let mut doc = six();
    duplicate_pages(&mut doc, &[4, 5], Some(0)).unwrap();
    assert_eq!(labelled(&doc), "+=1 +=2 a=3 b=i c=ii d=A-1 e=A-2 f=C");
}

#[test]
fn imported_pages_join_the_range_they_land_in() {
    let mut doc = six();
    import_pages(&mut doc, &two(), &[0, 1], 3).unwrap();
    assert_eq!(labelled(&doc), "a=1 b=i c=ii +=iii +=iv d=A-1 e=A-2 f=C");
    assert_kept_whole(&doc);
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
    assert_kept_whole(&doc);
    // A page of the last range but not its first: no range moves, and the tree is left alone.
    let mut doc = six();
    delete_pages(&mut doc, &[4]).unwrap();
    assert_eq!(labelled(&doc), "a=1 b=i c=ii d=A-1 f=C");
    assert_kept_whole(&doc);
    let mut doc = six();
    insert_blank_page(&mut doc, 6, 200.0, 300.0).unwrap();
    delete_pages(&mut doc, &[6]).unwrap();
    assert_eq!(labelled(&doc), "a=1 b=i c=ii d=A-1 e=A-2 f=C");
    assert_untouched(&doc);
}

/// The integer keys the tree holds, as written, in the tree's order.
fn keys(doc: &Document) -> Vec<i64> {
    nums(doc).iter().step_by(2).filter_map(Object::as_int).collect()
}

/// The pairs of the tree that label nothing (a negative key, or a value that is no dictionary),
/// in key order.
fn others(doc: &Document) -> Vec<(i64, Object)> {
    let nums = nums(doc);
    let mut pairs: Vec<(i64, Object)> = nums.as_chunks::<2>().0.iter().filter_map(|[k, v]| Some((k.as_int()?, v.clone()))).collect();
    pairs.retain(|(key, value)| !is_range(doc, *key, value));
    pairs.sort_by_key(|(key, _)| *key);
    pairs
}

/// A tree an edit wrote is one a number tree may be: keys ascending through the whole tree,
/// each once, the first of the ranges page 0's, none at or past the page count; every node but
/// the root holds something and states the `/Limits` of what it and the nodes under it hold. (A
/// pair with a negative key, which labels nothing and which the file had, is kept before the
/// others.)
fn assert_valid(doc: &Document, what: &str) {
    let all = keys(doc);
    assert!(all.windows(2).all(|pair| pair[0] <= pair[1]), "{what}: keys ascend: {all:?}");
    let other: Vec<i64> = others(doc).into_iter().map(|(key, _)| key).collect();
    let keys: Vec<i64> = all.into_iter().filter(|key| *key >= 0).collect();
    let count = i64::try_from(pages(doc).unwrap().len()).unwrap();
    assert!(keys.windows(2).all(|pair| pair[0] < pair[1]), "{what}: keys ascend: {keys:?}");
    // Each key is there once, so a key among `other` is no range's.
    let keys: Vec<i64> = keys.into_iter().filter(|key| !other.contains(key)).collect();
    assert!(keys.first().is_none_or(|first| *first == 0), "{what}: the first range is page 0's: {keys:?}");
    assert!(keys.iter().all(|key| *key < count), "{what}: no range past the {count} pages: {keys:?}");
    let nodes = nodes(doc);
    for (at, (object, depth, node)) in nodes.iter().enumerate().skip(1) {
        // The keys of the node and of every node under it: those that follow it, deeper.
        let under = nodes.iter().skip(at + 1).take_while(|(_, below, _)| below > depth);
        let held: Vec<i64> = std::iter::once(node)
            .chain(under.map(|(_, _, node)| node))
            .flat_map(|node| own_nums(doc, node))
            .step_by(2)
            .filter_map(|key| key.as_int())
            .collect();
        assert!(!held.is_empty(), "{what}: node {object:?} holds something: {node:?}");
        let limits = node.get(b"Limits").and_then(Object::as_array).map(|limits| limits.iter().filter_map(Object::as_int).collect::<Vec<_>>());
        assert_eq!(limits, Some(vec![*held.iter().min().unwrap(), *held.iter().max().unwrap()]), "{what}: node {object:?} states its limits");
    }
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
        assert_kept_whole(&doc);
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
    let nums = nums(&doc);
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
    assert_kept_whole(&doc);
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
    assert_kept_whole(&doc);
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
    let (mut compared, mut kept) = (0, 0);
    for round in 0..900 {
        let count = 1 + next(9);
        // Ranges: some before page 0's, some twice on a page, some past the pages, out of order.
        let mut entries: Vec<(i64, String)> = Vec::new();
        let mut objects = Vec::new();
        for _ in 0..next(6) {
            let key = i64::try_from(next(count + 2)).unwrap();
            let spec = specs[next(specs.len())];
            if next(3) == 0 {
                objects.push(spec.to_string());
                entries.push((key, format!("{} 0 R", count + 2 + objects.len())));
            } else {
                entries.push((key, spec.to_string()));
            }
        }
        if next(8) == 0 {
            entries.push((-3, "(odd)".to_string()));
        }
        // Pairs that label nothing, at any key: among the ranges, on one of them, past the pages.
        if next(2) == 0 {
            for n in 0..1 + next(4) {
                let value = [format!("({n})"), format!("[{n}]"), format!("{}", 70 + n), "null".into(), "/Odd".into(), "9999 0 R".into()];
                let at = next(entries.len() + 1);
                entries.insert(at, (i64::try_from(next(count + 4)).unwrap(), value[next(6)].clone()));
            }
        }
        // The tree: one flat array written in the catalog, or nodes of their own under a root
        // (two or three leaves, the first two at times under a branch), each with a key of its
        // own; its keys in order, as a number tree has them, or as they were drawn.
        let nested = next(2) == 0 && entries.len() >= 2;
        if nested && next(3) != 0 {
            entries.sort_by_key(|(key, _)| *key);
        }
        let nums = entries.iter().map(|(key, value)| format!("{key} {value} ")).collect::<String>();
        let first_node = count + 3 + objects.len();
        let mut nodes_written: Vec<String> = Vec::new();
        let labels_entry = if nested {
            let leaves = (2 + next(2)).min(entries.len());
            let mut cuts: Vec<usize> = (1..leaves).map(|leaf| leaf * entries.len() / leaves).collect();
            cuts.push(entries.len());
            let mut from = 0;
            let mut kids = Vec::new();
            for (leaf, to) in cuts.into_iter().enumerate() {
                let part = &entries[from..to];
                from = to;
                let low = part.iter().map(|(key, _)| *key).min().unwrap();
                let high = part.iter().map(|(key, _)| *key).max().unwrap();
                let nums = part.iter().map(|(key, value)| format!("{key} {value} ")).collect::<String>();
                // Some arrays are objects of their own.
                let nums = if next(4) == 0 {
                    nodes_written.push(format!("[{nums}]"));
                    format!("{} 0 R", first_node + nodes_written.len() - 1)
                } else {
                    format!("[{nums}]")
                };
                nodes_written.push(format!("<< /Limits [{low} {high}] /Nums {nums} /Mine (leaf {leaf}) >>"));
                kids.push(format!("{} 0 R", first_node + nodes_written.len() - 1));
            }
            if kids.len() == 3 && next(2) == 0 {
                let low = entries.iter().map(|(key, _)| *key).min().unwrap();
                let high = entries.iter().map(|(key, _)| *key).max().unwrap();
                nodes_written.push(format!("<< /Limits [{low} {high}] /Kids [{} {}] /Mine (branch) >>", kids[0], kids[1]));
                kids = vec![format!("{} 0 R", first_node + nodes_written.len() - 1), kids[2].clone()];
            }
            nodes_written.push(format!("<< /Kids [{}] /Mine 1 >>", kids.join(" ")));
            format!("{} 0 R", first_node + nodes_written.len() - 1)
        } else {
            format!("<< /Nums [{nums}] /Mine 1 >>")
        };
        let mut bodies = vec![format!("<< /Type /Catalog /Pages 2 0 R /PageLabels {labels_entry} >>")];
        let kids = (0..count).map(|i| format!("{} 0 R", i + 3)).collect::<Vec<_>>().join(" ");
        bodies.push(format!("<< /Type /Pages /Kids [{kids}] /Count {count} /MediaBox [0 0 200 300] >>"));
        bodies.extend((0..count).map(|_| "<< /Type /Page /Parent 2 0 R >>".to_string()));
        bodies.extend(objects);
        bodies.extend(nodes_written.iter().cloned());
        let node_objects = first_node..first_node + nodes_written.len();
        let original = build(&bodies.iter().map(String::as_str).collect::<Vec<_>>());
        let what = format!("round {round}: {count} pages, /Nums [{nums}], nodes {nodes_written:?}");
        let labels = page_labels(&original).unwrap();
        // What the viewer makes of the tree as the file has it. Where two ranges start on one
        // page in different nodes the two readers take different ones (the viewer goes
        // through the kids last to first), so only where they agree to begin with is the
        // viewer's reading compared after an edit; that it takes the tree is always checked.
        let seen = viewer(&original);
        let agreed = seen.as_ref().ok() == Some(&labels);
        compared += usize::from(agreed);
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
        let odd: Vec<Object> = others(&original).into_iter().map(|(_, value)| value).collect();
        kept += usize::from(!odd.is_empty());
        let check_tree = |doc: &Document, edit: &str| {
            assert_eq!(
                others(doc).into_iter().map(|(_, value)| value).collect::<Vec<_>>(),
                odd,
                "{what}, {edit}: what labels nothing stays, in order"
            );
            if tree(doc) != tree(&original) {
                assert_valid(doc, &format!("{what}, {edit}"));
                assert_eq!(tree(doc).int(b"Mine"), Some(1), "{what}, {edit}: the root keeps its key");
                // A tree of nodes is still one: each node is an object the file had, with its
                // own key (a copy, or a node made anew, would be neither).
                let now = nodes(doc);
                for (object, _, node) in now.iter().skip(1) {
                    assert!(object.is_some_and(|r| node_objects.contains(&usize::try_from(r.num).unwrap())), "{what}, {edit}: node {object:?}");
                    assert!(node.get(b"Mine").is_some(), "{what}, {edit}: node {object:?} keeps its key");
                }
                if nested && !keys(doc).is_empty() {
                    assert!(now.len() > 1 && !tree(doc).contains(b"Nums"), "{what}, {edit}: the tree keeps its nodes");
                }
            }
            let saved = Document::open(Arc::new(write_full(doc, &SaveOptions::default()).unwrap())).unwrap();
            assert_eq!(page_labels(&saved).unwrap(), page_labels(doc).unwrap(), "{what}, {edit}: saved and read again");
            // The viewer's reader takes every tree an edit wrote, and reads the same labels.
            let now = viewer(doc);
            if seen.is_ok() || tree(doc) != tree(&original) {
                assert!(now.is_ok(), "{what}, {edit}: the viewer takes the tree: {now:?}");
            }
            if agreed {
                assert_eq!(now.unwrap(), page_labels(doc).unwrap(), "{what}, {edit}: as the viewer reads it");
            }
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
    assert!(compared > 300 && kept > 300, "the viewer's reading was compared in {compared} of 900 rounds, and {kept} had other pairs");
}

/// A pair that labels nothing is kept whatever its key: past the pages, at a page that left, on
/// a key a label takes, and when all labels are removed. Where a label takes its key it goes to
/// the next free one, so no label is lost to it either.
#[test]
fn a_pair_that_labels_nothing_stays_at_any_key() {
    let page = "<< /Type /Page /Parent 2 0 R >>";
    let pages = "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R] /Count 4 /MediaBox [0 0 200 300] >>";
    let flat = "<< /Nums [0 << /S /r >> 1 (one) 2 << /S /D >> 3 (three) 4 (four) 9 null 50 [1]] >>";
    let nested =
        "<< /Kids [<< /Limits [0 1] /Nums [0 << /S /r >> 1 (one)] >> << /Limits [2 50] /Nums [2 << /S /D >> 3 (three) 4 (four) 9 null 50 [1]] >>] >>";
    for labels in [flat, nested] {
        let of = || build(&[&format!("<< /Type /Catalog /Pages 2 0 R /PageLabels {labels} >>"), pages, page, page, page, page]);
        let held = |doc: &Document| others(doc).into_iter().map(|(key, _)| key).collect::<Vec<_>>();
        let values = |doc: &Document| others(doc).into_iter().map(|(_, value)| value).collect::<Vec<_>>();
        let was = values(&of());
        assert_eq!((held(&of()), page_labels(&of()).unwrap()), (vec![1, 3, 4, 9, 50], ["i", "ii", "1", "2"].map(String::from).to_vec()));
        let check = |doc: &Document, keys: &[i64], labels: &[&str], what: &str| {
            assert_eq!(
                (held(doc), page_labels(doc).unwrap()),
                (keys.to_vec(), labels.iter().map(|l| (*l).to_string()).collect()),
                "{labels:?} {what}"
            );
            assert_eq!(values(doc), was, "{what}");
            assert_valid(doc, what);
        };
        // The second page leaves: its pair would come to the range's key. One past the pages
        // keeps its key.
        let mut doc = of();
        delete_pages(&mut doc, &[1]).unwrap();
        check(&doc, &[2, 3, 4, 9, 50], &["i", "1", "2"], "deleted");
        // Pages come to the key of one past them: it makes way, the others need not.
        let mut doc = of();
        insert_blank_page(&mut doc, 0, 200.0, 300.0).unwrap();
        check(&doc, &[2, 4, 5, 9, 50], &["i", "ii", "iii", "1", "2"], "inserted");
        let mut doc = of();
        reverse_pages(&mut doc, &[0, 1, 2, 3]).unwrap();
        check(&doc, &[4, 5, 6, 9, 50], &["2", "1", "ii", "i"], "reversed");
        // Labels written where it stands, and all labels removed.
        let mut doc = of();
        number_pages(&mut doc, 1, 1, LabelStyle::Decimal, "x", 1).unwrap();
        check(&doc, &[3, 4, 5, 9, 50], &["i", "x1", "1", "2"], "numbered");
        let mut doc = of();
        set_page_label_ranges(&mut doc, &[]).unwrap();
        check(&doc, &[1, 3, 4, 9, 50], &["1", "2", "3", "4"], "removed");
    }
    // The page 0 that a tree with ranges shall have, on the key of one.
    let mut doc = build(&["<< /Type /Catalog /Pages 2 0 R /PageLabels << /Nums [0 (odd) 2 << /S /r >>] >> >>", pages, page, page, page, page]);
    insert_blank_page(&mut doc, 4, 200.0, 300.0).unwrap();
    delete_pages(&mut doc, &[4]).unwrap();
    move_pages(&mut doc, &[3], 0).unwrap();
    assert_eq!(page_labels(&doc).unwrap(), ["ii", "1", "2", "i"]);
    assert_eq!(others(&doc).len(), 1);
    assert_valid(&doc, "page 0");
    // Nothing but labels: the tree goes with them. An entry that is no pair of the tree stays.
    for (extra, stays) in [("", false), ("(key) 7", true), ("8", true)] {
        let labels = format!("<< /Nums [0 << /S /r >> {extra}] >>");
        let mut doc = build(&[&format!("<< /Type /Catalog /Pages 2 0 R /PageLabels {labels} >>"), pages, page, page, page, page]);
        set_page_label_ranges(&mut doc, &[]).unwrap();
        let catalog = doc.get(doc.root().unwrap()).as_dict().cloned().unwrap();
        assert_eq!(catalog.contains(b"PageLabels"), stays, "{extra}");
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

/// Eight pages, `a` to `h` (objects 3 to 10), labelled i, A-1, A-2, a, b, A, 7, 8 by a tree of
/// three levels: root 11 ▸ branch 12 ▸ leaves 14 (pages 0 and 1) and 15 (page 3), and leaf 13
/// (pages 5 and 6) under the root. Every node has a key of its own, and so have a label
/// dictionary written in a leaf and one that is an object of its own (16).
fn eight() -> Document {
    build(&[
        "<< /Type /Catalog /Pages 2 0 R /PageLabels 11 0 R >>",
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R 7 0 R 8 0 R 9 0 R 10 0 R] /Count 8 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Kids [12 0 R 13 0 R] /Mine (root) >>",
        "<< /Limits [0 3] /Kids [14 0 R 15 0 R] /Mine (branch) >>",
        "<< /Limits [5 6] /Nums [5 << /S /A >> 6 16 0 R] /Mine (right) >>",
        "<< /Limits [0 1] /Nums [0 << /S /r >> 1 << /S /D /P (A-) /Mine true >>] /Mine (left) >>",
        "<< /Limits [3 3] /Nums [3 << /S /a >>] /Mine (middle) >>",
        "<< /S /D /St 7 /Mine 7 >>",
    ])
}

/// The nodes of [`eight`] are the objects they were: the root 11, and under it what is left
/// of 12 to 15, each with the kids it had (but for one that left).
fn assert_the_nodes_of_eight(doc: &Document, what: &str) {
    let catalog = doc.get(doc.root().unwrap()).as_dict().cloned().unwrap();
    assert_eq!(catalog.get(b"PageLabels"), Some(&Object::Ref(ObjRef::new(11, 0))), "{what}");
    for (object, _, _) in nodes(doc) {
        assert!(object.is_some_and(|r| (11..=15).contains(&r.num)), "{what}: node {object:?} is one the file had");
    }
    assert_valid(doc, what);
    let saved = Document::open(Arc::new(write_full(doc, &SaveOptions::default()).unwrap())).unwrap();
    assert_eq!(page_labels(&saved).unwrap(), page_labels(doc).unwrap(), "{what}");
    assert_eq!(shape(&saved), shape(doc), "{what}");
}

#[test]
fn the_deep_fixture_reads_as_described() {
    assert_eq!(labelled(&eight()), "a=i b=A-1 c=A-2 d=a e=b f=A g=7 h=8");
    assert_eq!(shape(&eight()), ["root - []", "branch 0..3 []", "left 0..1 [0 1]", "middle 3..3 [3]", "right 5..6 [5 6]"]);
}

/// Pages that go in or leave move the ranges inside the nodes that hold them: every node is
/// the object it was, with its own key, and states the limits of what it holds now. The tree
/// used to be written again as one flat array in the root: the branch and the leaves were
/// gone, and with them the keys they had.
#[test]
fn an_insert_and_a_delete_keep_a_tree_of_nodes() {
    let mut doc = eight();
    insert_blank_page(&mut doc, 2, 200.0, 300.0).unwrap();
    assert_eq!(labelled(&doc), "a=i b=A-1 +=A-2 c=A-3 d=a e=b f=A g=7 h=8");
    assert_eq!(shape(&doc), ["root - []", "branch 0..4 []", "left 0..1 [0 1]", "middle 4..4 [4]", "right 6..7 [6 7]"]);
    assert_the_nodes_of_eight(&doc, "inserted at 2");
    assert!(doc.repair_log().is_empty());
    // The very label objects, where they were.
    let right = doc.get(ObjRef::new(13, 0)).as_dict().cloned().unwrap();
    assert_eq!(own_nums(&doc, &right).get(3), Some(&Object::Ref(ObjRef::new(16, 0))));
    let left = doc.get(ObjRef::new(14, 0)).as_dict().cloned().unwrap();
    assert_eq!(own_nums(&doc, &left).get(3).and_then(Object::as_dict).and_then(|d| d.get(b"Mine")), Some(&Object::Bool(true)));

    let mut doc = eight();
    duplicate_pages(&mut doc, &[6], Some(0)).unwrap();
    assert_eq!(labelled(&doc), "+=i a=ii b=A-1 c=A-2 d=a e=b f=A g=7 h=8");
    assert_eq!(shape(&doc), ["root - []", "branch 0..4 []", "left 0..2 [0 2]", "middle 4..4 [4]", "right 6..7 [6 7]"]);
    assert_the_nodes_of_eight(&doc, "duplicated to the front");

    let mut doc = eight();
    import_pages(&mut doc, &two(), &[0, 1], 6).unwrap();
    assert_eq!(labelled(&doc), "a=i b=A-1 c=A-2 d=a e=b f=A +=B +=C g=7 h=8");
    assert_eq!(shape(&doc), ["root - []", "branch 0..3 []", "left 0..1 [0 1]", "middle 3..3 [3]", "right 5..8 [5 8]"]);
    assert_the_nodes_of_eight(&doc, "imported at 6");

    let mut doc = eight();
    delete_pages(&mut doc, &[3]).unwrap();
    assert_eq!(labelled(&doc), "a=i b=A-1 c=A-2 e=a f=A g=7 h=8");
    assert_eq!(shape(&doc), ["root - []", "branch 0..3 []", "left 0..1 [0 1]", "middle 3..3 [3]", "right 4..5 [4 5]"]);
    assert_the_nodes_of_eight(&doc, "deleted page 4");
    assert!(doc.repair_log().is_empty());

    let mut doc = eight();
    delete_pages(&mut doc, &[0, 7]).unwrap();
    // Of the two ranges that come to the first page, the one that still has pages stands.
    assert_eq!(labelled(&doc), "b=A-1 c=A-2 d=a e=b f=A g=7");
    assert_eq!(shape(&doc), ["root - []", "branch 0..2 []", "left 0..0 [0]", "middle 2..2 [2]", "right 4..5 [4 5]"]);
    assert_the_nodes_of_eight(&doc, "deleted the first and the last page");
}

/// A node whose ranges all lose their pages leaves the tree, which a node that holds nothing
/// has no limits to state in; the others stay. It had a key of its own, so its going is noted
/// in the repair log; a node with nothing but its ranges goes without a note.
#[test]
fn a_node_left_without_ranges_leaves_the_tree_and_is_noted() {
    let mut doc = eight();
    delete_pages(&mut doc, &[3, 4]).unwrap();
    assert_eq!(labelled(&doc), "a=i b=A-1 c=A-2 f=A g=7 h=8");
    assert_eq!(shape(&doc), ["root - []", "branch 0..1 []", "left 0..1 [0 1]", "right 3..4 [3 4]"]);
    assert_the_nodes_of_eight(&doc, "deleted pages 4 and 5");
    let log = doc.repair_log().to_vec();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("page label list") && log[0].contains("/Mine"), "{log:?}");
    // The branch goes with its last leaf.
    delete_pages(&mut doc, &[0, 1, 2]).unwrap();
    assert_eq!(labelled(&doc), "f=A g=7 h=8");
    assert_eq!(shape(&doc), ["root - []", "right 0..1 [0 1]"]);
    assert_the_nodes_of_eight(&doc, "deleted the first pages");
    assert_eq!(doc.repair_log().len(), 3);
    // A leaf with no key of its own.
    let mut doc = six();
    doc.update_dict(ObjRef::new(10, 0), |leaf| {
        leaf.remove(b"Mine");
    })
    .unwrap();
    delete_pages(&mut doc, &[0, 1, 2]).unwrap();
    assert_eq!(labelled(&doc), "d=A-1 e=A-2 f=C");
    assert_eq!(shape(&doc), ["root - []", "right 0..2 [0 2]"]);
    assert!(doc.repair_log().is_empty(), "{:?}", doc.repair_log());
}

/// Moved and reversed pages keep their labels, and the tree its nodes: the ranges the new
/// order takes go into the nodes by the pages each node held.
#[test]
fn a_move_and_a_reversal_keep_a_tree_of_nodes() {
    let mut doc = eight();
    move_pages(&mut doc, &[6], 0).unwrap();
    assert_eq!(labelled(&doc), "g=7 a=i b=A-1 c=A-2 d=a e=b f=A h=8");
    assert_eq!(shape(&doc), ["root - []", "branch 0..4 []", "left 0..2 [0 1 2]", "middle 4..4 [4]", "right 6..7 [6 7]"]);
    assert_the_nodes_of_eight(&doc, "moved page 7 to the front");
    // The range that moved whole is the very object, with its key.
    let left = doc.get(ObjRef::new(14, 0)).as_dict().cloned().unwrap();
    assert_eq!(own_nums(&doc, &left).get(1), Some(&Object::Ref(ObjRef::new(16, 0))));
    assert_eq!(doc.get(ObjRef::new(16, 0)).as_dict().and_then(|d| d.int(b"Mine")), Some(7));

    let mut doc = eight();
    reverse_pages(&mut doc, &[0, 1, 2, 3, 4, 5, 6, 7]).unwrap();
    assert_eq!(labelled(&doc), "h=8 g=7 f=A e=b d=a c=A-2 b=A-1 a=i");
    assert_eq!(shape(&doc), ["root - []", "branch 0..4 []", "left 0..2 [0 1 2]", "middle 3..4 [3 4]", "right 5..7 [5 6 7]"]);
    assert_the_nodes_of_eight(&doc, "reversed");
    reverse_pages(&mut doc, &[0, 1, 2, 3, 4, 5, 6, 7]).unwrap();
    assert_eq!(labelled(&doc), "a=i b=A-1 c=A-2 d=a e=b f=A g=7 h=8");
    assert_eq!(shape(&doc), ["root - []", "branch 0..3 []", "left 0..1 [0 1]", "middle 3..3 [3]", "right 5..6 [5 6]"]);
    assert_the_nodes_of_eight(&doc, "reversed twice");
}

/// Number Pages and a new list of ranges write the tree the document has: its nodes stay,
/// and a range that is not changed is the value it was, with every key it has. They used to
/// put a new flat tree in the catalog: nothing of the old one was left.
#[test]
fn numbering_pages_keeps_a_tree_of_nodes() {
    let mut doc = eight();
    crate::number_pages(&mut doc, 2, 3, LabelStyle::UpperRoman, "", 1).unwrap();
    assert_eq!(labelled(&doc), "a=i b=A-1 c=I d=II e=b f=A g=7 h=8");
    assert_eq!(shape(&doc), ["root - []", "branch 0..4 []", "left 0..2 [0 1 2]", "middle 4..4 [4]", "right 5..6 [5 6]"]);
    assert_the_nodes_of_eight(&doc, "numbered pages 3 and 4");
    let left = doc.get(ObjRef::new(14, 0)).as_dict().cloned().unwrap();
    assert_eq!(own_nums(&doc, &left).get(3).and_then(Object::as_dict).and_then(|d| d.get(b"Mine")), Some(&Object::Bool(true)));
    let right = doc.get(ObjRef::new(13, 0)).as_dict().cloned().unwrap();
    assert_eq!(own_nums(&doc, &right).get(3), Some(&Object::Ref(ObjRef::new(16, 0))));
    assert!(doc.repair_log().is_empty());

    // The ranges as they are: nothing is written.
    let mut doc = eight();
    let ranges = page_label_ranges(&doc);
    set_page_label_ranges(&mut doc, &ranges).unwrap();
    for n in 11..=16 {
        assert_eq!(doc.get(ObjRef::new(n, 0)), eight().get(ObjRef::new(n, 0)), "object {n}");
    }
    // One range for all pages: the nodes that held the others go, and that is noted.
    set_page_label_ranges(&mut doc, &[LabelRange { start: 0, style: LabelStyle::LowerRoman, prefix: String::new(), first: 1 }]).unwrap();
    assert_eq!(labelled(&doc), "a=i b=ii c=iii d=iv e=v f=vi g=vii h=viii");
    assert_eq!(shape(&doc), ["root - []", "branch 0..0 []", "left 0..0 [0]"]);
    assert_the_nodes_of_eight(&doc, "one range");
    assert_eq!(doc.repair_log().len(), 2);
    // A tree no reader takes gives way to a new one.
    let mut doc = build(&[
        "<< /Type /Catalog /Pages 2 0 R /PageLabels 4 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Nums [0 << /S /r >>] /Kids [4 0 R] >>",
    ]);
    set_page_label_ranges(&mut doc, &[LabelRange { start: 0, style: LabelStyle::UpperAlpha, prefix: String::new(), first: 1 }]).unwrap();
    assert_eq!(page_labels(&doc).unwrap(), ["A"]);
}

/// A node another object of the file refers to as well is not written where it is: the tree
/// gets a copy with the change, and the other reference reads what it read.
#[test]
fn a_node_others_refer_to_is_left_as_it_is_for_them() {
    let mut doc = eight();
    let root = doc.root().unwrap();
    doc.update_dict(root, |catalog| catalog.set(b"Other".to_vec(), Object::Ref(ObjRef::new(13, 0)))).unwrap();
    let before = doc.get(ObjRef::new(13, 0));
    insert_blank_page(&mut doc, 2, 200.0, 300.0).unwrap();
    assert_eq!(labelled(&doc), "a=i b=A-1 +=A-2 c=A-3 d=a e=b f=A g=7 h=8");
    assert_eq!(doc.get(ObjRef::new(13, 0)), before);
    assert_eq!(shape(&doc), ["root - []", "branch 0..4 []", "left 0..1 [0 1]", "middle 4..4 [4]", "right 6..7 [6 7]"]);
    let kids = tree(&doc).get(b"Kids").and_then(Object::as_array).cloned().unwrap();
    assert_eq!(kids.first(), Some(&Object::Ref(ObjRef::new(12, 0))));
    assert!(kids.get(1).and_then(Object::as_ref).is_some_and(|copy| copy.num > 16), "{kids:?}");
}

/// An edit of the pages or the labels, as a test tries it.
type Edit<'a> = &'a dyn Fn(&mut Document) -> Result<(), OrganizeError>;

/// A document of `count` pages (objects 3 on) whose catalog has `labels` for `/PageLabels`,
/// then the objects `more`.
fn paged(count: usize, labels: &str, more: &[String]) -> Document {
    let mut bodies = vec![format!("<< /Type /Catalog /Pages 2 0 R /PageLabels {labels} >>")];
    let kids = (0..count).map(|i| format!("{} 0 R", i + 3)).collect::<Vec<_>>().join(" ");
    bodies.push(format!("<< /Type /Pages /Kids [{kids}] /Count {count} /MediaBox [0 0 200 300] >>"));
    bodies.extend((0..count).map(|_| "<< /Type /Page /Parent 2 0 R >>".to_string()));
    bodies.extend(more.iter().cloned());
    build(&bodies.iter().map(String::as_str).collect::<Vec<_>>())
}

/// A label tree that costs a reader all but `slack` of what it takes, before the `ranges` its
/// one leaf holds are counted: a root whose kids are that leaf (object `leaf`) and as many
/// nodes that hold nothing as it takes.
fn padded(leaf: usize, slack: usize) -> String {
    // The root, its list of kids, the leaf; each empty node is an entry of that list and a node.
    let empty = (MAX_LABEL_TREE_WORK - slack - 3) / 2;
    format!("<< /Kids [{leaf} 0 R {}] /Mine 1 >>", "<< >> ".repeat(empty))
}

/// The tree an edit writes is counted with the nodes it keeps, as the readers count it: a
/// reversal that needs more ranges than the tree has room for is refused before anything
/// changes, and one that just fits is written and read by the viewer. Only the ranges and one
/// root were counted, so a tree of many nodes was written past what the viewer takes, and
/// the viewer then showed no label of it at all.
#[test]
fn a_reorder_counts_the_nodes_the_tree_keeps() {
    // Ten pages, one decimal range, in a tree with room for seven ranges in all.
    let fixture = || paged(10, &padded(13, 7), &["<< /Limits [0 0] /Nums [0 << /S /D /P (p) >>] /Mine (leaf) >>".to_string()]);
    let original = fixture();
    let labels = page_labels(&original).unwrap();
    assert_eq!(viewer(&original).as_ref(), Ok(&labels), "both readers take the tree as the file has it");
    // The first seven pages reversed: eight ranges, one more than there is room for.
    let mut doc = fixture();
    let refused = reverse_pages(&mut doc, &[0, 1, 2, 3, 4, 5, 6]).unwrap_err();
    assert!(refused.to_string().contains("more label ranges than a document can hold"), "{refused}");
    assert_eq!(tree(&doc), tree(&original), "the tree is as it was");
    assert_eq!(doc.object_numbers(), original.object_numbers(), "no dictionary was added for a refused edit");
    assert_eq!(pages(&doc).unwrap().iter().map(|p| p.obj.num).collect::<Vec<_>>(), (3..13).collect::<Vec<_>>(), "the pages stay");
    assert_eq!(viewer(&doc).as_ref(), Ok(&labels));
    // The first six reversed: seven ranges, which just fit.
    let mut doc = fixture();
    reverse_pages(&mut doc, &[0, 1, 2, 3, 4, 5]).unwrap();
    let kept: Vec<String> = ["p6", "p5", "p4", "p3", "p2", "p1", "p7", "p8", "p9", "p10"].map(String::from).to_vec();
    assert_eq!(page_labels(&doc).unwrap(), kept);
    assert_eq!(viewer(&doc), Ok(kept), "the viewer takes the tree that was written");
    assert_eq!(keys(&doc), [0, 1, 2, 3, 4, 5, 6]);
}

/// The label reader of the edits and the viewer's count a tree alike: one with a kid that is
/// no node for every entry a reader has left is taken by both, and one entry more is refused
/// by both. The edits' reader used to count a kid that is no node as a node, so it refused a
/// tree the viewer took, and an edit left that tree as it was under pages that had moved.
#[test]
fn both_readers_count_a_tree_alike() {
    let with_nulls = |nulls: usize| {
        let labels = format!("<< /Kids [13 0 R {}] >>", "null ".repeat(nulls));
        paged(10, &labels, &["<< /Limits [0 0] /Nums [0 << /S /r >>] >>".to_string()])
    };
    // The root, its kids, the leaf and its one pair.
    let fits = MAX_LABEL_TREE_WORK - 4;
    let doc = with_nulls(fits);
    let labels = page_labels(&doc).unwrap();
    assert_eq!(labels[..3], ["i", "ii", "iii"]);
    assert_eq!(PageLabels::new(&doc).map(|view| view.label(9)), Ok(Ok("x".to_string())));
    assert_eq!(viewer(&doc), Ok(labels));
    let over = with_nulls(fits + 1);
    assert!(PageLabels::new(&over).is_err(), "the edits' reader refuses one entry more");
    assert!(viewer(&over).is_err(), "and so does the viewer");
    // An edit of the tree both take keeps the labels for both.
    let mut doc = with_nulls(fits - 1);
    insert_blank_page(&mut doc, 0, 200.0, 300.0).unwrap();
    let labels = page_labels(&doc).unwrap();
    assert_eq!(labels[..3], ["i", "ii", "iii"]);
    assert_eq!(viewer(&doc), Ok(labels));
}

/// Trees that cost a reader nearly all it takes, random ranges, random edits: an edit either
/// writes a tree both readers take, with the labels it is to keep, or changes nothing.
#[test]
fn near_the_limit_an_edit_writes_a_tree_both_readers_take_or_none() {
    let mut seed = 0x243f_6a88_85a3_08d3u64;
    let mut next = |bound: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        usize::try_from((seed >> 33) % bound.max(1) as u64).unwrap_or_default()
    };
    let specs = ["<< /S /D >>", "<< /S /r /Mine 1 >>", "<< /S /A /P (A-) >>", "<< /P (Cover) >>", "<< /S /D /St 7 >>"];
    let (mut written, mut refused) = (0, 0);
    for round in 0..40 {
        let count = 4 + next(8);
        let mut starts: Vec<usize> = (0..1 + next(3)).map(|_| next(count)).collect();
        starts.push(0);
        starts.sort_unstable();
        starts.dedup();
        let nums = starts.iter().map(|start| format!("{start} {} ", specs[next(specs.len())])).collect::<String>();
        let high = starts.last().copied().unwrap_or_default();
        // Room for the ranges it has and up to five more.
        let slack = starts.len() + next(6);
        let leaf = format!("<< /Limits [0 {high}] /Nums [{nums}] /Mine (leaf) >>");
        let original = paged(count, &padded(count + 3, slack), &[leaf]);
        let what = format!("round {round}: {count} pages, /Nums [{nums}], room for {slack}");
        let labels = page_labels(&original).unwrap();
        assert_eq!(viewer(&original).as_ref(), Ok(&labels), "{what}");
        let numbers = |doc: &Document| pages(doc).unwrap().iter().map(|p| p.obj.num).collect::<Vec<_>>();
        let was = numbers(&original);
        let picked: Vec<usize> = (0..count).filter(|_| next(2) == 0).collect();
        let picked = if picked.len() < 2 { vec![0, count - 1] } else { picked };
        let to = next(count + 1);
        let edits: [(&str, Edit); 4] = [
            ("moved", &|doc| move_pages(doc, &picked, to)),
            ("reversed", &|doc| reverse_pages(doc, &picked)),
            ("deleted", &|doc| delete_pages(doc, &picked[..1])),
            ("inserted", &|doc| insert_blank_page(doc, to, 200.0, 300.0).map(|_| ())),
        ];
        for (edit, apply) in edits {
            let mut doc = original.clone();
            match apply(&mut doc) {
                Ok(()) => {
                    written += 1;
                    let now = page_labels(&doc).unwrap();
                    assert_eq!(viewer(&doc).as_ref(), Ok(&now), "{what}, {edit} {picked:?} to {to}: the viewer takes the tree");
                    if edit == "moved" || edit == "reversed" {
                        let kept: Vec<String> = numbers(&doc).iter().map(|num| labels[was.iter().position(|n| n == num).unwrap()].clone()).collect();
                        assert_eq!(now, kept, "{what}, {edit} {picked:?} to {to}");
                    }
                }
                Err(e) => {
                    refused += 1;
                    assert!(edit == "moved" || edit == "reversed", "{what}, {edit}: only a reorder makes more ranges: {e}");
                    assert!(e.to_string().contains("more label ranges than a document can hold"), "{what}, {edit}: {e}");
                    assert_eq!(tree(&doc), tree(&original), "{what}, {edit}: the tree is as it was");
                    assert_eq!(numbers(&doc), was, "{what}, {edit}: the pages stay");
                    assert_eq!(doc.object_numbers(), original.object_numbers(), "{what}, {edit}: nothing was added");
                }
            }
        }
    }
    assert!(written > 40 && refused > 10, "{written} edits were written and {refused} refused");
}

/// Many ranges that name one label dictionary share it while a reorder is worked out: the
/// dictionary is copied only for a run that needs a first number of its own, and what those
/// copies hold is counted before the first is made. Each range used to get a copy of the
/// whole dictionary, with whatever other software had put into it, before anything was
/// counted.
#[test]
fn ranges_that_share_a_dictionary_copy_it_only_for_a_new_first_number() {
    // 200 pages, each a range of its own that names the one dictionary, which holds a quarter
    // of a megabyte this crate does not know. Every page shows 5.
    let count = 200;
    let shared = format!("<< /S /D /St 5 /Mine ({}) >>", "x".repeat(256 << 10));
    let nums = (0..count).map(|i| format!("{i} {} 0 R ", count + 3)).collect::<String>();
    let mut doc = paged(count, &format!("<< /Nums [{nums}] >>"), std::slice::from_ref(&shared));
    let labels = page_labels(&doc).unwrap();
    crate::take_work();
    move_pages(&mut doc, &[0, 1, 2], count).unwrap();
    assert_eq!(crate::take_work(), 0, "no dictionary is copied: every run is a range as the tree has it");
    reverse_pages(&mut doc, &(0..count).collect::<Vec<_>>()).unwrap();
    assert_eq!(crate::take_work(), 0);
    assert_eq!(page_labels(&doc).unwrap(), labels);
    assert_eq!(viewer(&doc), Ok(labels));

    // One range over 200 pages, its dictionary a megabyte: reversed, every page but one needs
    // a copy with its own first number, 199 MiB in all. Refused before the first copy.
    let big = format!("<< /S /D /Mine ({}) >>", "x".repeat(1 << 20));
    let fixture = || paged(count, &format!("<< /Nums [0 {} 0 R] >>", count + 3), std::slice::from_ref(&big));
    let mut doc = fixture();
    let before = tree(&doc);
    crate::take_work();
    let refused = reverse_pages(&mut doc, &(0..count).collect::<Vec<_>>()).unwrap_err();
    assert!(refused.to_string().contains("copied more often than an edit carries over (64 MiB)"), "{refused}");
    assert_eq!(crate::take_work(), 0, "refused before a dictionary is copied");
    assert_eq!(tree(&doc), before);
    assert_eq!(doc.object_numbers(), fixture().object_numbers(), "no object was added");
    assert_eq!(pages(&doc).unwrap().first().map(|p| p.obj.num), Some(3), "the pages stay as they are");
    // Twenty pages reversed: twenty copies, which is within what an edit carries.
    let labels = page_labels(&doc).unwrap();
    reverse_pages(&mut doc, &(0..20).collect::<Vec<_>>()).unwrap();
    assert_eq!(crate::take_work(), 20, "one copy for each run that starts at a number of its own");
    let mut kept = labels.clone();
    kept[..20].reverse();
    assert_eq!(page_labels(&doc).unwrap(), kept);
    assert_eq!(viewer(&doc), Ok(kept));
}

/// One array of pairs given to many nodes, its one range a megabyte written in the array:
/// each node that reads it would have its own copy of that range. What an edit copies out of
/// the tree is counted before it is copied, and past 64 MiB the edit is refused and says so
/// (the viewer shows the tree's labels, so it is not left behind as one that labels nothing).
/// These copies were bounded by nothing.
#[test]
fn what_an_edit_copies_out_of_the_tree_is_counted_first() {
    let nodes = 100;
    let fixture = || {
        let kids = (0..nodes).map(|node| format!("{} 0 R", 6 + node)).collect::<Vec<_>>().join(" ");
        let mut more = vec![format!("[0 << /S /r /Mine ({}) >>]", "x".repeat(1 << 20))];
        more.extend((0..nodes).map(|_| "<< /Limits [0 0] /Nums 5 0 R >>".to_string()));
        paged(2, &format!("<< /Kids [{kids}] >>"), &more)
    };
    let doc = fixture();
    assert_eq!(page_labels(&doc).unwrap(), ["i", "ii"]);
    assert_eq!(viewer(&doc), Ok(vec!["i".to_string(), "ii".to_string()]), "the viewer shows these labels");
    let edits: [Edit; 3] = [&|doc| move_pages(doc, &[0], 2), &|doc| insert_blank_page(doc, 0, 200.0, 300.0).map(|_| ()), &|doc| {
        number_pages(doc, 0, 0, LabelStyle::Decimal, "", 1)
    }];
    for (at, edit) in edits.iter().enumerate() {
        let mut doc = fixture();
        let before = tree(&doc);
        let refused = edit(&mut doc).unwrap_err();
        assert!(refused.to_string().contains("more than 64 MiB of data"), "edit {at}: {refused}");
        assert_eq!(tree(&doc), before, "edit {at}");
    }
    // Sixty such nodes are within it: the labels follow.
    let nodes = 60;
    let kids = (0..nodes).map(|node| format!("{} 0 R", 6 + node)).collect::<Vec<_>>().join(" ");
    let mut more = vec![format!("[0 << /S /r /Mine ({}) >>]", "x".repeat(1 << 20))];
    more.extend((0..nodes).map(|_| "<< /Limits [0 0] /Nums 5 0 R >>".to_string()));
    let mut doc = paged(2, &format!("<< /Kids [{kids}] >>"), &more);
    move_pages(&mut doc, &[0], 2).unwrap();
    assert_eq!(page_labels(&doc).unwrap(), ["ii", "i"]);
    assert_eq!(viewer(&doc), Ok(vec!["ii".to_string(), "i".to_string()]));
}
