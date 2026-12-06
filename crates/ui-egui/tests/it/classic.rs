//! Klassisch, the arrangement long-time users of classic desktop editors know: menu row, tabs with
//! Start and Werkzeuge, one toolbar, a tool row with Close, navigation left, tools right.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use pdfcraft_ui_egui::PdfCraftApp;

const WIDTH: f32 = 1400.0;

fn pages(count: usize) -> Vec<u8> {
    crate::support::fixtures::pdf_pages(count)
}

fn harness(layout: &'static str, setup: impl FnOnce(&mut PdfCraftApp) + 'static) -> Harness<'static, PdfCraftApp> {
    let mut h = Harness::builder().with_size(egui::vec2(WIDTH, 900.0)).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.set_option("ui-layout", layout).unwrap();
        app.open_bytes("doc.pdf", None, pages(5)).unwrap();
        setup(&mut app);
        app
    });
    h.run_steps(6);
    h
}

fn has_button(h: &Harness<'static, PdfCraftApp>, label: &str) -> bool {
    h.query_by_role_and_label(Role::Button, label).is_some()
}

#[test]
fn classic_draws_its_bars_and_no_modern_chrome() {
    let h = harness("classic", |_| {});
    // The menu row, the Start and Werkzeuge tabs.
    for title in ["File", "Edit", "View", "Window", "Help"] {
        assert!(h.query_by_label(title).is_some(), "the {title} menu shows");
    }
    assert!(h.query_by_label("Sign").is_none(), "signing is under Edit, not a menu of its own");
    assert!(h.query_by_role_and_label(Role::Tab, "Home").is_some(), "Start is a tab");
    assert!(h.query_by_role_and_label(Role::Tab, "Tools").is_some(), "Werkzeuge is a tab");
    // The toolbar: page box, zoom box, Select and Hand, Save greyed while nothing changed.
    assert!(h.query_by_label("Current page").is_some());
    assert!(h.query_all_by_label("Zoom").count() >= 1, "the zoom box and its presets");
    assert!(has_button(&h, "Select (V)") && has_button(&h, "Hand (H)"));
    // The right tool pane, expanded, with its default tools and More tools.
    for tool in ["Create a PDF", "Combine files", "Organize pages", "Add comments", "Fill & Sign", "Add a stamp", "More tools"] {
        assert!(has_button(&h, tool), "{tool} is in the tool pane");
    }
    // No mode bar, no rail page cluster, no floating bar.
    assert!(h.query_by_label("Find tools and commands").is_none(), "the mode bar's search is not drawn");
    assert!(h.query_by_label("Drag hotbar").is_none(), "the floating quick-action bar is not drawn");
    assert!(!has_button(&h, "Dock navigation rail on Left"), "the rail is not drawn");
}

#[test]
fn modern_keeps_its_own_chrome() {
    let h = harness("modern", |_| {});
    assert!(h.query_by_label("Find tools and commands").is_some(), "the mode bar shows");
    assert!(h.query_by_label("Sign").is_some(), "Modern keeps its Sign menu");
    assert!(h.query_by_role_and_label(Role::Tab, "Tools").is_none(), "no Werkzeuge tab");
    assert!(!has_button(&h, "More tools"));
}

#[test]
fn a_tool_opens_its_row_and_close_returns_to_the_plain_view() {
    let mut h = harness("classic", |_| {});
    h.get_by_role_and_label(Role::Button, "Add comments").click();
    h.run_steps(3);
    assert_eq!(h.state().left, pdfcraft_ui_egui::LeftPanel::Tool("comment"));
    // The row: the tool's commands, and Close at its end.
    assert!(h.query_by_role_and_label(Role::Button, "Close").is_some(), "the tool row has Close");
    let close = h.get_by_role_and_label(Role::Button, "Close").rect();
    // Highlight text is in the row (beside Close) and in the tool's panel in the pane.
    let highlight = h
        .query_all_by_role_and_label(Role::Button, "Highlight text")
        .map(|n| n.rect())
        .find(|r| (r.center().y - close.center().y).abs() < 2.0)
        .expect("Highlight text is in the tool row");
    assert!(highlight.right() < close.left(), "the commands are before Close: {highlight:?} {close:?}");
    h.get_by_role_and_label(Role::Button, "Close").click();
    h.run_steps(3);
    assert_eq!(h.state().left, pdfcraft_ui_egui::LeftPanel::AllTools);
    assert!(h.query_by_role_and_label(Role::Button, "Close").is_none(), "the row is gone");
}

