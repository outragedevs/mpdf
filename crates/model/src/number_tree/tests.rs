use std::sync::Arc;

use super::*;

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

const BOUNDS: Bounds = Bounds { depth: 32, work: 1000, bytes: 1 << 20 };

/// A tree of three levels, every node with a key of its own that no number tree has:
/// root 2 ▸ branch 3 ▸ leaves 5 (0, 1) and 6 (3), and leaf 4 (5, 6) under the root.
fn deep() -> Document {
    build(&[
        "<< /Type /Catalog /PageLabels 2 0 R >>",
        "<< /Kids [3 0 R 4 0 R] /Note (root) >>",
        "<< /Limits [0 3] /Kids [5 0 R 6 0 R] /Note (branch) >>",
        "<< /Limits [5 6] /Nums [5 (e) 6 (f)] /Note (right) >>",
        "<< /Limits [0 1] /Nums [0 (a) 1 (b)] /Note (left) >>",
        "<< /Limits [3 3] /Nums [3 (c)] /Note (middle) >>",
    ])
}

fn dict(doc: &Document, n: u32) -> Dict {
    doc.get(ObjRef::new(n, 0)).as_dict().cloned().unwrap()
}

fn text(s: &str) -> Object {
    Object::String(pdfcraft_cos::PdfString::literal(s.as_bytes().to_vec()))
}

fn slot(doc: &Document) -> Object {
    dict(doc, 1).get(b"PageLabels").cloned().unwrap()
}

/// A node as text: its `/Limits`, the keys of its `/Nums` and its `/Note`.
fn shown(doc: &Document, node: &Dict) -> String {
    let limits = limits(doc, node).map_or("-".to_owned(), |(low, high)| format!("{low}..{high}"));
    let nums = node.get(b"Nums").map(|nums| doc.resolve(nums)).and_then(|nums| nums.as_array().cloned()).unwrap_or_default();
    let keys: Vec<String> = integer_pairs(&nums).map(|(key, _)| key.to_string()).collect();
    let note = node.get(b"Note").and_then(Object::as_string).map(|s| s.to_text()).unwrap_or_default();
    format!("{note} {limits} [{}]", keys.join(" "))
}

fn written(pairs: &[(i64, Object)]) -> Vec<(i64, Value)> {
    pairs.iter().map(|(key, value)| (*key, Value::Written(value.clone()))).collect()
}

fn rewritten(doc: &mut Document, pairs: &[(i64, Object)], now: &dyn Fn(i64) -> i64) -> Rewritten {
    let slot = slot(doc);
    rewrite(doc, &slot, written(pairs), now, BOUNDS).unwrap()
}

/// Every node keeps the part of the keys it had, the keys it has besides, and the object it
/// is; `/Limits` follow up the chain. The tree used to be written as one flat array in its
/// root, which dropped the nodes and what they held.
#[test]
fn the_pairs_go_into_the_nodes_the_tree_has() {
    let mut doc = deep();
    // Every key from 1 on moves up by two, and a pair is new at 2.
    let now = |key: i64| if key >= 1 { key + 2 } else { key };
    let pairs = [(0, text("a")), (2, text("new")), (3, text("b")), (5, text("c")), (7, text("e")), (8, text("f"))];
    let done = rewritten(&mut doc, &pairs, &now);
    assert!(done.root.is_none() && done.dropped.is_empty(), "{done:?}");
    assert_eq!(dict(&doc, 2).get(b"Kids"), deep().get(ObjRef::new(2, 0)).as_dict().unwrap().get(b"Kids"));
    assert_eq!(shown(&doc, &dict(&doc, 2)), "root - []");
    assert_eq!(shown(&doc, &dict(&doc, 3)), "branch 0..5 []");
    assert_eq!(shown(&doc, &dict(&doc, 5)), "left 0..3 [0 2 3]");
    assert_eq!(shown(&doc, &dict(&doc, 6)), "middle 5..5 [5]");
    assert_eq!(shown(&doc, &dict(&doc, 4)), "right 7..8 [7 8]");
    assert_eq!(dict(&doc, 5).get(b"Nums").and_then(Object::as_array).and_then(|nums| nums.get(3)), Some(&text("new")));
}

