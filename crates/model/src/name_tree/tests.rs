use std::sync::Arc;

use super::*;

const TREE: &[u8] = b"Templates";

/// A document whose objects 1, 2, … are `objs`, object 1 its catalog.
fn build(objs: &[&str]) -> Document {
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
    Document::open(Arc::new(out)).unwrap()
}

/// A tree of three levels, every node with a key of its own that no name tree has:
/// root 2 ▸ branch 3 ▸ leaves 5 (b, d) and 6 (f, h), and leaf 4 (m, p) under the root.
fn deep() -> Document {
    build(&[
        "<< /Type /Catalog /Names << /Templates 2 0 R /Dests 7 0 R >> >>",
        "<< /Kids [3 0 R 4 0 R] /Note (root) >>",
        "<< /Limits [(b) (h)] /Kids [5 0 R 6 0 R] /Note (branch) >>",
        "<< /Limits [(m) (p)] /Names [(m) 5 (p) 6] /Note (right) >>",
        "<< /Limits [(b) (d)] /Names [(b) 1 (d) 2] /Note (left) >>",
        "<< /Limits [(f) (h)] /Names [(f) 3 (h) 4] /Note (middle) >>",
        "<< /Names [(elsewhere) 9] >>",
    ])
}

fn dict(doc: &Document, n: u32) -> Dict {
    doc.get(ObjRef::new(n, 0)).as_dict().cloned().unwrap()
}

fn note(doc: &Document, n: u32) -> String {
    dict(doc, n).get(b"Note").and_then(Object::as_string).map(PdfString::to_text).unwrap_or_default()
}

fn stated(doc: &Document, node: &Dict) -> Option<(String, String)> {
    limits(doc, node).map(|(l, h)| (String::from_utf8(l).unwrap(), String::from_utf8(h).unwrap()))
}

fn limits_of(doc: &Document, n: u32) -> Option<(String, String)> {
    stated(doc, &dict(doc, n))
}

fn pair(low: &str, high: &str) -> Option<(String, String)> {
    Some((low.into(), high.into()))
}

/// Every pair of the tree in order, checked as a strict reader needs it: the keys ascend, and
/// every node under the root that holds a key states exactly its least and greatest one.
fn pairs(doc: &Document) -> Vec<(String, i64)> {
    pairs_in(doc, TREE)
}

/// [`pairs`] of the name dictionary's tree `tree`.
fn pairs_in(doc: &Document, tree: &[u8]) -> Vec<(String, i64)> {
    fn walk(doc: &Document, node: &Dict, root: bool, out: &mut Vec<(String, i64)>) {
        let from = out.len();
        for p in array(doc, node, b"Names").unwrap_or_default().chunks(2) {
            out.push((String::from_utf8(key_of(doc, &p[0]).unwrap()).unwrap(), doc.resolve(&p[1]).as_int().unwrap_or(-1)));
        }
        for kid in array(doc, node, b"Kids").unwrap_or_default() {
            walk(doc, doc.resolve(&kid).as_dict().unwrap(), false, out);
        }
        let held = &out[from..];
        if !root {
            let truth = held.first().zip(held.last()).map(|(l, h)| (l.0.clone(), h.0.clone()));
            assert_eq!(stated(doc, node), truth, "the limits of a node holding {held:?}");
        }
    }
    let mut out = Vec::new();
    let slot = tree_slot(doc, tree);
    if let Some(root) = slot.as_ref().and_then(|s| doc.resolve(s).as_dict().cloned()) {
        walk(doc, &root, true, &mut out);
    }
    assert!(out.windows(2).all(|w| w[0].0 < w[1].0), "keys out of order: {out:?}");
    out
}

/// What a reader that trusts `/Limits` finds for `key`: it enters only the kids whose limits
/// hold it.
fn lookup(doc: &Document, key: &str) -> Option<i64> {
    let mut node = doc.resolve(&tree_slot(doc, TREE)?).as_dict()?.clone();
    loop {
        for p in array(doc, &node, b"Names").unwrap_or_default().chunks(2) {
            if key_of(doc, &p[0]).unwrap() == key.as_bytes() {
                return doc.resolve(&p[1]).as_int();
            }
        }
        let kids = array(doc, &node, b"Kids")?;
        node = kids
            .iter()
            .filter_map(|k| doc.resolve(k).as_dict().cloned())
            .find(|k| limits(doc, k).is_some_and(|(l, h)| l.as_slice() <= key.as_bytes() && key.as_bytes() <= h.as_slice()))?;
    }
}

fn keys(doc: &Document) -> String {
    pairs(doc).iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(" ")
}

fn is(key: &'static str) -> impl Fn(&[u8]) -> bool {
    move |k| k == key.as_bytes()
}

/// The nodes are the objects they were and have the keys of their own; the other tree of the
/// name dictionary is where it was.
fn every_node_is_kept(doc: &Document) {
    assert_eq!([2, 3, 4, 5, 6].map(|n| note(doc, n)), ["root", "branch", "right", "left", "middle"]);
    let names = dict(doc, 1).get(b"Names").and_then(Object::as_dict).cloned().unwrap();
    assert_eq!(names.reference(TREE), Some(ObjRef::new(2, 0)));
    assert_eq!(names.reference(b"Dests"), Some(ObjRef::new(7, 0)));
    assert_eq!(dict(doc, 2).get(b"Kids"), Some(&Object::Array(vec![Object::Ref(ObjRef::new(3, 0)), Object::Ref(ObjRef::new(4, 0))])));
    assert!(!dict(doc, 2).contains(b"Limits"), "the root states no limits");
}

