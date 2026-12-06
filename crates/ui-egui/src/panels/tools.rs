use super::edit::{actions_menu, edit_panel, stamp_palette};
use super::{
    Color32, CornerRadius, LeftPanel, PdfCraftApp, Rect, Sense, Stroke, TOOL_GROUPS, Tokens, ToolGroup, catalog, icons, theme, vec2, widgets,
};

const COLLAPSED_TOOLS: usize = 14;

/// A tool row's tooltip: its name, and the command it runs where that is called something else
/// (Console runs the JavaScript console), both in the interface language. Never the command's id,
/// which is for scripts, not people.
fn tool_tip(item: &catalog::ToolItem) -> String {
    let name = tl!(item.label);
    // A row with actions opens their menu (Add, Update, Remove) and runs none of them itself.
    if !item.actions.is_empty() {
        return name.to_owned();
    }
    let trim = |label: &str| label.trim_end_matches(['…', '.']).trim_end().to_owned();
    let Some(spec) = pdfcraft_engine::commands::command(item.command) else { return name.to_owned() };
    // The same words in English (`Enhance scanned file…` runs `Enhance scanned file`) say nothing more.
    if trim(spec.label) == trim(item.label) {
        return name.to_owned();
    }
    let runs = crate::i18n::menu_label(spec.id, spec.label);
    // A command label the catalog doesn't translate, beside a tool name it does, would only add
    // English to the interface language.
    let untranslated = runs == spec.label && name != item.label;
    match trim(&runs) {
        runs if !runs.is_empty() && runs != name && !untranslated => format!("{name} — {runs}"),
        _ => name.to_owned(),
    }
}

fn hue(g: &ToolGroup) -> Color32 {
    Color32::from_rgb(g.hue[0], g.hue[1], g.hue[2])
}

impl PdfCraftApp {
    /// Organize closed another way (the grid's Close, or a page opened from it) closes the tool
    /// too, as its panel's Close does, back to the workspace's own panel.
    pub(crate) fn close_organize_with_its_grid(&mut self) {
        if self.left == LeftPanel::Tool("organize") && self.active.and_then(|i| self.views.get(i)).is_some_and(|v| !v.organize) {
            self.left = crate::organize_panel::workspace_panel(self.mode);
        }
    }
}

pub fn left_panel(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    // Organize closed another way (the grid's Close, or a page opened from it) closes the tool too,
    // as its panel's Close does, back to the workspace's own panel.
    app.close_organize_with_its_grid();
    egui::Frame::NONE.fill(t.panel).inner_margin(egui::Margin { left: 14, right: 14, top: 12, bottom: 10 }).stroke(Stroke::new(1.0, t.divider)).show(
        ui,
        |ui| {
            // Klassisch: the office template buttons head the tool pane, whatever it shows (only
            // in a build with the pictures).
            if app.classic() && crate::template_buttons::height(app) > 0.0 {
                crate::classic::panes::template_group(app, ui, &t);
            }
            match app.left {
                // Organize pages has its own panel whenever the grid shows (with a document open).
                _ if app.active.is_some() && crate::organize_panel::showing(app) => crate::organize_panel::panel(app, ui, &t),
                LeftPanel::AllTools if app.classic() => crate::classic::panes::tool_list(app, ui, &t),
                LeftPanel::AllTools => all_tools(app, ui, &t),
                LeftPanel::Tool(id) => match catalog::group(id) {
                    Some(g) => tool_detail(app, ui, &t, g),
                    None => app.left = LeftPanel::AllTools,
                },
                LeftPanel::CalculationOrder => crate::calc_order_ui::panel(app, ui, &t),
            }
        },
    );
}

/// A panel's title row: a leading button (`lead`: its icon and tooltip) when given, the title
/// and Close. Returns whether the leading button and Close were clicked.
pub(crate) fn panel_header(ui: &mut egui::Ui, t: &Tokens, title: &str, lead: Option<(&str, &str)>) -> (bool, bool) {
    let mut go_back = false;
    let mut close = false;
    ui.horizontal(|ui| {
        if let Some((icon, tip)) = lead
            && icons::button(ui, icon, 26.0, false, tip).clicked()
        {
            go_back = true;
        }
        // Reserve space for Close before laying out the translated title. Long tool names
        // must never expand the fixed-width sidebar or push the Close control off-screen.
        let title_width = (ui.available_width() - 26.0 - ui.spacing().item_spacing.x).max(1.0);
        ui.add_sized([title_width, 26.0], egui::Label::new(egui::RichText::new(tl!(title)).font(theme::semibold(15.5)).color(t.text)).truncate())
            .on_hover_text(tl!(title));
        if icons::button(ui, "x", 26.0, false, tl!("Close panel")).clicked() {
            close = true;
        }
    });
    ui.add_space(4.0);
    ui.separator();
    ui.add_space(6.0);
    (go_back, close)
}

