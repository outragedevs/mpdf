//! Copying pages between documents: the basis of Combine Files, Insert Pages from File,
//! Extract Pages and Split.
//!
//! A page is deep-copied with everything it references (content streams, resources, fonts,
//! images, annotations), renumbered into the destination. Objects shared between the copied
//! pages (a font used on every page) are copied once. The copy never follows `/Parent` from a
//! page, so the source page tree does not come along. It rewires what points *back* into the
//! document:
//! - an annotation's `/P` points at its new page;
//! - link and GoTo destinations that target a copied page point at the copy. Links to pages that
//!   were not copied are dropped, so they don't dangle. A copy of a document's own pages
//!   (`copy_pages_within`) drops none: the pages they go to are in the document;
//! - form-field widgets keep their field hierarchy, and the top-level fields are registered in the
//!   destination `/AcroForm`. When only some of a document's pages are copied, a field brings only
//!   the kids that lead to a widget on those pages: the rest of the form stays behind with its
//!   values;
//! - structure-tree links (`/StructParent(s)`) and article beads (`/B`) are removed, because the
//!   source structure tree is not copied;
//! - named destinations are resolved against the source's name tree and become explicit ones;
//! - layers (optional content groups) used by the pages are registered in the destination's
//!   `/OCProperties`, keeping their default on/off state.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use pdfcraft_cos::{Dict, Document, ObjRef, Object};
use pdfcraft_model::number_tree::{Bytes, Work, look};

use crate::{INHERITABLE, OrganizeError, pages_root, rebuild, walk};

mod carry;
mod combine;
mod copy;
mod fields;
#[cfg(test)]
mod named_tests;

use carry::{Mark, source_outline, write_outline_level};
pub use combine::{
    CombineOutcome, Combiner, Run, SplitBy, combine, combine_grouped, combine_grouped_with, combine_selected, combine_selected_with, combine_with,
    extract_pages, extract_pages_for_clipboard, extract_pages_lossless, split, split_ranges,
};
pub(crate) use copy::{Copier, copy_object};
use copy::{MAX_COPY_DEPTH, SKIP_ON_PAGE};
use fields::{add_kid, field_and_widget, register_fields, resolve_field_conflicts, split_own_field};
pub use fields::{combine_field_conflicts, field_name_conflicts};
pub(crate) use fields::{field_names, listed_fields, remove_calculated, share_fields_with_originals};

/// How colliding fully-qualified field names are resolved when pages are imported.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FieldConflicts {
    /// The incoming field's own `/T` is renamed to the first free `Name-1`, `Name-2`… variant,
    /// so it stays its own field (the default; Combine and Insert from File use it).
    #[default]
    Rename,
    /// The older behaviour: a field that arrives with a taken name becomes one field with the
    /// one already there. Duplicate, Replace, Extract and Split always use it.
    Merge,
}

/// What [`import_pages_with`] did beyond placing the pages.
pub struct ImportOutcome {
    /// The new pages, in order.
    pub pages: Vec<ObjRef>,
    /// Every field renamed to keep its name separate: old fully-qualified name → new one.
    pub renamed_fields: Vec<(String, String)>,
}

/// Copy pages `src_pages` (0-based, in the given order) of `src` into `dst`, inserting them at
/// position `at`, resolving field-name collisions per `conflicts`. Returns the new page
/// references in order and what the conflict resolution renamed.
///
/// Resources identical to ones already in `dst` (the same fonts, images, colour profiles) are
/// shared rather than stored twice (see `dedupe`).
pub fn import_pages_with(
    dst: &mut Document,
    src: &Document,
    src_pages: &[usize],
    at: usize,
    conflicts: FieldConflicts,
) -> Result<ImportOutcome, OrganizeError> {
    import_pages_from(dst, src, src_pages, at, conflicts, None)
}

/// [`import_pages_with`] for copies of a document's own pages (Duplicate, a page spawned from a
/// template): `src` is `dst` as it was, or that with pages added to its page tree, so every
/// object of `src` is in `dst` under the same number. Nothing is left behind then, and what a
/// copied page refers to in the document keeps referring to it:
/// - a link's `/Dest` and the pages its actions go to (`/A`, with its `/Next` chain, and an
///   annotation's or field's `/AA`) stay as they are, and one to a page copied with it goes to
///   that page's copy;
/// - a named destination stays a name, and goes where the document's name tree says, unless
///   the page it names is copied too: then the copy's link (or GoTo action, wherever it is)
///   gets that destination written out, to the page's copy, as one given by page does;
/// - an action that lists fields goes on listing the ones on other pages.
///
/// `named` is each field's fully-qualified name as the copied actions mean it, when that is
/// not the name it has in `src` (a spawned page's fields are put under a new name in `src`
/// before they are copied): a copied action that names a field by text then names the copy
/// ([`fields::rename_named_targets`]).
///
/// The structure tree and article threads are still not carried to the copy (its
/// `/StructParents` and `/B` are left out): a copy that kept them would claim the original's
/// structure elements and beads.
pub(crate) fn copy_pages_within(
    dst: &mut Document,
    src: &Document,
    src_pages: &[usize],
    at: usize,
    conflicts: FieldConflicts,
    named: Option<&HashMap<ObjRef, String>>,
) -> Result<ImportOutcome, OrganizeError> {
    import_pages_from(dst, src, src_pages, at, conflicts, Some(Within { named }))
}