#[test]
fn escape_on_the_page_closes_the_open_tool() {
    let mut h = harness("classic", |app| app.set_option("tool", "organize").unwrap());
    assert!(h.state().views[0].organize);
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert_eq!(h.state().left, pdfcraft_ui_egui::LeftPanel::AllTools);
    assert!(!h.state().views[0].organize, "the page grid closes with the tool");
}

#[test]
fn the_navigation_strip_opens_panels_at_the_left() {
    let mut h = harness("classic", |app| app.set_option("panel", "none").unwrap());
    let strip = h.get_by_role_and_label(Role::Button, "Bookmarks").rect();
    assert!(strip.left() < 48.0, "the strip is at the window's left edge: {strip:?}");
    h.get_by_role_and_label(Role::Button, "Bookmarks").click();
    h.run_steps(3);
    assert_eq!(h.state().right, Some(pdfcraft_ui_egui::RightPanel::Bookmarks));
    let panel = h.get_by_label("This document has no bookmarks.").rect();
    assert!(panel.left() > strip.right() && panel.right() < WIDTH / 2.0, "the panel opens beside the strip: {panel:?}");
    // F4 closes it again, as in Modern.
    h.key_press(egui::Key::F4);
    h.run_steps(3);
    assert_eq!(h.state().right, None);
}

#[test]
fn shift_f4_collapses_the_tool_pane_to_its_strip() {
    let mut h = harness("classic", |_| {});
    assert!(has_button(&h, "More tools"));
    h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::F4);
    h.run_steps(3);
    assert!(!h.state().left_open);
    assert!(!has_button(&h, "More tools"), "the list is put away");
    let comments = h.get_by_role_and_label(Role::Button, "Add comments").rect();
    assert!(comments.right() > WIDTH - 2.0 - 46.0 && comments.width() < 40.0, "an icon in the strip at the right edge: {comments:?}");
    // An icon opens its tool and the pane with its panel.
    h.get_by_role_and_label(Role::Button, "Add comments").click();
    h.run_steps(3);
    assert!(h.state().left_open);
    assert_eq!(h.state().left, pdfcraft_ui_egui::LeftPanel::Tool("comment"));
}

#[test]
fn f9_hides_and_shows_the_menu_row() {
    let mut h = harness("classic", |_| {});
    assert!(h.query_by_label("File").is_some());
    h.key_press(egui::Key::F9);
    h.run_steps(3);
    assert!(h.state().classic_menu_hidden);
    assert!(h.query_by_label("File").is_none(), "the menus are hidden");
    h.key_press(egui::Key::F9);
    h.run_steps(3);
    assert!(h.query_by_label("File").is_some(), "and back");
}

#[test]
fn the_page_box_jumps_on_enter() {
    let mut h = harness("classic", |_| {});
    h.get_by_label("Current page").click();
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.get_by_label("Current page").type_text("4");
    h.key_press(egui::Key::Enter);
    h.run_steps(4);
    assert_eq!(h.state().views[0].current, 3);
}

#[test]
fn the_werkzeuge_tab_covers_the_document_until_its_tab_is_chosen() {
    let mut h = harness("classic", |_| {});
    h.get_by_role_and_label(Role::Tab, "Tools").click();
    h.run_steps(3);
    assert!(h.state().all_tools_full);
    assert!(h.query_by_label("Current page").is_none(), "no document toolbar over the Werkzeuge tab");
    h.get_by_label("doc.pdf").click();
    h.run_steps(3);
    assert!(!h.state().all_tools_full, "the document's tab brings it back");
}