/// Width kept free at the right of a scrolling list for the floating scrollbar.
const SCROLLBAR_GUTTER: f32 = 18.0;

/// The scrollbar floats over the right edge: keeps the rows of the scroll area `ui` is in (and
/// their rounded hover wash) clear of it.
pub(super) fn clear_of_scrollbar(ui: &mut egui::Ui) {
    ui.set_max_width((ui.available_width() - SCROLLBAR_GUTTER).max(0.0));
}

/// The All tools sidebar: Expand (the full view) and Close, then the tool list, the first few
/// tools until View more shows them all.
fn all_tools(app: &mut PdfCraftApp, ui: &mut egui::Ui, t: &Tokens) {
    // Labels distinct from the Combine grid's Expand and Collapse, which can show beside them.
    let (expand, close) = panel_header(ui, t, "All tools", Some(("maximize-2", tl!("Expand all tools"))));
    if expand {
        app.expand_all_tools();
    }
    if close {
        app.left_open = false;
    }
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        clear_of_scrollbar(ui);
        ui.add_space(2.0);
        let shown = if app.all_tools_expanded { TOOL_GROUPS.len() } else { COLLAPSED_TOOLS.min(TOOL_GROUPS.len()) };
        for g in &TOOL_GROUPS[..shown] {
            let (resp, pin_clicked) = tool_row(ui, t, g, app.is_tool_pinned(g.id));
            if pin_clicked {
                app.toggle_pin_tool(g.id);
            } else if resp.clicked() {
                app.select_tool(g.id);
            }
        }
        ui.add_space(4.0);
        let more = if app.all_tools_expanded { "View less" } else { "View more" };
        if ui
            .add(
                egui::Label::new(egui::RichText::new(tl!(more)).color(t.accent_text).font(theme::medium(13.0)))
                    .selectable(false)
                    .sense(Sense::click()),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            app.all_tools_expanded = !app.all_tools_expanded;
        }
    });
}

/// Draw a one-line row label without painting into the status chip or beyond the sidebar.
/// Accessibility retains the complete name through the row's WidgetInfo.
pub(super) fn row_label(ui: &mut egui::Ui, text: &str, font: egui::FontId, color: Color32, left_center: egui::Pos2, max_width: f32) -> bool {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping { max_width: max_width.max(1.0), max_rows: 1, break_anywhere: true, ..Default::default() };
    let galley = ui.fonts_mut(|f| f.layout_job(job));
    let elided = galley.elided;
    ui.painter().galley(left_center - vec2(0.0, galley.size().y / 2.0), galley, color);
    elided
}

/// Draw one tool-group row with its icon, label and pin.
fn tool_row(ui: &mut egui::Ui, t: &Tokens, g: &ToolGroup, is_pinned: bool) -> (egui::Response, bool) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tl!(g.label)));
    let press = theme::Press::track(ui, &resp);
    press.wash(ui, rect, 6, false);
    let body = rect.translate(press.offset());
    icons::paint(ui, Rect::from_min_size(body.min + vec2(6.0, 7.0), vec2(20.0, 20.0)), g.icon, 19.0, hue(g));

    let pin_rect = Rect::from_center_size(body.right_center() - vec2(14.0, 0.0), vec2(22.0, 22.0));
    let pin_resp = ui.interact(pin_rect, ui.scope_id().with(("pin_toggle_row", g.id)), Sense::click());
    let pin_hovered = pin_resp.hovered();
    let mut pin_clicked = false;

    let pin_space = 26.0;
    let right_reserved = pin_space + 8.0;
    let clipped =
        row_label(ui, tl!(g.label), theme::regular(13.5), t.text, body.left_center() + vec2(36.0, 0.0), rect.width() - 36.0 - right_reserved);

    let row_hovered = ui.rect_contains_pointer(rect) || resp.hovered();
    if is_pinned || row_hovered || pin_hovered {
        if pin_hovered {
            ui.painter().rect_filled(pin_rect, CornerRadius::same(4), t.pressed);
        }
        let pin_tint = if is_pinned {
            t.accent_text
        } else if pin_hovered {
            t.text
        } else {
            t.text_faint
        };
        icons::paint(ui, pin_rect.shrink(3.0), "pin", 15.0, pin_tint);
        let tip = if is_pinned { tl!("Unpin from Home") } else { tl!("Pin to Home") };
        pin_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tip));
        if theme::hand(pin_resp).on_hover_text(tip).clicked() {
            pin_clicked = true;
        }
    }

    // A name cut short shows in full on hover.
    let resp = theme::hand(resp);
    (if clipped { resp.on_hover_text(tl!(g.label)) } else { resp }, pin_clicked)
}

