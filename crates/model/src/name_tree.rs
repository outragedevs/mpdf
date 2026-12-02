//! Editing one of the catalog's name trees (`/Names /EmbeddedFiles`, `/Templates`, `/Pages`,
//! `/JavaScript`, `/Dests`) where it stands (ISO 32000-2 §7.9.6).
//!
//! A pair is taken out of the leaf that holds it and put into the leaf its key belongs to, and
//! `/Limits` is corrected up the chain. Every node stays the object it was, with every key this
//! code does not know, and so does every part of the tree that can't be read. Nothing is
//! written again from a list of pairs: that would drop what the list does not hold.
//!
//! An object is changed where it is only when nothing but this tree refers to it
//! ([`Owners`]). A node or an array that another tree of the name dictionary, or any other
//! object of the file, refers to as well is left as it is for them, and the tree gets a copy
//! with the change: the other owner's pairs and `/Limits` stay what they were. That holds for
//! the whole way down from the catalog: the name dictionary (when it is an object of its own
//! and something besides the catalog refers to it, the catalog gets a copy, and everything
//! under the old one is shared with it), the tree's root, its nodes and their arrays. The
//! catalog itself is where the way starts and is written where it is. `/Limits`, keys and
//! values that are objects of their own are never written, only what refers to them.
//!
//! Cost: telling what is the tree's own reads every object of the file once
//! ([`Owners::of`]), so each call that changes something costs one pass over the file, and a
//! call that changes nothing costs none. A caller with many pairs to take out passes one
//! predicate to [`remove_all`] (one pass for all of them) and does not call once per name.
//!
//! The walks are bounded by a depth ([`MAX_DEPTH`] unless the caller names one) and never
//! enter a node twice.

use std::collections::{HashMap, HashSet};

use pdfcraft_cos::{CosError, Dict, Document, ObjRef, Object, PdfString};

/// How deep a tree is followed unless the caller names a depth: the root is at 0, and a node
/// at this depth is still gone through. A deeper branch is left alone, pairs and all.
///
/// Guard: an edit has to reach what its caller's reader reads. A reader that goes deeper than
/// the edit sees pairs the edit can't take out, and what the caller then does (a name it
/// thinks is gone, a count of what was removed) is wrong. Readers that pair with the edits
/// here use this constant; one that reads deeper passes its own depth
/// ([`remove_all_to_depth`]).
pub const MAX_DEPTH: usize = 32;

/// The least and the greatest key of a node.
type Span = (Vec<u8>, Vec<u8>);

/// Why a pair could not be put into a tree.
#[derive(Debug)]
pub enum NameTreeError {
    /// The document refused the change.
    Cos(CosError),
    /// The tree has no one place for the key: what is wrong with it, to end a sentence that
    /// starts "the list has".
    Shape(&'static str),
    /// The tree already has a pair of the key. Nothing was changed: the caller says what the
    /// name stands for, and gives a pair a new value only with [`replace`].
    Taken,
}

impl std::fmt::Display for NameTreeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cos(e) => e.fmt(f),
            Self::Shape(what) => f.write_str(what),
            Self::Taken => f.write_str("the name is already in the list"),
        }
    }
}

impl std::error::Error for NameTreeError {}

impl From<CosError> for NameTreeError {
    fn from(e: CosError) -> Self {
        Self::Cos(e)
    }
}

/// Take every pair `take` says yes to out of the name dictionary's tree `tree`, each out of its
/// own leaf, and return them in tree order. A leaf left with nothing leaves its parent's
/// `/Kids`; a root left with nothing leaves the name dictionary, unless it has keys of its own
/// to keep. Pairs in a part that can't be read are not offered and stay.
pub fn remove_all(doc: &mut Document, tree: &[u8], take: impl FnMut(&[u8], &Object) -> bool) -> Result<Vec<(Vec<u8>, Object)>, CosError> {
    remove_all_to_depth(doc, tree, MAX_DEPTH, take)
}

/// [`remove_all`] for a caller whose reader follows the tree to another depth than
/// [`MAX_DEPTH`]: nodes down to `depth` (the root is at 0) are gone through.
pub fn remove_all_to_depth(
    doc: &mut Document,
    tree: &[u8],
    depth: usize,
    mut take: impl FnMut(&[u8], &Object) -> bool,
) -> Result<Vec<(Vec<u8>, Object)>, CosError> {
    let Some(slot) = tree_slot(doc, tree) else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    let mut taking = |key: &[u8], value: &Object| {
        if take(key, value) {
            out.push((key.to_vec(), value.clone()));
            return Visit::Take;
        }
        Visit::Keep
    };
    walk(doc, tree, &slot, depth, &mut taking)?;
    Ok(out)
}

