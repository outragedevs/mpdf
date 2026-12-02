//! Walk page content streams and collect the rectangles they paint over the page.
//!
//! This is the geometric half of the faux-redaction audit: a filled rectangle (`re` + `f`) is the
//! classic way a "redaction" is faked. A closed `m`/`l` subpath whose four corners form
//! a rectangle or a parallelogram is the same shape and counts too (#1510), as does an
//! `m`/`l` segment stroked (`S`) wide enough to blot the text out ("marker" style, #2385). A
//! shape that is turned or sheared on the page is kept with its corners, and covers what it
//! paints, not the box around it. Other filled paths, bent strokes, shadings and images are out
//! of scope.
//!
//! A path of several subpaths is looked at subpath by subpath: each rectangle in it is a
//! cover, whatever else the same operator paints. Where rectangles of the page lie over each
//! other the fill rule decides what they paint between them ([`Path::filled_shapes`]).
//!
//! The graphics state is followed as far as it decides what such a shape paints, and the rule
//! throughout is: where the imaging model is simple it is followed exactly; where it is not,
//! the paint is counted, so that the finding can be looked at, and never dropped. An operator
//! that changes nothing never switches the audit off.
//!
//! - The CTM (`q`/`Q`/`cm`), and a form XObject's `/Matrix`.
//! - The colors: `g`/`rg`/`k`, and `cs` with `sc`/`scn` in the gray, RGB and CMYK spaces (and
//!   their stroking twins). A pattern, and a color in a space that is not converted, leave the
//!   color unknown: the paint is counted as if it could be black or white.
//! - The opacity and blend mode (`/ca`, `/CA`, `/BM`), which travel with the rectangle
//!   ([`Paint`]); what they leave of the text is computed where the rectangle is compared with
//!   it. A soft mask and overprint are not followed: the paint is counted as if they were not
//!   set.
//! - The stroke: width, cap and dash pattern (`w`, `J`, `d`, `/LW`, `/LC`, `/D`). A projecting
//!   cap lengthens the cover; a round cap adds nothing to it, since it does not fill the
//!   corners. A dashed stroke covers what its dashes paint ([`Dash::stretches`]).
//! - The clipping path (`W`, `W*`, a form's `/BBox`, text drawn as a clip): a rectangular clip
//!   exactly, any other by the box around it, and a text clip, whose box is not known, not at
//!   all. A paint is the part of it inside that box.
//!
//! The appearance streams of annotations are walked the same way ([`appearance_rects`]).
//!
//! Paint order: a page's content streams are one stream in pieces (ISO 32000-2 §7.8.2), so they
//! are parsed joined and walked once with a single graphics state — state set in an earlier
//! stream (a `cm`, a fill color) is still in force in the later ones. Each rectangle records the
//! position of the fill operator that painted it, as `(content-stream index, operator index in
//! the joined stream)`; rectangles inside a form XObject carry the `Do` operator's position.
//! Positions compare lexicographically in paint order.

use std::rc::Rc;

use pdfcraft_content::{Matrix, Op, Pieces, ops};
use pdfcraft_cos::{DecodeBudget, Dict, Document, Object, Stream};

use crate::AuditError;
use crate::paint::{Blend, Paint};

/// Maximum form-XObject nesting followed. Deeper nesting (including a cycle) fails the audit: a
/// cover drawn below the cut could otherwise go unseen and the page be reported clean.
const MAX_DEPTH: usize = 32;
/// Bound on total operators walked per page, so a hostile stream cannot spin forever.
/// Hitting it fails the audit: a truncated walk must never report "clean". The other work the
/// file decides counts against it too ([`Work`]).
const MAX_OPS: usize = 2_000_000;
/// Dashes followed along one stroke. Past it the pattern is far finer than the stroke is long,
/// and is judged by how much of the stroke it paints ([`Dash::stretches`]).
const MAX_DASHES: usize = 4096;

/// The work done for one page, counted in operators walked, against a bound ([`MAX_OPS`]).
/// Everything whose size the file decides is charged here before it is kept: an operator read,
/// a dash followed, subpaths compared, a rectangle worked out of a fill.
pub(crate) struct Work {
    pub(crate) seen: usize,
    pub(crate) limit: usize,
}

impl Work {
    pub(crate) fn page() -> Work {
        Work { seen: 0, limit: MAX_OPS }
    }

    /// Count `steps` more, or fail the audit when that is past the bound: a walk that is cut
    /// short must never report "clean".
    pub(crate) fn spend(&mut self, steps: usize) -> Result<(), AuditError> {
        self.seen = self.seen.saturating_add(steps);
        if self.seen > self.limit {
            return Err(AuditError::TooManyOps);
        }
        Ok(())
    }
}

/// One painted rectangle (a fill, or a stroke that paints one), in page user space.
#[derive(Clone, Debug, PartialEq)]
pub struct FilledRect {
    /// `[x0, y0, x1, y1]`, normalized so `x0 <= x1` and `y0 <= y1`: what is painted, or the box
    /// around it when `quad` is set.
    pub rect: [f64; 4],
    /// The corners of a rectangle that is turned or sheared on the page: the part of it inside
    /// `rect` is what is painted. `None` when `rect` itself is.
    pub quad: Option<[[f64; 2]; 4]>,
    /// The color, opacity and blend mode it is painted with.
    pub paint: Paint,
    /// Paint position: `(content-stream index, operator index in the joined stream)`.
    /// Rectangles inside a form XObject carry the `Do` operator's position.
    pub pos: (usize, usize),
}

impl FilledRect {
    /// The area of `b` this cover paints over.
    pub fn over(&self, b: &[f64; 4]) -> f64 {
        let part = [self.rect[0].max(b[0]), self.rect[1].max(b[1]), self.rect[2].min(b[2]), self.rect[3].min(b[3])];
        if !(part[2] > part[0] && part[3] > part[1]) {
            return 0.0;
        }
        match &self.quad {
            None => (part[2] - part[0]) * (part[3] - part[1]),
            Some(quad) => quad_area_in(quad, &part),
        }
    }

    /// Whether this cover paints over the point `p`.
    pub fn contains(&self, p: [f64; 2]) -> bool {
        let [x0, y0, x1, y1] = self.rect;
        x0 <= p[0] && p[0] <= x1 && y0 <= p[1] && p[1] <= y1 && self.quad.as_ref().is_none_or(|quad| in_quad(quad, p))
    }
}

/// Whether the point `p` is inside the convex `quad`, whichever way round its corners go.
fn in_quad(quad: &[[f64; 2]; 4], p: [f64; 2]) -> bool {
    let [a, b, c, d] = *quad;
    let sides = [(a, b), (b, c), (c, d), (d, a)].map(|(a, b)| (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]));
    sides.iter().all(|s| *s >= 0.0) || sides.iter().all(|s| *s <= 0.0)
}

