use super::copy::WIDGET_KEYS;
use super::{Dict, Document, HashMap, HashSet, ObjRef, Object, OrganizeError, walk};

/// Rename the top-level fields about to be registered in `dst` whose fully-qualified names
/// (`parent.T.child`) are already taken, so each imported field stays its own field instead of
/// blurring into the destination's field of the same name (fields of one fully-qualified name
/// are one field). A colliding node's own `/T` becomes the first free `Name-1`, `Name-2`…
/// variant, so everything below it keeps its place in the tree. Returns what was renamed
/// (old fully-qualified name → new one), in order.
pub(super) fn resolve_field_conflicts(dst: &mut Document, fields: &[ObjRef]) -> Result<Vec<(String, String)>, OrganizeError> {
    let mut taken = taken_field_names(dst)?;
    let planned = plan_renames(dst, fields, &mut taken);
    let mut renamed = Vec::new();
    for (node, new_t, old, new) in planned {
        dst.update_dict(node, |d| d.set(b"T".to_vec(), Object::String(pdfcraft_cos::PdfString::text(&new_t))))?;
        renamed.push((old, new));
    }
    Ok(renamed)
}

/// What importing `src` into `dst` would rename, computed without changing either document:
/// each fully-qualified name of `src`'s fields that `dst` already uses (or that an earlier
/// field of `src` itself uses) is renamed to the first free variant, exactly as the import
/// would. Unreadable structure previews as nothing: the import itself will say why it failed.
pub fn field_name_conflicts(dst: &Document, src: &Document) -> Vec<(String, String)> {
    let Ok(mut taken) = taken_field_names(dst) else { return Vec::new() };
    let Ok(roots) = field_roots(src) else { return Vec::new() };
    plan_renames(src, &roots, &mut taken).into_iter().map(|(_, _, old, new)| (old, new)).collect()
}

/// What combining `sources`, in order, would rename in each one: the whole list is simulated
/// with the same first-free-variant rule the combine uses, so a later file's preview sees the
/// earlier files' renames. Unreadable structure previews as nothing (the combine itself will
/// say why it fails); non-colliding names still count as taken for the files after them.
pub fn combine_field_conflicts(sources: &[&Document]) -> Vec<Vec<(String, String)>> {
    let mut taken = std::collections::HashSet::new();
    sources
        .iter()
        .map(|src| match field_roots(src) {
            Ok(roots) => plan_renames(src, &roots, &mut taken).into_iter().map(|(_, _, old, new)| (old, new)).collect(),
            Err(_) => Vec::new(),
        })
        .collect()
}

/// Walk field trees `roots` in `doc` and plan the renames that would keep every name separate
/// from `taken`: each node's fully-qualified name joins `taken` (so a later field of the same
/// import collides with an earlier one), and a node already taken is renamed to the first free
/// variant of its own `/T`. Names are compared and renamed as decoded text, not as stored
/// bytes, so one name written in two encodings (PDFDocEncoding, UTF-16BE) is one name.
/// Read-only: returns (node, new `/T`, old name, new name). Cycle- and depth-safe.
fn plan_renames(doc: &Document, roots: &[ObjRef], taken: &mut std::collections::HashSet<String>) -> Vec<(ObjRef, String, String, String)> {
    let mut reserved = std::collections::HashSet::new();
    let mut seen = std::collections::HashSet::new();
    for &root in roots {
        collect_names(doc, root, "", &mut seen, 0, &mut reserved);
    }
    let mut planned = Vec::new();
    let mut walk = RenameWalk { reserved, ..RenameWalk::default() };
    for &root in roots {
        plan_renames_under(doc, root, "", taken, &mut walk, 0, &mut planned);
    }
    planned
}

/// What one [`plan_renames`] call remembers: the nodes it visited, the incoming tree's own
/// names (so an earlier rename does not steal a later sibling's name), and for each colliding
/// name the suffix to try next.
#[derive(Default)]
struct RenameWalk {
    seen: HashSet<ObjRef>,
    reserved: HashSet<String>,
    next: HashMap<String, u32>,
}

/// One node of [`plan_renames`].
fn plan_renames_under(
    doc: &Document,
    node: ObjRef,
    prefix: &str,
    taken: &mut std::collections::HashSet<String>,
    walk: &mut RenameWalk,
    depth: u8,
    planned: &mut Vec<(ObjRef, String, String, String)>,
) {
    if depth > 32 || !walk.seen.insert(node) {
        return;
    }
    let Some(d) = doc.get(node).as_dict().cloned() else { return };
    let mut name = d.get(b"T").and_then(|t| doc.resolve(t).as_string().map(|s| s.to_text())).unwrap_or_default();
    if !name.is_empty() {
        let fqn = qualified(prefix, &name);
        if taken.contains(&fqn) {
            // `taken` only grows, so every suffix below the last one handed out for this name is
            // still taken: resume there instead of at 1.
            let mut n = walk.next.get(&fqn).copied().unwrap_or(1);
            let mut variant;
            let mut candidate;
            while {
                #[cfg(test)]
                crate::work(1);
                variant = format!("{name}-{n}");
                candidate = qualified(prefix, &variant);
                taken.contains(&candidate) || walk.reserved.contains(&candidate)
            } {
                n = n.saturating_add(1);
            }
            walk.next.insert(fqn.clone(), n.saturating_add(1));
            planned.push((node, variant.clone(), fqn, candidate.clone()));
            taken.insert(candidate);
            name = variant;
        } else {
            taken.insert(fqn);
        }
    }
    let prefix = qualified_optional(prefix, &name);
    let kids = d.get(b"Kids").map(|k| doc.resolve(k)).and_then(|k| k.as_array().cloned()).unwrap_or_default();
    for kid in kids.iter().filter_map(|k| k.as_ref()) {
        plan_renames_under(doc, kid, &prefix, taken, walk, depth + 1, planned);
    }
}

