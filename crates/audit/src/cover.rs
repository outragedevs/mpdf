//! Walk page content streams and collect the opaque filled rectangles they draw.
//!
//! This is the geometric half of the faux-redaction audit: a rectangle filled with an opaque
//! color (`re` + `f`) is the classic way a "redaction" is faked. A single closed `m`/`l` subpath
//! whose four corners form an axis-aligned rectangle in user space is the same shape and counts
//! too (#1510). A single `m`/`l` segment along an axis, stroked (`S`) wide enough to blot the text
//! out ("marker" style), counts as the rectangle the stroke paints (#2385). Graphics state tracked
//! here is deliberately small: the CTM stack (`q`/`Q`/`cm`), the colors (`g`/`rg`/`k` and
//! `G`/`RG`/`K`), the line width (`w`) and what ExtGState sets of them (`gs` reading `/ca`,
//! `/CA` and `/LW`). Form XObjects are followed read-only with a depth cap. Anything fancier
//! (other filled paths, slanted or bent strokes, shadings, patterns) is out of scope and
//! documented as such.
//!
//! A rectangle is only reported when all of it is known to be painted solid: what is reported
//! is read as hidden text, so a paint the walk can't vouch for is left out rather than counted.
//! That is why the state also holds what can thin a paint out or cut it down, each only as far
//! as telling "plain" from "not": a dash pattern (`d`, `/D`), a pattern color space
//! (`cs`/`scn`), a blend mode or soft mask (`/BM`, `/SMask`), and the clipping path (`W`, a
//! form's `/BBox`, text drawn as a clip). A dashed stroke, a pattern paint and a blended or
//! masked one are never covers; a paint under a rectangular clip is the part inside it, and
//! under any other clip it is not counted.
//!
//! Paint order: a page's content streams are one stream in pieces (ISO 32000-2 §7.8.2), so they
//! are parsed joined and walked once with a single graphics state — state set in an earlier
//! stream (a `cm`, a fill color) is still in force in the later ones. Each rectangle records the
//! position of the fill operator that painted it, as `(content-stream index, operator index in
//! the joined stream)`; rectangles inside a form XObject carry the `Do` operator's position.
//! Positions compare lexicographically in paint order.

use pdfcraft_content::{Matrix, Op, Pieces, ops};
use pdfcraft_cos::{DecodeBudget, Dict, Document, Object};

use crate::AuditError;

/// Maximum form-XObject nesting followed. Deeper nesting (including a cycle) fails the audit: a
/// cover drawn below the cut could otherwise go unseen and the page be reported clean.
const MAX_DEPTH: usize = 32;
/// Bound on total operators walked per page, so a hostile stream cannot spin forever.
/// Hitting it fails the audit: a truncated walk must never report "clean".
const MAX_OPS: usize = 2_000_000;

/// One opaque filled rectangle (or a stroke that paints one), in page user space.
#[derive(Clone, Debug, PartialEq)]
pub struct FilledRect {
    /// `[x0, y0, x1, y1]`, normalized so `x0 <= x1` and `y0 <= y1`.
    pub rect: [f64; 4],
    /// The paint color as sRGB-ish `[r, g, b]` (CMYK is converted approximately).
    pub rgb: [f64; 3],
    /// Paint position: `(content-stream index, operator index in the joined stream)`.
    /// Rectangles inside a form XObject carry the `Do` operator's position.
    pub pos: (usize, usize),
}

#[derive(Clone)]
struct Gs {
    ctm: Matrix,
    fill: [f64; 3],
    alpha: f64,
    stroke: [f64; 3],
    stroke_alpha: f64,
    /// Line width, in the space the path is drawn in.
    width: f64,
    /// Line cap (`J`, `/LC`): 0 butt, 1 round, 2 projecting square.
    cap: i64,
    /// A dash pattern is set (`d`, `/D`): a stroke paints its dashes and leaves the gaps.
    dashed: bool,
    /// The non-stroking and the stroking color are patterns (or nothing yet, in a pattern
    /// space), which paint as much of the shape as the pattern does.
    fill_pattern: bool,
    stroke_pattern: bool,
    /// A blend mode other than Normal is set (`/BM`), or a soft mask (`/SMask`): what is painted
    /// lets what lies under it through.
    blended: bool,
    masked: bool,
    /// The text rendering mode adds the glyphs to the clipping path (`Tr` 4 to 7).
    text_clips: bool,
    clip: Clip,
}

