//! Writing the pairs of a number tree (`/PageLabels`, ISO 32000-2 §7.9.7) into the nodes the
//! tree has.
//!
//! [`rewrite`] takes the pairs the tree is to hold and puts each into the node whose keys it
//! lies among, so every node stays the object it was, with every key this code does not know,
//! and `/Limits` is corrected up the chain. Nothing is written again as one flat list: that
//! would drop the nodes and what they hold besides their pairs.
//!
//! As in [`crate::name_tree`], an object is changed where it is only when nothing but this
//! tree refers to it ([`Owners`]); a node or an array something else refers to as well is left
//! as it is for them, and the tree gets a copy with the change.
//!
//! The walks are bounded by the depth and the number of nodes the caller names, and never
//! enter a node twice: a tree that is deeper, larger or lists a node twice is refused before
//! anything is written.

use std::collections::HashSet;
use std::ops::Range;

use pdfcraft_cos::{CosError, Dict, Document, ObjRef, Object};

use crate::name_tree::Owners;

/// Why a tree could not be written.
#[derive(Debug)]
pub enum NumberTreeError {
    /// The document refused the change.
    Cos(CosError),
    /// The tree is not one whose nodes can be told apart and gone through once: what is wrong
    /// with it. Nothing was changed.
    Shape(&'static str),
}

impl std::fmt::Display for NumberTreeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cos(e) => e.fmt(f),
            Self::Shape(what) => f.write_str(what),
        }
    }
}

impl std::error::Error for NumberTreeError {}

impl From<CosError> for NumberTreeError {
    fn from(e: CosError) -> Self {
        Self::Cos(e)
    }
}

/// How far a tree is followed: the root is at depth 0 and a node at `depth` is still gone
/// through; at most `nodes` nodes are.
///
/// Guard: a caller passes what its reader reads to. A tree the reader takes and this refuses
/// would be left stale; one this takes and the reader refuses would be written unseen.
#[derive(Clone, Copy, Debug)]
pub struct Bounds {
    pub depth: usize,
    pub nodes: usize,
}

/// What [`rewrite`] did.
#[derive(Debug, Default)]
pub struct Rewritten {
    /// What is to stand for the root where the tree is held, when that is no longer what
    /// stands there: a root written into its holder itself, or the copy of one that others
    /// refer to. The caller puts it there.
    pub root: Option<Object>,
    /// For each node that was left with nothing and so left the tree, the keys it had besides
    /// `/Nums`, `/Kids` and `/Limits`: they went with it, which is for the caller to record.
    pub dropped: Vec<Vec<Vec<u8>>>,
}

/// A node's own pairs, as the survey found them.
struct Slot {
    /// The integer keys of its `/Nums` with their values, in the array's order.
    held: Vec<(i64, Object)>,
    /// Where its part of the keys starts now: the least integer key it holds, as `now` gives
    /// it. `None` for a node that holds no integer key.
    first: Option<i64>,
    /// Whether pairs can be put into it: its `/Nums` is an array, or it has none.
    writable: bool,
}

