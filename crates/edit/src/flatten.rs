//! Flatten (Acrobat: Fill & Sign ▸ flatten, Print production ▸ Flattener, Prepare form ▸
//! Flatten): annotation appearances become ordinary page content and the annotations go away.
//!
//! Each visible annotation's normal appearance (for check boxes and radio buttons, the one its
//! `/AS` selects) is drawn into the page with the matrix of ISO 32000-2 §12.5.5 (Algorithm 8.1:
//! the appearance's bounding box, transformed by its `/Matrix`, mapped onto `/Rect`). Hidden
//! annotations and replies are left alone (a reply is not shown on the page: [`is_reply`]);
//! links are kept (they have no ink and stay clickable). Flattened
//! comments take their pop-ups and replies with them; flattened widgets are removed from the
//! form's field tree. An annotation whose appearance cannot be drawn is not flattened: it stays
//! as it is, so no comment or field value is lost with nothing in its place.
//!
//! [`flatten_form`] flattens a form's fields all together or not at all, from the appearances
//! the file stores: it never draws one of its own.

use std::collections::{HashMap, HashSet};

use pdfcraft_cos::{Dict, Document, ObjRef, Object};

use crate::{EditError, check, page_list, place_tagged};

const HIDDEN: i64 = 2;
const NO_ROTATE: i64 = 16;
const NO_VIEW: i64 = 32;

/// A reply of type R: a markup annotation with an `/IRT` to the annotation it answers and an
/// `/RT` other than `/Group` (R is the default, so a missing, unknown or malformed `/RT` reads as
/// R, as the comment list reads it). It is shown in its comment's thread, never on the page
/// ("Interactive PDF processors shall not display replies to an annotation individually", ISO
/// 32000-2 Table 172), so flattening neither draws it nor builds it an appearance; it goes with
/// its comment. A `/RT /Group` member is part of its group's look and is flattened as any other
/// annotation. `/IRT` is a markup annotation's entry: a widget, link or pop-up with one is no
/// reply, and is flattened (or kept) as it would be without. Keep in step with hayro-interpret's
/// PdfCraft patch (81).
fn is_reply(doc: &Document, d: &Dict) -> bool {
    !matches!(d.name(b"Subtype"), Some(b"Widget" | b"Link" | b"Popup"))
        && d.get(b"IRT").is_some_and(|o| doc.resolve(o).as_dict().is_some())
        && d.get(b"RT").map(|o| doc.resolve(o)).as_deref().and_then(Object::as_name) != Some(b"Group")
}

fn nums(doc: &Document, o: Option<&Object>) -> Option<Vec<f64>> {
    let o = doc.resolve(o?);
    o.as_array()?.iter().map(|x| doc.resolve(x).as_f64()).collect()
}

/// The appearance stream to draw for an annotation, if it has one.
fn appearance(doc: &Document, d: &Dict) -> Option<ObjRef> {
    let ap = doc.resolve(d.get(b"AP")?);
    let n = ap.as_dict()?.get(b"N")?.clone();
    match &n {
        Object::Ref(r) if matches!(&*doc.get(*r), Object::Stream(_)) => Some(*r),
        _ => {
            let states = doc.resolve(&n);
            let state = pdfcraft_model::widget::appearance_state(doc, d)?;
            states.as_dict()?.get(&state)?.as_ref().filter(|r| matches!(&*doc.get(*r), Object::Stream(_)))
        }
    }
}

/// Whether a widget's field has a value: its `/V`, or the nearest one inherited through `/Parent`
/// (ISO 32000-2 §12.7.4.1). An empty string or array is no value. Past the depth limit the answer
/// is yes: a value that wasn't checked must not be removed.
fn has_value(doc: &Document, widget: &Dict) -> bool {
    let mut d = widget.clone();
    let mut seen = HashSet::new();
    for _ in 0..64 {
        if let Some(v) = d.get(b"V") {
            return match &*doc.resolve(v) {
                Object::Null => false,
                Object::String(s) => !s.to_text().is_empty(),
                Object::Array(a) => !a.is_empty(),
                _ => true,
            };
        }
        let Some(parent) = d.reference(b"Parent").filter(|p| seen.insert(*p)) else { return false };
        let Some(next) = doc.get(parent).as_dict().cloned() else { return false };
        d = next;
    }
    true
}

/// The appearance stream [`flatten_form`] bakes for a widget it is told to bake: its `/AP /N`
/// stream, or the one of a state dictionary that its `/AS` names. A caller compares it with the
/// one the viewer shows.
pub fn baked_appearance(doc: &Document, widget: &Dict) -> Option<ObjRef> {
    appearance(doc, widget)
}

/// Whether a stored look paints, as far as it could be read. Text counts as shown only in the
/// plain case: a show operator with something in it, in text render mode 0–2 or 4–6, with every
/// matrix on the way to it able to show it (each `cm`, `Tm` and form `/Matrix` invertible, a font
/// size and horizontal scale that aren't zero). Text that anything else may hide or reveal (`3 Tr`
/// invisible, `7 Tr` clip only, a matrix that collapses it) is there but not known to show: it
/// paints, its showing isn't known. What colour it is in and what clipping paths (`W`, `W*`)
/// leave of it are not looked into: a field's look clips to its box. The check is conservative:
/// a look in an unusual text state may make flattening refuse a valid form, never lose its data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LookPaint {
    /// It has an operator that paints; `text` whether one shows text (a string with something in
    /// it), `None` when it couldn't be read far enough to tell.
    Paints { text: Option<bool> },
    /// It paints nothing and shows no text, not even text that wouldn't show (or there is nothing
    /// to place it on): a viewer shows nothing for it.
    Empty,
    /// It couldn't be read to the end of what was needed (or placed: a look is empty only once
    /// read) (it couldn't be decoded, it is longer
    /// than one look may be, the allowance ran out, or the content parser skipped some of it or
    /// can't tell an inline image's end, which the renderer may still draw): whether it paints
    /// isn't known.
    Unknown,
}

/// How many bytes [`LookCheck`] decodes in all, over every look of a form.
const LOOK_BYTES: usize = 256 << 20;
/// How many operators and operands [`LookCheck`] reads in all, over every look of a form.
const LOOK_OPS: usize = 1_000_000;
/// The most bytes one look may decode to. The content parser holds an operator's operands until
/// it reads the operator, so this bounds what it holds for any look.
const LOOK_MAX_BYTES: usize = 1 << 20;

/// How many forms drawn inside looks [`LookCheck`] follows in all, over every look of a form: a
/// read look's forms are followed again for each start, without being read again.
const LOOK_VISITS: usize = 1_000_000;
/// How deep `q` may nest in one look as [`LookCheck`] follows what it saves ([`Ink`]); past it
/// whether text shows isn't known. The renderer saves up to 4096 states for a page and every form drawn in it,
/// so [`LOOK_DEPTH`] looks this deep stay below its limit: it brings back every `q`'s state.
const LOOK_SAVES: usize = 256;
/// How many bytes of resource names [`LookCheck`] keeps answers for, over every look of a form.
const RESOURCE_NAME_BYTES: usize = 1 << 20;

/// Where [`LookCheck`] starts reading a look: the look, the object whose resources it uses (for one
/// without its own), how deep, in what state, and on what page (whose properties a form without
/// resources of its own, here or drawn inside it, uses).
/// The page part is `None` for an answer that used nothing of the page, kept for every page, and
/// `Some(page)` otherwise, `Some(None)` being a page without resources: never the same key.
type Start = (ObjRef, Option<ObjRef>, usize, Ink, Option<Option<ObjRef>>);

