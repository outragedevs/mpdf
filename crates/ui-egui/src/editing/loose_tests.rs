//! Text that is in no document, as the tab it is in closes (`super::loose`), and typing a
//! confirmed Revert discards.

use pdfcraft_engine::{DocId, Edit, FieldValue};

use super::CloseRequest;
use crate::PdfCraftApp;
use crate::comments::{Composer, ComposerKind};
use crate::page_moves::strand;
use crate::panes::Place;

/// A one-page form, in both panes of split view.
fn split() -> (PdfCraftApp, DocId) {
    let mut app = PdfCraftApp::new();
    app.open_bytes("form.pdf", None, include_bytes!("../../tests/data/form.pdf").to_vec()).unwrap();
    app.split_tab(0, false);
    app.settle_panes();
    assert_eq!(app.views.len(), 2);
    let id = app.views[0].id;
    (app, id)
}

fn aside(app: &PdfCraftApp, tab: usize) -> Vec<&str> {
    app.views[tab].stranded.iter().map(|s| s.text.as_str()).collect()
}

fn note(text: &str) -> Composer {
    Composer { page: 0, at: [10.0, 10.0], kind: ComposerKind::Note, text: text.into(), focus: false }
}

fn typed_into(app: &PdfCraftApp, id: DocId, text: &str) -> crate::forms_ui::Focus {
    let field = app.session.get(id).unwrap().form.iter().find(|f| f.name == "name").unwrap();
    let mut focus = crate::forms_ui::open_focus(field, 0);
    focus.text = text.into();
    focus
}

/// Closing the only tab, or the pane that has the only copy, asks; Cancel keeps all, and the
/// answer closes it. Nothing is unsaved, so nothing else is asked.
#[test]
fn closing_a_tab_asks_about_text_that_is_in_no_document() {
    let ctx = egui::Context::default();
    for (twin, copy) in [(false, false), (false, true), (true, false), (true, true)] {
        let (mut app, id) = split();
        if !twin {
            app.unsplit();
        }
        let tab = app.views.len() - 1;
        strand(&mut app.views[tab].stranded, "the only copy");
        app.request_close_tab(tab);
        assert_eq!(app.close_request, Some(CloseRequest::Tab(id)), "twin {twin}: it is asked about");
        app.resolve_close(&ctx, None);
        assert!(app.close_request.is_none());
        assert_eq!((app.views.len(), aside(&app, tab)), (tab + 1, vec!["the only copy"]), "cancelled");
        app.request_close_tab(tab);
        app.resolve_close(&ctx, Some(copy));
        assert!(app.close_request.is_none(), "asked once");
        assert_eq!(app.views.len(), tab);
        assert!(app.views.iter().all(|v| v.stranded.is_empty()), "the answer is not carried to the other pane");
    }
}

/// A comment being written goes with its tab as well: no Save writes it.
#[test]
fn closing_a_tab_asks_about_a_comment_being_written() {
    let ctx = egui::Context::default();
    let (mut app, id) = split();
    app.unsplit();
    app.views[0].comments.composer = Some(note("half a note"));
    app.request_close_tab(0);
    assert_eq!(app.close_request, Some(CloseRequest::Tab(id)));
    app.resolve_close(&ctx, None);
    assert_eq!(app.views[0].comments.composer, Some(note("half a note")), "cancelled, it is still being written");
    app.request_close_tab(0);
    app.resolve_close(&ctx, Some(false));
    assert!(app.views.is_empty());
}

/// The same text in both panes is safe while one of them stays, and Quit and Close all ask about
/// it once, whatever pane or document it is in.
#[test]
fn the_same_text_in_two_panes_is_asked_about_once() {
    let ctx = egui::Context::default();
    let (mut app, id) = split();
    for tab in [0, 1] {
        strand(&mut app.views[tab].stranded, "twice");
    }
    app.request_close_tab(1);
    assert!(app.close_request.is_none(), "the other pane has it");
    assert_eq!((app.views.len(), aside(&app, 0)), (1, vec!["twice"]));
    app.request_close_tab(0);
    assert_eq!(app.close_request, Some(CloseRequest::Tab(id)));
    app.resolve_close(&ctx, None);

    for quit in [true, false] {
        let (mut app, _) = split();
        app.open_bytes("other.pdf", None, include_bytes!("../../tests/data/form.pdf").to_vec()).unwrap();
        for tab in [0, 1, 2] {
            strand(&mut app.views[tab].stranded, "everywhere");
        }
        if quit {
            assert!(!app.request_quit(&ctx));
        } else {
            app.close_all();
            assert_eq!(app.views.len(), 3, "nothing closes before the answer");
        }
        assert!(app.close_request.is_some());
        crate::panes::frame(&mut app);
        assert_eq!(app.views.len(), 2, "one tab for each document");
        app.resolve_close(&ctx, Some(false));
        assert!(app.close_request.is_none(), "asked once");
        assert_eq!((app.allow_quit, app.views.is_empty()), (quit, !quit));
    }
}

