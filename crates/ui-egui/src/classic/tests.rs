use std::collections::BTreeSet;

use craft_menu::Target;
use pdfcraft_engine::catalog::TOOL_GROUPS;
use pdfcraft_engine::commands::{self, COMMANDS};

use super::*;

const PDF: &[u8] = include_bytes!("../../tests/data/form.pdf");

fn app(layout: UiLayout) -> PdfCraftApp {
    let mut app = PdfCraftApp::new();
    app.set_option("language", "en").unwrap();
    app.set_ui_layout(layout);
    app.open_bytes("a.pdf", None, PDF.to_vec()).unwrap();
    app
}

/// The registry commands the menus list in `app`'s arrangement.
fn menu_commands(app: &PdfCraftApp) -> BTreeSet<String> {
    let ctx = egui::Context::default();
    let bar = craft_menu::layout(&app.menu_bar(&ctx), Target::Linux, &crate::menus::layout_options()).bar;
    bar.items().iter().map(|it| it.command.id.clone()).filter(|id| commands::command(id).is_some()).collect()
}

/// Every command the All tools catalog runs: the Werkzeuge tab in Klassisch, the Tools pane and
/// expanded view in Modern.
fn catalog_commands() -> BTreeSet<String> {
    TOOL_GROUPS
        .iter()
        .flat_map(|g| g.sections)
        .flat_map(|s| s.items)
        .flat_map(|i| std::iter::once(i.command).chain(i.actions.iter().copied()))
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_new_installation_and_one_without_a_stored_layout_start_classic() {
    assert_eq!(UiLayout::default(), UiLayout::Classic);
    let mut fresh = PdfCraftApp::installed();
    assert!(fresh.classic(), "a first start is Klassisch");
    // Settings from before Klassisch existed: no layout stored, so the switch happens once.
    fresh.restore(r#"{"theme":"light"}"#);
    assert!(fresh.classic());
    let saved: serde_json::Value = serde_json::from_str(&fresh.persist()).unwrap();
    assert_eq!(saved["layout"], "classic", "the choice is stored from then on");
    // A stored Modern stays Modern on every later start.
    let mut later = PdfCraftApp::installed();
    later.restore(r#"{"layout":"modern"}"#);
    assert!(!later.classic());
    // Nonsense keeps the default.
    let mut odd = PdfCraftApp::installed();
    odd.restore(r#"{"layout":"tiled"}"#);
    assert!(odd.classic());
}

#[test]
fn the_menu_bar_hidden_by_f9_is_remembered() {
    let mut app = PdfCraftApp::installed();
    app.execute("view.menu_bar");
    assert!(app.classic_menu_hidden);
    let mut next = PdfCraftApp::installed();
    next.restore(&app.persist());
    assert!(next.classic_menu_hidden);
    // Modern has no menu bar of its own to hide.
    let mut modern = PdfCraftApp::new();
    assert!(!modern.execute("view.menu_bar"));
    assert!(!modern.classic_menu_hidden);
}

#[test]
fn the_control_channel_sets_the_layout_and_refuses_nonsense() {
    let mut app = PdfCraftApp::new();
    app.set_option("ui-layout", "classic").unwrap();
    assert!(app.classic());
    app.set_option("ui-layout", "modern").unwrap();
    assert!(!app.classic());
    let error = app.set_option("ui-layout", "tiled").unwrap_err();
    assert!(error.contains("classic or modern"), "{error}");
    app.set_option("menu-bar", "hidden").unwrap();
    assert!(app.classic_menu_hidden);
    assert!(app.set_option("menu-bar", "maybe").is_err());
}

#[test]
fn classic_has_five_menus_with_signing_under_edit() {
    crate::i18n::set_current(crate::i18n::Lang::EN);
    let ctx = egui::Context::default();
    let classic = app(UiLayout::Classic);
    let titles: Vec<String> = classic.menu_bar(&ctx).menus.iter().map(|m| m.title.clone()).collect();
    assert_eq!(titles, ["File", "Edit", "View", "Window", "Help"]);
    let modern = app(UiLayout::Modern);
    let titles: Vec<String> = modern.menu_bar(&ctx).menus.iter().map(|m| m.title.clone()).collect();
    assert_eq!(titles, ["File", "Edit", "View", "Sign", "Window", "Help"], "Modern keeps its menus");
    // Everything the Sign menu held is in Klassisch's menus.
    let (c, m) = (menu_commands(&classic), menu_commands(&modern));
    let missing: Vec<&String> = m.difference(&c).collect();
    assert!(missing.is_empty(), "Modern's menu commands missing from Klassisch's: {missing:?}");
    assert!(c.contains("view.menu_bar"), "F9 is listed in Klassisch's View menu");
}

#[test]
fn the_view_menu_switches_the_layout_both_ways() {
    let ctx = egui::Context::default();
    let mut app = app(UiLayout::Modern);
    let to = |layout: UiLayout| craft_menu::CommandRef::with_params(crate::menus::LAYOUT, serde_json::json!({ "layout": layout.name() }));
    assert_eq!(app.menu_state(&ctx, &to(UiLayout::Modern)).checked, Some(true));
    app.run_menu_command(&ctx, &to(UiLayout::Classic));
    assert!(app.classic());
    assert_eq!(app.menu_state(&ctx, &to(UiLayout::Classic)).checked, Some(true));
    app.run_menu_command(&ctx, &to(UiLayout::Modern));
    assert!(!app.classic());
}

/// No function becomes unreachable: every registry command Modern offers through its menus, mode
/// bar, Tools pane, rail or quick-action bar, Klassisch offers through its menus, toolbar, tool
/// pane or Werkzeuge tab. Keyboard shortcuts are the same in both and not counted.
#[test]
fn every_modern_command_is_reachable_in_classic() {
    let mut modern_app = app(UiLayout::Modern);
    // A custom quick tool goes with the bar into Klassisch's toolbar.
    modern_app.hotbar.tools = vec!["page.rotate".to_owned()];
    let mut classic_app = app(UiLayout::Classic);
    classic_app.hotbar.tools = modern_app.hotbar.tools.clone();

    let mut modern = menu_commands(&modern_app);
    modern.extend(catalog_commands());
    modern.extend(crate::hotbar::reachable_commands(&modern_app).into_iter().map(str::to_owned));
    // The mode bar: Print, Save, Document properties and the command search.
    modern.extend(["print.dialog", "file.save", "file.properties", "view.palette"].map(str::to_owned));
    // The rail's history buttons.
    modern.extend(["view.previous_view", "view.next_view"].map(str::to_owned));

    let mut classic = menu_commands(&classic_app);
    classic.extend(catalog_commands());
    classic.extend(toolbar::reachable_commands(&classic_app).into_iter().map(str::to_owned));

    let registry: BTreeSet<&str> = COMMANDS.iter().map(|c| c.id).collect();
    let missing: Vec<&String> = modern.iter().filter(|id| registry.contains(id.as_str()) && !classic.contains(*id)).collect();
    assert!(missing.is_empty(), "reachable in Modern but not in Klassisch: {missing:?}");
    // Every side panel the rail opens, Klassisch opens from View ▸ Side panels (and the
    // navigation strip holds the ones for finding one's way).
    let ctx = egui::Context::default();
    let panels = |app: &PdfCraftApp| {
        let bar = craft_menu::layout(&app.menu_bar(&ctx), Target::Linux, &crate::menus::layout_options()).bar;
        bar.items().iter().filter(|it| it.command.id == crate::menus::PANEL).map(|it| it.command.key()).collect::<BTreeSet<_>>()
    };
    assert_eq!(panels(&classic_app), panels(&modern_app));
}

#[test]
fn the_default_pane_tools_are_catalog_groups_in_order() {
    let ids: Vec<&str> = PANE_TOOLS.iter().map(|id| pdfcraft_engine::catalog::group(id).map_or("", |g| g.id)).collect();
    assert_eq!(ids, PANE_TOOLS, "every default entry is a catalog group");
}

#[test]
fn closing_a_tool_returns_to_the_plain_view() {
    let mut app = app(UiLayout::Classic);
    app.select_tool("organize");
    assert!(app.views[0].organize);
    assert_eq!(app.classic_open_tool().map(|g| g.id), Some("organize"));
    app.close_classic_tool();
    assert_eq!(app.left, LeftPanel::AllTools);
    assert!(!app.views[0].organize, "the page grid closes with its tool");
    assert!(app.classic_open_tool().is_none());

    app.select_tool("comment");
    app.execute("comment.highlight");
    assert!(matches!(app.quick_tool, QuickTool::Comment(_)));
    app.close_classic_tool();
    assert_eq!(app.quick_tool, QuickTool::Select, "the tool's own pointer tool is put down");

    app.select_tool("edit");
    assert_eq!(app.quick_tool, QuickTool::EditText);
    app.close_classic_tool();
    assert_eq!(app.quick_tool, QuickTool::Select);
}

#[test]
fn choosing_another_tool_puts_the_open_ones_pointer_down() {
    let mut app = app(UiLayout::Classic);
    app.select_tool("comment");
    app.execute("comment.highlight");
    assert!(matches!(app.quick_tool, QuickTool::Comment(_)));
    app.select_tool("export");
    assert_eq!(app.classic_open_tool().map(|g| g.id), Some("export"));
    assert_eq!(app.quick_tool, QuickTool::Select, "no highlighting left in hand under Export's row");
    // A quick tool picked in the toolbar with no tool open is put down too.
    app.close_classic_tool();
    app.execute("comment.highlight");
    app.select_tool("export");
    assert_eq!(app.quick_tool, QuickTool::Select, "the toolbar's highlighter is put down");
    // Choosing the open tool again keeps what it holds.
    app.select_tool("comment");
    app.execute("comment.highlight");
    app.select_tool("comment");
    assert!(matches!(app.quick_tool, QuickTool::Comment(_)));
}

#[test]
fn save_is_offered_while_an_edit_is_in_progress() {
    // A file on disk, unchanged (the path is only a name here: nothing is read or written).
    let mut app = PdfCraftApp::new();
    app.set_ui_layout(UiLayout::Classic);
    app.open_bytes("a.pdf", Some("/nowhere/a.pdf".into()), PDF.to_vec()).unwrap();
    assert!(!toolbar::may_save(&app), "nothing to save yet");
    // Typed into a field, not committed yet: the document itself isn't changed.
    app.views[0].pending_edit =
        Some(pdfcraft_engine::Edit::SetFieldValue { name: "name".into(), value: pdfcraft_engine::FieldValue::Text("typed".into()) });
    assert!(!app.session.get(app.views[0].id).unwrap().dirty);
    assert!(toolbar::may_save(&app));
    // A document with no file yet (here: opened from bytes) can always be put on disk.
    let mut unsaved = PdfCraftApp::new();
    unsaved.set_ui_layout(UiLayout::Classic);
    unsaved.open_bytes("report.pdf", None, PDF.to_vec()).unwrap();
    assert!(toolbar::may_save(&unsaved));
}

#[test]
fn the_tool_row_follows_the_page_grid_however_it_opens_and_closes() {
    let mut app = app(UiLayout::Classic);
    app.execute("page.organize");
    assert_eq!(app.classic_open_tool().map(|g| g.id), Some("organize"), "View ▸ Organize pages shows the row");
    app.execute("page.organize");
    assert!(app.classic_open_tool().is_none());
}

#[test]
fn the_toolbar_fit_choices_keep_the_reading_position_as_the_view_menu_does() {
    let mut app = app(UiLayout::Classic);
    let view = &mut app.views[0];
    toolbar::set_fit(view, crate::canvas::Fit::Width);
    assert_eq!(view.goto, None, "fit width keeps the place on the page");
    toolbar::set_fit(view, crate::canvas::Fit::Page);
    assert_eq!(view.goto, None);
    toolbar::set_fit(view, crate::canvas::Fit::Height);
    assert!(view.goto.is_some(), "fit height shows the page's top, as View ▸ Zoom does");
}

#[test]
fn space_let_go_after_closing_a_tool_gives_back_select() {
    let mut app = app(UiLayout::Classic);
    app.select_tool("comment");
    app.execute("comment.highlight");
    // Space held: the hand, with the highlighter waiting to come back.
    let highlighter = app.quick_tool;
    app.space_hand = Some(highlighter);
    app.quick_tool = QuickTool::Hand;
    app.close_classic_tool();
    assert_eq!(app.space_hand, Some(QuickTool::Select), "letting go of Space won't bring the highlighter back");
}

#[test]
fn klassischs_file_close_shows_ctrl_f4() {
    let ctx = egui::Context::default();
    let close = |app: &PdfCraftApp| {
        let bar = craft_menu::layout(&app.menu_bar(&ctx), Target::Linux, &crate::menus::layout_options()).bar;
        bar.items().iter().find(|it| it.command.id == "file.close").and_then(|it| it.shortcut)
    };
    let f4 = crate::menus::chord(commands::Shortcut::cmd("F4"));
    assert!(f4.is_some());
    assert_eq!(close(&app(UiLayout::Classic)), f4, "Ctrl+F4, as Windows programs show it");
    assert_ne!(close(&app(UiLayout::Modern)), f4, "Modern keeps Ctrl+W");
}
