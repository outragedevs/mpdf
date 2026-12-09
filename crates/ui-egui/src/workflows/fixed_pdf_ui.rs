//! Save the active document as a flat, non-editable 300 DPI raster PDF (`_fixiert.pdf`).
//!
//! Renders every page (including unsaved edits, cover sheets, stamps, filled forms and comments) on
//! a background worker thread and publishes the completed PDF atomically from the UI thread after
//! rechecking that no open document now uses the destination path, leaving the open document
//! completely untouched.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use egui::{Align, Layout};
use pdfcraft_engine::fixed_pdf::{
    DEFAULT_FIXED_DPI, DEFAULT_FIXED_JPEG_QUALITY, FixedPdfOptions, FixedPdfResult, build_fixed_pdf, fixed_pdf_filename, same_destination,
    validate_options,
};

use crate::panels::human_size;
use crate::theme::{self, Tokens};
use crate::{PdfCraftApp, widgets};

/// Dialog state for `Dialog::SaveFixed`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FixedPdfDraft {
    /// Unchecked by default: 300 DPI raster pages already prevent editing/moving content.
    pub lock_permissions: bool,
    /// Optional owner password when `lock_permissions` is enabled; empty generates a random one.
    pub permissions_password: String,
    /// Whether the password input is revealed.
    pub show_password: bool,
}

impl Drop for FixedPdfDraft {
    fn drop(&mut self) {
        use zeroize::Zeroize as _;
        self.permissions_password.zeroize();
    }
}

impl FixedPdfDraft {
    fn options(&self) -> FixedPdfOptions {
        FixedPdfOptions {
            dpi: DEFAULT_FIXED_DPI,
            jpeg_quality: DEFAULT_FIXED_JPEG_QUALITY,
            lock_permissions: self.lock_permissions,
            permissions_password: (!self.permissions_password.is_empty()).then(|| self.permissions_password.clone()),
        }
    }

    /// Why Save As is disabled, if it is.
    pub fn problem(&self) -> Option<String> {
        validate_options(&self.options()).err()
    }
}

enum FixedPdfState {
    Running { done: usize, total: usize },
    Ready(Result<FixedPdfResult, String>),
}

/// Owns a running fixed-PDF background job and cancels its worker if the app drops.
pub(crate) struct FixedPdfJob {
    dest: PathBuf,
    initial_stamp: Option<crate::file_watch::Stamp>,
    last_notified_done: Option<usize>,
    last_toast: Option<String>,
    state: Arc<Mutex<FixedPdfState>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for FixedPdfJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

pub(crate) fn body(ui: &mut egui::Ui, app: &mut PdfCraftApp, t: &Tokens) -> (bool, bool) {
    ui.set_width(440.0);
    let has_doc = app.active_ids().is_some();
    let busy = app.fixed_pdf_job.is_some();
    let d = &mut app.fixed_pdf_draft;

    ui.label(egui::RichText::new(tl!("Save as non-editable PDF")).font(theme::semibold(18.0)));
    ui.add_space(6.0);
    ui.label(tl!(
        "Every page is saved as a 300 DPI image so text, numbers, cover sheets and stamps cannot be edited or moved. The open document stays unchanged."
    ));
    ui.add_space(10.0);

    ui.add(widgets::checkbox(&mut d.lock_permissions, tl!("Also lock document permissions (permissions password)")));
    ui.horizontal(|ui| {
        ui.add_space(22.0);
        ui.label(
            egui::RichText::new(tl!(
                "Not required — pages are already fixed as 300 DPI images. Some portals (e.g. banks, ELSTER) reject password-protected PDFs."
            ))
            .small()
            .color(t.text_faint),
        );
    });

    if d.lock_permissions {
        ui.add_space(8.0);
        let label = ui.label(tl!("Permissions password (optional)"));
        ui.horizontal(|ui| {
            ui.add(
                widgets::line(&mut d.permissions_password)
                    .password(!d.show_password)
                    .desired_width(300.0)
                    .hint_text(tl!("Leave empty for a random password"))
                    .id_salt("fixed-pdf-pw"),
            )
            .labelled_by(label.id);
            let toggle = if d.show_password { tl!("Hide") } else { tl!("Show") };
            if ui.button(toggle).clicked() {
                d.show_password = !d.show_password;
            }
        });
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(tl!("Opening the PDF remains password-free. Printing stays allowed; editing and copying are blocked."))
                .small()
                .color(t.text_faint),
        );
    } else if !d.permissions_password.is_empty() {
        use zeroize::Zeroize as _;
        d.permissions_password.zeroize();
        d.show_password = false;
    }