/// The question comes before the save question, which still comes. The window's close is held,
/// and the window's title hears of it.
#[test]
fn leaving_is_held_for_text_that_is_in_no_document() {
    let ctx = egui::Context::default();
    let (mut app, id) = split();
    app.unsplit();
    assert!(!app.asks_before_closing_all());
    strand(&mut app.views[0].stranded, "aside");
    assert!(app.asks_before_closing_all());
    app.session.apply(id, Edit::SetFieldValue { name: "name".into(), value: FieldValue::Text("changed".into()) }).unwrap();
    app.request_close_tab(0);
    app.resolve_close(&ctx, Some(false));
    assert_eq!(app.close_request, Some(CloseRequest::Tab(id)), "the changes are asked about next");
    assert!(aside(&app, 0).is_empty());
    assert_eq!(app.views.len(), 1);
    app.resolve_close(&ctx, Some(false));
    assert!(app.views.is_empty());
}

/// Text set aside after the question (a save's scripts can do that) is asked about before its
/// tab closes.
#[test]
fn text_set_aside_while_closing_is_asked_about_too() {
    let ctx = egui::Context::default();
    let (mut app, id) = split();
    app.unsplit();
    strand(&mut app.views[0].stranded, "late");
    app.close_and_continue(&ctx, 0, CloseRequest::Tab(id));
    assert_eq!((app.views.len(), app.close_request), (1, Some(CloseRequest::Tab(id))));
}

/// Ending split view, and moving a tab to a pane that shows its document, close a view without
/// a question: what is typed in it and set aside in it goes to the view that stays.
#[test]
fn a_view_that_closes_unasked_hands_its_text_over() {
    for moved in [false, true] {
        let (mut app, id) = split();
        strand(&mut app.views[1].stranded, "set aside");
        app.views[1].comments.composer = Some(note("a note"));
        app.views[1].forms.focus = Some(typed_into(&app, id, "a field"));
        if moved {
            app.move_tab_to(1, Place::Main);
        } else {
            app.unsplit();
        }
        assert_eq!(app.views.len(), 1);
        assert_eq!(aside(&app, 0), ["set aside", "a note", "a field"], "moved {moved}");
    }
    // Closed by its own answer, a view keeps from the other only what the answer was not about.
    let (mut app, _) = split();
    strand(&mut app.views[1].stranded, "set aside");
    app.close_tab(1);
    assert_eq!(aside(&app, 0), ["set aside"]);
}

/// However many texts lose their place, none is dropped.
#[test]
fn nothing_set_aside_is_dropped_for_want_of_room() {
    let (mut app, _) = split();
    let texts: Vec<String> = (0..40).map(|i| format!("text {i}")).collect();
    for text in &texts {
        strand(&mut app.views[0].stranded, text);
    }
    assert_eq!(aside(&app, 0), texts);
}

/// Revert's confirmation covers the document: what is typed in any tab of it, and would be
/// written by a Save from any tab, goes. Text already set aside and a comment being written stay,
/// and so does everything in another document.
#[test]
fn revert_discards_the_typing_in_every_tab_of_the_document() {
    for active in [0, 1] {
        let (mut app, id) = split();
        app.session.apply(id, Edit::SetFieldValue { name: "name".into(), value: FieldValue::Text("changed".into()) }).unwrap();
        app.settle_panes();
        for tab in [0, 1] {
            let focus = typed_into(&app, id, "a draft");
            let view = &mut app.views[tab];
            view.forms.focus = Some(focus);
            view.fill_text = Some(crate::fill_sign::TypeBox {
                page: 0,
                at: [40.0, 40.0],
                text: "typed".into(),
                size: 10.0,
                color: [0.0; 3],
                border: Default::default(),
                focus: false,
            });
            strand(&mut view.stranded, "set aside");
            view.comments.composer = Some(note("a note"));
        }
        app.views[1 - active].pending_edit = Some(Edit::SetFieldValue { name: "name".into(), value: FieldValue::Text("queued".into()) });
        app.open_bytes("other.pdf", None, include_bytes!("../../tests/data/form.pdf").to_vec()).unwrap();
        let other = app.views[2].id;
        app.views[2].forms.focus = Some(typed_into(&app, other, "another document's"));
        app.active = Some(active);
        app.revert_active();
        app.settle_panes();
        for tab in [0, 1] {
            assert!(!app.has_unsaved_work(tab), "tab {tab} with {active} in use");
            let view = &app.views[tab];
            assert!(view.forms.focus.is_none() && view.pending_edit.is_none() && view.fill_text.is_none());
            assert_eq!((aside(&app, tab), &view.comments.composer), (vec!["set aside"], &Some(note("a note"))));
        }
        assert_eq!(app.views[2].forms.focus.as_ref().unwrap().text, "another document's");
        assert!(app.commit_typing_in(id));
        assert!(!app.session.get(id).unwrap().dirty, "a Save has nothing of it to write");
    }
}

