//! Klassisch's main toolbar: one fixed row under the menus and tabs, left to right Save, Print and
//! Find; page navigation; Select and Hand; zoom; then the quick tools, which the Hotbar tools
//! window customises here as it does the floating bar in Modern.

use egui::{Rect, Sense, Stroke};

use crate::canvas::{DocView, Fit};
use crate::theme::Tokens;
use crate::{Mode, PdfCraftApp, QuickTool, icons, theme};

/// The toolbar row's height.
pub(crate) const HEIGHT: f32 = 40.0;
/// Its buttons' square.
const BUTTON: f32 = 30.0;
/// The page field and the zoom field.
const PAGE_FIELD: [f32; 2] = [44.0, 24.0];
const ZOOM_FIELD: [f32; 2] = [54.0, 24.0];
/// The zoom box's presets, as factors.
const ZOOM_PRESETS: &[f32] = &[0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 4.0];

/// The registry commands the toolbar runs, beside the page and zoom controls that act on the view
/// itself: for the check that Klassisch reaches everything Modern does.
#[cfg(test)]
pub(crate) fn reachable_commands(app: &PdfCraftApp) -> Vec<&'static str> {
    let mut ids = vec!["file.save", "print.dialog", "edit.find", "view.select_tool", "view.hand_tool", "view.read_mode", crate::viewer_prefs::TOGGLE];
    ids.extend(crate::hotbar::cluster_commands(app));
    ids
}

/// Save is offered while the document has changed, has an edit still in progress (text being
/// edited, a field being filled in), which saving commits first, or has no file yet (a comparison
/// report, an attachment opened in its own tab), which Save puts on disk.
pub(crate) fn may_save(app: &PdfCraftApp) -> bool {
    app.active_ids().is_some_and(|(_, id)| app.document_has_unsaved_work(id) || app.session.get(id).is_some_and(|d| d.path.is_none()))
}

/// A thin upright line between groups of buttons.
fn divider(ui: &mut egui::Ui, t: &Tokens) {
    ui.add_space(5.0);
    let x = ui.cursor().left();
    ui.painter().vline(x, ui.max_rect().y_range().shrink(9.0), Stroke::new(1.0, super::look::Look::of(t).divider));
    ui.add_space(6.0);
}

/// A button for a registry command: greyed while the command can't run, with its shortcut in the
/// tooltip.
fn command_button(ui: &mut egui::Ui, app: &mut PdfCraftApp, icon: &str, template: &str, id: &'static str, enabled: bool) {
    let tip = crate::commands::command_tip(ui.ctx(), template, id);
    let enabled = enabled && pdfcraft_engine::commands::command(id).is_some_and(|spec| app.command_enabled(spec));
    if ui.add_enabled_ui(enabled, |ui| icons::button(ui, icon, BUTTON, false, &tip)).inner.clicked() {
        app.run_command(id);
    }
}