/// The clipping path, as far as it decides how much of a rectangle is painted: the box that
/// holds it, or `None` for the page. For a rectangular clip that is the clip itself. For any
/// other shape (a path that is no rectangle, a turned form `/BBox`) it is more than the clip,
/// and a paint inside the box may be cut down by a clip the walk does not follow: it is counted
/// all the same, so a cover that shows is never left out because of the clip around it. A clip
/// whose box is not known (glyphs drawn as a clip, a path the walk could not read) leaves the
/// box as it was.
#[derive(Clone, Copy)]
struct Clip(Option<[f64; 4]>);

impl Clip {
    /// This clip narrowed by a further clipping path with the box `by` (`None`: not known).
    fn narrowed(self, by: Option<[f64; 4]>) -> Clip {
        match (self.0, by) {
            (c, None) => Clip(c),
            (None, Some(r)) => Clip(Some(r)),
            (Some(c), Some(r)) => Clip(Some([c[0].max(r[0]), c[1].max(r[1]), c[2].min(r[2]), c[3].min(r[3])])),
        }
    }

    /// The part of `rect` inside this clip's box, if any.
    fn painted(self, rect: [f64; 4]) -> Option<[f64; 4]> {
        let Clip(Some(r)) = self.narrowed(Some(rect)) else { return None };
        (r[2] > r[0] && r[3] > r[1]).then_some(r)
    }
}

/// The box that holds every point of the path under construction, for a clip made of it.
#[derive(Clone, Copy)]
enum PathBox {
    Empty,
    Box([f64; 4]),
    /// A point could not be read: the path's extent is not known.
    Unknown,
}

impl PathBox {
    /// This box grown to hold the `points` (in the space the path is drawn in) under `ctm`;
    /// `None`, or a point that is no finite number, leaves the extent unknown.
    fn with(self, ctm: &Matrix, points: Option<&[[f64; 2]]>) -> PathBox {
        let Some(points) = points else { return PathBox::Unknown };
        let mut grown = self;
        for [x, y] in points {
            let (x, y) = ctm.apply(*x, *y);
            if !(x.is_finite() && y.is_finite()) {
                return PathBox::Unknown;
            }
            grown = match grown {
                PathBox::Empty => PathBox::Box([x, y, x, y]),
                PathBox::Box(b) => PathBox::Box([b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)]),
                PathBox::Unknown => return PathBox::Unknown,
            };
        }
        grown
    }
}

/// The path under construction, as far as the audit cares about it.
enum Path {
    Empty,
    /// A `re` rectangle, in user space.
    Rect([f64; 4]),
    /// One `m`/`l` subpath, corners already mapped to user space; `true` once closed by `h`.
    Lines(Vec<[f64; 2]>, bool),
    /// Anything else: curves, a second subpath, a CTM change mid-path.
    Other,
}

impl Path {
    /// The rectangle a fill of this path paints, if the path is one.
    fn rect(self) -> Option<[f64; 4]> {
        match self {
            Path::Rect(r) => Some(r),
            Path::Lines(pts, _) => lines_rect(pts),
            Path::Empty | Path::Other => None,
        }
    }

