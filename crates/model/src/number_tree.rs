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
use std::ops::{Deref, Range};
use std::sync::Arc;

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
    /// The tree as it would be written is more than `bounds` allow: more work for a reader
    /// ([`TooLarge::Work`]) or more data to copy ([`TooLarge::Bytes`]). Nothing was changed.
    TooLarge(TooLarge),
}

/// Which of the [`Bounds`] a tree would pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TooLarge {
    /// Reading the tree would cost a reader more than [`Bounds::work`].
    Work,
    /// Writing it would copy more than [`Bounds::bytes`].
    Bytes,
}

impl std::fmt::Display for NumberTreeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cos(e) => e.fmt(f),
            Self::Shape(what) => f.write_str(what),
            Self::TooLarge(TooLarge::Work) => f.write_str("the tree would have more entries than a reader takes"),
            Self::TooLarge(TooLarge::Bytes) => f.write_str("the tree holds more data than an edit may copy"),
        }
    }
}

impl std::error::Error for NumberTreeError {}

impl From<CosError> for NumberTreeError {
    fn from(e: CosError) -> Self {
        Self::Cos(e)
    }
}

impl From<TooLarge> for NumberTreeError {
    fn from(e: TooLarge) -> Self {
        Self::TooLarge(e)
    }
}

/// What reading a number tree costs: one for every node that is a dictionary, one for every
/// two entries of a `/Nums` array (a single entry left over counts as a pair) and one for
/// every entry of a `/Kids` array. A reader starts with the most it is willing to do and
/// refuses the tree when that is used up.
///
/// Guard: every reader of `/PageLabels` (the label reader of the page edits and the viewer's)
/// and the writer here count with this one type. The writer counts the tree it is about to
/// write before it writes ([`rewrite`]); if a reader counted in any other way, an edit could
/// write a tree that reader then refuses, and the labels would be gone for it.
#[derive(Clone, Copy, Debug)]
pub struct Work {
    left: usize,
}

impl Work {
    /// A reader willing to do `most`.
    pub const fn new(most: usize) -> Self {
        Self { left: most }
    }

    fn take(&mut self, count: usize) -> Result<(), TooLarge> {
        self.left = self.left.checked_sub(count).ok_or(TooLarge::Work)?;
        Ok(())
    }

    /// A node that is a dictionary is entered.
    pub fn node(&mut self) -> Result<(), TooLarge> {
        self.take(1)
    }

    /// A `/Nums` array of `entries` entries is read.
    pub fn pairs(&mut self, entries: usize) -> Result<(), TooLarge> {
        self.take(entries.div_ceil(2))
    }

    /// A `/Kids` array of `entries` entries is read.
    pub fn kids(&mut self, entries: usize) -> Result<(), TooLarge> {
        self.take(entries)
    }

    /// What is left of the most the reader does.
    pub fn left(&self) -> usize {
        self.left
    }
}

/// What an object costs to copy, counted before it is copied: [`Bytes::OBJECT`] for every
/// object written in it, and the bytes of its strings, names and dictionary keys. A reference
/// counts as one object: what it leads to is not copied with it.
#[derive(Clone, Copy, Debug)]
pub struct Bytes {
    left: usize,
}

impl Bytes {
    /// What one object counts for besides the bytes it holds.
    pub const OBJECT: usize = 16;

    /// At most `most` may be copied.
    pub const fn new(most: usize) -> Self {
        Self { left: most }
    }

    fn take(&mut self, count: usize) -> Result<(), TooLarge> {
        self.left = self.left.checked_sub(count).ok_or(TooLarge::Bytes)?;
        Ok(())
    }

    /// Count `object` and everything written in it. The walk ends where the count does: an
    /// array or a dictionary is counted, entry for entry, before its entries are looked at.
    pub fn object(&mut self, object: &Object) -> Result<(), TooLarge> {
        self.take(Self::OBJECT)?;
        self.held_by(vec![object])
    }

    /// Count the dictionary `dict` and everything written in it ([`Bytes::object`]).
    pub fn dict(&mut self, dict: &Dict) -> Result<(), TooLarge> {
        self.take(Self::OBJECT)?;
        let mut stack = Vec::new();
        self.dict_entries(dict, &mut stack)?;
        self.held_by(stack)
    }

