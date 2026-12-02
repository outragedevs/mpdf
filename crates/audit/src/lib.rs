//! Verification tooling: audit a document for faux redactions.
//!
//! [`audit_redactions`] finds *faux redactions* — opaque filled rectangles drawn over text
//! that is still extractable underneath — and redaction annotations that were marked but
//! never applied. A properly applied redaction removes the text, so it never flags.
//!
//! A rectangle counts as a cover only when it was painted strictly *after* the text it
//! overlaps, and only when its paint leaves the text unreadable: under it, the text can no
//! longer be told from the paper (WCAG contrast below 3.0), and the paint is dark enough
//! against the text's own color. Page backgrounds, table shading and highlight marks are
//! therefore not flagged. A paint that shows white (or nearly so) over dark text hides it just
//! as well, the way forms are "whited out"; that is reported as its own kind,
//! [`FindingKind::HiddenUnderWhite`], so callers can decide (#2385). Opacity and blend mode
//! are part of the paint: black laid on with Multiply, or at an opacity of 0.9, hides; a
//! Multiply highlighter and a wash over black text do not. Paints at any opacity are judged by
//! what they leave: half-opaque white hides grey text it would leave black text readable under,
//! and a second layer of it hides the black text too ([`stacked`]).
//!
//! Covers come from the page content — filled rectangles and parallelograms (`re`, or a single
//! closed `m`/`l` subpath with those four corners, #1510), and a thick stroke along one segment
//! (a "marker" line, its projecting square caps included, its dashes followed) — and from the
//! annotations. An annotation that has an appearance stream is judged by what that stream
//! paints, whatever its type, since that is what a viewer shows (ISO 32000-2 §12.5.5). Without
//! one, a `/Highlight` dark enough to hide the text under it (#2385) and a
//! filled `/Square` likewise, or white (#2854), are covers; at a `/CA` below 1 a square is
//! judged as the translucent paint it is, and a highlight as one laid on with Multiply. A `/Redact` mark is reported
//! whatever its flags: Hidden or NoView hides the mark, not the text.
//!
//! Where the imaging model is not followed exactly the audit reports rather than stays silent,
//! and such a finding is a covered-text finding to be looked at: a paint whose color is not
//! known (a pattern, a Separation, DeviceN, Indexed or Lab color) is counted as if it were
//! black or white; a paint under a soft mask or with overprint as if neither were set; a paint
//! under a clip that is no rectangle as the part inside the box around the clip, and under a
//! clip made of text as unclipped.
//!
//! Detection limits (documented, not hidden): other filled paths, bent strokes, shadings and
//! images are not considered as covers; the round caps of a stroke are not counted, only its
//! body; text that was not
//! readable against white or black paper to begin with is not judged; what paints laid over
//! each other leave is judged for each word at points of it, and highlights without an appearance
//! stream are not among those paints; the opacity and blend
//! mode an annotation itself carries (`/CA`, `/BM`) are not applied to its appearance stream;
//! annotation
//! rectangles are compared in unrotated user space, so pages with `/Rotate` may misalign;
//! covers inside form XObjects and appearance streams are found, but only text drawn directly
//! in the page content is checked under them, so text inside a form XObject is not audited.
//!
//! The audit fails closed: any content that cannot be read (an undecodable content stream,
//! malformed annotations, form XObjects nested deeper than 32 or in a cycle) is an error, never
//! an empty finding list.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use pdfcraft_cos::{Dict, Document};
use pdfcraft_edit::TextLine;

mod cover;
mod paint;

use paint::{Blend, Paint};

#[cfg(test)]
mod tests;

/// What the audit found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FindingKind {
    /// An opaque dark cover (a filled rectangle, a thick stroke, a highlight annotation) hides
    /// text that is still extractable.
    CoveredText,
    /// A `/Redact` annotation was placed but never applied: the text is untouched.
    UnappliedMark,
    /// A white (or nearly white) opaque rectangle painted after text, or a white filled square
    /// annotation over it, hides it: the text is invisible on the page and still extractable (a
    /// "whited out" form).
    HiddenUnderWhite,
}

impl FindingKind {
    /// The stable machine-readable ID for this finding class.
    ///
    /// These strings are the crate's public vocabulary: they appear in CLI output and are
    /// the IDs a future machine-readable format would serialize. Do not rename them;
    /// add a new variant instead.
    pub fn id(self) -> &'static str {
        match self {
            FindingKind::CoveredText => "covered-text",
            FindingKind::UnappliedMark => "unapplied-mark",
            FindingKind::HiddenUnderWhite => "hidden-under-white",
        }
    }
}

