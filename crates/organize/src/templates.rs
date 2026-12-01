//! Page templates (#1429): the name dictionary's `/Templates` tree names pages kept out of the
//! page tree, and its `/Pages` tree names visible pages (ISO 32000-2 §7.7.4, Table 32). Forms
//! show more pages from them through JavaScript: `Template.spawn` adds a copy of a template's
//! page, and `Template.hidden = false` moves the template's own page into the document.

use std::collections::HashSet;

use pdfcraft_cos::{Dict, Document, ObjRef, Object, PdfString};
use pdfcraft_model::name_tree::{self, NameTreeError};

use crate::{INHERITABLE, OrganizeError, page_count, rebuild, walk};

/// At most this many names are read from one tree: a form has a handful of templates.
const MAX_NAMES: usize = 4096;

/// Field levels followed up from a widget to its top-level field.
const MAX_FIELD_DEPTH: usize = 32;

/// A named page a form can add or show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Template {
    pub name: String,
    /// Kept out of the page tree (`/Templates`); a visible named page (`/Pages`) is not hidden.
    pub hidden: bool,
}

/// The document's templates: the hidden ones (`/Templates`), then the named visible pages
/// (`/Pages`), each in its tree's order.
pub fn templates(doc: &Document) -> Vec<Template> {
    let named = |tree: &[u8], hidden: bool| {
        entries(doc, tree).into_iter().filter(|(_, v)| v.as_ref().is_some()).map(move |(k, _)| Template { name: text(&k), hidden })
    };
    named(b"Templates", true).chain(named(b"Pages", false)).collect()
}

/// The page of a template: where it is among the document's pages, and what it measures as one.
#[derive(Clone, Debug, PartialEq)]
pub struct TemplatePage {
    /// Its 0-based place in the page tree, when it is there.
    pub at: Option<usize>,
    /// Its effective boxes as a page of the document: media, crop, bleed, trim, art. A page kept
    /// out of the tree is measured as it will be when shown or copied in ([`fallback_attributes`]).
    pub boxes: [[f64; 4]; 5],
    /// Its clockwise rotation: 0, 90, 180 or 270.
    pub rotation: i64,
}

/// The page of each of [`templates`]' templates, in the same order; `None` for a name whose
/// value is no page. This is what a script that shows, hides or copies a template's page needs
/// to know the pages it will have (`this.numPages`, `getPageBox`) before it ends.
pub fn template_pages(doc: &Document) -> Vec<Option<TemplatePage>> {
    let order = walk(doc).unwrap_or_default();
    let fallback = fallback_attributes(&order);
    let page = |value: &Object| {
        let page = value.as_ref().filter(|r| doc.get(*r).as_dict().is_some())?;
        let at = order.iter().position(|(r, _)| *r == page);
        let inherited = at.and_then(|at| order.get(at)).map_or(&fallback, |(_, inherited)| inherited);
        let own = doc.get(page);
        let rotate = own.as_dict().and_then(|d| d.get(b"Rotate")).or_else(|| inherited.get(b"Rotate"));
        // As `pdfcraft_model::Page::rotation` reads it: a turn that is no multiple of 90 is none.
        let rotation = rotate.and_then(|o| doc.resolve(o).as_int()).unwrap_or(0).rem_euclid(360);
        Some(TemplatePage { at, boxes: crate::boxes::effective_boxes(doc, page, inherited), rotation: if rotation % 90 == 0 { rotation } else { 0 } })
    };
    [&b"Templates"[..], b"Pages"].iter().flat_map(|tree| entries(doc, tree)).filter(|(_, v)| v.as_ref().is_some()).map(|(_, v)| page(&v)).collect()
}