    /// The rectangle a stroke of this path paints, if the path is one segment along an axis: the
    /// segment widened by half the line width each side, and lengthened by as much at each end
    /// under a projecting square cap (a round cap is not counted, see below). Both are
    /// measured after the CTM: the pen is a disc of the line width in the space the path is
    /// drawn in, and its extent along a page direction is that direction's length under the
    /// transposed matrix, so a non-uniform scale widens only the strokes it stretches across.
    fn stroked_rect(&self, gs: &Gs) -> Option<[f64; 4]> {
        const EPS: f64 = 1e-6;
        let Path::Lines(pts, _) = self else { return None };
        let [a, b] = <[[f64; 2]; 2]>::try_from(pts.as_slice()).ok()?;
        let [m0, m1, m2, m3, ..] = gs.ctm.0;
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len = dx.hypot(dy);
        let half = gs.width * (m3 * dx - m2 * dy).hypot(m0 * dy - m1 * dx) / len / 2.0;
        if half.is_nan() || half <= EPS {
            return None;
        }
        // Only a projecting square cap paints a rectangle past the end. A round cap paints a
        // half disc there and leaves the corners of its box bare, so it is not counted: the
        // cover is the body of the stroke, as under a butt cap.
        let cap = if gs.cap == 2 { gs.width * (m0 * dx + m1 * dy).hypot(m2 * dx + m3 * dy) / len / 2.0 } else { 0.0 };
        if cap.is_nan() {
            return None;
        }
        if (a[1] - b[1]).abs() <= EPS && (a[0] - b[0]).abs() > EPS {
            Some([a[0].min(b[0]) - cap, a[1] - half, a[0].max(b[0]) + cap, a[1] + half])
        } else if (a[0] - b[0]).abs() <= EPS && (a[1] - b[1]).abs() > EPS {
            Some([a[0] - half, a[1].min(b[1]) - cap, a[0] + half, a[1].max(b[1]) + cap])
        } else {
            None
        }
    }
}

/// The bounding box of a closed polygon that is an axis-aligned rectangle, or `None`. A repeated
/// start point is dropped first; the remaining four corners must alternate horizontal and
/// vertical edges.
fn lines_rect(mut pts: Vec<[f64; 2]>) -> Option<[f64; 4]> {
    // CTM products leave rounding noise, so corners compare with a tolerance (in points).
    const EPS: f64 = 1e-6;
    let same = |a: f64, b: f64| (a - b).abs() <= EPS;
    if pts.len() == 5 && same(pts[0][0], pts[4][0]) && same(pts[0][1], pts[4][1]) {
        pts.pop();
    }
    let [a, b, c, d] = <[[f64; 2]; 4]>::try_from(pts).ok()?;
    let fits = |first_horizontal: bool| {
        [(a, b), (b, c), (c, d), (d, a)]
            .iter()
            .enumerate()
            .all(|(i, (p, q))| if (i % 2 == 0) == first_horizontal { same(p[1], q[1]) } else { same(p[0], q[0]) })
    };
    if !(fits(true) || fits(false)) {
        return None;
    }
    let (xs, ys) = ([a[0], b[0], c[0], d[0]], [a[1], b[1], c[1], d[1]]);
    let r = [
        xs.into_iter().fold(f64::INFINITY, f64::min),
        ys.into_iter().fold(f64::INFINITY, f64::min),
        xs.into_iter().fold(f64::NEG_INFINITY, f64::max),
        ys.into_iter().fold(f64::NEG_INFINITY, f64::max),
    ];
    (r[2] - r[0] > EPS && r[3] - r[1] > EPS).then_some(r)
}

impl Default for Gs {
    fn default() -> Self {
        Gs {
            ctm: Matrix::IDENTITY,
            fill: [0.0, 0.0, 0.0],
            alpha: 1.0,
            stroke: [0.0, 0.0, 0.0],
            stroke_alpha: 1.0,
            width: 1.0,
            cap: 0,
            dashed: false,
            fill_pattern: false,
            stroke_pattern: false,
            blended: false,
            masked: false,
            text_clips: false,
            clip: Clip(None),
        }
    }
}

struct Walker<'a> {
    doc: &'a Document,
    pieces: &'a Pieces,
    out: Vec<FilledRect>,
    ops_seen: usize,
    /// Decoded bytes and form entries left for the page, its forms included: spending either
    /// fails the audit.
    budget: DecodeBudget,
}

impl<'a> Walker<'a> {
    fn bump(&mut self) -> Result<(), AuditError> {
        self.ops_seen += 1;
        if self.ops_seen > MAX_OPS {
            return Err(AuditError::TooManyOps);
        }
        Ok(())
    }