/// Take the first pair whose key `is` says yes to out of the tree ([`remove_all`]).
pub fn remove(doc: &mut Document, tree: &[u8], is: impl Fn(&[u8]) -> bool) -> Result<Option<(Vec<u8>, Object)>, CosError> {
    let mut found = false;
    let taken = remove_all(doc, tree, |key, _| {
        if found {
            return false;
        }
        found = is(key);
        found
    })?;
    Ok(taken.into_iter().next())
}

/// Give the first pair whose key `is` says yes to the value `value`, in the leaf it is in.
/// False when the tree has no such pair.
pub fn replace(doc: &mut Document, tree: &[u8], is: impl Fn(&[u8]) -> bool, value: Object) -> Result<bool, CosError> {
    let Some(slot) = tree_slot(doc, tree) else { return Ok(false) };
    let mut value = Some(value);
    let mut putting = |key: &[u8], _: &Object| match value.take_if(|_| is(key)) {
        Some(value) => Visit::Put(value),
        None => Visit::Keep,
    };
    walk(doc, tree, &slot, MAX_DEPTH, &mut putting)?;
    Ok(value.is_none())
}

/// Put the pair `key`, `value` into the tree, which must not have a pair of that key. The pair
/// goes into the leaf `key` belongs to by the `/Limits` of the nodes above it, at its place
/// among that leaf's keys, and `/Limits` is widened up the chain where the key lies outside it.
/// A document with no such tree gets one.
///
/// Refused with [`NameTreeError::Taken`], and nothing changed, when the tree has a pair of the
/// key, wherever it has it.
///
/// Guard: putting a pair never gives another pair's name a new value. A caller that puts a
/// name another entry has (a template shown while a visible page has its name) would
/// otherwise take that entry out of the document without a word. Giving a pair a new value is
/// [`replace`], which the caller has to ask for.
///
/// Refused as well, with nothing changed, when the tree has no one place for the key: a node
/// that is no dictionary, a `/Names` or `/Kids` that is no array, kids that are no nodes, a
/// branch that is too deep or comes back to itself, a leaf whose keys can't be read, or a place
/// the tree lists twice.
pub fn insert_new(doc: &mut Document, tree: &[u8], key: Vec<u8>, value: Object) -> Result<(), NameTreeError> {
    let slot = tree_slot(doc, tree).filter(|slot| !matches!(doc.resolve(slot).as_ref(), Object::Null));
    let Some(slot) = slot else {
        let mut leaf = Dict::new();
        leaf.set(b"Names".to_vec(), Object::Array(vec![Object::String(PdfString::literal(key)), value]));
        let leaf = doc.add(leaf);
        return Ok(set_tree(doc, tree, Some(Object::Ref(leaf)), None)?);
    };
    // The key may be in another node than its limits lead to (a root with pairs and kids, keys
    // out of order, limits that are wrong): a second pair of it would make two of one name.
    // This walk changes no pair, so it writes nothing.
    let mut taken = false;
    let mut looking = |k: &[u8], _: &Object| {
        taken |= k == key.as_slice();
        Visit::Keep
    };
    walk(doc, tree, &slot, MAX_DEPTH, &mut looking)?;
    if taken {
        return Err(NameTreeError::Taken);
    }
    let added = key.clone();
    // Down to the leaf, by the limits of the kids.
    let mut path: Vec<Level> = Vec::new();
    let mut seen = HashSet::new();
    let (mut node, mut at) = (slot.clone(), 0);
    let mut leaf = loop {
        if path.len() > MAX_DEPTH || node.as_ref().is_some_and(|r| !seen.insert(r)) {
            return Err(NameTreeError::Shape("a branch that is too deep or leads back to itself"));
        }
        let Some(dict) = doc.resolve(&node).as_dict().cloned() else {
            return Err(NameTreeError::Shape("a part that is no list"));
        };
        let kids = strict_array(doc, &dict, b"Kids")?;
        path.push(Level { slot: node, dict: dict.clone(), at });
        if kids.is_empty() {
            break dict;
        }
        at = kid_for(doc, &kids, &key).ok_or(NameTreeError::Shape("a branch with no part to hold a name"))?;
        node = kids.get(at).cloned().ok_or(NameTreeError::Shape("a branch with no part to hold a name"))?;
    };
    let mut names = strict_array(doc, &leaf, b"Names")?;
    let mut keys = Vec::with_capacity(names.len() / 2);
    for pair in names.chunks(2) {
        let [k, _] = pair else { return Err(NameTreeError::Shape("a name with nothing after it")) };
        keys.push(key_of(doc, k).ok_or(NameTreeError::Shape("a name that is no text"))?);
    }
    let owners = Owners::of(doc, &slot, MAX_DEPTH);
    // Guard: a node or an array on the way that the tree lists twice is two places for the key.
    // Changed where it is, only one of its parents would widen its limits; given a copy, the
    // other would keep the one without the key.
    let last = path.len().saturating_sub(1);
    let twice = path.iter().enumerate().any(|(i, level)| {
        let list = level.dict.get(if i == last { &b"Names"[..] } else { b"Kids" });
        [level.slot.as_ref(), list.and_then(Object::as_ref)].into_iter().flatten().any(|r| owners.times(r) > 1)
    });
    if twice {
        return Err(NameTreeError::Shape("a part that is in it twice"));
    }
    let before = keys.iter().position(|k| *k > key).unwrap_or(keys.len()).saturating_mul(2).min(names.len());
    names.splice(before..before, [Object::String(PdfString::literal(key)), value]);
    put_array(doc, &owners, &mut leaf, b"Names", names);
    if let Some(root) = write_back(doc, &owners, &path, leaf, &added)? {
        set_tree(doc, tree, Some(root), Some(owners.names_shared))?;
    }
    Ok(())
}

