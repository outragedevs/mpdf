use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use super::{Dict, Document, HashMap, HashSet, ObjRef, Object, OrganizeError, named_dest};

/// Keys that must not be followed when copying: they point back up or across the source
/// document, and following them would drag in unrelated objects.
pub(super) const SKIP_ON_PAGE: &[&[u8]] = &[b"Parent", b"B", b"StructParents", b"Thumb", b"PieceInfo"];

const SKIP_ON_ANNOT: &[&[u8]] = &[b"StructParent", b"P"];

/// How deep a copy follows references and nested arrays and dictionaries, counted together.
/// Real documents stay well under this (a page's resources, fonts and descriptors, nested
/// form XObjects and field trees are a few levels each); a chain of thousands of indirect
/// objects, each shallow enough for the parser, would otherwise exhaust the stack (#1800).
pub(super) const MAX_COPY_DEPTH: usize = 256;

/// Keys that stay on the widget when a combined field/widget is split (#1810): the annotation's
/// appearance, placement and page. Field state (name, value, flags, default appearance) moves to
/// the new parent field, where the widgets inherit it.
pub(super) const WIDGET_KEYS: &[&[u8]] = &[
    b"Type",
    b"Subtype",
    b"Rect",
    b"P",
    b"AP",
    b"AS",
    b"MK",
    b"BS",
    b"Border",
    b"C",
    b"CA",
    b"F",
    b"H",
    b"R",
    b"NM",
    b"M",
    b"StructParent",
    b"StructParents",
    b"OC",
    b"Tabs",
    b"A",
    b"Contents",
    b"BM",
    b"Lang",
    b"AF",
];

pub(crate) struct Copier<'a> {
    pub(super) src: &'a Document,
    /// Current recursion depth, bounded by [`MAX_COPY_DEPTH`].
    depth: usize,
    pub(crate) map: HashMap<ObjRef, ObjRef>,
    /// Source page → destination page, for rewriting `/P` and destinations.
    pub(super) pages: HashMap<ObjRef, ObjRef>,
    /// Destination objects that are annotation dictionaries (fixed up after copying).
    pub(super) annots: Vec<ObjRef>,
    /// Top-level form fields reached through widgets.
    pub(super) fields: Vec<ObjRef>,
    /// Optional content groups copied: (source, destination).
    pub(crate) ocgs: Vec<(ObjRef, ObjRef)>,
    /// When only some pages are copied: the annotations on them and the fields above each, the
    /// only kids a copied field keeps (see `fields_on`). `None` keeps every kid. Shared, so the
    /// copiers made for a repeated page or an action don't each copy it.
    pub(super) kept: Option<Rc<HashSet<ObjRef>>>,
    /// Set when the source is the destination's own document ([`super::copy_pages_within`]): its
    /// pages. Nothing is left behind then: a page that is not copied is still there, under the
    /// number it has, and so is a field on it. `None` for a copy from another document.
    pub(super) within: Option<Rc<HashSet<ObjRef>>>,
    /// The named destinations looked up for `named_within`, each with what it becomes.
    names: RefCell<HashMap<Vec<u8>, Option<Object>>>,
    /// The source's fields by fully-qualified name, read when the first action names a field
    /// by text ([`Copier::left_behind`]). Shared, as `kept` is.
    pub(super) named_fields: Rc<OnceCell<HashMap<String, Vec<ObjRef>>>>,
    /// Optional cap on total copied stream bytes (`(limit, used)`), shared across repeated-page
    /// copies so bounded clipboard extraction aborts before copying large streams.
    pub(super) stream_budget: Option<(usize, Rc<Cell<usize>>)>,
}

impl<'a> Copier<'a> {
    pub(crate) fn new(src: &'a Document, map: HashMap<ObjRef, ObjRef>, pages: HashMap<ObjRef, ObjRef>) -> Self {
        Copier {
            src,
            depth: 0,
            map,
            pages,
            annots: Vec::new(),
            fields: Vec::new(),
            ocgs: Vec::new(),
            kept: None,
            within: None,
            names: RefCell::default(),
            named_fields: Rc::default(),
            stream_budget: None,
        }
    }