/// A copy of a document's own pages ([`copy_pages_within`]).
#[derive(Clone, Copy)]
struct Within<'a> {
    /// The names the copied actions mean, when they are not `src`'s.
    named: Option<&'a HashMap<ObjRef, String>>,
}

fn import_pages_from(
    dst: &mut Document,
    src: &Document,
    src_pages: &[usize],
    at: usize,
    conflicts: FieldConflicts,
    within: Option<Within<'_>>,
) -> Result<ImportOutcome, OrganizeError> {
    let before: HashSet<u32> = dst.object_numbers().into_iter().collect();
    let imported = match import_pages_mapped(dst, src, src_pages, at, conflicts, within) {
        Ok(imported) => imported,
        Err(e) => {
            // A refusal while copying (a source too deep to follow) has only added objects:
            // take them back, so the destination is as it was.
            for r in added_objects(dst, &before) {
                dst.free(r);
            }
            return Err(e);
        }
    };
    let created = added_objects(dst, &before);
    crate::dedupe::dedupe_resources(dst, &created, true);
    Ok(ImportOutcome { pages: imported.pages, renamed_fields: imported.renamed_fields })
}

/// The objects in `dst` that are not among `before`, the numbers it held before an import: the
/// ones the import added. They are not always numbered above the others: when no number is left
/// above the highest (the document holds object 4294967295, or its `/Size` is exhausted),
/// [`Document::add`] fills free numbers below it.
pub(crate) fn added_objects(dst: &Document, before: &HashSet<u32>) -> Vec<ObjRef> {
    dst.object_numbers().into_iter().filter(|n| !before.contains(n)).map(|n| ObjRef::new(n, dst.generation(n))).collect()
}

/// Insert Pages from File: [`import_pages_with`], and the inserted file's bookmarks come along
/// under one new bookmark titled `title` (the file's name) at its first inserted page, as Combine
/// Files does for each file. That bookmark goes among the top-level bookmarks where the pages went:
/// before the first one that points after them. Bookmarks to pages left out stay behind, unless a
/// bookmark below them leads to an inserted page; a file without bookmarks adds none.
pub fn insert_file_pages(
    dst: &mut Document,
    src: &Document,
    title: &str,
    src_pages: &[usize],
    at: usize,
    conflicts: FieldConflicts,
) -> Result<ImportOutcome, OrganizeError> {
    let before: HashSet<u32> = dst.object_numbers().into_iter().collect();
    let imported = import_pages_mapped(dst, src, src_pages, at, conflicts, None)?;
    let created = added_objects(dst, &before);
    crate::dedupe::dedupe_resources(dst, &created, true);
    let outline = source_outline(src, imported.page_map);
    if let Some(first) = imported.pages.first()
        && !outline.is_empty()
    {
        let after = at.min(crate::page_count(dst)?.saturating_sub(imported.pages.len())).saturating_add(imported.pages.len());
        insert_file_bookmark(dst, &Mark { title: title.to_string(), page: *first, outline }, after)?;
    }
    Ok(ImportOutcome { pages: imported.pages, renamed_fields: imported.renamed_fields })
}

/// Add `mark` (a file's bookmark holding its own, collapsed) to the top level of `doc`'s outline,
/// before the first top-level bookmark that points at page `after` (0-based) or later.
fn insert_file_bookmark(doc: &mut Document, mark: &Mark, after: usize) -> Result<(), OrganizeError> {
    let index = crate::outline::top_level_bookmarks(doc).iter().position(|b| b.page.is_some_and(|p| p >= after));
    let root = crate::outline::container(doc, &[])?;
    let item = doc.add(Object::Null);
    let mut d = Dict::new();
    d.set(b"Title".to_vec(), Object::String(pdfcraft_cos::PdfString::text(&mark.title)));
    d.set(b"Dest".to_vec(), Object::Array(vec![Object::Ref(mark.page), Object::name("Fit")]));
    if let Some((f, l, n)) = write_outline_level(doc, item, &mark.outline)? {
        d.set(b"First".to_vec(), Object::Ref(f));
        d.set(b"Last".to_vec(), Object::Ref(l));
        d.set(b"Count".to_vec(), Object::Int(-(n as i64))); // collapsed
    }
    doc.set(item, Object::Dict(d));
    let mut top = crate::outline::children(doc, root);
    top.insert(index.unwrap_or(top.len()).min(top.len()), item);
    crate::outline::relink_and_recount(doc, root, &top)?;
    Ok(())
}