/// What a walk does with a pair it is shown.
enum Visit {
    Keep,
    /// The pair leaves its leaf.
    Take,
    /// The pair gets this value.
    Put(Object),
}

/// Show `visit` every pair of the tree in `slot`, the name dictionary's `tree`, no deeper than
/// `depth`, and do with each what it says ([`Edit::prune`]).
fn walk(doc: &mut Document, tree: &[u8], slot: &Object, depth: usize, visit: &mut dyn FnMut(&[u8], &Object) -> Visit) -> Result<(), CosError> {
    let mut edit = Edit { root: slot.clone(), depth, owners: None, started: HashSet::new(), nodes: HashMap::new(), lists: HashMap::new(), visit };
    let pruned = edit.prune(doc, slot, 0)?.node;
    let names_shared = edit.owners.as_ref().map(|owners| owners.names_shared);
    match pruned {
        Pruned::Kept => Ok(()),
        Pruned::Now(node) => set_tree(doc, tree, Some(node), names_shared),
        Pruned::Gone => set_tree(doc, tree, None, names_shared),
    }
}

#[cfg(test)]
thread_local! {
    /// How often this thread read every object of a file, for the test of what an edit costs.
    static FILE_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Count one pass over a file's objects (tests only).
fn scanned() {
    #[cfg(test)]
    FILE_SCANS.with(|scans| scans.set(scans.get().saturating_add(1)));
}

/// Which of the objects a tree is made of only that tree refers to, so that changing one where
/// it is changes nothing for anyone else.
///
/// Guard: this is what keeps an edit inside its tree. A file may give two trees one node or one
/// `/Names` array, or refer to a node from a dictionary of its own; written where it is, the
/// change would show there too, with the other tree's `/Limits` no longer true. An object is
/// the tree's own when every reference to it in the whole file is one the tree's walk comes
/// by, and every node or array holding such a reference is the tree's own in turn (a node
/// under one that is shared is reached by whoever shares that one). The first holder is the
/// name dictionary: when that is shared ([`Owners::names_shared`]), nothing under it is the
/// tree's own.
pub(crate) struct Owners {
    /// How often the tree itself refers to each object it is made of.
    inside: HashMap<ObjRef, usize>,
    ours: HashSet<ObjRef>,
    /// Whether the catalog refers to its name dictionary and something else does too: the
    /// other reference reads the dictionary, and every tree under it, as the file has them.
    names_shared: bool,
}

impl Owners {
    /// Of the tree in `slot`, as far down as an edit goes (`depth`). Reads every object of the
    /// file once, so it is asked for only when something is about to be written.
    fn of(doc: &Document, slot: &Object, depth: usize) -> Owners {
        Owners::of_tree(doc, slot, depth, b"Names", names_ref(doc))
    }

    /// [`Owners::of`] for any tree of this shape: its nodes hold their pairs under `pairs`
    /// (`/Names` in a name tree, `/Nums` in a number tree) and their kids under `/Kids`.
    /// `names` is the dictionary that holds the tree's root, when it is an object of its own
    /// that others may refer to as well (the catalog's name dictionary); a tree the catalog
    /// holds itself has none.
    pub(crate) fn of_tree(doc: &Document, slot: &Object, depth: usize, pairs: &[u8], names: Option<ObjRef>) -> Owners {
        let mut inside: HashMap<ObjRef, usize> = HashMap::new();
        // For each object, the objects that hold the references to it (`None`: the name
        // dictionary, which is where the tree starts).
        let mut holders: HashMap<ObjRef, Vec<Option<ObjRef>>> = HashMap::new();
        let mut note = |to: ObjRef, holder: Option<ObjRef>| {
            let times = inside.entry(to).or_default();
            *times = times.saturating_add(1);
            holders.entry(to).or_default().push(holder);
        };
        let mut entered = HashSet::new();
        let mut stack = vec![(slot.clone(), None, 0usize)];
        while let Some((slot, mut holder, at)) = stack.pop() {
            if let Some(r) = slot.as_ref() {
                note(r, holder);
                if !entered.insert(r) {
                    continue;
                }
                holder = Some(r);
            }
            if at > depth {
                continue;
            }
            let node = doc.resolve(&slot);
            let Some(node) = node.as_dict() else { continue };
            for key in [pairs, b"Kids"] {
                let Some(list) = node.get(key) else { continue };
                let mut holder = holder;
                if let Some(r) = list.as_ref() {
                    note(r, holder);
                    if !entered.insert(r) {
                        continue;
                    }
                    holder = Some(r);
                }
                if key == b"Kids"
                    && let Some(kids) = doc.resolve(list).as_array()
                {
                    stack.extend(kids.iter().map(|kid| (kid.clone(), holder, at.saturating_add(1))));
                }
            }
        }
        if inside.is_empty() && names.is_none() {
            return Owners { inside, ours: HashSet::new(), names_shared: false };
        }
        // Every reference to those objects, and to the name dictionary, anywhere in the file.
        let mut total: HashMap<ObjRef, usize> = HashMap::with_capacity(inside.len());
        let mut to_names = 0usize;
        let mut count = |object: &Object| {
            let mut stack = vec![object];
            while let Some(object) = stack.pop() {
                match object {
                    Object::Ref(r) => {
                        if Some(*r) == names {
                            to_names = to_names.saturating_add(1);
                        }
                        if inside.contains_key(r) {
                            let times = total.entry(*r).or_default();
                            *times = times.saturating_add(1);
                        }
                    }
                    Object::Dict(dict) => stack.extend(dict.iter().map(|(_, value)| value)),
                    Object::Stream(stream) => stack.extend(stream.dict.iter().map(|(_, value)| value)),
                    Object::Array(items) => stack.extend(items),
                    _ => {}
                }
            }
        };
        scanned();
        for (_, object) in doc.scan_objects() {
            count(&object);
        }
        for (_, value) in doc.trailer().iter() {
            count(value);
        }
        // The catalog's own reference is one; any more is someone else's.
        let names_shared = names.is_some() && to_names != 1;
        if names_shared {
            return Owners { inside, ours: HashSet::new(), names_shared };
        }
        let mut ours: HashSet<ObjRef> = inside.iter().filter(|(r, times)| total.get(r) == Some(times)).map(|(r, _)| *r).collect();
        // An object held by one that is shared is shared with it, level after level.
        // Ends: every pass but the last takes at least one object out.
        loop {
            let shared_above: Vec<ObjRef> =
                ours.iter().filter(|r| holders.get(r).is_some_and(|by| by.iter().flatten().any(|holder| !ours.contains(holder)))).copied().collect();
            if shared_above.is_empty() {
                break;
            }
            for r in shared_above {
                ours.remove(&r);
            }
        }
        Owners { inside, ours, names_shared }
    }

    /// Whether only the tree refers to `r`: it may be changed where it is.
    pub(crate) fn owns(&self, r: ObjRef) -> bool {
        self.ours.contains(&r)
    }

    /// How often the tree itself refers to `r`.
    pub(crate) fn times(&self, r: ObjRef) -> usize {
        self.inside.get(&r).copied().unwrap_or(0)
    }
}

/// A node on the way from the root to a leaf: how its parent holds it (a reference, or the
/// dictionary itself), what it is, and which of its parent's kids it is.
struct Level {
    slot: Object,
    dict: Dict,
    at: usize,
}

/// What became of a node pairs were taken out of.
#[derive(Clone)]
enum Pruned {
    /// It is the object it was (changed where it stands, if it had to be).
    Kept,
    /// This stands for it in its parent now: the node itself where it is written into its
    /// parent, a reference to its copy where others refer to the object it was.
    Now(Object),
    /// It holds nothing any more and leaves its parent.
    Gone,
}

/// A node after [`Edit::prune`] went through it.
#[derive(Clone)]
struct Walked {
    node: Pruned,
    /// Whether it, or what it states of itself, is no longer what it was.
    changed: bool,
    held: Held,
}

/// The keys under a node, as far as the walk saw them: the least and the greatest, and whether
/// those are of all the node holds. They are not where a part could not be read.
#[derive(Clone)]
struct Held {
    span: Option<Span>,
    whole: bool,
}

impl Held {
    fn add(&mut self, low: &[u8], high: &[u8]) {
        self.span = Some(match self.span.take() {
            Some((l, h)) => (if low < l.as_slice() { low.to_vec() } else { l }, if high > h.as_slice() { high.to_vec() } else { h }),
            None => (low.to_vec(), high.to_vec()),
        });
    }

    fn join(&mut self, other: &Held) {
        if let Some((low, high)) = &other.span {
            self.add(low, high);
        }
        self.whole &= other.whole;
    }

    /// What `node` states of itself in `/Limits`, where it does; else what was seen.
    fn or_stated(self, doc: &Document, node: &Dict) -> Held {
        match limits(doc, node) {
            Some(span) => Held { span: Some(span), whole: true },
            None => self,
        }
    }
}

/// A `/Names` or `/Kids` array after the walk went through it.
#[derive(Clone)]
struct Listed {
    /// What it holds now, when that is no longer what it held.
    now: Option<Vec<Object>>,
    /// Whether a node under it changed where it stands.
    below: bool,
    held: Held,
}

impl Listed {
    fn of(whole: bool) -> Listed {
        Listed { now: None, below: false, held: Held { span: None, whole } }
    }
}

/// One walk through a tree that changes pairs.
struct Edit<'a> {
    /// What the name dictionary has for the tree.
    root: Object,
    /// How deep the walk goes.
    depth: usize,
    /// Asked for with the first change ([`Owners::of`] reads the whole file).
    owners: Option<Owners>,
    /// The nodes and arrays the walk entered.
    started: HashSet<ObjRef>,
    /// What became of each node it went through, for the next parent that lists the same one:
    /// a pair taken out of a node is out of it under every parent, and a node that left one
    /// parent, or was copied for it, leaves the other or is that copy there too.
    nodes: HashMap<ObjRef, Walked>,
    /// The same for an array several nodes refer to.
    lists: HashMap<ObjRef, Listed>,
    visit: &'a mut dyn FnMut(&[u8], &Object) -> Visit,
}

