//! Klassisch's side areas: the navigation strip on the left, which opens today's side panels
//! beside it, and the tool pane on the right, expanded as a list of tools (or an open tool's
//! panel) or collapsed to a strip of their icons.

use craft_ui::panes::{Edge, Rail, RailItem, RailRequest};
use egui::{CornerRadius, Rect, Sense, Stroke, vec2};

use super::PANE_TOOLS;
use super::tool_row::hue;
use crate::theme::{self, Tokens};
use crate::{PdfCraftApp, RightPanel, icons};

/// The navigation strip's width.
pub(crate) const NAV_WIDTH: f32 = 44.0;
/// The collapsed tool strip's width.
pub(crate) const STRIP_WIDTH: f32 = 46.0;
/// A tool button in the collapsed strip.
const STRIP_BUTTON: f32 = 34.0;

/// The panels the navigation strip opens, in its order: finding one's way first (thumbnails,
/// bookmarks, attachments, layers), then the document's own lists. Comments open with the
/// Kommentieren tool and from View ▸ Side panels, as all of them do.
pub(crate) const NAV_PANELS: &[RightPanel] = &[
    RightPanel::Pages,
    RightPanel::Bookmarks,
    RightPanel::Attachments,
    RightPanel::Layers,
    RightPanel::Fields,
    RightPanel::Signatures,
    RightPanel::Tags,
    RightPanel::Comments,
];

/// The navigation strip at the window's left edge, for the document in the active tab. A button
/// opens its panel to the right of the strip, a second click closes it, and F4 does either.
pub(crate) fn nav_strip(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let look = super::look::Look::of(&t);
    let Some((_, id)) = app.active_ids() else { return };
    let Some(doc) = app.session.get(id) else { return };
    let marker = |panel: RightPanel| match panel {
        RightPanel::Comments => (!doc.info.annotations.is_empty()).then_some("Has comments"),
        RightPanel::Bookmarks => (!doc.info.outline.is_empty()).then_some("Has bookmarks"),
        RightPanel::Fields => (!doc.info.fields.is_empty()).then_some("Has form fields"),
        RightPanel::Layers => (!doc.info.layers.is_empty()).then_some("Has layers"),
        RightPanel::Attachments => (!doc.info.attachments.is_empty()).then_some("Has attachments"),
        RightPanel::Signatures => doc.is_signed().then_some("Signed"),
        _ => None,
    };
    let has_check = app.a11y.report.as_ref().is_some_and(|(d, _)| *d == id);
    let mut panels: Vec<RightPanel> = NAV_PANELS.to_vec();
    if has_check {
        panels.push(RightPanel::Accessibility);
    }
    let items: Vec<RailItem<RightPanel>> = panels
        .into_iter()
        .map(|panel| {
            let (icon, label) = panel_face(panel);
            let item = RailItem::new(panel, icons::source(icon), tl!(label));
            match marker(panel) {
                Some(said) => item.marker(true).marker_label(tl!(said)),
                None => item,
            }
        })
        .collect();
    let rail = Rail::new(egui::Id::unique("classic-nav"))
        .edge(Edge::Start)
        .width(NAV_WIDTH)
        .frame(egui::Frame::NONE.fill(look.bar).inner_margin(egui::Margin::symmetric(1, 8)).stroke(Stroke::new(1.0, look.divider)))
        .show(ui, &items, app.right.as_ref(), |_| {});
    match rail.request {
        Some(RailRequest::Open(panel)) => app.choose_right_panel(Some(panel)),
        Some(RailRequest::Close(_)) => app.choose_right_panel(None),
        _ => {}
    }
}