    /// Whether entry `e` of a list of fields names a field that stays behind (see `kept`): a
    /// reference to one, or the name, as text, of fields none of which is copied. The name of
    /// no field of the source stays: what it means is not known here.
    ///
    /// Guard: a name left in the copy names nothing of the copied pages, and in the document
    /// it is copied into it names that document's own field of the same name, when there is
    /// one: the copied button would reset or submit a field it never had to do with.
    fn left_behind(&self, e: &Object, kept: &HashSet<ObjRef>) -> bool {
        let held;
        let text = match e {
            Object::Ref(r) => {
                held = self.src.get(*r);
                match held.as_string() {
                    Some(text) => text,
                    None => return !kept.contains(r),
                }
            }
            Object::String(text) => text,
            _ => return false,
        };
        let fields = self.named_fields.get_or_init(|| {
            let mut by_name: HashMap<String, Vec<ObjRef>> = HashMap::new();
            for (field, name) in super::fields::field_names(self.src) {
                by_name.entry(name).or_default().push(field);
            }
            by_name
        });
        fields.get(&text.to_text()).is_some_and(|named| named.iter().all(|field| !kept.contains(field)))
    }

    /// Copy an indirect object (once), returning its destination reference.
    pub(super) fn copy_ref(&mut self, dst: &mut Document, r: ObjRef) -> Result<ObjRef, OrganizeError> {
        if let Some(d) = self.map.get(&r) {
            return Ok(*d);
        }
        if let Some(page) = self.page_within(r) {
            return Ok(page);
        }
        // Reserve the number first so cycles (field ↔ widget) terminate.
        let new = dst.add(Object::Null);
        self.map.insert(r, new);
        let obj = self.src.get(r);
        if obj.as_dict().is_some_and(|d| d.name(b"Type") == Some(b"OCG")) {
            self.ocgs.push((r, new));
        }
        let copied = self.copy_value(dst, &obj, Some(new))?;
        dst.set(new, copied);
        Ok(new)
    }

    /// In a copy within one document, what a reference to page `r` becomes: the copy of a page
    /// that is copied (a link from a page to itself goes to the copy), and `r` itself for any
    /// other page, which is in the document already. So a destination, a GoTo action anywhere
    /// in a chain, or a field's action that names a page keeps going there, where a copy into
    /// another document has to drop it. `None` when `r` is no page, or the copy is not one
    /// within a document.
    ///
    /// Guard: without this a reference to a page that is not copied is followed like any
    /// other, and the page comes along a second time with the page tree above it.
    fn page_within(&self, r: ObjRef) -> Option<ObjRef> {
        let pages = self.within.as_ref()?;
        if let Some(copy) = self.pages.get(&r) {
            return Some(*copy);
        }
        // A template's page is kept out of the page tree, and is a page all the same.
        let is_page = pages.contains(&r) || self.src.get(r).as_dict().is_some_and(|d| matches!(d.name(b"Type"), Some(b"Page" | b"Template")));
        is_page.then_some(r)
    }

    /// One level deeper into the object graph, or the refusal when there are too many.
    fn descend(&mut self) -> Result<(), OrganizeError> {
        if self.depth >= MAX_COPY_DEPTH {
            return Err(OrganizeError::Invalid(format!("the pages refer to objects nested more than {MAX_COPY_DEPTH} levels deep")));
        }
        self.depth += 1;
        Ok(())
    }

    /// Charge `bytes` against `stream_budget` (if set), aborting early before large copies.
    fn charge_budget(&self, bytes: usize) -> Result<(), OrganizeError> {
        if let Some((limit, ref used)) = self.stream_budget {
            let next = used.get().saturating_add(bytes);
            if next > limit {
                return Err(OrganizeError::Invalid("copied page subset exceeds byte budget".into()));
            }
            used.set(next);
        }
        Ok(())
    }

