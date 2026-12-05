//! The restart the software painter asks for when its window is lost: unsaved work waits in the
//! recovery folder for the next process, the saved documents' paths are written there for it to
//! open, and the window closes without the "save changes?" question.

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

/// The paths a restart wrote down in `dir` for the process it starts, as that process reads them.
fn left_to_open(h: &Harness<'static, PdfCraftApp>, dir: &Path) -> Vec<PathBuf> {
    let Some(list) = restart::files_to_open(&h.ctx) else { return Vec::new() };
    RecoveryStore::new(dir).take_restart_files(&list).into_iter().map(PathBuf::from).collect()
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

    assert!(restart::ready(&h.ctx));
    assert_eq!(left_to_open(&h, store.dir()), vec![saved], "the saved document opens again, the unsaved one is not named");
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

/// Saved documents are written down once each, in tab order; one in no file (a compare report)
/// has nothing to open again and is neither named nor snapshotted.
#[test]
fn a_restart_with_nothing_unsaved_names_the_open_files_once() {
    let folder = Folder::new("clean");
    let (mut h, store) = harness_with_recovery(&folder);
    let a = open_saved(&mut h, &folder, "a.pdf");
    let b = open_saved(&mut h, &folder, "b.pdf");
    h.state_mut().open_bytes("loose.pdf", None, pdf_pages(1)).unwrap();
    h.run_steps(2);

    restart::request(&h.ctx, "test");
    h.run_steps(5);

    assert!(restart::ready(&h.ctx));
    assert_eq!(left_to_open(&h, store.dir()), vec![a, b]);
    assert!(left_to_open(&h, store.dir()).is_empty(), "read once");
    assert_eq!(offered_by_a_new_instance(store.dir()), 0, "nothing unsaved, nothing offered");
}

/// A saved document's path is written down without asking the disk again: a file that is gone
/// by now is the next start's usual "couldn't open" message, nothing more.
#[test]
fn a_saved_document_is_named_even_when_its_file_is_gone() {
    let folder = Folder::new("gone");
    let (mut h, store) = harness_with_recovery(&folder);
    let a = open_saved(&mut h, &folder, "a.pdf");
    std::fs::remove_file(&a).unwrap();

    restart::request(&h.ctx, "test");
    h.run_steps(5);

    assert!(restart::ready(&h.ctx));
    assert_eq!(left_to_open(&h, store.dir()), vec![a]);
    assert_eq!(offered_by_a_new_instance(store.dir()), 0, "no snapshot of a saved document");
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

    assert!(restart::ready(&h.ctx));
    assert!(left_to_open(&h, &dir).is_empty(), "no saved document to name");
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

    assert!(!restart::ready(&h.ctx), "no restart");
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
    assert!(restart::ready(&h.ctx));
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

    assert!(!restart::ready(&h.ctx), "no restart");
    let why = restart::refused(&h.ctx).expect("the refusal is seen");
    assert!(why.contains("a.pdf") && !why.contains("b.pdf"), "names only the document that failed: {why}");
    assert_eq!(h.state().views.len(), 2, "the documents stay open");
    let draft = h.state().views[0].content.draft.as_ref().map(|d| d.text.clone());
    assert_eq!(draft.as_deref(), Some("Hello 世界"), "the typed text is kept");
    assert!(RecoveryStore::new(&dir).list().is_empty(), "b.pdf's snapshot for the restart is taken back");
    assert_eq!(restart::files_to_open(&h.ctx), None);
    let lists = std::fs::read_dir(&dir)
        .map(|d| d.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("open-after-restart")).count())
        .unwrap_or(0);
    assert_eq!(lists, 0, "no list is left for a later start to open");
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

    assert!(restart::ready(&h.ctx));
    let doc = h.state().session.get(id).unwrap();
    assert_eq!(doc.edit_generation(), generation, "no edit after the snapshot");
    assert!(doc.dirty, "the change the snapshot holds is not undone");
    assert_eq!(offered_by_a_new_instance(store.dir()), 1);
}

/// The next start opens what a restart left: the saved documents as files named at startup are,
/// a missing one with the usual message once, and the list is gone afterwards.
#[test]
fn the_next_start_opens_the_files_a_restart_left() {
    let folder = Folder::new("next");
    let store = RecoveryStore::new(folder.0.join("Recovery"));
    let a = folder.0.join("a.pdf");
    std::fs::write(&a, pdf_pages(1)).unwrap();
    let gone = folder.0.join("gone.pdf");
    let list = store.write_restart_files(&[a.to_string_lossy().into_owned(), gone.to_string_lossy().into_owned()]).unwrap().unwrap();

    let mut h = Harness::builder().with_size(egui::vec2(1200.0, 800.0)).build_eframe({
        let (store, list) = (store.clone(), list.clone());
        move |_cc| {
            let mut app = PdfCraftApp::new();
            app.set_option("language", "en").unwrap();
            app.enable_recovery(store);
            for path in app.take_restart_files(&list) {
                app.open_path(&path);
            }
            app
        }
    });
    for _ in 0..200 {
        if !h.state().views.is_empty() {
            break;
        }
        h.run_steps(1);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let open: Vec<_> = h.state().views.iter().filter_map(|v| h.state().session.get(v.id).and_then(|d| d.path.clone())).collect();
    assert_eq!(open, vec![a.to_string_lossy().into_owned()]);
    let toast = h.state().toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains("gone.pdf"), "the missing file gets the usual message: {toast}");
    assert!(store.take_restart_files(&list).is_empty(), "taken once");
}
