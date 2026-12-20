//! Save the active document as a flat, non-editable raster PDF (`_fixiert.pdf`).
//!
//! Renders every page (including unsaved edits, cover sheets, stamps, filled forms, visible markup
//! and visible layers) on a background worker thread, shows a cancellable progress card, and
//! publishes the completed PDF atomically from the UI thread after rechecking that no open
//! document now uses the destination path and that the target file was not modified externally.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use egui::{Align, Layout};
use pdfcraft_engine::fixed_pdf::{
    COMPACT_FIXED_DPI, DEFAULT_FIXED_DPI, DEFAULT_FIXED_JPEG_QUALITY, FixedPdfError, FixedPdfOptions, FixedPdfResult, SMALL_FIXED_DPI,
    build_fixed_pdf, fixed_pdf_filename, same_destination, validate_options,
};

use crate::panels::human_size;
use crate::theme::{self, Tokens};
use crate::{PdfCraftApp, widgets};

/// Resolution preset offered in `Dialog::SaveFixed`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FixedPdfPreset {
    /// 300 DPI — sharpest fine numbers, cover sheets and stamps.
    #[default]
    Standard,
    /// 200 DPI — usually smaller files for bank/ELSTER upload limits.
    Compact,
    /// 150 DPI — smallest files, e.g. for email attachment limits.
    Small,
}

impl FixedPdfPreset {
    /// Target rendering resolution in DPI for this preset.
    pub fn dpi(self) -> f64 {
        match self {
            Self::Standard => DEFAULT_FIXED_DPI,
            Self::Compact => COMPACT_FIXED_DPI,
            Self::Small => SMALL_FIXED_DPI,
        }
    }
}

/// Dialog state for `Dialog::SaveFixed`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FixedPdfDraft {
    /// Resolution preset: Standard (300 DPI), Compact (200 DPI), or Small (150 DPI).
    pub preset: FixedPdfPreset,
    /// Unchecked by default: flat raster pages already prevent editing/moving content.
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
            dpi: self.preset.dpi(),
            jpeg_quality: DEFAULT_FIXED_JPEG_QUALITY,
            lock_permissions: self.lock_permissions,
            permissions_password: (!self.permissions_password.is_empty()).then(|| self.permissions_password.clone()),
        }
    }

    /// Why Save As is disabled, if it is.
    pub fn problem(&self) -> Option<String> {
        validate_options(&self.options()).err().map(|e| localize_error(&e, self.preset))
    }
}

fn localize_error(err: &FixedPdfError, preset: FixedPdfPreset) -> String {
    match err {
        FixedPdfError::InvalidDpi => tl!("Resolution must be between 72 and 600 DPI.").to_string(),
        FixedPdfError::InvalidQuality => tl!("Image quality must be between 50 and 100.").to_string(),
        FixedPdfError::InvalidPassword(detail) => crate::i18n::fmt(tl!("Invalid permissions password: {e}"), &[("e", detail)]),
        FixedPdfError::NoPages => tl!("The document has no pages.").to_string(),
        FixedPdfError::Cancelled => tl!("Non-editable PDF cancelled").to_string(),
        FixedPdfError::RenderPage { page, detail } => {
            crate::i18n::fmt(tl!("Page {page} could not be rendered: {e}"), &[("page", &page.to_string()), ("e", detail)])
        }
        FixedPdfError::ContentTruncated { page } => {
            crate::i18n::fmt(tl!("Page {page} could not be rendered completely, so no file was written."), &[("page", &page.to_string())])
        }
        FixedPdfError::InvalidDimensions { page } => {
            crate::i18n::fmt(tl!("Page {page} has invalid page dimensions."), &[("page", &page.to_string())])
        }
        FixedPdfError::DimensionsTooLarge { page } => {
            crate::i18n::fmt(tl!("Page {page} exceeds the maximum PDF page size."), &[("page", &page.to_string())])
        }
        FixedPdfError::SizeLimitExceeded { limit_mib, page } => {
            let tpl = match preset {
                FixedPdfPreset::Standard => {
                    tl!("The file exceeded the {limit} MiB limit at page {page}. Try Compact (200 DPI), Small (150 DPI) or split the document.")
                }
                FixedPdfPreset::Compact => {
                    tl!("The file exceeded the {limit} MiB limit at page {page}. Try Small (150 DPI) or split the document.")
                }
                FixedPdfPreset::Small => {
                    tl!("The file exceeded the {limit} MiB limit at page {page}. Split the document into smaller parts.")
                }
            };
            crate::i18n::fmt(tpl, &[("limit", &limit_mib.to_string()), ("page", &page.to_string())])
        }
        FixedPdfError::OutOfMemory => tl!("Not enough memory to create the non-editable PDF.").to_string(),
        FixedPdfError::NoRandomness => tl!("Could not generate a secure random password.").to_string(),
        FixedPdfError::HiddenCommentsFilterFailed => {
            tl!("Could not filter hidden comments on every page while preserving Fill & Sign entries. Show comments before exporting.").to_string()
        }
        FixedPdfError::Encode(detail) => crate::i18n::fmt(tl!("Could not encode the page image: {e}"), &[("e", detail)]),
        FixedPdfError::Pdf(detail) => crate::i18n::fmt(tl!("Could not write the non-editable PDF: {e}"), &[("e", detail)]),
    }
}