impl Edit<'_> {
    fn owners(&mut self, doc: &Document) -> &Owners {
        self.owners.get_or_insert_with(|| Owners::of(doc, &self.root, self.depth))
    }

    /// Do what `visit` says with the pairs of the node in `slot` and of every node under it,
    /// correcting `/Limits` on the way back up. Each node is gone through once, and tells the
    /// one above what it holds, so no part of the tree is read again for the limits.
    fn prune(&mut self, doc: &mut Document, slot: &Object, depth: usize) -> Result<Walked, CosError> {
        let unread = |whole: bool| Walked { node: Pruned::Kept, changed: false, held: Held { span: None, whole } };
        if depth > self.depth {
            return Ok(unread(false));
        }
        if let Some(r) = slot.as_ref() {
            if let Some(done) = self.nodes.get(&r) {
                return Ok(done.clone());
            }
            // Entered and not done: the branch leads back to itself.
            if !self.started.insert(r) {
                return Ok(unread(false));
            }
        }
        let walked = self.prune_entered(doc, slot, depth)?;
        if let Some(r) = slot.as_ref() {
            self.nodes.insert(r, walked.clone());
        }
        Ok(walked)
    }

    fn prune_entered(&mut self, doc: &mut Document, slot: &Object, depth: usize) -> Result<Walked, CosError> {
        let resolved = doc.resolve(slot);
        let Some(was) = resolved.as_dict() else {
            return Ok(Walked { node: Pruned::Kept, changed: false, held: Held { span: None, whole: matches!(resolved.as_ref(), Object::Null) } });
        };
        let mut node = was.clone();
        let mut held = Held { span: None, whole: true };
        let mut touched = false;
        for key in [&b"Names"[..], b"Kids"] {
            let listed = self.list(doc, was, key, depth)?;
            held.join(&listed.held);
            touched |= listed.below;
            if let Some(items) = listed.now {
                touched = true;
                put_array(doc, self.owners(doc), &mut node, key, items);
            }
        }
        if !touched {
            return Ok(Walked { node: Pruned::Kept, changed: false, held: held.or_stated(doc, &node) });
        }
        if holds_nothing(doc, &node) {
            // A node left with nothing leaves the tree, unless it has keys of its own: then it
            // stays, without limits, which a node that holds no key can't state.
            if only_tree_keys(&node) {
                return Ok(Walked { node: Pruned::Gone, changed: true, held: Held { span: None, whole: true } });
            }
            node.remove(b"Limits");
        } else if depth > 0 || node.contains(b"Limits") {
            // The root has no limits (§7.9.6): its own are corrected only where a file wrote them.
            correct_limits(doc, &mut node, &held);
        }
        let held = held.or_stated(doc, &node);
        Ok(Walked { node: store(doc, self.owners(doc), slot, was, node)?, changed: true, held })
    }

    /// Go through what `node` has under `key` (`/Names` or `/Kids`). An array several nodes
    /// refer to is gone through for the first of them, and is for the others what it became.
    fn list(&mut self, doc: &mut Document, node: &Dict, key: &[u8], depth: usize) -> Result<Listed, CosError> {
        let Some(value) = node.get(key) else { return Ok(Listed::of(true)) };
        if let Some(r) = value.as_ref() {
            if let Some(done) = self.lists.get(&r) {
                return Ok(done.clone());
            }
            if !self.started.insert(r) {
                return Ok(Listed::of(false));
            }
        }
        let resolved = doc.resolve(value);
        let listed = match resolved.as_ref() {
            Object::Null => Listed::of(true),
            Object::Array(pairs) if key == b"Names" => self.pairs(doc, pairs),
            Object::Array(kids) => self.kids(doc, kids, depth)?,
            _ => Listed::of(false),
        };
        if let Some(r) = value.as_ref() {
            self.lists.insert(r, listed.clone());
        }
        Ok(listed)
    }

    fn pairs(&mut self, doc: &Document, pairs: &[Object]) -> Listed {
        let mut held = Held { span: None, whole: true };
        let mut kept = Vec::with_capacity(pairs.len());
        let mut changed = false;
        for pair in pairs.chunks(2) {
            let key = match pair {
                [k, _] => key_of(doc, k),
                _ => None,
            };
            match (key, pair) {
                (Some(key), [k, value]) => match (self.visit)(&key, value) {
                    Visit::Take => {
                        changed = true;
                        continue;
                    }
                    Visit::Put(new) => {
                        changed = true;
                        held.add(&key, &key);
                        kept.extend([k.clone(), new]);
                        continue;
                    }
                    Visit::Keep => held.add(&key, &key),
                },
                _ => held.whole = false,
            }
            kept.extend_from_slice(pair);
        }
        Listed { now: changed.then_some(kept), below: false, held }
    }

    fn kids(&mut self, doc: &mut Document, kids: &[Object], depth: usize) -> Result<Listed, CosError> {
        let mut held = Held { span: None, whole: true };
        let mut kept = Vec::with_capacity(kids.len());
        let (mut changed, mut below) = (false, false);
        for kid in kids {
            let walked = self.prune(doc, kid, depth.saturating_add(1))?;
            held.join(&walked.held);
            match walked.node {
                Pruned::Kept => {
                    below |= walked.changed;
                    kept.push(kid.clone());
                }
                Pruned::Now(new) => {
                    changed = true;
                    kept.push(new);
                }
                Pruned::Gone => changed = true,
            }
        }
        Ok(Listed { now: changed.then_some(kept), below, held })
    }
}