/// One audit finding.
#[derive(Clone, Debug, PartialEq)]
pub struct AuditFinding {
    /// 0-based page index.
    pub page: usize,
    pub kind: FindingKind,
    /// The covering rectangle (or the mark's rectangle), in page user space, normalized so
    /// `rect[0] <= rect[2]` and `rect[1] <= rect[3]`.
    pub rect: [f64; 4],
    /// The extractable text the cover hides, lines joined with single spaces and trimmed.
    /// Empty when the document's permissions withhold copying (see [`audit_redactions`]).
    pub covered_text: String,
}

#[derive(Debug, thiserror::Error)]
pub enum AuditError {
    #[error("page {0}: {1}")]
    Text(usize, String),
    #[error("content walk exceeded the operator bound")]
    TooManyOps,
    #[error("form XObjects nest deeper than the audit follows")]
    TooDeep,
    #[error("content walk entered more form XObjects than the audit follows")]
    TooManyForms,
    #[error("page has a malformed /Annots entry")]
    BadAnnots,
    #[error("page has more covers and text lines than the audit compares")]
    TooManyComparisons,
    #[error("covered text exceeds the audit's report budget")]
    TooMuchOutput,
    #[error(transparent)]
    Cos(#[from] pdfcraft_cos::CosError),
    #[error(transparent)]
    Edit(#[from] pdfcraft_edit::EditError),
}

/// Fraction of a text line's ink (the area of its words), or of its box, that must lie under a
/// cover to count as hidden (see [`covers`]).
const COVER_FRACTION: f64 = 0.4;
/// Fraction of one word's area that must lie under a cover to count as hidden on its own, however
/// long the line around it (see [`covers`]).
const WORD_FRACTION: f64 = 0.5;
/// WCAG contrast ratio below which the text is unreadable against the cover.
const COVER_CONTRAST: f64 = 3.0;
/// Relative luminance from which an opaque cover counts as white (white is 1.0; `0.9 g`, the
/// kind of shading a table has, is 0.79): dark text under it is gone, not shaded.
const WHITE_LUMINANCE: f64 = 0.9;
/// Bytes of a hidden line's text read (copied or trimmed) that cost one comparison: a byte scan
/// is far cheaper than a box comparison, but a long padded line under many covers adds up.
const TEXT_BYTES_PER_COMPARISON: usize = 16;

/// Audit every page for faux redactions and unapplied redaction marks. Fails closed: any
/// content that cannot be decoded, or that needs more work or report than the audit's bounds, is
/// returned as an error, never as an empty finding list.
///
/// When the document's permissions withhold copying (ISO 32000-2 Table 22, bit 5), findings are
/// still reported but their `covered_text` is empty: the audit hands out no text that copying
/// would refuse.
pub fn audit_redactions(doc: &Document) -> Result<Vec<AuditFinding>, AuditError> {
    audit(doc, Limits::DEFAULT)
}

/// Work and output bounds for one audit.
#[derive(Clone, Copy)]
struct Limits {
    /// Cover-against-line comparisons per page, counting a line once per word box it has (at
    /// least once), since [`covers`] walks them, and a cover once per area it paints (a
    /// highlight's quads).
    comparisons: usize,
    /// Bytes of covered text the findings report.
    covered_text: usize,
}

impl Limits {
    /// Every cover is compared with every line of its page, and each finding repeats the text
    /// it covers, so both grow with the square of the content: a few megabytes of covers over
    /// one long line would otherwise take hours and gigabytes.
    const DEFAULT: Limits = Limits { comparisons: 50_000_000, covered_text: 64 << 20 };
}

/// The work and report the audit has spent against its [`Limits`].
struct Budget {
    limits: Limits,
    comparisons: usize,
    /// What comparing one area of a cover with every line of the current page costs.
    page_cost: usize,
    covered_text: usize,
}

/// What comparing one area of a cover with `line` costs.
fn line_cost(line: &TextLine) -> usize {
    line.ink.len().max(line.runs().count()).max(1)
}

impl Budget {
    /// Resets the comparison count for a page with these `lines`. A line costs its word boxes
    /// or its runs, whichever are more (at least one): a cover check walks the boxes, and the
    /// covered text walks the runs, which can draw no words at all (`( ) Tj`).
    fn start_page(&mut self, lines: &[TextLine]) {
        self.comparisons = 0;
        self.page_cost = lines.iter().fold(0, |n, line| n.saturating_add(line_cost(line)));
    }

    /// The text a cover of so many `areas` hides in the `lines` that `hides` ([`covered_words`],
    /// with `over` giving the area of a box under the cover), joined with single spaces, or
    /// `None` when they show no text. Without `copying` the text is empty and never
    /// assembled: one long line under many covers would otherwise be copied once per cover,
    /// outside both bounds. Comparing the cover with the lines costs `cost`, which is the page
    /// for each area that is compared with every line.
    fn hidden_text<'a>(
        &mut self,
        lines: impl Iterator<Item = (usize, &'a TextLine)>,
        copying: bool,
        cost: usize,
        over: impl Fn(&[f64; 4]) -> f64,
        hides: impl Fn(usize, &TextLine) -> bool,
    ) -> Result<Option<String>, AuditError> {
        self.spend(cost)?;
        if !copying {
            let mut hidden = false;
            for (_, line) in lines.filter(|(l, line)| hides(*l, line)) {
                // Trimming walks the line's text (padding and all): it costs its bytes.
                self.spend(line.text.len() / TEXT_BYTES_PER_COMPARISON)?;
                if !line.text.trim().is_empty() {
                    hidden = true;
                    break;
                }
            }
            return Ok(hidden.then(String::new));
        }
        let mut covered = String::new();
        for (_, line) in lines.filter(|(l, line)| hides(*l, line)) {
            // Copying and trimming the line walks its text once per cover: a long padded
            // line under many covers would otherwise be read far more than its runs suggest.
            self.spend(line.text.len() / TEXT_BYTES_PER_COMPARISON)?;
            if !covered.is_empty() {
                covered.push(' ');
            }
            covered_words(&over, line, &mut covered);
            // Looked at while the text is put together, not once it is whole: a cover over every
            // line of a page must not copy all of them before the report bound is asked.
            if self.covered_text.saturating_add(covered.len()) > self.limits.covered_text {
                return Err(AuditError::TooMuchOutput);
            }
        }
        Ok((!covered.trim().is_empty()).then_some(covered))
    }

    /// `n` units of work done against the comparison bound.
    fn spend(&mut self, n: usize) -> Result<(), AuditError> {
        self.comparisons = self.comparisons.saturating_add(n);
        if self.comparisons > self.limits.comparisons {
            return Err(AuditError::TooManyComparisons);
        }
        Ok(())
    }

    /// The text a finding reports for `covered`: none when copying is withheld. Charges what it
    /// reports, and the finding's own record, against the output bound: a finding with no text
    /// (copying withheld, or a shared annotation list on many pages) still takes memory.
    fn report_text(&mut self, covered: String, copying: bool) -> Result<String, AuditError> {
        let reported = if copying { covered } else { String::new() };
        self.covered_text = self.covered_text.saturating_add(reported.len()).saturating_add(std::mem::size_of::<AuditFinding>());
        if self.covered_text > self.limits.covered_text {
            return Err(AuditError::TooMuchOutput);
        }
        Ok(reported)
    }
}

fn audit(doc: &Document, limits: Limits) -> Result<Vec<AuditFinding>, AuditError> {
    let copying = doc.permissions().is_none_or(|p| p.copy());
    let mut budget = Budget { limits, comparisons: 0, page_cost: 0, covered_text: 0 };
    let mut out = Vec::new();
    for (n, page) in pdfcraft_model::pages(doc).iter().enumerate() {
        // The glyphs themselves: `/ActualText` is the file's own claim about them, and an empty
        // or substitute one must not hide text a cover sits on.
        let lines = pdfcraft_edit::glyph_text_lines(doc, page).map_err(|e| AuditError::Text(n, e.to_string()))?;
        budget.start_page(&lines);
        // 1. Opaque rectangles (filled, or painted by a thick stroke) over extractable text.
        // Annotations are drawn over the page's content: what their appearance streams paint
        // comes after every rectangle of the page.
        let (marks, appearances) = annots(doc, &page.dict, &mut cover::Work::page())?;
        let mut rects = cover::filled_rects(doc, &page.dict)?;
        rects.extend(cover::appearance_rects(doc, &appearances)?);
        let extents: Vec<[f64; 4]> = lines.iter().map(extent).collect();
        let tipped = stacked(&mut budget, &rects, &marks, &lines, &extents)?;
        let numbered = || lines.iter().enumerate();
        for (i, r) in rects.iter().enumerate() {
            let found = |budget: &mut Budget, near: &mut dyn Iterator<Item = (usize, &TextLine)>, cost| {
                let hides = |l: usize, line: &TextLine| hides(r, line) || tipped.binary_search(&(i, l)).is_ok();
                budget.hidden_text(near, copying, cost, |b| r.over(b), hides)
            };
            let covered = if r.paint.is_wash() {
                // A page can have tens of thousands of washes: each is looked at against the
                // lines, and compared with the words of those it lies on alone.
                budget.spend(lines.len())?;
                let near: Vec<(usize, &TextLine)> = numbered().zip(&extents).filter(|(_, e)| meets(&r.rect, e)).map(|(line, _)| line).collect();
                let cost = near.iter().fold(0usize, |n, (_, line)| n.saturating_add(line_cost(line)));
                found(&mut budget, &mut near.into_iter(), cost)?
            } else {
                let cost = budget.page_cost;
                found(&mut budget, &mut numbered(), cost)?
            };
            if let Some(covered) = covered {
                let covered_text = budget.report_text(covered, copying)?;
                out.push(AuditFinding { page: n, kind: rect_kind(&r.paint), rect: r.rect, covered_text });
            }
        }
        // 2. Redact annotations that were never applied, and highlights and filled squares
        // without an appearance stream that hide the text under them: dark enough against it,
        // or, for a square, white, like a white rectangle in the content.
        for (m, mark) in marks.iter().enumerate() {
            let kind = match &mark.kind {
                Mark::Redact => FindingKind::UnappliedMark,
                Mark::Square(paint) => rect_kind(paint),
                Mark::Highlight(_) => FindingKind::CoveredText,
            };
            let hides = |text: [f64; 3]| match &mark.kind {
                Mark::Redact => true,
                Mark::Highlight(paint) if paint.alpha >= 1.0 => paint.rgb.is_some_and(|rgb| contrast(text, rgb) < COVER_CONTRAST),
                Mark::Square(paint) if paint.alpha >= 1.0 => paint.is_white() || paint.rgb.is_some_and(|rgb| contrast(text, rgb) < COVER_CONTRAST),
                Mark::Highlight(paint) | Mark::Square(paint) => paint.hides(text),
            };
            let over = |b: &[f64; 4]| mark.areas.iter().map(|a| under(a, b)).fold(0.0, f64::max);
            let cost = budget.page_cost.saturating_mul(mark.areas.len());
            if let Some(covered) = budget.hidden_text(numbered(), copying, cost, over, |l, line| {
                tipped.binary_search(&(rects.len().saturating_add(m), l)).is_ok()
                    || (mark.areas.iter().any(|a| covers(|b| under(a, b), line)) && hides(line.color))
            })? {
                let covered_text = budget.report_text(covered, copying)?;
                out.push(AuditFinding { page: n, kind, rect: mark.rect, covered_text });
            }
        }
    }
    Ok(out)
}

/// What a painted rectangle does to the text under it: showing white or nearly so, it whites the
/// text out; otherwise it is a cover.
fn rect_kind(paint: &Paint) -> FindingKind {
    if paint.is_white() { FindingKind::HiddenUnderWhite } else { FindingKind::CoveredText }
}

/// The box around everything `line` draws: a cover that does not meet it hides nothing of it.
fn extent(line: &TextLine) -> [f64; 4] {
    line.ink.iter().fold(line.rect, |e, w| [e[0].min(w[0]), e[1].min(w[1]), e[2].max(w[2]), e[3].max(w[3])])
}

/// Whether two boxes have a point in common.
fn meets(a: &[f64; 4], b: &[f64; 4]) -> bool {
    a[0] <= b[2] && b[0] <= a[2] && a[1] <= b[3] && b[1] <= a[3]
}

/// Points a word is looked at, across and up, where paints cover parts of it.
const POINTS: [usize; 2] = [8, 4];

/// The covers that hide text together with those under them, as `(cover, line)`, sorted: two
/// layers of half-opaque white leave nothing of black text that either alone leaves readable.
/// The cover that tips it is the one named: an index into `rects`, or past them into `marks`.
///
/// Each word is looked at by itself, at points of it, so that covers lying beside each other
/// on one line do not count as lying over each other. A word is hidden when half of its points
/// are (40% for a line that is one box, as in [`covers`]): the paints that lie on a point are
/// laid over the text and its paper in their order ([`paint::Shown`]), and the point is hidden
/// when the two can no longer be told apart, as for one paint.
///
/// Nothing is worked out for a page whose covers are all solid: one of those hides by itself
/// or not at all. Every cover looked at against a line, against a word and against a point is
/// charged.
fn stacked(
    budget: &mut Budget,
    rects: &[cover::FilledRect],
    marks: &[Annot],
    lines: &[TextLine],
    extents: &[[f64; 4]],
) -> Result<Vec<(usize, usize)>, AuditError> {
    // The squares without an appearance stream are painted among the other annotations.
    let squares = marks.iter().enumerate().filter_map(|(m, mark)| {
        let Mark::Square(paint) = mark.kind else { return None };
        Some((rects.len().saturating_add(m), cover::FilledRect { rect: mark.rect, quad: None, paint, pos: mark.pos }))
    });
    let squares: Vec<(usize, cover::FilledRect)> = squares.collect();
    let mut layers: Vec<(usize, &cover::FilledRect)> = rects.iter().enumerate().chain(squares.iter().map(|(i, r)| (*i, r))).collect();
    if layers.len() < 2 || layers.iter().all(|(_, r)| r.paint.is_solid()) {
        return Ok(Vec::new());
    }
    // In paint order; those of one operator as they were painted.
    layers.sort_by_key(|(_, r)| r.pos);
    let more_than_one = |on: &[(usize, &cover::FilledRect)]| on.len() > 1 && on.iter().any(|(_, r)| !r.paint.is_solid());
    let mut out = Vec::new();
    for (l, (line, extent)) in lines.iter().zip(extents).enumerate() {
        budget.spend(layers.len())?;
        let first = line.first_paint_pos();
        let near: Vec<(usize, &cover::FilledRect)> = layers.iter().copied().filter(|(_, r)| meets(&r.rect, extent) && r.pos > first).collect();
        if !more_than_one(&near) {
            continue;
        }
        let words = if line.ink.is_empty() { std::slice::from_ref(&line.rect) } else { &line.ink };
        let fraction = if words.len() == 1 { COVER_FRACTION } else { WORD_FRACTION };
        for word in words.iter().filter(|w| area(w) > 0.0) {
            budget.spend(near.len())?;
            let on: Vec<(usize, &cover::FilledRect)> = near.iter().copied().filter(|(_, r)| r.over(word) > 0.0).collect();
            if !more_than_one(&on) {
                continue;
            }
            let [x0, y0, x1, y1] = *word;
            let corners = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
            // Covers over all of the word leave the same at every point of it.
            let [across, up] = if on.iter().all(|(_, r)| corners.iter().all(|c| r.contains(*c))) { [1, 1] } else { POINTS };
            let at = |i: usize, n: usize, from: f64, to: f64| from + (to - from) * (i as f64 + 0.5) / n as f64;
            let points = (0..across).flat_map(|i| (0..up).map(move |j| [at(i, across, x0, x1), at(j, up, y0, y1)]));
            let points: Vec<[f64; 2]> = points.collect();
            budget.spend(on.len().saturating_mul(points.len()))?;
            for paper in paint::papers(line.color) {
                let mut shown = vec![paint::Shown { ink: line.color, paper }; points.len()];
                let tips = on.iter().find(|(_, r)| {
                    for (_, shown) in points.iter().zip(&mut shown).filter(|(point, _)| r.contains(**point)) {
                        *shown = shown.under(&r.paint, line.color);
                    }
                    let hidden = shown.iter().filter(|s| s.unreadable(line.color)).count();
                    hidden as f64 >= fraction * points.len() as f64
                });
                out.extend(tips.map(|(i, _)| (*i, l)));
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// Does `rect` hide `line`: painted strictly after the start of the line, substantially over it,
/// and with a paint that leaves the text unreadable ([`paint::Paint::hides`]): white, or dark
/// enough against the line's color. Light covers in between (table shading, highlights) are not
/// flagged. A line can join runs painted before and after the cover; the later ones are drawn on
/// it in the same low-contrast color, so they are unreadable too.
fn hides(rect: &cover::FilledRect, line: &TextLine) -> bool {
    rect.pos > line.first_paint_pos() && covers(|b| rect.over(b), line) && rect.paint.hides(line.color)
}

/// Does a cover hide a substantial part of what `line` draws, `hidden` giving the area of a box
/// that lies under it? Three ways, any is enough:
///
/// - Half of one word lies under the cover. A box over one number in a long line hides a few
///   percent of the line, and the number all the same (#2662).
///
/// - 40% of the area of the line's words (its `ink`) lies under the cover. Measured on the words,
///   not the box: an applied redaction leaves a gap that draws nothing (a `TJ` adjustment where
///   the text was), and the box still spans it, so a redaction box at the end of a line used to
///   cover most of the box and flag the words left beside it.
/// - 40% of the line's box lies under the cover (the measure used before `ink`) and intersects the ink
///   of a word still drawn. This keeps a cover over a short value after a long label
///   flagged, while a cover over the gap alone, with no word under it, stops counting.
///
/// A line without word boxes is measured on its box alone.
fn covers(hidden: impl Fn(&[f64; 4]) -> f64, line: &TextLine) -> bool {
    let fraction = |boxes: &[[f64; 4]]| {
        let total: f64 = boxes.iter().map(area).sum();
        if total > 0.0 { boxes.iter().map(&hidden).sum::<f64>() / total } else { 0.0 }
    };
    if line.ink.iter().any(|w| area(w) > 0.0 && hidden(w) / area(w) >= WORD_FRACTION) {
        return true;
    }
    let inked = fraction(&line.ink) >= COVER_FRACTION;
    let boxed = fraction(std::slice::from_ref(&line.rect)) >= COVER_FRACTION;
    let word_intersects = || line.ink.iter().any(|w| hidden(w) > 0.0);
    inked || (boxed && (line.ink.is_empty() || word_intersects()))
}

/// Appends the text of `line` that a cover lies on to `out` (`over` gives the area of a box
/// under it): the runs whose words it
/// overlaps (#4164; a highlight's quads are several areas, #2385), so the words of the line painted beside the cover, which stay visible, are not
/// reported as hidden. Neighbouring runs are joined as the line joins them, so a word split
/// across runs stays one word; runs with others left out between them are spaced. The whole
/// line when its runs can't say: a single run, a line whose text was reordered for reading, or
/// a cover that overlaps the line's box but none of its words.
fn covered_words(over: impl Fn(&[f64; 4]) -> f64, line: &TextLine, out: &mut String) {
    let overlaps = |w: &[f64; 4]| over(w) > 0.0;
    let mut words = String::new();
    let mut last = None;
    for (i, (text, ink, spaced)) in line.runs().enumerate() {
        if text.trim().is_empty() || !ink.iter().any(overlaps) {
            continue;
        }
        let apart = last.is_some_and(|l: usize| l.saturating_add(1) != i || spaced);
        if apart && !words.ends_with(char::is_whitespace) && !text.starts_with(char::is_whitespace) {
            words.push(' ');
        }
        words.push_str(text);
        last = Some(i);
    }
    if line.runs().nth(1).is_none() || last.is_none() {
        out.push_str(line.text.trim());
    } else {
        out.push_str(words.trim());
    }
}

/// The area of the box `b` that lies under the rectangle `cover`.
fn under(cover: &[f64; 4], b: &[f64; 4]) -> f64 {
    area(&[cover[0].max(b[0]), cover[1].max(b[1]), cover[2].min(b[2]), cover[3].min(b[3])])
}

/// The area of a rectangle, 0 when it is empty or inverted.
fn area(r: &[f64; 4]) -> f64 {
    (r[2] - r[0]).max(0.0) * (r[3] - r[1]).max(0.0)
}

/// WCAG 2.x relative luminance of an sRGB triple.
fn luminance(rgb: [f64; 3]) -> f64 {
    let lin = rgb.map(|c| {
        let c = c.clamp(0.0, 1.0);
        if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    });
    0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2]
}

/// WCAG contrast ratio between two sRGB colors: 1.0 (identical) to 21.0 (black on white).
fn contrast(a: [f64; 3], b: [f64; 3]) -> f64 {
    let (l1, l2) = (luminance(a), luminance(b));
    let (hi, lo) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

/// An annotation the audit looks at.
enum Mark {
    Redact,
    /// A highlight, with its color and opacity.
    Highlight(Paint),
    /// A filled square, with its interior color (`/IC`) and opacity.
    Square(Paint),
}

struct Annot {
    /// `/Rect`, normalized, in unrotated user space.
    rect: [f64; 4],
    /// What the annotation paints: a highlight's `/QuadPoints`, each as its bounding box, or else
    /// the `/Rect`.
    areas: Vec<[f64; 4]>,
    kind: Mark,
    /// When it is painted.
    pos: (usize, usize),
}

/// The normal appearance stream of an annotation, if it has one: `/AP /N`, or the entry of it
/// that `/AS` names when it holds one stream for each state (ISO 32000-2 §12.5.5).
fn normal_appearance(doc: &Document, annot: &Dict) -> Option<pdfcraft_cos::Object> {
    use pdfcraft_cos::Object;
    let appearances = annot.get(b"AP").map(|o| doc.resolve(o))?;
    let normal = appearances.as_dict()?.get(b"N")?;
    let is_stream = |o: &Object| matches!(&*doc.resolve(o), Object::Stream(_));
    if is_stream(normal) {
        return Some(normal.clone());
    }
    let states = doc.resolve(normal);
    let state = annot.get(b"AS").map(|o| doc.resolve(o))?;
    states.as_dict()?.get(state.as_name()?).filter(|o| is_stream(o)).cloned()
}

/// An annotation's normal appearance stream, with the annotation's rectangle and its place
/// among the page's annotations.
type Appearance = (pdfcraft_cos::Object, [f64; 4], usize);

/// What a page's annotations (unrotated user space) put over its text, in two lists.
///
/// The marks: the `/Redact` annotations, and the `/Highlight` and filled `/Square` ones that
/// have no appearance stream and are shown with a color (a viewer draws those from
/// `/C`, `/IC` and `/QuadPoints`).
///
/// The appearances: the normal appearance stream of every other annotation that is shown and
/// has one, of whatever type, with the annotation's rectangle. The stream is what is drawn
/// (ISO 32000-2 §12.5.5), so it is audited like the page's content
/// ([`cover::appearance_rects`]): a stamp or a text box that paints a black rectangle is a
/// cover, and a square whose stream paints nothing is none, whatever its `/IC`.
///
/// A missing `/Annots` means neither; a malformed one fails the audit rather than silently
/// passing.
///
/// Everything kept or read here whose size the file decides is charged to `work` before it is:
/// each annotation listed, each array read for a rectangle or a color, and every number of a
/// highlight's `/QuadPoints`. One long array that many annotations share is charged each time it
/// is read, so the audit fails at the bound and never holds a copy of it for each of them.
fn annots(doc: &Document, page: &Dict, work: &mut cover::Work) -> Result<(Vec<Annot>, Vec<Appearance>), AuditError> {
    let Some(a) = page.get(b"Annots") else { return Ok((Vec::new(), Vec::new())) };
    let resolved = doc.resolve(a);
    // A missing /Annots means no marks; a malformed one fails the audit.
    let Some(items) = resolved.as_array() else { return Err(AuditError::BadAnnots) };
    let (mut out, mut appearances) = (Vec::new(), Vec::new());
    for (i, a) in items.iter().enumerate() {
        work.spend(1)?;
        // Borrowed from the resolved object: one large dictionary listed many times is not
        // copied once per listing.
        let resolved = doc.resolve(a);
        let Some(dict) = resolved.as_dict() else { continue };
        let mut nums = |key: &[u8]| numbers(doc, dict, key, work);
        // Hidden or NoView: not drawn, so a cover hides nothing. A `/Redact` mark is audited
        // whatever its flags: hiding the mark does not apply the redaction.
        let flags = dict.get(b"F").and_then(|f| doc.resolve(f).as_int()).unwrap_or(0);
        let drawn = flags & (2 | 32) == 0;
        // What the annotation paints with: a highlight's `/C`, a square's interior `/IC`, at
        // its opacity (`/CA`). `None`: no color, or nothing at all (drawn transparent).
        let painted = |components: Vec<f64>, blend: Blend| -> Option<Paint> {
            let alpha = dict.get(b"CA").and_then(|a| doc.resolve(a).as_f64()).unwrap_or(1.0);
            let rgb = match components.as_slice() {
                [g] => [*g, *g, *g],
                [r, g, b] => [*r, *g, *b],
                [c, m, y, k] => [(1.0 - c) * (1.0 - k), (1.0 - m) * (1.0 - k), (1.0 - y) * (1.0 - k)],
                _ => return None,
            };
            if !alpha.is_finite() || rgb.iter().any(|v| !v.is_finite()) {
                return None;
            }
            let paint = Paint { rgb: Some(rgb.map(|v| v.clamp(0.0, 1.0))), alpha: alpha.clamp(0.0, 1.0), blend };
            (!paint.paints_nothing()).then_some(paint)
        };
        let subtype = subtype(doc, dict)?;
        let v = nums(b"Rect")?;
        let rect = (v.len() == 4 && v.iter().all(|x| x.is_finite())).then(|| [v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])]);
        // A pop-up is a window of the viewer, not something on the page.
        if !matches!(subtype.as_deref(), Some(b"Redact" | b"Popup"))
            && let Some(appearance) = normal_appearance(doc, dict)
        {
            if let (true, Some(rect)) = (drawn, rect) {
                appearances.push((appearance, rect, i));
            }
            continue;
        }
        let kind = match subtype.as_deref() {
            Some(b"Redact") => Mark::Redact,
            Some(b"Highlight") => match painted(nums(b"C")?, Blend::Multiply) {
                Some(paint) if drawn => Mark::Highlight(paint),
                _ => continue,
            },
            Some(b"Square") => match painted(nums(b"IC")?, Blend::Normal) {
                Some(paint) if drawn => Mark::Square(paint),
                _ => continue,
            },
            _ => continue,
        };
        if let Some(rect) = rect {
            // Only a highlight paints quads.
            let quads = if matches!(kind, Mark::Highlight(_)) { dict.get(b"QuadPoints").map(|q| doc.resolve(q)) } else { None };
            let areas = match quads.as_ref().and_then(|q| q.as_array()) {
                Some(quads) => quad_areas(doc, quads, work)?,
                None => None,
            };
            let areas = areas.unwrap_or_else(|| vec![rect]);
            out.push(Annot { rect, areas, kind, pos: cover::annotation_pos(i) });
        }
    }
    Ok((out, appearances))
}

/// The numbers of the array under `key` in an annotation's dictionary, what is no number left
/// out; none when it has no such array. The array's length is charged to `work` before any of
/// it is read: a `/Rect` of a million numbers, shared by every annotation of a page, would
/// otherwise be gone through and copied once for each of them at no cost.
fn numbers(doc: &Document, dict: &Dict, key: &[u8], work: &mut cover::Work) -> Result<Vec<f64>, AuditError> {
    let Some(value) = dict.get(key).map(|r| doc.resolve(r)) else { return Ok(Vec::new()) };
    let Some(array) = value.as_array() else { return Ok(Vec::new()) };
    work.spend(array.len())?;
    Ok(array.iter().filter_map(|o| doc.resolve(o).as_f64()).collect())
}

/// The areas a highlight's `/QuadPoints` paint, each quadrilateral as the box around it; `None`
/// (the `/Rect` is used) when the array is empty, is not a whole number of quadrilaterals, or
/// holds something that is no finite number.
///
/// Every number is charged to `work` before the first is read, and the boxes are made one at a
/// time with no copy of the numbers in between: highlights that share one long array, on a page
/// with or without text, stop the audit at the bound, and never hold more boxes between them
/// than the bound has numbers for.
fn quad_areas(doc: &Document, quads: &[pdfcraft_cos::Object], work: &mut cover::Work) -> Result<Option<Vec<[f64; 4]>>, AuditError> {
    if quads.is_empty() || !quads.len().is_multiple_of(8) {
        return Ok(None);
    }
    work.spend(quads.len())?;
    let mut areas = Vec::new();
    for quad in quads.as_chunks::<8>().0 {
        let mut c = [0.0; 8];
        for (slot, o) in c.iter_mut().zip(quad) {
            match doc.resolve(o).as_f64().filter(|v| v.is_finite()) {
                Some(v) => *slot = v,
                None => return Ok(None),
            }
        }
        areas.push([
            c[0].min(c[2]).min(c[4]).min(c[6]),
            c[1].min(c[3]).min(c[5]).min(c[7]),
            c[0].max(c[2]).max(c[4]).max(c[6]),
            c[1].max(c[3]).max(c[5]).max(c[7]),
        ]);
    }
    Ok(Some(areas))
}

/// The longest `/Subtype` name the audit tells apart from any other (`Highlight`); a longer one
/// is no subtype it knows.
const MAX_SUBTYPE: usize = 16;

/// The `/Subtype` name of `dict`, following an indirect reference. A reference that cannot be
/// loaded fails the audit: the subtype decides whether the object is checked at all. A name
/// longer than any the audit looks for is none: it is not copied, so a long name that every
/// annotation of a page shares costs nothing each time.
fn subtype(doc: &Document, dict: &Dict) -> Result<Option<Vec<u8>>, AuditError> {
    let known = |name: &[u8]| (name.len() <= MAX_SUBTYPE).then(|| name.to_vec());
    let name = match dict.get(b"Subtype") {
        Some(pdfcraft_cos::Object::Ref(r)) => doc.try_get(r.num)?.as_name().and_then(known),
        other => other.and_then(pdfcraft_cos::Object::as_name).and_then(known),
    };
    Ok(name)
}
