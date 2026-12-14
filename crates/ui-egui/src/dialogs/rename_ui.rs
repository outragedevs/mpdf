//! Rename… on a document tab (#2102, #2867): rename the file on disk, in its own folder, without
//! closing it. The tab, the undo history and the view stay as they are; Recent files, Reopen Closed
//! Tab and the file watcher follow the new name. A document with unsaved changes is saved first
//! ("Save and Rename"), so the renamed file is always the version on screen (Acrobat on macOS asks
//! the same). The name's rules are the engine's ([`pdfcraft_engine::new_file_name`]). The field
//! holds the name without the file's extension, which is shown after it and always kept: the
//! engine is handed the full file name, so a name left as it opened is never a rename.

use egui::{Align, Layout};
use pdfcraft_engine::DocId;

use crate::{Dialog, PdfCraftApp, theme, widgets};

/// The Rename dialog's state: the document and the name being typed.
pub(crate) struct RenameDraft {
    pub id: DocId,
    /// The name without the file's extension, as typed.
    pub name: String,
    /// `name` as the dialog opened with it.
    opened: String,
    /// The file's extension, without its dot: kept, whatever is typed. `None` for a file
    /// without one ([`pdfcraft_engine::kept_extension`]), whose whole name is typed.
    extension: Option<String>,
    /// Select the name and focus the field on the dialog's first frame.
    pub fresh: bool,
}

impl RenameDraft {
    /// The draft for the file at `path`: its name without the final extension.
    fn of(id: DocId, path: &std::path::Path) -> Self {
        let extension = pdfcraft_engine::kept_extension(path);
        let part = if extension.is_some() { path.file_stem() } else { path.file_name() };
        let name = part.map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        RenameDraft { id, opened: name.clone(), name, extension, fresh: true }
    }

    /// The full file name the typed name stands for, or `None` while the name is as it opened
    /// (nothing to rename: so `report.pdf`, shown for `report.pdf.pdf`, is not taken for a new
    /// name, and a name the rules would refuse today stays as it is). Spaces after the name go,
    /// as they do at the end of a file name.
    pub(crate) fn file_name(&self) -> Option<String> {
        if self.name == self.opened {
            return None;
        }
        Some(match &self.extension {
            // No name typed is no name: the extension alone would be one (`.pdf`).
            Some(_) if self.name.trim().is_empty() => String::new(),
            Some(extension) => format!("{}.{extension}", self.name.trim_end()),
            None => self.name.clone(),
        })
    }
}

/// Where a "Save and Rename" hands the typed name back when its save does not go through.
pub(crate) type Returned = std::sync::Arc<std::sync::Mutex<Option<RenameDraft>>>;

/// Held by the step that follows the save. If that step is dropped without running (the save
/// failed, the Save As picker was cancelled, the overwrite question was declined), the name goes
/// back to the app so the dialog can open again with it.
struct Pending {
    draft: Option<RenameDraft>,
    back: Returned,
}

impl Pending {
    /// The save went through: the rename takes the name.
    fn take(&mut self) -> Option<RenameDraft> {
        self.draft.take()
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(mut draft) = self.draft.take() {
            draft.fresh = false;
            *self.back.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(draft);
        }
    }
}

impl PdfCraftApp {
    /// Opens Rename again with the name that was typed, once a save that was to precede the
    /// rename has come to nothing. Called every frame.
    pub(crate) fn reopen_returned_rename(&mut self) {
        if self.dialog.is_some() {
            return;
        }
        let Some(draft) = self.rename_returned.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() else { return };
        if self.views.iter().any(|v| v.id == draft.id) {
            self.rename_draft = Some(draft);
            self.dialog = Some(Dialog::RenameFile);
        }
    }

    /// Rename… for document `id` (tab menu, double-click on the tab): the dialog opens with the
    /// name selected, without its extension. Nothing happens for a document that has no verified
    /// file on disk (including one whose path is only a recovery/handoff suggestion, #3923).
    pub(crate) fn start_rename(&mut self, id: DocId) {
        if self.recovered_paths.contains(&id) {
            return;
        }
        let Some(path) = self.session.get(id).and_then(|d| d.path.clone()) else { return };
        self.rename_draft = Some(RenameDraft::of(id, std::path::Path::new(&path)));
        self.dialog = Some(Dialog::RenameFile);
    }

    /// The dialog's Rename (or Save and Rename). A name left as it opened renames nothing, and
    /// saves nothing.
    pub(crate) fn rename_with_draft(&mut self) {
        let Some(draft) = self.rename_draft.take() else { return };
        if self.recovered_paths.contains(&draft.id) {
            return;
        }
        let Some(name) = draft.file_name() else { return };
        // The tab the save is shown in: the one in use when it shows this document (split view).
        // What the save asks (a redacted copy's name, where to write) is the document's, whichever
        // tab that is.
        let Some(index) = self.asking_tab(draft.id) else { return };
        // Guard: what is known to refuse the rename is asked before anything is saved (the file
        // is open in another tab, another tab saves under the name, the name is taken or can't
        // be one). Without it Save and Rename wrote the changes and then said the rename could
        // not be made: a save nobody asked for on its own. The rename asks again before the move.
        match self.session.rename_check(draft.id, &name) {
            Ok(Some(_)) => {}
            Ok(None) => return,
            Err(e) => return self.rename_refused(draft.id, &e),
        }
        // Any tab of the document may hold typing that is not in it yet (split view); the save
        // commits what every one of them holds.
        if self.document_has_unsaved_work(draft.id) {
            // Saved in place first; the rename follows only if the save went through.
            let mut pending = Pending { draft: Some(draft), back: self.rename_returned.clone() };
            self.save_then(index, crate::editing::SaveTarget::InPlace, move |app| {
                if let Some(draft) = pending.take() {
                    app.rename_now(draft.id, &name);
                }
            });
        } else {
            self.rename_now(draft.id, &name);
        }
    }