#[test]
fn a_pair_leaves_its_own_leaf_and_the_limits_follow() {
    // From the middle of nothing: the last key of a leaf, the first of the whole tree, the
    // last of the whole tree.
    let mut doc = deep();
    assert_eq!(remove(&mut doc, TREE, is("d")).unwrap(), Some((b"d".to_vec(), Object::Int(2))));
    assert_eq!(keys(&doc), "b f h m p");
    assert_eq!([limits_of(&doc, 5), limits_of(&doc, 3)], [pair("b", "b"), pair("b", "h")]);
    every_node_is_kept(&doc);

    assert!(remove(&mut doc, TREE, is("b")).unwrap().is_some());
    assert_eq!(keys(&doc), "f h m p");
    // The emptied leaf has a key of its own: it stays, and states no limits any more.
    assert_eq!(dict(&doc, 5).get(b"Names"), Some(&Object::Array(Vec::new())));
    assert_eq!([limits_of(&doc, 5), limits_of(&doc, 3)], [None, pair("f", "h")]);
    every_node_is_kept(&doc);

    assert!(remove(&mut doc, TREE, is("p")).unwrap().is_some());
    assert_eq!(keys(&doc), "f h m");
    assert_eq!(limits_of(&doc, 4), pair("m", "m"));
    assert_eq!(["f", "h", "m", "b", "p"].map(|k| lookup(&doc, k)), [Some(3), Some(4), Some(5), None, None]);
    assert_eq!(remove(&mut doc, TREE, is("nothing")).unwrap(), None);
    every_node_is_kept(&doc);
}

#[test]
fn a_pair_goes_into_the_leaf_its_key_belongs_to() {
    let mut doc = deep();
    // Before every key, between two leaves, inside a leaf, after every key.
    for (key, value) in [("a", 10), ("e", 11), ("g", 12), ("z", 13)] {
        insert_new(&mut doc, TREE, key.as_bytes().to_vec(), Object::Int(value)).unwrap();
    }
    assert_eq!(keys(&doc), "a b d e f g h m p z");
    assert_eq!(
        [5, 6, 4, 3].map(|n| limits_of(&doc, n)),
        [pair("a", "e"), pair("f", "h"), pair("m", "z"), pair("a", "h")],
        "each key in the leaf before whose next neighbour it lies",
    );
    assert_eq!(["a", "e", "g", "z", "d"].map(|k| lookup(&doc, k)), [Some(10), Some(11), Some(12), Some(13), Some(2)]);
    every_node_is_kept(&doc);
    // A key the leaf has is not put again; it gets a value where the caller asks for that.
    assert!(matches!(insert_new(&mut doc, TREE, b"g".to_vec(), Object::Int(99)), Err(NameTreeError::Taken)));
    assert_eq!(lookup(&doc, "g"), Some(12));
    assert!(replace(&mut doc, TREE, is("g"), Object::Int(99)).unwrap());
    assert_eq!((keys(&doc).as_str(), lookup(&doc, "g")), ("a b d e f g h m p z", Some(99)));
    assert!(replace(&mut doc, TREE, is("m"), Object::Int(77)).unwrap());
    assert!(!replace(&mut doc, TREE, is("nothing"), Object::Int(0)).unwrap());
    assert_eq!(lookup(&doc, "m"), Some(77));
    every_node_is_kept(&doc);
}

#[test]
fn an_emptied_leaf_is_passed_over_and_can_be_filled_again() {
    let mut doc = deep();
    let taken = remove_all(&mut doc, TREE, |k, _| k == b"b" || k == b"d").unwrap();
    assert_eq!(taken, [(b"b".to_vec(), Object::Int(1)), (b"d".to_vec(), Object::Int(2))]);
    assert_eq!((keys(&doc).as_str(), limits_of(&doc, 3)), ("f h m p", pair("f", "h")));
    // A key before every other goes into the first leaf that holds one, not the empty one.
    insert_new(&mut doc, TREE, b"a".to_vec(), Object::Int(1)).unwrap();
    assert_eq!((keys(&doc).as_str(), limits_of(&doc, 6), limits_of(&doc, 5)), ("a f h m p", pair("a", "h"), None));
    assert_eq!(lookup(&doc, "a"), Some(1));
    every_node_is_kept(&doc);
    // With every pair gone the nodes are still there, for the keys of their own.
    remove_all(&mut doc, TREE, |_, _| true).unwrap();
    assert_eq!(keys(&doc), "");
    every_node_is_kept(&doc);
    // And the tree takes a pair again.
    insert_new(&mut doc, TREE, b"k".to_vec(), Object::Int(5)).unwrap();
    assert_eq!((keys(&doc).as_str(), lookup(&doc, "k")), ("k", Some(5)));
    every_node_is_kept(&doc);
}

#[test]
fn nodes_with_nothing_of_their_own_leave_with_their_last_pair() {
    let mut doc = build(&[
        "<< /Type /Catalog /Names 2 0 R >>",
        "<< /Templates 3 0 R >>",
        "<< /Kids [4 0 R 5 0 R] >>",
        "<< /Limits [(a) (a)] /Names [(a) 1] >>",
        "<< /Limits [(c) (c)] /Names [(c) 2] >>",
    ]);
    remove(&mut doc, TREE, is("a")).unwrap();
    assert_eq!(dict(&doc, 3).get(b"Kids"), Some(&Object::Array(vec![Object::Ref(ObjRef::new(5, 0))])));
    assert_eq!(keys(&doc), "c");
    remove(&mut doc, TREE, is("c")).unwrap();
    // The tree is gone, and the name dictionary with it: nothing was left in either.
    assert!(!dict(&doc, 1).contains(b"Names"));
    // A document with no tree gets one.
    insert_new(&mut doc, TREE, b"n".to_vec(), Object::Int(3)).unwrap();
    assert_eq!((keys(&doc).as_str(), lookup(&doc, "n")), ("n", Some(3)));
}

