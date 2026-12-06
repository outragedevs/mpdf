use pdfcraft_fonts::shaped_text::{Piece, ShapedFonts, clusters, first_undrawable_in_line, is_thai, thai_message, thai_pieces};

use super::{Dict, Document, EditError, Object, Rgb, added};

/// The Thai of a header, footer or text watermark, drawn from the Thai face as Add text draws it:
/// Type 3 fonts added to the document once and to each page the mark goes on, beside the page
/// font that draws the rest.
#[derive(Default)]
pub(crate) struct MarkText {
    shaped: ShapedFonts,
    /// The fonts, by the resource names the marked pages give them.
    fonts: Dict,
}

impl MarkText {
    /// The fonts for the Thai in `lines` (every line the mark draws, on any page), named so that
    /// none of `pages` (of `all`) has the name already. Thai this build can't draw (it has no Thai
    /// face, or the face lacks a character) is refused, saying what to do.
    pub(crate) fn new<'a>(
        doc: &mut Document,
        all: &[pdfcraft_model::Page],
        pages: &[usize],
        lines: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, EditError> {
        let thai = |line: &str| thai_pieces(line).map_err(|e| EditError::Invalid(thai_message(e, line)));
        let pieces = lines.into_iter().filter(|l| l.chars().any(is_thai)).map(thai).collect::<Result<Vec<_>, _>>()?;
        if pieces.is_empty() {
            return Ok(Self::default());
        }
        let mut taken = Dict::new();
        for page in pages.iter().filter_map(|&i| all.get(i)) {
            for (name, font) in crate::place::page_fonts(doc, page).iter() {
                taken.set(name.clone(), font.clone());
            }
        }
        let mut fonts = Dict::new();
        let shaped =
            ShapedFonts::new(clusters(pieces.iter().map(Vec::as_slice)), pdfcraft_fonts::shaped_glyph, &taken, &mut fonts, "PCTh", &mut |o| {
                Object::Ref(doc.add(o))
            })
            .map_err(|(e, c)| EditError::Invalid(thai_message(e, &c.text)))?;
        Ok(Self { shaped, fonts })
    }

    /// Show `line` inside `BT … ET` from `x` on baseline `y` at `size`: its Thai from the fonts,
    /// the rest in the page font `latin` (selected when `current` is `None`), `width` wide.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn show(
        &self,
        out: &mut Vec<u8>,
        line: &str,
        x: f64,
        y: f64,
        size: f64,
        latin: &str,
        width: impl Fn(&str) -> f64,
        current: &mut Option<usize>,
    ) {
        let plain = || vec![Piece::Latin(line.into())];
        // `new` shaped every line drawn, so this shapes.
        let pieces = if self.fonts.is_empty() || !line.chars().any(is_thai) { plain() } else { thai_pieces(line).unwrap_or_else(|_| plain()) };
        self.shaped.show_line(out, &pieces, x, y, size, latin, pdfcraft_fonts::win_ansi, width, current);
    }

    /// Add the fonts to `page`'s own resources.
    pub(crate) fn add_to(&self, doc: &mut Document, page: &pdfcraft_model::Page) -> Result<(), EditError> {
        if self.fonts.is_empty() {
            return Ok(());
        }
        crate::place::add_page_fonts(doc, page, &self.fonts)
    }
}

/// The kinds of page marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkKind {
    HeaderFooter,
    Watermark,
    Background,
}

impl MarkKind {
    pub(crate) fn tag(self) -> &'static str {
        match self {
            MarkKind::HeaderFooter => "HeaderFooter",
            MarkKind::Watermark => "Watermark",
            MarkKind::Background => "Background",
        }
    }
}