#[test]
fn the_layout_switches_live_through_the_control_option() {
    let mut h = harness("classic", |_| {});
    h.state_mut().set_option("ui-layout", "modern").unwrap();
    h.run_steps(4);
    assert!(h.query_by_label("Find tools and commands").is_some());
    h.state_mut().set_option("ui-layout", "classic").unwrap();
    h.run_steps(4);
    assert!(h.query_by_label("Find tools and commands").is_none());
    assert!(h.query_by_label("Current page").is_some());
}

#[test]
fn a_tool_chosen_on_the_werkzeuge_tab_without_a_document_shows_its_panel() {
    let mut h = Harness::builder().with_size(egui::vec2(WIDTH, 900.0)).build_eframe(|_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.set_option("ui-layout", "classic").unwrap();
        app
    });
    h.run_steps(4);
    h.get_by_role_and_label(Role::Tab, "Tools").click();
    h.run_steps(3);
    h.get_by_label("Scan & OCR").click();
    h.run_steps(3);
    assert!(!h.state().all_tools_full);
    assert_eq!(h.state().left, pdfcraft_ui_egui::LeftPanel::Tool("scan"));
    // Its panel is in the pane, where its entries ask for the file to work on.
    assert!(h.query_by_label("Back to all tools").is_some(), "the tool's panel shows on Home");
}

#[test]
fn the_toolbar_gear_opens_the_quick_tools_window_without_docking_choices() {
    let mut h = harness("classic", |_| {});
    h.get_by_role_and_label(Role::Button, "Hotbar settings").click();
    h.run_steps(3);
    assert!(h.query_by_label("Add Tools to Hotbar").is_some(), "the tools window opens");
    assert!(h.query_by_label("Stick to a side:").is_none(), "no docking in Klassisch");
    // A tool added there joins the toolbar.
    h.state_mut().set_option("hotbar-tools", "page.rotate").unwrap();
    h.run_steps(3);
    let rotate = pdfcraft_engine::commands::command("page.rotate").unwrap().label;
    let button = h.get_by_role_and_label(Role::Button, rotate).rect();
    let save = h.get_by_role_and_label(Role::Button, "Select (V)").rect();
    assert!((button.center().y - save.center().y).abs() < 2.0, "in the toolbar row: {button:?}");
}

#[test]
fn read_mode_hides_the_tool_row() {
    let mut h = harness("classic", |app| app.set_option("tool", "comment").unwrap());
    // The row's Close is the one beside Select's row, just under the toolbar.
    let toolbar = h.get_by_role_and_label(Role::Button, "Select (V)").rect();
    let in_row = |h: &Harness<'static, PdfCraftApp>| {
        h.query_all_by_role_and_label(Role::Button, "Close").any(|n| {
            let r = n.rect();
            r.center().y > toolbar.bottom() && r.center().y < toolbar.bottom() + 50.0
        })
    };
    assert!(in_row(&h), "the tool row shows");
    h.state_mut().execute("view.read_mode");
    h.run_steps(4);
    assert!(!in_row(&h), "no tool row while reading");
}

#[test]
fn customize_quick_tools_in_the_toolbar_menu_keeps_the_window_open() {
    let mut h = harness("classic", |_| {});
    // Right-click the bar between its buttons.
    let select = h.get_by_role_and_label(Role::Button, "Select (V)").rect();
    let at = egui::pos2(WIDTH - 60.0, select.center().y);
    h.hover_at(at);
    h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed: true, modifiers: Default::default() });
    h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed: false, modifiers: Default::default() });
    h.run_steps(3);
    h.get_by_label("Customize quick tools…").click();
    h.run_steps(4);
    assert!(h.query_by_label("Add Tools to Hotbar").is_some(), "the click that opens it does not close it");
}

#[test]
fn a_narrow_window_scrolls_the_toolbar_to_its_last_button() {
    let mut h = Harness::builder().with_size(egui::vec2(480.0, 600.0)).build_eframe(|_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.set_option("ui-layout", "classic").unwrap();
        app.open_bytes("doc.pdf", None, pages(3)).unwrap();
        app
    });
    h.run_steps(6);
    let gear = h.get_by_role_and_label(Role::Button, "Hotbar settings").rect();
    assert!(gear.right() > 480.0, "the row is wider than the window: {gear:?}");
    let save = h.get_by_role_and_label(Role::Button, "Select (V)").rect();
    h.hover_at(save.center());
    for _ in 0..10 {
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(-200.0, 0.0),
            modifiers: Default::default(),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
        });
        h.run_steps(2);
    }
    h.run_steps(4);
    let gear = h.get_by_role_and_label(Role::Button, "Hotbar settings").rect();
    assert!(gear.right() <= 480.0, "scrolled into reach: {gear:?}");
}