#[test]
fn nodes_written_into_their_parents_stay_there() {
    // The name dictionary, the root, a branch and the arrays of a leaf: each written where a
    // reference would stand, or behind a reference where it would be written.
    let mut doc = build(&[
        "<< /Type /Catalog /Names << /Templates << /Note (root) /Kids [<< /Limits [(b) (d)] /Note (inline) /Names [(b) 1 (d) 2] >> 2 0 R] >> >> >>",
        "<< /Limits [(m) (p)] /Names 3 0 R /Note (leaf) >>",
        "[(m) 5 (p) 6]",
    ]);
    insert_new(&mut doc, TREE, b"a".to_vec(), Object::Int(7)).unwrap();
    insert_new(&mut doc, TREE, b"z".to_vec(), Object::Int(8)).unwrap();
    remove(&mut doc, TREE, is("d")).unwrap();
    assert!(replace(&mut doc, TREE, is("b"), Object::Int(9)).unwrap());
    assert_eq!(pairs(&doc), [("a".into(), 7), ("b".into(), 9), ("m".into(), 5), ("p".into(), 6), ("z".into(), 8)]);
    assert_eq!(["a", "b", "z"].map(|k| lookup(&doc, k)), [Some(7), Some(9), Some(8)]);
    let root = dict(&doc, 1).get(b"Names").and_then(Object::as_dict).and_then(|n| n.get(TREE)).and_then(Object::as_dict).cloned().unwrap();
    assert_eq!(root.get(b"Note").and_then(Object::as_string).map(PdfString::to_text).as_deref(), Some("root"));
    let kids = root.get(b"Kids").and_then(Object::as_array).cloned().unwrap();
    let inline = kids[0].as_dict().unwrap();
    assert_eq!(inline.get(b"Note").and_then(Object::as_string).map(PdfString::to_text).as_deref(), Some("inline"));
    assert_eq!(kids[1], Object::Ref(ObjRef::new(2, 0)));
    assert_eq!((note(&doc, 2), dict(&doc, 2).reference(b"Names")), ("leaf".into(), Some(ObjRef::new(3, 0))), "the array is still referred to");
}

#[test]
fn what_cant_be_read_stays_and_a_tree_with_no_place_for_a_key_is_left_alone() {
    // A leaf with a key that is no string, and a kid that is no node, next to a good leaf.
    let odd = [
        "<< /Type /Catalog /Names << /Templates 2 0 R >> >>",
        "<< /Kids [3 0 R 4 0 R 5 0 R] >>",
        "<< /Limits [(b) (d)] /Names [(b) 1 /NoString 2 (d) 3] /Note (odd) >>",
        "<< /Limits [(m) (p)] /Names [(m) 5 (p) 6] >>",
        "42",
    ];
    let mut doc = build(&odd);
    assert!(remove(&mut doc, TREE, is("d")).unwrap().is_some());
    assert!(remove(&mut doc, TREE, is("p")).unwrap().is_some());
    insert_new(&mut doc, TREE, b"n".to_vec(), Object::Int(8)).unwrap();
    assert_eq!(
        dict(&doc, 3).get(b"Names"),
        Some(&Object::Array(vec![Object::String(PdfString::literal(b"b".to_vec())), Object::Int(1), Object::name("NoString"), Object::Int(2)])),
        "the pair that can't be read is where it was",
    );
    assert_eq!(dict(&doc, 2).get(b"Kids").and_then(Object::as_array).map(Vec::len), Some(3), "and so is the kid that is no node");
    assert_eq!((lookup(&doc, "n"), lookup(&doc, "m"), limits_of(&doc, 4)), (Some(8), Some(5), pair("m", "n")));

    // No one place for the key: nothing at all is changed, and the caller hears why.
    let refused: [(&[&str], &str); 4] = [
        (&odd, "a"),
        (&["<< /Type /Catalog /Names << /Templates 2 0 R >> >>", "<< /Kids 7 >>"], "a"),
        (&["<< /Type /Catalog /Names << /Templates 2 0 R >> >>", "<< /Kids [3 0 R] >>", "<< /Limits [(a) (z)] /Kids [2 0 R] >>"], "k"),
        (&["<< /Type /Catalog /Names << /Templates 2 0 R >> >>", "<< /Names [(a) 1 (b)] >>"], "c"),
    ];
    for (objs, key) in refused {
        let mut doc = build(objs);
        let before: Vec<_> = (1..=objs.len() as u32).map(|n| doc.get(ObjRef::new(n, 0))).collect();
        let error = insert_new(&mut doc, TREE, key.as_bytes().to_vec(), Object::Int(0)).unwrap_err();
        assert!(matches!(error, NameTreeError::Shape(_)), "{error}");
        let after: Vec<_> = (1..=objs.len() as u32).map(|n| doc.get(ObjRef::new(n, 0))).collect();
        assert_eq!(before, after, "{objs:?}");
    }
}