/// Make the number tree in `slot` (what its holder has for it: a reference, or the root node
/// itself) hold `pairs`, each key once, and nothing else under an integer key.
///
/// Each node keeps the part of the keys it had: a node's part starts at the least integer key
/// it holds and ends where the next node's starts, in the order a reader goes through the
/// tree (a node's own pairs, then its kids). `now` says where a key the tree holds lies among
/// the new ones (for a caller that moved every key, the moved key; else the key itself); it
/// must never decrease as its key grows. A pair below every part goes into the first, and a
/// node whose keys start below those of a node before it (a tree out of order) gets none.
///
/// What a node holds besides is kept: its other keys, the pairs of its `/Nums` whose key is no
/// integer (after the others) and an entry left over at the array's end. A node other than the
/// root that is left with no pair and no kid leaves its parent's `/Kids` ([`Rewritten::dropped`]):
/// a node has to state the `/Limits` of what it holds, and one that holds nothing has none.
/// The root stays, with an empty `/Nums` when nothing is left. `/Limits` of every node that
/// changed, or has one under it that did, are those of what it holds now; the root's only
/// where the file wrote some.
///
/// A tree that needs no change is not written, and the file is not read for who refers to
/// what. Refused, with nothing changed, when the tree is deeper or larger than `bounds`, lists
/// a node twice, or has no node that can take a pair.
pub fn rewrite(
    doc: &mut Document,
    slot: &Object,
    pairs: &[(i64, Object)],
    now: &dyn Fn(i64) -> i64,
    bounds: Bounds,
) -> Result<Rewritten, NumberTreeError> {
    let mut slots = Vec::new();
    survey(doc, slot, 0, bounds, &mut HashSet::new(), &mut slots)?;
    let mut pairs = pairs.to_vec();
    pairs.sort_by_key(|(key, _)| *key);
    // Which of the pairs each node takes.
    let mut parts: Vec<(usize, usize)> = Vec::new();
    let mut floor: Option<i64> = None;
    for (index, node) in slots.iter().enumerate() {
        let Some(first) = node.first.map(now).filter(|first| floor.is_none_or(|floor| *first >= floor)) else { continue };
        floor = Some(first);
        let from = if parts.is_empty() { 0 } else { pairs.partition_point(|(key, _)| *key < first) };
        parts.push((index, from));
    }
    if parts.is_empty() && !pairs.is_empty() {
        // No node holds an integer key: the pairs go into the root, when it can take them.
        if !slots.first().is_some_and(|root| root.writable) {
            return Err(NumberTreeError::Shape("the tree has no node that can hold a pair"));
        }
        parts.push((0, 0));
    }
    let mut takes: Vec<Range<usize>> = vec![0..0; slots.len()];
    for (at, (index, from)) in parts.iter().enumerate() {
        let to = parts.get(at.saturating_add(1)).map_or(pairs.len(), |(_, next)| *next);
        if let Some(take) = takes.get_mut(*index) {
            *take = *from..to.max(*from);
        }
    }
    let same = slots.iter().zip(&takes).all(|(node, take)| pairs.get(take.clone()).is_some_and(|new| new == node.held.as_slice()));
    if same {
        return Ok(Rewritten::default());
    }
    let owners = Owners::of_tree(doc, slot, bounds.depth, b"Nums", None);
    let mut write = Write { owners, pairs, takes, next: 0, dropped: Vec::new() };
    let walked = write.node(doc, slot, 0, true)?;
    let root = match walked.stands {
        Stands::Now(root) => Some(root),
        Stands::Kept | Stands::Gone => None,
    };
    Ok(Rewritten { root, dropped: write.dropped })
}

/// The integer keys of a `/Nums` array with their values, in the array's order.
fn integer_pairs(nums: &[Object]) -> Vec<(i64, Object)> {
    nums.as_chunks::<2>().0.iter().filter_map(|[key, value]| Some((key.as_int()?, value.clone()))).collect()
}

/// Go through the tree as a reader does (a node's own pairs, then its kids), noting a [`Slot`]
/// for every node that is a dictionary. [`Write::node`] goes the same way, so the slots are in
/// the order it comes by the nodes.
fn survey(
    doc: &Document,
    slot: &Object,
    depth: usize,
    bounds: Bounds,
    seen: &mut HashSet<ObjRef>,
    slots: &mut Vec<Slot>,
) -> Result<(), NumberTreeError> {
    if depth > bounds.depth {
        return Err(NumberTreeError::Shape("the tree is too deep"));
    }
    if slot.as_ref().is_some_and(|r| !seen.insert(r)) {
        return Err(NumberTreeError::Shape("the tree lists a node twice"));
    }
    let resolved = doc.resolve(slot);
    let Some(node) = resolved.as_dict() else { return Ok(()) };
    if slots.len() >= bounds.nodes {
        return Err(NumberTreeError::Shape("the tree has too many nodes"));
    }
    let nums = node.get(b"Nums").map(|nums| doc.resolve(nums));
    let (held, writable) = match nums.as_deref() {
        None | Some(Object::Null) => (Vec::new(), true),
        Some(Object::Array(nums)) => (integer_pairs(nums), true),
        Some(_) => (Vec::new(), false),
    };
    let first = held.iter().map(|(key, _)| *key).min();
    slots.push(Slot { held, first, writable });
    let kids = node.get(b"Kids").map(|kids| doc.resolve(kids));
    if let Some(Object::Array(kids)) = kids.as_deref() {
        for kid in kids {
            survey(doc, kid, depth.saturating_add(1), bounds, seen, slots)?;
        }
    }
    Ok(())
}

/// What became of a node.
enum Stands {
    /// It is the object it was (changed where it stands, if it had to be).
    Kept,
    /// This stands for it in its parent now: the node itself where it is written into its
    /// parent, a reference to its copy where others refer to the object it was.
    Now(Object),
    /// It holds nothing any more and leaves its parent.
    Gone,
}