/// The resources a look being read finds things in, each with the object they belong to:
/// `resources` for what it draws and the graphics states it sets (its own, or without the entry
/// its caller's), `properties` for its marked content's named properties (its own, or without the
/// entry the page's, as the renderer's `Resources::for_form` takes them), and the `page`'s.
#[derive(Clone, Copy)]
struct Scope<'a> {
    resources: Option<(&'a Dict, ObjRef)>,
    properties: Option<(&'a Dict, ObjRef)>,
    page: Option<(&'a Dict, ObjRef)>,
    /// Whether `resources` are the page's (a look without its own, or a form without its own
    /// drawn where they are): what it finds by name then depends on the page.
    resources_from_page: bool,
    /// Whether `properties` are the page's (a form without `/Resources` of its own).
    properties_from_page: bool,
}

/// Reads stored looks for [`bake_paint`] as the renderer draws them: in operator order, into each
/// form a look draws when it draws it, stopping at the first text shown, all against one allowance
/// of bytes decoded and operators and operands read, so a form can't make the check run for ever.
/// What a stream was read to say is kept ([`Scan`]), each operator charged once, and read further
/// only when a caller needs more of it; following what was kept again is charged one unit per
/// event to the same allowance. What a look paints is worked out for each start and kept for that
/// start.
pub struct LookCheck {
    bytes: usize,
    ops: usize,
    visits: usize,
    /// What each stream was read to say so far, by the stream.
    scans: HashMap<ObjRef, Scan>,
    /// Whether the renderer draws each form XObject so that it can show anything ([`opens`]).
    boxes: HashMap<ObjRef, bool>,
    /// What each graphics state or marked-content properties a look names tells
    /// ([`LookCheck::resource`]), by the resources' owner and the name.
    resources: HashMap<(Option<ObjRef>, Category, Vec<u8>), Told>,
    /// The bytes of names [`LookCheck::resources`] keeps; past [`RESOURCE_NAME_BYTES`] an answer
    /// is worked out again rather than kept, so the names a form repeats can't fill the memory.
    resource_bytes: usize,
    /// The most bytes of names [`LookCheck::resources`] keeps ([`RESOURCE_NAME_BYTES`]).
    resource_cap: usize,
    /// The forms whose reading looked something up by name in the page's resources (what it
    /// draws, a graphics state, marked content's properties; found or not). An answer that
    /// depends on none of them doesn't depend on the page.
    page_readers: HashSet<ObjRef>,
    /// What each look paints, by the look, for one without `/Resources` of its own the object
    /// whose resources it then uses (the same form may draw differently for two callers), the
    /// depth it was read from (how deep its forms could still be followed) and the state it starts
    /// in. An answer is reused only for that same start, and only while none of the forms it
    /// depends on is being read (a form being read isn't drawn again inside itself).
    known: HashMap<Start, (LookPaint, Vec<ObjRef>)>,
    /// The looks being read: a form drawing one of them again is a cycle.
    open: HashSet<ObjRef>,
}

/// What of the graphics state a look's text needs to show (`q` saves it, `Q` brings it back):
/// whether the text render mode paints it (0–2 or 4–6, ISO 32000-2 §9.3.6) with a fill or stroke
/// whose opacity is known to be full, the matrices drawn through so far are all invertible, and
/// the font size and horizontal scale aren't zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Ink {
    /// What the text render mode paints: [`FILLS`] and/or [`STROKES`]; 0 for nothing, or a mode
    /// not known.
    mode: u8,
    /// Whether the fill opacity (`/ca`) is known to be full.
    fill: bool,
    /// Whether the stroke opacity (`/CA`) is known to be full.
    stroke: bool,
    /// Whether no soft mask or blend mode that may hide it is in effect.
    blend: bool,
    matrix: bool,
    size: bool,
    scale: bool,
    /// Whether the state is followed at all: a `Q` for a `q` past [`LOOK_SAVES`] brings back a
    /// state that wasn't saved, and from then on nothing is known of it.
    followed: bool,
    /// Whether no optional content marked around it (`/OC … BDC`, here or where the form is drawn)
    /// may hide it. Marked content isn't saved by `q`: a form drawn inside it starts with it.
    layer: bool,
}

impl Ink {
    /// The state a widget's look starts in, once placed: text shows.
    fn start() -> Ink {
        Ink { mode: FILLS, fill: true, stroke: true, blend: true, matrix: true, size: true, scale: true, followed: true, layer: true }
    }

    fn shows(self) -> bool {
        let painted = (self.mode & FILLS != 0 && self.fill) || (self.mode & STROKES != 0 && self.stroke);
        painted && self.blend && self.matrix && self.size && self.scale && self.followed && self.layer
    }
}

/// A text render mode that fills the glyphs ([`Ink::mode`]).
const FILLS: u8 = 1;
/// A text render mode that strokes the glyphs ([`Ink::mode`]).
const STROKES: u8 = 2;

/// What `n Tr` paints ([`Ink::mode`]), its operand read as the renderer reads it: a number, a real
/// taken toward zero (`0.0` is 0, `2.5` is 2). 0 and 4 fill, 1 and 5 stroke, 2 and 6 both; any
/// other mode, or an operand that isn't a number, isn't known to paint.
fn shown_mode(op: &pdfcraft_content::Op) -> u8 {
    let mode = match op.back(0) {
        Some(Object::Int(n)) => *n,
        // `as` takes a real toward zero, as the renderer's does; reals here are finite.
        Some(Object::Real(r)) if r.is_finite() => *r as i64,
        _ => return 0,
    };
    match mode {
        0 | 4 => FILLS,
        1 | 5 => STROKES,
        2 | 6 => FILLS | STROKES,
        _ => 0,
    }
}

/// Whether `m` (a matrix's six numbers) is finite and invertible: it doesn't collapse what it
/// maps to a line or a point. Measured whatever its scale: the determinant against the lengths of
/// its two columns (the sine of the angle between them), so a tiny uniform scale passes.
fn invertible(m: [f64; 6]) -> bool {
    let (c1, c2) = (m[0].hypot(m[1]), m[2].hypot(m[3]));
    let det = m[0] * m[3] - m[1] * m[2];
    m.iter().all(|v| v.is_finite()) && c1 > 0.0 && c2 > 0.0 && (c1 * c2).is_finite() && (det.abs() / c1 / c2) > 1e-9
}

/// The six numbers of `op`'s operands (`cm`, `Tm`), if it has them.
fn matrix_of(op: &pdfcraft_content::Op) -> Option<[f64; 6]> {
    let mut m = [0.0; 6];
    for (k, slot) in m.iter_mut().enumerate() {
        *slot = op.num_back(5 - k)?;
    }
    Some(m)
}

/// Whether `op`'s last operand is a finite number other than zero.
fn nonzero(op: &pdfcraft_content::Op) -> bool {
    op.num_back(0).is_some_and(|n| n.is_finite() && n != 0.0)
}

/// One thing a look does that its check follows, in order.
#[derive(Clone, Debug)]
enum Event {
    /// An operator that paints, not text.
    Paint,
    /// An operator that shows text with something in it.
    Show,
    /// `Tr`: what its mode paints ([`Ink::mode`]).
    Mode(u8),
    /// `cm`: whether its matrix is invertible.
    Concat(bool),
    /// `BT`, which starts the text matrix afresh.
    Begin,
    /// `Tm`: whether its matrix is invertible.
    TextMatrix(bool),
    /// `Tf`: whether its size isn't zero.
    Size(bool),
    /// `Tz`: whether its scale isn't zero.
    Scale(bool),
    /// `gs`, with the graphics state's name (`None` for one without).
    State(Option<Vec<u8>>),
    /// `BMC` or `BDC`: whether it is known to mark optional content (its tag is `/OC`, or its
    /// properties are written in and are an optional content group or membership), or the name of
    /// the properties to look up.
    Mark(bool, Option<Vec<u8>>),
    /// `EMC`.
    EndMark,
    /// `q`.
    Save,
    /// `Q`.
    Restore,
    /// `Do`, with the XObject's name (`None` for one without).
    Draw(Option<Vec<u8>>),
}

impl Event {
    fn of(op: &pdfcraft_content::Op) -> Option<Event> {
        match op.op.as_slice() {
            b"Do" => Some(Event::Draw(op.last_name().map(<[u8]>::to_vec))),
            b"q" => Some(Event::Save),
            b"Q" => Some(Event::Restore),
            b"Tr" => Some(Event::Mode(shown_mode(op))),
            b"cm" => Some(Event::Concat(matrix_of(op).is_some_and(invertible))),
            b"BT" => Some(Event::Begin),
            b"Tm" => Some(Event::TextMatrix(matrix_of(op).is_some_and(invertible))),
            b"Tf" => Some(Event::Size(nonzero(op))),
            b"Tz" => Some(Event::Scale(nonzero(op))),
            b"gs" => Some(Event::State(op.last_name().map(<[u8]>::to_vec))),
            b"BMC" => Some(Event::Mark(false, None)),
            b"BDC" => {
                let inline = op.back(0).and_then(Object::as_dict).is_some_and(optional_group);
                Some(Event::Mark(op.name_back(1) == Some(b"OC") || inline, op.name_back(0).map(<[u8]>::to_vec)))
            }
            b"EMC" => Some(Event::EndMark),
            b"Tj" | b"TJ" | b"'" | b"\"" if crate::objects::paints(op) && !shows_nothing(op) => Some(Event::Show),
            _ if crate::objects::paints(op) && !shows_nothing(op) => Some(Event::Paint),
            _ => None,
        }
    }
}

/// What a stream has been read to say: its events up to where a caller stopped reading.
#[derive(Default)]
struct Scan {
    events: Vec<Event>,
    /// How many operators were read (each charged once): reading on starts after them.
    read: usize,
    /// Once its reading ended: whether some of it may paint unread (it couldn't be decoded, the
    /// allowance ran out, the parser skipped some, an inline image's end isn't known).
    end: Option<bool>,
}

/// One reading of a look: what it was found to do so far.
struct Walk {
    paints: bool,
    text: bool,
    /// Something wasn't read, or not known, which may paint or show text.
    unread: bool,
    /// A form drawing one still being read cut the reading short.
    cycle: bool,
    ink: Ink,
    /// Whether the text matrix (from `BT`, set by `Tm`) can show text.
    text_matrix: bool,
    /// What `q` saved (the text matrix too, as the renderer brings it back), up to
    /// [`LOOK_SAVES`].
    saves: Vec<(Ink, bool)>,
    /// The `q`s past that, not saved.
    unsaved: usize,
    /// A `Q` for one of those came: the state isn't followed from then on.
    lost: bool,
    /// For each marked-content sequence open, whether it marks optional content, up to
    /// [`LOOK_SAVES`].
    marks: Vec<bool>,
    /// The marked-content sequences open past that, each taken as optional content.
    unmarked: usize,
    /// The forms what was found depends on (this look and those it reached), up to
    /// [`LOOK_DEPS`]; `None` past that.
    deps: Option<Vec<ObjRef>>,
    /// Something was looked up by name in the page's resources ([`LookCheck::page_readers`]).
    reads_page: bool,
}

impl Walk {
    /// Whether no optional content marked in this look may hide what it draws now.
    fn visible(&self) -> bool {
        self.unmarked == 0 && !self.marks.contains(&true)
    }

    fn paint(&self) -> LookPaint {
        match (self.paints, !self.text && self.unread) {
            (true, true) => LookPaint::Paints { text: None },
            (true, false) => LookPaint::Paints { text: Some(self.text) },
            (false, true) => LookPaint::Unknown,
            (false, false) => LookPaint::Empty,
        }
    }
}

/// How deep [`LookCheck`] follows forms drawn inside a look.
const LOOK_DEPTH: usize = 8;
/// How many forms an answer [`LookCheck`] keeps may depend on; one depending on more isn't kept.
const LOOK_DEPS: usize = 64;

/// Add the forms `more` to those `deps` depends on: `None` (too many to say) stays so.
fn depend(deps: &mut Option<Vec<ObjRef>>, more: Option<Vec<ObjRef>>) {
    let joined = deps.take().zip(more).and_then(|(mut all, more)| {
        all.extend(more);
        all.sort_unstable();
        all.dedup();
        (all.len() <= LOOK_DEPS).then_some(all)
    });
    *deps = joined;
}

impl Default for LookCheck {
    fn default() -> Self {
        Self::within(LOOK_BYTES, LOOK_OPS)
    }
}

impl LookCheck {
    /// This check keeping answers for at most `bytes` of resource names.
    #[cfg(test)]
    pub(crate) fn keeping_names(mut self, bytes: usize) -> Self {
        self.resource_cap = bytes;
        self
    }

    /// A check that decodes at most `bytes` and reads at most `ops` operators and operands in
    /// all.
    pub fn within(bytes: usize, ops: usize) -> Self {
        Self {
            bytes,
            ops,
            visits: LOOK_VISITS,
            scans: HashMap::new(),
            boxes: HashMap::new(),
            resources: HashMap::new(),
            resource_bytes: 0,
            resource_cap: RESOURCE_NAME_BYTES,
            page_readers: HashSet::new(),
            known: HashMap::new(),
            open: HashSet::new(),
        }
    }

    /// What look `r` (`stream`) paints, starting in state `ink`, following the forms it
    /// draws (`Do`), `depth` deep, as the renderer finds them: in its own `/Resources` (all of
    /// them; present but not a dictionary, none), or without the entry in those in effect where it
    /// is drawn (`inherited`, with the object they belong to; for a widget's look, its page's). A
    /// form's text counts as the look's; an image paints, but whether it shows text isn't known; a
    /// form too deep, drawing itself, not found, or one the renderer wouldn't show isn't known.
    ///
    /// The answer comes with whether a form drawing one still being read cut the reading short,
    /// and the forms it depends on (`None`: too many). An answer a cycle cut short depends on the
    /// looks being read around it, so it is kept only for a look read from the top (`depth` 0,
    /// nothing around it); every other is kept for its start, with what it depends on.
    fn paint(
        &mut self,
        doc: &Document,
        r: ObjRef,
        stream: &pdfcraft_cos::Stream,
        inherited: Scope<'_>,
        depth: usize,
        ink: Ink,
    ) -> (LookPaint, bool, Option<Vec<ObjRef>>) {
        // As the renderer takes a form's resources: the entry, resolved, a dictionary or none.
        let none = Dict::new();
        let own = stream.dict.get(b"Resources").map(|o| doc.resolve(o));
        let own = own.as_deref().map(|o| o.as_dict().unwrap_or(&none));
        let page = inherited.page.map(|(_, owner)| owner);
        let key = (r, if own.is_some() { None } else { inherited.resources.map(|(_, owner)| owner) }, depth, ink, Some(page));
        // An answer that used nothing of the page is kept without it ([`LookCheck::page_readers`]).
        let anywhere = (key.0, key.1, key.2, key.3, None);
        for k in [anywhere, key] {
            if let Some((known, deps)) = self.known.get(&k).filter(|(_, deps)| !deps.iter().any(|d| self.open.contains(d))) {
                return (*known, false, Some(deps.clone()));
            }
        }
        if depth > LOOK_DEPTH {
            return (LookPaint::Unknown, false, Some(Vec::new()));
        }
        if !self.open.insert(r) {
            return (LookPaint::Unknown, true, Some(vec![r]));
        }
        let own = own.map(|d| (d, r));
        let scope = Scope {
            resources: own.or(inherited.resources),
            properties: own.or(inherited.page),
            page: inherited.page,
            resources_from_page: own.is_none() && inherited.resources_from_page,
            properties_from_page: own.is_none(),
        };
        let mut walk = Walk {
            paints: false,
            text: false,
            unread: false,
            cycle: false,
            ink,
            text_matrix: true,
            saves: Vec::new(),
            unsaved: 0,
            lost: false,
            marks: Vec::new(),
            unmarked: 0,
            deps: Some(vec![r]),
            reads_page: false,
        };
        // What was read of it before, then, if that didn't settle it, the rest as needed.
        let mut stopped = false;
        let mut i = 0;
        while let Some(event) = self.scans.get(&r).and_then(|s| s.events.get(i)).cloned() {
            i += 1;
            // Following it again is charged too: one unit an event, and one a byte of a name it
            // looks up (which is copied and hashed again).
            let named = match &event {
                Event::State(Some(n)) | Event::Mark(_, Some(n)) | Event::Draw(Some(n)) => n.len(),
                _ => 0,
            };
            let Some(left) = self.ops.checked_sub(named.saturating_add(1)) else {
                walk.unread = true;
                stopped = true;
                break;
            };
            self.ops = left;
            if self.step(doc, scope, depth, &mut walk, event) {
                stopped = true;
                break;
            }
        }
        if !stopped {
            match self.scans.get(&r).map_or((0, None), |s| (s.read, s.end)) {
                (_, Some(unread)) => walk.unread |= unread,
                (read, None) => self.read_on(doc, r, stream, read, (scope, depth), &mut walk),
            }
        }
        let paint = walk.paint();
        self.open.remove(&r);
        if walk.reads_page {
            self.page_readers.insert(r);
        }
        if let Some(deps) = walk.deps.as_ref().filter(|_| !walk.cycle || depth == 0) {
            let key = if deps.iter().any(|d| self.page_readers.contains(d)) { key } else { anywhere };
            self.known.insert(key, (paint, deps.clone()));
        }
        (paint, walk.cycle, walk.deps)
    }

    /// Read stream `r` on past its first `skip` operators (already read and charged), keeping
    /// what it says, until `walk` finds text or the stream ends.
    fn read_on(
        &mut self,
        doc: &Document,
        r: ObjRef,
        stream: &pdfcraft_cos::Stream,
        skip: usize,
        (scope, depth): (Scope<'_>, usize),
        walk: &mut Walk,
    ) {
        #[cfg(test)]
        LOOK_READS.with(|c| c.set(c.get().saturating_add(1)));
        // Bytes in an external file (`/F`) replace the stream's own: what it draws isn't known
        // here, and an empty embedded part proves nothing. Not followed.
        if stream.dict.get(b"F").is_some() {
            self.scans.entry(r).or_default().end = Some(true);
            walk.unread = true;
            return;
        }
        // What the decode spent, done or not, every filter stage's output counted, is charged.
        let allowed = self.bytes.min(LOOK_MAX_BYTES);
        let mut budget = pdfcraft_cos::DecodeBudget::new(allowed, 0);
        let decoded = budget.decode_strict(doc, stream);
        self.bytes = self.bytes.saturating_sub(allowed.saturating_sub(budget.remaining()));
        let Ok(content) = decoded else {
            self.scans.entry(r).or_default().end = Some(true);
            walk.unread = true;
            return;
        };
        let mut ops = pdfcraft_content::ops(&content);
        ops.by_ref().take(skip).for_each(drop);
        loop {
            let Some(op) = ops.next() else {
                let unread = ops.skipped() > 0 || ops.ambiguous_images() > 0;
                self.scans.entry(r).or_default().end = Some(unread);
                walk.unread |= unread;
                return;
            };
            let Some(left) = self.ops.checked_sub(op.operands.len().saturating_add(1)) else {
                self.scans.entry(r).or_default().end = Some(true);
                walk.unread = true;
                return;
            };
            self.ops = left;
            let scan = self.scans.entry(r).or_default();
            scan.read = scan.read.saturating_add(1);
            let Some(event) = Event::of(&op) else { continue };
            scan.events.push(event.clone());
            if self.step(doc, scope, depth, walk, event) {
                return;
            }
        }
    }

    /// Follow one `event` of a look being read; `true` once it has shown text.
    fn step(&mut self, doc: &Document, scope: Scope<'_>, depth: usize, walk: &mut Walk, event: Event) -> bool {
        if walk.lost {
            walk.ink.followed = false;
        }
        let shown = self.follow(doc, scope, depth, walk, event);
        if walk.lost {
            walk.ink.followed = false;
        }
        shown
    }

    /// [`LookCheck::step`], before a lost state is marked.
    fn follow(&mut self, doc: &Document, scope: Scope<'_>, depth: usize, walk: &mut Walk, event: Event) -> bool {
        match event {
            Event::Paint => walk.paints = true,
            // Text paints whether or not it shows; it counts as shown only in the plain case.
            Event::Show if walk.ink.shows() && walk.text_matrix && walk.visible() => {
                walk.paints = true;
                walk.text = true;
                return true;
            }
            Event::Show => (walk.paints, walk.unread) = (true, true),
            Event::Mode(shows) => walk.ink.mode = shows,
            // A matrix that collapses what it maps does so for everything drawn through it.
            Event::Concat(invertible) => walk.ink.matrix &= invertible,
            Event::Begin => walk.text_matrix = true,
            Event::TextMatrix(invertible) => walk.text_matrix = invertible,
            Event::Size(nonzero) => walk.ink.size = nonzero,
            Event::Scale(nonzero) => walk.ink.scale = nonzero,
            // A graphics state may set the font and its size (`/Font`); one that does, or that
            // can't be found, leaves the size unknown until the next `Tf`.
            Event::State(name) => {
                walk.reads_page |= scope.resources_from_page;
                let told = self.resource(doc, scope.resources, Category::State, name.as_deref());
                let ink = &mut walk.ink;
                for (slot, set) in
                    [(&mut ink.size, told.size), (&mut ink.fill, told.fill), (&mut ink.stroke, told.stroke), (&mut ink.blend, told.blend)]
                {
                    if let Some(set) = set {
                        *slot = set;
                    }
                }
            }
            Event::Mark(optional, name) => {
                walk.reads_page |= name.is_some() && scope.properties_from_page;
                let optional = optional || (name.is_some() && !self.resource(doc, scope.properties, Category::Properties, name.as_deref()).plain);
                if walk.marks.len() < LOOK_SAVES {
                    walk.marks.push(optional);
                } else {
                    walk.unmarked = walk.unmarked.saturating_add(1);
                }
            }
            // One without a `BMC` or `BDC` does nothing.
            Event::EndMark if walk.unmarked > 0 => walk.unmarked -= 1,
            Event::EndMark => {
                walk.marks.pop();
            }
            Event::Save if walk.saves.len() < LOOK_SAVES => walk.saves.push((walk.ink, walk.text_matrix)),
            Event::Save => {
                walk.unsaved = walk.unsaved.saturating_add(1);
                walk.ink.mode = 0;
            }
            // A `Q` for an unsaved `q` brings back a state not followed: nothing of it is known for
            // the rest of the look. One without a `q` does nothing.
            Event::Restore if walk.unsaved > 0 => {
                walk.unsaved -= 1;
                walk.lost = true;
            }
            Event::Restore => (walk.ink, walk.text_matrix) = walk.saves.pop().unwrap_or((walk.ink, walk.text_matrix)),
            Event::Draw(name) => {
                let Some(left) = self.visits.checked_sub(1) else {
                    walk.unread = true;
                    return false;
                };
                self.visits = left;
                walk.reads_page |= scope.resources_from_page;
                let ink = Ink { layer: walk.ink.layer && walk.visible(), ..walk.ink };
                let (drawn, cut, deps) = self.drawn(doc, scope, name.as_deref(), depth, ink);
                walk.cycle |= cut;
                depend(&mut walk.deps, deps);
                match drawn {
                    LookPaint::Paints { text: Some(true) } => {
                        walk.paints = true;
                        walk.text = true;
                        return true;
                    }
                    LookPaint::Paints { text: Some(false) } => walk.paints = true,
                    LookPaint::Paints { text: None } => (walk.paints, walk.unread) = (true, true),
                    LookPaint::Empty => {}
                    LookPaint::Unknown => walk.unread = true,
                }
            }
        }
        false
    }

    /// Whether the graphics state or marked-content properties `name` of `resources` leaves the
    /// text as it was: a graphics state found without `/Font` (one setting the font and its size,
    /// or one not found, leaves the size unknown); properties that aren't an optional content
    /// group or membership (found or not: a name that isn't one marks nothing). Read where they
    /// are (direct dictionaries borrowed, references followed) and kept by owner and name.
    fn resource(&mut self, doc: &Document, resources: Option<(&Dict, ObjRef)>, category: Category, name: Option<&[u8]>) -> Told {
        let Some(name) = name else {
            return if category == Category::Properties { Told { plain: true, ..Told::default() } } else { Told::unknown() };
        };
        let key = (resources.map(|(_, owner)| owner), category, name.to_vec());
        if let Some(&known) = self.resources.get(&key) {
            return known;
        }
        #[cfg(test)]
        RESOURCE_READS.with(|c| c.set(c.get().saturating_add(1)));
        let read = |d: Option<&Dict>| d.map(|d| (font_size(doc, d), alpha(d), optional_group(d)));
        let found = resources.and_then(|(r, _)| entry(doc, r, category.key(), |c| c.and_then(|c| entry(doc, c, name, read))));
        let plain = match (category, found) {
            // No `/Font`: the size stays as it was. One as the renderer reads it (`[font size]`):
            // whether its size isn't zero. One it can't read: unknown.
            (Category::State, Some((size, (fill, stroke, blend), _))) => Told { size: size.and_then(|s| s), fill, stroke, blend, plain: false },
            // A state not found: nothing of the text is known after it.
            (Category::State, None) => Told::unknown(),
            (Category::Properties, found) => Told { plain: !found.is_some_and(|(.., optional)| optional), ..Told::default() },
        };
        if let Some(total) = self.resource_bytes.checked_add(name.len()).filter(|t| *t <= self.resource_cap) {
            self.resource_bytes = total;
            self.resources.insert(key, plain);
        }
        plain
    }

    /// What the XObject `name` of `scope`'s resources paints when a look draws it in state `ink`,
    /// as the renderer takes it: an image paints, showing text or not, which isn't known; a form
    /// it shows ([`opens`]) paints what it paints. A form it wouldn't show, another kind of
    /// XObject or one not found isn't known.
    fn drawn(&mut self, doc: &Document, scope: Scope<'_>, name: Option<&[u8]>, depth: usize, ink: Ink) -> (LookPaint, bool, Option<Vec<ObjRef>>) {
        let xobjects = scope.resources.and_then(|(r, _)| r.get(b"XObject")).map(|x| doc.resolve(x));
        let Some(r) = name.and_then(|n| xobjects.as_deref().and_then(Object::as_dict)?.get(n)?.as_ref()) else {
            return (LookPaint::Unknown, false, Some(Vec::new()));
        };
        let object = doc.get(r);
        let Object::Stream(form) = &*object else { return (LookPaint::Unknown, false, Some(Vec::new())) };
        // The subtype as the renderer reads it, through a reference too.
        let subtype = form.dict.get(b"Subtype").map(|o| doc.resolve(o));
        match subtype.as_deref().and_then(Object::as_name) {
            Some(b"Form") if self.opens(doc, r, &form.dict) => self.paint(doc, r, form, scope, depth.saturating_add(1), ink),
            Some(b"Image") => (LookPaint::Paints { text: None }, false, Some(Vec::new())),
            _ => (LookPaint::Unknown, false, Some(Vec::new())),
        }
    }

    /// Whether the renderer opens form `r` (`dict`) and shows what it draws whatever the optional
    /// content state: it has a `/BBox` of four numbers (hayro's `FormXObject::new` refuses one
    /// without) that has width and height, a `/Matrix` that is invertible (or none: six numbers
    /// or it is none, as the renderer reads it), and no `/OC` dictionary (which may hide it).
    /// Checked once per form.
    fn opens(&mut self, doc: &Document, r: ObjRef, dict: &Dict) -> bool {
        if let Some(&opens) = self.boxes.get(&r) {
            return opens;
        }
        #[cfg(test)]
        BOX_CHECKS.with(|c| c.set(c.get().saturating_add(1)));
        let oc = dict.get(b"OC").map(|o| doc.resolve(o));
        let wide = renderer_box(doc, dict).is_some_and(|b| (b[2] - b[0]).abs() > 0.0 && (b[3] - b[1]).abs() > 0.0);
        let opens = wide && invertible(form_matrix(doc, dict)) && !oc.as_deref().is_some_and(|o| o.as_dict().is_some());
        self.boxes.insert(r, opens);
        opens
    }
}

/// What a graphics state's `/Font` says of the font size, as the renderer reads it: `None` for no
/// `/Font`; `Some(true)` for `[font size]` with a finite size other than zero; `Some(false)` for a
/// zero size or an entry it can't read.
fn font_size(doc: &Document, state: &Dict) -> Option<Option<bool>> {
    // A direct array borrowed, a referenced one through the document; its length checked first.
    let size_of = |a: &[Object]| -> Option<f64> {
        match a {
            [_, indirect @ Object::Ref(_)] => doc.resolve(indirect).as_f64(),
            [_, direct] => direct.as_f64(),
            _ => None,
        }
    };
    let size = match state.get(b"Font")? {
        indirect @ Object::Ref(_) => doc.resolve(indirect).as_array().and_then(|a| size_of(a)),
        direct => direct.as_array().and_then(|a| size_of(a)),
    };
    Some(Some(size.is_some_and(|n| n.is_finite() && n != 0.0)))
}

/// What graphics state `d` sets of the fill opacity (`/ca`), the stroke opacity (`/CA`) and the
/// blend (soft mask, blend mode): `None` for what it doesn't set, else whether text still shows.
fn alpha(d: &Dict) -> (Option<bool>, Option<bool>, Option<bool>) {
    // Full only at 1; a value that isn't a number isn't known to be. A soft mask other than /None
    // or a blend mode other than /Normal (or /Compatible) may hide it.
    let opacity = |k: &[u8]| d.get(k).map(|o| o.as_f64() == Some(1.0));
    let mask = d.get(b"SMask").map(|o| o.as_name() == Some(b"None".as_slice()));
    let mode = d.get(b"BM").map(|o| matches!(o.as_name(), Some(b"Normal" | b"Compatible")));
    let blend = match (mask, mode) {
        (None, None) => None,
        (a, b) => Some(a.unwrap_or(true) && b.unwrap_or(true)),
    };
    (opacity(b"ca"), opacity(b"CA"), blend)
}

/// What a named graphics state or marked-content properties tell the check: for a graphics state,
/// what it sets of the font size, the fill and stroke opacity and the blend (`None`: leaves it as
/// it was; `Some(known)`: whether it is known to let text show); for properties, whether they are
/// plain (mark no optional content).
#[derive(Clone, Copy, Debug, Default)]
struct Told {
    size: Option<bool>,
    fill: Option<bool>,
    stroke: Option<bool>,
    blend: Option<bool>,
    plain: bool,
}

impl Told {
    /// Everything unknown: a graphics state that can't be found.
    fn unknown() -> Told {
        Told { size: Some(false), fill: Some(false), stroke: Some(false), blend: Some(false), plain: false }
    }
}

/// The kinds of named resources a look's check reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Category {
    /// `/ExtGState`.
    State,
    /// `/Properties`.
    Properties,
}

impl Category {
    fn key(self) -> &'static [u8] {
        match self {
            Category::State => b"ExtGState",
            Category::Properties => b"Properties",
        }
    }
}