/// The field names in use in `dst`: every name in its form, and every name hanging only off a
/// page's widgets — a field the form never lists still owns its name.
fn taken_field_names(dst: &Document) -> Result<std::collections::HashSet<String>, OrganizeError> {
    let mut taken = std::collections::HashSet::new();
    let mut seen = std::collections::HashSet::new();
    for root in field_roots(dst)? {
        collect_names(dst, root, "", &mut seen, 0, &mut taken);
    }
    Ok(taken)
}

/// A document's field trees, wherever they are rooted: the `/AcroForm /Fields` entries, and
/// the fields behind widgets on pages (climbed to their root, for forms that never registered
/// them).
fn field_roots(doc: &Document) -> Result<Vec<ObjRef>, OrganizeError> {
    let mut roots: Vec<ObjRef> = doc
        .root()
        .and_then(|r| doc.get(r).as_dict().cloned())
        .and_then(|c| c.get(b"AcroForm").map(|f| doc.resolve(f)))
        .and_then(|f| f.as_dict().cloned())
        .and_then(|f| f.get(b"Fields").map(|l| doc.resolve(l)))
        .and_then(|l| l.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|f| f.as_ref())
        .collect();
    for (page, _) in walk(doc)? {
        let Some(d) = doc.get(page).as_dict().cloned() else { continue };
        let annots = d.get(b"Annots").map(|a| doc.resolve(a)).and_then(|a| a.as_array().cloned()).unwrap_or_default();
        for a in annots.iter() {
            let Some(w) = doc.resolve(a).as_dict().cloned() else { continue };
            if w.get(b"Subtype").map(|s| doc.resolve(s)).as_deref().and_then(Object::as_name) != Some(b"Widget") {
                continue;
            }
            // Walk up to the field the widget belongs to, however deep it sits; a widget that
            // is its own field is its own root.
            let Some(mut root) = a.as_ref() else { continue };
            let mut up = 0;
            let mut visited = HashSet::from([root]);
            while let Some(parent) = doc.get(root).as_dict().and_then(|p| p.reference(b"Parent")) {
                if up >= 32 || !visited.insert(parent) || doc.get(parent).as_dict().is_none() {
                    break;
                }
                root = parent;
                up += 1;
            }
            roots.push(root);
        }
    }
    Ok(roots)
}

/// Record the fully-qualified names of one field tree. Cycle- and depth-safe.
fn collect_names(
    dst: &Document,
    node: ObjRef,
    prefix: &str,
    seen: &mut std::collections::HashSet<ObjRef>,
    depth: u8,
    out: &mut std::collections::HashSet<String>,
) {
    if depth > 32 || !seen.insert(node) {
        return;
    }
    let Some(d) = dst.get(node).as_dict().cloned() else { return };
    let name = d.get(b"T").and_then(|t| dst.resolve(t).as_string().map(|s| s.to_text())).unwrap_or_default();
    let prefix = qualified_optional(prefix, &name);
    if !name.is_empty() {
        out.insert(prefix.clone());
    }
    let kids = d.get(b"Kids").map(|k| dst.resolve(k)).and_then(|k| k.as_array().cloned()).unwrap_or_default();
    for kid in kids.iter().filter_map(|k| k.as_ref()) {
        collect_names(dst, kid, &prefix, seen, depth + 1, out);
    }
}

/// `prefix.name`, or `name` at the top level.
fn qualified(prefix: &str, name: &str) -> String {
    if prefix.is_empty() { name.to_string() } else { format!("{prefix}.{name}") }
}

/// The prefix a node's children hang under: its own name, when it has one.
fn qualified_optional(prefix: &str, name: &str) -> String {
    if name.is_empty() { prefix.to_string() } else { qualified(prefix, name) }
}

/// Add `kid` to `field`'s `/Kids`, in the array object itself when `/Kids` is one, so the field
/// keeps its other widgets.
pub(super) fn add_kid(dst: &mut Document, field: ObjRef, kid: ObjRef) -> Result<(), OrganizeError> {
    match dst.get(field).as_dict().and_then(|f| f.get(b"Kids").cloned()) {
        Some(Object::Ref(list)) => {
            let mut kids = dst.get(list).as_array().cloned().unwrap_or_default();
            kids.push(Object::Ref(kid));
            dst.set(list, Object::Array(kids));
        }
        _ => dst.update_dict(field, |f| {
            let mut kids = f.get(b"Kids").and_then(|k| k.as_array()).cloned().unwrap_or_default();
            kids.push(Object::Ref(kid));
            f.set(b"Kids".to_vec(), Object::Array(kids));
        })?,
    }
    Ok(())
}

/// Take `kid` out of field `field`'s `/Kids` (direct or held in an array object of its own).
fn remove_kid(dst: &mut Document, field: ObjRef, kid: ObjRef) -> Result<(), OrganizeError> {
    match dst.get(field).as_dict().and_then(|f| f.get(b"Kids").cloned()) {
        // Only an array is rewritten: `/Kids` pointing at anything else (a font, in a hostile
        // file) is left as it is rather than overwritten.
        Some(Object::Ref(list)) => {
            if let Some(mut kids) = dst.get(list).as_array().cloned() {
                kids.retain(|k| k.as_ref() != Some(kid));
                dst.set(list, Object::Array(kids));
            }
        }
        Some(Object::Array(mut kids)) => {
            kids.retain(|k| k.as_ref() != Some(kid));
            dst.update_dict(field, |f| f.set(b"Kids".to_vec(), Object::Array(kids)))?;
        }
        _ => {}
    }
    Ok(())
}

/// PdfCraft patch (#1810): split a widget that doubles as its own field into a parent field
/// holding the field keys (name, value, flags…) and a widget child holding the annotation keys
/// (rectangle, appearance, page). The parent takes the widget's place among the top-level fields;
/// later copies of the page add widget children of it, so every page has its own widget and the
/// field stays one.
pub(super) fn split_own_field(dst: &mut Document, fields: &mut [ObjRef], widget: ObjRef) {
    let Some(d) = dst.get(widget).as_dict().cloned() else { return };
    let (mut field, mut child) = field_and_widget(dst, &d);
    let parent = dst.add(Object::Null);
    field.set(b"Kids".to_vec(), Object::Array(vec![Object::Ref(widget)]));
    child.set(b"Parent".to_vec(), Object::Ref(parent));
    dst.set(parent, Object::Dict(field));
    dst.set(widget, Object::Dict(child));
    if let Some(entry) = fields.iter_mut().find(|f| **f == widget) {
        *entry = parent;
    }
}

