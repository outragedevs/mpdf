//! Page templates (#1429): the name dictionary's `/Templates` tree names pages kept out of the
//! page tree, and its `/Pages` tree names visible pages (ISO 32000-2 §7.7.4, Table 32). Forms
//! show more pages from them through JavaScript: `Template.spawn` adds a copy of a template's
//! page, and `Template.hidden = false` moves the template's own page into the document.

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use pdfcraft_cos::{Dict, Document, ObjRef, Object, PdfString};
use pdfcraft_model::name_tree::{self, NameTreeError};
use pdfcraft_model::number_tree::{Work, look};

use crate::{INHERITABLE, OrganizeError, page_count, rebuild, walk};

/// At most this many names are listed from one tree: a form has a handful of templates. It is
/// also how many names one page may have in a tree for the page to be shown or hidden.
const MAX_NAMES: usize = 4096;

/// At most this many bytes of names are copied out of one tree for a listing.
const MAX_LISTED_NAME_BYTES: usize = 1 << 20;

/// How much of one tree is gone through to list it or to find a name in it, counted as
/// [`Work`] counts: a node, a pair, an entry of `/Kids`.
///
/// Guard: a node written in an array (not an object of its own) is come by once for every
/// holder of that array, and an array may be its own nodes' `/Kids`. The seen-set does not see
/// such nodes, and the depth limit alone lets a small file ask for 2^32 visits.
const MAX_TREE_WORK: usize = 1 << 21;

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
    let named = |tree: &[u8], hidden: bool| entries(doc, tree).into_iter().map(move |(k, _)| Template { name: text(&k), hidden });
    named(b"Templates", true).chain(named(b"Pages", false)).collect()
}

/// The page of a template: where it is among the document's pages, and what it measures as one.
#[derive(Clone, Debug, PartialEq)]
pub struct TemplatePage {
    /// The page itself: names with the same page are shown and hidden together.
    pub page: ObjRef,
    /// Its 0-based place in the page tree, when it is there.
    pub at: Option<usize>,
    /// The boxes it has, or inherits where it stands: media, crop, bleed, trim, art. A page kept
    /// out of the tree has its own only; without a media box it takes the first page's when it
    /// is shown or copied in ([`fallback_attributes`]).
    pub written: [Option<[f64; 4]>; 5],
    /// Its clockwise rotation: 0, 90, 180 or 270.
    pub rotation: i64,
}