/// Copy pages `src_pages` (0-based, in the given order) of `src` into `dst`, inserting them at
/// position `at`. Returns the new page references in order.
///
/// Fields keep their names ([`FieldConflicts::Merge`]): this is what Replace Pages uses (and
/// Duplicate, through `copy_pages_within`), where the incoming fields are copies of the
/// document's own and renaming them would silently change what the form exports. Combine and Insert from File, which bring in
/// another document's fields, use [`import_pages_with`] and [`FieldConflicts::Rename`].
///
/// Resources identical to ones already in `dst` (the same fonts, images, colour profiles) are
/// shared rather than stored twice (see `dedupe`).
pub fn import_pages(dst: &mut Document, src: &Document, src_pages: &[usize], at: usize) -> Result<Vec<ObjRef>, OrganizeError> {
    import_pages_with(dst, src, src_pages, at, FieldConflicts::Merge).map(|o| o.pages)
}

/// What `import_pages_mapped` copied.
struct Imported {
    /// The new pages, in order.
    pages: Vec<ObjRef>,
    /// Source page → destination page.
    page_map: HashMap<ObjRef, ObjRef>,
    /// Every source object copied → its copy.
    objects: HashMap<ObjRef, ObjRef>,
    /// Fields renamed to keep their names separate (old → new fully-qualified name).
    renamed_fields: Vec<(String, String)>,
}

/// The annotations on `pages` and, above each widget among them, its fields up to the top one.
/// A field copied with those pages keeps only these kids: its other kids sit on pages left behind,
/// and carry their own values and appearances.
fn fields_on(src: &Document, pages: impl IntoIterator<Item = ObjRef>) -> HashSet<ObjRef> {
    let mut kept = HashSet::new();
    for page in pages {
        let page = src.get(page);
        let Some(annots) = page.as_dict().and_then(|d| d.get(b"Annots")).map(|a| src.resolve(a)) else { continue };
        for a in annots.as_array().into_iter().flatten() {
            let mut at = a.as_ref().or_else(|| src.resolve(a).as_dict().and_then(|d| d.reference(b"Parent")));
            // Up the field tree, as deep as a copy may go, and once: a node seen already has its
            // fields above it in the set.
            for _ in 0..MAX_COPY_DEPTH {
                let Some(r) = at.filter(|r| kept.insert(*r)) else { break };
                at = src.get(r).as_dict().and_then(|d| d.reference(b"Parent"));
            }
        }
    }
    kept
}

/// `import_pages`, also returning what was copied from where.
fn import_pages_mapped(
    dst: &mut Document,
    src: &Document,
    src_pages: &[usize],
    at: usize,
    conflicts: FieldConflicts,
    within: Option<Within<'_>>,
) -> Result<Imported, OrganizeError> {
    import_pages_mapped_bounded(dst, src, src_pages, at, conflicts, within, None)
}