/// The area of the convex `quad` inside the rectangle `b`: the quad is cut along each side of
/// `b` in turn, and what is left is measured.
fn quad_area_in(quad: &[[f64; 2]; 4], b: &[f64; 4]) -> f64 {
    // Each cut adds at most one corner: four corners, four cuts.
    let (mut poly, mut n) = ([[0.0; 2]; 8], 4);
    poly[..4].copy_from_slice(quad);
    for (axis, bound, keep_above) in [(0, b[0], true), (0, b[2], false), (1, b[1], true), (1, b[3], false)] {
        let inside = |p: &[f64; 2]| if keep_above { p[axis] >= bound } else { p[axis] <= bound };
        let (mut cut, mut m) = ([[0.0; 2]; 8], 0);
        for i in 0..n {
            let (Some(p), Some(q)) = (poly.get(i), poly.get((i + 1) % n)) else { return 0.0 };
            if inside(p)
                && let Some(slot) = cut.get_mut(m)
            {
                *slot = *p;
                m += 1;
            }
            if inside(p) != inside(q)
                && let Some(slot) = cut.get_mut(m)
            {
                let t = (bound - p[axis]) / (q[axis] - p[axis]);
                *slot = [p[0] + t * (q[0] - p[0]), p[1] + t * (q[1] - p[1])];
                slot[axis] = bound;
                m += 1;
            }
        }
        (poly, n) = (cut, m);
        if n < 3 {
            return 0.0;
        }
    }
    let twice: f64 = (0..n).filter_map(|i| Some((poly.get(i)?, poly.get((i + 1) % n)?))).map(|(p, q)| p[0] * q[1] - q[0] * p[1]).sum();
    if twice.is_finite() { twice.abs() / 2.0 } else { 0.0 }
}

#[derive(Clone)]
struct Gs {
    ctm: Matrix,
    /// The non-stroking color, `None` when it is not known: a pattern, or a color in a space
    /// that is not converted here.
    fill: Option<[f64; 3]>,
    fill_space: Space,
    alpha: f64,
    stroke: Option<[f64; 3]>,
    stroke_space: Space,
    stroke_alpha: f64,
    /// Line width, in the space the path is drawn in.
    width: f64,
    /// Line cap (`J`, `/LC`): 0 butt, 1 round, 2 projecting square.
    cap: i64,
    /// The dash pattern (`d`, `/D`), when a stroke has gaps: it paints its dashes and leaves
    /// them. `None` is the solid line.
    dash: Option<Rc<Dash>>,
    /// The blend mode (`/BM`).
    blend: Blend,
    /// The text rendering mode adds the glyphs to the clipping path (`Tr` 4 to 7).
    text_clips: bool,
    clip: Clip,
}

/// A color space, as far as its colors are converted here.
#[derive(Clone, Copy, PartialEq)]
enum Space {
    /// One component, 0 black to 1 white: DeviceGray, CalGray, a one-component ICC profile.
    Gray,
    /// DeviceRGB, CalRGB, a three-component ICC profile.
    Rgb,
    /// DeviceCMYK, or (`false`) a four-component ICC profile, which starts out with no ink.
    Cmyk(bool),
    /// A pattern space, or one whose colors are not converted (Lab, Indexed, Separation,
    /// DeviceN): what is painted in it has a color that is not known.
    Other,
}

impl Space {
    /// The color a space starts out with when it is selected (ISO 32000-2 §8.6.8, Table 73).
    fn initial(self) -> Option<[f64; 3]> {
        match self {
            Space::Gray | Space::Rgb | Space::Cmyk(true) => Some([0.0; 3]),
            Space::Cmyk(false) => Some([1.0; 3]),
            Space::Other => None,
        }
    }

    /// The color these `sc`/`scn` operands name in this space, if they are its components.
    fn color(self, operands: &[Object]) -> Option<[f64; 3]> {
        let v: Vec<f64> = operands.iter().map(|o| o.as_f64().filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0))).collect::<Option<_>>()?;
        match (self, v.as_slice()) {
            (Space::Gray, [g]) => Some([*g; 3]),
            (Space::Rgb, [r, g, b]) => Some([*r, *g, *b]),
            // Naive CMYK -> RGB; good enough to tell black from white.
            (Space::Cmyk(_), [c, m, y, k]) => Some([(1.0 - c) * (1.0 - k), (1.0 - m) * (1.0 - k), (1.0 - y) * (1.0 - k)]),
            _ => None,
        }
    }

    /// The space `name` selects (`cs`/`CS`): a device space, or the one the resources give
    /// that name.
    fn named(doc: &Document, resources: &Dict, name: &[u8]) -> Space {
        let family = |name: &[u8], components: Option<i64>| match (name, components) {
            (b"DeviceGray" | b"CalGray", _) | (b"ICCBased", Some(1)) => Space::Gray,
            (b"DeviceRGB" | b"CalRGB", _) | (b"ICCBased", Some(3)) => Space::Rgb,
            (b"DeviceCMYK", _) => Space::Cmyk(true),
            (b"ICCBased", Some(4)) => Space::Cmyk(false),
            _ => Space::Other,
        };
        if matches!(name, b"DeviceGray" | b"DeviceRGB" | b"DeviceCMYK" | b"Pattern") {
            return family(name, None);
        }
        let spaces = resources.get(b"ColorSpace").map(|o| doc.resolve(o));
        let space = spaces.as_deref().and_then(Object::as_dict).and_then(|d| d.get(name)).map(|o| doc.resolve(o));
        match space.as_deref() {
            Some(Object::Array(a)) => {
                let name = a.first().map(|o| doc.resolve(o));
                let profile = a.get(1).map(|o| doc.resolve(o));
                let components = match profile.as_deref() {
                    Some(Object::Stream(s)) => s.dict.get(b"N").and_then(|n| doc.resolve(n).as_int()),
                    _ => None,
                };
                name.as_deref().and_then(Object::as_name).map_or(Space::Other, |name| family(name, components))
            }
            Some(o) => o.as_name().map_or(Space::Other, |name| family(name, None)),
            None => Space::Other,
        }
    }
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

/// The points one subpath keeps: a rectangle's four corners and a repeated start point.
const SUB_POINTS: usize = 5;
/// Rectangles painted over each other in one path that are worked out exactly
/// ([`painted_union`]); more of them are each counted whole.
const MAX_OVERLAPPING: usize = 16;
/// Pairs of subpaths compared for one fill, to find the ones painted over each other; past it
/// every rectangle among them is counted whole.
const MAX_PAIRS: usize = 4_000_000;
/// Pairs compared (or cells of a fill's grid looked at) that cost as much as one operator,
/// against [`MAX_OPS`].
const PAIRS_PER_OP: usize = 64;