/// Header and footer settings (Acrobat's Add Header and Footer dialog).
#[derive(Clone, Debug, PartialEq)]
pub struct HeaderFooter {
    /// Left, centre and right header text, then left, centre and right footer text. Tokens:
    /// `<<1>>` page number, `<<n>>` page count, `<<1 of n>>`, `<<1/n>>`, `<<Page 1>>`,
    /// `<<Page 1 of n>>`, dates `<<m/d/yyyy>>`, `<<mm/dd/yyyy>>`, `<<d/m/yyyy>>`, `<<yyyy-mm-dd>>`,
    /// `<<yyyy/mm/dd>>`, `<<yyyy/m/d>>`, `<<m/d/yy>>`, `<<mmmm d, yyyy>>`, the dotted day-first
    /// dates of German-speaking and much of Central and Eastern Europe `<<dd.mm.yyyy>>`,
    /// `<<d.m.yyyy>>`, `<<dd.mm.yy>>` and `<<d.m.yy>>`.
    pub text: [String; 6],
    /// The standard face the text is drawn in (#3754): Helvetica (the default), Times or Courier.
    pub font: added::Family,
    pub font_size: f64,
    pub color: Rgb,
    pub underline: bool,
    /// Margins in points: top, bottom, left, right (the text's distance from the page edges).
    pub margins: [f64; 4],
    /// The number `<<1>>` shows on the first page of the range.
    pub start_number: u32,
    /// Shrink the page content so the header and footer don't cover it (Acrobat's Appearance
    /// Options): the original content is scaled down evenly into the band the header and footer
    /// leave free, centred across the page. Remove and Update take the scaling away again.
    pub shrink: bool,
}

impl Default for HeaderFooter {
    /// Acrobat's defaults: 8 pt black, margins 0.5 in top and bottom, 1 in left and right.
    fn default() -> Self {
        Self {
            text: Default::default(),
            font: added::Family::Helvetica,
            font_size: 8.0,
            color: [0.0; 3],
            underline: false,
            margins: [36.0, 36.0, 72.0, 72.0],
            start_number: 1,
            shrink: false,
        }
    }
}

impl HeaderFooter {
    /// The first character [`add_header_footer`] would refuse, because neither the standard
    /// fonts nor (for Thai) the Thai face can draw it (#125). Tokens only add ASCII, so checking
    /// the templates, split as
    /// `expand`'s output is, covers every page (and a `\r` that would be drawn is refused too).
    /// The dialog asks this too, so its preview never offers text that applying refuses (#2013).
    pub fn first_undrawable(&self) -> Option<char> {
        self.text.iter().flat_map(|t| t.lines()).find_map(first_undrawable_in_line)
    }

    /// The first box holding a Bates number token, which [`add_header_footer`] refuses with
    /// [`BATES_REMOVED`] (mPDF removed Bates numbering). The dialog asks this too, so it refuses
    /// the box before OK rather than after.
    pub fn bates_box(&self) -> Option<usize> {
        self.text.iter().position(|t| has_bates_token(t))
    }

    /// The room the header and the footer take at the top and the bottom of a page, in points:
    /// the margin, the lines of the tallest box, and a clearance of half the font size. A side
    /// without text takes none. This is the room [`HeaderFooter::shrink`] keeps free.
    pub fn bands(&self) -> (f64, f64) {
        let size = self.font_size;
        let line_h = size * 1.2;
        let lines = |boxes: &[String]| boxes.iter().filter(|t| !t.trim().is_empty()).map(|t| t.lines().count().max(1)).max();
        let (header, footer) = self.text.split_at(3);
        // Header lines hang below the top margin (a full line each); the footer's last line sits
        // on the bottom margin, so only its capitals (0.8 of the size) rise above it.
        let top = lines(header).map_or(0.0, |n| self.margins[0] + size + (n - 1) as f64 * line_h + size / 2.0);
        let bottom = lines(footer).map_or(0.0, |n| self.margins[1] + size * 0.8 + (n - 1) as f64 * line_h + size / 2.0);
        (top, bottom)
    }
}