/// A combined field/widget has two additional-action namespaces (ISO 32000-1 tables 194/196).
/// Partition them as well as the ordinary entries, including when copying a later widget.
pub(super) fn field_and_widget(doc: &Document, d: &Dict) -> (Dict, Dict) {
    let (mut field, mut child) = (Dict::new(), Dict::new());
    for (k, v) in d.iter() {
        if k.as_slice() == b"AA"
            && let Some(actions) = doc.resolve(v).as_dict().cloned()
        {
            let (mut field_actions, mut widget_actions) = (Dict::new(), Dict::new());
            for (trigger, action) in actions.iter() {
                if [b"E".as_slice(), b"X", b"D", b"U", b"Fo", b"Bl", b"PO", b"PC", b"PV", b"PI"].contains(&trigger.as_slice()) {
                    widget_actions.set(trigger.clone(), action.clone());
                } else {
                    field_actions.set(trigger.clone(), action.clone());
                }
            }
            if field_actions.iter().next().is_some() {
                field.set(k.clone(), Object::Dict(field_actions));
            }
            if widget_actions.iter().next().is_some() {
                child.set(k.clone(), Object::Dict(widget_actions));
            }
        } else if WIDGET_KEYS.contains(&k.as_slice()) {
            child.set(k.clone(), v.clone());
        } else {
            field.set(k.clone(), v.clone());
        }
    }
    (field, child)
}

/// Add top-level fields to the destination's `/AcroForm /Fields` (creating the form if needed).
pub(super) fn register_fields(dst: &mut Document, fields: &[ObjRef]) -> Result<(), OrganizeError> {
    if fields.is_empty() {
        return Ok(());
    }
    let root = dst.root().ok_or(OrganizeError::NoPageTree)?;
    let catalog = dst.get(root).as_dict().cloned().ok_or(OrganizeError::NoPageTree)?;
    let (form_ref, mut form) = match catalog.get(b"AcroForm") {
        Some(Object::Ref(r)) => (Some(*r), dst.get(*r).as_dict().cloned().unwrap_or_default()),
        Some(Object::Dict(d)) => (None, d.clone()),
        _ => (None, Dict::new()),
    };
    let mut list = form.get(b"Fields").map(|f| dst.resolve(f)).and_then(|f| f.as_array().cloned()).unwrap_or_default();
    let mut listed: HashSet<ObjRef> = list.iter().filter_map(Object::as_ref).collect();
    for f in fields {
        #[cfg(test)]
        crate::work(1);
        if listed.insert(*f) {
            list.push(Object::Ref(*f));
        }
    }
    form.set(b"Fields".to_vec(), Object::Array(list));
    match form_ref {
        Some(r) => dst.set(r, Object::Dict(form)),
        None => {
            let r = dst.add(form);
            dst.update_dict(root, |c| c.set(b"AcroForm".to_vec(), Object::Ref(r)))?;
        }
    }
    Ok(())
}

/// At most this many field nodes are read when matching copied widgets to their originals.
const MAX_FIELD_NODES: usize = 100_000;