/// One subpath of the path under construction, with its points already mapped to user space.
#[derive(Clone, Copy)]
struct Sub {
    /// The points of a `plain` subpath, `len` of them. Of any other, the two corners of the
    /// box that holds it (infinite when a point of it could not be read).
    pts: [[f64; 2]; SUB_POINTS],
    len: u8,
    /// Straight lines between no more than [`SUB_POINTS`] readable points: `m`/`l`, or `re`.
    plain: bool,
    /// Closed by `h`, or as `re` closes itself.
    closed: bool,
}

impl Sub {
    fn at(p: [f64; 2]) -> Sub {
        Sub { pts: [p; SUB_POINTS], len: 1, plain: true, closed: false }
    }

    /// A subpath whose extent is not known: it may lie over any other.
    fn unknown() -> Sub {
        Sub { pts: [[f64::NEG_INFINITY; 2], [f64::INFINITY; 2], [0.0; 2], [0.0; 2], [0.0; 2]], len: 2, plain: false, closed: false }
    }

    fn points(&self) -> &[[f64; 2]] {
        self.pts.get(..usize::from(self.len)).unwrap_or_default()
    }

    /// The box that holds the subpath.
    fn bbox(&self) -> [f64; 4] {
        let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        for [x, y] in self.points() {
            b = [b[0].min(*x), b[1].min(*y), b[2].max(*x), b[3].max(*y)];
        }
        b
    }

    /// No longer `plain` (a curve, a sixth point): kept by its box, grown to hold `more`.
    /// `None` is a point that could not be read.
    fn grown(&self, more: Option<&[[f64; 2]]>) -> Sub {
        let (Some(more), true) = (more, self.bbox().iter().all(|v| v.is_finite())) else { return Sub::unknown() };
        let mut b = self.bbox();
        for [x, y] in more {
            b = [b[0].min(*x), b[1].min(*y), b[2].max(*x), b[3].max(*y)];
        }
        let mut sub = Sub::unknown();
        (sub.pts[0], sub.pts[1]) = ([b[0], b[1]], [b[2], b[3]]);
        sub
    }

    /// The shape a fill of this subpath paints by itself, if it is a rectangle, turned or
    /// not. A fill closes the subpath (ISO 32000-2 §8.5.3.3), and a repeated start point is
    /// dropped first.
    fn shape(&self) -> Option<Shape> {
        if !self.plain {
            return None;
        }
        let mut pts = self.points();
        if let [first, rest @ .., last] = pts
            && rest.len() == 3
            && (first[0] - last[0]).abs() <= EPS
            && (first[1] - last[1]).abs() <= EPS
        {
            pts = pts.get(..4)?;
        }
        Shape::of(<[[f64; 2]; 4]>::try_from(pts).ok()?)
    }

    /// The way round the subpath runs: positive against the clock.
    fn turn(&self) -> f64 {
        let pts = self.points();
        let twice: f64 =
            (0..pts.len()).filter_map(|i| Some((pts.get(i)?, pts.get((i + 1) % pts.len())?))).map(|(p, q)| p[0] * q[1] - q[0] * p[1]).sum();
        twice.signum()
    }
}

/// The path under construction, as far as the audit cares about it: its subpaths, each a
/// shape of its own (ISO 32000-2 §8.5.2.1). The points are mapped to user space as they are
/// read, so a `cm` between them and the painting operator moves nothing that is drawn.
#[derive(Default)]
struct Path {
    subs: Vec<Sub>,
}

impl Path {
    /// `m`: a new subpath at `p` (`None`: not readable). A subpath of one point paints
    /// nothing and is not kept.
    fn move_to(&mut self, p: Option<[f64; 2]>) {
        if self.subs.last().is_some_and(|last| last.plain && last.len == 1) {
            self.subs.pop();
        }
        self.subs.push(p.map_or(Sub::unknown(), Sub::at));
    }

    /// `l`: a line to `p`. After a closed subpath it starts a new one at that one's first
    /// point, which is the current point then (ISO 32000-2 §8.5.2.1, Table 58).
    fn line_to(&mut self, p: Option<[f64; 2]>) {
        let more = p.as_ref().map(std::slice::from_ref);
        let next = match (self.subs.last_mut(), p) {
            (Some(last), Some(p)) if last.plain && !last.closed => match last.pts.get_mut(usize::from(last.len)) {
                Some(slot) => {
                    *slot = p;
                    last.len += 1;
                    return;
                }
                None => last.grown(more),
            },
            (Some(last), Some(p)) if last.plain => {
                let mut sub = Sub::at(last.pts[0]);
                (sub.pts[1], sub.len) = (p, 2);
                self.subs.push(sub);
                return;
            }
            (Some(last), _) => last.grown(more),
            // No current point to draw from.
            (None, _) => Sub::unknown(),
        };
        self.replace_open(next);
    }

    /// `c`/`v`/`y`: a curve, held by its control `points`.
    fn curve_to(&mut self, points: Option<&[[f64; 2]]>) {
        let next = match self.subs.last() {
            Some(last) if last.plain && last.closed => Sub::at(last.pts[0]).grown(points),
            Some(last) => last.grown(points),
            None => Sub::unknown(),
        };
        self.replace_open(next);
    }

    /// Put `next` in place of the last subpath when it continues it, after it when the last
    /// one is closed and complete.
    fn replace_open(&mut self, next: Sub) {
        match self.subs.last_mut() {
            Some(last) if !(last.plain && last.closed) => *last = next,
            _ => self.subs.push(next),
        }
    }

    /// `re`: a closed subpath with these corners (`None`: not readable).
    fn rect(&mut self, corners: Option<[[f64; 2]; 4]>) {
        let Some([a, b, c, d]) = corners else { return self.subs.push(Sub::unknown()) };
        if self.subs.last().is_some_and(|last| last.plain && last.len == 1) {
            self.subs.pop();
        }
        self.subs.push(Sub { pts: [a, b, c, d, a], len: 4, plain: true, closed: true });
    }

    /// `h`.
    fn close(&mut self) {
        if let Some(last) = self.subs.last_mut() {
            last.closed = true;
        }
    }