/// The `cm` that shrinks a page's original content (user space) into the band `hf` leaves free,
/// for a page shown `size` (display space) with view matrix `view` (display to user space): an
/// even scale, centred across, the content's bottom on the footer's band.
pub(crate) fn shrink_matrix(hf: &HeaderFooter, size: (f64, f64), view: [f64; 6]) -> Result<[f64; 6], EditError> {
    let (w, h) = size;
    let (top, bottom) = hf.bands();
    let free = h - top - bottom;
    if !(free.is_finite() && free >= 1.0 && w.is_finite() && w > 0.0) {
        return Err(EditError::Invalid("the header and footer margins leave no room for the page content to shrink into".into()));
    }
    let k = free / h;
    let v = kurbo::Affine::new(view);
    let det = v.determinant();
    if !(det.is_finite() && det.abs() > 1e-12) {
        return Err(EditError::Invalid("the page can't be shrunk: its view matrix is degenerate".into()));
    }
    let shrink = kurbo::Affine::new([k, 0.0, 0.0, k, (w - w * k) / 2.0, bottom]);
    // User space to display space, shrink there, and back.
    Ok((v * shrink * v.inverse()).as_coeffs())
}

/// A picture for a background or watermark (Acrobat: Source ▸ File): an XObject already in
/// the document, an image (drawn into a unit square) or a form (a page of a PDF).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkSource {
    pub xobject: pdfcraft_cos::ObjRef,
    /// Its natural size in points.
    pub size: (f64, f64),
    /// An image XObject (unit square); otherwise a form whose `/Matrix` maps it to `size`.
    pub image: bool,
}

/// A watermark: text, or a picture from a file (`source`; the text is then ignored).
#[derive(Clone, Debug, PartialEq)]
pub struct Watermark {
    pub text: String,
    pub source: Option<MarkSource>,
    /// Pictures: size relative to the page (1.0 fits the page).
    pub scale: f64,
    /// 0 = fit: about half the page diagonal.
    pub font_size: f64,
    pub color: Rgb,
    /// 0–1.
    pub opacity: f64,
    /// Degrees counter-clockwise (Acrobat's 45° runs from bottom-left to top-right).
    pub rotation: f64,
    /// Draw behind the page content instead of on top.
    pub behind: bool,
    /// Offset of the centre from the page centre, in points (right, up).
    pub offset: [f64; 2],
}

impl Watermark {
    /// The first character of a text watermark [`add_watermark`] would refuse, because neither
    /// the standard fonts nor (for Thai) the Thai face can draw it (#125). A picture watermark
    /// draws no text.
    pub fn first_undrawable(&self) -> Option<char> {
        match self.source {
            Some(_) => None,
            None => self.text.trim().lines().find_map(first_undrawable_in_line),
        }
    }
}

impl Default for Watermark {
    fn default() -> Self {
        Self {
            text: String::new(),
            source: None,
            scale: 0.5,
            font_size: 0.0,
            color: [0.6, 0.6, 0.6],
            opacity: 0.5,
            rotation: 45.0,
            behind: false,
            offset: [0.0; 2],
        }
    }
}

/// A background behind the page content: a solid colour, or a picture from a file.
#[derive(Clone, Debug, PartialEq)]
pub struct Background {
    pub color: Rgb,
    pub opacity: f64,
    pub source: Option<MarkSource>,
    /// Pictures: size relative to the page (1.0 fits the page).
    pub scale: f64,
    /// Replace a white backdrop the page paints itself, which would hide the background
    /// ([`backdrop`](crate::backdrop)). Removing the background turns it back on where that is
    /// still safe ([`backdrops_left_off`](crate::backdrops_left_off) are the pages where it isn't).
    pub replace_backdrop: bool,
    /// Pictures: stretch to the page box (times `scale`) instead of keeping their proportions,
    /// so a cover sheet fills a page of another shape.
    pub stretch: bool,
}

impl Default for Background {
    /// A light yellow that still reads as a colour on screen (a near-white default looked as if
    /// nothing had happened).
    fn default() -> Self {
        Self { color: [1.0, 0.95, 0.7], opacity: 1.0, source: None, scale: 1.0, replace_backdrop: true, stretch: false }
    }
}