/// [`import_pages_mapped`] with an optional cap on copied stream bytes.
fn import_pages_mapped_bounded(
    dst: &mut Document,
    src: &Document,
    src_pages: &[usize],
    at: usize,
    conflicts: FieldConflicts,
    within: Option<Within<'_>>,
    max_stream_bytes: Option<usize>,
) -> Result<Imported, OrganizeError> {
    let source: Vec<(ObjRef, crate::Owners)> = crate::PageWalk::new(src, pages_root(src)?).collect();
    if let Some(bad) = src_pages.iter().find(|i| **i >= source.len()) {
        return Err(OrganizeError::NoSuchPage(*bad));
    }
    let mut existing = walk(dst)?;
    let root = pages_root(dst)?;
    let had: HashSet<u32> = dst.object_numbers().into_iter().collect();
    // The copied widgets that were their own fields, each with the field it was split into.
    let mut split: HashMap<ObjRef, ObjRef> = HashMap::new();
    let mut copier = Copier::new(src, HashMap::new(), HashMap::new());
    if let Some(limit) = max_stream_bytes {
        copier.stream_budget = Some((limit, Rc::new(std::cell::Cell::new(0))));
    }
    if within.is_some() {
        copier.within = Some(Rc::new(source.iter().map(|(page, _)| *page).collect()));
    }
    // Allocate every destination page first, so destinations between copied pages resolve.
    // Inherited attributes are cloned only for the pages actually copied, not the entire tree.
    let targets: Vec<(ObjRef, ObjRef, Dict)> = src_pages
        .iter()
        .map(|&i| {
            let (page, owners) = &source[i];
            let new = match copier.pages.get(page) {
                Some(n) => *n, // the same page requested twice gets a second copy below
                None => dst.add(Object::Null),
            };
            copier.pages.insert(*page, new);
            (*page, new, crate::inherited_attrs(owners))
        })
        .collect();
    if src_pages.iter().collect::<HashSet<_>>().len() < source.len() {
        copier.kept = Some(Rc::new(fields_on(src, copier.pages.keys().copied())));
    }
    let mut annot_pages = HashMap::new();
    let mut new_pages = Vec::new();
    let mut done: HashMap<ObjRef, ObjRef> = HashMap::new();
    for (page, new, inherited) in targets {
        // A page listed twice: make a second, independent page object sharing resources, and
        // with copies of its own annotations (an annotation belongs to one page: its `/P`, its
        // popup, a widget's place). Destinations still map to the pages copied.
        let repeat = done.contains_key(&page);
        let new = if repeat { dst.add(Object::Null) } else { new };
        let mut own = repeat.then(|| {
            let mut c = Copier::new(src, HashMap::new(), copier.pages.clone());
            c.kept = copier.kept.clone();
            c.within = copier.within.clone();
            c.named_fields = copier.named_fields.clone();
            c.stream_budget = copier.stream_budget.clone();
            c
        });
        let src_dict = src.get(page).as_dict().cloned().unwrap_or_default();
        let resources = resources_with_ancestors(src, &src_dict);
        let mut d = Dict::new();
        for (k, v) in src_dict.iter() {
            if SKIP_ON_PAGE.contains(&k.as_slice()) || (k.as_slice() == b"Resources" && resources.is_some()) {
                continue;
            }
            if k.as_slice() == b"Annots" {
                let list = src.resolve(v).as_array().cloned().unwrap_or_default();
                let mut out = Vec::new();
                for a in list {
                    // On a repeated page a form field's widget becomes one more widget of the
                    // same field (copied already with the page's first copy): one field, one
                    // value, shown on both pages. Copying the field again would make two fields
                    // of one name, filled in separately.
                    let resolved = src.resolve(&a);
                    let field = resolved.as_dict().filter(|d| d.name(b"Subtype") == Some(b"Widget")).and_then(|d| d.reference(b"Parent"));
                    if repeat
                        && let Some(parent) = field
                        && let Some(copied) = copier.map.get(&parent).copied()
                    {
                        let r = dst.add(Object::Null);
                        let c = copier.copy_value(dst, &resolved, Some(r))?;
                        dst.set(r, c);
                        add_kid(dst, copied, r)?;
                        annot_pages.insert(r, new);
                        out.push(Object::Ref(r));
                        continue;
                    }
                    // A widget that is its own field (no parent to hang a second widget on): on
                    // its first copy it is split into a parent field and a widget child (#1810);
                    // every later copy of the page gets one more widget child of that field, so
                    // the pages no longer share one widget whose `/P` names only the last page.
                    let own_field = resolved.as_dict().is_some_and(|d| d.name(b"Subtype") == Some(b"Widget") && !d.contains(b"Parent"));
                    if own_field
                        && let Some(first) = a.as_ref().and_then(|r| copier.map.get(&r).copied())
                        && let Some(parent) = dst.get(first).as_dict().and_then(|d| d.reference(b"Parent"))
                    {
                        let r = dst.add(Object::Null);
                        let c = copier.copy_value(dst, &resolved, Some(r))?;
                        let Object::Dict(d) = c else { continue };
                        let (_, mut d) = field_and_widget(dst, &d);
                        d.set(b"Parent".to_vec(), Object::Ref(parent));
                        // The new widget is not a field root of its own.
                        copier.fields.retain(|f| *f != r);
                        dst.set(r, Object::Dict(d));
                        add_kid(dst, parent, r)?;
                        annot_pages.insert(r, new);
                        out.push(Object::Ref(r));
                        continue;
                    }
                    let annots = if own_field { &mut copier } else { own.as_mut().unwrap_or(&mut copier) };
                    // Direct (inline) annotation dictionaries become indirect objects, so every
                    // copied annotation can be fixed up the same way.
                    let r = match a {
                        Object::Ref(r) => annots.copy_ref(dst, r)?,
                        Object::Dict(_) => {
                            let r = dst.add(Object::Null);
                            let c = annots.copy_value(dst, &a, Some(r))?;
                            dst.set(r, c);
                            r
                        }
                        _ => continue,
                    };
                    if own_field && copier.fields.contains(&r) {
                        split_own_field(dst, &mut copier.fields, r);
                        if let Some(field) = dst.get(r).as_dict().and_then(|widget| widget.reference(b"Parent")) {
                            split.insert(r, field);
                        }
                    }
                    annot_pages.insert(r, new);
                    out.push(Object::Ref(r));
                }
                d.set(b"Annots".to_vec(), Object::Array(out));
                continue;
            }
            d.set(k.clone(), copier.copy_value(dst, v, None)?);
        }
        if let Some(r) = resources {
            let r = copier.copy_value(dst, &r, None)?;
            d.set(b"Resources".to_vec(), r);
        }
        for k in INHERITABLE {
            if !d.contains(k)
                && let Some(v) = inherited.get(k)
            {
                let v = copier.copy_value(dst, v, None)?;
                d.set(k.to_vec(), v);
            }
        }
        d.set(b"Type".to_vec(), Object::name("Page"));
        d.set(b"Parent".to_vec(), Object::Ref(root));
        dst.set(new, Object::Dict(d));
        // The repeat's own annotations are fixed up, its fields and layers registered, with the rest.
        if let Some(own) = own {
            copier.annots.extend(own.annots);
            copier.fields.extend(own.fields);
            copier.ocgs.extend(own.ocgs);
        }
        done.insert(page, new);
        new_pages.push(new);
    }
    copier.fix_annotations(dst, &annot_pages)?;
    // A copied action that lists a field which was its own widget names the widget's copy,
    // and the field is the parent that copy was given: the lists name that.
    if !split.is_empty() {
        fields::name_split_fields(dst, split.clone(), &added_objects(dst, &had));
    }
    // The names the destination's own fields have: a copy that keeps such a name is one field
    // with the one there (`FieldConflicts::Merge`), and has that field's place in the
    // calculation order. Read only where the source has an order to bring.
    let order = fields::calculation_order(src);
    let merged = match conflicts {
        FieldConflicts::Merge if !order.is_empty() => Some(fields::taken_names_before(dst)?),
        _ => None,
    };
    let renamed_fields = match conflicts {
        FieldConflicts::Rename => resolve_field_conflicts(dst, &copier.fields)?,
        FieldConflicts::Merge => Vec::new(),
    };
    // What the copied actions say of a field by its name, they say of the copy, whatever it
    // is called now. Only renamed copies have another name: the ones `Rename` gave a free
    // one, and the ones the caller renamed in `src` before the copy (`named`).
    let named = within.and_then(|within| within.named);
    if named.is_some() || !renamed_fields.is_empty() {
        let read;
        let was = match named {
            Some(named) => named,
            None => {
                read = fields::field_names(src);
                &read
            }
        };
        fields::rename_named_targets(dst, was, &copier.map, &added_objects(dst, &had));
    }
    register_fields(dst, &copier.fields)?;
    fields::carry_calculation_order(dst, &order, &copier.map, &split, merged.as_ref())?;
    register_layers(dst, src, &copier.ocgs)?;
    let at = at.min(existing.len());
    let inserted: Vec<(ObjRef, Dict)> = new_pages.iter().map(|r| (*r, Dict::new())).collect();
    existing.splice(at..at, inserted);
    rebuild(dst, &existing)?;
    // The new pages join the label range they land in, and the ranges after them move on.
    crate::labels::follow_pages(dst, crate::labels::PageChange::Inserted { at, count: new_pages.len() })?;
    Ok(Imported { pages: new_pages, page_map: copier.pages, objects: copier.map, renamed_fields })
}