    /// The shapes a fill of this path paints, as far as they are rectangles, turned or not.
    ///
    /// Each subpath that is one is a cover by itself where no other subpath lies over it or
    /// against it. Where subpaths lie over each other the fill rule decides what is painted,
    /// and where they lie side by side they paint one area between them (ISO 32000-2
    /// §8.5.3.3): the nonzero winding number rule paints where the subpaths running one way
    /// round do not cancel those running the other, the even-odd rule (`even_odd`) where an
    /// odd number of them lie. Rectangles of the page lying over each other are worked out by
    /// that rule ([`painted_union`]). Anything else lying over a rectangle (a turned one, a
    /// curve, a subpath that could not be read, more than [`MAX_OVERLAPPING`] rectangles, more
    /// subpaths than [`MAX_PAIRS`] compares) may cut a hole in it that is not followed: the
    /// rectangle is counted whole, never left out. The comparisons are charged to `work`, and
    /// so is each group worked out by the rule, before it is.
    fn filled_shapes(&self, even_odd: bool, work: &mut Work) -> Result<Vec<Shape>, AuditError> {
        // A subpath with no extent paints nothing and lies over nothing (`>` is false for NaN).
        let subs: Vec<(&Sub, [f64; 4])> = self.subs.iter().map(|sub| (sub, sub.bbox())).filter(|(_, b)| b[2] > b[0] && b[3] > b[1]).collect();
        if let [(only, _)] = subs[..] {
            return Ok(only.shape().into_iter().collect());
        }
        let whole = || subs.iter().filter_map(|(sub, _)| sub.shape()).collect();
        // The subpaths lying over or against each other, in groups: swept from left to right.
        let mut order: Vec<usize> = (0..subs.len()).collect();
        order.sort_by(|a, b| key(&subs, *a).total_cmp(&key(&subs, *b)));
        let mut group: Vec<usize> = (0..subs.len()).collect();
        let mut pairs = 0usize;
        for (at, &i) in order.iter().enumerate() {
            let Some((_, a)) = subs.get(i) else { continue };
            for &j in order.get(at + 1..).unwrap_or_default() {
                let Some((_, b)) = subs.get(j) else { continue };
                if b[0] > a[2] + EPS {
                    break;
                }
                pairs += 1;
                if pairs > MAX_PAIRS {
                    work.spend(pairs / PAIRS_PER_OP)?;
                    return Ok(whole());
                }
                if b[1] <= a[3] + EPS && a[1] <= b[3] + EPS {
                    let (ri, rj) = (root(&mut group, i), root(&mut group, j));
                    if let Some(slot) = group.get_mut(ri.max(rj)) {
                        *slot = ri.min(rj);
                    }
                }
            }
        }
        work.spend(pairs / PAIRS_PER_OP)?;
        // Each group under its first subpath, in the order the subpaths were drawn.
        let mut members: Vec<Vec<usize>> = vec![Vec::new(); subs.len()];
        for i in 0..subs.len() {
            let r = root(&mut group, i);
            if let Some(m) = members.get_mut(r) {
                m.push(i);
            }
        }
        let mut out = Vec::new();
        for member in members.iter().filter(|m| !m.is_empty()) {
            let shapes = || member.iter().filter_map(|i| subs.get(*i)).map(|(sub, _)| (sub.shape(), sub.turn()));
            let rects: Option<Vec<([f64; 4], f64)>> =
                shapes().map(|(shape, turn)| shape.filter(|s| s.quad.is_none()).map(|s| (s.rect, turn))).collect();
            match rects {
                Some(rects) if member.len() > 1 && member.len() <= MAX_OVERLAPPING => {
                    out.extend(painted_union(&rects, even_odd, work)?.into_iter().map(|rect| Shape { rect, quad: None }));
                }
                _ => out.extend(shapes().filter_map(|(shape, _)| shape)),
            }
        }
        Ok(out)
    }

    /// The shapes a stroke of this path paints: each subpath of one segment is stroked by
    /// itself, and a dash pattern starts again with it (ISO 32000-2 §8.4.3.6). Every dash is
    /// charged to `work` as it is followed, so the dashes of all the segments together are
    /// never kept past the bound.
    fn stroked_shapes(&self, gs: &Gs, work: &mut Work) -> Result<Vec<Shape>, AuditError> {
        let segments = self.subs.iter().filter(|sub| sub.plain).filter_map(|sub| <[[f64; 2]; 2]>::try_from(sub.points()).ok());
        let mut out = Vec::new();
        for segment in segments {
            out.extend(stroked_segment(segment, gs, work)?);
        }
        Ok(out)
    }
}

/// The left edge of the box of the subpath at `i`, to sort by.
fn key(subs: &[(&Sub, [f64; 4])], i: usize) -> f64 {
    subs.get(i).map_or(f64::INFINITY, |(_, b)| b[0])
}

/// The first subpath of the group that `i` is in, with the way to it shortened.
fn root(group: &mut [usize], mut i: usize) -> usize {
    // A group points to a lower index, so the walk ends.
    while let Some(&up) = group.get(i)
        && up != i
    {
        if let (Some(above), Some(slot)) = (group.get(up).copied(), group.get_mut(i)) {
            *slot = above;
        }
        i = up;
    }
    i
}

/// What a fill paints of rectangles of the page lying over each other, each given with the way
/// round it runs, as the largest rectangles that fit in the painted area (they may overlap: a
/// word hidden by two of the path's rectangles side by side lies under one of these). Under the
/// nonzero winding number rule a point is painted when the rectangles around it running one way
/// do not cancel those running the other; under the even-odd rule, when their number is odd
/// (ISO 32000-2 §8.5.3.3).
///
/// The grid between the rectangles' edges is charged to `work` before it is laid out (a cell
/// asks every rectangle, and every run of rows is swept across the columns), and each rectangle
/// found is charged as one operator before it is kept: sixteen rectangles can paint hundreds.
fn painted_union(rects: &[([f64; 4], f64)], even_odd: bool, work: &mut Work) -> Result<Vec<[f64; 4]>, AuditError> {
    let edges = |axis: usize| {
        let mut v: Vec<f64> = rects.iter().flat_map(|(r, _)| [r[axis], r[axis + 2]]).collect();
        v.sort_by(f64::total_cmp);
        v.dedup_by(|b, a| *b - *a <= EPS);
        v
    };
    let (xs, ys) = (edges(0), edges(1));
    let (nx, ny) = (xs.len().saturating_sub(1), ys.len().saturating_sub(1));
    let cells = nx.saturating_mul(ny);
    work.spend(cells.saturating_mul(rects.len()).saturating_add(cells.saturating_mul(ny)) / PAIRS_PER_OP)?;
    // Each cell between neighbouring edges is painted or bare as a whole.
    let cell = |i: usize, j: usize| -> Option<bool> {
        let (x, y) = ((xs.get(i)? + xs.get(i + 1)?) / 2.0, (ys.get(j)? + ys.get(j + 1)?) / 2.0);
        let around = rects.iter().filter(|(r, _)| r[0] < x && x < r[2] && r[1] < y && y < r[3]);
        Some(if even_odd { around.count() % 2 == 1 } else { around.map(|(_, turn)| turn).sum::<f64>() != 0.0 })
    };
    let painted: Vec<Vec<bool>> = (0..ny).map(|j| (0..nx).map(|i| cell(i, j).unwrap_or(false)).collect()).collect();
    let row_painted =
        |j: usize, from: usize, to: usize| painted.get(j).and_then(|row| row.get(from..to)).is_some_and(|cells| cells.iter().all(|c| *c));
    let mut out = Vec::new();
    for bottom in 0..ny {
        // The columns painted in every row from `bottom` up to `top`.
        let mut all = vec![true; nx];
        for top in bottom..ny {
            for (i, a) in all.iter_mut().enumerate() {
                *a &= painted.get(top).and_then(|row| row.get(i)).copied().unwrap_or(false);
            }
            let mut from = 0;
            while from < nx {
                let run = all.get(from..).unwrap_or_default().iter().take_while(|a| **a).count();
                if run == 0 {
                    from += 1;
                    continue;
                }
                let to = from + run;
                // Kept when it can grow neither down nor up (it cannot grow sideways).
                let grows = (bottom > 0 && row_painted(bottom - 1, from, to)) || (top + 1 < ny && row_painted(top + 1, from, to));
                if let (false, Some(x0), Some(y0), Some(x1), Some(y1)) = (grows, xs.get(from), ys.get(bottom), xs.get(to), ys.get(top + 1)) {
                    work.spend(1)?;
                    out.push([*x0, *y0, *x1, *y1]);
                }
                from = to;
            }
        }
    }
    Ok(out)
}