/// `f` of the dictionary at `dict`'s `key`: a direct one borrowed, a referenced one through the
/// document; `None` for none or another kind of object.
fn entry<R>(doc: &Document, dict: &Dict, key: &[u8], f: impl FnOnce(Option<&Dict>) -> R) -> R {
    match dict.get(key) {
        Some(indirect @ Object::Ref(_)) => f(doc.resolve(indirect).as_dict()),
        Some(direct) => f(direct.as_dict()),
        None => f(None),
    }
}

/// Whether `d` is an optional content group or membership (`/Type /OCG` or `/OCMD`).
fn optional_group(d: &Dict) -> bool {
    matches!(d.name(b"Type"), Some(b"OCG" | b"OCMD"))
}

/// The `N` numbers of `dict`'s `key`, an array of exactly that many, read where it is (a direct
/// one borrowed; a referenced one, and referenced numbers, through the document, along a chain of
/// references as far as it follows one), its length checked before any number is read.
fn numbers<const N: usize>(doc: &Document, dict: &Dict, key: &[u8]) -> Option<[f64; N]> {
    let read = |a: &[Object]| -> Option<[f64; N]> {
        if a.len() != N {
            return None;
        }
        let mut out = [0.0; N];
        for (slot, x) in out.iter_mut().zip(a) {
            *slot = match x {
                indirect @ Object::Ref(_) => doc.resolve(indirect).as_f64()?,
                direct => direct.as_f64()?,
            };
        }
        Some(out)
    };
    match dict.get(key)? {
        // Followed as far as the document follows a chain of references.
        indirect @ Object::Ref(_) => {
            #[cfg(test)]
            ARRAYS_LOOKED_UP.with(|c| c.set(c.get().saturating_add(1)));
            read(doc.resolve(indirect).as_array()?)
        }
        direct => read(direct.as_array()?),
    }
}