#[test]
fn trees_that_never_end_are_left_and_many_pairs_go_in_one_pass() {
    // A branch that is its own kid: the walk ends, and the pair beside it can still go.
    let mut doc = build(&[
        "<< /Type /Catalog /Names << /Templates 2 0 R >> >>",
        "<< /Kids [2 0 R 3 0 R] >>",
        "<< /Limits [(a) (a)] /Names [(a) 1] /Note (x) >>",
    ]);
    assert!(remove(&mut doc, TREE, is("a")).unwrap().is_some());
    assert_eq!(remove(&mut doc, TREE, is("a")).unwrap(), None);

    // Forty leaves of fifty pairs; every second pair is taken in one walk.
    let mut objs = vec!["<< /Type /Catalog /Names << /Templates 2 0 R >> >>".to_string()];
    let key = |n: usize| format!("k{n:05}");
    objs.push(format!("<< /Kids [{}] >>", (0..40).map(|l| format!("{} 0 R", l + 3)).collect::<Vec<_>>().join(" ")));
    for leaf in 0..40 {
        let names: String = (0..50).map(|i| format!("({}) {} ", key(leaf * 50 + i), leaf * 50 + i)).collect();
        objs.push(format!("<< /Limits [({}) ({})] /Names [{names}] >>", key(leaf * 50), key(leaf * 50 + 49)));
    }
    let mut doc = build(&objs.iter().map(String::as_str).collect::<Vec<_>>());
    let taken = remove_all(&mut doc, TREE, |_, v| v.as_int().is_some_and(|n| n % 2 == 0)).unwrap();
    assert_eq!(taken.len(), 1000);
    let left = pairs(&doc);
    assert_eq!(left.len(), 1000);
    assert!(left.iter().all(|(_, n)| n % 2 == 1));
    assert_eq!((lookup(&doc, &key(1999)), lookup(&doc, &key(0))), (Some(1999), None));
}

#[test]
fn limits_over_a_part_that_cant_be_read_are_not_made_narrower() {
    // The branch states (a)…(z); one of its leaves has a pair whose key is no string, so what
    // it holds is not known. Taking (c) out must not pull the branch's limits in to (a)…(x).
    let mut doc = build(&[
        "<< /Type /Catalog /Names << /Templates 2 0 R >> >>",
        "<< /Kids [3 0 R] >>",
        "<< /Limits [(a) (z)] /Kids [4 0 R 5 0 R] >>",
        "<< /Limits [(a) (c)] /Names [(a) 1 (c) 2] >>",
        "<< /Names [/Odd 3 (x) 4] >>",
    ]);
    assert!(remove(&mut doc, TREE, is("c")).unwrap().is_some());
    assert_eq!([limits_of(&doc, 3), limits_of(&doc, 4)], [pair("a", "z"), pair("a", "a")]);
    // A key outside them widens them.
    assert!(remove(&mut doc, TREE, is("a")).unwrap().is_some());
    assert_eq!(dict(&doc, 3).get(b"Kids").and_then(Object::as_array).map(Vec::len), Some(1), "the emptied leaf left");
    assert_eq!(limits_of(&doc, 3), pair("a", "z"));
}

/// The objects 1 to `count` as they are now, to see later that none of them changed.
fn objects(doc: &Document, count: u32) -> Vec<Arc<Object>> {
    (1..=count).map(|n| doc.get(ObjRef::new(n, 0))).collect()
}

fn text(key: &str) -> Object {
    Object::String(PdfString::literal(key.as_bytes().to_vec()))
}

fn save_and_reopen(doc: &Document) -> Document {
    let bytes = pdfcraft_cos::write_incremental(doc, &pdfcraft_cos::SaveOptions::default()).unwrap();
    Document::open(Arc::new(bytes)).unwrap()
}

/// Two trees whose leaves refer to one `/Names` array. Taking a pair out of one tree wrote the
/// array where it was: the pair was gone from the other tree too, whose leaf went on stating
/// limits it no longer held. The edited leaf gets an array of its own.
#[test]
fn an_array_two_trees_refer_to_is_changed_for_one_of_them() {
    let mut doc = build(&[
        "<< /Type /Catalog /Names << /Templates 2 0 R /Pages 3 0 R >> >>",
        "<< /Names 4 0 R /Note (templates) >>",
        "<< /Kids [5 0 R] >>",
        "[(a) 1 (b) 2 (c) 3]",
        "<< /Limits [(a) (c)] /Names 4 0 R >>",
    ]);
    let before = objects(&doc, 5);
    assert_eq!(remove(&mut doc, TREE, is("c")).unwrap(), Some((b"c".to_vec(), Object::Int(3))));
    assert_eq!(keys(&doc), "a b");
    assert_eq!(objects(&doc, 5)[2..], before[2..], "the other tree, and the array it reads, are what they were");
    assert_eq!(pairs_in(&doc, b"Pages"), [("a".into(), 1), ("b".into(), 2), ("c".into(), 3)], "with limits that are true");
    assert_eq!(dict(&doc, 2).get(b"Names"), Some(&Object::Array(vec![text("a"), Object::Int(1), text("b"), Object::Int(2)])), "an array of its own");
    assert_eq!(note(&doc, 2), "templates", "the node is the object it was: only this tree refers to it");
    // Putting a pair in and giving one a value leave the other tree alone as well.
    for edit in 0..2 {
        let mut doc = build(&[
            "<< /Type /Catalog /Names << /Templates 2 0 R /Pages 3 0 R >> >>",
            "<< /Names 4 0 R /Note (templates) >>",
            "<< /Kids [5 0 R] >>",
            "[(a) 1 (b) 2 (c) 3]",
            "<< /Limits [(a) (c)] /Names 4 0 R >>",
        ]);
        if edit == 0 {
            insert_new(&mut doc, TREE, b"z".to_vec(), Object::Int(9)).unwrap();
            assert_eq!(keys(&doc), "a b c z");
        } else {
            assert!(replace(&mut doc, TREE, is("b"), Object::Int(9)).unwrap());
            assert_eq!(lookup(&doc, "b"), Some(9));
        }
        assert_eq!(objects(&doc, 5)[2..], before[2..]);
        assert_eq!(pairs_in(&doc, b"Pages"), [("a".into(), 1), ("b".into(), 2), ("c".into(), 3)]);
    }
}

