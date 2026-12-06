//! Klassisch's colours: light-grey menus, toolbars and strips around the theme's white panes (in
//! Dark, lighter bars around its darker panes), thin dividers, and each tool's own colour, made
//! readable on both.

use egui::Color32;
use pdfcraft_engine::catalog::ToolGroup;

use crate::theme::Tokens;

/// The least contrast a tool's colour keeps against the bars and the panes: WCAG's 3:1 for icons
/// and other non-text marks.
pub(crate) const TOOL_CONTRAST: f32 = 3.0;

/// Klassisch's colours for one theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Look {
    /// The menu row.
    pub menu: Color32,
    /// The toolbar, the tool row and the side strips.
    pub bar: Color32,
    /// The panes: the tool pane and the navigation panels.
    pub pane: Color32,
    /// The lines between them.
    pub divider: Color32,
    dark: bool,
    bar_lum: f32,
    pane_lum: f32,
}

impl Look {
    /// The look for the theme `t` shows.
    pub(crate) fn of(t: &Tokens) -> Self {
        let (menu, bar, pane, divider, dark) = if t.dark() {
            (Color32::from_rgb(0x29, 0x29, 0x2D), Color32::from_rgb(0x2E, 0x2E, 0x33), t.panel, Color32::from_rgb(0x3E, 0x3E, 0x45), true)
        } else {
            (Color32::from_rgb(0xFA, 0xFA, 0xFB), Color32::from_rgb(0xF3, 0xF3, 0xF5), t.panel, Color32::from_rgb(0xDC, 0xDC, 0xE0), false)
        };
        Self { menu, bar, pane, divider, dark, bar_lum: luminance(bar), pane_lum: luminance(pane) }
    }

    /// Tool `g`'s colour: its catalog hue, darkened (Light) or lightened (Dark) just as far as it
    /// takes to stand out [`TOOL_CONTRAST`] against both the bars and the panes.
    pub(crate) fn tool(&self, g: &ToolGroup) -> Color32 {
        let hue = Color32::from_rgb(g.hue[0], g.hue[1], g.hue[2]);
        let toward = if self.dark { Color32::WHITE } else { Color32::BLACK };
        // At most 20 steps of 5 %: the end colour (black or white) always clears 3:1 on these.
        (0..=20)
            .map(|step| mix(hue, toward, step as f32 / 20.0))
            .find(|&c| {
                let lc = luminance(c);
                contrast_lums(lc, self.bar_lum) >= TOOL_CONTRAST && contrast_lums(lc, self.pane_lum) >= TOOL_CONTRAST
            })
            .unwrap_or(toward)
    }
}

/// `a` moved `amount` (0 to 1) of the way to `b`.
fn mix(a: Color32, b: Color32, amount: f32) -> Color32 {
    let lerp = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * amount).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgb(lerp(a.r(), b.r()), lerp(a.g(), b.g()), lerp(a.b(), b.b()))
}

/// Linearised sRGB channel lookup table (avoids repeated `powf(2.4)` on every UI frame).
fn srgb_lut() -> &'static [f32; 256] {
    static LUT: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        core::array::from_fn(|i| {
            let v = i as f32 / 255.0;
            if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        })
    })
}

/// WCAG relative luminance of an sRGB colour.
fn luminance(c: Color32) -> f32 {
    let lut = srgb_lut();
    0.2126 * lut[usize::from(c.r())] + 0.7152 * lut[usize::from(c.g())] + 0.0722 * lut[usize::from(c.b())]
}

fn contrast_lums(la: f32, lb: f32) -> f32 {
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// WCAG contrast ratio of two colours, 1 to 21.
#[cfg(test)]
pub(crate) fn contrast(a: Color32, b: Color32) -> f32 {
    contrast_lums(luminance(a), luminance(b))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use pdfcraft_engine::catalog::TOOL_GROUPS;

    use super::*;
    use crate::theme::ThemeKind;

    fn looks() -> [Look; 2] {
        [Look::of(&Tokens::for_kind(ThemeKind::Light)), Look::of(&Tokens::for_kind(ThemeKind::Dark))]
    }

    #[test]
    fn every_tool_colour_stands_out_on_the_bars_and_the_panes() {
        for look in looks() {
            for g in TOOL_GROUPS {
                let c = look.tool(g);
                assert!(contrast(c, look.bar) >= TOOL_CONTRAST, "{} on the bar ({look:?}): {c:?}", g.id);
                assert!(contrast(c, look.pane) >= TOOL_CONTRAST, "{} on a pane ({look:?}): {c:?}", g.id);
            }
        }
    }

    #[test]
    fn a_hue_already_readable_is_kept() {
        let [light, _] = looks();
        let readable = TOOL_GROUPS.iter().find(|g| {
            let hue = Color32::from_rgb(g.hue[0], g.hue[1], g.hue[2]);
            contrast(hue, light.bar) >= TOOL_CONTRAST && contrast(hue, light.pane) >= TOOL_CONTRAST
        });
        let g = readable.expect("some catalog hue is readable as it is");
        assert_eq!(light.tool(g), Color32::from_rgb(g.hue[0], g.hue[1], g.hue[2]));
    }

    #[test]
    fn light_has_grey_bars_around_white_panes_and_dark_matches() {
        let [light, dark] = looks();
        assert_eq!(light.pane, Color32::WHITE, "white panes");
        assert!(luminance(light.bar) < luminance(light.pane), "grey bars, darker than the panes");
        assert!(light.menu != light.bar, "the menu row reads apart from the toolbar");
        assert!(contrast(light.divider, light.bar) > 1.1, "a visible line on the grey");
        for (l, d) in [(light.menu, dark.menu), (light.bar, dark.bar), (light.pane, dark.pane)] {
            assert!(luminance(d) < luminance(l), "dark is darker throughout");
        }
        assert!(dark.bar != dark.pane && dark.menu != dark.bar, "the parts read apart in Dark too");
        assert!(contrast(dark.divider, dark.bar) > 1.1);
    }

    #[test]
    fn the_look_follows_the_theme() {
        let [light, dark] = looks();
        assert_ne!(light, dark);
        assert_eq!(Look::of(&Tokens::for_kind(ThemeKind::Dark)), dark);
    }
}