/// A node after [`Write::node`] went through it.
struct Walked {
    stands: Stands,
    /// Whether it, or a node under it, is no longer what it was.
    changed: bool,
    held: Held,
}

/// The integer keys under a node: the least and the greatest, and whether those are of all
/// the node holds. They are not where a part could not be read.
#[derive(Clone, Copy)]
struct Held {
    span: Option<(i64, i64)>,
    whole: bool,
}

impl Held {
    fn add(&mut self, low: i64, high: i64) {
        self.span = Some(match self.span {
            Some((l, h)) => (l.min(low), h.max(high)),
            None => (low, high),
        });
    }

    fn join(&mut self, other: Held) {
        if let Some((low, high)) = other.span {
            self.add(low, high);
        }
        self.whole &= other.whole;
    }
}

/// One pass that writes the pairs into the nodes.
struct Write {
    owners: Owners,
    pairs: Vec<(i64, Object)>,
    /// Which of `pairs` each node takes, in the order of the survey.
    takes: Vec<Range<usize>>,
    /// The node the pass comes by next.
    next: usize,
    dropped: Vec<Vec<Vec<u8>>>,
}

impl Write {
    /// Whether the object `r` may be changed where it is: only the tree refers to it, and
    /// only once.
    ///
    /// Guard: an array two nodes share would be written for the first and then for the second,
    /// which leaves the first with the second's pairs; and Owners counts a reference, not
    /// what a reference to a reference leads to. `above` is whether everything on the way down
    /// to the object may be changed where it is; under a node that got a copy, the object is
    /// still what the other holder of that node reads.
    fn own(&self, r: ObjRef, above: bool) -> bool {
        above && self.owners.owns(r) && self.owners.times(r) == 1
    }

    /// Write the node in `slot`, at `depth`, and every node under it. `above`: whether what
    /// holds it may be changed where it is.
    fn node(&mut self, doc: &mut Document, slot: &Object, depth: usize, above: bool) -> Result<Walked, NumberTreeError> {
        let resolved = doc.resolve(slot);
        let Some(was) = resolved.as_dict() else {
            let whole = matches!(resolved.as_ref(), Object::Null);
            return Ok(Walked { stands: Stands::Kept, changed: false, held: Held { span: None, whole } });
        };
        let take = self.takes.get(self.next).cloned().unwrap_or(0..0);
        self.next = self.next.saturating_add(1);
        // A node behind a reference to a reference is not written where it is: see `own`.
        let here = match slot {
            Object::Ref(r) => self.own(*r, above) && doc.get(*r).as_dict().is_some(),
            _ => above,
        };
        let mut node = was.clone();
        let mut held = Held { span: None, whole: true };
        let mut touched = false;
        let nums = was.get(b"Nums").map(|nums| doc.resolve(nums));
        match nums.as_deref() {
            Some(Object::Array(old)) => {
                let new = self.nums(&take, old);
                for (key, _) in integer_pairs(&new) {
                    held.add(key, key);
                }
                if new != *old {
                    touched = true;
                    self.put(doc, &mut node, b"Nums", new, here);
                }
            }
            None | Some(Object::Null) => {
                let new = self.nums(&take, &[]);
                if !new.is_empty() {
                    for (key, _) in integer_pairs(&new) {
                        held.add(key, key);
                    }
                    touched = true;
                    node.set(b"Nums".to_vec(), Object::Array(new));
                }
            }
            Some(_) => held.whole = false,
        }
        let kids = was.get(b"Kids").map(|kids| doc.resolve(kids));
        match kids.as_deref() {
            Some(Object::Array(kids)) => {
                // What holds the kids: the node, or the array when that is an object of its own.
                let under = match was.get(b"Kids") {
                    Some(Object::Ref(r)) => self.own(*r, here) && doc.get(*r).as_array().is_some(),
                    _ => here,
                };
                let mut kept = Vec::with_capacity(kids.len());
                let mut changed = false;
                for kid in kids {
                    let walked = self.node(doc, kid, depth.saturating_add(1), under)?;
                    held.join(walked.held);
                    match walked.stands {
                        Stands::Kept => {
                            touched |= walked.changed;
                            kept.push(kid.clone());
                        }
                        Stands::Now(new) => {
                            changed = true;
                            kept.push(new);
                        }
                        Stands::Gone => changed = true,
                    }
                }
                if changed {
                    touched = true;
                    self.put(doc, &mut node, b"Kids", kept, here);
                }
            }
            None | Some(Object::Null) => {}
            Some(_) => held.whole = false,
        }
        if !touched {
            return Ok(Walked { stands: Stands::Kept, changed: false, held });
        }
        if holds_nothing(doc, &node) {
            if depth > 0 {
                let own: Vec<Vec<u8>> = node.iter().map(|(key, _)| key.to_vec()).filter(|key| !is_tree_key(key)).collect();
                self.dropped.push(own);
                return Ok(Walked { stands: Stands::Gone, changed: true, held: Held { span: None, whole: true } });
            }
            // The root stays, as a tree that holds nothing.
            node.remove(b"Kids");
            node.remove(b"Limits");
            if !matches!(node.get(b"Nums").map(|nums| doc.resolve(nums)).as_deref(), Some(Object::Array(_))) {
                node.set(b"Nums".to_vec(), Object::Array(Vec::new()));
            }
        } else if depth > 0 || node.contains(b"Limits") {
            // The root has no limits (§7.9.7): its own are corrected only where a file wrote them.
            correct_limits(doc, &mut node, held);
        }
        let stands = match slot {
            Object::Ref(_) if node == *was => Stands::Kept,
            Object::Ref(r) if here => {
                doc.update_dict(*r, |d| *d = node)?;
                Stands::Kept
            }
            Object::Ref(_) => Stands::Now(Object::Ref(doc.add(node))),
            _ => Stands::Now(Object::Dict(node)),
        };
        Ok(Walked { stands, changed: true, held })
    }

