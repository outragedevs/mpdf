//! Split view shows one document in two tabs. What Save, Close, Quit, Print and Export ask of the
//! document is the document's, whichever of its tabs the work was done in and whichever one the
//! command is given from.

use egui::{Key, Modifiers, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use pdfcraft_ui_egui::{CloseRequest, PdfCraftApp, SaveTarget};
use std::path::{Path, PathBuf};

const FORM: &[u8] = include_bytes!("../data/form.pdf");

/// `contract.pdf` in a new folder `name`, opened from there.
fn opened(name: &str) -> (Harness<'static, PdfCraftApp>, PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("pdfcraft-split-document-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let original = dir.join("contract.pdf");
    std::fs::write(&original, FORM).unwrap();
    let path = original.to_string_lossy().into_owned();
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.open_path(&path);
        app
    });
    crate::support::settle(&mut h);
    (h, dir, original)
}

/// ⌘\: a second tab of the document in the second pane, which is the one in use.
fn split(h: &mut Harness<'static, PdfCraftApp>) -> (usize, usize) {
    h.key_press_modifiers(Modifiers::COMMAND, Key::Backslash);
    h.run_steps(4);
    assert_eq!(h.state().views.len(), 2);
    assert_eq!(h.state().views[0].id, h.state().views[1].id, "one document");
    assert_eq!(h.state().active, Some(1), "the second pane is in use");
    (0, 1)
}

/// Redact pages, then Apply redactions, in the tab in use.
fn redact_every_page(h: &mut Harness<'static, PdfCraftApp>) {
    assert!(h.state_mut().execute("redact.pages"));
    h.run_steps(2);
    h.get_by_label("OK").click();
    h.run_steps(3);
    assert!(h.state_mut().execute("redact.apply"));
    h.run_steps(2);
    h.get_by_label("Apply").click();
    h.run_steps(4);
    let s = h.state();
    assert_eq!(s.session.get(s.views[0].id).unwrap().can_undo(), Some("Apply redactions"));
}

fn choose(h: &mut Harness<'static, PdfCraftApp>, file: &Path) {
    h.state_mut().pick_override = Some(vec![file.to_string_lossy().into_owned()]);
}