/// The question on screen: it shows the texts, Copy and close puts all of them on the clipboard,
/// and Escape calls the close off.
#[test]
fn the_question_shows_the_texts_and_copies_them() {
    use egui_kittest::kittest::Queryable;

    let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(|_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.open_bytes("form.pdf", None, include_bytes!("../../tests/data/form.pdf").to_vec()).unwrap();
        app
    });
    h.run_steps(3);
    for text in ["first text", "second text"] {
        strand(&mut h.state_mut().views[0].stranded, text);
    }
    h.state_mut().execute("file.close");
    h.run_steps(2);
    h.get_by_label("Text you typed is not in any document");
    h.get_by_label("“second text”");
    h.key_press(egui::Key::Escape);
    h.run_steps(2);
    assert!(h.state().close_request.is_none() && h.state().views.len() == 1);
    h.state_mut().execute("file.close");
    h.run_steps(2);
    h.get_by_label("Copy and close").click();
    let mut copied = false;
    for _ in 0..3 {
        h.step();
        let commands = &h.output().platform_output.commands;
        copied |= commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(t) if t == "first text\n\nsecond text"));
    }
    assert!(copied && h.state().views.is_empty());
}

/// With plenty set aside, what would set the next draft aside waits, and says why, until some was
/// copied or discarded. Nothing else is held up.
#[test]
fn a_step_that_would_set_more_aside_waits_while_there_is_plenty() {
    let (mut app, id) = split();
    let delete = || Edit::DeletePages { pages: vec![0] };
    app.session.apply(id, Edit::InsertBlankPage { at: 1, width: 200.0, height: 200.0 }).unwrap();
    app.settle_panes();
    strand(&mut app.views[0].stranded, &"x".repeat(crate::page_moves::PLENTY));
    app.views[0].comments.composer = Some(note("a note"));
    app.active = Some(1);
    assert!(!app.apply_edit(delete()));
    app.undo();
    assert_eq!(app.session.get(id).unwrap().info.pages.len(), 2, "neither was done");
    assert_eq!(app.toast.as_ref().map(|t| t.0.clone()), Some(crate::i18n::t(super::loose::TOO_MUCH).to_owned()));
    assert!(app.apply_edit(Edit::RotatePages { pages: vec![0], degrees: 90 }));
    app.views[0].stranded[0].copied = true;
    assert!(app.apply_edit(delete()));
    app.settle_panes();
    assert_eq!(aside(&app, 0).last(), Some(&"a note"));
}

const SECRET: &str = "hunter2";
const DISCARDED: &str = "What was typed in a password field was discarded";

/// Two pages, the password field `pin` on the first and the text field `name` on the second.
fn password_form() -> Vec<u8> {
    b"%PDF-1.7
1 0 obj << /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R 6 0 R] /DA (/Helv 10 Tf 0 g) /DR << /Font << /Helv 7 0 R >> >> >> >> endobj
2 0 obj << /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 300 400] >> endobj
3 0 obj << /Type /Page /Parent 2 0 R /Annots [5 0 R] >> endobj
4 0 obj << /Type /Page /Parent 2 0 R /Annots [6 0 R] >> endobj
5 0 obj << /Type /Annot /Subtype /Widget /FT /Tx /Ff 8192 /T (pin) /Rect [50 300 250 340] /P 3 0 R /F 4 >> endobj
6 0 obj << /Type /Annot /Subtype /Widget /FT /Tx /T (name) /Rect [50 300 250 340] /P 4 0 R /F 4 >> endobj
7 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >> endobj
trailer << /Root 1 0 R >>
%%EOF"
        .to_vec()
}

/// [`password_form`], in both panes, with [`SECRET`] typed into `pin` in the first; the second
/// is in front.
fn split_typing_a_password() -> (PdfCraftApp, DocId) {
    let mut app = PdfCraftApp::new();
    app.open_bytes("pin.pdf", None, password_form()).unwrap();
    app.split_tab(0, false);
    app.settle_panes();
    let id = app.views[0].id;
    let field = app.session.get(id).unwrap().form.iter().find(|f| f.name == "pin").unwrap();
    let mut focus = crate::forms_ui::open_focus(field, 0);
    assert!(focus.password);
    focus.text = SECRET.into();
    app.views[0].forms.focus = Some(focus);
    app.active = Some(1);
    (app, id)
}

fn delete_first_page() -> Edit {
    Edit::DeletePages { pages: vec![0] }
}

/// A password whose field is gone, through either pane or with its edit queued, or whose pane
/// closes, is discarded: it is not set aside, so nothing shows it, copies it or asks about it.
#[test]
fn a_password_is_discarded_instead_of_set_aside() {
    let discarded = |app: &PdfCraftApp, what: &str| {
        let view = &app.views[0];
        assert!(view.password_discarded, "{what}");
        assert!(view.stranded.is_empty() && view.loose_texts().is_empty(), "{what}");
        assert!(view.forms.focus.is_none() && view.pending_edit.is_none(), "{what}");
        assert!(!app.asks_before_closing_all() || app.first_dirty().is_some(), "{what}");
    };
    // Its page goes through the other pane.
    let (mut app, _) = split_typing_a_password();
    assert!(app.apply_edit(delete_first_page()));
    app.settle_panes();
    discarded(&app, "the other pane");
    assert!(!app.views[1].password_discarded, "nothing was typed there");
    // The notice outlives the next change.
    assert!(app.apply_edit(Edit::RotatePages { pages: vec![0], degrees: 90 }));
    app.settle_panes();
    discarded(&app, "a further change");

    // Through the pane itself.
    let (mut app, id) = split_typing_a_password();
    let doc = app.session.get(id).unwrap();
    app.views[0].know_pages(doc);
    app.session.apply(id, delete_first_page()).unwrap();
    let doc = app.session.get(id).unwrap();
    app.views[0].adopt(doc);
    discarded(&app, "its own pane");

    // An edit on its way, with no draft kept to go back to.
    let (mut app, _) = split_typing_a_password();
    app.views[0].forms.focus = None;
    app.views[0].pending_edit = Some(Edit::SetFieldValue { name: "pin".into(), value: FieldValue::Text(SECRET.into()) });
    assert!(app.apply_edit(Edit::RotatePages { pages: vec![0], degrees: 90 }));
    app.settle_panes();
    discarded(&app, "queued");

    // Its pane closes: the other one says so.
    for queued in [false, true] {
        let (mut app, _) = split_typing_a_password();
        if queued {
            app.views[0].forms.committed = app.views[0].forms.focus.take();
            app.views[0].pending_edit = Some(Edit::SetFieldValue { name: "pin".into(), value: FieldValue::Text(SECRET.into()) });
        }
        let first = app.views.remove(0);
        app.active = Some(0);
        app.hand_over_texts(&first);
        discarded(&app, "the pane closes");
    }
}