#[test]
fn escape_in_read_mode_keeps_reading() {
    let mut h = harness("classic", |app| app.set_option("tool", "comment").unwrap());
    h.state_mut().execute("view.read_mode");
    h.run_steps(3);
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert_eq!(h.state().mode, pdfcraft_ui_egui::Mode::Read, "Esc doesn't close the hidden tool and leave Read");
}

#[test]
fn a_low_window_scrolls_the_collapsed_tool_strip() {
    let mut h = Harness::builder().with_size(egui::vec2(900.0, 520.0)).build_eframe(|_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.set_option("ui-layout", "classic").unwrap();
        app.set_option("ui-scale", "125").unwrap();
        app.open_bytes("doc.pdf", None, pages(3)).unwrap();
        app.set_option("left", "closed").unwrap();
        app
    });
    h.run_steps(6);
    let low = |h: &Harness<'static, PdfCraftApp>| h.get_by_role_and_label(Role::Button, "Add a stamp").rect();
    let height = h.ctx.content_rect().height();
    assert!(low(&h).bottom() > height, "the last icon starts below the window: {:?} {height}", low(&h));
    let first = h.get_by_role_and_label(Role::Button, "Create a PDF").rect();
    h.hover_at(first.center());
    for _ in 0..10 {
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -200.0),
            modifiers: Default::default(),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
        });
        h.run_steps(2);
    }
    h.run_steps(4);
    assert!(low(&h).bottom() <= height, "scrolled into reach: {:?} {height}", low(&h));
}

#[test]
fn the_combine_files_tab_comes_back_from_the_werkzeuge_tab() {
    let mut h = harness("classic", |app| {
        app.active = None;
        app.open_combine_tab();
    });
    h.get_by_role_and_label(Role::Tab, "Tools").click();
    h.run_steps(3);
    assert!(h.state().all_tools_full);
    h.get_by_role_and_label(Role::Tab, "Combine files").click();
    h.run_steps(3);
    assert!(!h.state().all_tools_full, "the Combine files tab shows again");
}

#[test]
fn a_tool_chosen_on_the_werkzeuge_tab_over_combine_files_shows_its_panel() {
    let mut h = harness("classic", |app| {
        app.active = None;
        app.open_combine_tab();
    });
    h.get_by_role_and_label(Role::Tab, "Tools").click();
    h.run_steps(3);
    h.get_by_label("Scan & OCR").click();
    h.run_steps(3);
    assert!(h.query_by_label("Back to all tools").is_some(), "the tool's panel shows");
}

#[test]
fn the_werkzeuge_tab_shows_over_a_document_that_hides_the_window_ui() {
    let mut h = harness("classic", |_| {});
    let i = h.state().active.unwrap();
    h.state_mut().views[i].interface.hidden.window_ui = true;
    h.get_by_role_and_label(Role::Tab, "Tools").click();
    h.run_steps(3);
    assert!(h.query_by_label("All tools").is_some(), "the catalog shows, not the document");
}

#[test]
fn the_tool_row_closes_with_the_page_grid_while_the_pane_is_collapsed() {
    let mut h = harness("classic", |app| {
        app.set_option("tool", "organize").unwrap();
        app.set_option("left", "closed").unwrap();
    });
    let i = h.state().active.unwrap();
    h.state_mut().views[i].organize = false;
    h.run_steps(3);
    assert_eq!(h.state().left, pdfcraft_ui_egui::LeftPanel::AllTools, "the tool closes with its grid");
}

const COVER_TIP: &str = "Cover sheet: put it behind this page";
const STAMP_TIP: &str = "Stamp: put a signature under this page's text";