/// Make the widgets on `page`, copied from a page of the same document, more widgets of the
/// fields they were copied from, so that each field stays one field, with one value shown on
/// every page (#1429: a page template spawned without renaming). A copied field is matched to
/// the field of the same fully-qualified name under the top-level fields the form listed before
/// the copy (`before`); the copies of the matched fields leave the form.
///
/// What the copy says about a field by its object goes with it (`added` is every object the
/// copy added): an action on the copied page that resets, submits or hides a copied field
/// names the field the widgets joined, wherever the action is (a link's or a widget's `/A`, a
/// `/Next` chain, a widget's or the page's `/AA`). Left naming the copy, it would name an
/// object that is no field of the form any more, and reset or submit nothing. An original
/// that was its own widget and is split is renamed the same way in every list of fields in
/// the document, which name the field and not the widget left of it.
pub(crate) fn share_fields_with_originals(dst: &mut Document, page: ObjRef, before: &HashSet<ObjRef>, added: &[ObjRef]) -> Result<(), OrganizeError> {
    let catalog = dst.root().ok_or(OrganizeError::NoPageTree)?;
    let form_ref = dst.get(catalog).as_dict().and_then(|c| c.reference(b"AcroForm"));
    let form = dst.get(catalog).as_dict().and_then(|c| c.get(b"AcroForm").cloned()).map(|f| dst.resolve(&f).as_ref().clone());
    let mut list: Vec<Object> = form
        .as_ref()
        .and_then(Object::as_dict)
        .and_then(|f| f.get(b"Fields"))
        .map(|l| dst.resolve(l).as_ref().clone())
        .and_then(|l| l.as_array().cloned())
        .unwrap_or_default();
    // The fields that were there before the copy, by fully-qualified name.
    let mut originals: HashMap<String, ObjRef> = HashMap::new();
    let mut seen = HashSet::new();
    let mut pending: Vec<(ObjRef, String, u8)> =
        list.iter().filter_map(Object::as_ref).filter(|r| before.contains(r)).map(|r| (r, String::new(), 0)).collect();
    while let Some((node, prefix, depth)) = pending.pop() {
        if depth > 32 || seen.len() >= MAX_FIELD_NODES || !seen.insert(node) {
            continue;
        }
        let Some(d) = dst.get(node).as_dict().cloned() else { continue };
        let name = match d.get(b"T").and_then(|t| dst.resolve(t).as_string().map(|s| s.to_text())) {
            Some(t) => qualified_optional(&prefix, &t),
            None => prefix.clone(),
        };
        if d.contains(b"T") {
            originals.entry(name.clone()).or_insert(node);
        }
        for kid in d.get(b"Kids").map(|k| dst.resolve(k).as_ref().clone()).and_then(|k| k.as_array().cloned()).unwrap_or_default() {
            if let Some(kid) = kid.as_ref() {
                pending.push((kid, name.clone(), depth.saturating_add(1)));
            }
        }
    }
    let annots = dst.get(page).as_dict().and_then(|d| d.get(b"Annots").cloned()).map(|a| dst.resolve(&a).as_ref().clone());
    let widgets: Vec<ObjRef> = annots
        .as_ref()
        .and_then(Object::as_array)
        .into_iter()
        .flatten()
        .filter_map(Object::as_ref)
        .filter(|w| dst.get(*w).as_dict().is_some_and(|d| d.name(b"Subtype") == Some(b"Widget")))
        .collect();
    let (mut shared, mut kept): (HashSet<ObjRef>, HashSet<ObjRef>) = (HashSet::new(), HashSet::new());
    let mut renamed = Renamed::default();
    // The copied fields above the ones that joined an original, each with its name and the
    // top-level field it is under: they leave the form with it.
    let mut above: Vec<(ObjRef, String, ObjRef)> = Vec::new();
    let mut climbed: HashSet<ObjRef> = HashSet::new();
    // Whether an original was split: then lists all over the document may name its widget.
    let mut split = false;
    for widget in widgets {
        let Some(d) = dst.get(widget).as_dict().cloned() else { continue };
        // The copied field holding the widget: the widget itself when it is its own field.
        let field = if d.contains(b"T") { Some(widget) } else { d.reference(b"Parent") };
        let Some((name, top)) = field.and_then(|f| name_and_top(dst, f)) else { continue };
        let Some(&original) = originals.get(&name) else {
            kept.insert(top);
            continue;
        };
        // An original that is its own widget becomes a field with that widget as its child.
        let original = if dst.get(original).as_dict().is_some_and(|o| o.name(b"Subtype") == Some(b"Widget")) {
            let mut slot = [original];
            split_own_field(dst, &mut slot, original);
            let [parent] = slot;
            replace_kid(dst, &mut list, original, parent)?;
            replace_calculated(dst, original, parent)?;
            originals.insert(name, parent);
            renamed.fields.insert(original, parent);
            renamed.widgets.insert(original);
            split = true;
            parent
        } else {
            original
        };
        // The copied field is the original from here on, and so are the copied fields above
        // it, read before the widget leaves them.
        if let Some(field) = field {
            renamed.fields.insert(field, original);
            if field == widget {
                renamed.widgets.insert(widget);
            }
            let mut at = dst.get(field).as_dict().and_then(|f| f.reference(b"Parent"));
            for _ in 0..32 {
                let Some(node) = at.filter(|node| climbed.insert(*node)) else { break };
                let Some(held) = dst.get(node).as_dict().cloned() else { break };
                if held.contains(b"T")
                    && let Some((name, _)) = name_and_top(dst, node)
                {
                    above.push((node, name, top));
                }
                at = held.reference(b"Parent");
            }
        }
        // The copied field it leaves no longer lists it, so no widget has two parents.
        if let Some(former) = d.reference(b"Parent") {
            remove_kid(dst, former, widget)?;
        }
        let (_, mut child) = if d.contains(b"T") { field_and_widget(dst, &d) } else { (Dict::new(), d) };
        child.set(b"Parent".to_vec(), Object::Ref(original));
        dst.set(widget, Object::Dict(child));
        add_kid(dst, original, widget)?;
        shared.insert(top);
    }
    list.retain(|f| f.as_ref().is_none_or(|r| !shared.contains(&r) || kept.contains(&r)));
    for (node, name, top) in above {
        if !kept.contains(&top)
            && let Some(&original) = originals.get(&name)
        {
            renamed.fields.insert(node, original);
        }
    }
    renamed.apply(dst, added, split);
    match (form_ref, form) {
        (Some(r), _) => dst.update_dict(r, |f| f.set(b"Fields".to_vec(), Object::Array(list)))?,
        (None, Some(_)) => dst.update_dict(catalog, |c| {
            if let Some(Object::Dict(f)) = c.get(b"AcroForm").cloned() {
                let mut f = f;
                f.set(b"Fields".to_vec(), Object::Array(list));
                c.set(b"AcroForm".to_vec(), Object::Dict(f));
            }
        })?,
        (None, None) => {}
    }
    Ok(())
}

/// How deep [`Renamed`] reads into one object's arrays and dictionaries.
const MAX_RENAME_DEPTH: u8 = 64;

/// What a copy says about fields that are other fields now, by their objects (copied widgets
/// that joined their originals, [`share_fields_with_originals`]; a widget split into a field
/// and its widget) or by their names (copies that were renamed, [`rename_named_targets`]):
/// what refers to one is made to refer to the other.
#[derive(Default)]
struct Renamed {
    /// A copied field → the original its widgets joined; an original that was its own widget
    /// → the field it was split into.
    fields: HashMap<ObjRef, ObjRef>,
    /// The ones of `fields` that are still widgets, on their pages. A reference to one means
    /// the field only in a list of fields (a reset or submit action's `/Fields`); anywhere
    /// else it means the annotation (a page's `/Annots`, a pop-up's `/Parent`, the widget a
    /// Hide action hides), and stays.
    widgets: HashSet<ObjRef>,
    /// A fully-qualified field name as the copied actions wrote it → the names the copies of
    /// the fields of that name have now, in order. A name stands for every field of it, and
    /// for the fields below it, so each name of a field tree's nodes is here on its own.
    names: HashMap<String, Vec<String>>,
}