/// A page's `/Resources` with the names that only its page-tree ancestors list, or `None` when
/// they add nothing to the dictionary it would have anyway (its own, or else its nearest
/// ancestor's). Readers (ours included) look a resource name up the page and then up the tree,
/// so a page that lists its font but inherits its images still shows them. A copy hangs from
/// another tree, so it must list them itself or it draws nothing of them (#1628). The page's
/// entry wins over an ancestor's, and a nearer ancestor's over a farther one's.
fn resources_with_ancestors(src: &Document, page: &Dict) -> Option<Object> {
    let mut merged = page.get(b"Resources").map(|r| src.dict(r).unwrap_or_default());
    let mut added = false;
    let mut seen = std::collections::HashSet::new();
    let mut parent = page.reference(b"Parent");
    // Bounded: a damaged tree's `/Parent` links can loop or run deep.
    while let Some(r) = parent
        && seen.insert(r)
        && seen.len() <= 256
    {
        let node = src.get(r);
        let Some(node) = node.as_dict() else { break };
        parent = node.reference(b"Parent");
        let Some(theirs) = node.get(b"Resources").and_then(|r| src.dict(r)) else { continue };
        let Some(mine) = merged.as_mut() else {
            merged = Some(theirs);
            continue;
        };
        for (category, entries) in theirs.iter() {
            match (mine.get(category).map(|c| src.dict(c)), src.dict(entries)) {
                (None, _) => {
                    mine.set(category.clone(), entries.clone());
                    added = true;
                }
                (Some(Some(mut names)), Some(entries)) => {
                    let before = names.len();
                    for (name, value) in entries.iter() {
                        if !names.contains(name) {
                            names.set(name.clone(), value.clone());
                        }
                    }
                    if names.len() > before {
                        mine.set(category.clone(), Object::Dict(names));
                        added = true;
                    }
                }
                // `/ProcSet` and the like: the page's own value stands.
                _ => {}
            }
        }
    }
    merged.filter(|_| added).map(Object::Dict)
}