/// What a paint covers: `rect`, or the part of the parallelogram `quad` inside it.
#[derive(Clone, Copy)]
struct Shape {
    rect: [f64; 4],
    quad: Option<[[f64; 2]; 4]>,
}

// CTM products leave rounding noise, so corners compare with a tolerance (in points).
const EPS: f64 = 1e-6;

impl Shape {
    /// The shape with these corners in order, when they make a rectangle of the page or one
    /// that is turned or sheared (a parallelogram, which is what a CTM makes of a rectangle).
    fn of(quad: [[f64; 2]; 4]) -> Option<Shape> {
        let same = |a: f64, b: f64| (a - b).abs() <= EPS;
        let [a, b, c, d] = quad;
        let fits = |first_horizontal: bool| {
            [(a, b), (b, c), (c, d), (d, a)]
                .iter()
                .enumerate()
                .all(|(i, (p, q))| if (i % 2 == 0) == first_horizontal { same(p[1], q[1]) } else { same(p[0], q[0]) })
        };
        let (xs, ys) = ([a[0], b[0], c[0], d[0]], [a[1], b[1], c[1], d[1]]);
        let rect = [
            xs.into_iter().fold(f64::INFINITY, f64::min),
            ys.into_iter().fold(f64::INFINITY, f64::min),
            xs.into_iter().fold(f64::NEG_INFINITY, f64::max),
            ys.into_iter().fold(f64::NEG_INFINITY, f64::max),
        ];
        if fits(true) || fits(false) {
            return (rect[2] - rect[0] > EPS && rect[3] - rect[1] > EPS).then_some(Shape { rect, quad: None });
        }
        // Opposite sides equal, and the corners not on one line. (`>` is false for NaN.)
        let parallelogram = same(a[0] + c[0], b[0] + d[0]) && same(a[1] + c[1], b[1] + d[1]);
        let area = ((b[0] - a[0]) * (d[1] - a[1]) - (b[1] - a[1]) * (d[0] - a[0])).abs();
        (parallelogram && area > EPS && area.is_finite()).then_some(Shape { rect, quad: Some(quad) })
    }
}

/// The shapes a stroke of the segment from `a` to `b` paints: the rectangle the
/// pen sweeps in the space the path is drawn in (the segment widened by half the line width
/// each side, and lengthened by as much at each end under a projecting square cap), as the
/// CTM puts it on the page; under a dash pattern, the stretches of it the pattern paints
/// ([`Dash::stretches`], which charges the dashes it follows to `work`). A round cap paints
/// a half disc past the end and leaves the corners of its box bare, so it is not counted:
/// the cover is the body of the stroke, as under a butt cap.
fn stroked_segment([a, b]: [[f64; 2]; 2], gs: &Gs, work: &mut Work) -> Result<Vec<Shape>, AuditError> {
    let [m0, m1, m2, m3, ..] = gs.ctm.0;
    let det = m0 * m3 - m1 * m2;
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    // The segment in the space it is drawn in, where the pen is as wide as the line width
    // and the dashes have their lengths.
    let (vx, vy) = ((dx * m3 - dy * m2) / det, (dy * m0 - dx * m1) / det);
    let len = vx.hypot(vy);
    // One unit along the stroke, and half the width across it, on the page.
    let along = [dx / len, dy / len];
    let (nx, ny) = (-vy / len * gs.width / 2.0, vx / len * gs.width / 2.0);
    let across = [nx * m0 + ny * m2, nx * m1 + ny * m3];
    // A hairline covers nothing, nor does a segment or a CTM with no extent (NaN).
    let wide = across[0].hypot(across[1]);
    if wide.is_nan() || wide <= EPS || !len.is_finite() || len <= 0.0 {
        return Ok(Vec::new());
    }
    let corner = |at: f64, side: f64| [a[0] + at * along[0] + side * across[0], a[1] + at * along[1] + side * across[1]];
    let cap = if gs.cap == 2 { gs.width / 2.0 } else { 0.0 };
    let stretches = match &gs.dash {
        None => vec![[-cap, len + cap, 1.0]],
        Some(dash) => dash.stretches(gs.width, gs.cap, len, work)?,
    };
    let shape = |[from, to, reach]: [f64; 3]| Shape::of([corner(from, reach), corner(to, reach), corner(to, -reach), corner(from, -reach)]);
    Ok(stretches.into_iter().filter_map(shape).collect())
}

/// A dash pattern with gaps in it (ISO 32000-2 §8.4.3.6).
struct Dash {
    /// The lengths of the dashes and the gaps, in turn; an odd number of them is gone through
    /// twice, each length a dash the first time and a gap the second.
    lengths: Vec<f64>,
    phase: f64,
    /// The sum of the lengths, the sum of those that are dashes in the first turn through them,
    /// and the longest gap: worked out once, so a stroke of many segments does not go through
    /// a long array once for each.
    total: f64,
    painted: f64,
    gap: f64,
}

impl Dash {
    /// The pattern of a dash array and phase, or `None` when a stroke with it is solid: no
    /// array or an empty one, or one without a gap (`[5 0]`). So is an array the standard does
    /// not allow (a negative length, no length above zero, something that is no number): what a
    /// viewer makes of it is not known, and the line is counted as painted.
    ///
    /// The lengths are charged to `work` before they are read, each time the pattern is set (a
    /// `gs` can set the same long array over and over).
    fn of(doc: &Document, array: Option<&Object>, phase: Option<f64>, work: &mut Work) -> Result<Option<Rc<Dash>>, AuditError> {
        let Some(array) = array.and_then(Object::as_array) else { return Ok(None) };
        work.spend(array.len())?;
        let Some(lengths) = array.iter().map(|o| doc.resolve(o).as_f64().filter(|v| v.is_finite() && *v >= 0.0)).collect::<Option<Vec<f64>>>() else {
            return Ok(None);
        };
        // A length is a gap in some turn through them at least: all of an odd number of them.
        let odd = lengths.len() % 2 == 1;
        let gap = lengths.iter().enumerate().filter(|(i, _)| odd || i % 2 == 1).map(|(_, l)| *l).fold(0.0, f64::max);
        let (total, painted) = (lengths.iter().sum::<f64>(), lengths.iter().step_by(2).sum());
        let dash = Dash { lengths, phase: phase.filter(|p| p.is_finite()).unwrap_or(0.0), total, painted, gap };
        Ok((total > 0.0 && total.is_finite() && gap > 0.0).then(|| Rc::new(dash)))
    }

