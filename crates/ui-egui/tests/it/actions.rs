//! Action Wizard in the real shell (egui_kittest): run a built-in action on files, create an
//! action, and remember it.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use pdfcraft_engine::Session;
use pdfcraft_engine::actions::Step;
use pdfcraft_ui_egui::PdfCraftApp;

/// The Action Wizard's name, description and step-argument boxes are named by their labels.
#[test]
fn action_editor_inputs_have_accessible_names() {
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(|_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app
    });
    h.run_steps(2);
    assert!(h.state_mut().execute("actions.wizard"));
    h.run_steps(2);
    h.get_by_label("New Action…").click();
    h.run_steps(2);
    h.get_by_role_and_label(Role::TextInput, "Action name:");
    h.get_by_role_and_label(Role::TextInput, "Description:");
}

#[test]
fn run_and_create_actions() {
    let dir = std::env::temp_dir().join(format!("pdfcraft-actions-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("out")).unwrap();
    let src = Session::new().create_from_text("t", "Draft report").unwrap();
    std::fs::write(dir.join("r.pdf"), &*src).unwrap();
    let d = dir.clone();
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.run_inline = true;
        app.export_dir_override = Some(d.join("out").to_string_lossy().into_owned());
        app.action_files_override = Some(vec![d.join("r.pdf").to_string_lossy().into_owned()]);
        app
    });
    h.run_steps(2);
    assert!(h.state_mut().execute("actions.distribution"));
    h.run_steps(2);
    h.get_by_label("Action Wizard");
    h.get_by_label("1. Remove hidden information");
    h.get_by_label("Start").click();
    h.run_steps(3);
    assert_eq!(h.state().toast.clone().unwrap().0, "Prepare for Distribution: 1 file done");
    assert!(std::fs::read(dir.join("out/r.pdf")).unwrap().starts_with(b"%PDF"));

    // A new action of our own.
    assert!(h.state_mut().execute("actions.wizard"));
    h.run_steps(2);
    h.get_by_label("New Action…").click();
    h.run_steps(2);
    {
        let (_, a) = h.state_mut().wizard.editing.as_mut().unwrap();
        a.name = "Stamp drafts".into();
        a.steps.push(Step::AddWatermark("DRAFT".into()));
    }
    h.run_steps(3);
    h.get_by_label("Save").click();
    h.run_steps(3);
    assert_eq!(h.state().custom_actions.len(), 1);
    h.get_by_label("1. Add watermark: DRAFT");
    let saved = h.state().persist();
    let mut fresh = PdfCraftApp::new();
    fresh.set_option("language", "en").unwrap();
    fresh.restore(&saved);
    assert_eq!(fresh.custom_actions, h.state().custom_actions);
    h.get_by_label("Start").click();
    h.run_steps(3);
    assert_eq!(h.state().toast.clone().unwrap().0, "Stamp drafts: 1 file done");
}

