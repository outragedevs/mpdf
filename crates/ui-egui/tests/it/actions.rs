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

/// Runs a one-step "Flatten form fields" action from the wizard on a one-page PDF whose page
/// holds `annot` (object 4) and whose form lists `field`; returns the harness and its folder.
fn run_flatten_action(tag: &str, field: &str, annot: &str) -> (Harness<'static, PdfCraftApp>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("pdfcraft-actions-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("out")).unwrap();
    let catalog = format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{field}] >> >>");
    let page = format!("<< /Type /Page /Parent 2 0 R /Annots [{annot}] >>");
    let objs = [
        catalog.as_str(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
        page.as_str(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (secret) /V (x) /F 2 /Rect [20 200 180 220] /P 3 0 R >>",
    ];
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in offsets {
        pdf.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
    std::fs::write(dir.join("form.pdf"), pdf).unwrap();
    // A result of that name is already there: this run's is numbered.
    std::fs::write(dir.join("out/form.pdf"), b"earlier").unwrap();
    let d = dir.clone();
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.run_inline = true;
        app.export_dir_override = Some(d.join("out").to_string_lossy().into_owned());
        app.action_files_override = Some(vec![d.join("form.pdf").to_string_lossy().into_owned()]);
        app
    });
    h.run_steps(2);
    assert!(h.state_mut().execute("actions.wizard"));
    h.run_steps(2);
    h.get_by_label("New Action…").click();
    h.run_steps(2);
    {
        let (_, a) = h.state_mut().wizard.editing.as_mut().unwrap();
        a.name = "Flat".into();
        a.steps.push(Step::FlattenFields);
    }
    h.run_steps(3);
    h.get_by_label("Save").click();
    h.run_steps(3);
    h.get_by_label("Start").click();
    h.run_steps(3);
    (h, dir)
}

/// A step's warning reaches the person running the action: a flatten step on a form with a hidden
/// field (so no field is flattened) is counted as a file with warnings in the run's summary
/// (which claims nothing about the file written: a later step may change it), and its note kept,
/// naming the file written and why the field kept the form.
#[test]
fn the_wizard_says_when_a_flatten_left_the_form() {
    let (mut h, dir) = run_flatten_action("flatten", "4 0 R", "4 0 R");
    // The toast counts; the wizard keeps each file's note, by step, until the next run.
    assert_eq!(h.state().toast.clone().unwrap().0, "Flat: 1 file done; 1 file had warnings (see the Action Wizard)");
    let note = "form (2).pdf: Flatten form fields: The form fields were not flattened, because a field can't be baked into the page as the file stores it: secret (it is hidden).";
    assert_eq!(h.state().wizard.notes, [note]);
    assert!(h.state_mut().execute("actions.wizard"));
    h.run_steps(2);
    h.get_by_label("Notes from the last run");
    h.get_by_label(note);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Path-backed Action Wizard runs stream each file lazily on the worker thread: valid files
/// complete and write their outputs while a missing/unreadable file is reported in `; failed:`.
#[test]
fn action_wizard_streams_paths_and_reports_missing_file() {
    let dir = std::env::temp_dir().join(format!("pdfcraft-actions-stream-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("out")).unwrap();
    let src = Session::new().create_from_text("t", "Draft report").unwrap();
    std::fs::write(dir.join("good.pdf"), &*src).unwrap();
    let d = dir.clone();
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.run_inline = true;
        app.export_dir_override = Some(d.join("out").to_string_lossy().into_owned());
        app.action_files_override =
            Some(vec![d.join("good.pdf").to_string_lossy().into_owned(), d.join("missing.pdf").to_string_lossy().into_owned()]);
        app
    });
    h.run_steps(2);
    assert!(h.state_mut().execute("actions.distribution"));
    h.run_steps(2);
    h.get_by_label("Start").click();
    h.run_steps(3);
    let toast = h.state().toast.clone().unwrap().0;
    assert!(toast.starts_with("Prepare for Distribution: 1 file done; failed: missing.pdf:"), "{toast}");
    assert!(std::fs::read(dir.join("out/good.pdf")).unwrap().starts_with(b"%PDF"));
    let _ = std::fs::remove_dir_all(dir);
}

/// If the output folder is the same as the input folder and a later input file disappears before
/// its turn, an earlier file's numbered output must skip that reserved path instead of writing
/// onto it and having the loop re-process its own output as the missing input.
#[test]
fn action_wizard_skips_missing_later_input_paths_when_naming_results() {
    let dir = std::env::temp_dir().join(format!("pdfcraft-actions-reserved-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let src = Session::new().create_from_text("t", "Draft report").unwrap();
    std::fs::write(dir.join("Raport.pdf"), &*src).unwrap();
    // `Raport (2).pdf` was selected as the second input but moved/deleted before processing.
    let d = dir.clone();
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.run_inline = true;
        app.export_dir_override = Some(d.to_string_lossy().into_owned());
        app.action_files_override =
            Some(vec![d.join("Raport.pdf").to_string_lossy().into_owned(), d.join("Raport (2).pdf").to_string_lossy().into_owned()]);
        app
    });
    h.run_steps(2);
    assert!(h.state_mut().execute("actions.distribution"));
    h.run_steps(2);
    h.get_by_label("Start").click();
    h.run_steps(3);
    let toast = h.state().toast.clone().unwrap().0;
    assert!(toast.starts_with("Prepare for Distribution: 1 file done; failed: Raport (2).pdf:"), "{toast}");
    assert!(!dir.join("Raport (2).pdf").exists(), "must never write result onto a reserved missing input path");
    assert!(std::fs::read(dir.join("Raport (3).pdf")).unwrap().starts_with(b"%PDF"));
    let _ = std::fs::remove_dir_all(dir);
}
