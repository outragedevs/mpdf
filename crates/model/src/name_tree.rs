//! Editing one of the catalog's name trees (`/Names /EmbeddedFiles`, `/Templates`, `/Pages`,
//! `/JavaScript`, `/Dests`) where it stands (ISO 32000-2 §7.9.6).
//!
//! A pair is taken out of the leaf that holds it and put into the leaf its key belongs to, and
//! `/Limits` is corrected up the chain. Every node stays the object it was, with every key this
//! code does not know, and so does every part of the tree that can't be read. Nothing is
//! written again from a list of pairs: that would drop what the list does not hold.
//!
//! The walks are bounded by [`MAX_DEPTH`] and never enter a node twice.

use std::collections::HashSet;

use pdfcraft_cos::{CosError, Dict, Document, ObjRef, Object, PdfString};

/// How deep a tree is followed. A deeper branch is left alone, pairs and all.
const MAX_DEPTH: usize = 32;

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
}

impl std::fmt::Display for NameTreeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cos(e) => e.fmt(f),
            Self::Shape(what) => f.write_str(what),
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
pub fn remove_all(doc: &mut Document, tree: &[u8], mut take: impl FnMut(&[u8], &Object) -> bool) -> Result<Vec<(Vec<u8>, Object)>, CosError> {
    let Some(slot) = tree_slot(doc, tree) else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    let mut taking = |key: &[u8], value: &Object| {
        let yes = take(key, value);
        if yes {
            out.push((key.to_vec(), value.clone()));
        }
        yes
    };
    match prune(doc, &slot, 0, &mut HashSet::new(), &mut taking)?.node {
        Pruned::Kept => {}
        Pruned::Now(node) => set_tree(doc, tree, Some(node))?,
        Pruned::Gone => set_tree(doc, tree, None)?,
    }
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
    let mut path = Vec::new();
    let Some(at) = find(doc, &slot, 0, 0, &mut HashSet::new(), &is, &mut path) else { return Ok(false) };
    let Some(mut leaf) = path.last().map(|level| level.dict.clone()) else { return Ok(false) };
    let mut names = array(doc, &leaf, b"Names").unwrap_or_default();
    let Some(old) = names.get_mut(at.saturating_add(1)) else { return Ok(false) };
    *old = value;
    put_array(doc, &mut leaf, b"Names", names);
    if let Some(root) = write_back(doc, &path, leaf, None)? {
        set_tree(doc, tree, Some(root))?;
    }
    Ok(true)
}

/// Put the pair `key`, `value` into the tree, in the leaf `key` belongs to by the `/Limits` of
/// the nodes above it, at its place among that leaf's keys; a pair of the same key there gets
/// the value instead. `/Limits` is widened up the chain where the key lies outside it. A
/// document with no such tree gets one.
///
/// Refused, with nothing changed, when the tree has no one place for the key: a node that is no
/// dictionary, a `/Names` or `/Kids` that is no array, kids that are no nodes, a branch that is
/// too deep or comes back to itself, or a leaf whose keys can't be read.
pub fn insert(doc: &mut Document, tree: &[u8], key: Vec<u8>, value: Object) -> Result<(), NameTreeError> {
    let slot = tree_slot(doc, tree).filter(|slot| !matches!(doc.resolve(slot).as_ref(), Object::Null));
    let Some(slot) = slot else {
        let mut leaf = Dict::new();
        leaf.set(b"Names".to_vec(), Object::Array(vec![Object::String(PdfString::literal(key)), value]));
        let leaf = doc.add(leaf);
        return Ok(set_tree(doc, tree, Some(Object::Ref(leaf)))?);
    };
    let added = key.clone();
    // Down to the leaf, by the limits of the kids.
    let mut path: Vec<Level> = Vec::new();
    let mut seen = HashSet::new();
    let (mut node, mut at) = (slot, 0);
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
    if let Some(same) = keys.iter().position(|k| *k == key) {
        if let Some(old) = names.get_mut(same.saturating_mul(2).saturating_add(1)) {
            *old = value;
        }
    } else {
        let before = keys.iter().position(|k| *k > key).unwrap_or(keys.len()).saturating_mul(2).min(names.len());
        names.splice(before..before, [Object::String(PdfString::literal(key)), value]);
    }
    put_array(doc, &mut leaf, b"Names", names);
    if let Some(root) = write_back(doc, &path, leaf, Some(&added))? {
        set_tree(doc, tree, Some(root))?;
    }
    Ok(())
}

