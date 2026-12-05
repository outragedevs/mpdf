//! The restart the software painter asks for when its window is lost: unsaved work waits in the
//! recovery folder for the next process, saved documents are named to open again, and the window
//! closes without the "save changes?" question.

use std::path::{Path, PathBuf};

use crate::support::fixtures::pdf_pages;
use egui_kittest::Harness;
use pdfcraft_engine::Edit;
use pdfcraft_ui_egui::{PdfCraftApp, RecoveryStore, restart};

/// A folder of its own for one test, removed on drop.
struct Folder(PathBuf);

impl Folder {
    fn new(tag: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("pdfcraft-restart-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An app autosaving into `folder/Recovery`, and that store.
fn harness_with_recovery(folder: &Folder) -> (Harness<'static, PdfCraftApp>, RecoveryStore) {
    let store = RecoveryStore::new(folder.0.join("Recovery"));
    let mut h = Harness::builder().with_size(egui::vec2(1200.0, 800.0)).build_eframe({
        let store = store.clone();
        move |_cc| {
            let mut app = PdfCraftApp::new();
            app.set_option("language", "en").unwrap();
            app.enable_recovery(store);
            app
        }
    });
    h.run_steps(3);
    (h, store)
}

/// Open a document saved at `folder/name`, unchanged.
fn open_saved(h: &mut Harness<'static, PdfCraftApp>, folder: &Folder, name: &str) -> PathBuf {
    let path = folder.0.join(name);
    std::fs::write(&path, pdf_pages(2)).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    h.state_mut().open_bytes(name, Some(path.to_string_lossy().into_owned()), bytes).unwrap();
    h.run_steps(2);
    path
}

/// Open a document saved at `folder/name` and change it without saving.
fn open_dirty(h: &mut Harness<'static, PdfCraftApp>, folder: &Folder, name: &str) {
    let path = open_saved(h, folder, name);
    assert!(h.state_mut().apply_edit(Edit::RotatePages { pages: vec![0], degrees: 90 }));
    h.run_steps(2);
    assert!(path.exists());
}

fn close_prompt_open(h: &Harness<'static, PdfCraftApp>) -> bool {
    h.state().close_request.is_some()
}

/// What a second instance, starting now, would offer to recover from `dir`.
fn offered_by_a_new_instance(dir: &Path) -> usize {
    RecoveryStore::new(dir).list().len()
}

#[test]
fn a_lost_window_restarts_with_documents_kept() {
    let folder = Folder::new("kept");
    let (mut h, store) = harness_with_recovery(&folder);
    let saved = open_saved(&mut h, &folder, "a.pdf");
    open_dirty(&mut h, &folder, "b.pdf");
    // Autosaved once already, as the minute's autosave would: the running instance holds it.
    h.state_mut().autosave_now();
    assert_eq!(store.list().len(), 1);
    assert_eq!(offered_by_a_new_instance(store.dir()), 0, "a live instance's snapshot is not offered");
    let before = store.read(&store.list().remove(0).key).unwrap();
    // A change after that autosave must reach the snapshot too.
    assert!(h.state_mut().apply_edit(Edit::DeletePages { pages: vec![1] }));

    restart::request(&h.ctx, "test");
    h.run_steps(5);

    assert_eq!(restart::ready(&h.ctx).map(|r| r.paths), Some(vec![saved]), "the saved document opens again");
    assert_eq!(offered_by_a_new_instance(store.dir()), 1, "the unsaved document waits in recovery, offered to the next start");
    let after = store.read(&store.list().remove(0).key).unwrap();
    assert_ne!(after, before, "the snapshot holds the change made after the last autosave");
    assert!(!close_prompt_open(&h), "no save question");

    // The window then closes: that keeps the snapshot (a clean quit would remove it).
    h.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
    h.run_steps(3);
    assert!(!close_prompt_open(&h), "no save question on the way out");
    assert_eq!(offered_by_a_new_instance(store.dir()), 1, "closing the window keeps the snapshot");
}

#[test]
fn a_restart_with_nothing_unsaved_names_the_open_files_once() {
    let folder = Folder::new("clean");
    let (mut h, store) = harness_with_recovery(&folder);
    let a = open_saved(&mut h, &folder, "a.pdf");
    let b = open_saved(&mut h, &folder, "b.pdf");
    // A document opened without a file on disk (a compare report) has no path to open again:
    // it waits in the recovery folder, unchanged as it is.
    h.state_mut().open_bytes("loose.pdf", None, pdf_pages(1)).unwrap();
    h.run_steps(2);

    restart::request(&h.ctx, "test");
    h.run_steps(5);

    assert_eq!(restart::ready(&h.ctx).map(|r| r.paths), Some(vec![a, b]));
    let offered = RecoveryStore::new(store.dir()).list();
    assert_eq!(offered.len(), 1, "only the document in no file is offered");
    assert_eq!((offered[0].name.as_str(), offered[0].path.as_deref()), ("loose.pdf", None));
    assert_eq!(store.read(&offered[0].key).unwrap(), pdf_pages(1), "as it was opened");
}

/// With autosave off, a restart still writes the unsaved document where the next start looks.
#[test]
fn a_restart_keeps_unsaved_work_while_autosave_is_off() {
    let folder = Folder::new("off");
    let dir = folder.0.join("Recovery");
    let mut h = Harness::builder().with_size(egui::vec2(1200.0, 800.0)).build_eframe({
        let dir = dir.clone();
        move |_cc| {
            let mut app = PdfCraftApp::new();
            app.set_option("language", "en").unwrap();
            app.restart_store = Some(RecoveryStore::new(dir));
            app
        }
    });
    h.run_steps(3);
    open_dirty(&mut h, &folder, "b.pdf");
    assert!(h.state().recovery.is_none(), "autosave is off");

    restart::request(&h.ctx, "test");
    h.run_steps(5);

    assert_eq!(restart::ready(&h.ctx).map(|r| r.paths), Some(Vec::new()));
    let offered = RecoveryStore::new(&dir).list();
    assert_eq!(offered.len(), 1, "the unsaved document is offered to the next start");
    assert_eq!(offered[0].name, "b.pdf");
}

/// A snapshot that can't be written stops the restart: the window and the documents stay, and
/// closing still asks about the unsaved changes.
#[test]
fn a_snapshot_that_cannot_be_written_refuses_the_restart() {
    let folder = Folder::new("refused");
    // A file where the recovery folder belongs: no snapshot can be written.
    std::fs::write(folder.0.join("Recovery"), b"").unwrap();
    let (mut h, store) = harness_with_recovery(&folder);
    open_saved(&mut h, &folder, "a.pdf");
    open_dirty(&mut h, &folder, "b.pdf");

    restart::request(&h.ctx, "test");
    h.run_steps(5);

    assert_eq!(restart::ready(&h.ctx), None, "no restart");
    let why = restart::refused(&h.ctx).expect("the refusal is seen");
    assert!(why.contains("b.pdf"), "names the document: {why}");
    assert_eq!(h.state().views.len(), 2, "the documents stay open");
    // Not quitting either: closing the window asks about the unsaved document.
    h.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
    h.run_steps(3);
    assert!(close_prompt_open(&h), "the save question is asked");

    // Once the folder can be written, a new request restarts with the document kept.
    h.state_mut().close_request = None;
    std::fs::remove_file(store.dir()).unwrap();
    restart::request(&h.ctx, "again");
    h.run_steps(5);
    assert!(restart::ready(&h.ctx).is_some());
    assert_eq!(offered_by_a_new_instance(store.dir()), 1);
}

/// Text the standard fonts can't draw can't go into its document, as Save refuses it too: it
/// stops the restart, with autosave off as well. The other document's snapshot, already
/// written for the restart, is taken back, so the next start offers nothing stale, and the
/// document is due again.
#[test]
fn typing_that_cannot_be_committed_refuses_the_restart() {
    let folder = Folder::new("typing");
    let dir = folder.0.join("Recovery");
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).allow_missing_glyphs().build_eframe({
        let dir = dir.clone();
        move |_cc| {
            let mut app = PdfCraftApp::new();
            app.set_option("language", "en").unwrap();
            app.restart_store = Some(RecoveryStore::new(dir));
            app
        }
    });
    h.run_steps(3);
    open_saved(&mut h, &folder, "a.pdf");
    open_dirty(&mut h, &folder, "b.pdf");
    // Type text the standard fonts can't draw into a.pdf, which has no other change.
    h.state_mut().active = Some(0);
    crate::support::settle(&mut h);
    assert!(h.state_mut().execute("edit.text"));
    h.run_steps(2);
    let r = h.state().views[0].page_screen_rect(0).expect("on screen");
    let p = r.min + egui::vec2(40.0, 60.0) * (r.width() / 300.0);
    h.hover_at(p);
    h.run_steps(1);
    h.drag_at(p);
    h.run_steps(1);
    h.drop_at(p);
    h.run_steps(3);
    h.event(egui::Event::Text("Hello 世界".into()));
    h.run_steps(2);
    assert!(h.state().views[0].content.draft.is_some(), "the text is being typed");

    restart::request(&h.ctx, "test");
    h.run_steps(5);

    assert_eq!(restart::ready(&h.ctx), None, "no restart");
    let why = restart::refused(&h.ctx).expect("the refusal is seen");
    assert!(why.contains("a.pdf") && !why.contains("b.pdf"), "names only the document that failed: {why}");
    assert_eq!(h.state().views.len(), 2, "the documents stay open");
    let draft = h.state().views[0].content.draft.as_ref().map(|d| d.text.clone());
    assert_eq!(draft.as_deref(), Some("Hello 世界"), "the typed text is kept");
    assert!(RecoveryStore::new(&dir).list().is_empty(), "b.pdf's snapshot for the restart is taken back");
    assert!(h.state().session.has_pending_autosave(), "b.pdf is due again");
}

/// Once the app has answered, its documents are what the snapshots hold: a shortcut pressed in
/// the same pass (here Undo) is not carried out after them, where the next process would never
/// see it.
#[test]
fn nothing_changes_a_document_after_the_restart_is_ready() {
    let folder = Folder::new("after");
    let (mut h, store) = harness_with_recovery(&folder);
    open_dirty(&mut h, &folder, "b.pdf");
    let id = h.state().views[0].id;
    let generation = h.state().session.get(id).unwrap().edit_generation();

    restart::request(&h.ctx, "test");
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
    h.run_steps(5);

    assert!(restart::ready(&h.ctx).is_some());
    let doc = h.state().session.get(id).unwrap();
    assert_eq!(doc.edit_generation(), generation, "no edit after the snapshot");
    assert!(doc.dirty, "the change the snapshot holds is not undone");
    assert_eq!(offered_by_a_new_instance(store.dir()), 1);
}

/// A file asked for that is still being opened, or waits for its password, opens in the next
/// process too: the restart doesn't drop it.
#[test]
fn a_file_still_opening_opens_after_the_restart() {
    let folder = Folder::new("opening");
    let (mut h, _store) = harness_with_recovery(&folder);
    let open = open_saved(&mut h, &folder, "a.pdf");
    let later = folder.0.join("later.pdf");
    std::fs::write(&later, pdf_pages(1)).unwrap();
    assert_eq!(h.state_mut().open_path(&later.to_string_lossy()), pdfcraft_ui_egui::OpenOutcome::Pending, "read in the background");

    restart::request(&h.ctx, "test");
    h.run_steps(5);

    assert_eq!(restart::ready(&h.ctx).map(|r| r.paths), Some(vec![open, later]), "the tab, then the file still opening");
}

/// A saved document whose file was deleted stays open with the only copy (`file_watch`): the
/// restart keeps it in the recovery folder, with its path, instead of naming a file that is gone.
#[test]
fn a_document_whose_file_is_gone_is_kept_for_the_next_start() {
    let folder = Folder::new("gone");
    let (mut h, store) = harness_with_recovery(&folder);
    let a = open_saved(&mut h, &folder, "a.pdf");
    let b = open_saved(&mut h, &folder, "b.pdf");
    std::fs::remove_file(&b).unwrap();

    restart::request(&h.ctx, "test");
    h.run_steps(5);

    assert_eq!(restart::ready(&h.ctx).map(|r| r.paths), Some(vec![a]), "the file that is gone is not named");
    let offered = RecoveryStore::new(store.dir()).list();
    assert_eq!(offered.len(), 1, "the document whose file is gone waits in recovery");
    assert_eq!((offered[0].name.as_str(), offered[0].path.as_deref()), ("b.pdf", Some(b.to_string_lossy().as_ref())));
    assert_eq!(store.read(&offered[0].key).unwrap(), pdf_pages(2), "as it was open");
}

/// A saved document whose file another program overwrote with something it couldn't reload
/// stays open as it was (`file_watch`): the restart keeps that copy instead of naming the file.
#[test]
fn a_document_whose_file_was_overwritten_is_kept_for_the_next_start() {
    let folder = Folder::new("overwritten");
    let (mut h, store) = harness_with_recovery(&folder);
    // Opened from its file, as File > Open does, so the version read is recorded.
    let a = folder.0.join("a.pdf");
    std::fs::write(&a, pdf_pages(2)).unwrap();
    h.state_mut().open_path(&a.to_string_lossy());
    for _ in 0..200 {
        if !h.state().views.is_empty() {
            break;
        }
        h.run_steps(1);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(h.state().views.len(), 1, "opened");
    std::fs::write(&a, b"not a PDF any more, and longer than nothing").unwrap();

    restart::request(&h.ctx, "test");
    h.run_steps(5);

    assert_eq!(restart::ready(&h.ctx).map(|r| r.paths), Some(Vec::new()), "the overwritten file is not named");
    let offered = RecoveryStore::new(store.dir()).list();
    assert_eq!(offered.len(), 1, "the document as it was open waits in recovery");
    assert_eq!(store.read(&offered[0].key).unwrap(), pdf_pages(2));
}