    /// Walk one stream's operators, read one at a time (a stream of millions of short operators
    /// is never held whole), with the given graphics state. `at_do` is the `Do` position to
    /// stamp on rectangles found inside a form XObject, or `None` at page level (where each
    /// fill operator's own position is used).
    fn walk_ops(
        &mut self,
        ops: impl Iterator<Item = Op>,
        gs: &mut Gs,
        stack: &mut Vec<Gs>,
        resources: &Dict,
        depth: usize,
        at_do: Option<(usize, usize)>,
    ) -> Result<(), AuditError> {
        let mut path = Path::Empty;
        // The box of the path under construction, and a clipping path asked for by `W`/`W*`,
        // by its box (`None` inside: not known): it takes effect once the path is painted or
        // ended (ISO 32000-2 §8.5.4).
        let mut path_box = PathBox::Empty;
        let mut clip_next: Option<Option<[f64; 4]>> = None;
        // Glyphs were shown in a clipping mode in the text object being walked.
        let mut glyphs_clip = false;
        for (i, op) in ops.enumerate() {
            self.bump()?;
            let op = &op;
            // Paint position of this operator: its own `(piece, joined index)` at page level,
            // the enclosing `Do`'s position inside a form XObject.
            let pos = match at_do {
                Some(p) => p,
                None => (self.pieces.pieces_of(op).0, i),
            };
            match op.op.as_slice() {
                b"q" => stack.push(gs.clone()),
                b"Q" => {
                    // The current path is not graphics state (ISO 32000-2 §8.4.1): `re Q f` still
                    // fills the rectangle, whose corners are already in user space.
                    if let Some(g) = stack.pop() {
                        *gs = g;
                    }
                }
                b"cm" => {
                    let before = gs.ctm;
                    if let Some(m) = Matrix::from_operands(&op.operands)
                        && m.0.iter().all(|v| v.is_finite())
                    {
                        gs.ctm = m.then(&gs.ctm);
                    }
                    // A `cm` that leaves the CTM unchanged (an identity matrix) cannot move the
                    // pending path, so keep it for the fill (#1333).
                    if gs.ctm != before && !matches!(path, Path::Empty) {
                        path = Path::Other;
                    }
                }
                b"g" | b"G" => {
                    if let Some(v) = op.num(0).filter(|v| v.is_finite()) {
                        let v = v.clamp(0.0, 1.0);
                        *gs.color(op.op[0] == b'G') = [v, v, v];
                        *gs.pattern(op.op[0] == b'G') = false;
                    }
                }
                b"rg" | b"RG" => {
                    if let Some([r, g, b]) = op.nums::<3>()
                        && [r, g, b].iter().all(|v| v.is_finite())
                    {
                        *gs.color(op.op[0] == b'R') = [r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)];
                        *gs.pattern(op.op[0] == b'R') = false;
                    }
                }
                b"k" | b"K" => {
                    if let Some([c, m, y, k]) = op.nums::<4>()
                        && [c, m, y, k].iter().all(|v| v.is_finite())
                    {
                        // Naive CMYK -> RGB; good enough to tell black from white.
                        let (c, m, y, k) = (c.clamp(0.0, 1.0), m.clamp(0.0, 1.0), y.clamp(0.0, 1.0), k.clamp(0.0, 1.0));
                        *gs.color(op.op[0] == b'K') = [(1.0 - c) * (1.0 - k), (1.0 - m) * (1.0 - k), (1.0 - y) * (1.0 - k)];
                        *gs.pattern(op.op[0] == b'K') = false;
                    }
                }
                // A pattern space paints nothing until a pattern is named, and then what the
                // pattern paints; any other space paints the shape whole (its color is not
                // read here: the last `g`/`rg`/`k` stands in).
                b"cs" | b"CS" => {
                    let pattern = op.name(0).is_none_or(|name| pattern_space(self.doc, resources, name));
                    *gs.pattern(op.op[0] == b'C') = pattern;
                }
                b"scn" | b"SCN" => {
                    if op.operands.last().is_some_and(|o| o.as_name().is_some()) {
                        *gs.pattern(op.op[0] == b'S') = true;
                    }
                }
                // Only `[] phase d` is a solid line. A pattern is not followed along the stroke:
                // whatever it is, the stroke has gaps, or may have.
                b"d" => gs.dashed = !op.operands.first().and_then(Object::as_array).is_some_and(|dashes| dashes.is_empty()),
                // Text drawn as a clip (modes 4 to 7) narrows the clip to its glyphs, at the end
                // of the text object and only when glyphs were shown in such a mode (ISO 32000-2
                // §9.3.6): the mode alone, or a text object that shows nothing, clips nothing.
                b"Tr" => {
                    if let Some(mode) = op.num(0) {
                        gs.text_clips = (4.0..=7.0).contains(&mode);
                    }
                }
                b"BT" => glyphs_clip = false,
                b"Tj" | b"TJ" | b"'" | b"\"" => glyphs_clip |= gs.text_clips && shows_glyphs(op),
                // The glyphs' extent is not followed: the clip's box stays as it was.
                b"ET" => {
                    if std::mem::take(&mut glyphs_clip) {
                        gs.clip = gs.clip.narrowed(None);
                    }
                }
                b"w" => {
                    if let Some(v) = op.num(0).filter(|v| v.is_finite() && *v >= 0.0) {
                        gs.width = v;
                    }
                }
                b"J" => {
                    if let Some(v) = op.num(0).filter(|v| [0.0, 1.0, 2.0].contains(v)) {
                        gs.cap = v as i64;
                    }
                }
                b"gs" => {
                    if let Some(name) = op.name(0) {
                        ext_state(self.doc, resources, name, gs);
                    }
                }
                b"re" => {
                    let corners = op.nums::<4>().map(|[x, y, w, h]| [[x, y], [x + w, y], [x + w, y + h], [x, y + h]]);
                    path_box = path_box.with(&gs.ctm, corners.as_ref().map(|c| &c[..]));
                    let rect = op.nums::<4>().and_then(|[x, y, w, h]| {
                        if [x, y, w, h].iter().all(|v| v.is_finite()) && w != 0.0 && h != 0.0 {
                            // By its corners, as a path drawn with `m`/`l` is: under a CTM that
                            // turns or shears it, it is no rectangle of the page, and its
                            // bounding box would count the corners it leaves bare.
                            let corner = |x, y| <[f64; 2]>::from(gs.ctm.apply(x, y));
                            lines_rect(vec![corner(x, y), corner(x + w, y), corner(x + w, y + h), corner(x, y + h)])
                        } else {
                            None
                        }
                    });
                    path = rect.map_or(Path::Other, Path::Rect);
                }
                b"m" => {
                    path_box = path_box.with(&gs.ctm, op.nums::<2>().as_ref().map(std::slice::from_ref));
                    path = match (path, user_point(gs, op)) {
                        (Path::Empty, Some(p)) => Path::Lines(vec![p], false),
                        _ => Path::Other,
                    };
                }
                b"l" => {
                    path_box = path_box.with(&gs.ctm, op.nums::<2>().as_ref().map(std::slice::from_ref));
                    path = match (path, user_point(gs, op)) {
                        // Past a repeated start point it can no longer be a rectangle.
                        (Path::Lines(mut pts, false), Some(p)) if pts.len() < 5 => {
                            pts.push(p);
                            Path::Lines(pts, false)
                        }
                        _ => Path::Other,
                    };
                }
                b"h" => {
                    path = match path {
                        Path::Lines(pts, _) => Path::Lines(pts, true),
                        // `re` already closed its subpath, so a further `h` changes nothing.
                        Path::Rect(r) => Path::Rect(r),
                        _ => Path::Other,
                    };
                }
                // `b`/`b*` close the path before filling it, which the fill does anyway.
                b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" => {
                    let done = std::mem::replace(&mut path, Path::Empty);
                    if matches!(op.op.as_slice(), b"B" | b"B*" | b"b" | b"b*")
                        && let Some(r) = done.stroked_rect(gs).and_then(|r| gs.stroked(r))
                    {
                        self.out.push(FilledRect { rect: r, rgb: gs.stroke, pos });
                    }
                    if let Some(r) = done.rect().and_then(|r| gs.filled(r)) {
                        self.out.push(FilledRect { rect: r, rgb: gs.fill, pos });
                    }
                    path_box = PathBox::Empty;
                    gs.clip_to(&mut clip_next);
                }
                b"S" | b"s" => {
                    if let Some(r) = std::mem::replace(&mut path, Path::Empty).stroked_rect(gs).and_then(|r| gs.stroked(r)) {
                        self.out.push(FilledRect { rect: r, rgb: gs.stroke, pos });
                    }
                    path_box = PathBox::Empty;
                    gs.clip_to(&mut clip_next);
                }
                b"n" => {
                    path = Path::Empty;
                    path_box = PathBox::Empty;
                    gs.clip_to(&mut clip_next);
                }
                // The clip is the path as it stands, which the operator that ends it still
                // paints under the clip in force until then: `re W f` fills the rectangle.
                b"W" | b"W*" => match path_box {
                    PathBox::Empty => {}
                    PathBox::Box(b) => clip_next = Some(Some(b)),
                    PathBox::Unknown => clip_next = Some(None),
                },
                b"c" | b"v" | b"y" => {
                    // The control points hold the curve between them.
                    let points: Option<Vec<[f64; 2]>> = op.operands.chunks(2).map(|p| Some([p.first()?.as_f64()?, p.get(1)?.as_f64()?])).collect();
                    path_box = path_box.with(&gs.ctm, points.as_deref());
                    path = Path::Other;
                }
                b"Do" => {
                    if let Some(name) = op.name(0) {
                        if depth >= MAX_DEPTH {
                            return Err(AuditError::TooDeep);
                        }
                        self.walk_xobject(name, gs, resources, depth, pos)?;
                    }
                    path = Path::Empty;
                    path_box = PathBox::Empty;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Follow a form XObject read-only, composing its matrix onto the current CTM. State
    /// changes inside never leak out; every rectangle found is stamped with the `Do`
    /// position `pos`.
    fn walk_xobject(&mut self, name: &[u8], gs: &Gs, resources: &Dict, depth: usize, pos: (usize, usize)) -> Result<(), AuditError> {
        // Borrowed, not copied: a `Do` must not cost the size of the whole XObject table.
        let xobjects = resources.get(b"XObject").map(|o| self.doc.resolve(o));
        let Some(entry) = xobjects.as_deref().and_then(Object::as_dict).and_then(|d| d.get(name)) else { return Ok(()) };
        let resolved = self.doc.resolve(entry);
        let Object::Stream(stream) = &*resolved else { return Ok(()) };
        let dict = &stream.dict;
        if crate::subtype(self.doc, dict)?.as_deref() != Some(b"Form") {
            return Ok(());
        }
        let matrix = dict
            .get(b"Matrix")
            .map(|o| self.doc.resolve(o))
            .and_then(|o| o.as_array().map(|a| a.to_vec()))
            .and_then(|a| {
                let v: Vec<f64> = a.iter().filter_map(|o| self.doc.resolve(o).as_f64()).collect();
                (v.len() == 6 && v.iter().all(|x| x.is_finite())).then(|| Matrix([v[0], v[1], v[2], v[3], v[4], v[5]]))
            })
            .unwrap_or(Matrix::IDENTITY);
        let (sub_resources, empty) = (dict.get(b"Resources").map(|o| self.doc.resolve(o)), Dict::new());
        let sub_resources = sub_resources.as_deref().and_then(Object::as_dict).unwrap_or(&empty);
        if !self.budget.enter_form() {
            return Err(AuditError::TooManyForms);
        }
        // A form stream that cannot be decoded fails the audit: it might hide a cover.
        let data = self.budget.decode_strict(self.doc, stream)?;
        // The XObject matrix maps form space into the user space active at `Do`.
        let mut sub_gs = gs.clone();
        sub_gs.ctm = matrix.then(&gs.ctm);
        // A form paints inside its `/BBox` only (ISO 32000-2 §8.10.2): a rectangle of the page
        // unless the matrix turns or shears it, and then inside the box around it.
        let bbox = dict.get(b"BBox").map(|o| self.doc.resolve(o)).and_then(|o| {
            let v: Vec<f64> = o.as_array()?.iter().filter_map(|n| self.doc.resolve(n).as_f64()).filter(|n| n.is_finite()).collect();
            <[f64; 4]>::try_from(v).ok()
        });
        if let Some([x0, y0, x1, y1]) = bbox
            && let PathBox::Box(b) = PathBox::Empty.with(&sub_gs.ctm, Some(&[[x0, y0], [x1, y0], [x1, y1], [x0, y1]]))
        {
            sub_gs.clip = sub_gs.clip.narrowed(Some(b));
        }
        let mut sub_stack = Vec::new();
        self.walk_ops(ops(&data), &mut sub_gs, &mut sub_stack, sub_resources, depth + 1, Some(pos))
    }
}

/// Whether a text-showing operator has a string with a character code in it to show.
fn shows_glyphs(op: &Op) -> bool {
    let shown = |o: &Object| o.as_string().is_some_and(|s| !s.bytes.is_empty());
    op.operands.iter().any(|o| shown(o) || o.as_array().is_some_and(|a| a.iter().any(shown)))
}

/// The `x y` operands of `m`/`l`, mapped to user space.
fn user_point(gs: &Gs, op: &Op) -> Option<[f64; 2]> {
    let [x, y] = op.nums::<2>().filter(|v| v.iter().all(|n| n.is_finite()))?;
    let (x, y) = gs.ctm.apply(x, y);
    Some([x, y])
}

impl Gs {
    /// The stroking or the non-stroking color.
    fn color(&mut self, stroking: bool) -> &mut [f64; 3] {
        if stroking { &mut self.stroke } else { &mut self.fill }
    }

    /// Whether the stroking or the non-stroking color is a pattern.
    fn pattern(&mut self, stroking: bool) -> &mut bool {
        if stroking { &mut self.stroke_pattern } else { &mut self.fill_pattern }
    }

    /// The part of `rect` a fill of it paints solid, if any: all of what the clip leaves, when
    /// the paint is an opaque plain color laid over what is under it, and none of it otherwise.
    fn filled(&self, rect: [f64; 4]) -> Option<[f64; 4]> {
        if self.alpha >= 1.0 && !self.fill_pattern && !self.blended && !self.masked { self.clip.painted(rect) } else { None }
    }

    /// The part of `rect` a stroke that spans it paints solid, if any: as [`Gs::filled`], and
    /// none of it under a dash pattern, whose gaps leave the text in them to be read. The
    /// pattern is not followed to find the dashes: a stroke with one is never a cover, so no
    /// text that shows through a gap is ever reported as hidden.
    fn stroked(&self, rect: [f64; 4]) -> Option<[f64; 4]> {
        let plain = self.stroke_alpha >= 1.0 && !self.stroke_pattern && !self.blended && !self.masked && !self.dashed;
        if plain { self.clip.painted(rect) } else { None }
    }

    /// Put a clipping path asked for by `W` into force, now that its path is ended.
    fn clip_to(&mut self, asked: &mut Option<Option<[f64; 4]>>) {
        if let Some(shape) = asked.take() {
            self.clip = self.clip.narrowed(shape);
        }
    }
}

/// Whether the color space `name` (of `cs`/`CS`) is a pattern space: `/Pattern` itself, or a
/// resource that is one (`/Pattern`, or `[/Pattern base]` for uncolored patterns).
fn pattern_space(doc: &Document, resources: &Dict, name: &[u8]) -> bool {
    if name == b"Pattern" {
        return true;
    }
    let spaces = resources.get(b"ColorSpace").map(|o| doc.resolve(o));
    let space = spaces.as_deref().and_then(Object::as_dict).and_then(|d| d.get(name)).map(|o| doc.resolve(o));
    match space.as_deref() {
        Some(Object::Array(a)) => a.first().map(|o| doc.resolve(o)).is_some_and(|o| o.as_name() == Some(b"Pattern")),
        Some(o) => o.as_name() == Some(b"Pattern"),
        None => false,
    }
}

/// Apply what a named ExtGState sets of the state tracked here: the non-stroking and stroking
/// alphas (`/ca`, `/CA`), the line width (`/LW`), the line cap (`/LC`), the dash pattern (`/D`)
/// and whether paints are blended or masked (`/BM`, `/SMask`). A key it leaves out keeps its
/// value.
fn ext_state(doc: &Document, resources: &Dict, name: &[u8], gs: &mut Gs) {
    // Borrowed, not copied: a `gs` must not cost the size of the whole ExtGState table.
    let states = resources.get(b"ExtGState").map(|o| doc.resolve(o));
    let state = states.as_deref().and_then(Object::as_dict).and_then(|d| d.get(name)).map(|o| doc.resolve(o));
    let Some(state) = state.as_deref().and_then(Object::as_dict) else { return };
    let num = |key: &[u8]| state.get(key).map(|o| doc.resolve(o)).and_then(|o| o.as_f64()).filter(|v| v.is_finite());
    if let Some(a) = num(b"ca") {
        gs.alpha = a.clamp(0.0, 1.0);
    }
    if let Some(a) = num(b"CA") {
        gs.stroke_alpha = a.clamp(0.0, 1.0);
    }
    if let Some(w) = num(b"LW").filter(|w| *w >= 0.0) {
        gs.width = w;
    }
    if let Some(c) = num(b"LC").filter(|c| [0.0, 1.0, 2.0].contains(c)) {
        gs.cap = c as i64;
    }
    let entry = |key: &[u8]| state.get(key).map(|o| doc.resolve(o));
    // `[dashes phase]`: solid only when the dashes are an empty array, as for `d`.
    if let Some(d) = entry(b"D") {
        let dashes = d.as_array().and_then(|a| a.first()).map(|o| doc.resolve(o));
        gs.dashed = !dashes.as_deref().and_then(Object::as_array).is_some_and(|dashes| dashes.is_empty());
    }
    // Normal (and its old name) lays the paint over what is under it; every other mode mixes
    // the two. A soft mask thins the paint out wherever it is not white.
    if let Some(mode) = entry(b"BM") {
        gs.blended = !matches!(blend_mode(doc, &mode), b"Normal" | b"Compatible");
    }
    if let Some(mask) = entry(b"SMask") {
        gs.masked = mask.as_name() != Some(b"None");
    }
}

/// The standard blend modes (ISO 32000-2 §11.3.5, Tables 134 and 135).
const BLEND_MODES: [&[u8]; 17] = [
    b"Normal",
    b"Compatible",
    b"Multiply",
    b"Screen",
    b"Overlay",
    b"Darken",
    b"Lighten",
    b"ColorDodge",
    b"ColorBurn",
    b"HardLight",
    b"SoftLight",
    b"Difference",
    b"Exclusion",
    b"Hue",
    b"Saturation",
    b"Color",
    b"Luminosity",
];

/// The blend mode a `/BM` value puts in force: the name when it is a standard one, the first
/// standard name of an array of them, and Normal when there is none (ISO 32000-2 §11.6.3).
fn blend_mode(doc: &Document, value: &Object) -> &'static [u8] {
    let standard = |o: &Object| BLEND_MODES.into_iter().find(|mode| doc.resolve(o).as_name() == Some(*mode));
    let found = match value {
        Object::Array(names) => names.iter().find_map(standard),
        name => standard(name),
    };
    found.unwrap_or(b"Normal")
}

/// Every opaque filled rectangle drawn by a page's content (and its form XObjects), with paint
/// positions. A page's content streams are walked once, joined, with one graphics state, so
/// state set in an earlier stream is still in force in the later ones. Any content stream that
/// cannot be decoded, or content and forms that decode or enter past one page's [`DecodeBudget`]
/// in all, is an audit failure, never an empty result.
pub fn filled_rects(doc: &Document, page: &Dict) -> Result<Vec<FilledRect>, AuditError> {
    let resources = page.get(b"Resources").map(|o| doc.resolve(o)).and_then(|o| o.as_dict().cloned()).unwrap_or_default();
    let contents: Vec<Object> = match page.get(b"Contents") {
        None => Vec::new(),
        Some(c) => match &*doc.resolve(c) {
            Object::Array(a) => a.clone(),
            _ => vec![c.clone()],
        },
    };
    let mut budget = DecodeBudget::page();
    let mut streams = Vec::with_capacity(contents.len());
    for c in &contents {
        if let Object::Stream(s) = &*doc.resolve(c) {
            streams.push(budget.decode_strict(doc, s)?);
        }
    }
    let pieces = Pieces::join(&streams);
    let mut w = Walker { doc, pieces: &pieces, out: Vec::new(), ops_seen: 0, budget };
    let mut gs = Gs::default();
    let mut stack = Vec::new();
    // Read one operator at a time: the joined stream can hold millions of them within the
    // decode budget, and the walk only ever needs the current one.
    w.walk_ops(ops(pieces.data()), &mut gs, &mut stack, &resources, 0, None)?;
    Ok(w.out)
}