/// A leaf that a dictionary outside the name trees refers to as well: the tree gets a copy
/// with the change, and the object stays what it was for the other. The copy is the tree's
/// own, and is changed where it is from then on. An incremental save holds all of it.
#[test]
fn a_node_another_object_refers_to_is_copied_for_the_tree() {
    let mut doc = build(&[
        "<< /Type /Catalog /Names << /Templates 2 0 R >> /Private << /Keep 4 0 R >> >>",
        "<< /Kids [3 0 R 4 0 R] /Note (root) >>",
        "<< /Limits [(a) (b)] /Names [(a) 1 (b) 2] >>",
        "<< /Limits [(m) (p)] /Names 5 0 R /Note (shared) >>",
        "[(m) 5 (p) 6]",
    ]);
    let before = objects(&doc, 5);
    assert!(remove(&mut doc, TREE, is("p")).unwrap().is_some());
    assert_eq!(objects(&doc, 5)[3..], before[3..], "the leaf and its array are what they were for the other object");
    let kids = dict(&doc, 2).get(b"Kids").and_then(Object::as_array).cloned().unwrap();
    let copy = kids[1].as_ref().unwrap();
    assert_eq!(
        (note(&doc, 2), kids[0].clone(), copy.num > 5),
        ("root".into(), Object::Ref(ObjRef::new(3, 0)), true),
        "the root is changed where it is"
    );
    assert_eq!(note(&doc, copy.num), "shared", "the copy has the node's own keys");
    assert_eq!((keys(&doc).as_str(), limits_of(&doc, copy.num)), ("a b m", pair("m", "m")));
    // The copy is this tree's alone: no second copy for the next change.
    insert_new(&mut doc, TREE, b"n".to_vec(), Object::Int(7)).unwrap();
    assert!(replace(&mut doc, TREE, is("m"), Object::Int(8)).unwrap());
    assert_eq!(dict(&doc, 2).get(b"Kids").and_then(Object::as_array), Some(&kids));
    assert_eq!(pairs(&doc), [("a".into(), 1), ("b".into(), 2), ("m".into(), 8), ("n".into(), 7)]);
    assert_eq!(objects(&doc, 5)[3..], before[3..]);
    let saved = save_and_reopen(&doc);
    assert_eq!(pairs(&saved), [("a".into(), 1), ("b".into(), 2), ("m".into(), 8), ("n".into(), 7)]);
    assert_eq!(objects(&saved, 5)[3..], before[3..]);
}

/// One root for two trees, as a file that shows and hides templates may have it: a pair put
/// into one is not in the other, and one taken out of the other stays in the first.
#[test]
fn one_root_under_two_names_is_two_trees_after_a_change() {
    let mut doc = build(&["<< /Type /Catalog /Names << /Templates 2 0 R /Pages 2 0 R >> >>", "<< /Names [(a) 1 (b) 2] /Note (both) >>"]);
    insert_new(&mut doc, TREE, b"c".to_vec(), Object::Int(3)).unwrap();
    assert_eq!((keys(&doc).as_str(), pairs_in(&doc, b"Pages").len()), ("a b c", 2));
    assert_eq!(remove(&mut doc, b"Pages", is("a")).unwrap(), Some((b"a".to_vec(), Object::Int(1))));
    assert_eq!((keys(&doc).as_str(), pairs_in(&doc, b"Pages")), ("a b c", vec![("b".into(), 2)]));
    let names = dict(&doc, 1).get(b"Names").and_then(Object::as_dict).cloned().unwrap();
    assert_eq!(names.reference(b"Pages"), Some(ObjRef::new(2, 0)), "the tree left alone with the root keeps it");
    assert_ne!(names.reference(TREE), Some(ObjRef::new(2, 0)));
    assert_eq!(note(&doc, names.reference(TREE).unwrap().num), "both");
}