    /// The `/Nums` a node has once it holds the pairs `take` names: those, then what `old`
    /// holds under keys that are no integers, then an entry `old` has left over at its end.
    fn nums(&self, take: &Range<usize>, old: &[Object]) -> Vec<Object> {
        let new = self.pairs.get(take.clone()).unwrap_or_default();
        let mut nums = Vec::with_capacity(new.len().saturating_mul(2));
        for (key, value) in new {
            nums.push(Object::Int(*key));
            nums.push(value.clone());
        }
        let (pairs, left_over) = old.as_chunks::<2>();
        for pair in pairs.iter().filter(|[key, _]| key.as_int().is_none()) {
            nums.extend_from_slice(pair);
        }
        nums.extend_from_slice(left_over);
        nums
    }

    /// Give `node` the array `items` under `key`: in the object the node refers to for it,
    /// when it does and that may be changed where it is, so the node keeps its reference; else
    /// in the node itself, the object staying what it was for whoever else refers to it.
    fn put(&self, doc: &mut Document, node: &mut Dict, key: &[u8], items: Vec<Object>, here: bool) {
        if let Some(Object::Ref(r)) = node.get(key)
            && self.own(*r, here)
            && doc.get(*r).as_array().is_some()
        {
            doc.set(*r, Object::Array(items));
        } else {
            node.set(key.to_vec(), Object::Array(items));
        }
    }
}

fn is_tree_key(key: &[u8]) -> bool {
    [&b"Nums"[..], b"Kids", b"Limits"].contains(&key)
}

/// Whether `node` holds no pair and no kid. What is under `/Nums` or `/Kids` and can't be read
/// counts as something.
fn holds_nothing(doc: &Document, node: &Dict) -> bool {
    [&b"Nums"[..], b"Kids"].iter().all(|key| match node.get(key).map(|value| doc.resolve(value)).as_deref() {
        None | Some(Object::Null) => true,
        Some(Object::Array(items)) => items.is_empty(),
        Some(_) => false,
    })
}

/// The `/Limits` a node states, when they are two integers.
fn limits(doc: &Document, node: &Dict) -> Option<(i64, i64)> {
    let stated = doc.resolve(node.get(b"Limits")?);
    match stated.as_array()?.as_slice() {
        [low, high] => Some((doc.resolve(low).as_int()?, doc.resolve(high).as_int()?)),
        _ => None,
    }
}

/// Give `node` the `/Limits` of what it now holds. Over a part that could not be read they are
/// never made narrower than the file states them: a key in that part stays inside them.
fn correct_limits(doc: &Document, node: &mut Dict, held: Held) {
    let stated = limits(doc, node);
    let new = match (held.span, held.whole) {
        (Some(span), true) => Some(span),
        (Some((low, high)), false) => stated.map(|(l, h)| (l.min(low), h.max(high))),
        (None, true) => {
            node.remove(b"Limits");
            None
        }
        (None, false) => None,
    };
    if let Some((low, high)) = new.filter(|new| Some(*new) != stated) {
        node.set(b"Limits".to_vec(), Object::Array(vec![Object::Int(low), Object::Int(high)]));
    }
}

#[cfg(test)]
mod tests;