/// Apply redactions in the second pane, then Save from the first: Save asks where and leaves the
/// opened file as it was. The redaction was noted on the tab it was applied in, the first tab
/// had none noted, and Save wrote the redacted pages over the opened file.
#[test]
fn save_from_the_other_pane_does_not_write_redactions_over_the_opened_file() {
    let (mut h, dir, original) = opened("save");
    let (first, _) = split(&mut h);
    redact_every_page(&mut h);
    h.state_mut().active = Some(first);
    let copy = dir.join("contract_Redacted.pdf");
    choose(&mut h, &copy);
    assert!(!h.state_mut().save_active(SaveTarget::InPlace), "Save asks where first");
    h.run_steps(3);
    assert_eq!(std::fs::read(&original).unwrap(), FORM, "the opened file is left as it was");
    assert!(copy.exists(), "the redacted copy is written where the user chose");
    let s = h.state();
    assert_eq!(s.session.get(s.views[0].id).unwrap().name, "contract_Redacted.pdf");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same for the save a close question starts (Close with the first pane in use, then Quit).
#[test]
fn closing_from_the_other_pane_does_not_write_redactions_over_the_opened_file() {
    for request in ["close", "quit"] {
        let (mut h, dir, original) = opened(request);
        let (first, _) = split(&mut h);
        redact_every_page(&mut h);
        h.state_mut().active = Some(first);
        let id = h.state().views[first].id;
        let copy = dir.join("contract_Redacted.pdf");
        choose(&mut h, &copy);
        h.state_mut().close_request = Some(if request == "close" { CloseRequest::Tab(id) } else { CloseRequest::Quit });
        let ctx = h.ctx.clone();
        h.state_mut().resolve_close(&ctx, Some(true));
        h.run_steps(3);
        assert_eq!(std::fs::read(&original).unwrap(), FORM, "{request}: the opened file is left as it was");
        assert!(copy.exists(), "{request}: the redacted copy is written where the user chose");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Undo of a saved Apply redactions in the second pane, then Save from the first: Save asks where
/// instead of writing the restored content over the redacted file. The undo was noted on the
/// second tab only.
#[test]
fn save_from_the_other_pane_does_not_write_restored_content_over_the_redacted_file() {
    let (mut h, dir, original) = opened("undo");
    redact_every_page(&mut h);
    let copy = dir.join("contract_Redacted.pdf");
    choose(&mut h, &copy);
    assert!(!h.state_mut().save_active(SaveTarget::InPlace));
    h.run_steps(3);
    let redacted = std::fs::read(&copy).expect("the redacted copy is written");
    h.state_mut().pick_override = None;

    let (first, _) = split(&mut h);
    assert!(h.state_mut().execute("edit.undo"));
    h.run_steps(3);
    h.state_mut().active = Some(first);
    let restored = dir.join("contract_restored.pdf");
    choose(&mut h, &restored);
    assert!(!h.state_mut().save_active(SaveTarget::InPlace), "Save asks where");
    h.run_steps(3);
    assert_eq!(std::fs::read(&copy).unwrap(), redacted, "the redacted file is left as it was");
    assert!(restored.exists(), "the restored content is written where the user chose");
    assert_eq!(std::fs::read(&original).unwrap(), FORM);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The form in both panes, the whole page in either.
fn form_in_two_panes() -> (Harness<'static, PdfCraftApp>, usize, usize) {
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(|_cc| {
        let mut app = PdfCraftApp::new();
        app.run_inline = true;
        app.set_option("language", "en").unwrap();
        app.open_bytes("form.pdf", None, FORM.to_vec()).unwrap();
        app.set_option("left", "closed").unwrap();
        app.set_option("zoom", "100").unwrap();
        app
    });
    h.run_steps(4);
    let (first, second) = split(&mut h);
    (h, first, second)
}

fn field_center(h: &Harness<'static, PdfCraftApp>, view: usize, name: &str) -> Option<Pos2> {
    let s = h.state();
    let doc = s.session.get(s.views[view].id)?;
    let f = doc.form.iter().find(|f| f.name == name)?;
    pdfcraft_ui_egui::forms_ui::field_screen_rect(&s.views[view], &doc.info, f, 0).map(|r| r.center())
}

fn value(h: &Harness<'static, PdfCraftApp>, name: &str) -> Vec<String> {
    let s = h.state();
    s.session.get(s.views[0].id).unwrap().form.iter().find(|f| f.name == name).unwrap().value.clone()
}

/// Type into the second pane's `name` field and leave its editor open, then make the first pane
/// the one in use, as a command given there finds it.
fn type_in_the_second_pane(h: &mut Harness<'static, PdfCraftApp>, first: usize, second: usize) {
    for _ in 0..100 {
        if field_center(h, second, "name").is_some() {
            break;
        }
        h.run_steps(1);
    }
    let name = field_center(h, second, "name").expect("the second pane shows the field");
    h.hover_at(name);
    h.run_steps(1);
    h.drag_at(name);
    h.run_steps(1);
    h.drop_at(name);
    h.run_steps(3);
    assert!(h.state().views[second].forms.focus.is_some(), "the editor opened");
    h.event(egui::Event::Text("Typed in the second pane".into()));
    h.run_steps(2);
    assert!(value(h, "name").is_empty(), "not committed yet");
    h.state_mut().active = Some(first);
}

/// Print with the first pane in use while a field is being typed in in the second: what is typed
/// is part of what is printed. Only the tab in use was asked for its typing.
#[test]
fn print_takes_what_is_typed_in_the_other_pane() {
    let (mut h, first, second) = form_in_two_panes();
    type_in_the_second_pane(&mut h, first, second);
    let out = std::env::temp_dir().join(format!("pdfcraft-split-print-{}.pdf", std::process::id()));
    h.state_mut().print_draft.printer = None;
    h.state_mut().save_override = Some(out.to_string_lossy().into_owned());
    assert!(h.state_mut().print_now());
    assert_eq!(value(&h, "name"), ["Typed in the second pane"], "the typing went into the document before it was printed");
    assert_eq!(h.state().active, Some(first), "the pane in use stays in use");
    let _ = std::fs::remove_file(out);
}