/// Look up a named destination in the source (`/Dests` dictionary or `/Names /Dests` tree).
fn named_dest(src: &Document, name: &[u8]) -> Option<Object> {
    let catalog = src.get(src.root()?).as_dict().cloned()?;
    if let Some(dests) = catalog.get(b"Dests").map(|d| src.resolve(d))
        && let Some(v) = dests.as_dict().and_then(|d| d.get(name))
    {
        return Some(src.resolve(v).as_ref().clone());
    }
    let names = src.resolve(catalog.get(b"Names")?);
    let tree = names.as_dict()?.get(b"Dests")?.clone();
    name_tree_lookup(src, &tree, name, 0, &mut HashSet::new())
}

/// Name trees are read once per node: a node listed twice (or a cycle) is skipped.
fn name_tree_lookup(src: &Document, node: &Object, key: &[u8], depth: u8, seen: &mut HashSet<ObjRef>) -> Option<Object> {
    if depth > 32 || node.as_ref().is_some_and(|r| !seen.insert(r)) {
        return None;
    }
    #[cfg(test)]
    crate::work(1);
    let node = src.resolve(node);
    let d = node.as_dict()?;
    if let Some(names) = d.get(b"Names").map(|n| src.resolve(n)).and_then(|n| n.as_array().cloned()) {
        for pair in names.chunks(2) {
            if let [k, v] = pair
                && src.resolve(k).as_string().is_some_and(|s| s.bytes == key)
            {
                return Some(src.resolve(v).as_ref().clone());
            }
        }
    }
    let kids = d.get(b"Kids").map(|k| src.resolve(k)).and_then(|k| k.as_array().cloned()).unwrap_or_default();
    kids.iter().find_map(|k| name_tree_lookup(src, k, key, depth + 1, seen))
}

/// All (key, value) pairs of a name tree, in order, each node read once. What can't be read is
/// left out: use [`name_tree_read`] where the pairs are written back.
pub(crate) fn name_tree_entries(src: &Document, node: &Object, depth: u8, seen: &mut HashSet<ObjRef>, out: &mut Vec<(Vec<u8>, Object)>) {
    let _ = name_tree_read(src, node, depth, seen, out);
}

/// At most this much of a name tree is read into memory at once, counted as [`Work`] counts a
/// tree (a node, a pair, an entry of `/Kids`) and as [`Bytes`] counts what is copied.
///
/// Guard: the seen-set knows objects. A node written inside an array is read once for every
/// holder of that array, and an array of pairs may be given to many nodes, so without these a
/// small file asks for 2^32 visits or for its names copied once per node.
const MAX_NAME_TREE_READ_WORK: usize = 1 << 22;
const MAX_NAME_TREE_READ_BYTES: usize = 256 << 20;

/// [`name_tree_entries`], saying whether `out` got all the tree holds. It did not if a branch
/// lies deeper than the walk goes, a node is no dictionary, its `/Names` or `/Kids` is no
/// array, a key is no string (or has no value), or the tree is more than is read at once
/// ([`MAX_NAME_TREE_READ_WORK`], [`MAX_NAME_TREE_READ_BYTES`]): a tree written again from
/// `out` would then be without those, so whoever rewrites one must refuse to when this is
/// false. A node listed twice is read once, and a kid that isn't in the file holds nothing;
/// neither is a loss.
#[must_use]
pub(crate) fn name_tree_read(src: &Document, node: &Object, depth: u8, seen: &mut HashSet<ObjRef>, out: &mut Vec<(Vec<u8>, Object)>) -> bool {
    let mut left = (Work::new(MAX_NAME_TREE_READ_WORK), Bytes::new(MAX_NAME_TREE_READ_BYTES));
    name_tree_read_within(src, node, depth, seen, out, &mut left)
}

fn name_tree_read_within(
    src: &Document,
    node: &Object,
    depth: u8,
    seen: &mut HashSet<ObjRef>,
    out: &mut Vec<(Vec<u8>, Object)>,
    left: &mut (Work, Bytes),
) -> bool {
    // As deep as the edits of these trees go, which pair with this reader.
    if usize::from(depth) > pdfcraft_model::name_tree::MAX_DEPTH {
        return false;
    }
    if node.as_ref().is_some_and(|r| !seen.insert(r)) {
        return true;
    }
    #[cfg(test)]
    crate::work(1);
    // Looked at where it is: nothing is copied but the pairs that are kept, each counted first.
    let node = look(src, node);
    let Some(d) = node.as_dict() else { return matches!(&*node, Object::Null) };
    if left.0.node().is_err() {
        return false;
    }
    let mut whole = true;
    if let Some(names) = d.get(b"Names") {
        let names = look(src, names);
        match names.as_array() {
            Some(names) => {
                if left.0.pairs(names.len()).is_err() {
                    return false;
                }
                let (pairs, left_over) = names.as_chunks::<2>();
                whole &= left_over.is_empty();
                for [k, v] in pairs {
                    let key = look(src, k);
                    let Some(text) = key.as_string() else {
                        whole = false;
                        continue;
                    };
                    if left.1.object(&key).is_err() || left.1.object(v).is_err() {
                        return false;
                    }
                    out.push((text.bytes.clone(), v.clone()));
                }
            }
            None => whole &= matches!(&*names, Object::Null),
        }
    }
    if let Some(kids) = d.get(b"Kids") {
        let kids = look(src, kids);
        match kids.as_array() {
            Some(kids) => {
                if left.0.kids(kids.len()).is_err() {
                    return false;
                }
                for kid in kids {
                    whole &= name_tree_read_within(src, kid, depth + 1, seen, out, left);
                    if left.0.left() == 0 || left.1.left() == 0 {
                        return false;
                    }
                }
            }
            None => whole &= matches!(&*kids, Object::Null),
        }
    }
    whole
}