/// Form `dict`'s `/BBox` at the precision the renderer reads it (hayro keeps it as `f32`): each
/// coordinate rounded to `f32`, all finite. A box whose sides differ only beyond `f32` precision
/// has no width there, so it can't count as one that shows anything.
fn renderer_box(doc: &Document, dict: &Dict) -> Option<[f64; 4]> {
    // The cast is the point: f64 -> f32 rounds (and overflows to infinity) as the renderer's read.
    #[allow(clippy::cast_possible_truncation)]
    let b = numbers::<4>(doc, dict, b"BBox")?.map(|v| f64::from(v as f32));
    b.iter().all(|v| v.is_finite()).then_some(b)
}

/// Whether the renderer's `f32` box (which it clips form `dict` to) agrees with the box the file
/// stores: it has width and height, and its origin and sides are within 0.1% of the box's size of
/// the stored ones. Where it doesn't, a bake by the stored box isn't what the viewer shows.
fn renderer_agrees(doc: &Document, dict: &Dict) -> bool {
    let (Some(b), Some(shown)) = (numbers::<4>(doc, dict, b"BBox"), renderer_box(doc, dict)) else { return false };
    let size = (b[2] - b[0]).abs().max((b[3] - b[1]).abs());
    let wide = (shown[2] - shown[0]).abs() > 0.0 && (shown[3] - shown[1]).abs() > 0.0;
    wide && size > 0.0 && b.iter().zip(shown).all(|(file, kept)| (file - kept).abs() <= 1e-3 * size)
}

/// Form `dict`'s `/Matrix` as the renderer reads it: six numbers, or none (the identity).
fn form_matrix(doc: &Document, dict: &Dict) -> [f64; 6] {
    numbers::<6>(doc, dict, b"Matrix").unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0])
}

/// The smallest upright box holding form `dict`'s `/BBox` once its `/Matrix` maps it (Algorithm
/// 8.1 step 1), as a widget's look is placed: the `/BBox` must be four numbers, and the box finite
/// with width and height. Whether the whole placement collapses is [`placement`]'s to say.
fn form_box(doc: &Document, dict: &Dict) -> Option<[f64; 4]> {
    // Placed by the box the file stores, so any reader draws the baked look as the file says.
    // Whether the viewer shows it the same is [`renderer_agrees`]'s to say, for a flatten that can
    // refuse.
    let b = numbers::<4>(doc, dict, b"BBox")?;
    let m = form_matrix(doc, dict);
    let pts = [(b[0], b[1]), (b[2], b[1]), (b[0], b[3]), (b[2], b[3])].map(|(x, y)| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]));
    let (x0, x1) = pts.iter().fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p.0), b.max(p.0)));
    let (y0, y1) = pts.iter().fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p.1), b.max(p.1)));
    // Not "<= 0.0": NaN must fail too.
    ((x1 - x0) > 0.0 && (y1 - y0) > 0.0 && [x0, x1, y0, y1, x1 - x0, y1 - y0].iter().all(|v| v.is_finite())).then_some([x0, y0, x1, y1])
}

/// Whether `op` shows text that is all empty strings (`() Tj`, `[] TJ`, `[() 5] TJ`, an empty
/// `'` or `"`): it paints nothing.
fn shows_nothing(op: &pdfcraft_content::Op) -> bool {
    let empty = |o: &Object| o.as_string().is_some_and(|s| s.bytes.is_empty());
    match op.op.as_slice() {
        b"Tj" | b"'" | b"\"" => op.operands.last().is_some_and(empty),
        b"TJ" => op.operands.last().and_then(Object::as_array).is_some_and(|a| a.iter().all(|o| empty(o) || o.as_f64().is_some())),
        _ => false,
    }
}

/// Whether baking a widget draws something: it has a stored appearance ([`baked_appearance`])
/// that can be placed (a bounding box with area) on a `/Rect` with area, whose content paints
/// (an operator that paints, as copying page objects tells them), as `looks` reads it, the
/// widget's `page` giving the resources a look without its own uses. Without a stored look it is
/// empty; one that can't be placed isn't known to show nothing, and isn't empty.
pub fn bake_paint(doc: &Document, widget: &Dict, page: Option<&pdfcraft_model::Page>, looks: &mut LookCheck) -> LookPaint {
    let Some(ap) = appearance(doc, widget) else { return LookPaint::Empty };
    let look = doc.get(ap);
    // A look is empty only once read, or when the renderer wouldn't draw it: one that isn't a
    // stream, or that it draws but that can't be placed (no `/Rect` with area, a matrix it can't
    // be placed by), isn't known to show nothing.
    let Object::Stream(stream) = &*look else { return LookPaint::Unknown };
    // A look the renderer doesn't draw at all shows nothing: an annotation's appearance needs a
    // `/BBox` of four numbers with width and height (as f32) for hayro to draw it. One whose box
    // f32 can't hold isn't known.
    if numbers::<4>(doc, &stream.dict, b"BBox").is_none() {
        return LookPaint::Empty;
    }
    match renderer_box(doc, &stream.dict) {
        None => return LookPaint::Unknown,
        Some(b) if !((b[2] - b[0]).abs() > 0.0 && (b[3] - b[1]).abs() > 0.0) => return LookPaint::Empty,
        Some(_) => {}
    }
    let rect = numbers::<4>(doc, widget, b"Rect").filter(|r| (r[2] - r[0]).abs() > 0.0 && (r[3] - r[1]).abs() > 0.0);
    let Some(r) = rect else { return LookPaint::Unknown };
    if placement(doc, &stream.dict, [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])]).is_none() {
        return LookPaint::Unknown;
    }
    // Baked, it is placed by the file's box; the renderer clips it to that box as f32, and the
    // two must agree for what is baked to be what the viewer shows.
    if !renderer_agrees(doc, &stream.dict) {
        return LookPaint::Unknown;
    }
    let resources = page.and_then(|p| p.dict.get(b"Resources").map(|o| (doc.resolve(o), p.obj)));
    let resources = resources.as_ref().and_then(|(d, owner)| d.as_dict().map(|d| (d, *owner)));
    // A look whose optional content may hide it isn't known to show.
    let oc = stream.dict.get(b"OC").map(|o| doc.resolve(o));
    if oc.as_deref().is_some_and(|o| o.as_dict().is_some()) {
        return LookPaint::Unknown;
    }
    // Placed, it doesn't collapse ([`placement`]): its text can show.
    let scope = Scope { resources, properties: resources, page: resources, resources_from_page: true, properties_from_page: true };
    looks.paint(doc, ap, stream, scope, 0, Ink::start()).0
}