/// Add a copy of template `name`'s page as page `at` (0-based, clamped to the end), as
/// JavaScript's `Template.spawn(at, rename, false)` does. With `rename`, the copy's fields are
/// put under `P<at>.<name>`, so they are fields of their own; without it, they are more widgets
/// of the template's fields and share their values. The copy's links and actions go where the
/// template's go, and one to the template's own page, by page or by name, goes to the copy,
/// as on a duplicated page. Returns where the page went.
pub fn spawn_template(doc: &mut Document, name: &str, at: usize, rename: bool) -> Result<usize, OrganizeError> {
    let page = template_page(doc, name)?;
    let at = at.min(page_count(doc)?);
    // The copy is made from a version of the document whose page tree ends with the template's
    // page, so the page importer copies it as any page: its content, resources and widgets,
    // with their fields registered in the form.
    let mut src = doc.clone();
    let mut order = walk(&src)?;
    let index = match order.iter().position(|(r, _)| *r == page) {
        Some(index) => index,
        None => {
            src.update_dict(page, |d| d.set(b"Type".to_vec(), Object::name("Page")))?;
            order.push((page, fallback_attributes(&order)));
            rebuild(&mut src, &order)?;
            order.len().saturating_sub(1)
        }
    };
    // The names the template's actions mean when they name a field by text, read before the
    // copy's fields get theirs.
    let named = rename.then(|| crate::import::field_names(&src));
    if rename {
        rename_fields(&mut src, page, &format!("P{at}"), name)?;
    }
    let before = crate::import::listed_fields(doc);
    // Renamed copies are fields of their own: a second copy spawned at the same page, whose
    // `P<at>` is taken, gets the first free `P<at>-1`… rather than a name the form already has.
    let conflicts = if rename { crate::import::FieldConflicts::Rename } else { crate::import::FieldConflicts::Merge };
    let had: HashSet<u32> = doc.object_numbers().into_iter().collect();
    let copied = crate::import::copy_pages_within(doc, &src, &[index], at, conflicts, named.as_ref())?.pages;
    if !rename && let Some(&copy) = copied.first() {
        let added = crate::import::added_objects(doc, &had);
        crate::import::share_fields_with_originals(doc, copy, &before, &added)?;
    }
    Ok(at)
}

/// Show (`hidden` false) or hide template `name`, as JavaScript's `Template.hidden` does. A
/// shown template's page goes at the end of the document and is named in `/Pages`; a hidden
/// one leaves the page tree, page and all, and is named in `/Templates` again. Showing a
/// visible page, or hiding a hidden one, changes nothing.
pub fn set_template_hidden(doc: &mut Document, name: &str, hidden: bool) -> Result<(), OrganizeError> {
    let (from, to): (&[u8], &[u8]) = if hidden { (b"Pages", b"Templates") } else { (b"Templates", b"Pages") };
    // Looked for among every entry, not the listing's first [`MAX_NAMES`].
    let (source, _) = all_entries(doc, from);
    let Some((_, value)) = source.iter().find(|(key, _)| text(key) == name) else {
        return if all_entries(doc, to).0.iter().any(|(key, _)| text(key) == name) {
            Ok(())
        } else {
            Err(OrganizeError::Invalid(format!("the document has no template named {name}")))
        };
    };
    let page = value.as_ref().ok_or_else(|| OrganizeError::Invalid(format!("template {name} is not a page")))?;
    let mut order = walk(doc)?;
    // Where the page left the page tree (0-based), when it is hidden.
    let mut removed = None;
    if hidden {
        let Some(at) = order.iter().position(|(r, _)| *r == page) else {
            return Err(OrganizeError::Invalid(format!("template {name} is not a page of the document")));
        };
        removed = Some(at);
        if order.len() == 1 {
            return Err(OrganizeError::WouldRemoveAllPages);
        }
        move_name(doc, name, from, to)?;
        // Out of the tree, the page no longer inherits: it keeps what it showed with.
        let (_, inherited) = order.remove(at);
        doc.update_dict(page, |d| {
            for k in INHERITABLE {
                if !d.contains(k)
                    && let Some(v) = inherited.get(k)
                {
                    d.set(k.to_vec(), v.clone());
                }
            }
            d.remove(b"Parent");
            d.set(b"Type".to_vec(), Object::name("Template"));
        })?;
    } else {
        if order.iter().any(|(r, _)| *r == page) {
            return Err(OrganizeError::Invalid(format!("template {name} is already a page of the document")));
        }
        move_name(doc, name, from, to)?;
        doc.update_dict(page, |d| d.set(b"Type".to_vec(), Object::name("Page")))?;
        let attributes = fallback_attributes(&order);
        order.push((page, attributes));
    }
    let shown = order.len().saturating_sub(1);
    rebuild(doc, &order)?;
    // The page labels are ranges of page indices: they move up with the pages after the one
    // that left, as when a page is deleted, and a range left without pages goes. Without this
    // every later page would take the label of the page before it. A shown page goes last and
    // joins the last range.
    let change = match removed {
        Some(at) => crate::labels::PageChange::Removed(&[at]),
        None => crate::labels::PageChange::Inserted { at: shown, count: 1 },
    };
    crate::labels::follow_pages(doc, change)
}