/// The pairs the tree holds already need no write, and the file is not read for it.
#[test]
fn a_tree_that_holds_the_pairs_is_not_written() {
    let mut doc = deep();
    let pairs = [(0, text("a")), (1, text("b")), (3, text("c")), (5, text("e")), (6, text("f"))];
    let done = rewritten(&mut doc, &pairs, &|key| key);
    assert!(done.root.is_none() && done.dropped.is_empty());
    for n in 1..=6 {
        assert_eq!(doc.get(ObjRef::new(n, 0)), deep().get(ObjRef::new(n, 0)), "object {n}");
    }
}

/// A node left with nothing leaves its parent, and the keys it had besides are reported; a
/// branch left with no kid goes too. The root stays, as an empty tree, with its own key.
#[test]
fn a_node_left_with_nothing_leaves_the_tree() {
    let mut doc = deep();
    let done = rewritten(&mut doc, &[(0, text("a")), (6, text("f"))], &|key| key);
    assert_eq!(done.dropped, [vec![b"Note".to_vec()]]);
    assert_eq!(dict(&doc, 3).get(b"Kids"), Some(&Object::Array(vec![Object::Ref(ObjRef::new(5, 0))])));
    assert_eq!(shown(&doc, &dict(&doc, 3)), "branch 0..0 []");
    assert_eq!(shown(&doc, &dict(&doc, 4)), "right 6..6 [6]");
    let done = rewritten(&mut doc, &[(6, text("f"))], &|key| key);
    assert_eq!(done.dropped.len(), 2, "the leaf and the branch above it");
    assert_eq!(dict(&doc, 2).get(b"Kids"), Some(&Object::Array(vec![Object::Ref(ObjRef::new(4, 0))])));
    let done = rewritten(&mut doc, &[], &|key| key);
    assert_eq!(done.dropped.len(), 1);
    let root = dict(&doc, 2);
    assert_eq!(shown(&doc, &root), "root - []");
    assert_eq!((root.get(b"Kids"), root.get(b"Nums")), (None, Some(&Object::Array(Vec::new()))));
}

/// A node, an array of pairs or of kids that something outside the tree refers to is left as
/// it is for that, and the tree gets a copy: written where it stood, the other holder would
/// read the tree's new pairs under limits that are no longer its own.
#[test]
fn what_others_refer_to_is_copied() {
    let mut doc = build(&[
        "<< /Type /Catalog /PageLabels 2 0 R /Other 4 0 R /Lists [6 0 R] >>",
        "<< /Kids 7 0 R /Note (root) >>",
        "<< /Limits [0 1] /Nums 6 0 R /Note (left) >>",
        "<< /Limits [5 6] /Nums [5 (e) 6 (f)] /Note (right) >>",
        "<< /Limits [8 8] /Nums 8 0 R /Note (last) >>",
        "[0 (a) 1 (b)]",
        "[3 0 R 4 0 R 5 0 R]",
        "[8 (g)]",
    ]);
    let before = doc.clone();
    let pairs = [(0, text("a")), (1, text("b")), (2, text("new")), (5, text("e")), (7, text("f")), (9, text("g"))];
    let done = rewritten(&mut doc, &pairs, &|key| if key >= 6 { key + 1 } else { key });
    assert!(done.root.is_none(), "the root is the tree's own: {done:?}");
    for n in [4, 6] {
        assert_eq!(doc.get(ObjRef::new(n, 0)), before.get(ObjRef::new(n, 0)), "object {n} is as its other holder reads it");
    }
    // The list of kids is the tree's own, written where it is, with the copy of the node
    // others refer to.
    assert_eq!(dict(&doc, 2).get(b"Kids"), Some(&Object::Ref(ObjRef::new(7, 0))));
    let kids = doc.get(ObjRef::new(7, 0)).as_array().cloned().expect("the list of kids");
    assert_eq!((kids.first(), kids.get(2)), (Some(&Object::Ref(ObjRef::new(3, 0))), Some(&Object::Ref(ObjRef::new(5, 0)))));
    let copy = kids.get(1).and_then(Object::as_ref).filter(|r| r.num > 8).expect("a copy of the shared node");
    assert_eq!(shown(&doc, doc.get(copy).as_dict().unwrap()), "right 5..7 [5 7]");
    // The left leaf has its pairs itself; the last one's array is its own and written where it is.
    assert_eq!(shown(&doc, &dict(&doc, 3)), "left 0..2 [0 1 2]");
    assert!(dict(&doc, 3).get(b"Nums").is_some_and(|nums| nums.as_array().is_some()));
    assert_eq!(dict(&doc, 5).get(b"Nums"), Some(&Object::Ref(ObjRef::new(8, 0))));
    assert_eq!(shown(&doc, &dict(&doc, 5)), "last 9..9 [9]");
}