/// Why a widget to bake can't be, checked before anything is drawn: its stored look has `?` in
/// it, or it has no area (`rect`) to show it in.
fn look_blocker(widget: &Dict, rect: Option<[f64; 4]>) -> Option<Blocker> {
    pdfcraft_fonts::undrawn_mark(widget)
        .map(|_| Blocker::Undrawn)
        .or_else(|| rect.filter(|r| r[2] - r[0] < 1e-9 || r[3] - r[1] < 1e-9).map(|_| Blocker::NoAppearance))
}

/// Look `ap` as `Do` can draw it: `Do` draws only a form XObject, which the renderer tells by its
/// `/Subtype` (an annotation's look it draws whatever that says). One that says `/Form` is drawn
/// as it is; another is drawn from a copy that does, the look itself left as it was, one copy for
/// every annotation sharing it (`copies`, by look). `None` for one that isn't a stream.
fn drawable(doc: &mut Document, ap: ObjRef, copies: &mut HashMap<ObjRef, ObjRef>) -> Option<ObjRef> {
    if let Some(&copy) = copies.get(&ap) {
        return Some(copy);
    }
    let look = doc.get(ap);
    let Object::Stream(s) = &*look else { return None };
    if s.dict.get(b"Subtype").is_some_and(|o| doc.resolve(o).as_name() == Some(b"Form")) {
        return Some(ap);
    }
    let mut dict = s.dict.clone();
    dict.set(b"Type".to_vec(), Object::Name(b"XObject".to_vec()));
    dict.set(b"Subtype".to_vec(), Object::Name(b"Form".to_vec()));
    let copy = doc.add(Object::Stream(pdfcraft_cos::Stream { dict, raw: s.raw.clone() }));
    copies.insert(ap, copy);
    Some(copy)
}

/// Placement matrix `m` as the operands of `cm`, each number written so it reads back exactly
/// (the shortest decimal that parses to the same value); `None` when they can't keep it: a number
/// that isn't finite, or one that reads back as zero or makes the matrix collapse.
pub(crate) fn placement_cm(m: [f64; 6]) -> Option<String> {
    let words = m.map(crate::marks::matrix_number);
    let back = words.clone().map(|w| w.parse::<f64>().ok());
    let back: Vec<f64> = back.into_iter().collect::<Option<_>>()?;
    let kept = back.iter().zip(m).all(|(b, v)| b.is_finite() && *b == v && (*b == 0.0) == (v == 0.0));
    let back: [f64; 6] = back.try_into().ok()?;
    (kept && invertible(back)).then(|| words.join(" "))
}

/// Algorithm 8.1: the matrix that maps the form's bounding box onto the annotation rectangle,
/// if the whole placement (the form's `/Matrix`, then that) is finite and invertible whatever its
/// scale ([`invertible`]): a `/Matrix` that the mapping onto `rect` makes well conditioned again
/// is placed; one that collapses the look isn't.
pub(crate) fn placement(doc: &Document, form: &Dict, rect: [f64; 4]) -> Option<[f64; 6]> {
    // An empty appearance (e.g. replies) has no box: nothing to draw.
    let [x0, y0, x1, y1] = form_box(doc, form)?;
    let (sx, sy) = ((rect[2] - rect[0]) / (x1 - x0), (rect[3] - rect[1]) / (y1 - y0));
    let a = [sx, 0.0, 0.0, sy, rect[0] - x0 * sx, rect[1] - y0 * sy];
    let f = form_matrix(doc, form);
    let whole = [f[0] * sx, f[1] * sy, f[2] * sx, f[3] * sy, f[4] * sx + a[4], f[5] * sy + a[5]];
    (a.iter().all(|v| v.is_finite()) && invertible(whole)).then_some(a)
}

/// `m` followed by a turn of `degrees` (the page's /Rotate) about the upper-left corner of
/// `rect`: a NoRotate annotation stays upright on a rotated page (ISO 32000-2 §12.5.3), its
/// upper-left corner where it was, which is how MuPDF and Poppler draw it.
fn upright(m: [f64; 6], degrees: i64, rect: [f64; 4]) -> [f64; 6] {
    let (sin, cos) = match degrees.rem_euclid(360) {
        90 => (1.0, 0.0),
        180 => (0.0, -1.0),
        270 => (-1.0, 0.0),
        _ => return m,
    };
    let (px, py) = (rect[0], rect[3]);
    let t = [cos, sin, -sin, cos, px - px * cos + py * sin, py - px * sin - py * cos];
    [
        m[0] * t[0] + m[1] * t[2],
        m[0] * t[1] + m[1] * t[3],
        m[2] * t[0] + m[3] * t[2],
        m[2] * t[1] + m[3] * t[3],
        m[4] * t[0] + m[5] * t[2] + t[4],
        m[4] * t[1] + m[5] * t[3] + t[5],
    ]
}

#[derive(Clone, Copy)]
enum Which {
    /// Every comment and/or every form field.
    Comments { comments: bool, fields: bool },
    /// Fill & Sign text, marks and signatures only.
    FillSign,
}

fn selected(doc: &Document, d: &Dict, which: Which) -> bool {
    let subtype = d.name(b"Subtype").unwrap_or_default();
    match which {
        // Comments are what the comment list calls comments: links, pop-ups and the non-markup
        // multimedia and print-production annotations (3D, Screen, Movie, RichMedia,
        // PrinterMark, TrapNet, Watermark) are neither comments nor fields, and stay (#3087).
        Which::Comments { comments, fields } => {
            if subtype == b"Widget" {
                fields
            } else {
                comments && pdfcraft_annot::is_comment_subtype(&String::from_utf8_lossy(subtype))
            }
        }
        Which::FillSign => !matches!(subtype, b"Link" | b"Popup" | b"Widget") && pdfcraft_annot::is_fill_sign(doc, d),
    }
}

/// An XObject name that is not already on the page, so a later flatten cannot replace `PCFl0`.
fn xobject_name(existing: &Dict, pending: &Dict, n: &mut u32) -> String {
    loop {
        let name = format!("PCFl{n}");
        if *n == u32::MAX {
            return format!("PCFl{}", existing.len().saturating_add(pending.len()));
        }
        *n += 1;
        if !existing.contains(name.as_bytes()) && !pending.contains(name.as_bytes()) {
            return name;
        }
    }
}

/// Copy usable property resources, including inherited resources supplied by the page model.
/// Invalid data must stay intact rather than being replaced while transferring membership.
fn properties(doc: &Document, page: &Dict) -> Option<Dict> {
    let Some(resources) = page.get(b"Resources") else { return Some(Dict::new()) };
    let resources = doc.resolve(resources);
    let Object::Dict(resources) = &*resources else { return None };
    let Some(properties) = resources.get(b"Properties") else { return Some(Dict::new()) };
    match &*doc.resolve(properties) {
        Object::Dict(properties) => Some(properties.clone()),
        _ => None,
    }
}

/// Validate an ISO 32000-1 §8.11.2.2 `/VE` visibility expression within recursion depth 16
/// and a shared node-visit `budget`.
fn valid_ve(doc: &Document, expr: &Object, depth: usize, budget: &mut usize) -> bool {
    if depth > 16 || *budget == 0 {
        return false;
    }
    *budget -= 1;
    let resolved = doc.resolve(expr);
    if let Some(arr) = resolved.as_array() {
        let [op, rest @ ..] = arr.as_slice() else { return false };
        let op_obj = doc.resolve(op);
        let Some(name) = op_obj.as_name() else { return false };
        match (name, rest) {
            (b"Not", [operand]) => valid_ve(doc, operand, depth + 1, budget),
            (b"And" | b"Or", [_, ..]) => rest.iter().all(|o| valid_ve(doc, o, depth + 1, budget)),
            _ => false,
        }
    } else if depth > 0 {
        expr.as_ref().is_some_and(|r| matches!(&*doc.get(r), Object::Dict(d) if d.name(b"Type") == Some(b"OCG")))
    } else {
        false
    }
}

/// Validate an `/OCMD` dictionary's `/P` policy and `/VE` visibility expression, if present.
fn valid_ocmd(doc: &Document, d: &Dict) -> bool {
    if let Some(p) = d.get(b"P")
        && !matches!(doc.resolve(p).as_name(), Some(b"AllOn" | b"AnyOn" | b"AnyOff" | b"AllOff"))
    {
        return false;
    }
    if let Some(ve) = d.get(b"VE")
        && !valid_ve(doc, ve, 0, &mut 4096)
    {
        return false;
    }
    true
}

/// Preserve the stored value, not a reconstructed membership dictionary. A direct inline
/// dictionary lacks an indirect reference (ObjRef) to identify it in page resources, and an
/// OCMD with a malformed or overly deep `/VE` expression stays on the annotation.
fn transferable(doc: &Document, annotation: &Dict, usable_properties: bool) -> bool {
    let Some(membership) = annotation.get(b"OC") else { return true };
    if !usable_properties {
        return false;
    }
    match &*doc.resolve(membership) {
        Object::Dict(d) => match d.name(b"Type") {
            Some(b"OCG") => membership.as_ref().is_some(),
            Some(b"OCMD") => valid_ocmd(doc, d),
            _ => false,
        },
        _ => false,
    }
}

#[derive(Default)]
struct Retained {
    refs: HashSet<ObjRef>,
    inline: HashSet<usize>,
}

impl Retained {
    fn contains(&self, index: usize, entry: &Object) -> bool {
        self.inline.contains(&index) || entry.as_ref().is_some_and(|r| self.refs.contains(&r))
    }

    fn insert(&mut self, index: usize, entry: &Object) {
        if let Some(r) = entry.as_ref() {
            self.refs.insert(r);
        } else {
            self.inline.insert(index);
        }
    }
}