/// Move the pair naming template `name` from the name dictionary's tree `from` to its tree
/// `to`, both edited where they stand ([`name_tree`]): every other name, every node and every
/// key a node has stays, also in a part of a tree that can't be read. The pair goes into `to`
/// first, which is refused when that tree has no one place for it; then nothing is changed.
///
/// Guard: a name `to` already has for another page is not taken over. A document may name a
/// visible page and a hidden template alike; moving one would put its page under the other's
/// name, and the other page would lose its name (a hidden one could never be shown or copied
/// again). That is refused before either tree is changed.
fn move_name(doc: &mut Document, name: &str, from: &[u8], to: &[u8]) -> Result<(), OrganizeError> {
    let is = |key: &[u8]| text(key) == name;
    let Some((key, value)) = all_entries(doc, from).0.into_iter().find(|(key, _)| is(key)) else {
        return Err(OrganizeError::Invalid(format!("the document has no template named {name}")));
    };
    let doing = if to == b"Pages" { "shown" } else { "hidden" };
    let taken = || {
        let other = if to == b"Pages" { "a visible page" } else { "a hidden template" };
        OrganizeError::Invalid(format!(
            "the document also has {other} named {name}, which is a different page, so template {name} can't be {doing} without taking that name away; nothing was changed"
        ))
    };
    // Names are compared as text, as everywhere here: the same name written another way
    // (UTF-16) is the same name.
    let there: Vec<Object> = all_entries(doc, to).0.into_iter().filter(|(key, _)| is(key)).map(|(_, value)| value).collect();
    if there.iter().any(|other| *other != value) {
        return Err(taken());
    }
    // The destination already names this very page: only the source's pair is left to go.
    if there.is_empty() {
        name_tree::insert_new(doc, to, key, value).map_err(|e| match e {
            NameTreeError::Cos(e) => OrganizeError::Cos(e),
            NameTreeError::Shape(what) => {
                OrganizeError::Invalid(format!("the document's list of templates has {what}, so template {name} can't be shown or hidden"))
            }
            NameTreeError::Taken => taken(),
        })?;
    }
    name_tree::remove(doc, from, is)?;
    Ok(())
}

/// The page template `name` names, hidden or visible.
fn template_page(doc: &Document, name: &str) -> Result<ObjRef, OrganizeError> {
    [&b"Templates"[..], b"Pages"]
        .iter()
        .flat_map(|tree| entries(doc, tree))
        .find(|(key, _)| text(key) == name)
        .and_then(|(_, v)| v.as_ref())
        .filter(|r| doc.get(*r).as_dict().is_some())
        .ok_or_else(|| OrganizeError::Invalid(format!("the document has no template named {name}")))
}

/// What a page added to the tree inherits when it has no attributes of its own: those of the
/// first page, so a template written without a media box still has one.
fn fallback_attributes(order: &[(ObjRef, Dict)]) -> Dict {
    order.first().map(|(_, inherited)| inherited.clone()).unwrap_or_default()
}