/// A side panel's icon and English name, as the Modern rail shows them.
fn panel_face(panel: RightPanel) -> (&'static str, &'static str) {
    match panel {
        RightPanel::Comments => ("message-square-text", "Comments"),
        RightPanel::Bookmarks => ("bookmark", "Bookmarks"),
        RightPanel::Pages => ("files", "Page thumbnails"),
        RightPanel::Fields => ("text-cursor-input", "Form fields"),
        RightPanel::Layers => ("layers", "Layers"),
        RightPanel::Attachments => ("paperclip", "Attachments"),
        RightPanel::Signatures => ("signature", "Signatures"),
        RightPanel::Accessibility => ("accessibility", "Accessibility Checker"),
        RightPanel::Tags => ("tag", "Tags"),
        RightPanel::Search => ("search", "Search"),
        RightPanel::Compare => ("git-compare", "Compare"),
    }
}

/// The office template buttons as a group of their own at the top of the expanded tool pane, over
/// whatever it shows (the tool list or an open tool's panel), with a line under them.
pub(crate) fn template_group(app: &mut PdfCraftApp, ui: &mut egui::Ui, t: &Tokens) {
    ui.horizontal(|ui| crate::template_buttons::buttons(app, ui));
    let y = ui.cursor().top() + 2.0;
    ui.painter().hline(ui.max_rect().x_range(), y, Stroke::new(1.0, t.divider));
    ui.add_space(8.0);
}

/// In Read mode, which puts the tool pane away: a strip with the office template buttons alone,
/// when the build has their pictures.
pub(crate) fn template_strip(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    if crate::template_buttons::height(app) <= 0.0 {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let look = super::look::Look::of(&t);
    egui::Panel::right("classic_template_strip")
        .exact_size(STRIP_WIDTH)
        .resizable(false)
        .frame(egui::Frame::NONE.fill(look.bar).inner_margin(egui::Margin::symmetric(0, 6)).stroke(Stroke::new(1.0, look.divider)))
        .show(ui, |ui| ui.vertical_centered(|ui| crate::template_buttons::buttons(app, ui)));
}

/// The tools in the pane, filtered by what is typed in its search field (their names in the
/// interface language or English).
fn pane_tools(query: &str) -> Vec<&'static pdfcraft_engine::catalog::ToolGroup> {
    let query = query.trim().to_lowercase();
    PANE_TOOLS
        .iter()
        .filter_map(|id| pdfcraft_engine::catalog::group(id))
        .filter(|g| query.is_empty() || tl!(g.label).to_lowercase().contains(&query) || g.label.to_lowercase().contains(&query))
        .collect()
}

/// The expanded tool pane with no tool open: collapse, a search field, the tools, and More tools,
/// which opens the Werkzeuge tab. Drawn in the Tools pane (`side_panels.rs`).
pub(crate) fn tool_list(app: &mut PdfCraftApp, ui: &mut egui::Ui, t: &Tokens) {
    ui.horizontal(|ui| {
        let tip = crate::commands::command_tip(ui.ctx(), tl!("Collapse the tools pane ({key})"), "view.tools_pane");
        if icons::button(ui, "chevrons-right", 26.0, false, &tip).clicked() {
            app.left_open = false;
        }
        ui.label(egui::RichText::new(tl!("Tools")).font(theme::semibold(15.5)).color(t.text));
    });
    ui.add_space(6.0);
    let search_id = egui::Id::unique("classic-tool-search");
    let mut query = ui.data(|d| d.get_temp::<String>(search_id)).unwrap_or_default();
    let field = egui::Frame::NONE
        .fill(t.field)
        .stroke(Stroke::new(1.0, t.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(8, 4));
    let typed = field
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add(icons::image("search", 14.0, t.text_faint));
                ui.add(
                    egui::TextEdit::singleline(&mut query)
                        .hint_text(tl!("Search tools"))
                        .frame(egui::Frame::NONE)
                        .desired_width(ui.available_width()),
                )
            })
            .inner
        })
        .inner;
    ui.data_mut(|d| d.insert_temp(search_id, query.clone()));
    let tools = pane_tools(&query);
    // Enter opens the first tool that matches.
    if typed.lost_focus()
        && ui.input(|i| i.key_pressed(egui::Key::Enter))
        && let Some(g) = tools.first()
    {
        ui.data_mut(|d| d.remove::<String>(search_id));
        app.select_tool(g.id);
        return;
    }
    ui.add_space(8.0);
    let mut chosen = None;
    egui::ScrollArea::vertical().auto_shrink([false, false]).max_height((ui.available_height() - 34.0).max(60.0)).show(ui, |ui| {
        for g in &tools {
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tl!(g.label)));
            let press = theme::Press::track(ui, &resp);
            press.wash(ui, rect, 6, false);
            let body = rect.translate(press.offset());
            icons::paint(ui, Rect::from_min_size(body.min + vec2(6.0, 6.0), vec2(22.0, 22.0)), g.icon, 21.0, hue(t, g));
            crate::widgets::paint_left(
                ui,
                body.left_center() + vec2(38.0, 0.0),
                tl!(g.label),
                theme::regular(13.5),
                t.text,
                (rect.width() - 44.0).max(0.0),
            );
            if theme::hand(resp).clicked() {
                chosen = Some(g.id);
            }
        }
        if tools.is_empty() {
            ui.label(egui::RichText::new(tl!("No tools match")).color(t.text_muted));
        }
    });
    ui.add_space(4.0);
    if crate::widgets::ghost_button(ui, "layout-grid", tl!("More tools")).clicked() {
        app.expand_all_tools();
    }
    if let Some(id) = chosen {
        app.select_tool(id);
    }
}