/// Retained annotations keep their replies and pop-ups, including transitive reply chains.
///
/// Retention is strictly downward (parent -> child/reply/popup). A non-transferable child does not
/// keep its transferable parent, matching the engine invariant for undrawn children (#1794).
fn retained_annotations(doc: &Document, list: &[Object], usable_properties: bool) -> Retained {
    let mut children: HashMap<ObjRef, Vec<ObjRef>> = HashMap::new();
    let mut inline_children: HashMap<ObjRef, Vec<usize>> = HashMap::new();
    let mut pending = Vec::new();
    let mut retained = Retained::default();
    for (k, entry) in list.iter().enumerate() {
        let object = doc.resolve(entry);
        let Some(annotation) = object.as_dict() else { continue };
        let not_transferable = !transferable(doc, annotation, usable_properties);
        if let Some(reference) = entry.as_ref() {
            if not_transferable {
                pending.push(reference);
            }
            if let Some(parent) = annotation.reference(b"IRT") {
                children.entry(parent).or_default().push(reference);
            }
            if annotation.name(b"Subtype") == Some(b"Popup")
                && let Some(parent) = annotation.reference(b"Parent")
            {
                children.entry(parent).or_default().push(reference);
            }
        } else {
            if not_transferable {
                retained.inline.insert(k);
            }
            if let Some(parent) = annotation.reference(b"IRT") {
                inline_children.entry(parent).or_default().push(k);
            }
            if annotation.name(b"Subtype") == Some(b"Popup")
                && let Some(parent) = annotation.reference(b"Parent")
            {
                inline_children.entry(parent).or_default().push(k);
            }
        }
    }
    while let Some(current) = pending.pop() {
        if !retained.refs.insert(current) {
            continue;
        }
        if let Some(kids) = children.get(&current) {
            pending.extend(kids.iter().copied());
        }
        if let Some(inline_kids) = inline_children.get(&current) {
            retained.inline.extend(inline_kids.iter().copied());
        }
    }
    retained
}

/// A Properties resource name that is not already on the page or in `pending`.
fn property_name(existing: &Dict, pending: &Dict, n: &mut u64) -> Option<String> {
    loop {
        let name = format!("PCFlOC{n}");
        *n = n.checked_add(1)?;
        if !existing.contains(name.as_bytes()) && !pending.contains(name.as_bytes()) {
            return Some(name);
        }
    }
}

/// Flatten comments and/or form fields on `pages`. Returns how many annotations were merged
/// into page content.
pub fn flatten(doc: &mut Document, pages: &[usize], comments: bool, fields: bool) -> Result<usize, EditError> {
    flatten_which(doc, pages, Which::Comments { comments, fields })
}

/// Why [`flatten_form`] can't bake a widget from its stored appearance, so it flattens no field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocker {
    /// It is hidden (Hidden or NoView): not on the page.
    Hidden,
    /// Its optional content can't be carried into the page content.
    OptionalContent,
    /// The viewer shows something for it that no stored appearance can bake (none, none for its
    /// state, no area, or one that can't be placed).
    NoAppearance,
    /// Its stored appearance shows `?` for a character its font can't draw.
    Undrawn,
    /// The form asks viewers to draw its fields (`/NeedAppearances`) and the viewer draws this
    /// one: its stored appearance may not show what is shown.
    NeedAppearances,
    /// The caller decided nothing for it (a widget the form reader doesn't know).
    Unknown,
    /// Its stored look couldn't be read to tell whether it paints ([`LookPaint::Unknown`]).
    Unchecked,
    /// It holds text its stored look doesn't show: the look paints, but shows no text.
    ValueNotShown,
    /// It is written into the page's `/Annots` itself, not as an object: no field can name it.
    Inline,
    /// It is on a page that wasn't chosen.
    OutsidePages,
    /// It was still in the form or on a page once every field was baked, for a reason not named
    /// above: the form is not flattened rather than left part way.
    Left,
    /// Baking the fields was refused (a page whose content can't take what is drawn on top, say).
    Refused,
}

/// Where a [`Blocked`] is: an object, or an entry written into a list itself, by its position
/// (in page `page`'s `/Annots`, 0-based, or with no page in the form's `/Fields`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlockedAt {
    Object(ObjRef),
    Entry {
        page: Option<usize>,
        index: usize,
    },
    /// The form as a whole.
    Form,
}

/// Something that keeps [`flatten_form`] from flattening the form, and why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Blocked {
    pub at: BlockedAt,
    pub why: Blocker,
}

/// The entries of `doc`'s `/AcroForm /Fields`.
fn top_fields(doc: &Document) -> Vec<Object> {
    let form = doc.root().and_then(|r| doc.get(r).as_dict().and_then(|c| c.get(b"AcroForm").cloned()));
    let fields = form.and_then(|f| doc.resolve(&f).as_dict().and_then(|f| f.get(b"Fields").cloned()));
    fields.and_then(|f| doc.resolve(&f).as_array().cloned()).unwrap_or_default()
}

/// What of the form a field pass left in `doc` that `explained` doesn't account for: a widget on
/// a page, an entry of `/Fields` with nothing explained under it. Both by their place in `before`
/// (the document as it was): one written into a list itself always stays.
fn left_in_form(doc: &Document, before: &Document, explained: &HashSet<BlockedAt>) -> Vec<Blocked> {
    let at = |entry: &Object, page: Option<usize>, index: usize| entry.as_ref().map_or(BlockedAt::Entry { page, index }, BlockedAt::Object);
    let annots = |doc: &Document, page: &pdfcraft_model::Page| {
        page.dict.get(b"Annots").map(|a| doc.resolve(a)).and_then(|a| a.as_array().cloned()).unwrap_or_default()
    };
    let mut left = Vec::new();
    for (i, (was, is)) in page_list(before).iter().zip(page_list(doc).iter()).enumerate() {
        let now: HashSet<ObjRef> = annots(doc, is).iter().filter_map(Object::as_ref).collect();
        for (k, entry) in annots(before, was).iter().enumerate() {
            let widget = before.resolve(entry).as_dict().is_some_and(|d| d.name(b"Subtype") == Some(b"Widget"));
            let here = at(entry, Some(i), k);
            if widget && entry.as_ref().is_none_or(|r| now.contains(&r)) && !explained.contains(&here) {
                left.push(Blocked { at: here, why: Blocker::Left });
            }
        }
    }
    // A field under which something already said stays is explained by it.
    let mut walk = Explains { doc, explained, known: HashMap::new(), open: HashSet::new() };
    let now: HashSet<ObjRef> = top_fields(doc).iter().filter_map(Object::as_ref).collect();
    for (k, entry) in top_fields(before).iter().enumerate() {
        let here = at(entry, None, k);
        if entry.as_ref().is_none_or(|r| now.contains(&r)) && !explained.contains(&here) && !walk.node(entry, 0) {
            left.push(Blocked { at: here, why: Blocker::Left });
        }
    }
    left
}

/// Whether a field-tree node has something already explained under it ([`left_in_form`]). Each
/// object (a node, or a `/Kids` array) is answered once and the answer reused, so a branch two
/// fields share counts for both; one still being walked (a cycle) answers no, and nothing deeper
/// than the limit is walked.
struct Explains<'a> {
    doc: &'a Document,
    explained: &'a HashSet<BlockedAt>,
    known: HashMap<ObjRef, bool>,
    open: HashSet<ObjRef>,
}

impl Explains<'_> {
    fn node(&mut self, node: &Object, depth: usize) -> bool {
        #[cfg(test)]
        EXPLAIN_STEPS.with(|c| c.set(c.get().saturating_add(1)));
        if depth > 64 {
            return node.as_ref().is_some_and(|r| self.explained.contains(&BlockedAt::Object(r)));
        }
        let kids = |s: &Self| s.doc.resolve(node).as_dict().and_then(|d| d.get(b"Kids").cloned());
        match node.as_ref() {
            Some(r) => self.object(r, |s| s.explained.contains(&BlockedAt::Object(r)) || kids(s).is_some_and(|k| s.kids(&k, depth))),
            None => kids(self).is_some_and(|k| self.kids(&k, depth)),
        }
    }

    fn kids(&mut self, kids: &Object, depth: usize) -> bool {
        let list = |s: &mut Self| {
            let list = s.doc.resolve(kids).as_array().cloned().unwrap_or_default();
            list.iter().any(|k| s.node(k, depth + 1))
        };
        match kids.as_ref() {
            Some(r) => self.object(r, list),
            None => list(self),
        }
    }

    /// The answer for object `r`, worked out by `answer` once.
    fn object(&mut self, r: ObjRef, answer: impl FnOnce(&mut Self) -> bool) -> bool {
        if let Some(&found) = self.known.get(&r) {
            return found;
        }
        if !self.open.insert(r) {
            return false;
        }
        let found = answer(self);
        self.open.remove(&r);
        self.known.insert(r, found);
        found
    }
}

/// What [`flatten_form`] does with a widget, as its caller decided from the form reader and the
/// viewer's own rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidgetPlan {
    /// Bake its stored appearance ([`baked_appearance`]): it is what the viewer shows.
    Bake,
    /// Remove it unbaked: the viewer shows nothing for it.
    Drop,
    /// It keeps the form, for this reason.
    Block(Blocker),
}

/// What [`flatten_form`] is told about a form's fields.
#[derive(Clone, Copy, Debug)]
pub struct FormPlan<'a> {
    /// What to do with each widget on a page; one not in it keeps the form ([`Blocker::Unknown`]).
    pub widgets: &'a HashMap<ObjRef, WidgetPlan>,
    /// Fields that keep the form for reasons the caller gives (what is left of them is
    /// explained).
    pub held: &'a HashSet<ObjRef>,
    /// The form can't go anyway: the widgets are checked for the report only.
    pub hold: bool,
}

/// What [`flatten_form`] did: how many annotations it drew into pages, whether it flattened the
/// form's fields, and, when it didn't, the widgets that kept it from it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FormFlattened {
    pub drawn: usize,
    pub fields: bool,
    pub blocked: Vec<Blocked>,
}

/// Flatten comments on `pages` and, with `fields`, the form's fields all together or not at all,
/// as `plan` says: every widget of the document on a chosen page, shown, to bake (drawn from its
/// stored appearance, not marked `?`) or to drop; then the field tree goes as [`flatten`] takes
/// it, provided that leaves no widget on a page and no field in the form. Otherwise no field
/// changes and what blocked it is returned, every reason at once (what is left besides, unless
/// `plan.held` or another blocker explains it). With `plan.hold` the widgets are checked for the
/// report only. What is baked is what the viewer shows; what a look's text state makes of it
/// (render mode, colour, clipping) is not looked into.
pub fn flatten_form(doc: &mut Document, pages: &[usize], comments: bool, fields: bool, plan: FormPlan<'_>) -> Result<FormFlattened, EditError> {
    check(pages, page_list(doc).len())?;
    if fields {
        let mut work = doc.clone();
        // A refusal while baking the fields keeps the form; the comments pass below says its own.
        let trial = flatten_in(&mut work, pages, Which::Comments { comments, fields: true }, Some(&plan));
        let tried = trial.is_ok();
        let (drawn, mut blocked) = trial.unwrap_or_else(|_| (0, vec![Blocked { at: BlockedAt::Form, why: Blocker::Refused }]));
        let all = page_list(doc);
        let chosen: HashSet<usize> = pages.iter().copied().collect();
        for (i, page) in all.iter().enumerate().filter(|(i, _)| !chosen.contains(i)) {
            let list = page.dict.get(b"Annots").map(|a| doc.resolve(a)).and_then(|a| a.as_array().cloned()).unwrap_or_default();
            for (k, entry) in list.iter().enumerate() {
                if doc.resolve(entry).as_dict().is_some_and(|d| d.name(b"Subtype") == Some(b"Widget")) {
                    let at = entry.as_ref().map_or(BlockedAt::Entry { page: Some(i), index: k }, BlockedAt::Object);
                    blocked.push(Blocked { at, why: Blocker::OutsidePages });
                }
            }
        }
        // The result is checked, not only the steps: whatever is left of the form, for any
        // reason, keeps it as it was, and is said with the rest.
        if tried {
            let explained: HashSet<BlockedAt> = blocked.iter().map(|b| b.at).chain(plan.held.iter().map(|r| BlockedAt::Object(*r))).collect();
            blocked.extend(left_in_form(&work, doc, &explained));
        }
        if blocked.is_empty() && !plan.hold {
            *doc = work;
            return Ok(FormFlattened { drawn, fields: true, blocked });
        }
        let drawn = if comments { flatten_which(doc, pages, Which::Comments { comments, fields: false })? } else { 0 };
        return Ok(FormFlattened { drawn, fields: false, blocked });
    }
    let drawn = flatten_which(doc, pages, Which::Comments { comments, fields: false })?;
    Ok(FormFlattened { drawn, fields: false, blocked: Vec::new() })
}