    /// Count what the objects on `stack` hold; each was counted as an object when it was put
    /// there.
    fn held_by(&mut self, mut stack: Vec<&Object>) -> Result<(), TooLarge> {
        while let Some(object) = stack.pop() {
            match object {
                Object::String(text) => self.take(text.bytes.len())?,
                Object::Name(name) => self.take(name.len())?,
                Object::Array(items) => {
                    self.take(items.len().saturating_mul(Self::OBJECT))?;
                    stack.extend(items);
                }
                Object::Dict(dict) => self.dict_entries(dict, &mut stack)?,
                Object::Stream(stream) => {
                    self.take(stream.raw.len())?;
                    self.dict_entries(&stream.dict, &mut stack)?;
                }
                Object::Null | Object::Bool(_) | Object::Int(_) | Object::Real(_) | Object::Ref(_) => {}
            }
        }
        Ok(())
    }

    fn dict_entries<'a>(&mut self, dict: &'a Dict, stack: &mut Vec<&'a Object>) -> Result<(), TooLarge> {
        self.take(dict.len().saturating_mul(Self::OBJECT))?;
        for (key, value) in dict.iter() {
            self.take(key.len())?;
            stack.push(value);
        }
        Ok(())
    }

    /// What is left of what may be copied.
    pub fn left(&self) -> usize {
        self.left
    }
}

/// An object as it is read: the one written where it is looked for, or the one a reference
/// leads to. Neither is copied ([`Document::resolve`] copies an object that is no reference).
#[derive(Clone)]
pub enum Look<'a> {
    Direct(&'a Object),
    Shared(Arc<Object>),
}

impl Deref for Look<'_> {
    type Target = Object;

    fn deref(&self) -> &Object {
        match self {
            Look::Direct(object) => object,
            Look::Shared(object) => object,
        }
    }
}

/// `object`, or what it leads to when it is a reference, without copying either.
///
/// Guard: the walks here come by a node once for every holder of an array it is written in, and
/// a file can give one array to many nodes. Copying the object on each visit would copy it as
/// often as the file names it, which no count of the tree's entries bounds.
pub fn look<'a>(doc: &Document, object: &'a Object) -> Look<'a> {
    match object {
        Object::Ref(_) => Look::Shared(doc.resolve(object)),
        _ => Look::Direct(object),
    }
}

/// How far a tree is followed and how much of it is written: the root is at depth 0 and a
/// node at `depth` is still gone through; the tree as written costs a reader at most `work`
/// ([`Work`]); and at most `bytes` of what the tree holds are copied to write it ([`Bytes`]).
///
/// Guard: a caller passes what its reader reads to. A tree the reader takes and this refuses
/// would be left stale; one this takes and the reader refuses would be written unseen.
#[derive(Clone, Copy, Debug)]
pub struct Bounds {
    pub depth: usize,
    pub work: usize,
    pub bytes: usize,
}

/// The value of a pair [`rewrite`] is to put into the tree.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// As it is written: what the tree has for the pair, or what the caller gives it.
    Written(Object),
    /// A dictionary to be added to the document as an object of its own, which the pair then
    /// refers to. It is added only once the tree is known to take every pair, so a refused
    /// edit leaves no object behind.
    New(Dict),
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
/// a node twice, or has no node that can take a pair ([`NumberTreeError::Shape`]); and when
/// the tree as it would stand is more than `bounds` allow ([`NumberTreeError::TooLarge`]): the
/// whole of it is counted as a reader counts it, node for node, before the first object is
/// written or added.
pub fn rewrite(
    doc: &mut Document,
    slot: &Object,
    mut pairs: Vec<(i64, Value)>,
    now: &dyn Fn(i64) -> i64,
    bounds: Bounds,
) -> Result<Rewritten, NumberTreeError> {
    let mut slots = Vec::new();
    survey(doc, slot, 0, bounds, &mut HashSet::new(), &mut slots)?;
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
    // What becomes of every node, and what the tree then costs: nothing is written yet.
    let mut plan = Plan {
        pairs: &pairs,
        takes: &takes,
        bounds,
        nodes: Vec::new(),
        same: true,
        work: Work::new(bounds.work),
        bytes: Bytes::new(bounds.bytes),
        over: None,
    };
    plan.node(doc, slot, 0)?;
    let Plan { nodes, same, over, .. } = plan;
    if same {
        // Every node holds its pairs already: the tree is as the file has it, which is not
        // for this to refuse.
        return Ok(Rewritten::default());
    }
    if let Some(over) = over {
        return Err(over.into());
    }
    let owners = Owners::of_tree(doc, slot, bounds.depth, b"Nums", None);
    // The pairs with their values as the tree is to hold them: a new dictionary is an object
    // now. Each is moved into the one node that takes it.
    let pairs = pairs
        .into_iter()
        .map(|(key, value)| {
            let value = match value {
                Value::Written(value) => value,
                Value::New(dict) => Object::Ref(doc.add(dict)),
            };
            (key, Some(value))
        })
        .collect();
    let mut write = Write { owners, pairs, takes, nodes, next: 0, dropped: Vec::new() };
    let walked = write.node(doc, slot, 0, true)?;
    let root = match walked.stands {
        Stands::Now(root) => Some(root),
        Stands::Kept | Stands::Gone => None,
    };
    Ok(Rewritten { root, dropped: write.dropped })
}