/// The field stopped being a password field, or became one, while it was typed into: what was
/// typed stays masked and is still not set aside. Typing in any other field is, as ever, and an
/// editor nothing was typed in says nothing.
#[test]
fn a_draft_once_typed_as_a_password_stays_one() {
    for (password, becomes) in [(true, false), (false, true)] {
        let (mut app, _) = split_typing_a_password();
        app.views[0].forms.focus.as_mut().unwrap().password = password;
        let props = pdfcraft_engine::FieldProps { flags: vec![(pdfcraft_engine::field_flags::PASSWORD, becomes)], ..Default::default() };
        assert!(app.apply_edit(Edit::SetFieldProps { name: "pin".into(), props: Box::new(props) }));
        app.settle_panes();
        assert!(app.views[0].forms.focus.as_ref().is_some_and(|f| f.password && f.text == SECRET), "becomes one: {becomes}");
        assert!(app.apply_edit(delete_first_page()));
        app.settle_panes();
        assert!(app.views[0].password_discarded && app.views[0].stranded.is_empty(), "becomes one: {becomes}");
    }
    let (mut app, id) = split_typing_a_password();
    app.views[0].forms.focus = Some(typed_into(&app, id, "Ann"));
    assert!(app.apply_edit(Edit::DeletePages { pages: vec![1] }));
    app.settle_panes();
    assert_eq!((aside(&app, 0), app.views[0].password_discarded), (vec!["Ann"], false));
    let (mut app, id) = split_typing_a_password();
    let field = app.session.get(id).unwrap().form.iter().find(|f| f.name == "pin").unwrap();
    app.views[0].forms.focus = Some(crate::forms_ui::open_focus(field, 0));
    assert!(app.apply_edit(delete_first_page()));
    app.settle_panes();
    assert!(app.views[0].stranded.is_empty() && !app.views[0].password_discarded);
}

/// On screen: the password is masked while it is typed, Copy copies none of it, and neither the
/// control state nor the widgets a control client reads have it. With its field gone the notice
/// says so without it, offers nothing to copy, and goes when dismissed; closing the tab asks
/// about no text.
#[test]
fn a_password_is_never_shown_copied_or_told_to_a_control_client() {
    use crate::control::Host;
    use egui_kittest::kittest::Queryable;

    let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(|_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.open_bytes("pin.pdf", None, password_form()).unwrap();
        app
    });
    h.run_steps(6);
    let at = {
        let app = h.state();
        let doc = app.session.get(app.views[0].id).unwrap();
        crate::forms_ui::field_screen_rect(&app.views[0], &doc.info, &doc.form[0], 0).expect("on screen").center()
    };
    h.hover_at(at);
    h.run_steps(1);
    h.drag_at(at);
    h.run_steps(1);
    h.drop_at(at);
    h.run_steps(3);
    h.event(egui::Event::Text(SECRET.into()));
    h.run_steps(2);
    assert_eq!(h.state().views[0].forms.focus.as_ref().map(|f| f.text.as_str()), Some(SECRET));
    let hidden = |h: &mut egui_kittest::Harness<'static, PdfCraftApp>, when: &str| {
        assert!(!h.state().state().to_string().contains(SECRET), "{when}: the control state");
        let shown = |shape: &egui::Shape| matches!(shape, egui::Shape::Text(t) if t.galley.job.text.contains(SECRET));
        assert!(!h.output().shapes.iter().any(|c| shown(&c.shape)), "{when}: drawn");
        let told = h.query_all(egui_kittest::kittest::by().predicate(|n| [n.value(), n.label()].into_iter().flatten().any(|s| s.contains(SECRET))));
        assert_eq!(told.count(), 0, "{when}: told to a control client");
    };
    hidden(&mut h, "typing");
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.run_steps(1);
    for event in [egui::Event::Copy, egui::Event::Cut] {
        h.event(event);
        h.step();
        let commands = &h.output().platform_output.commands;
        assert!(!commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(t) if t.contains(SECRET))), "{commands:?}");
    }
    if let Some(focus) = h.state_mut().views[0].forms.focus.as_mut() {
        focus.text = SECRET.into();
    }
    h.run_steps(2);
    hidden(&mut h, "copied");
    // Still masked once the field is no password field any more.
    let props = pdfcraft_engine::FieldProps { flags: vec![(pdfcraft_engine::field_flags::PASSWORD, false)], ..Default::default() };
    assert!(h.state_mut().apply_edit(Edit::SetFieldProps { name: "pin".into(), props: Box::new(props) }));
    h.run_steps(3);
    assert_eq!(h.state().views[0].forms.focus.as_ref().map(|f| f.text.as_str()), Some(SECRET), "still being typed");
    hidden(&mut h, "no longer a password field");
    // Before anything commits it, the page its field is on is deleted.
    assert!(h.state_mut().apply_edit(delete_first_page()));
    h.run_steps(3);
    hidden(&mut h, "discarded");
    assert!(h.query_by_label_contains(DISCARDED).is_some());
    assert!(h.query_by_label("Copy text").is_none());
    // The form's own bar has a Dismiss too.
    h.state_mut().views[0].notice_dismissed = true;
    h.run_steps(2);
    h.get_by_label("Dismiss").click();
    h.run_steps(2);
    assert!(h.query_by_label_contains(DISCARDED).is_none());
    h.state_mut().execute("file.close");
    h.run_steps(2);
    assert!(h.query_by_label("Text you typed is not in any document").is_none());
    hidden(&mut h, "closing");
}