/// One array of pairs under two nodes, and a node behind a reference to a reference: neither
/// is written where it is.
#[test]
fn an_array_two_nodes_share_and_a_node_behind_two_references_are_copied() {
    let mut doc = build(&[
        "<< /Type /Catalog /PageLabels 2 0 R >>",
        "<< /Kids [3 0 R 4 0 R 5 0 R] >>",
        "<< /Limits [0 1] /Nums 6 0 R /Note (one) >>",
        "<< /Limits [0 1] /Nums 6 0 R /Note (two) >>",
        "7 0 R",
        "[0 (a) 1 (b)]",
        "<< /Limits [4 4] /Nums [4 (d)] /Note (far) >>",
    ]);
    let before = doc.clone();
    let done = rewritten(&mut doc, &[(0, text("a")), (2, text("b")), (5, text("d"))], &|key| key + i64::from(key > 0));
    assert!(done.dropped.len() == 1, "the first of two nodes on one part of the keys gives way: {done:?}");
    for n in [5, 6, 7] {
        assert_eq!(doc.get(ObjRef::new(n, 0)), before.get(ObjRef::new(n, 0)), "object {n}");
    }
    let kids = dict(&doc, 2).get(b"Kids").and_then(Object::as_array).cloned().unwrap();
    assert_eq!(kids.len(), 2);
    assert_eq!(shown(&doc, &dict(&doc, 4)), "two 0..2 [0 2]");
    let far = kids.get(1).and_then(Object::as_ref).filter(|r| r.num > 7).expect("a copy of the node behind two references");
    assert_eq!(shown(&doc, doc.get(far).as_dict().unwrap()), "far 5..5 [5]");
}

/// What a node's `/Nums` holds under a key that is no integer, and an entry left over at its
/// end, stay in that node; a tree written in its holder comes back to be put there.
#[test]
fn pairs_that_are_no_numbers_stay_and_a_direct_root_is_returned() {
    let mut doc = build(&["<< /Type /Catalog /PageLabels << /Nums [3 (c) (odd) 7 0 (a) /Left] /Note (root) >> >>"]);
    let done = rewritten(&mut doc, &[(0, text("a")), (4, text("c"))], &|key| key);
    let root = done.root.as_ref().and_then(Object::as_dict).expect("the root to put into the catalog");
    let expected = vec![Object::Int(0), text("a"), Object::Int(4), text("c"), text("odd"), Object::Int(7), Object::name("Left")];
    assert_eq!(root.get(b"Nums"), Some(&Object::Array(expected)));
    assert!(root.contains(b"Note"));
    // A tree with no pair under an integer key takes them in its root.
    let mut doc = build(&["<< /Type /Catalog /PageLabels 2 0 R >>", "<< /Note (root) /Kids [3 0 R] >>", "<< /Note (kid) >>"]);
    let done = rewritten(&mut doc, &[(0, text("a"))], &|key| key);
    assert!(done.root.is_none());
    assert_eq!(shown(&doc, &dict(&doc, 2)), "root - [0]");
    assert_eq!(shown(&doc, &dict(&doc, 3)), "kid - []");
}

/// Nodes whose keys are out of order: every pair is in the tree once, in order, and a node
/// whose part lies before that of a node before it holds none.
#[test]
fn a_tree_out_of_order_is_put_in_order() {
    let mut doc = build(&[
        "<< /Type /Catalog /PageLabels 2 0 R >>",
        "<< /Kids [3 0 R 4 0 R 5 0 R] >>",
        "<< /Limits [4 5] /Nums [5 (f) 4 (e)] /Note (one) >>",
        "<< /Limits [0 1] /Nums [1 (b) 0 (a)] /Note (two) >>",
        "<< /Limits [8 9] /Nums [9 (j) 8 (i)] /Note (three) >>",
    ]);
    let pairs = [(0, text("a")), (1, text("b")), (4, text("e")), (5, text("f")), (8, text("i")), (9, text("j"))];
    let done = rewritten(&mut doc, &pairs, &|key| key);
    assert_eq!(done.dropped, [vec![b"Note".to_vec()]]);
    assert_eq!(shown(&doc, &dict(&doc, 3)), "one 0..5 [0 1 4 5]");
    assert_eq!(shown(&doc, &dict(&doc, 5)), "three 8..9 [8 9]");
}