    pub(crate) fn copy_value(&mut self, dst: &mut Document, o: &Object, this: Option<ObjRef>) -> Result<Object, OrganizeError> {
        match o {
            Object::String(s) => {
                self.charge_budget(s.bytes.len().saturating_add(2))?;
                return Ok(o.clone());
            }
            Object::Name(n) => {
                self.charge_budget(n.len().saturating_add(1))?;
                return Ok(o.clone());
            }
            Object::Ref(_) | Object::Array(_) | Object::Dict(_) | Object::Stream(_) => {}
            _ => {
                self.charge_budget(8)?;
                return Ok(o.clone());
            }
        }
        if self.acts_on_none(o) {
            return Ok(Object::Null);
        }
        self.descend()?;
        let copied = match o {
            Object::Ref(r) => self.copy_ref(dst, *r).map(Object::Ref),
            Object::Array(a) => {
                self.charge_budget(a.len().saturating_mul(2))?;
                a.iter().map(|x| self.copy_value(dst, x, None)).collect::<Result<Vec<_>, _>>().map(Object::Array)
            }
            Object::Dict(d) => {
                self.charge_budget(d.len().saturating_mul(4))?;
                self.copy_dict(dst, d, this).map(Object::Dict)
            }
            // Opened without the password its embedded files need, the source holds their data
            // encrypted: copied into another document, it would read as the file.
            Object::Stream(s) if self.src.reads_as_stored(s) => Err(OrganizeError::Invalid(
                "an attached file is encrypted and the document was opened without its password: open it with the password to copy it".into(),
            )),
            Object::Stream(s) => {
                self.charge_budget(s.raw.len().saturating_add(32))?;
                self.copy_dict(dst, &s.dict, None).map(|dict| {
                    let mut s = s.clone();
                    s.dict = dict;
                    Object::Stream(s)
                })
            }
            other => Ok(other.clone()),
        };
        self.depth = self.depth.saturating_sub(1);
        copied
    }