/// [`password_form`] with other fields in place of `pin` and `name`.
fn other_form() -> Vec<u8> {
    String::from_utf8(password_form()).unwrap().replace("(pin)", "(new)").replace("(name)", "(old)").into_bytes()
}

/// A single tab of [`password_form`] in `field` of which `text` was typed.
fn typing(field: &str, text: &str) -> (PdfCraftApp, DocId) {
    let mut app = PdfCraftApp::new();
    app.open_bytes("pin.pdf", None, password_form()).unwrap();
    let id = app.views[0].id;
    let f = app.session.get(id).unwrap().form.iter().find(|f| f.name == field).unwrap();
    let mut focus = crate::forms_ui::open_focus(f, 0);
    focus.text = text.into();
    app.views[0].forms.focus = Some(focus);
    (app, id)
}

fn commit(app: &mut PdfCraftApp, id: DocId) {
    let form = app.session.get(id).unwrap().form.clone();
    crate::forms_ui::commit(&mut app.views[0], &form);
}

/// What was typed as a password is one wherever it waits, whatever its field is by then, and
/// nothing that writes a value out shows it.
#[test]
fn a_queued_password_is_one_whatever_became_of_its_field() {
    // Reloaded: the new version has no such field. The reload was confirmed to discard what
    // was typed, so nothing is said of it either, of a password or of any other text.
    for (field, text) in [("pin", SECRET), ("name", "Ann")] {
        let (mut app, id) = typing(field, text);
        commit(&mut app, id);
        assert!(app.views[0].pending_edit.is_some());
        // With something else waiting, too.
        crate::canvas::queue(&mut app.views[0].pending_edit, Edit::RotatePages { pages: vec![0], degrees: 90 });
        app.session.reload(id, std::sync::Arc::new(other_form())).unwrap();
        let doc = app.session.get(id).unwrap();
        app.views[0].reloaded(doc);
        let view = &app.views[0];
        assert!(view.pending_edit.is_none() && view.forms.committed.is_none(), "{field}");
        assert!(view.stranded.is_empty() && !view.password_discarded && view.loose_texts().is_empty(), "{field}");
    }
    // Followed into a document without the field, with no draft kept that says it was one.
    let (mut app, id) = typing("pin", SECRET);
    commit(&mut app, id);
    for draft in [true, false] {
        let mut view = app.views[0].pending_edit.clone();
        assert!(matches!(&view, Some(Edit::SetFieldValue { value: FieldValue::Secret(secret), .. }) if secret.expose() == SECRET));
        let mut other = PdfCraftApp::new();
        other.open_bytes("other.pdf", None, other_form()).unwrap();
        std::mem::swap(&mut other.views[0].pending_edit, &mut view);
        if draft {
            other.views[0].forms.committed = app.views[0].forms.committed.clone();
            other.views[0].forms.committed.as_mut().unwrap().name = "another".into();
        }
        let doc = other.session.get(other.views[0].id).unwrap();
        assert!(other.views[0].has_typed_password(doc) && other.views[0].typing_to_save(doc).is_empty(), "{draft}");
        other.views[0].follow_document(doc);
        assert!(other.views[0].stranded.is_empty() && other.views[0].password_discarded, "{draft}");
    }
    // Written out for a log or a message.
    let (view, committed) = (&app.views[0], app.views[0].forms.committed.as_ref().unwrap());
    for said in [format!("{:?}", view.pending_edit), format!("{committed:?}"), format!("{:?}", view.forms)] {
        assert!(!said.contains(SECRET), "{said}");
    }
    // Made, its undo step names the field alone.
    assert!(app.commit_typing_in(id));
    let doc = app.session.get(id).unwrap();
    assert_eq!(doc.form.iter().find(|f| f.name == "pin").unwrap().value, [SECRET]);
    assert!(!format!("{:?}", doc.can_undo()).contains(SECRET));
    assert!(app.toast.as_ref().is_none_or(|t| !t.0.contains(SECRET)));
}