/// Bake Fill & Sign text, marks and signatures into `pages` and remove those annotations.
/// Other comments, links and form fields stay. Returns how many appearances were drawn.
/// Does not modify the document when nothing matches.
pub fn flatten_fill_sign(doc: &mut Document, pages: &[usize]) -> Result<usize, EditError> {
    flatten_which(doc, pages, Which::FillSign)
}

/// The first annotation flattening would turn into page content with `?` in it, before anything
/// changes: one whose appearance PdfCraft drew with `?` for characters its fonts can't draw
/// (`pdfcraft_fonts::UNDRAWN_MARK`: a form field's value, a comment's text), or a comment without
/// an appearance whose text the standard fonts can't draw. Its page (0-based), whether it is a
/// form field, and the character.
/// With `widgets` false, widgets are left out: [`flatten_form`] reports a marked one.
fn undrawn_on(doc: &Document, all: &[pdfcraft_model::Page], pages: &[usize], which: Which, widgets: bool) -> Option<(usize, bool, char)> {
    for &i in pages {
        let list = all.get(i)?.dict.get(b"Annots").map(|a| doc.resolve(a)).and_then(|a| a.as_array().cloned()).unwrap_or_default();
        let usable_properties = properties(doc, &all[i].dict).is_some();
        let retained = retained_annotations(doc, &list, usable_properties);
        for (k, entry) in list.iter().enumerate() {
            if retained.contains(k, entry) {
                continue;
            }
            let Some(d) = doc.resolve(entry).as_dict().cloned() else { continue };
            let flags = d.get(b"F").and_then(|f| doc.resolve(f).as_int()).unwrap_or(0);
            // A reply is never drawn into the page (`is_reply`), so its text can't bake in a `?`.
            if !selected(doc, &d, which) || flags & (HIDDEN | NO_VIEW) != 0 || !transferable(doc, &d, usable_properties) || is_reply(doc, &d) {
                continue;
            }
            let widget = d.name(b"Subtype") == Some(b"Widget");
            if widget && !widgets {
                continue;
            }
            let drawn = pdfcraft_fonts::undrawn_mark(&d);
            let would_draw = || (!widget && appearance(doc, &d).is_none()).then(|| pdfcraft_annot::appearance::undrawable_text(&d)).flatten();
            if let Some(c) = drawn.or_else(|| would_draw().map(|(_, c)| c)) {
                return Some((i, widget, c));
            }
        }
    }
    None
}

/// Ensure comments without stored appearances have appearances generated before flattening.
fn prepare_appearances(doc: &mut Document, list: &[Object], which: Which, retained: &HashSet<ObjRef>, usable_properties: bool) {
    for entry in list {
        let Some(r) = entry.as_ref() else { continue };
        if retained.contains(&r) {
            continue;
        }
        let d = doc.resolve(entry).as_dict().cloned().unwrap_or_default();
        let subtype = d.name(b"Subtype").unwrap_or_default();
        if subtype == b"Widget" || !selected(doc, &d, which) || !transferable(doc, &d, usable_properties) {
            continue;
        }
        let flags = d.get(b"F").and_then(|f| doc.resolve(f).as_int()).unwrap_or(0);
        // A reply is not shown on the page (`is_reply`), so it gets no appearance either.
        if flags & (HIDDEN | NO_VIEW) != 0 || is_reply(doc, &d) || appearance(doc, &d).is_some() {
            continue;
        }
        // A subtype this build cannot draw fails here and is kept below, so the comment is not
        // deleted with nothing drawn in its place. (Text the standard fonts can't draw was
        // refused before anything changed: `undrawn_on`.)
        let _ = pdfcraft_annot::set_appearance(doc, r);
    }
}

/// Adds to `gone` and `gone_inline` the pop-ups and replies of what is in them, at any depth of
/// the thread and in any order of `/Annots`, passing by the entries `stays` keeps. What points at
/// each annotation (a pop-up by `/Parent`, a reply by `/IRT`) is gathered once, then followed
/// from what went. `/Annots` should hold references (ISO 32000-2 Table 31), but a pop-up or
/// reply written inline still goes with what it points at; nothing can point at it in turn.
fn take_threads(
    doc: &Document,
    list: &[Object],
    gone: &mut HashSet<ObjRef>,
    gone_inline: &mut HashSet<usize>,
    stays: impl Fn(usize, &Object) -> bool,
) {
    let mut pointing: HashMap<ObjRef, Vec<ObjRef>> = HashMap::new();
    let mut pointing_inline: Vec<(ObjRef, usize)> = Vec::new();
    for (k, entry) in list.iter().enumerate() {
        if stays(k, entry) {
            continue;
        }
        let r = entry.as_ref();
        let obj = doc.resolve(entry);
        let Some(d) = obj.as_dict() else { continue };
        let popup_of = d.reference(b"Parent").filter(|_| d.name(b"Subtype") == Some(b"Popup"));
        // Only a reply goes with what it answers: a `/RT /Group` member was drawn (and went) or
        // stays, hidden or undrawable, as any annotation.
        let reply_to = d.reference(b"IRT").filter(|_| is_reply(doc, d));
        for p in popup_of.into_iter().chain(reply_to) {
            match r {
                Some(r) => pointing.entry(p).or_default().push(r),
                None => pointing_inline.push((p, k)),
            }
        }
    }
    let mut follow: Vec<ObjRef> = gone.iter().copied().collect();
    while let Some(p) = follow.pop() {
        for &r in pointing.get(&p).into_iter().flatten() {
            if gone.insert(r) {
                follow.push(r);
            }
        }
    }
    gone_inline.extend(pointing_inline.into_iter().filter(|(p, _)| gone.contains(p)).map(|(_, k)| k));
}

/// Runs [`flatten_in`] on a copy of `doc` (unchanged objects are shared) and keeps it only on
/// success, so a page refused part way leaves the pages before it as they were.
fn flatten_which(doc: &mut Document, pages: &[usize], which: Which) -> Result<usize, EditError> {
    let mut work = doc.clone();
    let (drawn, _) = flatten_in(&mut work, pages, which, None)?;
    *doc = work;
    Ok(drawn)
}

/// `page` with what its own dictionary holds now, after an edit: re-reading this one page,
/// where walking the whole page tree again for every flattened page would be quadratic.
/// Inherited attributes stay as they were collected, under the page's own entries.
fn refreshed(doc: &Document, page: &pdfcraft_model::Page) -> pdfcraft_model::Page {
    let mut dict = page.dict.clone();
    if let Some(own) = doc.get(page.obj).as_dict() {
        for (k, v) in own.iter() {
            dict.set(k.clone(), v.clone());
        }
    }
    pdfcraft_model::Page { obj: page.obj, dict }
}