/// Hostile shapes are refused before anything is written: a tree deeper or larger than the
/// caller reads, a node listed twice, a branch that leads back to itself, and a root that
/// can't take a pair.
#[test]
fn hostile_trees_are_refused_and_left_alone() {
    let refused = |objs: &[&str], bounds: Bounds| {
        let mut doc = build(objs);
        let before = doc.clone();
        let slot = slot(&doc);
        let outcome = rewrite(&mut doc, &slot, written(&[(0, text("a"))]), &|key| key, bounds);
        for n in 1..=objs.len() {
            let r = ObjRef::new(u32::try_from(n).unwrap(), 0);
            assert_eq!(doc.get(r), before.get(r), "object {n}");
        }
        match outcome {
            Err(NumberTreeError::Shape(what)) => what,
            other => panic!("{other:?}"),
        }
    };
    let catalog = "<< /Type /Catalog /PageLabels 2 0 R >>";
    let chain = [catalog, "<< /Kids [3 0 R] >>", "<< /Kids [4 0 R] >>", "<< /Nums [5 (x)] >>"];
    assert_eq!(refused(&chain, Bounds { depth: 1, ..BOUNDS }), "the tree is too deep");
    assert_eq!(refused(&chain, Bounds { depth: 9, work: 2, ..BOUNDS }), "the tree has too many nodes");
    assert_eq!(refused(&[catalog, "<< /Kids [3 0 R 3 0 R] >>", "<< /Nums [5 (x)] >>"], BOUNDS), "the tree lists a node twice");
    assert_eq!(refused(&[catalog, "<< /Kids [3 0 R] >>", "<< /Kids [2 0 R] >>"], BOUNDS), "the tree lists a node twice");
    assert_eq!(refused(&[catalog, "<< /Nums 7 >>"], BOUNDS), "the tree has no node that can hold a pair");
    // Dictionaries written one inside the other have no reference to be seen twice: the depth ends them.
    let nested = format!("{}<< /Nums [1 (x)] >>{}", "<< /Kids [".repeat(40), "] >>".repeat(40));
    assert_eq!(refused(&[catalog, &nested], BOUNDS), "the tree is too deep");
}

/// What is under a list of kids that others refer to is theirs as well: the tree gets a copy
/// of the list and of every node in it, and they read what they read.
#[test]
fn nodes_under_a_shared_list_are_copied_with_it() {
    let mut doc = build(&[
        "<< /Type /Catalog /PageLabels 2 0 R /Lists [3 0 R] >>",
        "<< /Kids 3 0 R /Note (root) >>",
        "[4 0 R 5 0 R]",
        "<< /Limits [0 1] /Nums [0 (a) 1 (b)] /Note (left) >>",
        "<< /Limits [5 6] /Nums [5 (e) 6 (f)] /Note (right) >>",
    ]);
    let before = doc.clone();
    let done = rewritten(&mut doc, &[(0, text("a")), (2, text("b")), (6, text("e")), (7, text("f"))], &|key| key + i64::from(key > 0));
    assert!(done.root.is_none() && done.dropped.is_empty(), "{done:?}");
    for n in [3, 4, 5] {
        assert_eq!(doc.get(ObjRef::new(n, 0)), before.get(ObjRef::new(n, 0)), "object {n}");
    }
    let kids = dict(&doc, 2).get(b"Kids").and_then(Object::as_array).cloned().expect("the kids written in the root");
    let shown: Vec<String> = kids.iter().map(|kid| shown(&doc, doc.resolve(kid).as_dict().unwrap())).collect();
    assert_eq!(shown, ["left 0..2 [0 2]", "right 6..7 [6 7]"]);
}

/// What reading the tree in `slot` costs, counted as [`rewrite`] has to count it: this is the
/// walk of a reader (a node, its pairs, its kids), written apart from the plan in `rewrite`.
fn read_cost(doc: &Document, slot: &Object) -> usize {
    fn go(doc: &Document, slot: &Object, work: &mut Work) {
        let node = doc.resolve(slot);
        let Some(node) = node.as_dict() else { return };
        work.node().unwrap();
        if let Some(nums) = node.get(b"Nums").map(|nums| doc.resolve(nums)).and_then(|nums| nums.as_array().cloned()) {
            work.pairs(nums.len()).unwrap();
        }
        if let Some(kids) = node.get(b"Kids").map(|kids| doc.resolve(kids)).and_then(|kids| kids.as_array().cloned()) {
            work.kids(kids.len()).unwrap();
            for kid in &kids {
                go(doc, kid, work);
            }
        }
    }
    let mut work = Work::new(usize::MAX);
    go(doc, slot, &mut work);
    usize::MAX - work.left()
}