/// A password is never put where it would show: into a field that is none any more by the time
/// it is made, directly or queued before.
#[test]
fn a_password_is_not_put_into_a_field_that_would_show_it() {
    let plain = || pdfcraft_engine::FieldProps { flags: vec![(pdfcraft_engine::field_flags::PASSWORD, false)], ..Default::default() };
    for queued in [false, true] {
        let (mut app, id) = typing("pin", SECRET);
        if queued {
            commit(&mut app, id);
        }
        app.session.apply(id, Edit::SetFieldProps { name: "pin".into(), props: Box::new(plain()) }).unwrap();
        assert!(!app.commit_typing_in(id), "queued {queued}: it stops what would go on without it");
        let view = &app.views[0];
        assert!(view.password_discarded && view.stranded.is_empty() && view.forms.focus.is_none(), "queued {queued}");
        assert!(app.session.get(id).unwrap().form.iter().all(|f| f.value.is_empty()), "queued {queued}");
        assert!(app.toast.as_ref().is_none_or(|t| !t.0.contains(SECRET)), "queued {queued}: {:?}", app.toast.as_ref().map(|t| &t.0));
        assert!(app.commit_typing_in(id), "queued {queued}: said once");
    }
}

/// Every reason a field stops taking what is being typed in it, seen by each thing that closes
/// the editor: what was typed is set aside, a password is discarded, and neither goes unsaid.
#[test]
fn what_a_field_takes_no_more_is_set_aside() {
    let read_only = || pdfcraft_engine::FieldProps { read_only: Some(true), ..Default::default() };
    type Change = Box<dyn Fn(&mut PdfCraftApp, DocId, &str)>;
    let changes: Vec<(&str, Change)> = vec![
        (
            "read-only",
            Box::new(move |app, id, name| {
                app.session.apply(id, Edit::SetFieldProps { name: name.into(), props: Box::new(read_only()) }).unwrap();
            }),
        ),
        (
            "gone",
            Box::new(|app, id, name| {
                app.session.apply(id, Edit::DeleteField { name: name.into() }).unwrap();
            }),
        ),
        (
            "renamed",
            Box::new(|app, id, name| {
                let props = pdfcraft_engine::FieldProps { name: Some("another".into()), ..Default::default() };
                app.session.apply(id, Edit::SetFieldProps { name: name.into(), props: Box::new(props) }).unwrap();
            }),
        ),
        (
            "of another kind",
            Box::new(|app, id, name| {
                app.session.apply(id, Edit::DeleteField { name: name.into() }).unwrap();
                let kind = pdfcraft_engine::NewField::CheckBox;
                app.session.apply(id, Edit::AddField { page: 0, rect: [10.0, 10.0, 30.0, 30.0], kind, name: Some(name.into()) }).unwrap();
            }),
        ),
    ];
    type Close = fn(&mut PdfCraftApp, DocId);
    let closes: [(&str, Close); 4] = [
        ("a click elsewhere", commit),
        ("Save", |app, id| {
            let text = app.views[0].forms.focus.as_ref().unwrap().text.clone();
            assert_eq!(app.commit_typing_in(id), text.is_empty(), "there is something to see, or it goes on");
        }),
        ("the other view changed", |app, id| {
            let doc = app.session.get(id).unwrap();
            app.views[0].follow_document(doc);
        }),
        ("queued before", |app, _| assert!(!app.process_pending_edits())),
    ];
    for (why, change) in &changes {
        for (how, close) in closes {
            for (field, text) in [("name", "Ann"), ("pin", SECRET), ("name", ""), ("pin", "")] {
                if text.is_empty() && how == "queued before" {
                    continue;
                }
                let what = format!("{field} {text:?} is {why}, {how}");
                let (mut app, id) = typing(field, text);
                if how == "queued before" {
                    commit(&mut app, id);
                }
                change(&mut app, id, field);
                assert!(text.is_empty() || app.has_unsaved_typing(0), "{what}");
                close(&mut app, id);
                let view = &app.views[0];
                let aside: Vec<&str> = view.stranded.iter().map(|s| s.text.as_str()).collect();
                let expected = if field == "name" && !text.is_empty() { vec!["Ann"] } else { vec![] };
                assert_eq!((aside, view.password_discarded), (expected, text == SECRET), "{what}");
                assert!(text.is_empty() || view.forms.focus.is_none(), "{what}");
                assert!(view.pending_edit.is_none() && app.views[0].loose_texts().iter().all(|t| *t == "Ann"), "{what}");
            }
        }
    }
}