    /// The stretches of a stroke `len` long that this pattern paints, each as `[from, to,
    /// reach]`: where it starts and ends along the stroke (past the ends under a projecting
    /// square cap, which lengthens every dash), and how much of half the line width it reaches
    /// to each side. Lengths are in the space the stroke is drawn in.
    ///
    /// - Round caps over gaps shorter than the line width close them: the discs at the ends of
    ///   two dashes meet, and paint a band between the dashes that is `sqrt(1 - (gap/width)^2)`
    ///   of the width. That band is the one stretch, kept a gap away from each end of the
    ///   stroke, where a gap may have no dash beyond it.
    /// - A pattern no longer than the stroke is wide is a screen over the text, not marks along
    ///   it: square caps close its gaps; otherwise it counts as painted when it paints half of
    ///   the stroke or more (what hides a word, [`crate::WORD_FRACTION`]) and not at all below.
    /// - Any other pattern is followed dash by dash (overlapping ones joined), and each dash is
    ///   a cover of its own. Followed past [`MAX_DASHES`], it is judged as a screen.
    ///
    /// Each length gone through is charged to `work` before its dash is kept.
    fn stretches(&self, width: f64, cap: i64, len: f64, work: &mut Work) -> Result<Vec<[f64; 3]>, AuditError> {
        let (gap, total, painted) = (self.gap, self.total, self.painted);
        if cap == 1 && gap < width {
            let reach = (1.0 - (gap / width).powi(2)).sqrt();
            return Ok(if len > 2.0 * gap { vec![[gap, len - gap, reach]] } else { Vec::new() });
        }
        let end = if cap == 2 { width / 2.0 } else { 0.0 };
        let odd = self.lengths.len() % 2 == 1;
        let screen = || {
            let share = if odd { 0.5 } else { painted / total };
            if cap == 2 && gap <= width {
                if len + end > 2.0 * gap - end { vec![[gap - end, len - gap + end, 1.0]] } else { Vec::new() }
            } else if share >= crate::WORD_FRACTION {
                vec![[0.0, len, 1.0]]
            } else {
                Vec::new()
            }
        };
        let period = if odd { 2.0 * total } else { total };
        if period <= width {
            return Ok(screen());
        }
        // The pattern starts `phase` before the stroke does.
        let mut at = -self.phase.rem_euclid(period);
        let mut out: Vec<[f64; 3]> = Vec::new();
        for (i, length) in self.lengths.iter().cycle().enumerate() {
            work.spend(1)?;
            if i >= MAX_DASHES {
                return Ok(screen());
            }
            let (from, to) = (at, at + length);
            at = to;
            if from > len {
                break;
            }
            if i % 2 == 1 || to < 0.0 {
                continue;
            }
            let (from, to) = (from.max(0.0) - end, to.min(len) + end);
            match out.last_mut() {
                Some(last) if last[1] >= from => last[1] = to,
                _ => out.push([from, to, 1.0]),
            }
        }
        Ok(out)
    }
}

impl Default for Gs {
    fn default() -> Self {
        Gs {
            ctm: Matrix::IDENTITY,
            fill: Some([0.0, 0.0, 0.0]),
            fill_space: Space::Gray,
            alpha: 1.0,
            stroke: Some([0.0, 0.0, 0.0]),
            stroke_space: Space::Gray,
            stroke_alpha: 1.0,
            width: 1.0,
            cap: 0,
            dash: None,
            blend: Blend::Normal,
            text_clips: false,
            clip: Clip(None),
        }
    }
}

struct Walker<'a> {
    doc: &'a Document,
    pieces: &'a Pieces,
    out: Vec<FilledRect>,
    work: &'a mut Work,
    /// Decoded bytes and form entries left for the page, its forms included: spending either
    /// fails the audit.
    budget: DecodeBudget,
}