/// Draw the toolbar for the document in the active tab.
pub(crate) fn show(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let mut cluster = None;
    let mut gear = false;
    // Before this frame's clicks, so the click that opens the tools window isn't taken for one
    // outside it that closes it.
    let was_open = app.hotbar.picker_open;
    egui::Panel::top("classic_toolbar")
        .exact_size(HEIGHT)
        .frame({
            let look = super::look::Look::of(&t);
            egui::Frame::NONE.fill(look.bar).inner_margin(egui::Margin::symmetric(8, 0)).stroke(Stroke::new(1.0, look.divider))
        })
        .show(ui, |ui| {
            // Under the buttons, so a right-click on the bar between them offers its menu.
            let background = ui.interact(ui.max_rect(), ui.scope_id().with("classic-toolbar-menu"), Sense::click());
            // A narrow window (down to the smallest it may be, at any scale) scrolls the row
            // sideways, so no button is out of reach.
            let row = egui::ScrollArea::horizontal()
                .id_salt("classic-toolbar-scroll")
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
                .auto_shrink([false, false]);
            row.show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    command_button(ui, app, "save", tl!("Save ({key})"), "file.save", may_save(app));
                    command_button(ui, app, "printer", tl!("Print ({key})"), "print.dialog", true);
                    command_button(ui, app, "search", tl!("Find ({key})"), "edit.find", true);
                    divider(ui, &t);
                    page_controls(app, ui, &t);
                    divider(ui, &t);
                    if icons::button(ui, "mouse-pointer-2", BUTTON, app.quick_tool == QuickTool::Select, tl!("Select (V)")).clicked() {
                        app.quick_tool = QuickTool::Select;
                    }
                    if icons::button(ui, "hand", BUTTON, app.quick_tool == QuickTool::Hand, tl!("Hand (H)")).clicked() {
                        app.quick_tool = QuickTool::Hand;
                    }
                    divider(ui, &t);
                    zoom_controls(app, ui, &t);
                    // Read mode keeps every tool down (`enter_mode`): no quick tools then.
                    if !app.hotbar_hidden() {
                        divider(ui, &t);
                        let start = ui.cursor().left();
                        gear = quick_tools(app, ui, &t);
                        let end = ui.min_rect().right();
                        cluster = Some(Rect::from_x_y_ranges(start..=end.max(start), ui.max_rect().y_range()));
                        crate::hotbar::active_tool_controls(ui, app, &t, false);
                    }
                })
            });
            background.context_menu(|ui| gear |= toolbar_menu(app, ui));
        });
    // The Hotbar tools window, for the quick tools here.
    if let Some(anchor) = cluster {
        let mut bar = std::mem::take(&mut app.hotbar);
        let open = bar.picker_open || gear;
        crate::hotbar::picker(ui.ctx(), &mut bar, &t, anchor, (was_open, gear, open), true);
        app.hotbar = bar;
    }
}

/// Previous page, next page and the page box "x / n".
fn page_controls(app: &mut PdfCraftApp, ui: &mut egui::Ui, t: &Tokens) {
    let Some((index, id)) = app.active_ids() else { return };
    let Some(doc) = app.session.get(id) else { return };
    let labels: Vec<String> = doc.info.pages.iter().map(|p| p.label.clone()).collect();
    let count = labels.len();
    let Some(view) = app.views.get_mut(index) else { return };
    let at_start = view.current == 0;
    let at_end = view.current + 1 >= count;
    let tip = crate::commands::key_tip(ui.ctx(), tl!("Previous page ({key})"), crate::commands::PAGE_PREV);
    if ui.add_enabled_ui(!at_start, |ui| icons::button(ui, "chevron-up", BUTTON, false, &tip)).inner.clicked() {
        view.step_page(false);
    }
    let tip = crate::commands::key_tip(ui.ctx(), tl!("Next page ({key})"), crate::commands::PAGE_NEXT);
    if ui.add_enabled_ui(!at_end, |ui| icons::button(ui, "chevron-down", BUTTON, false, &tip)).inner.clicked() {
        view.step_page(true);
    }
    ui.add_space(4.0);
    crate::chrome::page_field(ui, t, view, &labels, PAGE_FIELD);
    let of = format!("/ {count}");
    ui.label(egui::RichText::new(of).font(theme::regular(12.5)).color(t.text_muted));
}

/// Zoom out, zoom in, the zoom box with its presets, the fit choices and Read mode.
fn zoom_controls(app: &mut PdfCraftApp, ui: &mut egui::Ui, t: &Tokens) {
    let read = app.mode == Mode::Read;
    let Some(view) = app.active.and_then(|i| app.views.get_mut(i)) else { return };
    let tip = crate::commands::key_tip(ui.ctx(), tl!("Zoom out ({key})"), crate::commands::ZOOM_OUT);
    if icons::button(ui, "zoom-out", BUTTON, false, &tip).clicked() {
        view.zoom_step(false);
    }
    let tip = crate::commands::key_tip(ui.ctx(), tl!("Zoom in ({key})"), crate::commands::ZOOM_IN);
    if icons::button(ui, "zoom-in", BUTTON, false, &tip).clicked() {
        view.zoom_step(true);
    }
    ui.add_space(2.0);
    crate::chrome::zoom_field(ui, t, view, ZOOM_FIELD);
    let presets = icons::button(ui, "chevron-down", 20.0, false, tl!("Zoom"));
    egui::Popup::menu(&presets).show(|ui| {
        ui.set_min_width(170.0);
        for &zoom in ZOOM_PRESETS {
            let on = (view.zoom - zoom).abs() < 0.005;
            if ui.add(egui::Button::selectable(on, format!("{:.0}%", zoom * 100.0))).clicked() {
                view.set_zoom(zoom);
            }
        }
        ui.separator();
        fit_choices(ui, view);
    });
    let fit_icon = if view.fit == Fit::Width { "maximize" } else { "maximize-2" };
    let fit = icons::button(ui, fit_icon, BUTTON, false, tl!("Toggle fit page / fit width"));
    egui::Popup::menu(&fit).show(|ui| {
        ui.set_min_width(170.0);
        fit_choices(ui, view);
    });
    let tip = crate::commands::command_tip(ui.ctx(), tl!("Read mode ({key})"), "view.read_mode");
    if icons::button(ui, "book-open", BUTTON, read, &tip).clicked() {
        app.run_command("view.read_mode");
    }
}