fn templates() -> pdfcraft_engine::templates::Templates {
    use pdfcraft_engine::templates::{TemplatePicture, Templates};
    let png = |w: u32, h: u32, rgba: [u8; 4]| {
        let img = craft_image_codecs::Image::from_u8(w, h, craft_image_codecs::ChannelLayout::Rgba, rgba.repeat((w * h) as usize)).unwrap();
        craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &craft_image_codecs::EncodeOptions::default()).unwrap()
    };
    Templates {
        cover: Some(TemplatePicture::new("cover", "cover.png", png(4, 6, [30, 90, 200, 255]))),
        stamps: vec![TemplatePicture::new("Anna Muster", "Anna Muster.png", png(20, 10, [200, 30, 30, 255]))],
    }
}

#[test]
fn the_template_buttons_head_the_tool_pane_expanded_and_collapsed() {
    let mut h = harness("classic", |app| app.templates = templates());
    let more = h.get_by_role_and_label(Role::Button, "More tools").rect();
    // Over an open tool's panel too.
    h.get_by_role_and_label(Role::Button, "Add comments").click();
    h.run_steps(3);
    assert!(h.query_by_label(COVER_TIP).is_some(), "the group stays over a tool's panel");
    h.get_by_role_and_label(Role::Button, "Close").click();
    h.run_steps(3);
    let cover = h.get_by_label(COVER_TIP).rect();
    assert!(
        cover.left() > WIDTH - 320.0 && cover.bottom() < h.get_by_role_and_label(Role::Button, "Create a PDF").rect().top(),
        "at the pane's top: {cover:?}"
    );
    assert!(more.left() > WIDTH - 320.0);
    assert!(h.query_by_label(STAMP_TIP).is_some());
    h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::F4);
    h.run_steps(3);
    let cover = h.get_by_label(COVER_TIP).rect();
    let first = h.get_by_role_and_label(Role::Button, "Create a PDF").rect();
    assert!(cover.right() > WIDTH - 46.0 && cover.bottom() < first.top(), "above the tools in the strip: {cover:?} {first:?}");
    // They act as in Modern: the cover goes behind the page.
    h.get_by_label(COVER_TIP).click();
    h.run_steps(3);
    let s = h.state();
    assert!(s.session.get(s.views[0].id).unwrap().can_undo().is_some(), "the cover sheet was added");
}

#[test]
fn a_build_without_template_pictures_shows_no_template_buttons() {
    let mut h = harness("classic", |app| app.templates = Default::default());
    assert!(h.query_by_label(COVER_TIP).is_none());
    h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::F4);
    h.run_steps(3);
    assert!(h.query_by_label(COVER_TIP).is_none() && h.query_by_label(STAMP_TIP).is_none());
}

#[test]
fn ctrl_tab_and_the_window_menu_leave_the_werkzeuge_tab() {
    let mut h = harness("classic", |_| {});
    h.get_by_role_and_label(Role::Tab, "Tools").click();
    h.run_steps(3);
    h.state_mut().execute("view.next_tab");
    h.run_steps(3);
    assert!(!h.state().all_tools_full, "Ctrl+Tab shows the document");
    h.get_by_role_and_label(Role::Tab, "Tools").click();
    h.run_steps(3);
    let ctx = h.ctx.clone();
    h.state_mut().run_menu_command(&ctx, &craft_menu::CommandRef::with_params("window.document", serde_json::json!({ "index": 0 })));
    h.run_steps(3);
    assert!(!h.state().all_tools_full, "Window ▸ the document shows it");
}

#[test]
fn read_mode_keeps_the_template_buttons() {
    let mut h = harness("classic", |app| app.templates = templates());
    h.state_mut().execute("view.read_mode");
    h.run_steps(3);
    let cover = h.get_by_label(COVER_TIP).rect();
    assert!(cover.right() > WIDTH - 46.0, "in a strip at the right edge: {cover:?}");
    assert!(!has_button(&h, "Add comments"), "the tools stay away");
}

#[test]
fn f9_does_nothing_in_modern() {
    let mut h = harness("modern", |_| {});
    h.key_press(egui::Key::F9);
    h.run_steps(3);
    assert!(!h.state().classic_menu_hidden);
    assert!(h.query_by_label("Open a document first").is_none(), "no notice for a key with nothing to do");
}