    fn copy_dict(&mut self, dst: &mut Document, d: &Dict, this: Option<ObjRef>) -> Result<Dict, OrganizeError> {
        let is_annot = d.name(b"Type") == Some(b"Annot") || (d.contains(b"Subtype") && d.contains(b"Rect") && !d.contains(b"Type"));
        let is_field = d.contains(b"FT") || (d.contains(b"T") && d.contains(b"Kids"));
        // A form action lists the fields it submits, resets or hides.
        let lists_fields = matches!(d.name(b"S"), Some(b"SubmitForm" | b"ResetForm" | b"Hide"));
        let mut out = Dict::new();
        for (k, v) in d.iter() {
            if is_annot && SKIP_ON_ANNOT.contains(&k.as_slice()) {
                continue;
            }
            // Destinations are rewritten afterwards (they may target pages copied later).
            if is_annot && (k.as_slice() == b"Dest" || k.as_slice() == b"A") {
                out.set(k.clone(), v.clone());
                continue;
            }
            if is_field
                && k.as_slice() == b"Kids"
                && let Some(kept) = &self.kept
            {
                let kids: Vec<Object> = self
                    .src
                    .resolve(v)
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|kid| kid.as_ref().is_none_or(|r| kept.contains(&r)))
                    .cloned()
                    .collect();
                out.set(k.clone(), self.copy_value(dst, &Object::Array(kids), None)?);
                continue;
            }
            // Of some of the pages, an action lists only the fields on them: one left behind would
            // come along with its value, and one named by text would be whatever field of that
            // name the destination has (`left_behind`).
            if lists_fields
                && matches!(k.as_slice(), b"Fields" | b"T")
                && let Some(kept) = &self.kept
            {
                let listed = self.src.resolve(v);
                let entries = listed.as_array().cloned().unwrap_or_else(|| vec![v.clone()]);
                let kept = kept.clone();
                let mut copied = Vec::with_capacity(entries.len());
                for e in entries {
                    // Within one document the field is not left behind: the action goes on
                    // naming it, as it is.
                    if self.within.is_some() && e.as_ref().is_some_and(|r| !kept.contains(&r)) {
                        copied.push(e);
                    } else if self.within.is_some() || !self.left_behind(&e, &kept) {
                        copied.push(self.copy_value(dst, &e, None)?);
                    }
                }
                out.set(k.clone(), Object::Array(copied));
                continue;
            }
            // A GoTo action anywhere (a link's, one in a `/Next` chain, a field's or a page's
            // `/AA`) that names a page copied with it goes to the copy.
            if k.as_slice() == b"D"
                && d.name(b"S") == Some(b"GoTo")
                && let Some(written_out) = self.named_within(v)
            {
                out.set(k.clone(), written_out);
                continue;
            }
            out.set(k.clone(), self.copy_value(dst, v, None)?);
        }
        if let Some(this) = this {
            if is_annot {
                self.annots.push(this);
            }
            // A field (or widget) without a parent is a top-level field.
            if is_field && !d.contains(b"Parent") {
                self.fields.push(this);
            }
        }
        Ok(out)
    }

    /// Whether `o` is a reset or submit action that names only fields left behind (see `kept`).
    /// Its copy would list none, and readers (ours too) may take an empty list for every field,
    /// which is what an omitted one means (ISO 32000-2 §12.7.6). So it is not copied, nor are the
    /// actions after it, as with a link to a page left behind. A list of fields to leave out
    /// (Include/Exclude flag set) loses nothing.
    fn acts_on_none(&self, o: &Object) -> bool {
        let Some(kept) = &self.kept else { return false };
        // Within one document no field is left behind.
        if self.within.is_some() {
            return false;
        }
        let held;
        let action = match o {
            // One copied already is not such an action, and needn't be fetched again.
            Object::Ref(r) if !self.map.contains_key(r) => {
                held = self.src.resolve(o);
                held.as_dict()
            }
            Object::Dict(d) => Some(d),
            _ => None,
        };
        let Some(a) = action.filter(|a| matches!(a.name(b"S"), Some(b"ResetForm" | b"SubmitForm"))) else { return false };
        if a.get(b"Flags").and_then(|f| self.src.resolve(f).as_int()).is_some_and(|f| f & 1 != 0) {
            return false;
        }
        let Some(v) = a.get(b"Fields") else { return false };
        let listed = self.src.resolve(v);
        // As `copy_dict` reads the list: a lone entry stands for a list of one.
        let entries = listed.as_array().map_or(std::slice::from_ref(v), Vec::as_slice);
        !entries.is_empty() && entries.iter().all(|e| self.left_behind(e, kept))
    }

    /// Map a source destination (explicit array or reference to one) to the destination
    /// document; `None` if it targets a page that was not copied.
    pub(super) fn map_dest(&self, dest: &Object) -> Option<Object> {
        self.map_dest_depth(dest, 0)
    }

    fn map_dest_depth(&self, dest: &Object, depth: u8) -> Option<Object> {
        if depth > 4 {
            return None;
        }
        match dest {
            Object::Name(n) => self.map_dest_depth(&named_dest(self.src, n)?, depth + 1),
            Object::String(s) => self.map_dest_depth(&named_dest(self.src, &s.bytes)?, depth + 1),
            Object::Ref(_) => self.map_dest_depth(&self.src.resolve(dest), depth + 1),
            Object::Dict(d) => self.map_dest_depth(d.get(b"D")?, depth + 1),
            Object::Array(a) => {
                let page = a.first()?.as_ref()?;
                let new_page = *self.pages.get(&page)?;
                let mut a = a.clone();
                a[0] = Object::Ref(new_page);
                Some(Object::Array(a))
            }
            _ => None,
        }
    }

    /// In a copy within one document, what the named destination `dest` (a name or a string,
    /// or a reference to one) becomes when the page it names is copied too: that destination
    /// written out, to the page's copy, with its fit and coordinates. So a link from a copied
    /// page to a copied page by name goes to the copy, as one by an explicit destination does
    /// (`page_within`). `None` for a name that leads to a page that is not copied, which stays
    /// the name it is, and for anything that is not a named destination.
    ///
    /// Guard: without this the copies of two pages that link to each other by name both go
    /// back to the originals.
    fn named_within(&self, dest: &Object) -> Option<Object> {
        self.within.as_ref()?;
        let held;
        let dest = match dest {
            Object::Ref(_) => {
                held = self.src.resolve(dest);
                held.as_ref()
            }
            written => written,
        };
        let name = match dest {
            Object::Name(n) => n.as_slice(),
            Object::String(s) => s.bytes.as_slice(),
            _ => return None,
        };
        // A page full of links often names one destination many times: each name is looked up
        // in the document's name tree once.
        if let Some(known) = self.names.borrow().get(name) {
            return known.clone();
        }
        let found = self.map_dest(dest);
        self.names.borrow_mut().insert(name.to_vec(), found.clone());
        found
    }

    /// Rewrite `/P`, `/Dest` and GoTo actions on copied annotations.
    pub(crate) fn fix_annotations(&mut self, dst: &mut Document, annot_pages: &HashMap<ObjRef, ObjRef>) -> Result<(), OrganizeError> {
        for &a in &std::mem::take(&mut self.annots) {
            let src_dict = dst.get(a).as_dict().cloned();
            let Some(d) = src_dict else { continue };
            let mut d = d;
            if let Some(p) = annot_pages.get(&a) {
                d.set(b"P".to_vec(), Object::Ref(*p));
            }
            if self.within.is_some() {
                // Within one document every page a link goes to is there: a destination and an
                // action are copied whole (a GoTo's `/Next` chain too), their pages as
                // `page_within` gives them. A named destination stays a name, which the
                // document resolves as it does for the original link, unless it names a page
                // copied with the link (see `named_within`).
                for key in [&b"Dest"[..], b"A"] {
                    if let Some(value) = d.get(key).cloned() {
                        let named = if key == b"Dest" { self.named_within(&value) } else { None };
                        let copied = match named {
                            Some(written_out) => written_out,
                            None => self.copy_value(dst, &value, None)?,
                        };
                        d.set(key.to_vec(), copied);
                    }
                }
                dst.set(a, Object::Dict(d));
                continue;
            }
            if let Some(dest) = d.get(b"Dest").cloned() {
                let resolved = self.src.resolve(&dest);
                match self.map_dest(&resolved) {
                    Some(nd) => d.set(b"Dest".to_vec(), nd),
                    None => {
                        d.remove(b"Dest");
                    }
                }
            }
            if let Some(action) = d.get(b"A").cloned() {
                let action = self.src.resolve(&action);
                if let Some(ad) = action.as_dict() {
                    if ad.name(b"S") == Some(b"GoTo") {
                        let target = ad.get(b"D").map(|x| self.src.resolve(x));
                        match target.and_then(|t| self.map_dest(&t)) {
                            Some(nd) => {
                                let mut na = Dict::new();
                                na.set(b"S".to_vec(), Object::name("GoTo"));
                                na.set(b"D".to_vec(), nd);
                                d.set(b"A".to_vec(), Object::Dict(na));
                            }
                            None => {
                                d.remove(b"A");
                            }
                        }
                    } else if self.acts_on_none(&action) {
                        d.remove(b"A");
                    } else {
                        // Other actions (URI, Launch, JavaScript…) carry no page references. The
                        // copier lends its map out and takes it back with the new copies in it,
                        // so actions sharing an object share its one copy.
                        let mut c = Copier {
                            kept: self.kept.clone(),
                            named_fields: self.named_fields.clone(),
                            stream_budget: self.stream_budget.clone(),
                            ..Copier::new(self.src, std::mem::take(&mut self.map), HashMap::new())
                        };
                        let copied = c.copy_value(dst, &Object::Dict(ad.clone()), None);
                        self.map = c.map;
                        d.set(b"A".to_vec(), copied?);
                    }
                }
            }
            dst.set(a, Object::Dict(d));
        }
        Ok(())
    }
}

/// Copy `o` from `src` into `dst`, reusing the copies listed in `map` (source → destination), so
/// an object the copied pages already brought along (an ICC profile) is not stored twice.
pub(crate) fn copy_object(dst: &mut Document, src: &Document, o: &Object, map: HashMap<ObjRef, ObjRef>) -> Result<Object, OrganizeError> {
    Copier::new(src, map, HashMap::new()).copy_value(dst, o, None)
}
