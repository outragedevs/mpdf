//! The office template buttons: the cover sheet behind the page shown, in one click, and a
//! person's stamp picture under its text, in two (the button, then a name in its list). The
//! pictures are compiled in from the private build input `PDFCRAFT_TEMPLATES_DIR`
//! (`pdfcraft_engine::templates`); a build without them shows no buttons.
//!
//! [`buttons`] draws both into any vertical strip, so a layout can host them where it likes; the
//! right rail hosts them today, at its top, in the [`height`] it keeps free.

use egui::{Color32, Sense, Vec2};

use crate::theme::Tokens;
use crate::{PdfCraftApp, icons};

/// Side of one button.
const BUTTON: f32 = 32.0;
/// Space between the buttons and below them.
const GAP: f32 = 4.0;
/// Tints: our own colours, blue for the cover page, red for stamp ink, green for fixed PDF.
const COVER_TINT: Color32 = Color32::from_rgb(0x2B, 0x6C, 0xD4);
const STAMP_TINT: Color32 = Color32::from_rgb(0xC8, 0x3A, 0x3A);
const FIXED_TINT: Color32 = Color32::from_rgb(0x2A, 0x7B, 0x5F);

impl PdfCraftApp {
    /// Put the cover sheet behind the page shown in the active document, stretched to the page;
    /// a cover already there is replaced. Returns whether it was added.
    pub fn add_cover_sheet(&mut self) -> bool {
        let Some((i, _)) = self.active_ids() else { return false };
        let page = self.views[i].current;
        match self.templates.cover_edit(page) {
            Ok(edit) => self.apply_edit(edit),
            Err(e) => {
                self.notify_fmt("Couldn't add the cover sheet: {e}", &[("e", &e.to_string())]);
                false
            }
        }
    }

    /// Put the stamp picture `name` under the text of the page shown, a little right of its
    /// middle, and select it so it can be moved at once. Returns whether it was added.
    pub fn add_stamp(&mut self, name: &str) -> bool {
        let Some((i, id)) = self.active_ids() else { return false };
        let page = self.views[i].current;
        let Some(size) = self.session.get(id).and_then(|d| d.info.pages.get(page)).map(|p| (f64::from(p.width), f64::from(p.height))) else {
            return false;
        };
        match self.templates.stamp(name) {
            Ok(stamp) => {
                let rect = pdfcraft_engine::templates::stamp_rect(size, stamp.size);
                self.add_image_at(stamp.name, stamp.png, true, Some(rect))
            }
            Err(e) => {
                self.notify_fmt("Couldn't add the stamp {name}: {e}", &[("name", name), ("e", &e.to_string())]);
                false
            }
        }
    }
}

/// How many buttons this build shows: cover sheet and stamps when those pictures are compiled in,
/// plus the always-available button to save a non-editable 300 DPI PDF.
fn count(app: &PdfCraftApp) -> usize {
    usize::from(app.templates.cover.is_some()) + usize::from(!app.templates.stamps.is_empty()) + 1
}

/// The height [`buttons`] takes, nothing when the build has no template pictures.
pub(crate) fn height(app: &PdfCraftApp) -> f32 {
    match count(app) {
        0 => 0.0,
        n => n as f32 * (BUTTON + GAP) + GAP,
    }
}

/// A square button with a tinted icon, transparent until hovered.
fn button(ui: &mut egui::Ui, icon: &str, tint: Color32, tip: &str) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(BUTTON), Sense::click());
    let enabled = ui.is_enabled();
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, tip));
    if resp.hovered() || resp.has_focus() {
        ui.painter().rect_filled(rect, t.radius, if resp.is_pointer_button_down_on() { t.pressed } else { t.hover });
    }
    let tint = if enabled { tint } else { tint.gamma_multiply(0.4) };
    icons::paint(ui, rect, icon, (BUTTON * 0.5).round(), tint);
    let resp = crate::theme::hand(resp);
    if enabled { resp.on_hover_text(tip) } else { resp.on_disabled_hover_text(tip) }
}

/// Draw the template buttons stacked top-down in `ui`, and act on them: the cover sheet at once,
/// the stamp button opening the list of names. Draws nothing in a build without the pictures.
pub(crate) fn buttons(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    if count(app) == 0 {
        return;
    }
    let has_doc = app.active_ids().is_some();
    let mut cover = false;
    let mut stamp: Option<String> = None;
    let mut save_fixed = false;
    ui.spacing_mut().item_spacing.y = GAP;
    ui.add_space(GAP);
    ui.add_enabled_ui(has_doc, |ui| {
        if app.templates.cover.is_some() && button(ui, "panels-top-left", COVER_TINT, tl!("Cover sheet: put it behind this page")).clicked() {
            cover = true;
        }
        if !app.templates.stamps.is_empty() {
            let resp = button(ui, "stamp", STAMP_TINT, tl!("Stamp: put a signature under this page's text"));
            stamp = egui::Popup::menu(&resp)
                .show(|ui| {
                    ui.set_min_width(180.0);
                    let t = Tokens::get(ui.ctx());
                    ui.label(egui::RichText::new(tl!("Stamp")).color(t.text_faint).small());
                    let mut picked = None;
                    // Up to MAX_STAMPS names: a long list scrolls within the window.
                    let room = (ui.ctx().content_rect().height() - 120.0).max(120.0);
                    egui::ScrollArea::vertical().max_height(room).show(ui, |ui| {
                        for name in app.templates.stamp_names() {
                            if ui.button(name).clicked() {
                                picked = Some(name.to_string());
                            }
                        }
                    });
                    // Closed by hand: a click that reaches the list as one quick press and release
                    // left it open.
                    if picked.is_some() {
                        ui.close();
                    }
                    picked
                })
                .and_then(|r| r.inner);
        }
        if button(ui, "file-lock-2", FIXED_TINT, tl!("Save as non-editable PDF (300 DPI)")).clicked() {
            save_fixed = true;
        }
    });
    if cover {
        app.add_cover_sheet();
    }
    if let Some(name) = stamp {
        app.add_stamp(&name);
    }
    if save_fixed {
        app.execute("file.save_fixed");
    }
}