#[test]
fn back_to_all_tools_closes_the_tool_as_close_does() {
    let mut h = harness("classic", |_| {});
    h.get_by_role_and_label(Role::Button, "Add comments").click();
    h.run_steps(3);
    h.state_mut().execute("comment.highlight");
    h.run_steps(2);
    h.get_by_label("Back to all tools").click();
    h.run_steps(3);
    assert_eq!(h.state().left, pdfcraft_ui_egui::LeftPanel::AllTools);
    assert_eq!(h.state().quick_tool, pdfcraft_ui_egui::QuickTool::Select, "the highlighter is put down");
}

#[test]
fn preparing_a_form_goes_on_with_the_pane_collapsed() {
    let mut h = harness("classic", |app| app.set_option("tool", "form").unwrap());
    assert!(h.state().is_preparing());
    h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::F4);
    h.run_steps(3);
    assert!(!h.state().left_open);
    assert!(h.state().is_preparing(), "the tool row still shows, so the form is still being prepared");
}

#[test]
fn read_mode_ends_preparing_a_form_with_the_pane_collapsed() {
    let mut h = harness("classic", |app| {
        app.set_option("tool", "form").unwrap();
        app.set_option("left", "closed").unwrap();
    });
    assert!(h.state().is_preparing());
    h.state_mut().execute("view.read_mode");
    h.run_steps(3);
    assert!(!h.state().is_preparing(), "no field editing under Read mode's hidden row");
}

#[test]
fn the_tool_pane_collapses_to_its_strip_on_home_too() {
    let mut h = Harness::builder().with_size(egui::vec2(WIDTH, 900.0)).build_eframe(|_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.set_option("ui-layout", "classic").unwrap();
        app
    });
    h.run_steps(4);
    h.get_by_role_and_label(Role::Tab, "Tools").click();
    h.run_steps(3);
    h.get_by_label("Scan & OCR").click();
    h.run_steps(3);
    h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::F4);
    h.run_steps(3);
    assert!(!h.state().left_open);
    assert!(h.query_by_label("Expand the tools pane (Shift+F4)").is_some(), "the strip stays to expand it again");
}

#[test]
fn customize_quick_tools_is_greyed_in_read_mode() {
    let mut h = harness("classic", |_| {});
    h.state_mut().execute("view.read_mode");
    h.run_steps(3);
    let select = h.get_by_role_and_label(Role::Button, "Select (V)").rect();
    let at = egui::pos2(WIDTH - 60.0, select.center().y);
    h.hover_at(at);
    h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed: true, modifiers: Default::default() });
    h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed: false, modifiers: Default::default() });
    h.run_steps(3);
    assert!(h.get_by_label("Customize quick tools…").accesskit_node().is_disabled(), "nothing to customise while reading");
}

#[test]
fn ctrl_tab_steps_through_start_werkzeuge_and_the_documents_in_order() {
    let mut h = harness("classic", |app| {
        app.open_bytes("second.pdf", None, pages(2)).unwrap();
        app.active = None;
    });
    // Where each step lands: Start, Werkzeuge, then each document, and round again.
    let at = |h: &Harness<'static, PdfCraftApp>| match (h.state().all_tools_full, h.state().active) {
        (true, _) => "tools".to_owned(),
        (false, None) => "start".to_owned(),
        (false, Some(i)) => format!("doc{i}"),
    };
    let mut seen = vec![at(&h)];
    for _ in 0..4 {
        h.state_mut().execute("view.next_tab");
        h.run_steps(2);
        seen.push(at(&h));
    }
    assert_eq!(seen, ["start", "tools", "doc0", "doc1", "start"]);
    let mut back = Vec::new();
    for _ in 0..4 {
        h.state_mut().execute("view.previous_tab");
        h.run_steps(2);
        back.push(at(&h));
    }
    assert_eq!(back, ["doc1", "doc0", "tools", "start"]);
}