/// Put the fields of the widgets on `page` under a new field `outer`, holding one named
/// `inner`: JavaScript's renaming of a spawned page's fields (`P1.Name.Field`).
fn rename_fields(doc: &mut Document, page: ObjRef, outer: &str, inner: &str) -> Result<(), OrganizeError> {
    let annots = doc.get(page).as_dict().and_then(|d| d.get(b"Annots").cloned()).map(|a| doc.resolve(&a).as_ref().clone());
    let mut tops: Vec<ObjRef> = Vec::new();
    for annot in annots.as_ref().and_then(Object::as_array).into_iter().flatten() {
        let Some(widget) = annot.as_ref() else { continue };
        if doc.get(widget).as_dict().is_none_or(|d| d.name(b"Subtype") != Some(b"Widget")) {
            continue;
        }
        if let Some(top) = top_field(doc, widget)
            && !tops.contains(&top)
        {
            tops.push(top);
        }
    }
    if tops.is_empty() {
        return Ok(());
    }
    let named = |t: &str| {
        let mut d = Dict::new();
        d.set(b"T".to_vec(), Object::String(PdfString::text(t)));
        d
    };
    let mut middle = named(inner);
    middle.set(b"Kids".to_vec(), Object::Array(tops.iter().map(|r| Object::Ref(*r)).collect()));
    let middle = doc.add(middle);
    let mut top = named(outer);
    top.set(b"Kids".to_vec(), Object::Array(vec![Object::Ref(middle)]));
    let top = doc.add(top);
    doc.update_dict(middle, |d| d.set(b"Parent".to_vec(), Object::Ref(top)))?;
    for field in tops {
        doc.update_dict(field, |d| d.set(b"Parent".to_vec(), Object::Ref(middle)))?;
    }
    Ok(())
}

/// The top-level field `widget` belongs to (itself, when it is its own field), following
/// `/Parent` at most [`MAX_FIELD_DEPTH`] levels and never through a node twice.
fn top_field(doc: &Document, widget: ObjRef) -> Option<ObjRef> {
    let mut node = widget;
    let mut seen = HashSet::new();
    for _ in 0..MAX_FIELD_DEPTH {
        if !seen.insert(node) {
            return None;
        }
        match doc.get(node).as_dict()?.reference(b"Parent") {
            Some(parent) => node = parent,
            None => return Some(node),
        }
    }
    None
}

/// The (key, value) pairs of the name dictionary's tree `key`, at most [`MAX_NAMES`] (for listing).
fn entries(doc: &Document, key: &[u8]) -> Vec<(Vec<u8>, Object)> {
    let (mut out, _) = all_entries(doc, key);
    out.truncate(MAX_NAMES);
    out
}

/// Every (key, value) pair of the name dictionary's tree `key` that can be read, and whether
/// those are all it holds ([`crate::import::name_tree_read`]). The walk is bounded by the tree reader's depth limit and seen-set; the entries are
/// already in memory.
fn all_entries(doc: &Document, key: &[u8]) -> (Vec<(Vec<u8>, Object)>, bool) {
    let Some(tree) = names(doc).and_then(|n| n.get(key).cloned()) else { return (Vec::new(), true) };
    let mut out = Vec::new();
    let whole = crate::import::name_tree_read(doc, &tree, 0, &mut HashSet::new(), &mut out);
    (out, whole)
}

/// The catalog's name dictionary.
fn names(doc: &Document) -> Option<Dict> {
    let catalog = doc.get(doc.root()?).as_dict()?.clone();
    doc.resolve(catalog.get(b"Names")?).as_dict().cloned()
}

/// A tree key as text (keys are PDF text strings).
fn text(key: &[u8]) -> String {
    PdfString::literal(key.to_vec()).to_text()
}

#[cfg(test)]
mod tests;