/// Give `node` the `/Limits` of what it now holds. Over a part that could not be read they are
/// never made narrower than the file states them: a key in that part stays inside them.
fn correct_limits(doc: &Document, node: &mut Dict, held: &Held) {
    let stated = limits(doc, node);
    let new = match (&held.span, held.whole) {
        (Some(span), true) => Some(span.clone()),
        (Some((low, high)), false) => stated.clone().map(|(l, h)| (l.min(low.clone()), h.max(high.clone()))),
        (None, true) => {
            node.remove(b"Limits");
            None
        }
        (None, false) => None,
    };
    if let Some((low, high)) = new.filter(|new| Some(new) != stated.as_ref()) {
        node.set(b"Limits".to_vec(), Object::Array(vec![Object::String(PdfString::literal(low)), Object::String(PdfString::literal(high))]));
    }
}

/// Write the changed `node` where the node in `slot` stands: into the object it is, when only
/// this tree refers to that; else into a copy, which the parent then refers to, the object
/// staying what it was for whoever else refers to it.
fn store(doc: &mut Document, owners: &Owners, slot: &Object, was: &Dict, node: Dict) -> Result<Pruned, CosError> {
    match slot {
        Object::Ref(_) if node == *was => Ok(Pruned::Kept),
        Object::Ref(r) if owners.owns(*r) => {
            doc.update_dict(*r, |d| *d = node)?;
            Ok(Pruned::Kept)
        }
        Object::Ref(_) => Ok(Pruned::Now(Object::Ref(doc.add(node)))),
        _ => Ok(Pruned::Now(Object::Dict(node))),
    }
}