/// Flatten into `doc` (a copy: on an error the caller drops it). With `plan` ([`flatten_form`]),
/// widgets are baked or dropped as it says, and one that can't be is kept and returned, with why,
/// as is a page that can't take what is drawn (the copy is then dropped too); the field tree loses
/// every field on no page too, as all widgets were baked or dropped if nothing blocked.
fn flatten_in(doc: &mut Document, pages: &[usize], which: Which, plan: Option<&FormPlan<'_>>) -> Result<(usize, Vec<Blocked>), EditError> {
    let all = page_list(doc);
    check(pages, all.len())?;
    // `?` in an appearance can still be fixed (a field's value, a comment's text are stored as
    // typed, and other viewers redraw form fields); flattened, it would be the page for good.
    if let Some((i, widget, c)) = undrawn_on(doc, &all, pages, which, plan.is_none()) {
        return Err(EditError::Invalid(format!(
            "can't flatten {} on page {}: it shows ? in place of \"{}\" (U+{:04X}), which its font can't draw, and flattening would make that permanent (nothing was flattened); change or remove that text first",
            if widget { "a form field" } else { "a comment" },
            i + 1,
            c.escape_debug(),
            u32::from(c)
        )));
    }
    let mut drawn = 0;
    let mut blocked = Vec::new();
    // Each look drawn from a copy (`drawable`) is copied once, for every page.
    let mut copies = HashMap::new();
    let mut removed_widgets: HashSet<ObjRef> = HashSet::new();
    for &i in pages {
        let page = all[i].clone();
        let annots_obj = page.dict.get(b"Annots").cloned();
        let Some(list) = annots_obj.as_ref().map(|a| doc.resolve(a)).and_then(|a| a.as_array().cloned()) else { continue };
        let mut content = String::new();
        let mut xobjects = Dict::new();
        let existing_properties = properties(doc, &page.dict);
        let mut added_properties = Dict::new();
        let mut retained = retained_annotations(doc, &list, existing_properties.is_some());
        let mut property_n = 0u64;
        let mut name_n = 0u32;
        let existing_xo = page
            .dict
            .get(b"Resources")
            .map(|r| doc.resolve(r))
            .and_then(|r| r.as_dict().cloned())
            .and_then(|r| r.get(b"XObject").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned()))
            .unwrap_or_default();
        let mut gone: HashSet<ObjRef> = HashSet::new();
        let mut gone_inline: HashSet<usize> = HashSet::new();
        // Selected, but nothing was drawn for it: it stays, pop-up and reply handling included.
        let mut undrawn: HashSet<ObjRef> = HashSet::new();
        let rotation = page.dict.get(b"Rotate").map(|r| doc.resolve(r)).and_then(|r| r.as_int()).unwrap_or(0);
        // A viewer draws many comments from their dictionary even when the file stores no
        // appearance (notes, FreeText, ink, stamps…). Build the appearance it would show, so
        // flattening keeps a comment that still has ink on screen instead of deleting it.
        prepare_appearances(doc, &list, which, &retained.refs, existing_properties.is_some());
        for (k, entry) in list.iter().enumerate() {
            let obj = doc.resolve(entry);
            let Some(d) = obj.as_dict() else { continue };
            let subtype = d.name(b"Subtype").unwrap_or_default();
            let widget = subtype == b"Widget";
            let check = plan.filter(|_| widget && selected(doc, d, which));
            if check.is_some() && entry.as_ref().is_none() {
                blocked.push(Blocked { at: BlockedAt::Entry { page: Some(i), index: k }, why: Blocker::Inline });
                continue;
            }
            let mut block = |why| {
                if check.is_some() {
                    blocked.push(Blocked { at: entry.as_ref().map_or(BlockedAt::Entry { page: Some(i), index: k }, BlockedAt::Object), why });
                }
            };
            if retained.contains(k, entry) || !transferable(doc, d, existing_properties.is_some()) {
                block(Blocker::OptionalContent);
                retained.insert(k, entry);
                continue;
            }
            if !selected(doc, d, which) {
                continue;
            }
            let flags = d.get(b"F").and_then(|f| doc.resolve(f).as_int()).unwrap_or(0);
            // Not on the page, so not drawn into it; a reply goes with its comment (below).
            if flags & (HIDDEN | NO_VIEW) != 0 || is_reply(doc, d) {
                block(Blocker::Hidden);
                continue;
            }
            // The caller's decision: bake, drop or keep (it can't decide for one it doesn't know).
            if let Some(plan) = check {
                match entry.as_ref().and_then(|r| plan.widgets.get(&r).map(|p| (r, p))) {
                    None => {
                        block(Blocker::Unknown);
                        continue;
                    }
                    Some((_, WidgetPlan::Block(why))) => {
                        block(*why);
                        continue;
                    }
                    Some((r, WidgetPlan::Drop)) => {
                        gone.insert(r);
                        removed_widgets.insert(r);
                        continue;
                    }
                    Some((_, WidgetPlan::Bake)) => {}
                }
            }
            let rect = nums(doc, d.get(b"Rect")).filter(|r| r.len() == 4).map(|r| [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])]);
            if let Some(why) = check.and_then(|_| look_blocker(d, rect)) {
                block(why);
                continue;
            }
            let mut drew = false;
            if let (Some(ap), Some(rect)) = (appearance(doc, d), rect) {
                let form = doc.get(ap).as_dict().cloned().unwrap_or_default();
                let placed = placement(doc, &form, rect).map(|m| if flags & NO_ROTATE != 0 { upright(m, rotation, rect) } else { m });
                // Written exactly, or not at all: a placement its numbers can't keep would bake the
                // look collapsed. A widget to bake keeps the form; a comment stays as it is.
                let cm = placed.map(placement_cm);
                if check.is_some() && matches!(cm, Some(None)) {
                    block(Blocker::Unchecked);
                    continue;
                }
                if let Some(cm) = cm.flatten() {
                    let Some(drawable) = drawable(doc, ap, &mut copies) else {
                        if check.is_some() {
                            block(Blocker::Unchecked);
                        }
                        continue;
                    };
                    if let Some(membership) = d.get(b"OC") {
                        let Some(existing) = existing_properties.as_ref() else {
                            block(Blocker::OptionalContent);
                            continue;
                        };
                        let Some(name) = property_name(existing, &added_properties, &mut property_n) else {
                            block(Blocker::OptionalContent);
                            retained.insert(k, entry);
                            continue;
                        };
                        content.push_str(&format!("/OC /{name} BDC\n"));
                        added_properties.set(name.into_bytes(), membership.clone());
                    }
                    let name = xobject_name(&existing_xo, &xobjects, &mut name_n);
                    content.push_str(&format!("q {cm} cm /{name} Do Q\n"));
                    if d.contains(b"OC") {
                        content.push_str("EMC\n");
                    }
                    xobjects.set(name.into_bytes(), Object::Ref(drawable));
                    drawn += 1;
                    drew = true;
                }
            }
            // A comment whose ink was not written into the page stays. Removing it would drop
            // the annotation (a cloudy square this builder cannot draw, for example) with nothing
            // left on the page. A widget stays when it has no appearance to draw at all (none
            // stored, or none for its selected state): removing it would lose the field's value
            // with nothing in its place (#1794). One whose appearance draws nothing (an empty
            // stream) shows nothing anywhere, so flattening still removes it, and so does one whose
            // field has no value: there is nothing to lose (#4017).
            if !drew {
                // One to bake that couldn't be keeps the form: what the viewer shows would go.
                if check.is_some() {
                    block(Blocker::NoAppearance);
                    continue;
                }
                let keep = appearance(doc, d).is_none() && (!widget || has_value(doc, d));
                if keep && let Some(r) = entry.as_ref() {
                    undrawn.insert(r);
                }
                if !widget || keep {
                    continue;
                }
            }
            match entry.as_ref() {
                Some(r) => {
                    gone.insert(r);
                    if widget {
                        removed_widgets.insert(r);
                    }
                }
                None => {
                    gone_inline.insert(k);
                }
            }
        }
        if gone.is_empty() && gone_inline.is_empty() {
            continue;
        }
        // Pop-ups and replies of what was flattened go too, except a reply that stayed because
        // it could not be drawn (its content would go with nothing in its place) and what is
        // retained with its thread.
        take_threads(doc, &list, &mut gone, &mut gone_inline, |k, entry| {
            entry.as_ref().is_some_and(|r| undrawn.contains(&r)) || retained.contains(k, entry)
        });
        let kept: Vec<Object> = list
            .iter()
            .enumerate()
            .filter(|(k, e)| !gone_inline.contains(k) && !e.as_ref().is_some_and(|r| gone.contains(&r)))
            .map(|(_, e)| e.clone())
            .collect();
        // A page that can't take what is drawn keeps the form, each field it was to take said
        // with the rest (the form, when it was to take none); the copy goes.
        let refused: Vec<ObjRef> = list.iter().filter_map(Object::as_ref).filter(|r| gone.contains(r) && removed_widgets.contains(r)).collect();
        if let Err(e) = apply_page(doc, &page, content, &xobjects, existing_properties, &added_properties, kept) {
            if plan.is_none() {
                return Err(e);
            }
            blocked.extend(refused.iter().map(|r| Blocked { at: BlockedAt::Object(*r), why: Blocker::Refused }));
            if refused.is_empty() {
                blocked.push(Blocked { at: BlockedAt::Form, why: Blocker::Refused });
            }
        }
    }
    // A field whose widgets are on no page has nothing to draw, but flattening every field of the
    // document must still take it out of the form, or other software keeps seeing one (#1470).
    let orphans = matches!(which, Which::Comments { fields: true, .. })
        && (plan.is_some() || {
            let chosen: HashSet<usize> = pages.iter().copied().collect();
            (0..all.len()).all(|i| chosen.contains(&i))
        });
    if !removed_widgets.is_empty() || orphans {
        let on_page: HashSet<ObjRef> = page_list(doc)
            .iter()
            .filter_map(|p| p.dict.get(b"Annots").map(|a| doc.resolve(a)).and_then(|a| a.as_array().cloned()))
            .flatten()
            .filter_map(|e| e.as_ref())
            .collect();
        prune_fields(doc, &removed_widgets, orphans.then_some(&on_page))?;
    }
    Ok((drawn, blocked))
}

/// Write a flattened page: `content` drawn on top with the appearances (`xobjects`) and the
/// optional content (`added`, next to the page's `existing`) it uses, and `kept` as its
/// annotations.
fn apply_page(
    doc: &mut Document,
    page: &pdfcraft_model::Page,
    content: String,
    xobjects: &Dict,
    existing: Option<Dict>,
    added: &Dict,
    kept: Vec<Object>,
) -> Result<(), EditError> {
    if !content.is_empty() {
        // The page's own resources, with the appearances as XObjects.
        let mut res = page.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
        let mut xo = res.get(b"XObject").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned()).unwrap_or_default();
        for (k, v) in xobjects.iter() {
            xo.set(k.clone(), v.clone());
        }
        res.set(b"XObject".to_vec(), Object::Dict(xo));
        if !added.is_empty() {
            let mut properties = existing.unwrap_or_default();
            for (key, value) in added.iter() {
                properties.set(key.clone(), value.clone());
            }
            res.set(b"Properties".to_vec(), Object::Dict(properties));
        }
        doc.update_dict(page.obj, |d| d.set(b"Resources".to_vec(), Object::Dict(res)))?;
        let page = refreshed(doc, page);
        place_tagged(doc, &page, "Flattened", content.into_bytes(), false)?;
    }
    let page_now = refreshed(doc, page);
    match page_now.dict.get(b"Annots").and_then(|a| a.as_ref()).filter(|r| doc.get(*r).as_array().is_some()) {
        Some(r) => doc.set(r, Object::Array(kept)),
        None => doc.update_dict(page.obj, |d| {
            if kept.is_empty() {
                d.remove(b"Annots");
            } else {
                d.set(b"Annots".to_vec(), Object::Array(kept));
            }
        })?,
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// How many stored looks `LookCheck` read on this thread.
    pub(crate) static LOOK_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many form boxes `LookCheck` checked on this thread.
    pub(crate) static BOX_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many named resources `LookCheck` read on this thread.
    pub(crate) static RESOURCE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many referenced arrays of numbers were looked up on this thread.
    pub(crate) static ARRAYS_LOOKED_UP: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many field-tree nodes `left_in_form` looked at on this thread.
    pub(crate) static EXPLAIN_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many field-tree nodes `prune_fields` visited on this thread.
    pub(crate) static KEEP_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Remove flattened widgets from the AcroForm field tree, and fields left without widgets. With
/// `on_page`, also the widgets (fields without kids) that are on no page.
fn prune_fields(doc: &mut Document, widgets: &HashSet<ObjRef>, on_page: Option<&HashSet<ObjRef>>) -> Result<(), EditError> {
    let Some(root) = doc.root() else { return Ok(()) };
    let Some(af) = doc.get(root).as_dict().and_then(|d| d.get(b"AcroForm").cloned()) else { return Ok(()) };
    let af_ref = af.as_ref();
    let mut af_dict = doc.resolve(&af).as_dict().cloned().unwrap_or_default();
    let fields = af_dict.get(b"Fields").map(|f| doc.resolve(f)).and_then(|f| f.as_array().cloned()).unwrap_or_default();
    // Returns whether the node survives, and whether that answer depends on the depth cutoff.
    // `known` holds each node's answer once it is visited, so a node listed twice is pruned once,
    // and one still being visited (a cycle) survives. An answer the cutoff decided records the depth
    // it was reached at, and a shallower path visits the node again: at most once per depth.
    fn keep(
        doc: &mut Document,
        r: ObjRef,
        widgets: &HashSet<ObjRef>,
        on_page: Option<&HashSet<ObjRef>>,
        known: &mut HashMap<ObjRef, (bool, Option<usize>)>,
        depth: usize,
    ) -> (bool, bool) {
        #[cfg(test)]
        KEEP_CALLS.with(|c| c.set(c.get().saturating_add(1)));
        if widgets.contains(&r) {
            return (false, false);
        }
        if depth > 64 {
            return (true, true);
        }
        match known.get(&r) {
            Some(&(survives, None)) => return (survives, false),
            Some(&(survives, Some(at))) if depth >= at => return (survives, true),
            _ => {}
        }
        known.insert(r, (true, None));
        let Some(d) = doc.get(r).as_dict().cloned() else { return (true, false) };
        let Some(kids) = d.get(b"Kids").map(|k| doc.resolve(k)).and_then(|k| k.as_array().cloned()) else {
            let survives = on_page.is_none_or(|p| p.contains(&r));
            known.insert(r, (survives, None));
            return (survives, false);
        };
        let mut cut = false;
        let survivors: Vec<Object> = kids
            .iter()
            .filter(|k| {
                k.as_ref().is_none_or(|kr| {
                    let (survives, kid_cut) = keep(doc, kr, widgets, on_page, known, depth + 1);
                    cut |= kid_cut;
                    survives
                })
            })
            .cloned()
            .collect();
        if survivors.len() != kids.len() {
            let _ = doc.update_dict(r, |d| d.set(b"Kids".to_vec(), Object::Array(survivors.clone())));
        }
        known.insert(r, (!survivors.is_empty(), cut.then_some(depth)));
        (!survivors.is_empty(), cut)
    }
    let mut known = HashMap::new();
    let survivors: Vec<Object> =
        fields.iter().filter(|f| f.as_ref().is_none_or(|r| keep(doc, r, widgets, on_page, &mut known, 0).0)).cloned().collect();
    if survivors.len() == fields.len() && widgets.is_empty() {
        return Ok(()); // only looked for fields on no page, and there were none
    }
    af_dict.set(b"Fields".to_vec(), Object::Array(survivors));
    match af_ref {
        Some(r) => doc.set(r, Object::Dict(af_dict)),
        None => doc.update_dict(root, |d| d.set(b"AcroForm".to_vec(), Object::Dict(af_dict)))?,
    }
    Ok(())
}