/// Where a value stands, for what a reference or a string in it means.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Naming {
    /// Nowhere that names fields: a string is no field name, and a widget is the annotation.
    Nothing,
    /// The `/Fields` of a reset or submit action: references to fields and field names.
    Fields,
    /// The `/T` of a Hide action: annotations (a widget stays the widget) and field names.
    Hidden,
    /// A signature field's lock dictionary (`/Lock`), or the parameters a signature records
    /// it with (`/TransformParams`): its `/Fields` are field names.
    Lock,
    /// The `/Fields` of such a dictionary.
    Locked,
}

/// Make the lists of fields in the objects `added` name the field each widget of `split` (a
/// copied field that was its own widget → the field it was split into) now belongs to. Only
/// lists of fields change: anywhere else the widget is meant.
pub(super) fn name_split_fields(dst: &mut Document, split: HashMap<ObjRef, ObjRef>, added: &[ObjRef]) {
    let widgets = split.keys().copied().collect();
    Renamed { fields: split, widgets, names: HashMap::new() }.apply(dst, added, false);
}

/// The fully-qualified name of every field of `doc` that has one, by the field's object: the
/// fields of its form and the ones behind its pages' widgets ([`field_roots`]), each tree
/// read once and no deeper than a name is read anywhere here.
pub(crate) fn field_names(doc: &Document) -> HashMap<ObjRef, String> {
    let mut names = HashMap::new();
    let mut pending: Vec<(ObjRef, String, u8)> =
        field_roots(doc).unwrap_or_default().into_iter().rev().map(|root| (root, String::new(), 0)).collect();
    let mut seen = HashSet::new();
    while let Some((node, prefix, depth)) = pending.pop() {
        if depth > 32 || seen.len() >= MAX_FIELD_NODES || !seen.insert(node) {
            continue;
        }
        #[cfg(test)]
        crate::work(1);
        let Some(d) = doc.get(node).as_dict().cloned() else { continue };
        let name = d.get(b"T").and_then(|t| doc.resolve(t).as_string().map(|s| s.to_text())).unwrap_or_default();
        let prefix = qualified_optional(&prefix, &name);
        if !name.is_empty() {
            names.insert(node, prefix.clone());
        }
        let kids = d.get(b"Kids").map(|k| doc.resolve(k)).and_then(|k| k.as_array().cloned()).unwrap_or_default();
        pending.extend(kids.iter().rev().filter_map(Object::as_ref).map(|kid| (kid, prefix.clone(), depth.saturating_add(1))));
    }
    names
}

/// Make what the objects `added` (a copy of pages) say about fields by name say it of the
/// copies. `was` is each source field's fully-qualified name as the copied actions mean it,
/// and `copies` each source object's copy in `dst`: where a copy has another name now (it
/// was renamed to stay a field of its own, or put under `P<n>.<template>` as a spawned
/// page's fields are), a text that names the field names the copy. Left as it was, the
/// copied button would reset, submit, hide or lock the field of that name the document
/// already had, and leave its own page's field alone.
///
/// What is renamed: the names in a reset or submit action's `/Fields` (alone, or among
/// references to fields; the list of fields to leave out too, which then leaves out the
/// copies as the original leaves out its own), in what a Hide action hides (`/T`: one name or
/// a list), and in a signature field's `/Lock` and a signature's `/TransformParams`; wherever
/// the action is (`/A`, a `/Next` chain, `/AA` of a widget, a field or the page), in lists
/// written in place or held in objects of their own. A name is compared as text, whatever
/// its encoding, and written back as a text string. The name of a field above others
/// (`Group` for `Group.Item`) is the name of that node's copy. A name whose fields were not
/// copied stays: within one document it names the field that is still there.
///
/// Not renamed: field names inside JavaScript (`this.getField("Extra")`). A script is a
/// program, and a name in it may be built at run time or mean something else; its text is
/// copied as it is.
pub(super) fn rename_named_targets(dst: &mut Document, was: &HashMap<ObjRef, String>, copies: &HashMap<ObjRef, ObjRef>, added: &[ObjRef]) {
    // In the order of the source's objects, so the names a text becomes are in one order.
    let mut fields: Vec<(&ObjRef, &String)> = was.iter().filter(|(field, _)| copies.contains_key(field)).collect();
    fields.sort_unstable();
    let mut names: HashMap<String, Vec<String>> = HashMap::new();
    for (field, old) in fields {
        #[cfg(test)]
        crate::work(1);
        let Some((new, _)) = copies.get(field).and_then(|copy| name_and_top(dst, *copy)) else { continue };
        let now = names.entry(old.clone()).or_default();
        if !now.contains(&new) {
            now.push(new);
        }
    }
    // A name all of whose copies kept it needs no change.
    names.retain(|old, now| now.as_slice() != std::slice::from_ref(old));
    Renamed { names, ..Renamed::default() }.apply(dst, added, false);
}

impl Renamed {
    /// Rewrite the objects `added`, and every object of the document when `everywhere`. An
    /// object that names none of the fields is not written.
    fn apply(&self, dst: &mut Document, added: &[ObjRef], everywhere: bool) {
        if self.fields.is_empty() && self.names.is_empty() {
            return;
        }
        let all: Vec<ObjRef>;
        let objects = if everywhere {
            all = dst.object_numbers().into_iter().map(|n| ObjRef::new(n, dst.generation(n))).collect();
            &all
        } else {
            added
        };
        // Lists of fields (and lock dictionaries) held in objects of their own, found from
        // what refers to them, each with what it is there.
        let mut lists: Vec<(ObjRef, Naming)> = Vec::new();
        for &object in objects {
            #[cfg(test)]
            crate::work(1);
            let held = dst.get(object);
            // A stream's data holds no reference, and its dictionary no list of fields.
            if !matches!(held.as_ref(), Object::Dict(_) | Object::Array(_)) {
                continue;
            }
            if let Some(changed) = self.value(dst, &held, Naming::Nothing, 0, &mut lists) {
                dst.set(object, changed);
            }
        }
        let known: HashSet<ObjRef> = objects.iter().copied().collect();
        // Each such object once for each thing it is: one read as a list of fields may hold
        // further lists, which are found in turn. Ends: a pair is gone through once.
        let mut done: HashSet<(ObjRef, Naming)> = HashSet::new();
        while let Some((list, naming)) = lists.pop() {
            if !known.contains(&list) || !done.insert((list, naming)) {
                continue;
            }
            #[cfg(test)]
            crate::work(1);
            let held = dst.get(list);
            if matches!(held.as_ref(), Object::Dict(_) | Object::Array(_))
                && let Some(changed) = self.value(dst, &held, naming, 0, &mut lists)
            {
                dst.set(list, changed);
            }
        }
    }

