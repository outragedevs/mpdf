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
/// and the browser and the window's title hear of it.
#[test]
fn leaving_is_held_for_text_that_is_in_no_document() {
    let ctx = egui::Context::default();
    let (mut app, id) = split();
    app.unsplit();
    assert!(!app.work_at_risk());
    strand(&mut app.views[0].stranded, "aside");
    assert!(app.work_at_risk());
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