enum FixedPdfState {
    Running { done: usize, total: usize },
    Ready(Result<FixedPdfResult, FixedPdfError>),
}

/// Owns a running fixed-PDF background job and cancels its worker if the app drops.
pub(crate) struct FixedPdfJob {
    dest: PathBuf,
    initial_stamp: Option<crate::file_watch::Stamp>,
    preset: FixedPdfPreset,
    state: Arc<Mutex<FixedPdfState>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for FixedPdfJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

pub(crate) fn body(ui: &mut egui::Ui, app: &mut PdfCraftApp, t: &Tokens) -> (bool, bool) {
    ui.set_width(450.0);
    let active_id = app.active_ids().map(|(_, id)| id);
    let has_doc = active_id.is_some();
    let comments_hidden = active_id.and_then(|id| app.session.get(id)).is_some_and(|d| d.comments_hidden());
    let busy = app.fixed_pdf_job.is_some();
    let d = &mut app.fixed_pdf_draft;

    ui.label(egui::RichText::new(tl!("Save as non-editable PDF")).font(theme::semibold(18.0)));
    ui.add_space(6.0);
    ui.label(tl!(
        "Every page is saved as a flat image so text, numbers, cover sheets and stamps cannot be edited or moved. The open document stays unchanged."
    ));
    if comments_hidden {
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(tl!(
                "Comments are currently hidden and will not be included in the copy. Your own Fill & Sign entries remain included."
            ))
            .small()
            .color(t.text_muted),
        );
    }
    ui.add_space(10.0);

    ui.label(egui::RichText::new(tl!("Resolution")).font(theme::semibold(12.5)));
    ui.add_space(2.0);
    widgets::radio_value(ui, &mut d.preset, FixedPdfPreset::Standard, tl!("Standard (300 DPI — best sharpness)"));
    widgets::radio_value(ui, &mut d.preset, FixedPdfPreset::Compact, tl!("Compact (200 DPI — usually smaller file for portals)"));
    widgets::radio_value(ui, &mut d.preset, FixedPdfPreset::Small, tl!("Small (150 DPI — usually smallest file, e.g. for email)"));
    ui.add_space(10.0);