    /// The names the field name in `value` (a text string, written there or in an object of
    /// its own) is to be now, when it is one that changed.
    fn named(&self, doc: &Document, value: &Object, naming: Naming) -> Option<&[String]> {
        if self.names.is_empty() || !matches!(naming, Naming::Fields | Naming::Hidden | Naming::Locked) {
            return None;
        }
        let held;
        let text = match value {
            Object::String(text) => text,
            Object::Ref(_) => {
                held = doc.resolve(value);
                held.as_string()?
            }
            _ => return None,
        };
        self.names.get(&text.to_text()).map(Vec::as_slice)
    }

    /// `value` with the fields renamed, or `None` when it names none of them. `naming` says
    /// what the value is where it stands.
    fn value(&self, doc: &Document, value: &Object, naming: Naming, depth: u8, lists: &mut Vec<(ObjRef, Naming)>) -> Option<Object> {
        if depth > MAX_RENAME_DEPTH {
            return None;
        }
        let text = |name: &String| Object::String(pdfcraft_cos::PdfString::text(name));
        // One name where one stood; a name that is several fields now needs a list.
        if let Some(names) = self.named(doc, value, naming) {
            return Some(match names {
                [name] => text(name),
                names => Object::Array(names.iter().map(text).collect()),
            });
        }
        let listed = naming == Naming::Fields;
        match value {
            Object::Ref(r) => match self.fields.get(r) {
                Some(field) if listed || !self.widgets.contains(r) => Some(Object::Ref(*field)),
                Some(_) => None,
                None => {
                    if naming != Naming::Nothing {
                        lists.push((*r, naming));
                    }
                    None
                }
            },
            Object::Array(entries) => {
                let mut changed: Option<Vec<Object>> = None;
                for (at, entry) in entries.iter().enumerate() {
                    // In a list, the names one name became stand where it stood.
                    let new = match self.named(doc, entry, naming) {
                        Some(names) => Some(names.iter().map(text).collect::<Vec<_>>()),
                        None => self.value(doc, entry, naming, depth.saturating_add(1), lists).map(|new| vec![new]),
                    };
                    match (&mut changed, new) {
                        (Some(list), Some(new)) => list.extend(new),
                        (Some(list), None) => list.push(entry.clone()),
                        (None, Some(new)) => {
                            let mut list: Vec<Object> = entries.get(..at).unwrap_or_default().to_vec();
                            list.extend(new);
                            changed = Some(list);
                        }
                        (None, None) => {}
                    }
                }
                changed.map(Object::Array)
            }
            Object::Dict(d) => {
                let action = d.name(b"S");
                let lock = naming == Naming::Lock || matches!(d.name(b"Type"), Some(b"SigFieldLock" | b"TransformParams"));
                let mut changed: Option<Dict> = None;
                for (key, entry) in d.iter() {
                    // The field tree and a widget's page are not what an object says about a
                    // field: they are set by the code that moves the widgets.
                    if matches!(key.as_slice(), b"Parent" | b"Kids" | b"P") {
                        continue;
                    }
                    let naming = match key.as_slice() {
                        b"Fields" if matches!(action, Some(b"ResetForm" | b"SubmitForm")) => Naming::Fields,
                        b"Fields" if lock => Naming::Locked,
                        b"T" if action == Some(b"Hide") => Naming::Hidden,
                        b"Lock" | b"TransformParams" => Naming::Lock,
                        _ => Naming::Nothing,
                    };
                    if let Some(new) = self.value(doc, entry, naming, depth.saturating_add(1), lists) {
                        changed.get_or_insert_with(|| d.clone()).set(key.clone(), new);
                    }
                }
                changed.map(Object::Dict)
            }
            _ => None,
        }
    }
}

/// The fully-qualified name of field `node` and its top-level field, climbing `/Parent` at most
/// 32 levels and never through a node twice.
fn name_and_top(doc: &Document, node: ObjRef) -> Option<(String, ObjRef)> {
    let mut parts = Vec::new();
    let mut seen = HashSet::new();
    let mut at = node;
    for _ in 0..32 {
        if !seen.insert(at) {
            return None;
        }
        let d = doc.get(at).as_dict()?.clone();
        if let Some(t) = d.get(b"T").and_then(|t| doc.resolve(t).as_string().map(|s| s.to_text())) {
            parts.push(t);
        }
        match d.reference(b"Parent") {
            Some(parent) => at = parent,
            None => {
                parts.reverse();
                return Some((parts.join("."), at));
            }
        }
    }
    None
}

/// Put `new` where `old` was: among its parent field's `/Kids`, or among the form's top-level
/// `fields` when it has no parent.
fn replace_kid(dst: &mut Document, fields: &mut [Object], old: ObjRef, new: ObjRef) -> Result<(), OrganizeError> {
    let swap = |kids: &mut Vec<Object>| {
        for k in kids.iter_mut() {
            if k.as_ref() == Some(old) {
                *k = Object::Ref(new);
            }
        }
    };
    match dst.get(new).as_dict().and_then(|d| d.reference(b"Parent")) {
        Some(parent) => match dst.get(parent).as_dict().and_then(|p| p.get(b"Kids").cloned()) {
            Some(Object::Ref(list)) => {
                let mut kids = dst.get(list).as_array().cloned().unwrap_or_default();
                swap(&mut kids);
                dst.set(list, Object::Array(kids));
            }
            _ => dst.update_dict(parent, |p| {
                let mut kids = p.get(b"Kids").and_then(|k| k.as_array()).cloned().unwrap_or_default();
                swap(&mut kids);
                p.set(b"Kids".to_vec(), Object::Array(kids));
            })?,
        },
        None => {
            for f in fields.iter_mut() {
                if f.as_ref() == Some(old) {
                    *f = Object::Ref(new);
                }
            }
        }
    }
    Ok(())
}