/// Register copied optional content groups in the destination's `/OCProperties`, keeping each
/// layer's default visibility from the source.
pub(crate) fn register_layers(dst: &mut Document, src: &Document, ocgs: &[(ObjRef, ObjRef)]) -> Result<(), OrganizeError> {
    if ocgs.is_empty() {
        return Ok(());
    }
    let src_config: Dict = src
        .root()
        .and_then(|r| src.get(r).as_dict().cloned())
        .and_then(|c| c.get(b"OCProperties").map(|o| src.resolve(o)))
        .and_then(|o| o.as_dict().and_then(|d| d.get(b"D")).map(|d| src.resolve(d)))
        .and_then(|d| d.as_dict().cloned())
        .unwrap_or_default();
    let src_list = |k: &[u8]| src_config.get(k).map(|v| src.resolve(v)).and_then(|v| v.as_array().cloned()).unwrap_or_default();
    let (src_on, src_off) = (src_list(b"ON"), src_list(b"OFF"));
    // With `/BaseState /OFF`, a layer is hidden unless `/ON` lists it (§8.11.4.3, Table 101).
    let base_off = src_config.get(b"BaseState").map(|b| src.resolve(b)).is_some_and(|b| b.as_name() == Some(b"OFF".as_slice()));
    let hidden = |r: &Object| src_off.contains(r) || (base_off && !src_on.contains(r));
    let root = dst.root().ok_or(OrganizeError::NoPageTree)?;
    let catalog = dst.get(root).as_dict().cloned().ok_or(OrganizeError::NoPageTree)?;
    let (props_ref, mut props) = match catalog.get(b"OCProperties") {
        Some(Object::Ref(r)) => (Some(*r), dst.get(*r).as_dict().cloned().unwrap_or_default()),
        Some(Object::Dict(d)) => (None, d.clone()),
        _ => (None, Dict::new()),
    };
    let list = |d: &Dict, k: &[u8], doc: &Document| d.get(k).map(|v| doc.resolve(v)).and_then(|v| v.as_array().cloned()).unwrap_or_default();
    let mut all = list(&props, b"OCGs", dst);
    let mut config = props.get(b"D").map(|d| dst.resolve(d)).and_then(|d| d.as_dict().cloned()).unwrap_or_default();
    let (mut on, mut off, mut order) = (list(&config, b"ON", dst), list(&config, b"OFF", dst), list(&config, b"Order", dst));
    for (from, to) in ocgs {
        let r = Object::Ref(*to);
        if all.contains(&r) {
            continue;
        }
        all.push(r.clone());
        order.push(r.clone());
        if hidden(&Object::Ref(*from)) { off.push(r) } else { on.push(r) }
    }
    props.set(b"OCGs".to_vec(), Object::Array(all));
    config.set(b"ON".to_vec(), Object::Array(on));
    config.set(b"OFF".to_vec(), Object::Array(off));
    config.set(b"Order".to_vec(), Object::Array(order));
    props.set(b"D".to_vec(), Object::Dict(config));
    match props_ref {
        Some(r) => dst.set(r, Object::Dict(props)),
        None => dst.update_dict(root, |c| c.set(b"OCProperties".to_vec(), Object::Dict(props)))?,
    }
    Ok(())
}

/// The objects `value` (of `src`) refers to, directly or through others, each once whatever the
/// cycles: what [`import_value`] copies. Refused past `max_objects` objects or `max_bytes` bytes
/// of stream data, with a message that says how much there is.
pub fn reachable(src: &Document, value: &Object, max_objects: usize, max_bytes: usize) -> Result<Vec<ObjRef>, OrganizeError> {
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    let mut bytes = 0usize;
    // The values still to look into: owned, or an object of `src`.
    let mut pending: Vec<std::sync::Arc<Object>> = vec![std::sync::Arc::new(value.clone())];
    while let Some(next) = pending.pop() {
        let mut refs = Vec::new();
        let mut inside: Vec<&Object> = vec![&next];
        while let Some(o) = inside.pop() {
            match o {
                Object::Ref(r) => refs.push(*r),
                Object::Array(a) => inside.extend(a.iter()),
                Object::Dict(d) => inside.extend(d.iter().map(|(_, v)| v)),
                Object::Stream(s) => {
                    bytes = bytes.saturating_add(s.raw.len());
                    inside.extend(s.dict.iter().map(|(_, v)| v));
                }
                _ => {}
            }
        }
        for r in refs {
            if seen.insert(r) {
                found.push(r);
                pending.push(src.get(r));
            }
        }
        if found.len() > max_objects || bytes > max_bytes {
            return Err(OrganizeError::Invalid(format!(
                "it uses more than {max_objects} objects or {} MB of fonts, images and other data; copy fewer objects at a time",
                max_bytes >> 20
            )));
        }
    }
    Ok(found)
}