/// A branch two trees share, with nodes and arrays under it that only the branch refers to:
/// those are shared with it. Nothing under the other tree changes, down to the last array.
#[test]
fn what_lies_under_a_shared_node_is_shared_with_it() {
    let mut doc = build(&[
        "<< /Type /Catalog /Names << /Templates 2 0 R /Dests 3 0 R >> >>",
        "<< /Kids [4 0 R] /Note (templates) >>",
        "<< /Kids [4 0 R] >>",
        "<< /Limits [(a) (z)] /Kids 5 0 R /Note (branch) >>",
        "[6 0 R 7 0 R]",
        "<< /Limits [(a) (b)] /Names 8 0 R /Note (leaf) >>",
        "<< /Limits [(y) (z)] /Names [(y) 3 (z) 4] >>",
        "[(a) 1 (b) 2]",
    ]);
    let before = objects(&doc, 8);
    assert!(remove(&mut doc, TREE, is("b")).unwrap().is_some());
    assert_eq!(objects(&doc, 8)[2..], before[2..]);
    assert_eq!(pairs_in(&doc, b"Dests"), [("a".into(), 1), ("b".into(), 2), ("y".into(), 3), ("z".into(), 4)]);
    assert_eq!((pairs(&doc), note(&doc, 2)), (vec![("a".into(), 1), ("y".into(), 3), ("z".into(), 4)], "templates".into()));
    insert_new(&mut doc, TREE, b"c".to_vec(), Object::Int(5)).unwrap();
    assert!(replace(&mut doc, TREE, is("z"), Object::Int(6)).unwrap());
    remove_all(&mut doc, TREE, |key, _| key == b"y").unwrap();
    assert_eq!(pairs(&doc), [("a".into(), 1), ("c".into(), 5), ("z".into(), 6)]);
    assert_eq!(objects(&doc, 8)[2..], before[2..]);
    let saved = save_and_reopen(&doc);
    assert_eq!(pairs(&saved), [("a".into(), 1), ("c".into(), 5), ("z".into(), 6)]);
    assert_eq!(pairs_in(&saved, b"Dests"), [("a".into(), 1), ("b".into(), 2), ("y".into(), 3), ("z".into(), 4)]);
}

/// A leaf two branches of one tree list, and a `/Kids` array two branches refer to: the pair
/// leaves the tree under both, both state the limits of what is left, and the emptied leaf
/// leaves both. It stayed under the second, with the pair, or with limits that were stale.
#[test]
fn a_kid_listed_twice_is_changed_under_both_parents() {
    let twice = [
        "<< /Type /Catalog /Names << /Templates 2 0 R >> >>",
        "<< /Kids [3 0 R 4 0 R] >>",
        "<< /Limits [(a) (b)] /Kids [5 0 R] >>",
        "<< /Limits [(a) (b)] /Kids [5 0 R] >>",
        "<< /Limits [(a) (b)] /Names [(a) 1 (b) 2] >>",
    ];
    let one_array = [
        "<< /Type /Catalog /Names << /Templates 2 0 R >> >>",
        "<< /Kids [3 0 R 4 0 R] >>",
        "<< /Limits [(a) (b)] /Kids 6 0 R >>",
        "<< /Limits [(a) (b)] /Kids 6 0 R >>",
        "<< /Limits [(a) (b)] /Names [(a) 1 (b) 2] >>",
        "[5 0 R]",
    ];
    for objs in [&twice[..], &one_array[..]] {
        let mut doc = build(objs);
        assert_eq!(remove_all(&mut doc, TREE, |key, _| key == b"b").unwrap().len(), 1, "offered once");
        assert_eq!([3, 4, 5].map(|n| limits_of(&doc, n)), [pair("a", "a"), pair("a", "a"), pair("a", "a")], "{objs:?}");
        assert_eq!((lookup(&doc, "a"), lookup(&doc, "b")), (Some(1), None));
        assert!(replace(&mut doc, TREE, is("a"), Object::Int(7)).unwrap());
        assert_eq!(lookup(&doc, "a"), Some(7));
        // No one place for a new key: refused, with nothing changed.
        let before = objects(&doc, objs.len() as u32);
        let error = insert_new(&mut doc, TREE, b"c".to_vec(), Object::Int(3)).unwrap_err();
        assert!(matches!(error, NameTreeError::Shape("a part that is in it twice")), "{error}");
        assert_eq!(objects(&doc, objs.len() as u32), before);
        // A key the tree has gets a value only when asked to, and then under both.
        assert!(matches!(insert_new(&mut doc, TREE, b"a".to_vec(), Object::Int(8)), Err(NameTreeError::Taken)));
        assert_eq!(objects(&doc, objs.len() as u32), before);
        assert!(replace(&mut doc, TREE, is("a"), Object::Int(8)).unwrap());
        assert_eq!(lookup(&doc, "a"), Some(8));
        assert!(remove(&mut doc, TREE, is("a")).unwrap().is_some());
        assert!(!dict(&doc, 1).contains(b"Names"), "nothing is left of the tree: {objs:?}");
    }
}

/// A root with pairs of its own next to kids, a leaf whose keys are out of order with one of
/// them twice, and a leaf that states no limits. A key the tree has anywhere is found where it
/// is (it was put a second time, into the leaf its limits led to), and gets a value only
/// through `replace`; every pair of a
/// key twice in the tree can be taken; a changed leaf states its limits.
#[test]
fn a_key_is_found_where_it_is_and_odd_leaves_are_put_right() {
    let mut doc = build(&[
        "<< /Type /Catalog /Names << /Templates 2 0 R >> >>",
        "<< /Names [(k) 1] /Kids [3 0 R 4 0 R] >>",
        "<< /Limits [(a) (z)] /Names [(b) 1 (a) 2 (b) 3] >>",
        "<< /Names [(x) 4 (y) 5] >>",
    ]);
    // Putting a pair of a key the tree has is refused, wherever the key is: the pair that is
    // there kept its place and silently got the new value.
    let before = objects(&doc, 4);
    for key in ["k", "b", "y"] {
        assert!(matches!(insert_new(&mut doc, TREE, key.as_bytes().to_vec(), Object::Int(9)), Err(NameTreeError::Taken)), "{key}");
    }
    assert_eq!(objects(&doc, 4), before, "nothing is written");
    assert!(!doc.is_modified());
    assert!(replace(&mut doc, TREE, is("k"), Object::Int(9)).unwrap());
    assert_eq!(dict(&doc, 2).get(b"Names"), Some(&Object::Array(vec![text("k"), Object::Int(9)])));
    assert_eq!(dict(&doc, 3).get(b"Names").and_then(Object::as_array).map(Vec::len), Some(6), "no second pair of the key");
    assert!(replace(&mut doc, TREE, is("b"), Object::Int(7)).unwrap());
    assert_eq!(dict(&doc, 3).get(b"Names").and_then(Object::as_array).map(|a| [a[1].clone(), a[5].clone()]), Some([Object::Int(7), Object::Int(3)]));
    assert_eq!(remove_all(&mut doc, TREE, |key, _| key == b"b").unwrap().len(), 2);
    assert_eq!(limits_of(&doc, 3), pair("a", "a"));
    assert!(remove(&mut doc, TREE, is("y")).unwrap().is_some());
    assert_eq!(limits_of(&doc, 4), pair("x", "x"), "limits the file left out");
}