/// Draw the detail view for one tool group, dispatching its commands and tool-specific panels.
fn tool_detail(app: &mut PdfCraftApp, ui: &mut egui::Ui, t: &Tokens, g: &'static ToolGroup) {
    if g.id == "edit" {
        edit_panel(app, ui, t, g);
        return;
    }
    let (back, close) = panel_header(ui, t, g.label, Some(("chevron-left", tl!("Back to all tools"))));
    if back && app.classic() {
        // Klassisch: Back closes the tool as its row's Close does.
        app.close_classic_tool();
    } else if back {
        app.left = LeftPanel::AllTools;
        app.enter_mode(crate::Mode::AllTools);
    }
    if close {
        app.left_open = false;
    }
    // Add a stamp: the palette.
    if g.id == "stamp" {
        stamp_palette(app, ui, t);
        return;
    }
    // Prepare a form: Preview fills the form as a reader would; Edit goes back.
    if g.id == "form" {
        if let Some(view) = app.active.and_then(|i| app.views.get_mut(i)) {
            ui.add(widgets::checkbox(&mut view.prepare.show_tab_numbers, tl!("Show tab numbers")));
            ui.add_space(4.0);
        }
        ui.horizontal(|ui| {
            let label = if app.form_preview { "Edit fields" } else { "Preview" };
            if widgets::pill_button(ui, tl!(label), app.form_preview).on_hover_text(tl!("Try the form as people filling it in will see it")).clicked()
            {
                app.form_preview = !app.form_preview;
                if app.form_preview {
                    app.quick_tool = crate::QuickTool::Select;
                }
            }
        });
        ui.add_space(6.0);
    }
    let mut run = None;
    // Redact a PDF has Acrobat's footer: Clear all / Redact all.
    let footer = g.id == "redact";
    let marks = if footer { app.active_ids().and_then(|(_, id)| app.session.get(id)).map_or(0, |d| d.redaction_marks()) } else { 0 };
    let list_h = if footer { (ui.available_height() - 52.0).max(80.0) } else { ui.available_height() };
    egui::ScrollArea::vertical().auto_shrink([false, false]).max_height(list_h).show(ui, |ui| {
        clear_of_scrollbar(ui);
        ui.add_space(2.0);
        for s in g.sections {
            widgets::section_title(ui, tl!(s.title));
            for item in s.items {
                if g.id == "fill_sign" && (item.command.starts_with("sign.fill.signature") || item.command.starts_with("sign.fill.initials")) {
                    continue;
                }
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tl!(item.label)));
                let press = theme::Press::track(ui, &resp);
                press.wash(ui, rect, 6, false);
                let body = rect.translate(press.offset());
                let fg = t.text;
                icons::paint(ui, Rect::from_min_size(body.min + vec2(6.0, 8.0), vec2(18.0, 18.0)), item.icon, 17.0, hue(g));
                // An entry with further commands has a caret at the right, where the label stops.
                let caret = body.right_center() - vec2(14.0, 0.0);
                row_label(ui, tl!(item.label), theme::regular(13.0), fg, body.left_center() + vec2(34.0, 0.0), caret.x - body.left() - 46.0);
                let resp = theme::hand(resp).on_hover_text(tool_tip(item));
                // An entry with further commands opens a menu.
                if item.actions.is_empty() {
                    if resp.clicked() {
                        run = Some(item.command);
                    }
                } else if let Some(cmd) = actions_menu(app, ui, &resp, item, caret, fg) {
                    run = Some(cmd);
                }
            }
        }
        if g.id == "fill_sign" {
            widgets::section_title(ui, tl!("Sign yourself"));
            if let Some(cmd) = crate::fill_sign::signature_entries(ui, app, t) {
                run = Some(cmd);
            }
            // Where the signing happens, not only in Preferences, and once: not also in the Sign
            // menu over the page, where it was easy to miss (#2149).
            ui.add(widgets::checkbox(&mut app.flatten_fill_sign_on_save, tl!("Lock into the page when saving")));
        }
    });
    if footer {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if marks > 0 {
                ui.label(
                    egui::RichText::new(if marks == 1 {
                        crate::i18n::fmt(tl!("1 mark"), &[])
                    } else {
                        crate::i18n::fmt(tl!("{n} marks"), &[("n", &marks.to_string())])
                    })
                    .color(t.text_muted),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add_enabled_ui(marks > 0, |ui| widgets::pill_button(ui, tl!("Redact all"), true)).inner.clicked() {
                    run = Some("redact.apply");
                }
                if ui.add_enabled_ui(marks > 0, |ui| widgets::pill_button(ui, tl!("Clear all"), false)).inner.clicked() {
                    run = Some("redact.clear");
                }
            });
        });
    }
    if let Some(cmd) = run {
        app.run_command(cmd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No tool row's tooltip names a command by its id, in any language: Console's said
    /// "Console — tools.js_console" to a German screen reader.
    #[test]
    fn a_tool_tooltip_never_names_a_command_id() {
        let ids: Vec<&str> = pdfcraft_engine::commands::COMMANDS.iter().map(|c| c.id).collect();
        let langs: Vec<crate::i18n::Lang> = crate::i18n::Lang::all().collect();
        for lang in langs {
            crate::i18n::set_current(lang);
            for item in TOOL_GROUPS.iter().flat_map(|g| g.sections).flat_map(|s| s.items) {
                let tip = tool_tip(item);
                assert!(!tip.is_empty(), "{}: {} has no tooltip", lang.code(), item.command);
                assert!(!ids.iter().any(|id| tip.contains(id)), "{}: {tip:?} names a command id", lang.code());
                assert!(!tip.contains("tools.") && !tip.contains("cmd."), "{}: {tip:?}", lang.code());
            }
        }
        crate::i18n::set_current(crate::i18n::Lang::EN);
    }

    /// A tool whose command says the same words in English shows only its name, and a command
    /// label the catalog doesn't translate never adds English beside a translated name.
    #[test]
    fn a_tool_tooltip_adds_no_english_and_no_repeat() {
        crate::i18n::set_current(crate::i18n::Lang::EN);
        let enhance = TOOL_GROUPS.iter().flat_map(|g| g.sections).flat_map(|s| s.items).find(|i| i.command == "ocr.enhance");
        if let Some(item) = enhance {
            assert_eq!(tool_tip(item), item.label, "the same words in English");
        }
        let langs: Vec<crate::i18n::Lang> = crate::i18n::Lang::all().filter(|l| l.code() != "en").collect();
        for lang in langs {
            crate::i18n::set_current(lang);
            for item in TOOL_GROUPS.iter().flat_map(|g| g.sections).flat_map(|s| s.items) {
                let Some(spec) = pdfcraft_engine::commands::command(item.command) else { continue };
                let english = spec.label.trim_end_matches(['…', '.']).trim_end();
                if tl!(item.label) != item.label && !english.is_empty() {
                    assert!(!tool_tip(item).ends_with(&format!("— {english}")), "{}: {:?}", lang.code(), tool_tip(item));
                }
            }
        }
        crate::i18n::set_current(crate::i18n::Lang::EN);
    }

    /// A row that opens a menu of actions (Watermark: Add, Update, Remove) is named alone: it runs
    /// none of them when clicked.
    #[test]
    fn a_menu_row_tooltip_names_no_action() {
        crate::i18n::set_current(crate::i18n::Lang::EN);
        let rows: Vec<&catalog::ToolItem> =
            TOOL_GROUPS.iter().flat_map(|g| g.sections).flat_map(|s| s.items).filter(|i| !i.actions.is_empty()).collect();
        assert!(!rows.is_empty(), "the catalog has rows with actions");
        for item in rows {
            assert_eq!(tool_tip(item), item.label);
        }
    }

    /// Console's tooltip says what it runs, which its name alone doesn't.
    #[test]
    fn a_tool_tooltip_says_what_it_runs_when_its_name_does_not() {
        crate::i18n::set_current(crate::i18n::Lang::EN);
        let console = TOOL_GROUPS.iter().flat_map(|g| g.sections).flat_map(|s| s.items).find(|i| i.command == "tools.js_console");
        assert_eq!(console.map(tool_tip).as_deref(), Some("Console — JavaScript console"));
    }
}