/// The integer keys of a `/Nums` array with their values, in the array's order.
fn integer_pairs(nums: &[Object]) -> impl Iterator<Item = (i64, &Object)> {
    nums.as_chunks::<2>().0.iter().filter_map(|[key, value]| Some((key.as_int()?, value)))
}

/// What a `/Nums` array holds besides its integer keys: the pairs under other keys, then an
/// entry left over at its end. A node keeps these whatever pairs it takes.
fn kept_entries(old: &[Object]) -> impl Iterator<Item = &Object> {
    let (pairs, left_over) = old.as_chunks::<2>();
    pairs.iter().filter(|[key, _]| key.as_int().is_none()).flatten().chain(left_over)
}

/// Go through the tree as a reader does (a node's own pairs, then its kids), noting a [`Slot`]
/// for every node that is a dictionary. [`Plan::node`] and [`Write::node`] go the same way, so
/// the slots are in the order they come by the nodes.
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
    let resolved = look(doc, slot);
    let Some(node) = resolved.as_dict() else { return Ok(()) };
    // Every node costs a reader at least one: a tree of more nodes is one it refuses.
    if slots.len() >= bounds.work {
        return Err(NumberTreeError::Shape("the tree has too many nodes"));
    }
    let nums = node.get(b"Nums").map(|nums| look(doc, nums));
    let (first, writable) = match nums.as_deref() {
        None | Some(Object::Null) => (None, true),
        Some(Object::Array(nums)) => (integer_pairs(nums).map(|(key, _)| key).min(), true),
        Some(_) => (None, false),
    };
    slots.push(Slot { first, writable });
    let kids = node.get(b"Kids").map(|kids| look(doc, kids));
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

/// What a `/Nums` or `/Kids` entry of a node is once the node holds its pairs.
#[derive(Clone, Copy)]
enum Listed {
    /// An array of this many entries, or none at all (which is `0`).
    Entries(usize),
    /// Something that is no array: it counts as something held, and no reader reads it.
    Unread,
}

impl Listed {
    fn holds(self) -> bool {
        !matches!(self, Listed::Entries(0))
    }

    fn entries(self) -> usize {
        match self {
            Listed::Entries(entries) => entries,
            Listed::Unread => 0,
        }
    }
}

/// What [`Plan::node`] found a node will be.
#[derive(Clone, Copy)]
struct Planned {
    /// Whether it, or a node under it, will be written.
    touched: bool,
    /// Whether it will be left with nothing and leave its parent.
    gone: bool,
    /// The slot after the last one under it.
    end: usize,
    held: Held,
}

/// The pass before the write: what becomes of every node, without changing or adding one, and
/// what the tree then costs a reader and the edit ([`Bounds`]).
///
/// Guard: [`Write::node`] acts on what this pass found (which nodes are written, which leave),
/// so the tree that is counted here is the tree that is written. Counting it in a second way
/// of its own would let the two drift apart, and a tree could be written that was never
/// counted.
struct Plan<'a> {
    pairs: &'a [(i64, Value)],
    takes: &'a [Range<usize>],
    bounds: Bounds,
    /// What becomes of each node, in the order of the survey.
    nodes: Vec<Planned>,
    /// Whether every node holds, under its integer keys, just the pairs it takes.
    same: bool,
    work: Work,
    bytes: Bytes,
    /// The first of the bounds the tree would pass. The pass goes on to the end all the same:
    /// only then is it known whether the tree changes at all (`same`).
    over: Option<TooLarge>,
}

impl<'a> Plan<'a> {
    fn count(&mut self, counted: Result<(), TooLarge>) {
        if let Err(over) = counted {
            self.over.get_or_insert(over);
        }
    }

    /// Count `object` as copied, unless the count is over already (it would be walked for
    /// nothing).
    fn copies(&mut self, object: &Object) {
        if self.over.is_none() {
            let counted = self.bytes.object(object);
            self.count(counted);
        }
    }