/// Fit `fit` as View ▸ Zoom does: the zoom change keeps the reading position, except that fitting
/// the height brings the current page's top into view.
pub(crate) fn set_fit(view: &mut DocView, fit: Fit) {
    view.fit = fit;
    if fit == Fit::Height {
        view.goto = Some((view.current, 0.0));
    }
}

/// Fit the page, the width or the height to the window, as View ▸ Zoom does.
fn fit_choices(ui: &mut egui::Ui, view: &mut DocView) {
    for (fit, label) in [(Fit::Page, "Zoom to page level"), (Fit::Width, "Fit to width"), (Fit::Height, "Fit to height")] {
        if ui.add(egui::Button::selectable(view.fit == fit, tl!(label))).clicked() {
            set_fit(view, fit);
        }
    }
}

/// The quick tools: Comment, Highlight and Draw, Fill & Sign, the tools added in the Hotbar tools
/// window, and its gear. Returns whether the gear was clicked.
fn quick_tools(app: &mut PdfCraftApp, ui: &mut egui::Ui, t: &Tokens) -> bool {
    let align = egui::RectAlign::BOTTOM_START;
    crate::hotbar::comment_group_buttons(ui, app, BUTTON, align, t);
    crate::hotbar::fill_sign_button(ui, app, BUTTON, align, t);
    let tools = app.hotbar.tools.clone();
    let (mut run, mut remove) = (None, None);
    if !tools.is_empty() {
        divider(ui, t);
        crate::hotbar::tool_buttons(ui, app, &tools, BUTTON, &mut run, &mut remove);
    }
    let mut open = app.hotbar.picker_open;
    let gear = crate::hotbar::settings_button(ui, BUTTON, &mut open);
    app.hotbar.picker_open = open;
    if let Some(index) = remove
        && index < app.hotbar.tools.len()
    {
        app.hotbar.tools.remove(index);
    }
    if let Some(id) = run {
        app.execute(id);
    }
    gear
}

/// The toolbar's right-click menu: customise the quick tools, hide the toolbars (F8), and bring
/// back a menu bar hidden with F9. Returns whether the quick tools window was asked for.
fn toolbar_menu(app: &mut PdfCraftApp, ui: &mut egui::Ui) -> bool {
    ui.set_min_width(220.0);
    let mut customize = false;
    // Read mode puts the quick tools away, and their window with them.
    if ui.add_enabled(!app.hotbar_hidden(), egui::Button::new(tl!("Customize quick tools…"))).clicked() {
        app.hotbar.picker_open = true;
        customize = true;
        ui.close();
    }
    let toggle = crate::viewer_prefs::TOGGLE;
    let may_hide = pdfcraft_engine::commands::command(toggle).is_some_and(|spec| app.command_enabled(spec));
    let hide = crate::commands::command_tip(ui.ctx(), tl!("Hide toolbars ({key})"), toggle);
    if ui.add_enabled(may_hide, egui::Button::new(hide)).clicked() {
        app.run_command(toggle);
        ui.close();
    }
    if app.classic_menu_hidden {
        let show = crate::commands::command_tip(ui.ctx(), tl!("Show menu bar ({key})"), "view.menu_bar");
        if ui.button(show).clicked() {
            app.execute("view.menu_bar");
            ui.close();
        }
    }
    customize
}
