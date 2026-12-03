//! The interface under this fork's name. Its own test binary: the name is set once per process,
//! and every other test finds the interface by its original labels.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use pdfcraft_ui_egui::PdfCraftApp;
use pdfcraft_ui_egui::i18n::{Brand, set_brand};

/// The menus the layouts write themselves (About on every platform) say the app's name as the
/// interface shows it, not the original's.
#[test]
fn the_about_item_names_this_app() {
    set_brand(Brand { name: "mPDF", language: None });
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(|_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app
    });
    h.run_steps(4);
    // About is the app menu's first item on a Mac, and the last in Help elsewhere.
    let menu = if cfg!(target_os = "macos") { "mPDF" } else { "Help" };
    h.get_by_label(menu).click();
    h.run_steps(3);
    h.get_by_label("About mPDF");
    assert_eq!(h.query_all_by_label_contains("PdfCraft").count(), 0, "the original's name is still shown");
    // A file's name is the user's: renaming the app doesn't rename it in a message.
    h.state_mut().notify_fmt("Couldn't use {name}: {why}", &[("name", "PdfCraft-letterhead.pdf"), ("why", "it can't be read")]);
    assert_eq!(h.state().toast.as_ref().map(|t| t.0.as_str()), Some("Couldn't use PdfCraft-letterhead.pdf: it can't be read"));
    h.state_mut().notify_error("couldn't read PdfCraft-letterhead.pdf");
    assert_eq!(h.state().toast.as_ref().map(|t| t.0.as_str()), Some("couldn't read PdfCraft-letterhead.pdf"));
}