#[test]
fn desktop_actions_preserve_duplicate_names_and_results_from_earlier_runs() {
    let dir = std::env::temp_dir().join(format!("pdfcraft-actions-collisions-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("first")).unwrap();
    std::fs::create_dir_all(dir.join("second")).unwrap();
    std::fs::create_dir_all(dir.join("out")).unwrap();
    let three_pages = Session::new().create_blank(200.0, 300.0, 3).unwrap();
    let one_page = Session::new().create_blank(200.0, 300.0, 1).unwrap();
    std::fs::write(dir.join("first/report.PDF"), &*three_pages).unwrap();
    std::fs::write(dir.join("second/report.PDF"), &*one_page).unwrap();
    // A previous output must survive too, not just the first file in this batch.
    std::fs::write(dir.join("out/report.PDF"), &*one_page).unwrap();
    let d = dir.clone();
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.run_inline = true;
        app.export_dir_override = Some(d.join("out").to_string_lossy().into_owned());
        app.action_files_override =
            Some(vec![d.join("first/report.PDF").to_string_lossy().into_owned(), d.join("second/report.PDF").to_string_lossy().into_owned()]);
        app
    });
    h.run_steps(2);
    for (first, second) in [(2, 3), (4, 5)] {
        // Start closes the wizard: reopen it just as a user does for the next run.
        h.state_mut().execute("actions.distribution");
        h.run_steps(2);
        h.get_by_label("Start").click();
        h.run_steps(3);
        assert_eq!(h.state().toast.clone().unwrap().0, "Prepare for Distribution: 2 files done");
        for (number, pages) in [(first, 3), (second, 1)] {
            let path = dir.join(format!("out/report ({number}).PDF"));
            let mut reopened = Session::new();
            let id = reopened.open(path.to_string_lossy().into_owned(), None, std::sync::Arc::new(std::fs::read(&path).unwrap()), None).unwrap();
            assert_eq!(reopened.get(id).unwrap().info.pages.len(), pages);
        }
    }
    assert_eq!(std::fs::read_dir(dir.join("out")).unwrap().count(), 5);
    assert_eq!(std::fs::read(dir.join("out/report.PDF")).unwrap(), *one_page);
    assert_eq!(std::fs::read(dir.join("first/report.PDF")).unwrap(), *three_pages);
    assert_eq!(std::fs::read(dir.join("second/report.PDF")).unwrap(), *one_page);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A saved action whose only step mPDF removed (Detect form fields) loads with no steps: the
/// wizard names the step, Start is disabled, and saving the settings again keeps the stored
/// step. One that keeps other steps runs them and says which step was left out.
#[test]
fn actions_with_removed_steps_say_so_and_do_not_run_empty() {
    let mut app = PdfCraftApp::new();
    let mut saved: serde_json::Value = serde_json::from_str(&app.persist()).unwrap();
    saved["actions"] = serde_json::json!([
        { "name": "Old form", "description": "", "steps": [["detect_form_fields", ""]] },
        { "name": "Mixed", "description": "", "steps": [["detect_form_fields", ""], ["set_title", "Q3"]] },
        { "name": "Tail", "description": "", "steps": [["set_title", "Q3"], ["detect_form_fields", ""]] },
    ]);
    app.restore(&saved.to_string());
    let gone = Step::Dropped { id: "detect_form_fields".into(), arg: String::new() };
    assert_eq!(app.custom_actions[0].steps, std::slice::from_ref(&gone));
    assert_eq!(app.custom_actions[1].steps, [gone.clone(), Step::SetTitle("Q3".into())]);
    // Saving the settings writes the stored step back as it was.
    let again: serde_json::Value = serde_json::from_str(&app.persist()).unwrap();
    assert_eq!(again["actions"][0]["steps"], serde_json::json!([["detect_form_fields", ""]]));
    assert_eq!(again["actions"][1]["steps"], saved["actions"][1]["steps"], "the removed step stays where it was");
    assert_eq!(again["actions"][2]["steps"], saved["actions"][2]["steps"]);
    let restored = app.persist();

    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.restore(&restored);
        app.set_option("language", "en").unwrap();
        app
    });
    h.run_steps(2);
    assert!(h.state_mut().execute("actions.wizard"));
    h.state_mut().wizard.selected = Some("Old form".into());
    h.run_steps(3);
    h.get_by_label("This action can't run: mPDF no longer has its steps (Detect form fields). Edit it to add steps.");
    assert!(h.get_by_label("Start").accesskit_node().is_disabled(), "an action with no steps doesn't start");

    h.state_mut().wizard.selected = Some("Mixed".into());
    h.run_steps(3);
    h.get_by_label("Steps mPDF no longer has were left out: Detect form fields.");
    assert!(!h.get_by_label("Start").accesskit_node().is_disabled());

    // Edited: Add Step appends at the end of the whole list, Remove takes the row it is on,
    // and the removed step keeps its place among the others. Buttons are pressed by the widget,
    // not at a point: the dialog moves to fit a new row over a few frames.
    h.get_by_label("Edit…").click_accesskit();
    h.run_steps(2);
    h.get_by_label("Add Step").click_accesskit();
    h.run_steps(2);
    let first = h.get_by_label("1. Set document title").rect();
    h.get_all_by_label("Remove").find(|b| (b.rect().center().y - first.center().y).abs() < 8.0).unwrap().click_accesskit();
    h.run_steps(2);
    h.get_by_label("Save").click_accesskit();
    h.run_steps(3);
    let mut fresh = PdfCraftApp::new();
    fresh.restore(&h.state().persist());
    assert_eq!(fresh.custom_actions[1].steps, [gone.clone(), Step::RecognizeText]);

    // An action ending in a removed step: a new step goes after it, not before.
    h.state_mut().wizard.selected = Some("Tail".into());
    h.run_steps(3);
    h.get_by_label("Edit…").click_accesskit();
    h.run_steps(2);
    h.get_by_label("Add Step").click_accesskit();
    h.run_steps(2);
    h.get_by_label("Save").click_accesskit();
    h.run_steps(3);
    let mut fresh = PdfCraftApp::new();
    fresh.restore(&h.state().persist());
    assert_eq!(fresh.custom_actions[2].steps, [Step::SetTitle("Q3".into()), gone, Step::RecognizeText]);
}