    ui.add(widgets::checkbox(&mut d.lock_permissions, tl!("Also lock document permissions (permissions password)")));
    ui.horizontal(|ui| {
        ui.add_space(22.0);
        ui.label(
            egui::RichText::new(tl!(
                "Not required — pages are already fixed as flat images. Some portals (e.g. banks, ELSTER) reject password-protected PDFs."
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
    } else if app.optimize_run.is_some() {
        Some(tl!("Optimization is already running").to_string())
    } else if app.scan_clean_run.is_some() {
        Some(tl!("Scanned pages are already being enhanced").to_string())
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

    /// Stop a running non-editable PDF export (nothing is written).
    pub fn cancel_fixed_pdf(&mut self) {
        let Some(job) = self.fixed_pdf_job.as_ref() else { return };
        job.cancel.store(true, Ordering::Release);
        if let Some(notice) = self.progress_notice.as_mut()
            && notice.owner == widgets::ProgressOwner::FixedPdf
        {
            notice.label = tl!("Cancelling…").to_string();
            notice.cancellable = false;
        }
    }

    /// Start saving the active document as a non-editable PDF with the dialog's settings.
    pub(crate) fn start_save_fixed(&mut self) {
        let draft = std::mem::take(&mut self.fixed_pdf_draft);
        if self.fixed_pdf_job.is_some() {
            self.notify_tr("A non-editable PDF is already being created. Wait for it to finish before starting another.");
            return;
        }
        // Cancellable background jobs share the progress card so each must always keep Cancel visible.
        if self.optimize_run.is_some() {
            self.notify_tr("Optimization is already running");
            return;
        }
        if self.scan_clean_run.is_some() {
            self.notify_tr("Scanned pages are already being enhanced");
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
        let preset = draft.preset;
        let opts = draft.options();

        let start = move |app: &mut Self, dest: PathBuf, inline: bool| {
            if app.fixed_pdf_job.is_some() {
                app.notify_tr("A non-editable PDF is already being created. Wait for it to finish before starting another.");
                return;
            }
            if app.optimize_run.is_some() {
                app.notify_tr("Optimization is already running");
                return;
            }
            if app.scan_clean_run.is_some() {
                app.notify_tr("Scanned pages are already being enhanced");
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
                .unwrap_or_else(|_| Err(FixedPdfError::Pdf("rendering failed unexpectedly".into())));
                let mut guard = st.lock().unwrap_or_else(PoisonError::into_inner);
                *guard = FixedPdfState::Ready(outcome);
            };
            app.fixed_pdf_job = Some(FixedPdfJob { dest, initial_stamp, preset, state, cancel });
            if inline {
                work();
                app.poll_fixed_pdf(true);
            } else if let Err(e) = std::thread::Builder::new().name("pdfcraft-fixed-pdf".into()).spawn(work) {
                app.fixed_pdf_job = None;
                app.notify_fmt("Couldn't save non-editable PDF: {e}", &[("e", &e.to_string())]);
            } else {
                app.poll_fixed_pdf(false);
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

    /// Show fixed-PDF progress card (with Cancel), and atomically publish the finished PDF once
    /// its worker completes. When `after_progress_input` is `false` (called in `logic()` before UI
    /// widgets run), a cancellable fixed-PDF card is on screen, AND a real UI pass (`run_ui`) is
    /// currently in progress (`app::frame::in_ui_pass`), defer consuming `Ready` to `show_progress`
    /// in this same frame so Cancel input is always processed before writing. During logic-only
    /// ticks (`run_logic` — hidden, minimized, occluded, or missed-redraw ticks where `ui()` does
    /// not run), publish immediately.
    pub(crate) fn poll_fixed_pdf(&mut self, after_progress_input: bool) {
        let in_ui_pass = self.ctx.as_ref().is_some_and(crate::app::frame::in_ui_pass);
        let can_show_cancel = self.progress_notice.as_ref().is_some_and(|p| p.owner == widgets::ProgressOwner::FixedPdf && p.cancellable);
        let defer_ready = !after_progress_input && can_show_cancel && in_ui_pass;
        let running = {
            let Some(job) = self.fixed_pdf_job.as_ref() else { return };
            let mut guard = job.state.lock().unwrap_or_else(PoisonError::into_inner);
            match &*guard {
                FixedPdfState::Running { done, total } => Err((*done, *total, job.cancel.load(Ordering::Acquire))),
                FixedPdfState::Ready(_) if defer_ready => return,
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
            Err((d, t, cancelling)) => {
                // Show the cancellable progress card unless another job currently owns it.
                let label = if cancelling {
                    tl!("Cancelling…").to_string()
                } else if t > 1 {
                    crate::i18n::fmt(tl!("Creating non-editable PDF… {d} of {t}"), &[("d", &d.to_string()), ("t", &t.to_string())])
                } else {
                    tl!("Creating non-editable PDF…").to_string()
                };
                let fraction = if t > 0 { (d as f32 / t as f32).clamp(0.0, 1.0) } else { 0.0 };
                self.set_progress_notice(widgets::ProgressOwner::FixedPdf, label, fraction, !cancelling);
                if let Some(ctx) = &self.ctx {
                    ctx.request_repaint_after(std::time::Duration::from_millis(50));
                }
                return;
            }
            Ok(res) => res,
        };
        let Some(job) = self.fixed_pdf_job.take() else { return };
        self.clear_progress_notice(widgets::ProgressOwner::FixedPdf);
        // Honor cancellation even if the worker had just finished serializing/encrypting before
        // this poll ran, so Cancel never writes the destination file.
        if job.cancel.load(Ordering::Acquire) {
            self.notify_tr("Non-editable PDF cancelled");
            return;
        }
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
            Err(FixedPdfError::Cancelled) => self.notify_tr("Non-editable PDF cancelled"),
            Err(e) => {
                let localized = localize_error(&e, job.preset);
                self.notify_fmt("Couldn't save non-editable PDF: {e}", &[("e", &localized)]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use egui_kittest::Harness;
    use egui_kittest::kittest::{NodeT, Queryable};

    use super::*;

    #[test]
    fn progress_card_shows_cancel_and_cancels_fixed_pdf_job() {
        let state = Arc::new(Mutex::new(FixedPdfState::Running { done: 2, total: 10 }));
        let cancel = Arc::new(AtomicBool::new(false));
        let mut h = Harness::builder().with_size(egui::vec2(1200.0, 800.0)).with_step_dt(0.25).build_eframe({
            let state = state.clone();
            let cancel = cancel.clone();
            move |_cc| {
                let mut app = PdfCraftApp::new();
                app.set_option("language", "en").unwrap();
                app.fixed_pdf_job = Some(FixedPdfJob {
                    dest: PathBuf::from("out_fixiert.pdf"),
                    initial_stamp: None,
                    preset: FixedPdfPreset::Standard,
                    state,
                    cancel,
                });
                app
            }
        });
        h.run_steps(4);
        let shown = h.state().progress_notice.clone().expect("progress card must appear");
        assert_eq!(shown.owner, widgets::ProgressOwner::FixedPdf);
        assert!(shown.cancellable, "cancel button must be offered");
        assert!(shown.label.contains("2 of 10"), "{}", shown.label);

        h.get_by_label("Cancel").click();
        h.run_steps(2);
        assert!(cancel.load(Ordering::Acquire), "Cancel click must signal worker cancellation");

        *state.lock().unwrap() = FixedPdfState::Ready(Err(FixedPdfError::Cancelled));
        h.run_steps(2);
        assert!(h.state().fixed_pdf_job.is_none());
        assert!(h.state().progress_notice.is_none());
        assert_eq!(h.state().toast.as_ref().map(|t| t.0.as_str()), Some("Non-editable PDF cancelled"));
    }

    #[test]
    fn cancel_after_worker_finishes_does_not_write_destination() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-fixed-cancel-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("should_not_exist_fixiert.pdf");

        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        let cancel = Arc::new(AtomicBool::new(true));
        let ready = FixedPdfResult { bytes: b"%PDF-1.7\n".to_vec(), pages: 1, lowered_pages: 0, lowest_dpi: None, locked: false, warnings: vec![] };
        let state = Arc::new(Mutex::new(FixedPdfState::Ready(Ok(ready))));
        app.fixed_pdf_job = Some(FixedPdfJob { dest: dest.clone(), initial_stamp: None, preset: FixedPdfPreset::Standard, state, cancel });
        app.poll_fixed_pdf(true);

        assert!(!dest.exists(), "cancelled job must never write the destination file");
        assert!(app.fixed_pdf_job.is_none());
        assert_eq!(app.toast.as_ref().map(|t| t.0.as_str()), Some("Non-editable PDF cancelled"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_click_completing_as_worker_finishes_does_not_write_destination() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-fixed-cancel-click-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("click_race_fixiert.pdf");

        let state = Arc::new(Mutex::new(FixedPdfState::Running { done: 4, total: 5 }));
        let cancel = Arc::new(AtomicBool::new(false));
        let mut h = Harness::builder().with_size(egui::vec2(1200.0, 800.0)).with_step_dt(0.25).build_eframe({
            let dest = dest.clone();
            let state = state.clone();
            let cancel = cancel.clone();
            move |_cc| {
                let mut app = PdfCraftApp::new();
                app.set_option("language", "en").unwrap();
                app.fixed_pdf_job = Some(FixedPdfJob { dest, initial_stamp: None, preset: FixedPdfPreset::Standard, state, cancel });
                app
            }
        });
        h.run_steps(4);
        assert_eq!(h.state().progress_notice.as_ref().map(|p| p.owner), Some(widgets::ProgressOwner::FixedPdf));

        // Press pointer down on Cancel.
        let cancel_center = h.get_by_label("Cancel").rect().center();
        h.input_mut().events.push(egui::Event::PointerMoved(cancel_center));
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: cancel_center,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        h.run_steps(1);

        // Worker completes successfully while Cancel is being clicked (between press and release).
        let ready = FixedPdfResult { bytes: b"%PDF-1.7\n".to_vec(), pages: 1, lowered_pages: 0, lowest_dpi: None, locked: false, warnings: vec![] };
        *state.lock().unwrap() = FixedPdfState::Ready(Ok(ready));

        // Release pointer on Cancel on the very next frame: must honour Cancel and NOT write.
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: cancel_center,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        h.run_steps(2);

        assert!(!dest.exists(), "destination must stay untouched when Cancel click finishes as worker completes");
        assert!(h.state().fixed_pdf_job.is_none());
        assert!(h.state().progress_notice.is_none());
        assert_eq!(h.state().toast.as_ref().map(|t| t.0.as_str()), Some("Non-editable PDF cancelled"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ready_fixed_pdf_publishes_on_logic_tick_when_window_is_hidden() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-fixed-hidden-win-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("hidden_window_fixiert.pdf");

        let state = Arc::new(Mutex::new(FixedPdfState::Running { done: 1, total: 2 }));
        let cancel = Arc::new(AtomicBool::new(false));
        let mut h = Harness::builder().with_size(egui::vec2(1200.0, 800.0)).with_step_dt(0.25).build_eframe({
            let dest = dest.clone();
            let state = state.clone();
            let cancel = cancel.clone();
            move |_cc| {
                let mut app = PdfCraftApp::new();
                app.set_option("language", "en").unwrap();
                app.fixed_pdf_job = Some(FixedPdfJob { dest, initial_stamp: None, preset: FixedPdfPreset::Standard, state, cancel });
                app
            }
        });
        h.run_steps(2);
        assert_eq!(h.state().progress_notice.as_ref().map(|p| p.owner), Some(widgets::ProgressOwner::FixedPdf));

        // Simulate a stale pointer event followed by a SINGLE logic-only tick even while the
        // window still reports visible (as in the software runner's missed-redraw path): because
        // `run_logic` does not run `ui()`, the finished export must publish immediately.
        let mut stale_click = egui::RawInput::default();
        stale_click.events.push(egui::Event::PointerButton {
            pos: egui::pos2(10.0, 10.0),
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        let ctx = h.ctx.clone();
        ctx.run_ui(stale_click, |_| {}).textures_delta.clear();

        let ready = FixedPdfResult { bytes: b"%PDF-1.7\n".to_vec(), pages: 1, lowered_pages: 0, lowest_dpi: None, locked: false, warnings: vec![] };
        *state.lock().unwrap() = FixedPdfState::Ready(Ok(ready));

        let visible_logic_only = egui::RawInput::default();
        let _ = ctx.run_logic(&visible_logic_only, |_| {
            h.state_mut().poll_fixed_pdf(false);
        });

        assert!(dest.exists(), "finished export must publish immediately on a logic-only tick even if window reports visible");
        assert!(h.state().fixed_pdf_job.is_none());
        assert!(h.state().progress_notice.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restored_window_with_cancel_click_after_hidden_tick_does_not_write_destination() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-fixed-restore-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("restore_cancel_fixiert.pdf");

        let state = Arc::new(Mutex::new(FixedPdfState::Running { done: 1, total: 2 }));
        let cancel = Arc::new(AtomicBool::new(false));
        let mut h = Harness::builder().with_size(egui::vec2(1200.0, 800.0)).with_step_dt(0.25).build_eframe({
            let dest = dest.clone();
            let state = state.clone();
            let cancel = cancel.clone();
            move |_cc| {
                let mut app = PdfCraftApp::new();
                app.set_option("language", "en").unwrap();
                app.fixed_pdf_job = Some(FixedPdfJob { dest, initial_stamp: None, preset: FixedPdfPreset::Standard, state, cancel });
                app
            }
        });
        h.run_steps(4);
        let cancel_id = egui::accesskit::NodeId((u128::from(h.get_by_label("Cancel").accesskit_node().id()) >> 64) as u64);

        // One minimized logic-only tick runs while the worker is still in progress.
        let mut minimized = egui::RawInput::default();
        if let Some(vp) = minimized.viewports.get_mut(&egui::ViewportId::ROOT) {
            vp.minimized = Some(true);
        }
        let ctx = h.ctx.clone();
        let _ = ctx.run_logic(&minimized, |_| {
            h.state_mut().poll_fixed_pdf(false);
        });

        // Worker completes right as the window restores and receives a Cancel click in `run_ui`.
        let ready = FixedPdfResult { bytes: b"%PDF-1.7\n".to_vec(), pages: 1, lowered_pages: 0, lowest_dpi: None, locked: false, warnings: vec![] };
        *state.lock().unwrap() = FixedPdfState::Ready(Ok(ready));
        h.input_mut().events.push(egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
            action: egui::accesskit::Action::Click,
            target_tree: egui::accesskit::TreeId::ROOT,
            target_node: cancel_id,
            data: None,
        }));
        h.run_steps(2);

        assert!(!dest.exists(), "restored window with Cancel click must not write destination");
        assert!(h.state().fixed_pdf_job.is_none());
        assert_eq!(h.state().toast.as_ref().map(|t| t.0.as_str()), Some("Non-editable PDF cancelled"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn accesskit_cancel_as_worker_finishes_does_not_write_destination() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-fixed-accesskit-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("accesskit_cancel_fixiert.pdf");

        let state = Arc::new(Mutex::new(FixedPdfState::Running { done: 4, total: 5 }));
        let cancel = Arc::new(AtomicBool::new(false));
        let mut h = Harness::builder().with_size(egui::vec2(1200.0, 800.0)).with_step_dt(0.25).build_eframe({
            let dest = dest.clone();
            let state = state.clone();
            let cancel = cancel.clone();
            move |_cc| {
                let mut app = PdfCraftApp::new();
                app.set_option("language", "en").unwrap();
                app.fixed_pdf_job = Some(FixedPdfJob { dest, initial_stamp: None, preset: FixedPdfPreset::Standard, state, cancel });
                app
            }
        });
        h.run_steps(4);
        let cancel_id = egui::accesskit::NodeId((u128::from(h.get_by_label("Cancel").accesskit_node().id()) >> 64) as u64);

        // Worker finishes right as an AccessKit click arrives for Cancel on the same frame.
        let ready = FixedPdfResult { bytes: b"%PDF-1.7\n".to_vec(), pages: 1, lowered_pages: 0, lowest_dpi: None, locked: false, warnings: vec![] };
        *state.lock().unwrap() = FixedPdfState::Ready(Ok(ready));
        h.input_mut().events.push(egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
            action: egui::accesskit::Action::Click,
            target_tree: egui::accesskit::TreeId::ROOT,
            target_node: cancel_id,
            data: None,
        }));
        h.run_steps(2);

        assert!(!dest.exists(), "AccessKit Cancel arriving as worker completes must not write destination");
        assert!(h.state().fixed_pdf_job.is_none());
        assert_eq!(h.state().toast.as_ref().map(|t| t.0.as_str()), Some("Non-editable PDF cancelled"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fixed_pdf_and_optimize_are_mutually_exclusive_and_preempt_print() {
        use crate::workflows::optimize_ui::{OptimizeProgress, OptimizeRun};
        use pdfcraft_engine::optimizer::OptimizeStage;

        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.open_bytes("notes.txt", None, b"hello".to_vec()).unwrap();
        let (_, doc) = app.active_ids().unwrap();

        // While Optimize is running, start_save_fixed refuses cleanly.
        let opt_progress = Arc::new(Mutex::new(OptimizeProgress { stage: OptimizeStage::Images { done: 1, total: 5 }, ..Default::default() }));
        app.optimize_run = Some(OptimizeRun { doc, destination: None, progress: opt_progress });
        app.fixed_pdf_path_override = Some("blocked_fixiert.pdf".into());
        app.start_save_fixed();
        assert!(app.fixed_pdf_job.is_none(), "FixedPdf must not start while Optimize is active");
        assert_eq!(app.toast.as_ref().map(|t| t.0.as_str()), Some("Optimization is already running"));
        app.optimize_run = None;

        // Non-cancellable Print card is preempted by FixedPdf so Cancel is always shown.
        app.set_progress_notice(widgets::ProgressOwner::Print, "Sending to Office…".into(), 0.2, false);
        let state = Arc::new(Mutex::new(FixedPdfState::Running { done: 1, total: 5 }));
        let cancel = Arc::new(AtomicBool::new(false));
        app.fixed_pdf_job =
            Some(FixedPdfJob { dest: PathBuf::from("preempt_fixiert.pdf"), initial_stamp: None, preset: FixedPdfPreset::Standard, state, cancel });
        app.poll_fixed_pdf(false);
        assert_eq!(app.progress_notice.as_ref().map(|p| p.owner), Some(widgets::ProgressOwner::FixedPdf));
        assert!(app.progress_notice.as_ref().is_some_and(|p| p.cancellable));

        // While FixedPdf is running, Optimize refuses cleanly.
        app.run_optimize(doc, &pdfcraft_engine::optimize::Settings::default(), &[], None);
        assert!(app.optimize_run.is_none(), "Optimize must not start while FixedPdf is active");
    }

    #[test]
    fn cancel_on_progress_card_only_cancels_its_owner() {
        use crate::workflows::optimize_ui::{OptimizeProgress, OptimizeRun};
        use pdfcraft_engine::optimizer::OptimizeStage;

        let opt_progress = Arc::new(Mutex::new(OptimizeProgress { stage: OptimizeStage::Images { done: 1, total: 5 }, ..Default::default() }));
        let fixed_state = Arc::new(Mutex::new(FixedPdfState::Running { done: 2, total: 10 }));
        let fixed_cancel = Arc::new(AtomicBool::new(false));

        let mut h = Harness::builder().with_size(egui::vec2(1200.0, 800.0)).with_step_dt(0.25).build_eframe({
            let opt_progress = opt_progress.clone();
            let fixed_state = fixed_state.clone();
            let fixed_cancel = fixed_cancel.clone();
            move |_cc| {
                let mut app = PdfCraftApp::new();
                app.set_option("language", "en").unwrap();
                app.open_bytes("notes.txt", None, b"hello".to_vec()).unwrap();
                let (_, doc) = app.active_ids().unwrap();
                // Optimization starts first and owns the shared progress card.
                app.optimize_run = Some(OptimizeRun { doc, destination: None, progress: opt_progress });
                app.poll_optimize();
                // Even if another job existed concurrently, Cancel routes only to the card's owner.
                app.fixed_pdf_job = Some(FixedPdfJob {
                    dest: PathBuf::from("concurrent_fixiert.pdf"),
                    initial_stamp: None,
                    preset: FixedPdfPreset::Standard,
                    state: fixed_state,
                    cancel: fixed_cancel,
                });
                app
            }
        });
        h.run_steps(4);
        assert_eq!(h.state().progress_notice.as_ref().map(|p| p.owner), Some(widgets::ProgressOwner::Optimize));

        // Clicking Cancel on Optimize's card must cancel Optimize only, leaving FixedPdf untouched.
        h.get_by_label("Cancel").click();
        h.run_steps(2);
        assert!(opt_progress.lock().unwrap().cancel, "Optimize must be cancelled");
        assert!(!fixed_cancel.load(Ordering::Acquire), "FixedPdf must not be cancelled when Optimize owns the card");

        // Once Optimize finishes and releases the card, FixedPdf takes ownership and its Cancel works.
        opt_progress.lock().unwrap().result = Some(Err(pdfcraft_engine::EditError::Cancelled));
        h.run_steps(4);
        assert_eq!(h.state().progress_notice.as_ref().map(|p| p.owner), Some(widgets::ProgressOwner::FixedPdf));
        h.get_by_label("Cancel").click();
        h.run_steps(2);
        assert!(fixed_cancel.load(Ordering::Acquire), "FixedPdf must be cancelled once it owns the card");
    }

    #[test]
    fn queued_save_fixed_waits_for_running_fixed_pdf_job() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-queued-fixed-job-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.pdf");
        let b = dir.join("b.pdf");
        let fixture = include_bytes!("../../tests/data/form.pdf");
        std::fs::write(&a, fixture).unwrap();
        std::fs::write(&b, fixture).unwrap();
        let state = Arc::new(Mutex::new(FixedPdfState::Running { done: 0, total: 1 }));
        let cancel = Arc::new(AtomicBool::new(false));
        let queue = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let q = queue.clone();
        let a_str = a.to_string_lossy().into_owned();
        let b_str = b.to_string_lossy().into_owned();
        let mut h = egui_kittest::Harness::new_eframe({
            let state = state.clone();
            let cancel = cancel.clone();
            let a_str = a_str.clone();
            let b_str = b_str.clone();
            let out_a = dir.join("a_fixiert.pdf");
            move |_| {
                let mut app = PdfCraftApp::new();
                app.set_option("language", "en").unwrap();
                app.open_path(&a_str);
                app.open_path(&b_str);
                app.active = Some(0);
                app.os_events = Some(Box::new(move || q.borrow_mut().drain(..).collect()));
                app.fixed_pdf_job = Some(FixedPdfJob { dest: out_a, initial_stamp: None, preset: FixedPdfPreset::Standard, state, cancel });
                app
            }
        });
        h.run_steps(2);
        // SaveFixed for b.pdf arrives while a.pdf's fixed-PDF job is still running: it must wait
        // without switching tabs, dropping the request, or showing a busy error toast.
        queue.borrow_mut().push(crate::OsEvent::SaveFixed(vec![b_str]));
        h.run_steps(3);
        assert_eq!(h.state().active, Some(0));
        assert!(h.state().dialog.is_none());
        assert!(h.state().toast.is_none(), "unexpected toast: {:?}", h.state().toast);

        // Once the background job finishes (cancelled), b.pdf activates and shows SaveFixed.
        *state.lock().unwrap() = FixedPdfState::Ready(Err(FixedPdfError::Cancelled));
        h.run_steps(4);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(h.state().fixed_pdf_job.is_none());
        assert_eq!(h.state().active, Some(1));
        assert!(matches!(h.state().dialog, Some(crate::Dialog::SaveFixed)));
    }

    #[test]
    fn size_limit_hint_matches_active_preset() {
        crate::i18n::set_current(crate::i18n::Lang::EN);
        let err = FixedPdfError::SizeLimitExceeded { limit_mib: 200, page: 12 };
        let std_msg = localize_error(&err, FixedPdfPreset::Standard);
        assert!(std_msg.contains("Compact (200 DPI)") && std_msg.contains("Small (150 DPI)"), "{std_msg}");
        let cmp_msg = localize_error(&err, FixedPdfPreset::Compact);
        assert!(!cmp_msg.contains("200 DPI") && cmp_msg.contains("Small (150 DPI)"), "{cmp_msg}");
        let small_msg = localize_error(&err, FixedPdfPreset::Small);
        assert!(!small_msg.contains("200 DPI") && !small_msg.contains("150 DPI"), "{small_msg}");
    }
}