/// The tree is counted as it will stand, with the nodes it keeps, before anything is written:
/// one short of what it costs a reader it is refused and nothing is changed or added, and
/// with just that much it is written. The count used to be of the survey's nodes alone, so a
/// tree could be written that the caller's reader then refused.
#[test]
fn the_tree_to_be_written_is_counted_as_a_reader_counts_it() {
    type Fixture<'a> = (&'a dyn Fn() -> Document, Vec<(i64, Object)>);
    let fixtures: [Fixture; 4] = [
        // More pairs in every leaf.
        (&deep, (0..9).map(|key| (key, text("x"))).collect()),
        // A leaf and a branch leave the tree: a reader does not come by them any more.
        (&deep, vec![(6, text("f"))]),
        // Nothing is left: the root stays, with an empty list.
        (&deep, Vec::new()),
        // Kids that are no nodes, an entry left over and a pair under no number are all read.
        (
            &|| {
                build(&[
                    "<< /Type /Catalog /PageLabels 2 0 R >>",
                    "<< /Kids [null 3 0 R 7 4 0 R] /Nums [(odd) 1 /Left] >>",
                    "<< /Limits [0 1] /Nums [0 (a) 1 (b) /Over] >>",
                    "<< /Limits [5 5] /Nums 5 0 R >>",
                    "[5 (e) (k) (v)]",
                ])
            },
            vec![(0, text("a")), (1, text("b")), (2, text("c")), (5, text("e")), (9, text("n"))],
        ),
    ];
    for (at, (fixture, pairs)) in fixtures.iter().enumerate() {
        let mut doc = fixture();
        let slot = slot(&doc);
        rewrite(&mut doc, &slot, written(pairs), &|key| key, BOUNDS).unwrap();
        let cost = read_cost(&doc, &slot);
        assert!(cost > 0, "fixture {at}");
        // One short: refused, and the document is as it was, with no object more.
        let mut short = fixture();
        let before = short.clone();
        let mut new = written(pairs);
        if let Some((_, value)) = new.last_mut() {
            *value = Value::New(Dict::new());
        }
        let refused = rewrite(&mut short, &slot, new, &|key| key, Bounds { work: cost - 1, ..BOUNDS });
        // (A tree that has more nodes than that to begin with is one its reader refuses.)
        let too_large = matches!(refused, Err(NumberTreeError::TooLarge(TooLarge::Work) | NumberTreeError::Shape("the tree has too many nodes")));
        assert!(too_large, "fixture {at}: {refused:?}");
        assert!(at != 0 && at != 3 || matches!(refused, Err(NumberTreeError::TooLarge(TooLarge::Work))), "fixture {at}: {refused:?}");
        assert_eq!(short.object_numbers(), before.object_numbers(), "fixture {at}: no object is added for a refused tree");
        for n in short.object_numbers() {
            assert_eq!(short.get(ObjRef::new(n, 0)), before.get(ObjRef::new(n, 0)), "fixture {at}: object {n}");
        }
        // Just enough: written, and it is the same tree.
        let mut exact = fixture();
        let work = cost.max(read_cost(&exact, &slot));
        rewrite(&mut exact, &slot, written(pairs), &|key| key, Bounds { work, ..BOUNDS }).unwrap();
        for n in doc.object_numbers() {
            assert_eq!(exact.get(ObjRef::new(n, 0)), doc.get(ObjRef::new(n, 0)), "fixture {at}: object {n}");
        }
    }
}

/// A tree that stays as it is is not refused for what it costs: its reader took it as the
/// file has it.
#[test]
fn a_tree_that_needs_no_change_is_never_too_large() {
    let mut doc = deep();
    let slot = slot(&doc);
    let pairs = [(0, text("a")), (1, text("b")), (3, text("c")), (5, text("e")), (6, text("f"))];
    let done = rewrite(&mut doc, &slot, written(&pairs), &|key| key, Bounds { depth: 32, work: 6, bytes: 0 }).unwrap();
    assert!(done.root.is_none() && done.dropped.is_empty());
}