    let problem = if busy {
        Some(tl!("A non-editable PDF is already being created. Wait for it to finish before starting another.").to_string())
    } else {
        d.problem()
    };
    if let Some(err) = &problem {
        ui.add_space(6.0);
        ui.label(egui::RichText::new(err).small().color(t.text_muted));
    }

    ui.add_space(14.0);
    let (mut apply, mut cancel) = (false, false);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        let ok = has_doc && problem.is_none();
        if ui.add_enabled_ui(ok, |ui| widgets::pill_button(ui, tl!("Save as…"), true)).inner.clicked() {
            apply = true;
        }
        if widgets::pill_button(ui, tl!("Cancel"), false).clicked() {
            cancel = true;
        }
    });
    (apply, cancel)
}

impl PdfCraftApp {
    fn destination_is_open(&self, dest: &Path) -> bool {
        self.session.docs().iter().any(|d| d.path.as_deref().is_some_and(|p| same_destination(Path::new(p), dest)))
    }

    /// Start saving the active document as a non-editable 300 DPI PDF with the dialog's settings.
    pub(crate) fn start_save_fixed(&mut self) {
        let draft = std::mem::take(&mut self.fixed_pdf_draft);
        if self.fixed_pdf_job.is_some() {
            self.notify_tr("A non-editable PDF is already being created. Wait for it to finish before starting another.");
            return;
        }
        let Some((_, id)) = self.active_ids() else { return };
        // Commit all pending edits (form fields, text paragraphs, added text, Fill & Sign).
        if !self.commit_typing_in(id) {
            return;
        }
        if !self.may_copy(id) {
            return;
        }
        let Some(doc) = self.session.get(id) else { return };
        let src = doc.export_source();
        let total = src.pages;
        let suggested = fixed_pdf_filename(&doc.name);
        let doc_path = doc.path.clone();
        let opts = draft.options();

        let start = move |app: &mut Self, dest: PathBuf, inline: bool| {
            if app.fixed_pdf_job.is_some() {
                app.notify_tr("A non-editable PDF is already being created. Wait for it to finish before starting another.");
                return;
            }
            // Never overwrite an open document on disk with a flat raster copy.
            if app.destination_is_open(&dest) {
                app.notify_tr("Choose a new file name — overwriting an open document would replace the editable original.");
                return;
            }
            let initial_stamp = crate::file_watch::Stamp::at(&dest.to_string_lossy());
            let state = Arc::new(Mutex::new(FixedPdfState::Running { done: 0, total }));
            let cancel = Arc::new(AtomicBool::new(false));
            let st = state.clone();
            let cancel_worker = cancel.clone();
            let work = move || {
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    build_fixed_pdf(src, &opts, Some(&cancel_worker), |done, _| {
                        let mut guard = st.lock().unwrap_or_else(PoisonError::into_inner);
                        *guard = FixedPdfState::Running { done, total };
                    })
                }))
                .unwrap_or_else(|_| Err("rendering failed unexpectedly".into()));
                let mut guard = st.lock().unwrap_or_else(PoisonError::into_inner);
                *guard = FixedPdfState::Ready(outcome);
            };
            app.fixed_pdf_job = Some(FixedPdfJob { dest, initial_stamp, last_notified_done: None, last_toast: None, state, cancel });
            if inline {
                work();
                app.poll_fixed_pdf();
            } else if let Err(e) = std::thread::Builder::new().name("pdfcraft-fixed-pdf".into()).spawn(work) {
                app.fixed_pdf_job = None;
                app.notify_fmt("Couldn't save non-editable PDF: {e}", &[("e", &e.to_string())]);
            }
        };

        match self.fixed_pdf_path_override.clone() {
            Some(path) => start(self, PathBuf::from(path), true),
            None => {
                let dialog = rfd::AsyncFileDialog::new()
                    .set_title(tl!("Save as non-editable PDF").to_string())
                    .add_filter("PDF", &["pdf"])
                    .set_file_name(suggested);
                let dialog = crate::editing::in_document_folder(dialog, doc_path.as_deref());
                self.ask_one(crate::pickers::Ask::Save(dialog), None, move |app, dest| start(app, dest, false));
            }
        }
    }

    /// Show fixed-PDF progress, and atomically publish the finished PDF once its worker completes.
    pub(crate) fn poll_fixed_pdf(&mut self) {
        let running = {
            let Some(job) = self.fixed_pdf_job.as_ref() else { return };
            let mut guard = job.state.lock().unwrap_or_else(PoisonError::into_inner);
            match &*guard {
                FixedPdfState::Running { done, total } => Err((*done, *total)),
                FixedPdfState::Ready(_) => {
                    let prev = std::mem::replace(&mut *guard, FixedPdfState::Running { done: 0, total: 0 });
                    match prev {
                        FixedPdfState::Ready(res) => Ok(res),
                        FixedPdfState::Running { .. } => return,
                    }
                }
            }
        };
        let ready = match running {
            Err((d, t)) => {
                // Only update the toast when progress advances and no unrelated notification is
                // currently shown, so save failures or other alerts are never obscured.
                let may_update = self.fixed_pdf_job.as_ref().is_some_and(|job| {
                    job.last_notified_done != Some(d)
                        && (self.toast.is_none() || self.toast.as_ref().map(|(msg, _)| msg.as_str()) == job.last_toast.as_deref())
                });
                if may_update {
                    let m = if t > 1 {
                        crate::i18n::fmt(tl!("Creating non-editable PDF… {d} of {t}"), &[("d", &d.to_string()), ("t", &t.to_string())])
                    } else {
                        tl!("Creating non-editable PDF…").to_string()
                    };
                    self.notify(m.clone());
                    if let Some(job) = self.fixed_pdf_job.as_mut() {
                        job.last_notified_done = Some(d);
                        job.last_toast = Some(m);
                    }
                }
                if let Some(ctx) = &self.ctx {
                    ctx.request_repaint_after(std::time::Duration::from_millis(200));
                }
                return;
            }
            Ok(res) => res,
        };
        let Some(job) = self.fixed_pdf_job.take() else { return };
        match ready {
            Ok(res) => {
                // Recheck against the live session right before writing: a document could have been
                // opened or saved at `job.dest` while the worker was rendering.
                if self.destination_is_open(&job.dest) {
                    self.notify_tr("Choose a new file name — overwriting an open document would replace the editable original.");
                    return;
                }
                let dest_str = job.dest.to_string_lossy().into_owned();
                if crate::file_watch::Stamp::at(&dest_str) != job.initial_stamp {
                    self.notify_tr("The target file changed while creating the non-editable PDF, so nothing was overwritten. Please save again.");
                    return;
                }
                match crate::editing::write_atomically(&dest_str, &res.bytes) {
                    Ok(()) => {
                        let name = job.dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(dest_str);
                        let size = human_size(res.bytes.len());
                        let mut msg = crate::i18n::fmt(tl!("Saved non-editable PDF: {name} ({size})"), &[("name", &name), ("size", &size)]);
                        if res.lowered_pages > 0
                            && let Some(lowest) = res.lowest_dpi
                        {
                            msg.push_str(&crate::i18n::fmt(
                                tl!(" ({n} at {dpi} dpi, the largest size they can be drawn at)"),
                                &[("n", &res.lowered_pages.to_string()), ("dpi", &format!("{}", lowest.floor()))],
                            ));
                        }
                        if !res.warnings.is_empty() {
                            let mut pages: Vec<usize> = res.warnings.iter().map(|(p, _)| p + 1).collect();
                            pages.sort_unstable();
                            pages.dedup();
                            let shown = if pages.len() > 8 {
                                format!("{}, …", pages[..8].iter().map(usize::to_string).collect::<Vec<_>>().join(", "))
                            } else {
                                pages.iter().map(usize::to_string).collect::<Vec<_>>().join(", ")
                            };
                            msg.push_str(&crate::i18n::fmt(tl!(" — check pages {pages} (rendering warnings)"), &[("pages", &shown)]));
                        }
                        self.notify(msg);
                    }
                    Err(e) => self.notify_fmt("Couldn't save non-editable PDF: {e}", &[("e", &e.to_string())]),
                }
            }
            Err(e) if e == "cancelled" => {}
            Err(e) => self.notify_fmt("Couldn't save non-editable PDF: {e}", &[("e", &e)]),
        }
    }
}