/// A node on the way from the root to a leaf: how its parent holds it (a reference, or the
/// dictionary itself), what it is, and which of its parent's kids it is.
struct Level {
    slot: Object,
    dict: Dict,
    at: usize,
}

/// What became of a node pairs were taken out of.
enum Pruned {
    /// It is the object it was (changed where it stands, if it had to be).
    Kept,
    /// It was written into its parent, and this stands there now.
    Now(Object),
    /// It holds nothing any more and leaves its parent.
    Gone,
}

/// A node after [`prune`] went through it.
struct Walked {
    node: Pruned,
    /// Whether it, or what it states of itself, is no longer what it was.
    changed: bool,
    held: Held,
}

/// The keys under a node, as far as the walk saw them: the least and the greatest, and whether
/// those are of all the node holds. They are not where a part could not be read.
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

/// Take the pairs `take` says yes to out of the node in `slot` and of every node under it,
/// correcting `/Limits` on the way back up. Each node is gone through once, and tells the one
/// above what it holds, so no part of the tree is read again for the limits.
fn prune(
    doc: &mut Document,
    slot: &Object,
    depth: usize,
    seen: &mut HashSet<ObjRef>,
    take: &mut dyn FnMut(&[u8], &Object) -> bool,
) -> Result<Walked, CosError> {
    let unread = |whole: bool| Walked { node: Pruned::Kept, changed: false, held: Held { span: None, whole } };
    if depth > MAX_DEPTH || slot.as_ref().is_some_and(|r| !seen.insert(r)) {
        return Ok(unread(false));
    }
    let resolved = doc.resolve(slot);
    let Some(was) = resolved.as_dict() else { return Ok(unread(matches!(resolved.as_ref(), Object::Null))) };
    let mut node = was.clone();
    let mut held = Held { span: None, whole: true };
    let mut touched = false;
    match node.get(b"Names").map(|n| doc.resolve(n)).as_deref() {
        None | Some(Object::Null) => {}
        Some(Object::Array(pairs)) => {
            let mut kept = Vec::with_capacity(pairs.len());
            for pair in pairs.chunks(2) {
                let key = match pair {
                    [k, _] => key_of(doc, k),
                    _ => None,
                };
                match (key, pair) {
                    (Some(key), [_, value]) if take(&key, value) => continue,
                    (Some(key), _) => held.add(&key, &key),
                    (None, _) => held.whole = false,
                }
                kept.extend_from_slice(pair);
            }
            if kept.len() != pairs.len() {
                touched = true;
                put_array(doc, &mut node, b"Names", kept);
            }
        }
        Some(_) => held.whole = false,
    }
    // A kids array several nodes refer to is gone through for the first of them.
    let shared = matches!(node.get(b"Kids"), Some(Object::Ref(r)) if !seen.insert(*r));
    match node.get(b"Kids").map(|k| doc.resolve(k)).as_deref() {
        _ if shared => held.whole = false,
        None | Some(Object::Null) => {}
        Some(Object::Array(kids)) => {
            let mut kept = Vec::with_capacity(kids.len());
            let mut changed = false;
            for kid in kids {
                let walked = prune(doc, kid, depth.saturating_add(1), seen, take)?;
                held.join(&walked.held);
                match walked.node {
                    Pruned::Kept => {
                        touched |= walked.changed;
                        kept.push(kid.clone());
                    }
                    Pruned::Now(new) => {
                        changed = true;
                        kept.push(new);
                    }
                    Pruned::Gone => changed = true,
                }
            }
            if changed {
                touched = true;
                put_array(doc, &mut node, b"Kids", kept);
            }
        }
        Some(_) => held.whole = false,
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
    Ok(Walked { node: store(doc, slot, was, node)?, changed: true, held })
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

/// Write the changed `node` where the node in `slot` stands.
fn store(doc: &mut Document, slot: &Object, was: &Dict, node: Dict) -> Result<Pruned, CosError> {
    match slot {
        Object::Ref(r) => {
            if node != *was {
                doc.update_dict(*r, |d| *d = node)?;
            }
            Ok(Pruned::Kept)
        }
        _ => Ok(Pruned::Now(Object::Dict(node))),
    }
}

/// Write the changed `leaf`, the last node of `path`, and with a key `added` to it widen the
/// `/Limits` of it and of every node above it to hold that key. Returns what is to stand for
/// the root in the name dictionary, when that is no longer what stands there (a root written
/// into the dictionary itself).
fn write_back(doc: &mut Document, path: &[Level], leaf: Dict, added: Option<&[u8]>) -> Result<Option<Object>, CosError> {
    let mut node = leaf;
    for (i, level) in path.iter().enumerate().rev() {
        // The root has no limits (§7.9.6): its own are widened only where a file wrote them.
        if let Some(key) = added
            && (i > 0 || node.contains(b"Limits"))
        {
            widen_limits(doc, &mut node, key);
        }
        let now = match store(doc, &level.slot, &level.dict, node)? {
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
            put_array(doc, &mut node, b"Kids", kids);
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

/// Where the first pair whose key `is` says yes to stands: `path` gets the nodes from the root
/// to its leaf, and the index of its key in that leaf's `/Names` is returned.
fn find(
    doc: &Document,
    slot: &Object,
    at: usize,
    depth: usize,
    seen: &mut HashSet<ObjRef>,
    is: &dyn Fn(&[u8]) -> bool,
    path: &mut Vec<Level>,
) -> Option<usize> {
    if depth > MAX_DEPTH || slot.as_ref().is_some_and(|r| !seen.insert(r)) {
        return None;
    }
    let dict = doc.resolve(slot).as_dict()?.clone();
    let names = array(doc, &dict, b"Names").unwrap_or_default();
    let kids = array(doc, &dict, b"Kids").unwrap_or_default();
    path.push(Level { slot: slot.clone(), dict, at });
    for (i, pair) in names.chunks(2).enumerate() {
        if let [k, _] = pair
            && key_of(doc, k).is_some_and(|k| is(&k))
        {
            return Some(i.saturating_mul(2));
        }
    }
    for (i, kid) in kids.iter().enumerate() {
        if let Some(found) = find(doc, kid, i, depth.saturating_add(1), seen, is, path) {
            return Some(found);
        }
    }
    path.pop();
    None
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
/// does, so the node keeps its reference.
fn put_array(doc: &mut Document, node: &mut Dict, key: &[u8], items: Vec<Object>) {
    if let Some(Object::Ref(r)) = node.get(key)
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

/// Put `node` under `tree` in the catalog's name dictionary, or take `tree` out of it (and the
/// dictionary out of the catalog, when nothing is left in it). The dictionary's other trees
/// stay where they are, and a dictionary the catalog refers to is changed where it is.
fn set_tree(doc: &mut Document, tree: &[u8], node: Option<Object>) -> Result<(), CosError> {
    let Some(root) = doc.root() else { return Err(CosError::Syntax { offset: 0, detail: "no catalog".into() }) };
    let held = doc.get(root).as_dict().and_then(|c| c.get(b"Names").cloned());
    let change = |names: &mut Dict| match node {
        Some(node) => names.set(tree.to_vec(), node),
        None => {
            names.remove(tree);
        }
    };
    if let Some(Object::Ref(names)) = held
        && doc.get(names).as_dict().is_some()
    {
        let mut empty = false;
        doc.update_dict(names, |n| {
            change(n);
            empty = n.is_empty();
        })?;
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
