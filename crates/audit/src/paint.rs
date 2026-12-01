//! What a cover's paint leaves of the text under it.
//!
//! A cover is laid on the page with a color, an opacity and a blend mode, and the result under it
//! is the PDF compositing formula (ISO 32000-2 §11.3.3, with the blend functions of §11.3.5):
//! `(1 - alpha) * backdrop + alpha * B(backdrop, source)`. The audit applies it to the color of the
//! text and to the paper around it, and asks whether the two can still be told apart. Paints laid
//! over each other are applied one after another ([`Shown`]). So an
//! opaque Normal paint hides whatever its color; black laid on with Multiply or Darken, white
//! with Screen or Lighten, and any color at an opacity close to 1 hide as well; a highlighter
//! (yellow, Multiply) and a faint wash do not.
//!
//! Colors are the audit's sRGB-ish approximations, so the blend is computed in that space
//! whatever the page's blending color space is.

/// A blend mode (ISO 32000-2 §11.3.5, Tables 134 and 135). `Compatible` is `Normal`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blend {
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

impl Blend {
    /// The standard blend mode with this name, if it is one.
    pub fn named(name: &[u8]) -> Option<Blend> {
        Some(match name {
            b"Normal" | b"Compatible" => Blend::Normal,
            b"Multiply" => Blend::Multiply,
            b"Screen" => Blend::Screen,
            b"Overlay" => Blend::Overlay,
            b"Darken" => Blend::Darken,
            b"Lighten" => Blend::Lighten,
            b"ColorDodge" => Blend::ColorDodge,
            b"ColorBurn" => Blend::ColorBurn,
            b"HardLight" => Blend::HardLight,
            b"SoftLight" => Blend::SoftLight,
            b"Difference" => Blend::Difference,
            b"Exclusion" => Blend::Exclusion,
            b"Hue" => Blend::Hue,
            b"Saturation" => Blend::Saturation,
            b"Color" => Blend::Color,
            b"Luminosity" => Blend::Luminosity,
            _ => return None,
        })
    }

    /// The blend function `B(backdrop, source)`.
    fn mix(self, cb: [f64; 3], cs: [f64; 3]) -> [f64; 3] {
        let each = |f: fn(f64, f64) -> f64| [f(cb[0], cs[0]), f(cb[1], cs[1]), f(cb[2], cs[2])];
        match self {
            Blend::Normal => cs,
            Blend::Multiply => each(|b, s| b * s),
            Blend::Screen => each(|b, s| b + s - b * s),
            Blend::Overlay => each(|b, s| hard_light(s, b)),
            Blend::Darken => each(f64::min),
            Blend::Lighten => each(f64::max),
            Blend::ColorDodge => each(|b, s| {
                if b <= 0.0 {
                    0.0
                } else if b >= 1.0 - s {
                    1.0
                } else {
                    b / (1.0 - s)
                }
            }),
            Blend::ColorBurn => each(|b, s| {
                if b >= 1.0 {
                    1.0
                } else if 1.0 - b >= s {
                    0.0
                } else {
                    1.0 - (1.0 - b) / s
                }
            }),
            Blend::HardLight => each(hard_light),
            Blend::SoftLight => each(|b, s| {
                if s <= 0.5 {
                    b - (1.0 - 2.0 * s) * b * (1.0 - b)
                } else {
                    let d = if b <= 0.25 { ((16.0 * b - 12.0) * b + 4.0) * b } else { b.sqrt() };
                    b + (2.0 * s - 1.0) * (d - b)
                }
            }),
            Blend::Difference => each(|b, s| (b - s).abs()),
            Blend::Exclusion => each(|b, s| b + s - 2.0 * b * s),
            Blend::Hue => set_lum(set_sat(cs, sat(cb)), lum(cb)),
            Blend::Saturation => set_lum(set_sat(cb, sat(cs)), lum(cb)),
            Blend::Color => set_lum(cs, lum(cb)),
            Blend::Luminosity => set_lum(cb, lum(cs)),
        }
    }
}

fn hard_light(b: f64, s: f64) -> f64 {
    if s <= 0.5 { b * 2.0 * s } else { b + (2.0 * s - 1.0) - b * (2.0 * s - 1.0) }
}

// The non-separable modes' helpers (ISO 32000-2 §11.3.5.3).

fn lum(c: [f64; 3]) -> f64 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn sat(c: [f64; 3]) -> f64 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