/// Write the changed `leaf`, the last node of `path`, with the key `added` to it, and widen the
/// `/Limits` of it and of every node above it to hold that key. Returns what is to stand for
/// the root in the name dictionary, when that is no longer what stands there (a root written
/// into the dictionary itself, or the copy of one that others refer to).
fn write_back(doc: &mut Document, owners: &Owners, path: &[Level], leaf: Dict, added: &[u8]) -> Result<Option<Object>, CosError> {
    let mut node = leaf;
    for (i, level) in path.iter().enumerate().rev() {
        // The root has no limits (§7.9.6): its own are widened only where a file wrote them.
        if i > 0 || node.contains(b"Limits") {
            widen_limits(doc, &mut node, added);
        }
        let now = match store(doc, owners, &level.slot, &level.dict, node)? {
            Pruned::Now(now) => Some(now),
            _ => None,
        };
        let Some(parent) = i.checked_sub(1).and_then(|p| path.get(p)) else {
            return Ok(now);
        };
        node = parent.dict.clone();
        if let Some(now) = now {
            let mut kids = array(doc, &node, b"Kids").unwrap_or_default();
            if let Some(kid) = kids.get_mut(level.at) {
                *kid = now;
            }
            put_array(doc, owners, &mut node, b"Kids", kids);
        }
    }
    // An empty path: nothing was changed.
    Ok(None)
}