/// On screen: the field is locked under the editor through its own pane. It closes, and the
/// notice bar has the text.
#[test]
fn an_editor_whose_field_is_locked_closes_and_its_text_is_shown() {
    use egui_kittest::kittest::Queryable;

    for (field, text) in [("pin", SECRET), ("name", "Ann")] {
        let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_cc| {
            let (mut app, _) = typing(field, text);
            app.set_option("language", "en").unwrap();
            if field == "name" {
                app.views[0].go_to_page(1);
            }
            app
        });
        h.run_steps(6);
        assert!(h.state().views[0].forms.focus.is_some(), "{field}");
        let props = pdfcraft_engine::FieldProps { read_only: Some(true), ..Default::default() };
        assert!(h.state_mut().apply_edit(Edit::SetFieldProps { name: field.into(), props: Box::new(props) }));
        h.run_steps(3);
        assert!(h.state().views[0].forms.focus.is_none(), "{field}");
        if text == SECRET {
            assert!(h.query_by_label_contains(DISCARDED).is_some() && h.query_by_label_contains(SECRET).is_none());
        } else {
            assert!(h.query_by_label_contains("“Ann”").is_some());
        }
    }
}

/// What opens another editor, or makes another edit, while something is typed in a field does
/// not take its place.
#[test]
fn typing_in_a_field_is_not_replaced_by_what_comes_next() {
    let value = |app: &PdfCraftApp, id: DocId, name: &str| app.session.get(id).unwrap().form.iter().find(|f| f.name == name).unwrap().value.join("");
    // A script moves the focus: to another field, and to the one being typed in.
    let (mut app, id) = typing("name", "Ann");
    let pane = app.script_pane_of(0);
    let focus = |name: &str| pdfcraft_engine::js::JsOutput { requests: vec![pdfcraft_engine::js::Request::Focus(name.into())], ..Default::default() };
    app.active = Some(0);
    app.handle_js_from(pane, id, focus("name"));
    assert_eq!(app.views[0].forms.focus.as_ref().map(|f| f.text.as_str()), Some("Ann"));
    app.handle_js_from(pane, id, focus("pin"));
    assert_eq!(app.views[0].forms.focus.as_ref().map(|f| f.name.as_str()), Some("pin"));
    assert!(app.process_pending_edits());
    assert_eq!(value(&app, id, "name"), "Ann");
    // A tool that adds fields.
    let (mut app, id) = typing("name", "Ann");
    app.execute("form.add.text");
    assert!(app.views[0].forms.focus.is_none() && app.process_pending_edits());
    assert_eq!(value(&app, id, "name"), "Ann");
    // Another edit queued after it, and before it.
    for before in [false, true] {
        let (mut app, id) = typing("name", "Ann");
        let blank = Edit::InsertBlankPage { at: 0, width: 200.0, height: 300.0 };
        if before {
            crate::canvas::queue(&mut app.views[0].pending_edit, blank.clone());
        }
        commit(&mut app, id);
        if !before {
            crate::canvas::queue(&mut app.views[0].pending_edit, blank);
        }
        assert!(app.process_pending_edits());
        assert_eq!((value(&app, id, "name"), app.session.get(id).unwrap().info.pages.len()), ("Ann".into(), 3), "{before}");
        assert!(app.views[0].pending_edit.is_none());
        // One that is refused leaves the other.
        let (mut app, id) = typing("name", "Ann");
        app.session
            .apply(id, Edit::SetFieldScript { name: "name".into(), event: "validate".into(), script: Some("event.rc = false;".into()) })
            .unwrap();
        let blank = Edit::InsertBlankPage { at: 0, width: 200.0, height: 300.0 };
        if before {
            crate::canvas::queue(&mut app.views[0].pending_edit, blank.clone());
        }
        commit(&mut app, id);
        if !before {
            crate::canvas::queue(&mut app.views[0].pending_edit, blank);
        }
        assert!(!app.process_pending_edits());
        assert_eq!(app.session.get(id).unwrap().info.pages.len(), 3, "{before}");
        assert_eq!(app.views[0].forms.focus.as_ref().map(|f| f.text.as_str()), Some("Ann"), "{before}");
    }
    // Two fields' typing in one queue: the one there is no room for is set aside.
    let (mut app, id) = typing("name", "Ann");
    commit(&mut app, id);
    let pin = app.session.get(id).unwrap().form.iter().find(|f| f.name == "pin").unwrap();
    let mut focus = crate::forms_ui::open_focus(pin, 0);
    (focus.text, focus.password) = ("1234".into(), false);
    app.views[0].forms.focus = Some(focus);
    commit(&mut app, id);
    assert_eq!(aside(&app, 0), ["1234"]);
    assert!(app.process_pending_edits());
    assert_eq!(value(&app, id, "name"), "Ann");
}

/// A queue goes with its pages edit by edit: what can't be made on its page any more is set
/// aside, and the rest is made.
#[test]
fn a_queue_follows_the_pages_edit_by_edit() {
    let (mut app, id) = typing("name", "Ann");
    commit(&mut app, id);
    let at = |page| pdfcraft_engine::Edit::EditTextLine { page, line: 0, text: "a line".into() };
    crate::canvas::queue(&mut app.views[0].pending_edit, at(0));
    let doc = app.session.get(id).unwrap();
    app.views[0].know_pages(doc);
    app.session.apply(id, delete_first_page()).unwrap();
    let doc = app.session.get(id).unwrap();
    app.views[0].adopt(doc);
    assert_eq!(aside(&app, 0), ["a line"]);
    assert!(app.process_pending_edits());
    assert_eq!(app.session.get(id).unwrap().form.iter().find(|f| f.name == "name").unwrap().value, ["Ann"]);
}