/// Drawing a picture mark: fitted to the page at `scale`, centred (plus `offset`), turned by
/// `rotation` degrees. Returns the content and the resource name it uses.
pub(crate) fn picture(src: &MarkSource, page: (f64, f64), scale: f64, rotation: f64, offset: [f64; 2]) -> String {
    picture_in(src, page, scale, rotation, offset, false)
}

/// [`picture`], or with `stretch` drawn over the whole page box (times `scale`), its width and
/// height scaled apart.
pub(crate) fn picture_in(src: &MarkSource, page: (f64, f64), scale: f64, rotation: f64, offset: [f64; 2], stretch: bool) -> String {
    let (w, h) = page;
    let (sw, sh) = (src.size.0.max(0.01), src.size.1.max(0.01));
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let (kx, ky) = if stretch {
        (w / sw * scale, h / sh * scale)
    } else {
        let k = (w / sw).min(h / sh) * scale;
        (k, k)
    };
    let (dw, dh) = (sw * kx, sh * ky);
    let (s, c) = rotation.to_radians().sin_cos();
    let (cx, cy) = (w / 2.0 + offset[0], h / 2.0 + offset[1]);
    // Centre, rotate, then place the picture's box (unit square for images).
    let place = if src.image {
        format!("{} 0 0 {} {} {} cm", n(dw), n(dh), n(-dw / 2.0), n(-dh / 2.0))
    } else {
        format!("{} 0 0 {} {} {} cm", n(kx), n(ky), n(-dw / 2.0), n(-dh / 2.0))
    };
    format!("{} {} {} {} {} {} cm\n{place}\n/PCPic{} Do\n", n(c), n(s), n(-s), n(c), n(cx), n(cy), src.xobject.num)
}

/// Register a mark picture in the page's own resources (`/PCPic<num>`).
pub(crate) fn add_picture_resource(doc: &mut Document, page: &pdfcraft_model::Page, src: &MarkSource) -> Result<(), EditError> {
    let p = doc.get(page.obj).as_dict().cloned().unwrap_or_default();
    let mut res = p.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    let mut xo = res.get(b"XObject").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned()).unwrap_or_default();
    xo.set(format!("PCPic{}", src.xobject.num).into_bytes(), Object::Ref(src.xobject));
    res.set(b"XObject".to_vec(), Object::Dict(xo));
    doc.update_dict(page.obj, |d| d.set(b"Resources".to_vec(), Object::Dict(res)))?;
    Ok(())
}

/// Values tokens need that come from outside the document.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Context {
    /// Today's date: (year, month 1–12, day 1–31).
    pub date: (i64, u32, u32),
}