fn set_lum(c: [f64; 3], l: f64) -> [f64; 3] {
    let d = l - lum(c);
    let c = c.map(|v| v + d);
    // Back into the range, keeping the luminosity.
    let (l, n, x) = (lum(c), c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    let c = if n < 0.0 && l - n > 0.0 { c.map(|v| l + (v - l) * l / (l - n)) } else { c };
    if x > 1.0 && x - l > 0.0 { c.map(|v| l + (v - l) * (1.0 - l) / (x - l)) } else { c }
}

fn set_sat(c: [f64; 3], s: f64) -> [f64; 3] {
    let (min, max) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    if max > min { c.map(|v| (v - min) * s / (max - min)) } else { [0.0; 3] }
}

/// How a cover is painted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Paint {
    /// The color as sRGB-ish `[r, g, b]` (CMYK is converted approximately), or `None` when it is
    /// not known: a pattern, or a color space the walk does not convert. Such a paint is taken
    /// to hide the text if black or white would.
    pub rgb: Option<[f64; 3]>,
    /// The opacity (`/ca`, `/CA`), 0 to 1.
    pub alpha: f64,
    pub blend: Blend,
}

impl Paint {
    /// Whether this paint leaves everything under it as it was, whatever that is: the one kind
    /// the walk may leave out. Any other may hide text that was hard to read to begin with, or
    /// with other paints on top of each other, however faint it is.
    pub fn paints_nothing(&self) -> bool {
        self.alpha <= 0.0
    }

    /// Whether this paint shows its own color alone, with nothing of what is under it.
    pub fn is_solid(&self) -> bool {
        self.blend == Blend::Normal && self.alpha >= 1.0
    }

    /// Whether this paint is a wash, as pages have thousands of (charts, maps, shading).
    pub fn is_wash(&self) -> bool {
        self.blend == Blend::Normal && self.alpha <= 0.5
    }

    /// The colors this paint may have: its own, or black and white when it is not known.
    fn sources(&self) -> impl Iterator<Item = [f64; 3]> {
        let known = self.rgb.is_some();
        [self.rgb.unwrap_or([0.0; 3]), [1.0; 3]].into_iter().take(if known { 1 } else { 2 })
    }

    /// The color that shows where `source` is laid over `backdrop`.
    fn laid(&self, source: [f64; 3], backdrop: [f64; 3]) -> [f64; 3] {
        let mixed = self.blend.mix(backdrop, source);
        let alpha = if self.alpha.is_finite() { self.alpha.clamp(0.0, 1.0) } else { 1.0 };
        [0, 1, 2].map(|i| ((1.0 - alpha) * backdrop[i] + alpha * mixed[i]).clamp(0.0, 1.0))
    }

    /// Whether this paint whites the page out: laid over white paper it shows white, or nearly.
    /// A paint whose color is not known is not taken for white.
    pub fn is_white(&self) -> bool {
        self.rgb.is_some_and(|rgb| crate::luminance(self.laid(rgb, [1.0; 3])) >= crate::WHITE_LUMINANCE)
    }

    /// Does this paint, laid over text of the color `text`, hide it?
    ///
    /// What is behind the text is not known, so both white and black paper are tried, each when
    /// the text could be read on it to begin with. The text is hidden when, under the paint, it
    /// can no longer be told from the paper (contrast below [`crate::COVER_CONTRAST`]), and the
    /// paint either shows white there or is dark enough against the text's own color: a light
    /// cover in between (table shading, a highlight) is not flagged, as for an opaque one.
    pub fn hides(&self, text: [f64; 3]) -> bool {
        self.sources()
            .any(|source| papers(text).any(|paper| Shown { ink: self.laid(source, text), paper: self.laid(source, paper) }.unreadable(text)))
    }
}

/// The papers the text of the color `text` can be read on, white and black tried.
pub fn papers(text: [f64; 3]) -> impl Iterator<Item = [f64; 3]> {
    [[1.0; 3], [0.0; 3]].into_iter().filter(move |paper| crate::contrast(text, *paper) >= crate::COVER_CONTRAST)
}

/// What shows of some text and of the paper around it, under the paints laid over both so far.
#[derive(Clone, Copy, Debug)]
pub struct Shown {
    pub ink: [f64; 3],
    pub paper: [f64; 3],
}

impl Shown {
    /// Whether text of the color `text` is hidden where this shows ([`Paint::hides`]).
    pub fn unreadable(&self, text: [f64; 3]) -> bool {
        crate::contrast(self.ink, self.paper) < crate::COVER_CONTRAST
            && (crate::luminance(self.paper) >= crate::WHITE_LUMINANCE || crate::contrast(text, self.paper) < crate::COVER_CONTRAST)
    }

    /// What shows once `paint` is laid over this too. A paint whose color is not known is taken
    /// for the one of black and white that hides the text of the color `text`, or else leaves
    /// less of it.
    pub fn under(&self, paint: &Paint, text: [f64; 3]) -> Shown {
        let mut kept: Option<(Shown, (bool, f64))> = None;
        for source in paint.sources() {
            let shown = Shown { ink: paint.laid(source, self.ink), paper: paint.laid(source, self.paper) };
            let left = (!shown.unreadable(text), crate::contrast(shown.ink, shown.paper));
            if kept.is_none_or(|(_, least)| left < least) {
                kept = Some((shown, left));
            }
        }
        kept.map_or(*self, |(shown, _)| shown)
    }
}