#[test]
fn ctrl_tab_from_werkzeuge_steps_the_main_strip_in_split_view() {
    let mut h = harness("classic", |app| {
        app.open_bytes("second.pdf", None, pages(2)).unwrap();
        // The first document moves to the second pane, where it is the active one.
        app.split_tab(0, false);
        app.active = Some(0);
    });
    h.get_by_role_and_label(Role::Tab, "Tools").click();
    h.run_steps(3);
    assert!(h.state().all_tools_full);
    h.state_mut().execute("view.next_tab");
    h.run_steps(3);
    assert!(!h.state().all_tools_full, "Werkzeuge is left");
    assert_eq!(h.state().active, Some(1), "for the main strip's document, the one after Werkzeuge");
}

#[test]
fn edit_a_pdf_stays_at_work_with_the_pane_collapsed() {
    let mut h = harness("classic", |app| {
        app.set_option("tool", "edit").unwrap();
        app.set_option("left", "closed").unwrap();
    });
    // Added text puts the pointer back to Select; the open Edit tool still edits the page.
    h.state_mut().quick_tool = pdfcraft_ui_egui::QuickTool::Select;
    h.run_steps(2);
    assert!(h.state().tool_in_use(pdfcraft_ui_egui::LeftPanel::Tool("edit")), "the row shows, so Edit is at work");
    h.state_mut().execute("view.read_mode");
    h.run_steps(2);
    assert!(!h.state().tool_in_use(pdfcraft_ui_egui::LeftPanel::Tool("edit")), "not under Read mode");
    h.state_mut().execute("view.read_mode");
    h.run_steps(2);
    h.get_by_role_and_label(Role::Tab, "Tools").click();
    h.run_steps(3);
    assert!(!h.state().tool_in_use(pdfcraft_ui_egui::LeftPanel::Tool("edit")), "nor under the Werkzeuge tab (no OCR of a hidden page)");
}

#[test]
fn escape_on_the_werkzeuge_tab_leaves_the_documents_tool_alone() {
    let mut h = harness("classic", |app| app.set_option("tool", "comment").unwrap());
    h.get_by_role_and_label(Role::Tab, "Tools").click();
    h.run_steps(3);
    // Nothing focused in the catalog (its search field gives the keyboard up).
    h.ctx.memory_mut(|m| {
        if let Some(id) = m.focused() {
            m.surrender_focus(id);
        }
    });
    h.run_steps(2);
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert_eq!(h.state().left, pdfcraft_ui_egui::LeftPanel::Tool("comment"), "the hidden document's tool stays open");
}

#[test]
fn full_screen_ends_preparing_a_form_with_the_pane_collapsed() {
    let mut h = harness("classic", |app| {
        app.set_option("tool", "form").unwrap();
        app.set_option("left", "closed").unwrap();
    });
    assert!(h.state().is_preparing());
    h.state_mut().full_screen = true;
    h.run_steps(2);
    assert!(!h.state().is_preparing(), "fields are filled in, not edited, in full screen");
}

#[test]
fn a_document_opened_over_werkzeuge_keeps_organize_pages_open() {
    let mut h = harness("classic", |app| app.set_option("tool", "organize").unwrap());
    h.get_by_role_and_label(Role::Tab, "Tools").click();
    h.run_steps(3);
    h.state_mut().open_bytes("second.pdf", None, pages(2)).unwrap();
    h.run_steps(3);
    let s = h.state();
    assert!(s.views.last().unwrap().organize, "the new document opens in the page grid");
    assert_eq!(s.left, pdfcraft_ui_egui::LeftPanel::Tool("organize"), "the tool stays open");
}

#[test]
fn hiding_the_toolbars_with_the_pane_collapsed_ends_preparing_a_form() {
    let mut h = harness("classic", |app| {
        app.set_option("tool", "form").unwrap();
        app.set_option("left", "closed").unwrap();
    });
    assert!(h.state().is_preparing());
    h.state_mut().execute("view.toggle_interface");
    h.run_steps(2);
    assert!(h.state().hidden_interface().toolbar, "F8 hid the toolbars");
    assert!(!h.state().is_preparing(), "nothing of the tool shows, so fields are filled in");
    h.state_mut().execute("view.toggle_interface");
    h.run_steps(2);
    assert!(h.state().is_preparing(), "and back with the row");
}