/// Undo in the editor of a field that is a password field no longer does not bring back what was
/// typed while it was one.
#[test]
fn undoing_in_an_editor_brings_back_no_password() {
    let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(|_cc| {
        let mut app = PdfCraftApp::new();
        app.open_bytes("pin.pdf", None, password_form()).unwrap();
        app
    });
    h.run_steps(6);
    let open = |h: &mut egui_kittest::Harness<'static, PdfCraftApp>| {
        let app = h.state();
        let doc = app.session.get(app.views[0].id).unwrap();
        let at = crate::forms_ui::field_screen_rect(&app.views[0], &doc.info, &doc.form[0], 0).expect("on screen").center();
        h.hover_at(at);
        h.run_steps(1);
        h.drag_at(at);
        h.run_steps(1);
        h.drop_at(at);
        h.run_steps(3);
        assert!(h.state().views[0].forms.focus.is_some());
    };
    open(&mut h);
    for part in ["hunter", "2"] {
        h.event(egui::Event::Text(part.into()));
        // Long enough for egui to keep the step.
        h.run_steps(80);
    }
    assert_eq!(h.state().views[0].forms.focus.as_ref().map(|f| f.text.as_str()), Some(SECRET));
    h.key_press(egui::Key::Escape);
    h.run_steps(2);
    assert!(h.state().views[0].forms.focus.is_none());
    let props = pdfcraft_engine::FieldProps { flags: vec![(pdfcraft_engine::field_flags::PASSWORD, false)], ..Default::default() };
    assert!(h.state_mut().apply_edit(Edit::SetFieldProps { name: "pin".into(), props: Box::new(props) }));
    h.run_steps(3);
    open(&mut h);
    for _ in 0..4 {
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
        h.run_steps(2);
        let text = h.state().views[0].forms.focus.as_ref().map(|f| f.text.clone()).unwrap_or_default();
        assert!(!text.contains("hunter"), "{text}");
    }
}

/// A restart after the window was lost keeps documents, not this text: it is refused while there
/// is any, set aside or a comment being written, and the text stays.
#[test]
fn a_restart_is_refused_over_text_that_is_in_no_document() {
    let ctx = egui::Context::default();
    for (comment, autosave) in [(false, false), (true, false), (false, true)] {
        let (mut app, _) = split();
        app.unsplit();
        let dir = std::env::temp_dir().join(format!("pdfcraft-loose-restart-{}-{comment}-{autosave}", std::process::id()));
        if autosave {
            app.enable_recovery(crate::RecoveryStore::new(&dir));
        } else {
            app.restart_store = Some(crate::RecoveryStore::new(&dir));
        }
        if comment {
            app.views[0].comments.composer = Some(note("half a note"));
        } else {
            strand(&mut app.views[0].stranded, "the only copy");
        }
        crate::restart::request(&ctx, "test");
        app.answer_restart(&ctx);
        assert_eq!(crate::restart::ready(&ctx), None, "comment {comment}: no restart");
        let why = crate::restart::refused(&ctx).unwrap_or_default();
        assert!(why.contains("form.pdf"), "comment {comment}: names the document: {why}");
        assert!(app.has_loose_texts(), "comment {comment}: the text stays");
        assert!(!app.allow_quit, "comment {comment}: the window stays");
        // form.pdf is in no file, so it was written for the restart; refused, it is taken back.
        // Counted on disk: `list` leaves out a running instance's snapshots.
        let snapshots =
            std::fs::read_dir(&dir).map(|d| d.flatten().filter(|e| e.path().extension().is_some_and(|x| x == "pdf")).count()).unwrap_or(0);
        assert_eq!(snapshots, 0, "comment {comment}, autosave {autosave}: no snapshot stays behind");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A document waiting to open from memory alone (an encrypted attachment asking for its password)
/// has no file the next process could open: the restart is refused while it waits, and goes
/// ahead once it is cancelled.
#[test]
fn a_restart_is_refused_while_a_document_waits_to_open_from_memory() {
    let ctx = egui::Context::default();
    let (mut app, _) = split();
    app.unsplit();
    let dir = std::env::temp_dir().join(format!("pdfcraft-memory-restart-{}", std::process::id()));
    app.restart_store = Some(crate::RecoveryStore::new(&dir));
    app.password_prompt = Some(crate::PasswordPrompt {
        name: "attachment.pdf".into(),
        path: None,
        bytes: Default::default(),
        stamp: None,
        input: String::new(),
        error: None,
        activate: true,
        recovered: None,
        then: None,
        after_open: None,
        display_override: None,
    });
    crate::restart::request(&ctx, "test");
    app.answer_restart(&ctx);
    assert_eq!(crate::restart::ready(&ctx), None, "no restart");
    let why = crate::restart::refused(&ctx).unwrap_or_default();
    assert!(why.contains("attachment.pdf"), "names the document: {why}");
    assert!(app.password_prompt.is_some(), "the prompt stays");

    app.password_prompt = None;
    crate::restart::request(&ctx, "again");
    app.answer_restart(&ctx);
    assert!(crate::restart::ready(&ctx).is_some(), "cancelled, the restart goes ahead");
    let _ = std::fs::remove_dir_all(&dir);
}