    fn rename_now(&mut self, id: DocId, typed: &str) {
        let Some(old) = self.session.get(id).and_then(|d| d.path.clone()) else { return };
        // What is on disk under the old name, looked at before the move: the renamed file is the
        // document's own version only if this one was (`FileWatch::renamed`).
        let (saved, was) = {
            let saved = self.session.get(id).map(|d| d.saved_bytes());
            let was = (crate::file_watch::Stamp::at(&old), self.watch.disk_differs(id, &old, saved.clone()));
            (saved, was)
        };
        match self.session.rename_file(id, typed) {
            Ok(new) if new != old => {
                let name = self.session.get(id).map(|d| d.name.clone()).unwrap_or_default();
                for recent in self.recent.iter_mut().filter(|r| r.path == old) {
                    recent.path = new.clone();
                    recent.name = name.clone();
                }
                for closed in self.closed_tabs.iter_mut().filter(|p| **p == old) {
                    *closed = new.clone();
                }
                // The renamed file is the version the document came from, when it was checked to
                // be: not a change on disk. A file another program wrote meanwhile was never
                // read: it stays a change on disk, which Save asks about, and the notice bar
                // says so with its Reload (the watcher, where it runs, reloads it by itself).
                if !self.watch.renamed(id, was, &new, saved) {
                    for view in self.views.iter_mut().filter(|v| v.id == id) {
                        view.disk_changed = true;
                    }
                }
                self.notify_fmt("Renamed to {name}", &[("name", &name)]);
            }
            Ok(_) => {}
            Err(e) => self.rename_refused(id, &e),
        }
    }

    /// Says why the rename of document `id`'s file was refused, in the interface's words and
    /// language: the engine's text names a document number, which no one sees here.
    fn rename_refused(&mut self, id: DocId, why: &pdfcraft_engine::RenameError) {
        let name = self.session.get(id).map(|d| d.name.clone()).unwrap_or_default();
        match why {
            pdfcraft_engine::RenameError::OpenElsewhere(_) => {
                self.notify_fmt("Couldn't rename {name}: the same file is open in another tab. Close that tab, then rename.", &[("name", &name)]);
            }
            pdfcraft_engine::RenameError::TargetOpen(_) => self.notify_fmt(
                "Couldn't rename {name}: a document open in another tab saves under that name. Close that tab or save it under another name, then rename.",
                &[("name", &name)],
            ),
            e => self.notify_fmt("Couldn't rename {name}: {e}", &[("name", &name), ("e", &refusal(e))]),
        }
    }
}

/// Why a rename is refused, in the interface's language: under the field as the name is typed,
/// and in the notice when it is confirmed. The engine's own text is for the tools, in English.
fn refusal(why: &pdfcraft_engine::RenameError) -> String {
    use pdfcraft_engine::{InvalidName, RenameError, RenameFailure};
    let said = |text: &'static str| text.to_owned();
    match why {
        RenameError::NoFile => said(tl!("the document has no file yet: save it first")),
        RenameError::Unsaved => said(tl!("the document has unsaved changes: save them before renaming")),
        RenameError::Empty => said(tl!("the name is empty")),
        RenameError::Invalid(InvalidName::Character(c)) => crate::i18n::fmt(tl!("a file name can't contain {c}"), &[("c", &c.to_string())]),
        RenameError::Invalid(InvalidName::Control) => said(tl!("a file name can't contain control characters")),
        RenameError::Invalid(InvalidName::EndsWithDot) => said(tl!("a file name can't end with a dot")),
        RenameError::Invalid(InvalidName::Device(stem)) => crate::i18n::fmt(tl!("{stem} is a name Windows reserves for a device"), &[("stem", stem)]),
        RenameError::Invalid(InvalidName::TooLong(limit)) => {
            crate::i18n::fmt(tl!("a file name can be at most {limit} bytes"), &[("limit", &limit.to_string())])
        }
        RenameError::Invalid(InvalidName::PathTooLong(limit)) => crate::i18n::fmt(
            tl!("the full path would be over this system's limit of {limit} characters: use a shorter name"),
            &[("limit", &limit.to_string())],
        ),
        RenameError::Exists(name) => crate::i18n::fmt(tl!("a file named {name} already exists in that folder"), &[("name", name)]),
        RenameError::Failed(RenameFailure::Closed) => said(tl!("the document is no longer open")),
        RenameError::Failed(RenameFailure::Denied) => said(tl!("the file is open in another program, or you don't have permission")),
        RenameError::Failed(RenameFailure::Gone) => said(tl!("the file is no longer where it was opened from")),
        RenameError::Failed(RenameFailure::NoSafeMove | RenameFailure::NoRootedMove) => {
            said(tl!("this drive can't rename the file safely: rename it in the file manager, then open it again"))
        }
        // The system's own words, which it gives in its language.
        RenameError::Failed(RenameFailure::Other(system)) => system.clone(),
        RenameError::OpenElsewhere(_) => said(tl!("the same file is open in another tab")),
        RenameError::TargetOpen(_) => said(tl!("a document open in another tab saves under that name")),
    }
}