/// Looking for a pair that is not there writes nothing, also in a tree that shares its nodes.
#[test]
fn a_walk_that_changes_no_pair_changes_no_object() {
    let mut doc = build(&[
        "<< /Type /Catalog /Names << /Templates 2 0 R /Pages 2 0 R >> >>",
        "<< /Kids [3 0 R 3 0 R] >>",
        "<< /Limits [(a) (b)] /Names 4 0 R >>",
        "[(a) 1 (b) 2]",
    ]);
    assert_eq!(remove(&mut doc, TREE, is("nothing")).unwrap(), None);
    assert!(!replace(&mut doc, TREE, is("nothing"), Object::Int(0)).unwrap());
    assert!(remove_all(&mut doc, TREE, |_, _| false).unwrap().is_empty());
    assert!(!doc.is_modified());
}

/// The trees of the dictionary the catalog has under `/Names`, as numbers of their roots.
fn catalog_names(doc: &Document) -> (Option<ObjRef>, Dict) {
    let held = dict(doc, 1).get(b"Names").cloned().unwrap();
    (held.as_ref(), doc.resolve(&held).as_dict().cloned().unwrap())
}

/// A name dictionary that is an object of its own and that another object refers to as well
/// (here a second dictionary of the catalog; a file may keep an older catalog that does).
/// Every change wrote that dictionary where it was: the other reference got the tree's new
/// root, a tree it never had, or lost its last one. The catalog gets a copy with the change;
/// the dictionary, and all that hangs under it, stay what they were.
#[test]
fn a_name_dictionary_another_object_refers_to_is_copied_for_the_catalog() {
    let shared = [
        "<< /Type /Catalog /Names 2 0 R /Private << /Keep 2 0 R >> >>",
        "<< /Templates 3 0 R /Dests 5 0 R /Note (names) >>",
        "<< /Kids [4 0 R] /Note (root) >>",
        "<< /Limits [(a) (b)] /Names [(a) 1 (b) 2] /Note (leaf) >>",
        "<< /Names [(elsewhere) 9] >>",
    ];
    type Change = fn(&mut Document);
    let edits: [(&str, Change); 5] = [
        ("a pair taken out", |doc| assert!(remove(doc, TREE, is("b")).unwrap().is_some())),
        ("a pair put in", |doc| insert_new(doc, TREE, b"c".to_vec(), Object::Int(3)).unwrap()),
        ("a pair given a value", |doc| assert!(replace(doc, TREE, is("a"), Object::Int(7)).unwrap())),
        ("a tree the dictionary has not", |doc| insert_new(doc, b"Pages", b"p".to_vec(), Object::Int(1)).unwrap()),
        ("the last pairs taken out", |doc| assert_eq!(remove_all(doc, TREE, |_, _| true).unwrap().len(), 2)),
    ];
    for (what, edit) in edits {
        let mut doc = build(&shared);
        let before = objects(&doc, 5);
        edit(&mut doc);
        assert_eq!(objects(&doc, 5)[1..], before[1..], "{what}: the dictionary and its trees are what they were for the other object");
        let (held, names) = catalog_names(&doc);
        assert!(held.is_some_and(|r| r.num > 5), "{what}: the catalog has a copy");
        assert_eq!(
            (note(&doc, held.unwrap().num), names.reference(b"Dests")),
            ("names".into(), Some(ObjRef::new(5, 0))),
            "{what}: with the keys it had"
        );
        assert_eq!(dict(&doc, 1).get(b"Private"), before[0].as_dict().unwrap().get(b"Private"), "{what}");
        // The copy is the catalog's alone: the next change is made in it, and in the nodes
        // that were copied with it.
        let (copy, trees) = (held, names);
        if !pairs_in(&doc, TREE).is_empty() {
            assert!(replace(&mut doc, TREE, |_| true, Object::Int(8)).unwrap(), "{what}");
            let (held, names) = catalog_names(&doc);
            assert_eq!(held, copy, "{what}: no second copy of the dictionary");
            if what != "a tree the dictionary has not" {
                assert_eq!(names.get(TREE), trees.get(TREE), "{what}: nor of the root");
            }
        }
        assert_eq!(objects(&doc, 5)[1..], before[1..], "{what}");
        let saved = save_and_reopen(&doc);
        assert_eq!(objects(&saved, 5)[1..], before[1..], "{what}: saved");
        assert_eq!(pairs_in(&saved, TREE), pairs_in(&doc, TREE), "{what}: saved");
    }
    // The dictionary's last tree leaves the catalog only: the other object keeps it.
    let mut doc = build(&["<< /Type /Catalog /Names 2 0 R /Private << /Keep 2 0 R >> >>", "<< /Templates << /Names [(a) 1] >> >>"]);
    let before = objects(&doc, 2);
    assert!(remove(&mut doc, TREE, is("a")).unwrap().is_some());
    assert!(!dict(&doc, 1).contains(b"Names"));
    assert_eq!(objects(&doc, 2)[1..], before[1..]);
    // A tree written into the shared dictionary itself is the same case.
    let mut doc = build(&["<< /Type /Catalog /Names 2 0 R /Private << /Keep 2 0 R >> >>", "<< /Templates << /Names [(a) 1 (b) 2] >> >>"]);
    let before = objects(&doc, 2);
    insert_new(&mut doc, TREE, b"c".to_vec(), Object::Int(3)).unwrap();
    assert!(replace(&mut doc, TREE, is("a"), Object::Int(7)).unwrap());
    assert_eq!(objects(&doc, 2)[1..], before[1..]);
    assert_eq!(pairs(&doc), [("a".into(), 7), ("b".into(), 2), ("c".into(), 3)]);
}