/// Copy `value` from `src` into `dst` with every object it refers to, each once (cycles end), as
/// Insert Pages copies a page's resources; what equals an object already in `dst` (the same font
/// or image) is shared rather than stored twice. Returns `value` as `dst` refers to it. A chain
/// nested more than 256 levels deep is refused; [`reachable`] bounds the size first.
pub fn import_value(dst: &mut Document, src: &Document, value: &Object) -> Result<Object, OrganizeError> {
    let before: HashSet<u32> = dst.object_numbers().into_iter().collect();
    let mut copier = Copier::new(src, HashMap::new(), HashMap::new());
    let copied = copier.copy_value(dst, value, None)?;
    // Held in an array object while duplicates merge (an array is never a resource that merges
    // itself away), so the references in it follow them.
    let holder = dst.add(Object::Array(vec![copied]));
    let created = added_objects(dst, &before);
    crate::dedupe::dedupe_resources(dst, &created, true);
    let held = dst.get(holder).as_array().and_then(|a| a.first().cloned()).unwrap_or(Object::Null);
    dst.free(holder);
    Ok(held)
}

/// Page `page` of `src` as a form XObject in `dst` (its content and resources, no annotations),
/// for backgrounds and watermarks taken from a PDF. The form's `/BBox` is the page's crop box
/// and its `/Matrix` undoes the page rotation, so it draws upright as displayed. Returns the
/// form and its displayed size in points.
pub fn page_as_form(dst: &mut Document, src: &Document, page: usize) -> Result<(ObjRef, (f64, f64)), OrganizeError> {
    use pdfcraft_cos::Stream;
    let all = walk(src)?;
    // `walk` gives the inheritable attributes (resources, boxes, rotation); the content is
    // the page's own.
    let (pr, d) = all.get(page).cloned().ok_or(OrganizeError::NoSuchPage(page))?;
    let own = src.get(pr).as_dict().cloned().unwrap_or_default();
    let rect = |k: &[u8]| -> Option<[f64; 4]> {
        let a = src.resolve(d.get(k)?);
        let v: Vec<f64> = a.as_array()?.iter().filter_map(|x| src.resolve(x).as_f64()).collect();
        (v.len() == 4).then(|| [v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])])
    };
    let bbox = rect(b"CropBox").or_else(|| rect(b"MediaBox")).unwrap_or([0.0, 0.0, 612.0, 792.0]);
    let (w, h) = (bbox[2] - bbox[0], bbox[3] - bbox[1]);
    let rotate = d.get(b"Rotate").and_then(|r| src.resolve(r).as_int()).unwrap_or(0).rem_euclid(360);
    // Content: the page's streams, decoded and joined. Of a stream damaged partway, the copy draws
    // what decoded before the damage.
    let content = match own.get(b"Contents") {
        Some(c) => crate::prune::content_bytes(src, c).map_err(|e| OrganizeError::Invalid(format!("page {} content: {e}", page + 1)))?.0,
        None => Vec::new(),
    };
    let mut copier = Copier::new(src, HashMap::new(), HashMap::new());
    let resources = match d.get(b"Resources") {
        Some(r) => copier.copy_value(dst, r, None)?,
        None => Object::Dict(Dict::new()),
    };
    register_layers(dst, src, &copier.ocgs)?;
    let mut fd = Dict::new();
    fd.set(b"Type".to_vec(), Object::name("XObject"));
    fd.set(b"Subtype".to_vec(), Object::name("Form"));
    fd.set(b"BBox".to_vec(), Object::Array(bbox.iter().map(|v| Object::Real(*v)).collect()));
    // Map the crop box to (0, 0)–(w, h) as displayed (turning a rotated page upright).
    let m: [f64; 6] = match rotate {
        90 => [0.0, -1.0, 1.0, 0.0, -bbox[1], bbox[2]],
        180 => [-1.0, 0.0, 0.0, -1.0, bbox[2], bbox[3]],
        270 => [0.0, 1.0, -1.0, 0.0, bbox[3], -bbox[0]],
        _ => [1.0, 0.0, 0.0, 1.0, -bbox[0], -bbox[1]],
    };
    fd.set(b"Matrix".to_vec(), Object::Array(m.iter().map(|v| Object::Real(*v)).collect()));
    fd.set(b"Resources".to_vec(), resources);
    let r = dst.add(Object::Stream(Stream::flate(fd, &content)));
    let size = if rotate == 90 || rotate == 270 { (h, w) } else { (w, h) };
    Ok((r, size))
}