/// The page of each of [`templates`]' templates, in the same order; `None` for a name whose
/// value is no page. This is what a script that shows, hides or copies a template's page needs
/// to know the pages it will have (`this.numPages`, `getPageBox`) before it ends.
pub fn template_pages(doc: &Document) -> Vec<Option<TemplatePage>> {
    let order = walk(doc).unwrap_or_default();
    let none = Dict::new();
    // Where each page is: looked up once for each name, whatever the pages are.
    let mut places: HashMap<ObjRef, usize> = HashMap::with_capacity(order.len());
    for (at, (page, _)) in order.iter().enumerate() {
        places.entry(*page).or_insert(at);
    }
    let page = |page: ObjRef| {
        doc.get(page).as_dict()?;
        let at = places.get(&page).copied();
        let inherited = at.and_then(|at| order.get(at)).map_or(&none, |(_, inherited)| inherited);
        let own = doc.get(page);
        let rotate = own.as_dict().and_then(|d| d.get(b"Rotate")).or_else(|| inherited.get(b"Rotate"));
        // As `pdfcraft_model::Page::rotation` reads it: a turn that is no multiple of 90 is none.
        let rotation = rotate.and_then(|o| look(doc, o).as_int()).unwrap_or(0).rem_euclid(360);
        Some(TemplatePage {
            page,
            at,
            written: crate::boxes::written_boxes(doc, page, inherited),
            rotation: if rotation % 90 == 0 { rotation } else { 0 },
        })
    };
    [&b"Templates"[..], b"Pages"].iter().flat_map(|tree| entries(doc, tree)).map(|(_, v)| page(v)).collect()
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
///
/// A page may have more names than one in a tree, and every one of them moves with it: a name
/// left behind in `/Pages` would name a page that is no page any more, and one left in
/// `/Templates` a template that is in the document already. All of it is one change: when a
/// name can't move (the other tree has it for another page, or has no one place for it), or
/// the pages can't be written, the document is as it was.
pub fn set_template_hidden(doc: &mut Document, name: &str, hidden: bool) -> Result<(), OrganizeError> {
    // Worked out on a copy, which stands for the document only when all of it went through.
    let mut with = doc.clone();
    if set_hidden(&mut with, name, hidden)? {
        *doc = with;
    }
    Ok(())
}

/// [`set_template_hidden`] on a document that is thrown away when this fails. Whether
/// anything changed.
fn set_hidden(doc: &mut Document, name: &str, hidden: bool) -> Result<bool, OrganizeError> {
    let (from, to): (&[u8], &[u8]) = if hidden { (b"Pages", b"Templates") } else { (b"Templates", b"Pages") };
    let is = |key: &[u8]| text(key) == name;
    let too_large = || {
        OrganizeError::Invalid(format!(
            "the document's list of templates is too large to go through (more than {MAX_TREE_WORK} entries), so template {name} can't be shown or hidden"
        ))
    };
    // Looked for among every entry, not the listing's first [`MAX_NAMES`].
    let page = match find_pair(doc, from, &mut |key, value| is(key).then(|| value.as_ref())) {
        Found::Yes(page) => page.ok_or_else(|| OrganizeError::Invalid(format!("template {name} is not a page")))?,
        Found::CutShort => return Err(too_large()),
        Found::No => {
            return match find_pair(doc, to, &mut |key, _| is(key).then_some(())) {
                Found::Yes(()) => Ok(false),
                Found::CutShort => Err(too_large()),
                Found::No => Err(OrganizeError::Invalid(format!("the document has no template named {name}"))),
            };
        }
    };
    let mut order = walk(doc)?;
    let at = order.iter().position(|(r, _)| *r == page);
    if hidden {
        if at.is_none() {
            return Err(OrganizeError::Invalid(format!("template {name} is not a page of the document")));
        }
        if order.len() == 1 {
            return Err(OrganizeError::WouldRemoveAllPages);
        }
    } else if at.is_some() {
        return Err(OrganizeError::Invalid(format!("template {name} is already a page of the document")));
    }
    move_names(doc, name, page, from, to, &too_large)?;
    // Where the page left the page tree (0-based), when it is hidden.
    let removed = at.filter(|_| hidden);
    if let Some(at) = removed {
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
    crate::labels::follow_pages(doc, change)?;
    Ok(true)
}

/// Move every pair that names `page` from the name dictionary's tree `from` to its tree `to`
/// (template `name` is one of them), both edited where they stand ([`name_tree`]): every other
/// name, every node and every key a node has stays, also in a part of a tree that can't be
/// read. Everything is checked before either tree changes; the pairs then go into `to` first,
/// which is refused when that tree has no one place for one of them. The caller works on a
/// copy of the document, and drops it then.
///
/// Guard: all the names of the page move, not the one that was asked for. A page with two
/// names of which one moved would be named in both trees: a hidden page still listed as a
/// visible one, which no reader finds among the pages.
///
/// Guard: a name `to` already has for another page is not taken over. A document may name a
/// visible page and a hidden template alike; moving one would put its page under the other's
/// name, and the other page would lose its name (a hidden one could never be shown or copied
/// again). That is refused before either tree is changed.
fn move_names(
    doc: &mut Document,
    name: &str,
    page: ObjRef,
    from: &[u8],
    to: &[u8],
    too_large: &dyn Fn() -> OrganizeError,
) -> Result<(), OrganizeError> {
    let doing = if to == b"Pages" { "shown" } else { "hidden" };
    let taken = |alias: &str| {
        let other = if to == b"Pages" { "a visible page" } else { "a hidden template" };
        OrganizeError::Invalid(format!(
            "the document also has {other} named {alias}, which is a different page, so template {name} can't be {doing} without taking that name away; nothing was changed"
        ))
    };
    // The names `from` has for the page, as written and as text. Names are compared as text,
    // as everywhere here: the same name written another way (UTF-16) is the same name.
    let mut aliases: Vec<(Vec<u8>, String)> = Vec::new();
    let mut left = MAX_LISTED_NAME_BYTES;
    let all = find_pair(doc, from, &mut |key, value| {
        if value.as_ref() != Some(page) {
            return None;
        }
        // Counted before the name is copied.
        left = left.checked_sub(key.len()).filter(|_| aliases.len() < MAX_NAMES)?;
        aliases.push((key.to_vec(), text(key)));
        None::<()>
    });
    match all {
        Found::No => {}
        Found::CutShort => return Err(too_large()),
        Found::Yes(()) => {}
    }
    // One more name than is carried: found by asking once more, without copying any.
    let mut names = 0usize;
    let mut bytes = 0usize;
    let over = find_pair(doc, from, &mut |key, value| {
        if value.as_ref() == Some(page) {
            names = names.saturating_add(1);
            bytes = bytes.saturating_add(key.len());
        }
        (names > MAX_NAMES || bytes > MAX_LISTED_NAME_BYTES).then_some(())
    });
    if matches!(over, Found::Yes(())) {
        return Err(OrganizeError::Invalid(format!(
            "the page of template {name} has more than {MAX_NAMES} names (or more than 1 MiB of them), which is more than can be moved at once, so it can't be {doing}; nothing was changed"
        )));
    }
    // What `to` has under those names: for another page it is a clash, for this page the
    // name is there already and only `from`'s pair is left to go.
    let wanted: HashSet<&str> = aliases.iter().map(|(_, alias)| alias.as_str()).collect();
    let mut there: HashSet<String> = HashSet::new();
    let clash = find_pair(doc, to, &mut |key, value| {
        let alias = text(key);
        if !wanted.contains(alias.as_str()) {
            return None;
        }
        if value.as_ref() != Some(page) {
            return Some(alias);
        }
        there.insert(alias);
        None
    });
    match clash {
        Found::Yes(alias) => return Err(taken(&alias)),
        Found::CutShort => return Err(too_large()),
        Found::No => {}
    }
    drop(wanted);
    for (key, alias) in aliases {
        // A name written twice (in two spellings, say) goes in once.
        if !there.insert(alias.clone()) {
            continue;
        }
        name_tree::insert_new(doc, to, key, Object::Ref(page)).map_err(|e| match e {
            NameTreeError::Cos(e) => OrganizeError::Cos(e),
            NameTreeError::Shape(what) => {
                OrganizeError::Invalid(format!("the document's list of templates has {what}, so template {name} can't be shown or hidden"))
            }
            NameTreeError::Taken => taken(&alias),
        })?;
    }
    name_tree::remove_all(doc, from, |_, value| value.as_ref() == Some(page))?;
    Ok(())
}

/// The page template `name` names, hidden or visible: looked for among every entry, not the
/// listing's first [`MAX_NAMES`].
fn template_page(doc: &Document, name: &str) -> Result<ObjRef, OrganizeError> {
    [&b"Templates"[..], b"Pages"]
        .iter()
        .find_map(|tree| match find_pair(doc, tree, &mut |key, value| (text(key) == name).then(|| value.as_ref())) {
            Found::Yes(page) => Some(page),
            Found::No | Found::CutShort => None,
        })
        .flatten()
        .filter(|r| doc.get(*r).as_dict().is_some())
        .ok_or_else(|| OrganizeError::Invalid(format!("the document has no template named {name}")))
}

/// What a page added to the tree takes when it has none of its own: the media box and the
/// resources of the first page, so a template written without a media box still has one.
///
/// Guard: not the first page's rotation or crop box. A page without them is not turned and not
/// cropped, and a page kept out of the tree inherits nothing: a page that was hidden came back
/// turned, or cropped, when the first page was.
fn fallback_attributes(order: &[(ObjRef, Dict)]) -> Dict {
    let mut attributes = Dict::new();
    if let Some((_, first)) = order.first() {
        for k in [&b"Resources"[..], b"MediaBox"] {
            if let Some(v) = first.get(k) {
                attributes.set(k.to_vec(), v.clone());
            }
        }
    }
    attributes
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

/// The names of the name dictionary's tree `key` that name an object, each with that object,
/// in tree order (for listing): at most [`MAX_NAMES`] of them and [`MAX_LISTED_NAME_BYTES`] of
/// names. The walk ends there: what the tree holds past that is neither gone through nor
/// copied.
fn entries(doc: &Document, key: &[u8]) -> Vec<(Vec<u8>, ObjRef)> {
    let mut out: Vec<(Vec<u8>, ObjRef)> = Vec::new();
    let mut left = MAX_LISTED_NAME_BYTES;
    let _ = find_pair(doc, key, &mut |name, value| {
        let object = value.as_ref()?;
        // Counted before the name is copied; the listing ends with the first that is too much.
        let Some(rest) = left.checked_sub(name.len()).filter(|_| out.len() < MAX_NAMES) else { return Some(()) };
        left = rest;
        #[cfg(test)]
        crate::work(1);
        out.push((name.to_vec(), object));
        None
    });
    out
}

/// What [`find_pair`] came to.
enum Found<T> {
    Yes(T),
    /// Every pair that can be read was offered.
    No,
    /// The tree is more than is gone through ([`MAX_TREE_WORK`]): some pairs were not offered.
    CutShort,
}

/// Offer the pairs of the name dictionary's tree `tree` to `visit` in tree order, each key
/// with its value as written, until it answers. Nothing of the tree is copied: a listing
/// copies what it keeps, and a search copies nothing. A part that can't be read (deeper than
/// [`name_tree::MAX_DEPTH`], no dictionary, no array, a key that is no string) is passed over,
/// and a node is read once however often it is listed.
fn find_pair<T>(doc: &Document, tree: &[u8], visit: &mut dyn FnMut(&[u8], &Object) -> Option<T>) -> Found<T> {
    let Some(root) = doc.root() else { return Found::No };
    let catalog = doc.get(root);
    let Some(names) = catalog.as_dict().and_then(|c| c.get(b"Names")) else { return Found::No };
    let names = look(doc, names);
    let Some(slot) = names.as_dict().and_then(|n| n.get(tree)) else { return Found::No };
    let mut work = Work::new(MAX_TREE_WORK);
    match pair_under(doc, slot, 0, &mut work, &mut HashSet::new(), visit) {
        ControlFlow::Continue(()) => Found::No,
        ControlFlow::Break(Some(found)) => Found::Yes(found),
        ControlFlow::Break(None) => Found::CutShort,
    }
}

/// [`find_pair`] for the node `node` at `depth`. Breaks with what `visit` answered, or with
/// nothing when `work` is used up.
fn pair_under<T>(
    doc: &Document,
    node: &Object,
    depth: usize,
    work: &mut Work,
    seen: &mut HashSet<ObjRef>,
    visit: &mut dyn FnMut(&[u8], &Object) -> Option<T>,
) -> ControlFlow<Option<T>> {
    if depth > name_tree::MAX_DEPTH || node.as_ref().is_some_and(|r| !seen.insert(r)) {
        return ControlFlow::Continue(());
    }
    let node = look(doc, node);
    let Some(d) = node.as_dict() else { return ControlFlow::Continue(()) };
    let spend = |spent: Result<(), pdfcraft_model::number_tree::TooLarge>| match spent {
        Ok(()) => ControlFlow::Continue(()),
        Err(_) => ControlFlow::Break(None),
    };
    spend(work.node())?;
    if let Some(names) = d.get(b"Names") {
        let names = look(doc, names);
        if let Some(names) = names.as_array() {
            spend(work.pairs(names.len()))?;
            for [key, value] in names.as_chunks::<2>().0 {
                let key = look(doc, key);
                if let Some(key) = key.as_string()
                    && let Some(found) = visit(&key.bytes, value)
                {
                    return ControlFlow::Break(Some(found));
                }
            }
        }
    }
    if let Some(kids) = d.get(b"Kids") {
        let kids = look(doc, kids);
        if let Some(kids) = kids.as_array() {
            spend(work.kids(kids.len()))?;
            for kid in kids {
                pair_under(doc, kid, depth.saturating_add(1), work, seen, visit)?;
            }
        }
    }
    ControlFlow::Continue(())
}

/// Every (key, value) pair of the name dictionary's tree `key` that can be read, and whether
/// those are all it holds ([`crate::import::name_tree_read`]): what the tests count the trees
/// with.
#[cfg(test)]
fn all_entries(doc: &Document, key: &[u8]) -> (Vec<(Vec<u8>, Object)>, bool) {
    let Some(tree) = names(doc).and_then(|n| n.get(key).cloned()) else { return (Vec::new(), true) };
    let mut out = Vec::new();
    let whole = crate::import::name_tree_read(doc, &tree, 0, &mut HashSet::new(), &mut out);
    (out, whole)
}

/// The catalog's name dictionary.
#[cfg(test)]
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