/// Edit lists a step mPDF removed in its place, marked as removed, and keeps it unless it is
/// removed there; removed and saved, the action loses its warning and keeps its other steps in
/// order.
#[test]
fn a_removed_step_is_shown_in_edit_and_can_be_removed() {
    let mut app = PdfCraftApp::new();
    let mut saved: serde_json::Value = serde_json::from_str(&app.persist()).unwrap();
    saved["actions"] = serde_json::json!([{ "name": "Mixed", "description": "", "steps": [["flatten_fields", ""], ["detect_form_fields", ""], ["set_title", "Q3"]] }]);
    app.restore(&saved.to_string());
    let restored = app.persist();
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.restore(&restored);
        app.set_option("language", "en").unwrap();
        app
    });
    h.run_steps(2);
    assert!(h.state_mut().execute("actions.wizard"));
    h.state_mut().wizard.selected = Some("Mixed".into());
    h.run_steps(3);
    h.get_by_label("Edit…").click();
    h.run_steps(3);
    let removed = h.get_by_label("Detect form fields (removed from mPDF)").rect();
    // Its row sits between the two steps around it.
    assert!(h.get_by_label("1. Flatten form fields").rect().top() < removed.top());
    assert!(removed.top() < h.get_by_label("2. Set document title").rect().top());
    // Its own Remove: the one on its row.
    h.get_all_by_label("Remove").find(|b| (b.rect().center().y - removed.center().y).abs() < 8.0).unwrap().click();
    h.run_steps(3);
    assert!(h.query_by_label("Detect form fields (removed from mPDF)").is_none());
    h.get_by_label("Save").click();
    h.run_steps(3);
    assert!(h.state().wizard.editing.is_none(), "saved");
    assert!(h.query_by_label("Steps mPDF no longer has were left out: Detect form fields.").is_none(), "no warning left");
    let mut fresh = PdfCraftApp::new();
    fresh.restore(&h.state().persist());
    let mixed = &fresh.custom_actions[0];
    assert!(mixed.steps.iter().all(Step::runs));
    assert_eq!(mixed.steps, [Step::FlattenFields, Step::SetTitle("Q3".into())]);
}

/// An action holding only steps mPDF no longer has can still be edited and saved: removing one
/// of them sticks, and it still doesn't start.
#[test]
fn an_action_of_removed_steps_saves_when_one_is_removed() {
    let mut app = PdfCraftApp::new();
    let mut saved: serde_json::Value = serde_json::from_str(&app.persist()).unwrap();
    saved["actions"] = serde_json::json!([{ "name": "Old", "description": "", "steps": [["detect_form_fields", ""], ["future_step", "x"]] }]);
    app.restore(&saved.to_string());
    let restored = app.persist();
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.restore(&restored);
        app.set_option("language", "en").unwrap();
        app
    });
    h.run_steps(2);
    assert!(h.state_mut().execute("actions.wizard"));
    h.state_mut().wizard.selected = Some("Old".into());
    h.run_steps(3);
    h.get_by_label("Edit…").click();
    h.run_steps(3);
    let row = h.get_by_label("Detect form fields (removed from mPDF)").rect();
    h.get_all_by_label("Remove").find(|b| (b.rect().center().y - row.center().y).abs() < 8.0).unwrap().click();
    h.run_steps(3);
    h.get_by_label("Save").click();
    h.run_steps(3);
    assert!(h.state().wizard.editing.is_none(), "saved");
    assert!(h.get_by_label("Start").accesskit_node().is_disabled(), "still nothing to run");
    let mut fresh = PdfCraftApp::new();
    fresh.restore(&h.state().persist());
    let old = &fresh.custom_actions[0];
    assert_eq!(old.steps, [Step::Dropped { id: "future_step".into(), arg: "x".into() }]);
}