/// Put `new` where `old` stands in the form's calculation order (`/AcroForm /CO`, direct or
/// held in an array object of its own), at the same place. A field that was its own widget and
/// is split keeps its calculation in the new parent, and `/CO` names the field: left naming
/// the widget, the entry calculates nothing, and the field runs after every listed one, so a
/// total that reads it is worked out from its old value.
fn replace_calculated(dst: &mut Document, old: ObjRef, new: ObjRef) -> Result<(), OrganizeError> {
    // The order with `new` in the place of `old`, when it names `old` at all.
    let swapped = |order: &[Object]| {
        order
            .iter()
            .any(|o| o.as_ref() == Some(old))
            .then(|| order.iter().map(|o| if o.as_ref() == Some(old) { Object::Ref(new) } else { o.clone() }).collect::<Vec<_>>())
    };
    let Some(catalog) = dst.root() else { return Ok(()) };
    let form_ref = dst.get(catalog).as_dict().and_then(|c| c.reference(b"AcroForm"));
    let form = match form_ref {
        Some(form) => dst.get(form).as_dict().cloned(),
        None => dst.get(catalog).as_dict().and_then(|c| c.get(b"AcroForm")).and_then(Object::as_dict).cloned(),
    };
    match form.as_ref().and_then(|f| f.get(b"CO")) {
        Some(Object::Ref(list)) => {
            if let Some(order) = dst.get(*list).as_array().and_then(|order| swapped(order)) {
                dst.set(*list, Object::Array(order));
            }
        }
        Some(Object::Array(order)) => {
            let Some(order) = swapped(order) else { return Ok(()) };
            match form_ref {
                Some(form) => dst.update_dict(form, |f| f.set(b"CO".to_vec(), Object::Array(order)))?,
                None => dst.update_dict(catalog, |c| {
                    if let Some(Object::Dict(mut f)) = c.get(b"AcroForm").cloned() {
                        f.set(b"CO".to_vec(), Object::Array(order));
                        c.set(b"AcroForm".to_vec(), Object::Dict(f));
                    }
                })?,
            }
        }
        _ => {}
    }
    Ok(())
}

/// The document's form as written, and where it is: an object of its own, or `None` for one
/// written in the catalog. `None` when the document has no form dictionary.
fn form_of(doc: &Document) -> Option<(Option<ObjRef>, Dict)> {
    let catalog = doc.get(doc.root()?);
    match catalog.as_dict()?.get(b"AcroForm")? {
        Object::Ref(form) => Some((Some(*form), doc.get(*form).as_dict()?.clone())),
        Object::Dict(form) => Some((None, form.clone())),
        _ => None,
    }
}

/// Change the form dictionary where it stands ([`form_of`]).
fn update_form(doc: &mut Document, change: impl FnOnce(&mut Dict)) -> Result<(), OrganizeError> {
    let Some((at, mut form)) = form_of(doc) else { return Ok(()) };
    match at {
        Some(form) => doc.update_dict(form, change)?,
        None => {
            let Some(catalog) = doc.root() else { return Ok(()) };
            change(&mut form);
            doc.update_dict(catalog, |c| c.set(b"AcroForm".to_vec(), Object::Dict(form)))?;
        }
    }
    Ok(())
}

/// The fields the form's calculation order (`/AcroForm /CO`) names, in order. Entries that
/// are no references are not among them.
pub(super) fn calculation_order(doc: &Document) -> Vec<ObjRef> {
    let Some((_, form)) = form_of(doc) else { return Vec::new() };
    let Some(order) = form.get(b"CO").map(|order| doc.resolve(order)) else { return Vec::new() };
    order.as_array().into_iter().flatten().filter_map(Object::as_ref).collect()
}

/// The names of the fields `dst` had before the pages being imported brought theirs: called
/// before the copied fields join the form and the copied pages the page tree, so neither is
/// read yet.
pub(super) fn taken_names_before(dst: &Document) -> Result<HashSet<String>, OrganizeError> {
    taken_field_names(dst)
}

/// Bring the calculation order of copied fields along: the copies of the fields the source's
/// order names (`order`, [`calculation_order`] of the source), in that order, go to the end
/// of `dst`'s `/AcroForm /CO`, after the entries it has, which stay as they are (also ones
/// that name no field, or nothing). A form calculates the fields `/CO` leaves out last, in the
/// order of the field tree: without this a copied total that reads a copied price ran before
/// it wherever the tree has the total first, and showed the price's old value.
///
/// `copies` is each source object's copy, and `split` each copied widget that was its own
/// field with the field it was split into, which is what the order names. Only fields join
/// the order, each once (a page copied twice has one field), and none that it lists already.
/// A copy that is one field with a field `dst` had (`merged`: the names `dst` had, when
/// copies keep their names) is left out: that field has its place in the order already, or
/// was deliberately not given one.
pub(super) fn carry_calculation_order(
    dst: &mut Document,
    order: &[ObjRef],
    copies: &HashMap<ObjRef, ObjRef>,
    split: &HashMap<ObjRef, ObjRef>,
    merged: Option<&HashSet<String>>,
) -> Result<(), OrganizeError> {
    let mut add: Vec<ObjRef> = Vec::new();
    let mut seen: HashSet<ObjRef> = HashSet::new();
    for field in order {
        #[cfg(test)]
        crate::work(1);
        let Some(copy) = copies.get(field) else { continue };
        let copy = split.get(copy).copied().unwrap_or(*copy);
        if !dst.get(copy).as_dict().is_some_and(|d| d.contains(b"T")) || !seen.insert(copy) {
            continue;
        }
        if let Some(merged) = merged
            && name_and_top(dst, copy).is_none_or(|(name, _)| merged.contains(&name))
        {
            continue;
        }
        add.push(copy);
    }
    if add.is_empty() {
        return Ok(());
    }
    let Some((_, form)) = form_of(dst) else { return Ok(()) };
    let extended = |listed: &[Object]| {
        let has: HashSet<ObjRef> = listed.iter().filter_map(Object::as_ref).collect();
        let mut all = listed.to_vec();
        all.extend(add.iter().filter(|field| !has.contains(field)).map(|field| Object::Ref(*field)));
        all
    };
    match form.get(b"CO") {
        // An order held in an array object of its own is extended there.
        Some(Object::Ref(list)) => match dst.get(*list).as_ref() {
            Object::Array(listed) => {
                let all = extended(listed);
                dst.set(*list, Object::Array(all));
            }
            // A reference to nothing is no order: the form gets one.
            Object::Null => update_form(dst, |f| f.set(b"CO".to_vec(), Object::Array(extended(&[]))))?,
            // Anything else is not ours to read as an order, nor to replace.
            _ => {}
        },
        Some(Object::Array(listed)) => {
            let all = extended(listed);
            update_form(dst, |f| f.set(b"CO".to_vec(), Object::Array(all)))?;
        }
        Some(Object::Null) | None => update_form(dst, |f| f.set(b"CO".to_vec(), Object::Array(extended(&[]))))?,
        Some(_) => {}
    }
    Ok(())
}