impl<'a> Walker<'a> {
    fn bump(&mut self) -> Result<(), AuditError> {
        self.work.spend(1)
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
        let mut path = Path::default();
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
                // The points of a path under construction are in user space already: a `cm`
                // before it is painted moves none of them, and takes no cover out of the count.
                b"cm" => {
                    if let Some(m) = Matrix::from_operands(&op.operands)
                        && m.0.iter().all(|v| v.is_finite())
                    {
                        gs.ctm = m.then(&gs.ctm);
                    }
                }
                b"g" | b"G" => {
                    if let Some(v) = op.num(0).filter(|v| v.is_finite()) {
                        let v = v.clamp(0.0, 1.0);
                        gs.set_color(op.op[0] == b'G', Space::Gray, Some([v, v, v]));
                    }
                }
                b"rg" | b"RG" => {
                    if let Some([r, g, b]) = op.nums::<3>()
                        && [r, g, b].iter().all(|v| v.is_finite())
                    {
                        gs.set_color(op.op[0] == b'R', Space::Rgb, Some([r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)]));
                    }
                }
                b"k" | b"K" => {
                    if op.nums::<4>().is_some() {
                        let k = op.operands.len().saturating_sub(4);
                        gs.set_color(op.op[0] == b'K', Space::Cmyk(true), Space::Cmyk(true).color(op.operands.get(k..).unwrap_or_default()));
                    }
                }
                // Selecting a space sets its initial color; `sc`/`scn` then name a color by
                // its components. A pattern, and a color in a space that is not converted
                // here, leave the color unknown: the paint is counted, whatever it shows.
                b"cs" | b"CS" => {
                    let space = op.name(0).map_or(Space::Other, |name| Space::named(self.doc, resources, name));
                    gs.set_color(op.op[0] == b'C', space, space.initial());
                }
                b"sc" | b"SC" | b"scn" | b"SCN" => {
                    let stroking = op.op[0] == b'S';
                    let space = if stroking { gs.stroke_space } else { gs.fill_space };
                    gs.set_color(stroking, space, space.color(&op.operands));
                }
                b"d" => gs.dash = Dash::of(self.doc, op.back(1), op.num_back(0), self.work)?,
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
                        ext_state(self.doc, resources, name, gs, self.work)?;
                    }
                }
                b"re" => {
                    let corners = op.nums::<4>().map(|[x, y, w, h]| [[x, y], [x + w, y], [x + w, y + h], [x, y + h]]);
                    path_box = path_box.with(&gs.ctm, corners.as_ref().map(|c| &c[..]));
                    // By its corners, as a path drawn with `m`/`l` is: under a CTM that turns or
                    // shears it, it is no rectangle of the page.
                    path.rect(corners.and_then(|c| Some([user(gs, c[0])?, user(gs, c[1])?, user(gs, c[2])?, user(gs, c[3])?])));
                }
                b"m" => {
                    path_box = path_box.with(&gs.ctm, op.nums::<2>().as_ref().map(std::slice::from_ref));
                    path.move_to(op.nums::<2>().and_then(|p| user(gs, p)));
                }
                b"l" => {
                    path_box = path_box.with(&gs.ctm, op.nums::<2>().as_ref().map(std::slice::from_ref));
                    path.line_to(op.nums::<2>().and_then(|p| user(gs, p)));
                }
                b"h" => path.close(),
                // `b`/`b*` close the path before filling it, which the fill does anyway.
                b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" => {
                    let done = std::mem::take(&mut path);
                    if matches!(op.op.as_slice(), b"B" | b"B*" | b"b" | b"b*") {
                        self.stroke(&done, gs, pos)?;
                    }
                    let shapes = done.filled_shapes(matches!(op.op.as_slice(), b"f*" | b"B*" | b"b*"), self.work)?;
                    let paint = Paint { rgb: gs.fill, alpha: gs.alpha, blend: gs.blend };
                    for Shape { rect, quad } in shapes.into_iter().filter_map(|shape| gs.painted(shape, &paint)) {
                        self.out.push(FilledRect { rect, quad, paint, pos });
                    }
                    path_box = PathBox::Empty;
                    gs.clip_to(&mut clip_next);
                }
                b"S" | b"s" => {
                    self.stroke(&std::mem::take(&mut path), gs, pos)?;
                    path_box = PathBox::Empty;
                    gs.clip_to(&mut clip_next);
                }
                b"n" => {
                    path = Path::default();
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
                    let points: Option<Vec<[f64; 2]>> = points.and_then(|points| points.into_iter().map(|p| user(gs, p)).collect());
                    path.curve_to(points.as_deref());
                }
                b"Do" => {
                    if let Some(name) = op.name(0) {
                        if depth >= MAX_DEPTH {
                            return Err(AuditError::TooDeep);
                        }
                        self.walk_xobject(name, gs, resources, depth, pos)?;
                    }
                    path = Path::default();
                    path_box = PathBox::Empty;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Record what a stroke of `path` paints solid. The dashes followed count as operators.
    fn stroke(&mut self, path: &Path, gs: &Gs, pos: (usize, usize)) -> Result<(), AuditError> {
        let shapes = path.stroked_shapes(gs, self.work)?;
        let paint = Paint { rgb: gs.stroke, alpha: gs.stroke_alpha, blend: gs.blend };
        for Shape { rect, quad } in shapes.into_iter().filter_map(|shape| gs.painted(shape, &paint)) {
            self.out.push(FilledRect { rect, quad, paint, pos });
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
        if crate::subtype(self.doc, &stream.dict)?.as_deref() != Some(b"Form") {
            return Ok(());
        }
        self.walk_form(stream, gs, None, depth, pos)
    }

    /// Walk a form's content: placed by its `/Matrix` in the user space of `gs` for a form
    /// XObject, or, for the appearance stream of an annotation, into the annotation's
    /// rectangle `annot` (ISO 32000-2 §12.5.5, Algorithm 8.1).
    fn walk_form(&mut self, stream: &Stream, gs: &Gs, annot: Option<[f64; 4]>, depth: usize, pos: (usize, usize)) -> Result<(), AuditError> {
        let dict = &stream.dict;
        // Only an array of the right length is read: a `/Matrix` of a million numbers is none,
        // and is not gone through once for each `Do`.
        let numbers = |key: &[u8], len: usize| -> Option<Vec<f64>> {
            let array = dict.get(key).map(|o| self.doc.resolve(o))?;
            let array = array.as_array().filter(|a| a.len() == len)?;
            array.iter().map(|n| self.doc.resolve(n).as_f64().filter(|n| n.is_finite())).collect()
        };
        let matrix = numbers(b"Matrix", 6).and_then(|v| <[f64; 6]>::try_from(v).ok()).map_or(Matrix::IDENTITY, Matrix);
        let bbox = numbers(b"BBox", 4).and_then(|v| <[f64; 4]>::try_from(v).ok());
        let corners = bbox.map(|[x0, y0, x1, y1]| [[x0, y0], [x1, y0], [x1, y1], [x0, y1]]);
        let mut sub_gs = gs.clone();
        sub_gs.ctm = match annot {
            // The XObject matrix maps form space into the user space active at `Do`.
            None => matrix.then(&gs.ctm),
            // The box around the `/BBox` as the matrix places it is fitted to the rectangle.
            Some(rect) => {
                let Some(PathBox::Box(placed)) = corners.map(|c| PathBox::Empty.with(&matrix, Some(&c))) else { return Ok(()) };
                let (sx, sy) = ((rect[2] - rect[0]) / (placed[2] - placed[0]), (rect[3] - rect[1]) / (placed[3] - placed[1]));
                // An appearance with no extent, or a rectangle with none, shows nothing.
                if !(sx.is_finite() && sy.is_finite() && sx > 0.0 && sy > 0.0) {
                    return Ok(());
                }
                matrix.then(&Matrix([sx, 0.0, 0.0, sy, rect[0] - placed[0] * sx, rect[1] - placed[1] * sy]))
            }
        };
        let (sub_resources, empty) = (dict.get(b"Resources").map(|o| self.doc.resolve(o)), Dict::new());
        let sub_resources = sub_resources.as_deref().and_then(Object::as_dict).unwrap_or(&empty);
        if !self.budget.enter_form() {
            return Err(AuditError::TooManyForms);
        }
        // A form stream that cannot be decoded fails the audit: it might hide a cover.
        let data = self.budget.decode_strict(self.doc, stream)?;
        // A form paints inside its `/BBox` only (ISO 32000-2 §8.10.2): a rectangle of the page
        // unless the matrix turns or shears it, and then inside the box around it.
        if let Some(PathBox::Box(b)) = corners.map(|c| PathBox::Empty.with(&sub_gs.ctm, Some(&c))) {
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

/// A point of the path under construction, mapped to user space; `None` when it is no finite
/// number there.
fn user(gs: &Gs, [x, y]: [f64; 2]) -> Option<[f64; 2]> {
    let (x, y) = gs.ctm.apply(x, y);
    (x.is_finite() && y.is_finite()).then_some([x, y])
}

impl Gs {
    /// Set the stroking or the non-stroking color space and color.
    fn set_color(&mut self, stroking: bool, space: Space, color: Option<[f64; 3]>) {
        if stroking {
            (self.stroke_space, self.stroke) = (space, color);
        } else {
            (self.fill_space, self.fill) = (space, color);
        }
    }

    /// The part of `shape` that `paint` is laid on, if it can hide anything there: what the
    /// clip's box leaves of it. Whether it does hide the text under it is for
    /// [`Paint::hides`]; only a paint that paints nothing is left out here. (One at half opacity
    /// or less was left out too, and a wash over text that was hard to read went unseen.)
    fn painted(&self, shape: Shape, paint: &Paint) -> Option<Shape> {
        if paint.paints_nothing() {
            return None;
        }
        Some(Shape { rect: self.clip.painted(shape.rect)?, ..shape })
    }

    /// Put a clipping path asked for by `W` into force, now that its path is ended.
    fn clip_to(&mut self, asked: &mut Option<Option<[f64; 4]>>) {
        if let Some(shape) = asked.take() {
            self.clip = self.clip.narrowed(shape);
        }
    }
}

/// Apply what a named ExtGState sets of the state tracked here: the non-stroking and stroking
/// alphas (`/ca`, `/CA`), the line width (`/LW`), the line cap (`/LC`), the dash pattern (`/D`)
/// and the blend mode (`/BM`). A key it leaves out keeps its value. A soft mask (`/SMask`) is
/// not followed: how much of a paint it lets through is in a group of its own, and the paint
/// is counted as if it let all of it through. Overprint (`/OP`, `/op`, `/OPM`) depends on the
/// output device (ISO 32000-2 §8.6.7) and is not followed either: the paint is counted as
/// knocking out what is under it.
fn ext_state(doc: &Document, resources: &Dict, name: &[u8], gs: &mut Gs, work: &mut Work) -> Result<(), AuditError> {
    // Borrowed, not copied: a `gs` must not cost the size of the whole ExtGState table.
    let states = resources.get(b"ExtGState").map(|o| doc.resolve(o));
    let state = states.as_deref().and_then(Object::as_dict).and_then(|d| d.get(name)).map(|o| doc.resolve(o));
    let Some(state) = state.as_deref().and_then(Object::as_dict) else { return Ok(()) };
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
    // `[dashes phase]`, as the operands of `d`.
    if let Some(d) = entry(b"D") {
        let part = |i: usize| d.as_array().and_then(|a| a.get(i)).map(|o| doc.resolve(o));
        gs.dash = Dash::of(doc, part(0).as_deref(), part(1).and_then(|p| p.as_f64()), work)?;
    }
    if let Some(mode) = entry(b"BM") {
        // An array of names is gone through each time the state is set: its names count.
        work.spend(mode.as_array().map_or(0, Vec::len))?;
        gs.blend = blend_mode(doc, &mode);
    }
    Ok(())
}

/// The blend mode a `/BM` value puts in force: the name when it is a standard one, the first
/// standard name of an array of them, and Normal when there is none (ISO 32000-2 §11.6.3).
fn blend_mode(doc: &Document, value: &Object) -> Blend {
    let standard = |o: &Object| doc.resolve(o).as_name().and_then(Blend::named);
    let found = match value {
        Object::Array(names) => names.iter().find_map(standard),
        name => standard(name),
    };
    found.unwrap_or(Blend::Normal)
}

/// Every opaque filled rectangle drawn by a page's content (and its form XObjects), with paint
/// positions. A page's content streams are walked once, joined, with one graphics state, so
/// state set in an earlier stream is still in force in the later ones. Any content stream that
/// cannot be decoded, or content and forms that decode or enter past one page's [`DecodeBudget`]
/// in all, is an audit failure, never an empty result.
pub fn filled_rects(doc: &Document, page: &Dict) -> Result<Vec<FilledRect>, AuditError> {
    filled_rects_within(doc, page, &mut Work::page())
}

/// [`filled_rects`], with the work counted in `work`.
pub(crate) fn filled_rects_within(doc: &Document, page: &Dict, work: &mut Work) -> Result<Vec<FilledRect>, AuditError> {
    // Borrowed, not copied: a resource dictionary that every page shares is not copied once
    // for each of them.
    let (resources, empty) = (page.get(b"Resources").map(|o| doc.resolve(o)), Dict::new());
    let resources = resources.as_deref().and_then(Object::as_dict).unwrap_or(&empty);
    let contents = page.get(b"Contents").map(|c| (c, doc.resolve(c)));
    // The entries of an array are charged before any is looked at, and nothing is set aside
    // by their number: a long `/Contents` array of entries that are no streams, shared by
    // every page, would otherwise be gone through once for each page at no cost.
    let contents: &[Object] = match &contents {
        None => &[],
        Some((c, resolved)) => match &**resolved {
            Object::Array(a) => {
                work.spend(a.len())?;
                a
            }
            _ => std::slice::from_ref(*c),
        },
    };
    let mut budget = DecodeBudget::page();
    let mut streams = Vec::new();
    for c in contents {
        if let Object::Stream(s) = &*doc.resolve(c) {
            streams.push(budget.decode_strict(doc, s)?);
        }
    }
    let pieces = Pieces::join(&streams);
    let mut w = Walker { doc, pieces: &pieces, out: Vec::new(), work, budget };
    let mut gs = Gs::default();
    let mut stack = Vec::new();
    // Read one operator at a time: the joined stream can hold millions of them within the
    // decode budget, and the walk only ever needs the current one.
    w.walk_ops(ops(pieces.data()), &mut gs, &mut stack, resources, 0, None)?;
    Ok(w.out)
}

/// The paint position of the page's annotation number `i`: after all of the page's content,
/// in the order of the annotations.
pub(crate) fn annotation_pos(i: usize) -> (usize, usize) {
    (usize::MAX, i)
}

/// What the appearance streams of a page's annotations paint that can hide text, each given
/// as its normal appearance, the annotation's rectangle and its place among the page's
/// annotations (ISO 32000-2 §12.5.5): when an
/// annotation has an appearance stream, that is what is shown, whatever its other entries say.
/// Annotations are drawn over the page's content, so every cover here is painted after all of
/// the page's text. The streams share one [`DecodeBudget`] and operator bound, and one that
/// cannot be decoded fails the audit.
pub fn appearance_rects(doc: &Document, appearances: &[(Object, [f64; 4], usize)]) -> Result<Vec<FilledRect>, AuditError> {
    appearance_rects_within(doc, appearances, &mut Work::page())
}

/// [`appearance_rects`], with the work counted in `work`.
pub(crate) fn appearance_rects_within(
    doc: &Document,
    appearances: &[(Object, [f64; 4], usize)],
    work: &mut Work,
) -> Result<Vec<FilledRect>, AuditError> {
    let pieces = Pieces::join::<&[u8]>(&[]);
    let mut w = Walker { doc, pieces: &pieces, out: Vec::new(), work, budget: DecodeBudget::page() };
    for (appearance, rect, i) in appearances {
        w.bump()?;
        if let Object::Stream(stream) = &*doc.resolve(appearance) {
            w.walk_form(stream, &Gs::default(), Some(*rect), 0, annotation_pos(*i))?;
        }
    }
    Ok(w.out)
}