/// The levels above the nodes, each the catalog's alone: a name dictionary of its own is
/// changed where it is and stays the object the catalog refers to, with its other keys; a root
/// that another object refers to is copied, and the dictionary, which is the catalog's alone,
/// is told so where it is.
#[test]
fn a_name_dictionary_and_a_root_only_the_catalog_reaches_are_changed_where_they_are() {
    let mut doc = build(&["<< /Type /Catalog /Names 2 0 R >>", "<< /Templates 3 0 R /Note (names) >>", "<< /Names [(a) 1 (b) 2] /Note (root) >>"]);
    insert_new(&mut doc, TREE, b"c".to_vec(), Object::Int(3)).unwrap();
    insert_new(&mut doc, b"Pages", b"p".to_vec(), Object::Int(1)).unwrap();
    assert!(remove(&mut doc, TREE, is("a")).unwrap().is_some());
    let (held, names) = catalog_names(&doc);
    assert_eq!((held, names.reference(TREE)), (Some(ObjRef::new(2, 0)), Some(ObjRef::new(3, 0))));
    assert_eq!((note(&doc, 2), note(&doc, 3), keys(&doc)), ("names".into(), "root".into(), "b c".into()));
    assert_eq!(remove_all(&mut doc, TREE, |_, _| true).unwrap().len(), 2);
    assert_eq!(remove_all(&mut doc, b"Pages", |_, _| true).unwrap().len(), 1);
    assert_eq!(
        (dict(&doc, 2).get(b"Note"), dict(&doc, 1).reference(b"Names")),
        (Some(&text("names")), Some(ObjRef::new(2, 0))),
        "its own key keeps it"
    );

    let mut doc = build(&[
        "<< /Type /Catalog /Names 2 0 R /Private << /Keep 3 0 R >> >>",
        "<< /Templates 3 0 R /Note (names) >>",
        "<< /Names [(a) 1 (b) 2] /Note (root) >>",
    ]);
    let before = objects(&doc, 3);
    assert!(remove(&mut doc, TREE, is("a")).unwrap().is_some());
    let (held, names) = catalog_names(&doc);
    let root = names.reference(TREE).unwrap();
    assert_eq!((held, root.num > 3, note(&doc, root.num)), (Some(ObjRef::new(2, 0)), true, "root".into()));
    assert_eq!((objects(&doc, 3)[2].clone(), keys(&doc)), (before[2].clone(), "b".into()), "the root is what it was for the other object");
}

/// What an edit costs: one pass over the file's objects for a call that changes something,
/// however many pairs it takes out and however many leaves they are in, and none for a call
/// that changes nothing. A caller with many names (Optimize taking out the destinations
/// nothing refers to) makes one call.
#[test]
fn a_call_reads_the_file_once_however_many_pairs_it_changes() {
    let mut objs = vec!["<< /Type /Catalog /Names 2 0 R >>".to_string(), "<< /Templates 3 0 R >>".to_string()];
    objs.push(format!("<< /Kids [{}] >>", (0..50).map(|leaf| format!("{} 0 R", 4 + leaf)).collect::<Vec<_>>().join(" ")));
    for leaf in 0..50 {
        let pairs: String = (0..4).map(|i| format!("(k{:03}) {} ", leaf * 4 + i, leaf * 4 + i)).collect();
        objs.push(format!("<< /Limits [(k{:03}) (k{:03})] /Names [{pairs}] >>", leaf * 4, leaf * 4 + 3));
    }
    let mut doc = build(&objs.iter().map(String::as_str).collect::<Vec<_>>());
    let scans = || FILE_SCANS.with(|scans| scans.replace(0));
    scans();
    assert!(remove_all(&mut doc, TREE, |_, _| false).unwrap().is_empty());
    assert!(matches!(insert_new(&mut doc, TREE, b"k007".to_vec(), Object::Int(0)), Err(NameTreeError::Taken)));
    assert_eq!(scans(), 0, "nothing changed, nothing read");
    assert_eq!(remove_all(&mut doc, TREE, |_, value| value.as_int().is_some_and(|n| n % 2 == 1)).unwrap().len(), 100);
    assert_eq!(scans(), 1, "a hundred pairs out of fifty leaves");
    insert_new(&mut doc, TREE, b"k0".to_vec(), Object::Int(0)).unwrap();
    assert_eq!(scans(), 1);
    insert_new(&mut doc, b"Pages", b"p".to_vec(), Object::Int(0)).unwrap();
    assert_eq!(scans(), 1, "a new tree asks only who refers to the name dictionary");
    assert_eq!(pairs(&doc).len(), 101);
}