    /// The pairs the node at `index` takes.
    fn take(&self, index: usize) -> &'a [(i64, Value)] {
        let pairs = self.pairs;
        self.takes.get(index).and_then(|take| pairs.get(take.clone())).unwrap_or_default()
    }

    /// Whether `old` is, entry for entry, the `/Nums` a node has once it holds `take`.
    fn nums_same(take: &[(i64, Value)], old: &[Object]) -> bool {
        let mut old = old.iter();
        for (key, value) in take {
            let Value::Written(value) = value else { return false };
            if old.next().and_then(Object::as_int) != Some(*key) || old.next() != Some(value) {
                return false;
            }
        }
        // What follows the pairs is what the array keeps, in the order it keeps it.
        let rest = old.as_slice();
        kept_entries(rest).count() == rest.len()
    }

    fn node(&mut self, doc: &Document, slot: &Object, depth: usize) -> Result<Planned, NumberTreeError> {
        let none = |whole: bool, end: usize| Planned { touched: false, gone: false, end, held: Held { span: None, whole } };
        let resolved = look(doc, slot);
        let Some(was) = resolved.as_dict() else {
            return Ok(none(matches!(*resolved, Object::Null), self.nodes.len()));
        };
        // The survey went this way and found it no deeper than this.
        if depth > self.bounds.depth {
            return Err(NumberTreeError::Shape("the tree is too deep"));
        }
        let index = self.nodes.len();
        self.nodes.push(none(true, index));
        let take = self.take(index);
        let mut held = Held { span: None, whole: true };
        if let (Some((low, _)), Some((high, _))) = (take.first(), take.last()) {
            held.add(*low, *high);
        }
        let mut touched = false;
        let nums_at = was.get(b"Nums");
        let nums = nums_at.map(|nums| look(doc, nums));
        let pairs = match nums.as_deref() {
            Some(Object::Array(old)) => {
                let holds = integer_pairs(old).map(|(key, value)| (key, Some(value)));
                let takes = take.iter().map(|(key, value)| match value {
                    Value::Written(value) => (*key, Some(value)),
                    Value::New(_) => (*key, None),
                });
                self.same &= holds.eq(takes);
                if !Self::nums_same(take, old) {
                    touched = true;
                    // The array is written again with what it keeps. One that is written in
                    // the node is counted with the node.
                    if matches!(nums_at, Some(Object::Ref(_))) {
                        for kept in kept_entries(old) {
                            self.copies(kept);
                        }
                    }
                }
                Listed::Entries(take.len().saturating_mul(2).saturating_add(kept_entries(old).count()))
            }
            None | Some(Object::Null) => {
                self.same &= take.is_empty();
                touched |= !take.is_empty();
                Listed::Entries(take.len().saturating_mul(2))
            }
            Some(_) => {
                self.same &= take.is_empty();
                held.whole = false;
                Listed::Unread
            }
        };
        let kids_at = was.get(b"Kids");
        let kids = kids_at.map(|kids| look(doc, kids));
        let kids = match kids.as_deref() {
            Some(Object::Array(kids)) => {
                let mut stay = 0usize;
                let mut below = false;
                for kid in kids {
                    let planned = self.node(doc, kid, depth.saturating_add(1))?;
                    held.join(planned.held);
                    below |= planned.touched;
                    stay = stay.saturating_add(usize::from(!planned.gone));
                }
                if below {
                    touched = true;
                    // The list of kids may be written again, with the kids written in it.
                    if matches!(kids_at, Some(Object::Ref(_))) {
                        for kid in kids {
                            self.copies(kid);
                        }
                    }
                }
                Listed::Entries(stay)
            }
            None | Some(Object::Null) => Listed::Entries(0),
            Some(_) => {
                held.whole = false;
                Listed::Unread
            }
        };
        let end = self.nodes.len();
        let mut planned = Planned { touched, gone: false, end, held };
        if touched {
            // A node that is written is copied to be changed.
            if self.over.is_none() {
                let counted = self.bytes.dict(was);
                self.count(counted);
            }
            if !pairs.holds() && !kids.holds() {
                if depth > 0 {
                    // It leaves the tree: no reader comes by it.
                    planned.gone = true;
                    planned.held = Held { span: None, whole: true };
                } else {
                    // The root stays, as a tree that holds nothing.
                    let counted = self.work.node();
                    self.count(counted);
                }
                if let Some(node) = self.nodes.get_mut(index) {
                    *node = planned;
                }
                return Ok(planned);
            }
        }
        let counted = self.work.node().and_then(|()| self.work.pairs(pairs.entries())).and_then(|()| self.work.kids(kids.entries()));
        self.count(counted);
        if let Some(node) = self.nodes.get_mut(index) {
            *node = planned;
        }
        Ok(planned)
    }
}