/// A dictionary given as [`Value::New`] becomes an object of its own, which the pair refers
/// to, only when the tree is written.
#[test]
fn a_new_dictionary_is_added_when_the_tree_is_written() {
    let mut doc = deep();
    let slot = slot(&doc);
    let mut new = Dict::new();
    new.set(b"S".to_vec(), Object::name("D"));
    let mut pairs = written(&[(0, text("a")), (1, text("b")), (3, text("c")), (5, text("e")), (6, text("f"))]);
    pairs.push((2, Value::New(new.clone())));
    rewrite(&mut doc, &slot, pairs, &|key| key, BOUNDS).unwrap();
    let nums = dict(&doc, 5).get(b"Nums").and_then(Object::as_array).cloned().unwrap();
    let added = nums.get(5).and_then(Object::as_ref).filter(|r| r.num > 6).expect("a reference to the new object");
    assert_eq!(doc.get(added).as_dict(), Some(&new));
}

/// One array of pairs given to many nodes, with a large entry under a key that is no number:
/// every node that is written keeps that entry, so writing them would copy it once for each.
/// That is counted before anything is copied, and refused past the bound; within it the tree
/// is written. Nothing bounded these copies: the count of the tree's entries does not.
#[test]
fn what_many_nodes_would_copy_is_counted_before_it_is_copied() {
    let shared = |nodes: usize, large: usize| {
        let mut objs = vec!["<< /Type /Catalog /PageLabels 2 0 R >>".to_owned()];
        let kids = (0..nodes).map(|node| format!("{} 0 R", node + 4)).collect::<Vec<_>>().join(" ");
        objs.push(format!("<< /Kids [{kids}] >>"));
        objs.push(format!("[0 (a) 1 (b) (odd) ({})]", "x".repeat(large)));
        objs.extend((0..nodes).map(|_| "<< /Limits [0 1] /Nums 3 0 R >>".to_owned()));
        build(&objs.iter().map(String::as_str).collect::<Vec<_>>())
    };
    let pairs = [(0, text("a")), (2, text("b"))];
    let now = |key: i64| key + i64::from(key > 0);
    // 50 nodes that each keep a megabyte: 50 MiB to copy, against 8 MiB allowed.
    let mut doc = shared(50, 1 << 20);
    let before = doc.clone();
    let slot = slot(&doc);
    let refused = rewrite(&mut doc, &slot, written(&pairs), &now, Bounds { bytes: 8 << 20, ..BOUNDS });
    assert!(matches!(refused, Err(NumberTreeError::TooLarge(TooLarge::Bytes))), "{refused:?}");
    assert_eq!(doc.object_numbers(), before.object_numbers());
    for n in doc.object_numbers() {
        assert_eq!(doc.get(ObjRef::new(n, 0)), before.get(ObjRef::new(n, 0)), "object {n}");
    }
    // Three such nodes are within it.
    let mut doc = shared(3, 1 << 20);
    rewrite(&mut doc, &slot, written(&pairs), &now, Bounds { bytes: 8 << 20, ..BOUNDS }).unwrap();
    let kids = dict(&doc, 2).get(b"Kids").and_then(Object::as_array).cloned().unwrap();
    assert!(!kids.is_empty());
    let last = kids.last().map(|kid| doc.resolve(kid)).unwrap();
    let nums = last.as_dict().and_then(|node| node.get(b"Nums")).and_then(Object::as_array).cloned().expect("the node has its pairs itself");
    assert_eq!(nums.get(4), Some(&text("odd")));
}

/// The count of what an object costs to copy ends where the bound does, and counts an array
/// before it looks at its entries.
#[test]
fn bytes_are_counted_before_the_walk_goes_on() {
    let wide = Object::Array(vec![Object::Null; 1000]);
    let mut bytes = Bytes::new(999 * Bytes::OBJECT);
    assert_eq!(bytes.object(&wide), Err(TooLarge::Bytes));
    let mut bytes = Bytes::new(1001 * Bytes::OBJECT);
    assert_eq!(bytes.object(&wide), Ok(()));
    assert_eq!(bytes.left(), 0);
    let mut inner = Dict::new();
    inner.set(b"Key".to_vec(), text("four"));
    let mut bytes = Bytes::new(1000);
    bytes.dict(&inner).unwrap();
    assert_eq!(1000 - bytes.left(), 2 * Bytes::OBJECT + 3 + 4);
    // A reference is one object: what it leads to is not copied with it.
    let mut bytes = Bytes::new(Bytes::OBJECT);
    assert_eq!(bytes.object(&Object::Ref(ObjRef::new(7, 0))), Ok(()));
}
