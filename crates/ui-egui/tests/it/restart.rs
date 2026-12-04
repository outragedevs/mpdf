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
    // A document opened without a file on disk has nothing to open again.
    h.state_mut().open_bytes("loose.pdf", None, pdf_pages(1)).unwrap();
    h.run_steps(2);

    restart::request(&h.ctx, "test");
    h.run_steps(5);

    assert_eq!(restart::ready(&h.ctx).map(|r| r.paths), Some(vec![a, b]));
    assert_eq!(offered_by_a_new_instance(store.dir()), 0, "nothing to recover");
}