/// The collapsed tool pane: an expand button and the tools' icons, the open tool's on a square in
/// its colour. A click opens that tool and expands the pane with its panel.
pub(crate) fn tool_strip(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let look = super::look::Look::of(&t);
    let open = app.classic_open_tool().map(|g| g.id);
    let mut chosen = None;
    let mut expand = false;
    egui::Panel::right("classic_tool_strip")
        .exact_size(STRIP_WIDTH)
        .resizable(false)
        .frame(egui::Frame::NONE.fill(look.bar).inner_margin(egui::Margin::symmetric(0, 6)).stroke(Stroke::new(1.0, look.divider)))
        .show(ui, |ui| {
            ui.vertical_centered(|ui| {
                // The office template buttons, a group of their own at the strip's top (only in a
                // build with the pictures).
                if crate::template_buttons::height(app) > 0.0 {
                    ui.scope(|ui| crate::template_buttons::buttons(app, ui));
                    let y = ui.cursor().top() + 2.0;
                    ui.painter().hline(ui.max_rect().x_range().shrink(8.0), y, Stroke::new(1.0, t.divider));
                    ui.add_space(6.0);
                }
                ui.spacing_mut().item_spacing.y = 4.0;
                let tip = crate::commands::command_tip(ui.ctx(), tl!("Expand the tools pane ({key})"), "view.tools_pane");
                if icons::button(ui, "chevrons-left", 28.0, false, &tip).clicked() {
                    expand = true;
                }
                ui.add_space(4.0);
                // A low window (down to the smallest it may be, at any scale) scrolls the icons.
                let icons_area = egui::ScrollArea::vertical()
                    .id_salt("classic-tool-strip-scroll")
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
                    .auto_shrink([false, false]);
                icons_area.show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        for g in pane_tools("") {
                            let on = open == Some(g.id);
                            let (rect, resp) = ui.allocate_exact_size(vec2(STRIP_BUTTON, STRIP_BUTTON), Sense::click());
                            resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, tl!(g.label)));
                            let press = theme::Press::track(ui, &resp);
                            if on {
                                ui.painter().rect_filled(rect, CornerRadius::same(6), hue(&t, g));
                            } else {
                                press.wash(ui, rect, 6, false);
                            }
                            let tint = if on { egui::Color32::WHITE } else { hue(&t, g) };
                            icons::paint(ui, rect.translate(press.offset()), g.icon, 20.0, tint);
                            if theme::hand(resp).on_hover_text(tl!(g.label)).clicked() {
                                chosen = Some(g.id);
                            }
                        }
                    })
                });
            });
        });
    if let Some(id) = chosen {
        app.select_tool(id);
    } else if expand {
        app.left_open = true;
    }
}