/// Widen the `/Limits` of `node`, which now holds `key`, to hold it: those it states, or where
/// it states none, those of what it holds.
fn widen_limits(doc: &Document, node: &mut Dict, key: &[u8]) {
    let stated = limits(doc, node);
    let (low, high) = stated.clone().or_else(|| span(doc, node, 0, &mut HashSet::new())).unwrap_or_else(|| (key.to_vec(), key.to_vec()));
    let new = (if key < low.as_slice() { key.to_vec() } else { low }, if key > high.as_slice() { key.to_vec() } else { high });
    if Some(&new) != stated.as_ref() {
        node.set(b"Limits".to_vec(), Object::Array(vec![Object::String(PdfString::literal(new.0)), Object::String(PdfString::literal(new.1))]));
    }
}

/// The `/Limits` a node states, when they are two strings.
fn limits(doc: &Document, node: &Dict) -> Option<Span> {
    let stated = doc.resolve(node.get(b"Limits")?);
    match stated.as_array()?.as_slice() {
        [low, high] => Some((key_of(doc, low)?, key_of(doc, high)?)),
        _ => None,
    }
}

/// The least and greatest key of `node`: of its own pairs and of its kids, each kid by the
/// limits it states, or by what it holds when it states none. `None` when it holds no key.
fn span(doc: &Document, node: &Dict, depth: usize, seen: &mut HashSet<ObjRef>) -> Option<Span> {
    let mut all: Option<Span> = None;
    let mut widen = |low: Vec<u8>, high: Vec<u8>| {
        all = Some(match all.take() {
            Some((l, h)) => (l.min(low), h.max(high)),
            None => (low, high),
        });
    };
    for pair in array(doc, node, b"Names").unwrap_or_default().chunks(2) {
        if let Some(key) = pair.first().and_then(|k| key_of(doc, k)) {
            widen(key.clone(), key);
        }
    }
    for kid in array(doc, node, b"Kids").unwrap_or_default() {
        if let Some((low, high)) = kid_span(doc, &kid, depth, seen) {
            widen(low, high);
        }
    }
    all
}

/// [`span`] of the node in `kid`, a kid of a node at `depth`.
fn kid_span(doc: &Document, kid: &Object, depth: usize, seen: &mut HashSet<ObjRef>) -> Option<Span> {
    if depth >= MAX_DEPTH || kid.as_ref().is_some_and(|r| !seen.insert(r)) {
        return None;
    }
    let kid = doc.resolve(kid);
    let kid = kid.as_dict()?;
    limits(doc, kid).or_else(|| span(doc, kid, depth.saturating_add(1), seen))
}

/// Which of `kids` the pair `key` goes into: the last one that starts at or before it, else the
/// first that holds a key, else the first that is a node.
fn kid_for(doc: &Document, kids: &[Object], key: &[u8]) -> Option<usize> {
    let mut seen = HashSet::new();
    let (mut at_or_before, mut first_with_keys, mut first_node) = (None, None, None);
    for (i, kid) in kids.iter().enumerate() {
        if doc.resolve(kid).as_dict().is_none() {
            continue;
        }
        first_node = first_node.or(Some(i));
        let Some((low, _)) = kid_span(doc, kid, 0, &mut seen) else { continue };
        first_with_keys = first_with_keys.or(Some(i));
        if low.as_slice() <= key {
            at_or_before = Some(i);
        }
    }
    at_or_before.or(first_with_keys).or(first_node)
}

/// Whether `node` holds no pair and no kid. What is under `/Names` or `/Kids` and can't be read
/// counts as something.
fn holds_nothing(doc: &Document, node: &Dict) -> bool {
    [&b"Names"[..], b"Kids"].iter().all(|key| match node.get(key).map(|v| doc.resolve(v)) {
        None => true,
        Some(value) => match value.as_ref() {
            Object::Array(items) => items.is_empty(),
            Object::Null => true,
            _ => false,
        },
    })
}

/// Whether `node` has only the keys of a name tree node, so nothing is lost with it.
fn only_tree_keys(node: &Dict) -> bool {
    node.iter().all(|(key, _)| [&b"Names"[..], b"Kids", b"Limits"].contains(&key.as_slice()))
}

/// A key of a pair, when it is a string.
fn key_of(doc: &Document, key: &Object) -> Option<Vec<u8>> {
    doc.resolve(key).as_string().map(|s| s.bytes.clone())
}

/// The array `node` has under `key`, written there or referred to.
fn array(doc: &Document, node: &Dict, key: &[u8]) -> Option<Vec<Object>> {
    doc.resolve(node.get(key)?).as_array().cloned()
}