/// A saved action whose only step mPDF no longer has saves once that step is removed, empty, and
/// still doesn't start; a new action still needs a step before it saves.
#[test]
fn an_action_saves_empty_after_its_last_removed_step_goes() {
    let mut app = PdfCraftApp::new();
    let mut saved: serde_json::Value = serde_json::from_str(&app.persist()).unwrap();
    saved["actions"] = serde_json::json!([{ "name": "Old form", "description": "", "steps": [["detect_form_fields", ""]] }]);
    app.restore(&saved.to_string());
    let restored = app.persist();
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.restore(&restored);
        app.set_option("language", "en").unwrap();
        app
    });
    h.run_steps(2);
    assert!(h.state_mut().execute("actions.wizard"));
    h.state_mut().wizard.selected = Some("Old form".into());
    h.run_steps(3);
    h.get_by_label("Edit…").click();
    h.run_steps(3);
    h.get_by_label("Remove").click();
    h.run_steps(3);
    assert!(!h.get_by_label("Save").accesskit_node().is_disabled(), "the removal can be saved");
    h.get_by_label("Save").click();
    h.run_steps(3);
    assert!(h.state().wizard.editing.is_none(), "saved");
    assert!(h.get_by_label("Start").accesskit_node().is_disabled(), "nothing to run");
    let mut fresh = PdfCraftApp::new();
    fresh.restore(&h.state().persist());
    assert!(fresh.custom_actions[0].steps.is_empty(), "{:?}", fresh.custom_actions[0].steps);
    // A new action with no steps can't be saved.
    h.state_mut().wizard.editing =
        Some((None, pdfcraft_engine::actions::Action { name: "Fresh".into(), description: String::new(), steps: Vec::new(), builtin: false }));
    h.run_steps(3);
    assert!(h.get_by_label("Save").accesskit_node().is_disabled());
}

/// The summary of a run of an action that lost a step names the step it skipped.
#[test]
fn the_run_summary_names_skipped_steps() {
    let dir = std::env::temp_dir().join(format!("pdfcraft-actions-skipped-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("out")).unwrap();
    std::fs::write(dir.join("r.pdf"), &*Session::new().create_from_text("t", "Draft report").unwrap()).unwrap();
    let mut app = PdfCraftApp::new();
    let mut saved: serde_json::Value = serde_json::from_str(&app.persist()).unwrap();
    saved["actions"] = serde_json::json!([{ "name": "Mixed", "description": "", "steps": [["detect_form_fields", ""], ["set_title", "Q3"]] }]);
    app.restore(&saved.to_string());
    let restored = app.persist();
    let d = dir.clone();
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.restore(&restored);
        app.set_option("language", "en").unwrap();
        app.run_inline = true;
        app.export_dir_override = Some(d.join("out").to_string_lossy().into_owned());
        app.action_files_override = Some(vec![d.join("r.pdf").to_string_lossy().into_owned()]);
        app
    });
    h.run_steps(2);
    assert!(h.state_mut().execute("actions.wizard"));
    h.state_mut().wizard.selected = Some("Mixed".into());
    h.run_steps(3);
    h.get_by_label("Start").click();
    h.run_steps(3);
    assert_eq!(h.state().toast.clone().unwrap().0, "Mixed: 1 file done; skipped: Detect form fields");
    let _ = std::fs::remove_dir_all(&dir);
}