// Model-derived transforms can contain tiny scale factors; retain their PDF decimal precision.
pub(crate) fn matrix_number(value: f64) -> String {
    let mut bytes = Vec::new();
    pdfcraft_cos::serialize(&Object::Real(value), &mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}

pub(crate) fn n(v: f64) -> String {
    let s = format!("{:.3}", if v.abs() < 5e-4 { 0.0 } else { v });
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

pub(crate) fn rgb(c: Rgb) -> String {
    let c = c.map(|x| x.clamp(0.0, 1.0));
    format!("{} {} {} rg", n(c[0]), n(c[1]), n(c[2]))
}

const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// Expand `<<…>>` tokens for page `index` (0-based within the range) of `count`.
pub fn expand(template: &str, page_number: u32, count: usize, cx: &Context) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find("<<") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find(">>") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let Some(value) = token_value(&after[..end], page_number, count, cx) else {
            // Not a token: emit one `<` and retry, so a later token is still found.
            out.push('<');
            rest = &rest[start + 1..];
            continue;
        };
        out.push_str(&value);
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

/// What `token` (the text between `<<` and `>>`) stands for on page `p` of `count`, or `None`
/// when it is no token.
fn token_value(token: &str, p: u32, count: usize, cx: &Context) -> Option<String> {
    let (y, m, d) = cx.date;
    Some(match token {
        "1" => p.to_string(),
        "n" => count.to_string(),
        "1 of n" => format!("{p} of {count}"),
        "1/n" => format!("{p}/{count}"),
        "Page 1" => format!("Page {p}"),
        "Page 1 of n" => format!("Page {p} of {count}"),
        "m/d" => format!("{m}/{d}"),
        "m/d/yy" => format!("{m}/{d}/{:02}", y.rem_euclid(100)),
        "m/d/yyyy" => format!("{m}/{d}/{y}"),
        "mm/dd/yy" => format!("{m:02}/{d:02}/{:02}", y.rem_euclid(100)),
        "mm/dd/yyyy" => format!("{m:02}/{d:02}/{y}"),
        "d/m/yy" => format!("{d}/{m}/{:02}", y.rem_euclid(100)),
        "d/m/yyyy" => format!("{d}/{m}/{y}"),
        "dd/mm/yyyy" => format!("{d:02}/{m:02}/{y}"),
        "d.m.yy" => format!("{d}.{m}.{:02}", y.rem_euclid(100)),
        "d.m.yyyy" => format!("{d}.{m}.{y}"),
        "dd.mm.yy" => format!("{d:02}.{m:02}.{:02}", y.rem_euclid(100)),
        "dd.mm.yyyy" => format!("{d:02}.{m:02}.{y}"),
        "yyyy-mm-dd" => format!("{y}-{m:02}-{d:02}"),
        "yyyy/mm/dd" => format!("{y}/{m:02}/{d:02}"),
        "yyyy/m/d" => format!("{y}/{m}/{d}"),
        "mmmm d, yyyy" => format!("{} {d}, {y}", MONTHS[(m.clamp(1, 12) - 1) as usize]),
        _ => return None,
    })
}

/// Why a header or footer with a Bates number token is refused.
pub const BATES_REMOVED: &str = "Bates numbering was removed from mPDF; use page numbers such as <<1>> or <<Page 1 of n>> instead";

/// Whether `template` holds a Bates number token, `<<Bates Number…>>`, which mPDF removed
/// (why/removed-features.md): one the parser before the removal read as a Bates number, found
/// by its scan (a `<<` closed by the next `>>`; a `<<` that opens no token is passed over by one
/// character). A template with one is refused by name rather than drawn as the token's own
/// characters; `<<Bates Number` left unclosed was text then, and stays text.
pub fn has_bates_token(template: &str) -> bool {
    bates_scan(template).0
}

/// [`has_bates_token`] in one pass, and how many bytes its searches looked at (at most a few
/// times the template's length). The scan is the parser's: a `<<` and the next `>>` after it make
/// a candidate; a token is passed over whole, anything else by one character. The next `>>` is
/// found once and kept while the candidates' starts move up to it, so a run of `<<` before one
/// `>>` doesn't search for that `>>` again for each of them.
fn bates_scan(template: &str) -> (bool, usize) {
    let bytes = template.as_bytes();
    let cx = Context::default();
    let mut work = 0usize;
    // The first `pat` at or after `from`, counting the bytes looked at.
    let mut find = |from: usize, pat: &[u8; 2]| -> Option<usize> {
        let hay = bytes.get(from..)?;
        let found = hay.windows(2).position(|w| w == pat);
        work = work.saturating_add(found.map_or(hay.len(), |i| i + 2));
        found.map(|i| from + i)
    };
    let (mut pos, mut close) = (0usize, None::<usize>);
    let found = loop {
        let Some(start) = find(pos, b"<<") else { break false };
        let open_end = start + 2;
        // The kept `>>` is the first one after the previous candidate's start, which no later
        // than this one's: still the first after this one while it lies at or past it.
        let end = match close {
            Some(c) if c >= open_end => c,
            _ => match find(open_end, b">>") {
                Some(c) => c,
                None => break false,
            },
        };
        close = Some(end);
        // `<<` and `>>` are ASCII, so these are character boundaries.
        let token = template.get(open_end..end).unwrap_or_default();
        if token.starts_with("Bates Number") {
            break true;
        }
        pos = if token_value(token, 1, 1, &cx).is_some() { end + 2 } else { start + 1 };
    };
    (found, work)
}

#[cfg(test)]
mod picture_tests {
    use super::*;

    fn source(image: bool) -> MarkSource {
        MarkSource { xobject: pdfcraft_cos::ObjRef::new(9, 0), size: (200.0, 100.0), image }
    }

    /// A 2:1 picture on a portrait page: fitted it keeps its shape, stretched it covers the page.
    #[test]
    fn a_stretched_picture_covers_the_page_box() {
        let page = (600.0, 800.0);
        let fitted = picture_in(&source(true), page, 1.0, 0.0, [0.0; 2], false);
        assert!(fitted.contains("\n600 0 0 300 -300 -150 cm\n"), "{fitted}");
        let stretched = picture_in(&source(true), page, 1.0, 0.0, [0.0; 2], true);
        assert!(stretched.contains("\n600 0 0 800 -300 -400 cm\n"), "{stretched}");
        // A page of a PDF is a form drawn at its natural size: scaled apart along each side.
        let form = picture_in(&source(false), page, 1.0, 0.0, [0.0; 2], true);
        assert!(form.contains("\n3 0 0 8 -300 -400 cm\n"), "{form}");
        assert_eq!(picture(&source(true), page, 1.0, 0.0, [0.0; 2]), fitted);
    }
}

#[cfg(test)]
mod expand_tests {
    use super::*;

    /// The parser's scan as it was written before it was made linear: the reference the one-pass
    /// scan must agree with.
    fn bates_by_rescanning(template: &str) -> bool {
        let cx = Context::default();
        let mut rest = template;
        while let Some(start) = rest.find("<<") {
            let after = &rest[start + 2..];
            let Some(end) = after.find(">>") else { return false };
            let token = &after[..end];
            if token.starts_with("Bates Number") {
                return true;
            }
            rest = if token_value(token, 1, 1, &cx).is_some() { &after[end + 2..] } else { &rest[start + 1..] };
        }
        false
    }

    /// The one-pass scan answers as the rescanning one did, over every short template of the
    /// characters that matter, and around the token.
    #[test]
    fn the_one_pass_scan_agrees_with_the_parser() {
        let alphabet = ["<", ">", "1", "Bates Number", " "];
        let mut templates = vec![String::new()];
        for _ in 0..6 {
            templates = templates.iter().flat_map(|t| alphabet.iter().map(move |a| format!("{t}{a}"))).collect();
            for t in &templates {
                assert_eq!(has_bates_token(t), bates_by_rescanning(t), "{t:?}");
            }
        }
        for t in ["<<1>><<Bates Number>>", "<<<<1>>>>Bates Number>>", "<<x<<Bates Number>>", "<<1>> <<Bates Number"] {
            assert_eq!(has_bates_token(t), bates_by_rescanning(t), "{t:?}");
        }
    }

    /// A long run of `<<` before one `>>` is looked at a bounded number of times per byte, not
    /// once per `<<` (the scan ran in the dialog every frame, and took seconds on 200 KB).
    #[test]
    fn the_scan_is_linear_in_the_template() {
        for template in ["<<".repeat(100_000) + ">>", "<".repeat(200_000) + ">>", "<< x".repeat(50_000) + ">>"] {
            let (found, work) = bates_scan(&template);
            assert!(!found);
            assert!(work <= 3 * template.len(), "{} bytes looked at for {}", work, template.len());
        }
        let with = "<<".repeat(100_000) + "Bates Number>>";
        let (found, work) = bates_scan(&with);
        assert!(found && work <= 3 * with.len());
    }

    #[test]
    fn expand_token_after_extra_angle_brackets() {
        let cx = Context::default();
        assert_eq!(expand("<<<1>>>", 3, 9, &cx), "<3>");
        assert_eq!(expand("<< <<1>>", 3, 9, &cx), "<< 3");
        assert_eq!(expand("<<x>> <<1>>", 3, 9, &cx), "<<x>> 3");
    }
}