/// One pass that writes the pairs into the nodes.
struct Write {
    owners: Owners,
    /// The pairs, each until the node that takes it has it.
    pairs: Vec<(i64, Option<Object>)>,
    /// Which of `pairs` each node takes, in the order of the survey.
    takes: Vec<Range<usize>>,
    /// What [`Plan`] found each node will be, in the same order.
    nodes: Vec<Planned>,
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
        let resolved = look(doc, slot);
        let Some(was) = resolved.as_dict() else {
            let whole = matches!(*resolved, Object::Null);
            return Ok(Walked { stands: Stands::Kept, held: Held { span: None, whole } });
        };
        let index = self.next;
        self.next = self.next.saturating_add(1);
        let Some(planned) = self.nodes.get(index).copied() else {
            return Err(NumberTreeError::Shape("the tree is not the one that was gone through"));
        };
        if !planned.touched {
            // Neither it nor a node under it changes: it is not copied, and none is gone into.
            self.next = planned.end.max(self.next);
            return Ok(Walked { stands: Stands::Kept, held: planned.held });
        }
        let take = self.takes.get(index).cloned().unwrap_or(0..0);
        // A node behind a reference to a reference is not written where it is: see `own`.
        let here = match slot {
            Object::Ref(r) => self.own(*r, above) && doc.get(*r).as_dict().is_some(),
            _ => above,
        };
        let mut node = was.clone();
        let mut held = Held { span: None, whole: true };
        if let Some(part) = self.pairs.get(take.clone())
            && let (Some((low, _)), Some((high, _))) = (part.first(), part.last())
        {
            held.add(*low, *high);
        }
        let nums = was.get(b"Nums").map(|nums| look(doc, nums));
        match nums.as_deref() {
            Some(Object::Array(old)) => {
                let new = self.nums(&take, old);
                if new != *old {
                    self.put(doc, &mut node, b"Nums", new, here);
                }
            }
            None | Some(Object::Null) => {
                let new = self.nums(&take, &[]);
                if !new.is_empty() {
                    node.set(b"Nums".to_vec(), Object::Array(new));
                }
            }
            Some(_) => held.whole = false,
        }
        let kids = was.get(b"Kids").map(|kids| look(doc, kids));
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
                        Stands::Kept => kept.push(kid.clone()),
                        Stands::Now(new) => {
                            changed = true;
                            kept.push(new);
                        }
                        Stands::Gone => changed = true,
                    }
                }
                if changed {
                    self.put(doc, &mut node, b"Kids", kept, here);
                }
            }
            None | Some(Object::Null) => {}
            Some(_) => held.whole = false,
        }
        if planned.gone {
            let own: Vec<Vec<u8>> = node.iter().map(|(key, _)| key.to_vec()).filter(|key| !is_tree_key(key)).collect();
            self.dropped.push(own);
            return Ok(Walked { stands: Stands::Gone, held: Held { span: None, whole: true } });
        }
        if holds_nothing(doc, &node) {
            // The root stays, as a tree that holds nothing.
            node.remove(b"Kids");
            node.remove(b"Limits");
            if !matches!(node.get(b"Nums").map(|nums| look(doc, nums)).as_deref(), Some(Object::Array(_))) {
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
        Ok(Walked { stands, held })
    }

    /// The `/Nums` a node has once it holds the pairs `take` names: those, then what `old`
    /// keeps ([`kept_entries`]). Each pair is moved out of the list: it goes into one node.
    fn nums(&mut self, take: &Range<usize>, old: &[Object]) -> Vec<Object> {
        let new = self.pairs.get_mut(take.clone()).unwrap_or_default();
        let mut nums = Vec::with_capacity(new.len().saturating_mul(2).saturating_add(old.len()));
        for (key, value) in new {
            nums.push(Object::Int(*key));
            nums.push(value.take().unwrap_or(Object::Null));
        }
        nums.extend(kept_entries(old).cloned());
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
    [&b"Nums"[..], b"Kids"].iter().all(|key| match node.get(key).map(|value| look(doc, value)).as_deref() {
        None | Some(Object::Null) => true,
        Some(Object::Array(items)) => items.is_empty(),
        Some(_) => false,
    })
}

/// The `/Limits` a node states, when they are two integers.
fn limits(doc: &Document, node: &Dict) -> Option<(i64, i64)> {
    let stated = look(doc, node.get(b"Limits")?);
    match stated.as_array()?.as_slice() {
        [low, high] => Some((look(doc, low).as_int()?, look(doc, high).as_int()?)),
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