/// [`array`] where a pair is to be put: nothing there is an empty array, anything else that is
/// no array is refused.
fn strict_array(doc: &Document, node: &Dict, key: &[u8]) -> Result<Vec<Object>, NameTreeError> {
    let Some(value) = node.get(key).map(|v| doc.resolve(v)) else { return Ok(Vec::new()) };
    match value.as_ref() {
        Object::Array(items) => Ok(items.clone()),
        Object::Null => Ok(Vec::new()),
        _ => Err(NameTreeError::Shape("a part whose entries are no list")),
    }
}

/// Give `node` the array `items` under `key`: in the object the node refers to for it, when it
/// does and only this tree refers to that object, so the node keeps its reference; else in the
/// node itself, the object staying what it was for whoever else refers to it.
fn put_array(doc: &mut Document, owners: &Owners, node: &mut Dict, key: &[u8], items: Vec<Object>) {
    if let Some(Object::Ref(r)) = node.get(key)
        && owners.owns(*r)
        && doc.get(*r).as_array().is_some()
    {
        doc.set(*r, Object::Array(items));
    } else {
        node.set(key.to_vec(), Object::Array(items));
    }
}

/// What the catalog's name dictionary has under `tree`.
fn tree_slot(doc: &Document, tree: &[u8]) -> Option<Object> {
    let catalog = doc.get(doc.root()?);
    doc.resolve(catalog.as_dict()?.get(b"Names")?).as_dict()?.get(tree).cloned()
}

/// The catalog's name dictionary, when it is an object of its own.
fn names_ref(doc: &Document) -> Option<ObjRef> {
    let catalog = doc.get(doc.root()?);
    let names = catalog.as_dict()?.get(b"Names")?.as_ref()?;
    doc.get(names).as_dict().map(|_| names)
}

/// Whether something besides the catalog refers to the name dictionary `names`. Reads every
/// object of the file once; a caller that has an [`Owners`] takes it from there.
fn names_shared(doc: &Document, names: ObjRef) -> bool {
    let mut times = 0usize;
    let mut count = |object: &Object| {
        let mut stack = vec![object];
        while let Some(object) = stack.pop() {
            match object {
                Object::Ref(r) if *r == names => times = times.saturating_add(1),
                Object::Dict(dict) => stack.extend(dict.iter().map(|(_, value)| value)),
                Object::Stream(stream) => stack.extend(stream.dict.iter().map(|(_, value)| value)),
                Object::Array(items) => stack.extend(items),
                _ => {}
            }
        }
    };
    scanned();
    for (_, object) in doc.scan_objects() {
        count(&object);
    }
    for (_, value) in doc.trailer().iter() {
        count(value);
    }
    times != 1
}

/// Put `node` under `tree` in the catalog's name dictionary, or take `tree` out of it (and the
/// dictionary out of the catalog, when nothing is left in it). The dictionary's other trees
/// stay where they are. A dictionary the catalog refers to is changed where it is when only
/// the catalog refers to it (`shared`, where the caller knows; else the file is read for it).
///
/// Guard: a name dictionary another object refers to as well is not written. That object
/// would get the tree's new root, or lose the tree, through a change it has no part in. The
/// catalog gets a copy with the change, and the object stays what it was.
fn set_tree(doc: &mut Document, tree: &[u8], node: Option<Object>, shared: Option<bool>) -> Result<(), CosError> {
    let Some(root) = doc.root() else { return Err(CosError::Syntax { offset: 0, detail: "no catalog".into() }) };
    let change = |names: &mut Dict| match node {
        Some(node) => names.set(tree.to_vec(), node),
        None => {
            names.remove(tree);
        }
    };
    if let Some(names) = names_ref(doc)
        && let Some(was) = doc.get(names).as_dict().cloned()
    {
        let mut now = was.clone();
        change(&mut now);
        if now == was {
            return Ok(());
        }
        let shared = shared.unwrap_or_else(|| names_shared(doc, names));
        let empty = now.is_empty();
        if !shared {
            doc.update_dict(names, |n| *n = now)?;
        } else if !empty {
            let copy = doc.add(now);
            return doc.update_dict(root, |c| c.set(b"Names".to_vec(), Object::Ref(copy)));
        }
        if empty {
            doc.update_dict(root, |c| {
                c.remove(b"Names");
            })?;
        }
        return Ok(());
    }
    doc.update_dict(root, |c| {
        let mut names = match c.get(b"Names") {
            Some(Object::Dict(d)) => d.clone(),
            _ => Dict::new(),
        };
        change(&mut names);
        if names.is_empty() {
            c.remove(b"Names");
        } else {
            c.set(b"Names".to_vec(), Object::Dict(names));
        }
    })
}

#[cfg(test)]
mod tests;