/// The Rename dialog. Returns `(close, rename)`.
pub(crate) fn body(app: &mut PdfCraftApp, ui: &mut egui::Ui) -> (bool, bool) {
    let (mut close, mut go) = (false, false);
    let Some(doc_id) = app.rename_draft.as_ref().map(|d| d.id) else { return (true, false) };
    let Some((path, current)) = app.session.get(doc_id).and_then(|d| d.path.clone().map(|p| (p, d.name.clone()))) else { return (true, false) };
    let unsaved = app.document_has_unsaved_work(doc_id);
    let Some(draft) = app.rename_draft.as_mut() else { return (true, false) };
    let heading = ui.label(egui::RichText::new(crate::i18n::fmt(tl!("Rename “{name}”"), &[("name", &current)])).font(theme::semibold(18.0)));
    ui.add_space(8.0);
    let id = ui.make_persistent_id("rename-file-name");
    if draft.fresh {
        let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
        let end = egui::text::CCursor::new(draft.name.chars().count());
        state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), end)));
        state.store(ui.ctx(), id);
    }
    let t = theme::Tokens::get(ui.ctx());
    // The extension stands after the field, where it goes in the name: it is not typed.
    let shown = draft.extension.as_ref().map(|extension| format!(".{extension}"));
    let field = ui
        .horizontal(|ui| {
            let after = shown.as_ref().map(|shown| {
                let galley = ui.painter().layout_no_wrap(shown.clone(), egui::TextStyle::Body.resolve(ui.style()), t.text_muted);
                (galley.size().x + ui.spacing().item_spacing.x, galley)
            });
            let width = (ui.available_width() - after.as_ref().map_or(0.0, |(width, _)| *width)).max(0.0);
            let field =
                ui.add(egui::TextEdit::singleline(&mut draft.name).id(id).desired_width(width).hint_text(tl!("File name"))).labelled_by(heading.id);
            if let Some((_, galley)) = after {
                ui.label(galley);
            }
            field
        })
        .inner;
    if std::mem::take(&mut draft.fresh) {
        field.request_focus();
    }
    // Checked as it is typed: the reason shows under the field and Rename waits for a usable name.
    let check = match draft.file_name() {
        Some(name) => pdfcraft_engine::rename_target(std::path::Path::new(&path), &name),
        None => Ok(None),
    };
    match &check {
        Err(e) => {
            ui.add_space(4.0);
            ui.label(egui::RichText::new(refusal(e)).color(ui.visuals().error_fg_color).font(theme::regular(12.0)));
        }
        Ok(Some(target)) => {
            ui.add_space(4.0);
            let new = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            ui.label(egui::RichText::new(new).color(t.text_muted).font(theme::regular(12.0)));
        }
        Ok(None) => {}
    }
    if unsaved {
        ui.add_space(8.0);
        ui.label(tl!("This document has unsaved changes. They are saved first, then the file is renamed."));
    }
    let ready = matches!(check, Ok(Some(_)));
    if ready && field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
        go = true;
        close = true;
    }
    ui.add_space(12.0);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        let label = if unsaved { tl!("Save and Rename") } else { tl!("Rename") };
        if ui.add_enabled_ui(ready, |ui| widgets::pill_button(ui, label, true)).inner.clicked() {
            go = true;
            close = true;
        }
        if widgets::pill_button(ui, tl!("Cancel"), false).clicked() {
            close = true;
        }
    });
    (close, go)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use crate::PdfCraftApp;
    use egui_kittest::{
        Harness,
        kittest::{NodeT, Queryable},
    };

    fn harness(dir: &std::path::Path) -> Harness<'static, PdfCraftApp> {
        harness_of(dir, "first.pdf")
    }

    /// The app with the file `name` of `dir` open.
    fn harness_of(dir: &std::path::Path, name: &'static str) -> Harness<'static, PdfCraftApp> {
        let file = dir.join(name);
        std::fs::write(&file, include_bytes!("../../tests/data/form.pdf")).unwrap();
        let path = file.to_string_lossy().into_owned();
        let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_| {
            let mut app = PdfCraftApp::new();
            app.set_option("language", "en").unwrap();
            app.open_bytes(name, Some(path), include_bytes!("../../tests/data/form.pdf").to_vec()).unwrap();
            app
        });
        h.run_steps(8);
        h
    }

    /// Rename, confirmed with the name as it opened, renames nothing, whatever the file is
    /// called. The field showed `report.pdf` for `report.pdf.pdf`, which the engine reads as a
    /// full file name: confirming took one `.pdf` off the file.
    #[test]
    fn a_name_left_as_it_opened_renames_nothing() {
        // (the file, the name the field opens with, the extension shown after it)
        let mut names = vec![
            ("report.pdf.pdf", "report.pdf", Some(".pdf")),
            ("a.b.pdf", "a.b", Some(".pdf")),
            ("noext", "noext", None),
            ("REPORT.PDF", "REPORT", Some(".PDF")),
            ("report.PDF.pdf", "report.PDF", Some(".pdf")),
        ];
        // Names Windows does not keep: a dot or a space at the end. Neither ends in an
        // extension to keep, so the whole name is in the field.
        if cfg!(unix) {
            names.extend([("notes.", "notes.", None), ("report.pdf ", "report.pdf ", None), (" lead.pdf", " lead", Some(".pdf"))]);
        }
        for (at, (file, opens_with, extension)) in names.into_iter().enumerate() {
            let dir = std::env::temp_dir().join(format!("pdfcraft-rename-ui-same-{}-{at}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let mut h = harness_of(&dir, file);
            let id = h.state().views[0].id;
            h.state_mut().start_rename(id);
            h.run_steps(6);
            assert_eq!(h.state().rename_draft.as_ref().unwrap().name, opens_with, "{file}");
            if let Some(extension) = extension {
                h.get_by_label(extension);
            }
            assert!(h.get_by_label("Rename").accesskit_node().is_disabled(), "{file}: there is nothing to rename");
            assert!(h.query_by_label_contains("can't").is_none(), "{file}: and nothing to refuse");
            // Confirmed all the same.
            h.state_mut().rename_with_draft();
            h.run_steps(3);
            let left: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            assert_eq!(left, [file], "the file keeps its name");
            assert_eq!(h.state().session.get(id).unwrap().name, file);
            assert!(h.state().toast.is_none(), "{file}: {:?}", h.state().toast.as_ref().map(|t| t.0.clone()));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// What is typed is the name before the extension, and the extension is always added.
    #[test]
    fn the_typed_name_gets_the_files_extension() {
        let bytes = std::sync::Arc::new(include_bytes!("../../tests/data/form.pdf").to_vec());
        let id = pdfcraft_engine::Session::new().open("x.pdf", None, bytes, None).unwrap();
        let named = |file: &str, typed: &str| {
            let path = std::path::Path::new("/folder").join(file);
            let mut draft = super::RenameDraft::of(id, &path);
            draft.name = typed.to_owned();
            draft.file_name().map(|name| pdfcraft_engine::new_file_name(&path, &name).map_err(|e| e.to_string()))
        };
        let ok = |name: &str| Some(Ok(name.to_owned()));
        assert_eq!(named("report.pdf.pdf", "final"), ok("final.pdf"));
        // One extension less is typed as that, and an extension typed is part of the name.
        assert_eq!(named("report.pdf.pdf", "report"), ok("report.pdf"));
        assert_eq!(named("report.pdf", "report.pdf"), ok("report.pdf.pdf"));
        assert_eq!(named("a.b.pdf", "a.c"), ok("a.c.pdf"));
        assert_eq!(named("REPORT.PDF", "report"), ok("report.PDF"));
        assert_eq!(named("noext", "name"), ok("name"));
        assert_eq!(named("noext", "name.pdf"), ok("name.pdf"));
        // Spaces around the name go; a dot at its end stays, before the extension.
        assert_eq!(named("report.pdf", " final "), ok("final.pdf"));
        assert_eq!(named("report.pdf", "final."), ok("final..pdf"));
        // A file whose name ends in a dot or a space has no extension to keep.
        assert_eq!(named("notes.", "new"), ok("new"));
        assert_eq!(named("report.pdf ", "new"), ok("new"));
        assert_eq!(named("noext", "name."), Some(Err("a file name can't end with a dot".to_owned())));
        // No name is refused, not taken for a file called by the extension alone.
        assert!(matches!(named("report.pdf", " "), Some(Err(_))));
        assert_eq!(named("report.pdf", "report"), None);
    }

    fn open_rename(h: &mut Harness<'static, PdfCraftApp>, tab: &str) {
        h.get_by_role_and_label(egui::accesskit::Role::Tab, tab).click_secondary();
        h.run_steps(2);
        h.get_by_label("Rename…").click();
        h.run_steps(6);
    }

    fn type_name(h: &mut Harness<'static, PdfCraftApp>, name: &str) {
        h.state_mut().rename_draft.as_mut().unwrap().name = name.to_string();
        h.run_steps(3);
    }

    #[test]
    fn rename_from_the_tab_menu_moves_the_file_and_keeps_the_tab() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-rename-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("taken.pdf"), b"other").unwrap();
        let mut h = harness(&dir);
        let id = h.state().views[0].id;
        open_rename(&mut h, "first.pdf");
        assert_eq!(h.state().rename_draft.as_ref().unwrap().name, "first", "the name opens without its extension");
        // Refusals show under the field and keep Rename disabled.
        type_name(&mut h, "taken");
        h.get_by_label_contains("already exists");
        assert!(h.get_by_label("Rename").accesskit_node().is_disabled());
        type_name(&mut h, "CON");
        h.get_by_label_contains("reserves");
        type_name(&mut h, "Budget 2026");
        h.get_by_label("Budget 2026.pdf");
        h.get_by_label("Rename").click();
        h.run_steps(4);
        assert!(dir.join("Budget 2026.pdf").exists() && !dir.join("first.pdf").exists());
        assert_eq!(h.state().views.len(), 1, "the tab stays");
        assert_eq!(h.state().views[0].id, id);
        let doc = h.state().session.get(id).unwrap();
        assert_eq!(doc.name, "Budget 2026.pdf");
        assert!(h.state().recent.iter().any(|r| r.name == "Budget 2026.pdf" && r.path.ends_with("Budget 2026.pdf")));
        assert!(!h.state().recent.iter().any(|r| r.path.ends_with("first.pdf")), "Recent files follow the rename");
        h.get_by_role_and_label(egui::accesskit::Role::Tab, "Budget 2026.pdf");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One file in two tabs (opened through a link, which the one-file-one-tab check does not
    /// follow): each tab saves to the path it was opened from, so renaming under one would
    /// leave the other to write the old name again. The rename is refused and says what to do.
    #[cfg(unix)]
    #[test]
    fn a_file_open_in_another_tab_is_not_renamed() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-rename-ui-twice-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut h = harness(&dir);
        let id = h.state().views[0].id;
        std::os::unix::fs::symlink(dir.join("first.pdf"), dir.join("link.pdf")).unwrap();
        let link = dir.join("link.pdf").to_string_lossy().into_owned();
        h.state_mut().open_bytes("link.pdf", Some(link), include_bytes!("../../tests/data/form.pdf").to_vec()).unwrap();
        h.run_steps(3);
        assert_eq!(h.state().views.len(), 2, "two tabs of one file");
        let app = h.state_mut();
        app.start_rename(id);
        app.rename_draft.as_mut().unwrap().name = "second".into();
        app.rename_with_draft();
        h.run_steps(3);
        assert!(dir.join("first.pdf").exists() && !dir.join("second.pdf").exists(), "nothing moved");
        assert_eq!(h.state().session.get(id).unwrap().name, "first.pdf");
        let said = h.state().toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
        assert_eq!(said, "Couldn't rename first.pdf: the same file is open in another tab. Close that tab, then rename.");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A tab whose file was deleted outside still saves to its path. Renaming another tab's file
    /// to that name (free on disk) would have both tabs save to one file. Refused, in words
    /// that name no document number.
    #[test]
    fn a_name_another_tab_saves_under_is_not_taken() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-rename-ui-owned-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut h = harness(&dir);
        let id = h.state().views[0].id;
        let gone = dir.join("gone.pdf").to_string_lossy().into_owned();
        h.state_mut().open_bytes("gone.pdf", Some(gone), include_bytes!("../../tests/data/form.pdf").to_vec()).unwrap();
        h.run_steps(3);
        assert!(h.state().views.len() == 2 && !dir.join("gone.pdf").exists(), "a second tab whose file is not on disk");
        let app = h.state_mut();
        app.start_rename(id);
        app.rename_draft.as_mut().unwrap().name = "gone".into();
        app.rename_with_draft();
        h.run_steps(3);
        assert!(dir.join("first.pdf").exists() && !dir.join("gone.pdf").exists(), "nothing moved");
        assert_eq!(h.state().session.get(id).unwrap().name, "first.pdf");
        let said = h.state().toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
        let english = "Couldn't rename {name}: a document open in another tab saves under that name. Close that tab or save it under another name, then rename.";
        assert_eq!(said, english.replace("{name}", "first.pdf"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every reason a rename is refused for that is not in the system's own words, once each.
    fn every_refusal() -> Vec<pdfcraft_engine::RenameError> {
        use pdfcraft_engine::{DocId, InvalidName as N, RenameError as E, RenameFailure as F};
        vec![
            E::NoFile,
            E::Unsaved,
            E::Empty,
            E::Invalid(N::Character(':')),
            E::Invalid(N::Control),
            E::Invalid(N::EndsWithDot),
            E::Invalid(N::Device("CON".into())),
            E::Invalid(N::TooLong(255)),
            E::Invalid(N::PathTooLong(259)),
            E::Exists("a.pdf".into()),
            E::Failed(F::Closed),
            E::Failed(F::Denied),
            E::Failed(F::Gone),
            E::Failed(F::NoSafeMove),
            E::Failed(F::NoRootedMove),
            E::OpenElsewhere(DocId(7)),
            E::TargetOpen(DocId(7)),
        ]
    }

    /// Each reason is said in German in a German interface, with what it names; only the
    /// system's own words are passed on as they are. The engine's English was shown.
    #[test]
    fn every_reason_a_rename_is_refused_for_is_in_german() {
        // Without catalogs the interface is English only; `i18n::tests` looks at the texts then.
        let Some(de) = crate::i18n::Lang::from_code("de") else { return };
        for why in every_refusal() {
            crate::i18n::set_current(crate::i18n::Lang::EN);
            let english = super::refusal(&why);
            crate::i18n::set_current(de);
            let german = super::refusal(&why);
            assert_ne!(german, english, "{why:?}");
            assert_ne!(german, why.to_string(), "{why:?}");
            assert!(!german.contains('{') && !english.contains('{'), "{german}");
            for named in ["CON", "255", "259", "a.pdf"] {
                assert_eq!(english.contains(named), german.contains(named), "{german}");
            }
        }
        crate::i18n::set_current(crate::i18n::Lang::EN);
        let system = pdfcraft_engine::RenameError::Failed(pdfcraft_engine::RenameFailure::Other("Datenträgerfehler".into()));
        assert_eq!(super::refusal(&system), "Datenträgerfehler");
    }

    /// The dialog in a German interface: the reason under the field as a name is typed, and the
    /// notice when the rename is refused on confirming.
    #[test]
    fn a_german_interface_says_why_a_name_is_refused_in_german() {
        if crate::i18n::Lang::from_code("de").is_none() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("pdfcraft-rename-ui-german-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut h = harness(&dir);
        let id = h.state().views[0].id;
        std::fs::write(dir.join("taken.pdf"), b"x").unwrap();
        h.state_mut().set_option("language", "de").unwrap();
        h.run_steps(3);
        for (typed, said) in [
            ("a:b", "ein Dateiname darf : nicht enthalten"),
            ("con", "con ist ein Name, den Windows für ein Gerät reserviert"),
            ("taken", "in diesem Ordner gibt es bereits eine Datei mit dem Namen taken.pdf"),
        ] {
            h.state_mut().start_rename(id);
            h.state_mut().rename_draft.as_mut().unwrap().name = typed.into();
            h.run_steps(3);
            h.get_by_label(said);
            h.state_mut().rename_with_draft();
            h.run_steps(3);
            let notice = h.state().toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
            assert!(notice.ends_with(said), "{notice}");
            h.state_mut().dialog = None;
            h.run_steps(2);
        }
        assert!(dir.join("first.pdf").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Save and Rename on a document with unsaved changes, for a rename that is known to be
    /// refused: nothing is saved, and the reason is the one a plain Rename gives. The changes
    /// were written first and the refusal came after, so the file on disk had changed although
    /// nothing was renamed.
    #[test]
    fn a_rename_that_is_refused_saves_nothing() {
        const OWNED: &str = "Couldn't rename first.pdf: a document open in another tab saves under that name. Close that tab or save it under another name, then rename.";
        const TWICE: &str = "Couldn't rename first.pdf: the same file is open in another tab. Close that tab, then rename.";
        // (what else is open or on disk, the name typed, what is said)
        let cases: [(&str, &str, &str); 4] = [
            ("gone", "gone", OWNED),
            ("taken", "taken", "Couldn't rename first.pdf: a file named taken.pdf already exists in that folder"),
            ("", "a:b", "Couldn't rename first.pdf: a file name can't contain :"),
            #[cfg(unix)]
            ("link", "second", TWICE),
            #[cfg(not(unix))]
            ("", "con", "Couldn't rename first.pdf: con is a name Windows reserves for a device"),
        ];
        let _ = TWICE;
        for (n, (with, typed, says)) in cases.into_iter().enumerate() {
            let dir = std::env::temp_dir().join(format!("pdfcraft-rename-ui-refused-{n}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let mut h = harness(&dir);
            let id = h.state().views[0].id;
            let other = |name: &str| dir.join(name).to_string_lossy().into_owned();
            match with {
                "gone" => {
                    h.state_mut().open_bytes("gone.pdf", Some(other("gone.pdf")), include_bytes!("../../tests/data/form.pdf").to_vec()).unwrap()
                }
                "taken" => std::fs::write(dir.join("taken.pdf"), b"another file").unwrap(),
                #[cfg(unix)]
                "link" => {
                    std::os::unix::fs::symlink(dir.join("first.pdf"), dir.join("link.pdf")).unwrap();
                    h.state_mut().open_bytes("link.pdf", Some(other("link.pdf")), include_bytes!("../../tests/data/form.pdf").to_vec()).unwrap();
                }
                _ => {}
            }
            h.run_steps(3);
            let app = h.state_mut();
            app.active = app.views.iter().position(|v| v.id == id);
            app.apply_edit(pdfcraft_engine::Edit::SetInfo { key: "Title".into(), value: "Not saved".into() });
            h.run_steps(3);
            assert!(h.state().session.get(id).unwrap().dirty, "{typed}: there are unsaved changes");
            let app = h.state_mut();
            app.toast = None;
            app.start_rename(id);
            app.rename_draft.as_mut().unwrap().name = typed.into();
            app.rename_with_draft();
            h.run_steps(6);
            let doc = h.state().session.get(id).unwrap();
            assert!(doc.dirty, "{typed}: the changes are still unsaved");
            assert_eq!(doc.name, "first.pdf", "{typed}");
            let on_disk = std::fs::read(dir.join("first.pdf")).unwrap();
            assert_eq!(on_disk, include_bytes!("../../tests/data/form.pdf"), "{typed}: the file is as it was opened");
            let said = h.state().toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
            assert_eq!(said, says, "{typed}");
            assert!(h.state().dialog.is_none() && h.state().rename_draft.is_none(), "{typed}: no question is left open");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// Save and Rename with the document in two panes, after Apply redactions in the second: the
    /// save asks where, as Save does after a redaction, and the opened file is left as it was.
    /// The redaction was noted on the tab it was applied in and the save was started for the
    /// document's first tab, so the redacted pages were written over the opened file, which was
    /// then renamed.
    #[test]
    fn save_and_rename_does_not_write_redactions_made_in_the_other_pane_over_the_file() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-rename-ui-redacted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut h = harness(&dir);
        let id = h.state().views[0].id;
        assert!(h.state_mut().execute("view.split"));
        h.run_steps(4);
        assert_eq!(h.state().views.iter().filter(|v| v.id == id).count(), 2, "the document shows in both panes");
        assert_eq!(h.state().active, Some(1), "the second pane is in use");
        assert!(h.state_mut().execute("redact.pages"));
        h.run_steps(2);
        h.get_by_label("OK").click();
        h.run_steps(3);
        assert!(h.state_mut().execute("redact.apply"));
        h.run_steps(2);
        h.get_by_label("Apply").click();
        h.run_steps(4);
        assert_eq!(h.state().session.get(id).unwrap().can_undo(), Some("Apply redactions"));
        // The first pane is in use when the name is typed.
        h.state_mut().active = Some(0);
        let copy = dir.join("first_Redacted.pdf");
        h.state_mut().pick_override = Some(vec![copy.to_string_lossy().into_owned()]);
        h.state_mut().start_rename(id);
        type_name(&mut h, "second");
        h.get_by_label("Save and Rename").click();
        h.run_steps(6);
        let opened = std::fs::read(dir.join("first.pdf")).expect("the opened file is still there");
        assert_eq!(opened, include_bytes!("../../tests/data/form.pdf"), "and is as it was");
        assert!(!copy.exists() && dir.join("second.pdf").exists(), "the redacted copy has the typed name");
        assert_eq!(h.state().session.get(id).unwrap().name, "second.pdf");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unsaved_changes_are_saved_before_the_rename() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-rename-ui-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut h = harness(&dir);
        let id = h.state().views[0].id;
        h.state_mut().apply_edit(pdfcraft_engine::Edit::SetInfo { key: "Title".into(), value: "Saved first".into() });
        h.run_steps(3);
        assert!(h.state().session.get(id).unwrap().dirty);
        open_rename(&mut h, "first.pdf (edited)"); // an edited tab says so to assistive technology
        type_name(&mut h, "second");
        h.get_by_label("This document has unsaved changes. They are saved first, then the file is renamed.");
        h.get_by_label("Save and Rename").click();
        h.run_steps(6);
        assert!(h.state().rename_draft.is_none() && h.state().dialog.is_none());
        let doc = h.state().session.get(id).unwrap();
        assert!(!doc.dirty, "saved");
        assert_eq!(doc.name, "second.pdf");
        let saved = std::fs::read(dir.join("second.pdf")).unwrap();
        assert!(String::from_utf8_lossy(&saved).contains("Saved first"), "the renamed file is the saved version");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Split view: each tab of a document holds typing of its own. Typing that only the second
    /// tab holds is unsaved work of the document all the same: Rename saves it first. It used
    /// to ask the document's first tab alone, take the plain Rename, and move a file that did
    /// not have the typing in it.
    #[test]
    fn typing_in_the_second_pane_is_saved_before_the_rename() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-rename-ui-twin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut h = harness(&dir);
        let id = h.state().views[0].id;
        let app = h.state_mut();
        app.split_tab(0, false);
        assert_eq!(app.views.iter().filter(|v| v.id == id).count(), 2, "the document shows in both panes");
        let typed = pdfcraft_engine::FieldValue::Text("typed in the second pane".into());
        app.views[1].pending_edit = Some(pdfcraft_engine::Edit::SetFieldValue { name: "name".into(), value: typed });
        assert!(!app.has_unsaved_work(0) && app.has_unsaved_work(1), "only the second tab holds work");
        assert!(app.document_has_unsaved_work(id), "which the dialog says, and offers Save and Rename");
        app.start_rename(id);
        app.rename_draft.as_mut().unwrap().name = "second".into();
        app.rename_with_draft();
        h.run_steps(6);
        let doc = h.state().session.get(id).unwrap();
        assert_eq!(doc.name, "second.pdf");
        assert!(!doc.dirty && !h.state().document_has_unsaved_work(id), "nothing is left unsaved");
        // The renamed file holds what was typed.
        let mut reopened = PdfCraftApp::new();
        reopened.open_bytes("second.pdf", None, std::fs::read(dir.join("second.pdf")).unwrap()).unwrap();
        let form = &reopened.session.get(reopened.views[0].id).unwrap().form;
        assert_eq!(form.iter().find(|f| f.name == "name").unwrap().value, ["typed in the second pane"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_save_that_fails_keeps_the_typed_name() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-rename-ui-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut h = harness(&dir);
        let id = h.state().views[0].id;
        h.state_mut().apply_edit(pdfcraft_engine::Edit::SetInfo { key: "Title".into(), value: "Unsaved".into() });
        h.run_steps(3);
        open_rename(&mut h, "first.pdf (edited)");
        type_name(&mut h, "second");
        // The save cannot be written: the file's place is now a folder.
        std::fs::remove_file(dir.join("first.pdf")).unwrap();
        std::fs::create_dir(dir.join("first.pdf")).unwrap();
        h.get_by_label("Save and Rename").click();
        h.run_steps(6);
        assert!(matches!(h.state().dialog, Some(crate::Dialog::RenameFile)), "the dialog is back");
        assert_eq!(h.state().rename_draft.as_ref().unwrap().name, "second", "with the name that was typed");
        assert!(h.state().session.get(id).unwrap().dirty, "nothing was saved");
        assert!(dir.join("first.pdf").is_dir() && !dir.join("second.pdf").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A harness on `first.pdf` in `dir`, opened from the file as the app opens one (so the
    /// version it came from is recorded), with the file watcher run inline or turned off.
    fn opened(dir: &std::path::Path, watching: bool) -> (Harness<'static, PdfCraftApp>, String) {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).unwrap();
        let file = dir.join("first.pdf").to_string_lossy().into_owned();
        std::fs::write(&file, include_bytes!("../../tests/data/form.pdf")).unwrap();
        let path = file.clone();
        let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_| {
            let mut app = PdfCraftApp::new();
            app.set_option("language", "en").unwrap();
            app.run_inline = true;
            app.reload_changed_files = watching;
            app.open_path(&path);
            app
        });
        h.run_steps(6);
        (h, file)
    }

    /// Another program's version of the file: the form with a line added after it, written with
    /// a later modification time, as a rebuild or a sync client leaves it.
    fn written_by_another_program(path: &str) -> Vec<u8> {
        let mut bytes = include_bytes!("../../tests/data/form.pdf").to_vec();
        bytes.extend_from_slice(b"\n% another program's revision\n%%EOF\n");
        std::fs::write(path, &bytes).unwrap();
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60)).unwrap();
        bytes
    }

    fn edit(h: &mut Harness<'static, PdfCraftApp>) {
        h.state_mut().apply_edit(pdfcraft_engine::Edit::SetInfo { key: "Title".into(), value: "Mine".into() });
        h.run_steps(2);
    }

    /// Renaming a file another program changed, which PdfCraft has not read (file reloading is
    /// off, so nothing watches it), must not make that unread version the document's own: the
    /// notice bar says the file changed, and the next Save still asks before writing over it.
    /// It recorded the renamed file as the version the document came from, and Save wrote over
    /// the other program's revision unasked.
    #[test]
    fn renaming_a_file_changed_on_disk_keeps_save_asking_before_it_writes_over_it() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-rename-ui-changed-{}", std::process::id()));
        let (mut h, file) = opened(&dir, false);
        let id = h.state().views[0].id;
        let theirs = written_by_another_program(&file);
        h.state_mut().start_rename(id);
        type_name(&mut h, "second");
        h.state_mut().dialog = None;
        h.state_mut().rename_with_draft();
        h.run_steps(4);
        let renamed = dir.join("second.pdf").to_string_lossy().into_owned();
        assert_eq!(h.state().session.get(id).unwrap().path.as_deref(), Some(renamed.as_str()), "the file is renamed all the same");
        assert!(h.state().views[0].disk_changed, "the notice bar says the file changed on disk");
        edit(&mut h);
        assert!(!h.state_mut().save_active(crate::SaveTarget::InPlace), "Save asks before writing over the other program's version");
        assert!(matches!(h.state().dialog, Some(crate::Dialog::OverwriteChanged)));
        assert_eq!(std::fs::read(&renamed).unwrap(), theirs, "which is still on disk");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The same while the watcher runs and holds the new version back for the Rename dialog
    /// (#3917): after the rename it is still found, under the new name, and the unchanged
    /// document is reloaded with it. The rename counted as PdfCraft's own writing of the file,
    /// which dropped the version held back and left the old one on screen to be saved over it.
    #[test]
    fn a_version_held_back_for_the_rename_dialog_is_loaded_after_the_rename() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-rename-ui-held-{}", std::process::id()));
        let (mut h, file) = opened(&dir, true);
        let id = h.state().views[0].id;
        open_rename(&mut h, "first.pdf");
        let theirs = written_by_another_program(&file);
        // Found while the dialog is open: held back, the document under the dialog stays.
        h.run_steps(4);
        assert_ne!(h.state().session.get(id).unwrap().saved_bytes().as_slice(), theirs.as_slice(), "not loaded under the dialog");
        type_name(&mut h, "second");
        h.get_by_label("Rename").click();
        h.run_steps(8);
        let renamed = dir.join("second.pdf").to_string_lossy().into_owned();
        let doc = h.state().session.get(id).unwrap();
        assert_eq!(doc.path.as_deref(), Some(renamed.as_str()));
        assert_eq!(doc.saved_bytes().as_slice(), theirs.as_slice(), "the other program's version is the one open now");
        assert_eq!(std::fs::read(&renamed).unwrap(), theirs);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A rename of a file nothing else touched is no change on disk, although it moves the
    /// file's change time: no notice, and the next Save writes without asking.
    #[test]
    fn a_plain_rename_is_not_a_change_on_disk() {
        for watching in [false, true] {
            let dir = std::env::temp_dir().join(format!("pdfcraft-rename-ui-plain-{watching}-{}", std::process::id()));
            let (mut h, _) = opened(&dir, watching);
            let id = h.state().views[0].id;
            h.state_mut().start_rename(id);
            type_name(&mut h, "second");
            h.state_mut().dialog = None;
            h.state_mut().rename_with_draft();
            h.run_steps(6);
            assert!(!h.state().views[0].disk_changed, "watching: {watching}");
            edit(&mut h);
            assert!(h.state().session.get(id).unwrap().can_undo().is_some(), "the document was not reloaded");
            assert!(h.state_mut().save_active(crate::SaveTarget::InPlace), "Save writes without asking (watching: {watching})");
            assert!(String::from_utf8_lossy(&std::fs::read(dir.join("second.pdf")).unwrap()).contains("Mine"));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_document_without_a_file_offers_no_rename() {
        let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(|_| {
            let mut app = PdfCraftApp::new();
            app.set_option("language", "en").unwrap();
            app.open_bytes("unsaved.pdf", None, include_bytes!("../../tests/data/form.pdf").to_vec()).unwrap();
            app
        });
        h.run_steps(8);
        h.get_by_role_and_label(egui::accesskit::Role::Tab, "unsaved.pdf").click_secondary();
        h.run_steps(2);
        assert!(h.get_by_label("Rename…").accesskit_node().is_disabled());
    }
}