/// Take the fields `gone`, which left the form, out of its calculation order (`/AcroForm
/// /CO`, written in the form or held in an array object of its own). Every other entry stays,
/// whatever it is. Left in, an entry would name a field the form no longer has.
pub(crate) fn remove_calculated(doc: &mut Document, gone: &HashSet<ObjRef>) -> Result<(), OrganizeError> {
    if gone.is_empty() {
        return Ok(());
    }
    let Some((_, form)) = form_of(doc) else { return Ok(()) };
    let without = |listed: &[Object]| {
        listed
            .iter()
            .any(|entry| entry.as_ref().is_some_and(|field| gone.contains(&field)))
            .then(|| listed.iter().filter(|entry| entry.as_ref().is_none_or(|field| !gone.contains(&field))).cloned().collect::<Vec<_>>())
    };
    match form.get(b"CO") {
        Some(Object::Ref(list)) => {
            if let Some(left) = doc.get(*list).as_array().and_then(|listed| without(listed)) {
                doc.set(*list, Object::Array(left));
            }
        }
        Some(Object::Array(listed)) => {
            if let Some(left) = without(listed) {
                update_form(doc, |f| f.set(b"CO".to_vec(), Object::Array(left)))?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// The top-level fields `doc`'s form lists now, before an import adds its own.
pub(crate) fn listed_fields(doc: &Document) -> HashSet<ObjRef> {
    doc.root()
        .and_then(|r| doc.get(r).as_dict().cloned())
        .and_then(|c| c.get(b"AcroForm").map(|f| doc.resolve(f).as_ref().clone()))
        .and_then(|f| f.as_dict().and_then(|f| f.get(b"Fields")).map(|l| doc.resolve(l).as_ref().clone()))
        .and_then(|l| l.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(Object::as_ref)
        .collect()
}

#[cfg(test)]
mod template_tests {
    use std::sync::Arc;

    use super::*;

    fn doc(bodies: &[&str]) -> Document {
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

    /// `/Kids` held in an array object of its own loses the kid; `/Kids` pointing at something
    /// that isn't an array (here a font) is never overwritten.
    #[test]
    fn removing_a_kid_rewrites_only_an_array() {
        let mut d = doc(&[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [] /Count 0 >>",
            "<< /T (G) /Kids 4 0 R >>",
            "[6 0 R 7 0 R]",
            "<< /T (H) /Kids 8 0 R >>",
            "<< /T (a) /Parent 3 0 R >>",
            "<< /T (b) /Parent 3 0 R >>",
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        ]);
        remove_kid(&mut d, ObjRef::new(3, 0), ObjRef::new(6, 0)).unwrap();
        assert_eq!(d.get(ObjRef::new(4, 0)).as_array().cloned(), Some(vec![Object::Ref(ObjRef::new(7, 0))]));
        remove_kid(&mut d, ObjRef::new(5, 0), ObjRef::new(6, 0)).unwrap();
        assert_eq!(d.get(ObjRef::new(8, 0)).as_dict().and_then(|f| f.name(b"Type")), Some(&b"Font"[..]), "the font is untouched");
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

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

    #[test]
    fn renaming_colliding_field_does_not_steal_later_sibling_name() {
        let dst = build(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 100 100] >>",
            "<< /Type /Page /Parent 2 0 R /Annots [4 0 R] >>",
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (item) /Rect [0 0 10 10] >>",
        ]);
        let src = build(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R] >> >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 100 100] >>",
            "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 5 0 R] >>",
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (item) /Rect [0 0 10 10] >>",
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (item-1) /Rect [0 20 10 30] >>",
        ]);
        // Only "item" collides with dst; "item-1" in src is already unique and must not be stolen.
        assert_eq!(field_name_conflicts(&dst, &src), [("item".to_string(), "item-2".to_string())]);
    }

    #[test]
    fn field_roots_keeps_widget_with_dangling_parent_or_indirect_subtype() {
        let dst = build(&[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 100 100] >>",
            "<< /Type /Page /Parent 2 0 R /Annots [4 0 R] >>",
            "<< /Type /Annot /Subtype 5 0 R /FT /Tx /T (orphan) /Parent 99 0 R /Rect [0 0 10 10] >>",
            "/Widget",
        ]);
        let src = build(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 100 100] >>",
            "<< /Type /Page /Parent 2 0 R /Annots [4 0 R] >>",
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (orphan) /Rect [0 0 10 10] >>",
        ]);
        assert_eq!(field_name_conflicts(&dst, &src), [("orphan".to_string(), "orphan-1".to_string())]);
    }
}
