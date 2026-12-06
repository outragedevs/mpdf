//! Klassisch's tool row: while a tool is open, a row under the toolbar with a strip in the tool's
//! colour, its name, its commands as far as they fit (the rest are in the tool pane on the right,
//! which shows the tool's whole panel), and Close at the right end.

use egui::{Align, Color32, CornerRadius, Layout, Rect, Sense, Stroke, vec2};
use pdfcraft_engine::catalog::{ToolGroup, ToolItem};

use crate::theme::Tokens;
use crate::{PdfCraftApp, QuickTool, icons, theme};

/// The row's height.
pub(crate) const HEIGHT: f32 = 40.0;
/// A command button's height.
const ITEM: f32 = 30.0;
/// An entry's icon, as the spec's 20–24 px asks, and its label's size.
const ICON: f32 = 20.0;
const LABEL: f32 = 13.5;

/// A tool's colour in theme `t`, as its icons, its row's accent and its square are tinted.
pub(crate) fn hue(t: &Tokens, g: &ToolGroup) -> Color32 {
    super::look::Look::of(t).tool(g)
}

/// The commands the row offers for `g`: its catalog entries, without the Fill & Sign signature
/// entries, which its panel lists with the saved signature (as the Tools pane does).
pub(crate) fn items(g: &'static ToolGroup) -> impl Iterator<Item = &'static ToolItem> {
    g.sections.iter().flat_map(|s| s.items.iter()).filter(move |item| {
        !(g.id == "fill_sign" && (item.command.starts_with("sign.fill.signature") || item.command.starts_with("sign.fill.initials")))
    })
}

/// Whether `item` is the pointer tool in use: a comment or Fill & Sign tool chosen from the row.
fn active(app: &PdfCraftApp, item: &ToolItem) -> bool {
    match app.quick_tool {
        QuickTool::Comment(tool) => crate::comments::CommentTool::from_command(item.command) == Some(tool),
        QuickTool::Fill(tool) => crate::fill_sign::FillTool::from_command(item.command) == Some(tool),
        QuickTool::Crop => item.command == "page.crop",
        QuickTool::Redact => item.command.starts_with("redact.mark"),
        _ => false,
    }
}

/// The width an entry takes: icon, gap, label and padding.
fn item_width(ui: &egui::Ui, label: &str, caret: bool) -> f32 {
    crate::widgets::text_width(ui, label, &theme::regular(LABEL)) + ICON + 6.0 + 20.0 + if caret { 14.0 } else { 0.0 }
}

/// Draw the row for the open tool, when there is one.
pub(crate) fn show(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    let Some(g) = app.classic_open_tool() else { return };
    let t = Tokens::get(ui.ctx());
    let color = hue(&t, g);
    let look = super::look::Look::of(&t);
    let mut run = None;
    let mut close = false;
    egui::Panel::top("classic_tool_row")
        .exact_size(HEIGHT)
        .frame(
            egui::Frame::NONE
                .fill(look.bar)
                .inner_margin(egui::Margin { left: 0, right: 10, top: 0, bottom: 0 })
                .stroke(Stroke::new(1.0, look.divider)),
        )
        .show(ui, |ui| {
            let full = ui.max_rect();
            // The accent strip in the tool's colour, at the row's start.
            ui.painter().rect_filled(Rect::from_min_size(full.left_top(), vec2(4.0, full.height())), CornerRadius::ZERO, color);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                // Close first, so it keeps its place at the end however long the row gets.
                if crate::widgets::pill_button(ui, tl!("Close"), false).on_hover_text(tl!("Close the tool")).clicked() {
                    close = true;
                }
                ui.add_space(8.0);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    ui.add_space(14.0);
                    let name = egui::RichText::new(tl!(g.label)).font(theme::semibold(14.0)).color(t.text);
                    ui.add(egui::Label::new(name).truncate().selectable(false));
                    ui.add_space(14.0);
                    for item in items(g) {
                        let label = tl!(item.label);
                        let caret = !item.actions.is_empty();
                        let width = item_width(ui, label, caret);
                        // What doesn't fit stays in the tool pane, which shows the whole panel.
                        if width > ui.available_width() {
                            break;
                        }
                        if let Some(id) = entry(app, ui, &t, g, item, label, caret, width) {
                            run = Some(id);
                        }
                    }
                });
            });
        });
    if close {
        app.close_classic_tool();
    } else if let Some(id) = run {
        app.run_command(id);
    }
}

/// One entry: the icon in the tool's colour and the label. An entry with further commands opens
/// their menu, as in the tool's panel. Returns the command chosen.
#[allow(clippy::too_many_arguments)]
fn entry(
    app: &PdfCraftApp,
    ui: &mut egui::Ui,
    t: &Tokens,
    g: &ToolGroup,
    item: &ToolItem,
    label: &str,
    caret: bool,
    width: f32,
) -> Option<&'static str> {
    let enabled = item.actions.is_empty() && pdfcraft_engine::commands::command(item.command).is_some_and(|spec| app.command_enabled(spec))
        || caret
        || app.active.is_none();
    let on = active(app, item);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, ITEM), if enabled { Sense::click() } else { Sense::hover() });
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, enabled, on, label));
    let press = theme::Press::track(ui, &resp);
    press.wash(ui, rect, 6, on);
    let body = rect.translate(press.offset());
    let tint = if enabled { hue(t, g) } else { t.text_faint };
    icons::paint(ui, Rect::from_min_size(body.min + vec2(7.0, (ITEM - ICON) / 2.0), vec2(ICON, ICON)), item.icon, ICON, tint);
    let text = if enabled { t.text } else { t.text_faint };
    ui.painter().text(body.left_center() + vec2(7.0 + ICON + 6.0, 0.0), egui::Align2::LEFT_CENTER, label, theme::regular(LABEL), text);
    let resp = theme::hand(resp);
    if caret {
        let at = body.right_center() - vec2(10.0, 0.0);
        return crate::panels::actions_menu(app, ui, &resp, item, at, text);
    }
    resp.clicked().then_some(item.command)
}
