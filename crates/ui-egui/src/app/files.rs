use super::*;

/// Whether an open's reply asks for a password: the file is encrypted and none, or a wrong one,
/// was given.
fn asks_for_password(kind: &open_worker::ResultKind) -> bool {
    matches!(
        kind,
        open_worker::ResultKind::Prepared { result, .. }
            if matches!(**result, Err(pdfcraft_render::OpenError::NeedsPassword | pdfcraft_render::OpenError::WrongPassword))
    )
}

/// Whether `a` and `b` name the same file: equal, or equal once made absolute against the
/// current directory (links are not resolved, as in `last_session`).
pub(crate) fn same_file(a: &str, b: &str) -> bool {
    a == b || matches!((std::path::absolute(a), std::path::absolute(b)), (Ok(x), Ok(y)) if x == y)
}

/// Outcome error when a child process tries to open a one-shot `--handoff` bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffOpenError {
    /// The source window cancelled the move (e.g. saved or closed the tab) or the bundle was
    /// already removed/consumed; a dedicated `--handoff` child window should exit quietly instead
    /// of showing an empty Home tab.
    CancelledOrMissing,
    /// Opening the handed-off bundle failed for another reason (a UI notice was already shown).
    Failed(String),
}

impl std::fmt::Display for HandoffOpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CancelledOrMissing => f.write_str("handoff cancelled or already removed"),
            Self::Failed(msg) => f.write_str(msg),
        }
    }
}

impl PdfCraftApp {
    /// Open a document the way it asks to be opened: navigation panel, layout, magnification,
    /// page and the place on it (Document Properties ▸ Initial View, `/OpenAction`). With Always
    /// use my default zoom and page layout on, the layout and magnification stay at the defaults
    /// the view opened with, and the view goes to the opening page's top.
    fn apply_initial_view(&mut self, index: usize, v: &pdfcraft_engine::InitialView) {
        use pdfcraft_engine::{InitialLayout as L, Magnification as M, Navigation as N};
        let pages = self.session.get(self.views[index].id).map_or(0, |d| d.info.pages.len());
        // A right panel the user closed stays closed, whatever the document asks for (#2884).
        // A document that asks for full screen gets the panel it names for outside it
        // (`/NonFullScreenPageMode`, Table 147), there when the prompt is declined or full
        // screen is left.
        let navigation = if v.full_screen { v.non_full_screen } else { v.navigation };
        if self.active == Some(index) && !self.right_panel_closed {
            match navigation {
                N::PageOnly => {}
                N::Bookmarks => self.right = Some(RightPanel::Bookmarks),
                N::Pages => self.right = Some(RightPanel::Pages),
                N::Attachments => self.right = Some(RightPanel::Attachments),
                N::Layers => self.right = Some(RightPanel::Layers),
            }
        }
        let view = &mut self.views[index];
        if !self.always_default_view {
            match v.layout {
                // The view opened in Default page display already.
                L::Default => {}
                L::SinglePage => (view.layout, view.continuous) = (canvas::PageLayout::Single, false),
                L::SinglePageContinuous => (view.layout, view.continuous) = (canvas::PageLayout::Single, true),
                L::TwoUp => (view.layout, view.continuous) = (canvas::PageLayout::TwoUp, false),
                L::TwoUpContinuous => (view.layout, view.continuous) = (canvas::PageLayout::TwoUp, true),
                L::TwoUpCoverPage => {
                    (view.layout, view.continuous, view.cover) = (canvas::PageLayout::TwoUp, false, true);
                }
                L::TwoUpContinuousCoverPage => {
                    (view.layout, view.continuous, view.cover) = (canvas::PageLayout::TwoUp, true, true);
                }
            }
            match v.magnification {
                // The view opened at the default zoom already.
                M::Default => {}
                M::ActualSize => view.set_zoom(1.0),
                M::Percent(p) => view.set_zoom((p / 100.0) as f32),
                M::FitPage | M::FitVisible => view.fit = canvas::Fit::Page,
                M::FitWidth => view.fit = canvas::Fit::Width,
                M::FitHeight => view.fit = canvas::Fit::Height,
            }
        }
        // The opening destination (`/OpenAction`, named destinations resolved): its page, and
        // where on it and how large, as a bookmark or link to it would (ISO 32000-2 Table 149).
        // With the default view kept, only the page.
        let info = self.session.get(view.id).map(|d| &d.info);
        match info.and_then(|i| i.open_dest.filter(|(page, _)| *page < pages).map(|d| (i, d))) {
            Some((info, (page, dest))) if !self.always_default_view => view.go_to_dest(page, dest, info),
            Some((_, (page, _))) => {
                if page > 0 {
                    view.go_to_page(page);
                }
            }
            None if v.page > 0 && v.page < pages => view.go_to_page(v.page),
            None => {}
        }
    }

    /// Open a document and make it the active tab. Encrypted files raise the password prompt.
    pub fn open_bytes(&mut self, name: &str, path: Option<String>, bytes: Vec<u8>) -> Result<(), String> {
        self.startup_superseded = true;
        self.open_bytes_with_focus(name, path, bytes, true)
    }

    /// Open recovery snapshot bytes inline, skipping XFA open-time dataset import and opening
    /// scripts when `xfa_initialized` is set so user edits survive crash recovery.
    pub(crate) fn open_recovered_bytes(&mut self, name: &str, bytes: Vec<u8>, xfa_initialized: bool) -> Result<(), String> {
        self.startup_superseded = true;
        self.apply_status_captions(i18n::Lang::from_pref(&self.language));
        self.try_open_with_xfa_mode(name, None, std::sync::Arc::new(bytes), None, true, xfa_initialized)
    }

    pub(super) fn open_bytes_with_focus(&mut self, name: &str, path: Option<String>, bytes: Vec<u8>, activate: bool) -> Result<(), String> {
        // Files opened before the first frame (the ones named at startup) are drawn once, in the
        // interface language, rather than in English and again when the frame applies it.
        self.apply_status_captions(i18n::Lang::from_pref(&self.language));
        // Images and text files become new, unsaved PDFs (Create a PDF).
        let active = self.active;
        let bytes = std::sync::Arc::new(bytes);
        if let Some(r) = self.open_converted(name, &bytes) {
            if !activate {
                self.active = active;
            }
            return r;
        }
        self.try_open(name, path, bytes, None, activate)
    }

    /// Hand `request` to the background open worker (started on first use); the result arrives
    /// later as a pending open, under the returned token.
    pub(crate) fn schedule_open(&mut self, request: OpenRequest) -> Result<u64, String> {
        self.schedule_open_with_priority(request, false)
    }

    pub(crate) fn schedule_open_priority(&mut self, request: OpenRequest) -> Result<u64, String> {
        self.schedule_open_with_priority(request, true)
    }

    fn schedule_open_with_priority(&mut self, request: OpenRequest, priority: bool) -> Result<u64, String> {
        if self.open_worker.is_none() {
            self.open_worker = Some(
                open_worker::OpenWorker::new(
                    #[cfg(test)]
                    self.open_prepare_gate.clone(),
                )
                .map_err(|e| format!("couldn't start the document-open worker: {e}"))?,
            );
        }
        let token = self.next_open_token.wrapping_add(1);
        let worker = self.open_worker.as_ref().ok_or("the document-open worker is unavailable")?;
        if let Some(ctx) = &self.ctx {
            worker.set_context(ctx);
        }
        // A new document opens with the remembered Highlight fields, which its scripts read; the
        // session keeps the document in front's. Recovered XFA snapshots skip open-time scripts so
        // initialize/calculate handlers cannot overwrite recovered user edits.
        let mut context = self.session.open_context().with_highlight(self.view_defaults.highlight_fields);
        if request.recovered.as_ref().is_some_and(|m| m.xfa_initialized) {
            context = context.without_xfa_on_open();
        }
        let receiver = if priority {
            worker.submit_priority(token, context, request.name.clone(), request.path.clone(), request.password, request.input)?
        } else {
            worker.submit(token, context, request.name.clone(), request.path.clone(), request.password, request.input)?
        };
        self.next_open_token = token;
        self.pending_opens.push(PendingOpen {
            token,
            receiver,
            name: request.name,
            path: request.path,
            stamp: request.stamp,
            activate: request.activate,
            after_open: request.after_open,
            recovered: request.recovered,
            then: request.then,
            display_override: None,
            launch_options: Vec::new(),
            open_ack: None,
            ready: None,
        });
        Ok(token)
    }

    /// How many opens may wait for the worker: its bound, less one place while a password prompt
    /// is open, so the prompt's retry fits even before the worker has taken any of the others.
    fn open_slots(&self) -> usize {
        open_worker::MAX_QUEUED_OPENS - usize::from(self.password_prompt.is_some())
    }

    /// Whether `command` cannot start right now because an incompatible background job is active.
    fn command_busy(&self, command: Option<&'static str>) -> bool {
        command == Some("file.save_fixed") && (self.fixed_pdf_job.is_some() || self.optimize_run.is_some() || self.scan_clean_run.is_some())
    }

    /// Whether a follow-up command (`then`) must wait until the current dialog, prompt, picker,
    /// actioned open or incompatible background job finishes.
    fn busy_for_then(&self, then: Option<&'static str>) -> bool {
        let Some(command) = then else { return false };
        self.has_blocking_prompt()
            || self.pending_doc_then.is_some()
            || self.pending_opens.iter().any(|p| p.then.is_some())
            || self.command_busy(Some(command))
    }

    fn run_or_defer_doc_then(&mut self, id: DocId, launch_options: Vec<(String, String)>, command: Option<&'static str>) {
        if launch_options.is_empty() && command.is_none() {
            return;
        }
        if self.pending_full_screen == Some(id) || self.pending_destinations.iter().any(|p| p.doc == id) || self.command_busy(command) {
            self.pending_doc_then = Some(crate::PendingDocThen { doc: id, launch_options, command });
        } else {
            if !launch_options.is_empty() {
                self.apply_doc_options(&launch_options);
            }
            if let Some(command) = command {
                self.execute(command);
            }
        }
    }

    fn apply_doc_options(&mut self, options: &[(String, String)]) {
        for (k, v) in options {
            if let Err(e) = self.set_option(k, v) {
                log::warn!("--{k} {v}: {e}");
            }
        }
    }

    /// Hand waiting files to the worker, oldest first, while its queue has room. Every queued
    /// job has a `pending_opens` entry, so fewer entries than [`Self::open_slots`] means room.
    fn submit_deferred_opens(&mut self) {
        let mut queue = std::mem::take(&mut self.deferred_opens);
        while self.deferred_opens.is_empty() && self.pending_opens.len() < self.open_slots() {
            let Some(next) = queue.front() else { break };
            if self.busy_for_then(next.then) || (self.has_blocking_prompt() && self.tab_showing(&next.path).is_some()) {
                break;
            }
            let Some(next) = queue.pop_front() else { break };
            self.open_file_request(&next.path, next.after_open, next.then, next.display_override, next.launch_options, next.open_ack);
        }
        // A file put back (the queue filled again) stays ahead of the ones behind it.
        self.deferred_opens.append(&mut queue);
    }

    pub fn poll_pending_opens(&mut self) {
        if let Some(pending) = &self.pending_doc_then
            && self.pending_full_screen.is_none()
            && !self.has_blocking_prompt()
            && !self.command_busy(pending.command)
            && !self.pending_destinations.iter().any(|p| p.doc == pending.doc)
            && let Some(crate::PendingDocThen { doc, launch_options, command }) = self.pending_doc_then.take()
            && let Some(i) = self.views.iter().position(|v| v.id == doc)
        {
            self.active = Some(i);
            if !launch_options.is_empty() {
                self.apply_doc_options(&launch_options);
            }
            if let Some(command) = command {
                self.execute(command);
            }
        }
        let pending_opens = std::mem::take(&mut self.pending_opens);
        // A retry that is no longer waiting holds nothing back.
        if let Some(token) = self.password_retry
            && !pending_opens.iter().any(|pending| pending.token == token)
        {
            self.password_retry = None;
        }
        let mut remaining = pending_opens.into_iter();
        let mut waiting = Vec::new();
        while let Some(mut pending) = remaining.next() {
            // A tool, password prompt, full-screen prompt or file picker belongs to the document
            // just admitted. Keep later replies queued so another open cannot change its recipient.
            if self.has_blocking_prompt() {
                waiting.push(pending);
                waiting.extend(remaining);
                break;
            }
            // Wait for an active export/enhancement job before running a queued SaveFixed action.
            if self.command_busy(pending.then) {
                waiting.push(pending);
                continue;
            }
            let retry = self.password_retry == Some(pending.token);
            let kind = match pending.ready.take() {
                Some(kind) => kind,
                None => match pending.receiver.try_recv() {
                    Ok(result) if result.token == pending.token => result.kind,
                    Ok(_) | Err(std::sync::mpsc::TryRecvError::Empty) => {
                        waiting.push(pending);
                        continue;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        if retry {
                            self.password_retry = None;
                        }
                        self.notify_fmt("Couldn't open {name}: the background worker stopped", &[("name", &pending.name)]);
                        crate::tab_context::complete_ack(pending.open_ack, false);
                        self.apply_failed_launch_options(&pending.launch_options);
                        continue;
                    }
                },
            };
            // While a closed prompt's password is being tried, a later file that asks for its own
            // password keeps its reply: its prompt would hide the retry's outcome. Others admit.
            if !retry && self.password_retry.is_some() && asks_for_password(&kind) {
                pending.ready = Some(kind);
                waiting.push(pending);
                continue;
            }
            if retry {
                self.password_retry = None;
            }
            self.finish_pending_open(pending, kind);
        }
        // A completion may schedule another open; preserve those requests as well as the
        // earlier waiting replies, without consuming a blocked receiver's result.
        waiting.append(&mut self.pending_opens);
        self.pending_opens = waiting;
        self.submit_deferred_opens();
        self.settle_launch_layout();
    }

    /// Attach deferred launch options to a still-pending earlier CLI file (e.g. a password prompt
    /// or async open from `encrypted.pdf missing.pdf --page 2`) when the final CLI file fails.
    pub fn attach_fallback_launch_options(&mut self, mut options: Vec<(String, String)>) -> bool {
        if options.is_empty() {
            return true;
        }
        if let Some(prompt) = self.password_prompt.as_mut()
            && prompt.launch_options.is_empty()
        {
            prompt.launch_options.append(&mut options);
            return true;
        }
        if let Some(pending) = self.pending_opens.last_mut()
            && pending.launch_options.is_empty()
        {
            pending.launch_options.append(&mut options);
            return true;
        }
        false
    }

    /// Apply launch options when the final startup CLI file fails to open or its password prompt
    /// is cancelled: if an earlier file from the same CLI launch opened (`launch_fallback_doc`),
    /// apply all view and UI options to that tab; otherwise apply only non-document UI options
    /// (such as `--dialog preferences` or `--home on`) without altering restored session tabs.
    pub fn apply_failed_launch_options(&mut self, options: &[(String, String)]) {
        // An earlier open with no launch options of its own (e.g. cancelling a password prompt
        // before the final CLI file runs) must not discard the fallback target owned by the
        // request that carries the launch options.
        if options.is_empty() {
            return;
        }
        if self.launch_fallback_pending && self.attach_fallback_launch_options(options.to_vec()) {
            self.launch_fallback_pending = false;
            return;
        }
        self.launch_fallback_pending = false;
        let fallback = self.launch_fallback_doc.take().and_then(|id| self.views.iter().position(|v| v.id == id));
        if let Some(i) = fallback {
            self.active = Some(i);
            self.apply_doc_options(options);
        } else {
            for (k, v) in options {
                if !Self::is_document_option(k)
                    && let Err(e) = self.set_option(k, v)
                {
                    log::warn!("--{k} {v}: {e}");
                }
            }
        }
    }

    fn finish_pending_open(&mut self, pending: PendingOpen, kind: open_worker::ResultKind) {
        match kind {
            open_worker::ResultKind::ReadFailed(reason) => {
                self.notify_fmt("Couldn't read {name}: {e}", &[("name", &pending.name), ("e", &reason)]);
                crate::tab_context::complete_ack(pending.open_ack, false);
                self.apply_failed_launch_options(&pending.launch_options);
            }
            open_worker::ResultKind::RemoteFailed(reason) => {
                self.notify_fmt("Couldn't follow linked PDF: {reason}", &[("reason", &reason)]);
                crate::tab_context::complete_ack(pending.open_ack, false);
                self.apply_failed_launch_options(&pending.launch_options);
            }
            open_worker::ResultKind::RecoveryFailed(reason) => {
                self.notify_fmt("Couldn't recover {name}: {e}", &[("name", &pending.name), ("e", &reason)]);
                crate::tab_context::complete_ack(pending.open_ack, false);
                self.apply_failed_launch_options(&pending.launch_options);
            }
            open_worker::ResultKind::Failed(reason) => {
                self.notify_fmt("Couldn't open {name}: {reason}", &[("name", &pending.name), ("reason", &reason)]);
                crate::tab_context::complete_ack(pending.open_ack, false);
                self.apply_failed_launch_options(&pending.launch_options);
            }
            open_worker::ResultKind::Conversion(bytes, kind) => match self.open_converted_as(&pending.name, &bytes, kind) {
                Ok(()) => {
                    if let Some((layout, continuous)) = pending.display_override
                        && let Some(view) = self.views.last_mut()
                    {
                        view.set_display(layout, continuous);
                        self.launch_display_target = Some(view.id);
                    }
                    if !pending.launch_options.is_empty() {
                        self.launch_fallback_doc = None;
                        self.apply_doc_options(&pending.launch_options);
                    }
                    let opened_bytes = self.views.last().and_then(|v| self.session.get(v.id)).map(|d| d.bytes.clone());
                    crate::tab_context::complete_ack_bytes(pending.open_ack, true, opened_bytes.as_deref().map(Vec::as_slice));
                    if let Some(command) = pending.then {
                        self.execute(command);
                    }
                }
                Err(error) => {
                    self.notify_fmt("Couldn't open {name}: {e}", &[("name", &pending.name), ("e", &error)]);
                    crate::tab_context::complete_ack(pending.open_ack, false);
                    self.apply_failed_launch_options(&pending.launch_options);
                }
            },
            // Refused as `open_converted` refuses it, from the worker's answer alone.
            open_worker::ResultKind::Removed(format) => {
                // The format alone: a file name is the user's, and stays out of the log.
                log::info!("an opened file was refused as a removed format ({format:?})");
                self.notify_fmt("Couldn't open {name}: {e}", &[("name", &pending.name), ("e", crate::app::unconvertible_reason())]);
                crate::tab_context::complete_ack(pending.open_ack, false);
                self.apply_failed_launch_options(&pending.launch_options);
            }
            open_worker::ResultKind::Prepared { bytes, result } => match *result {
                Ok(prepared) => {
                    let activate = pending.activate || pending.then.is_some();
                    match self.finish_open(&pending.name, pending.path.clone(), bytes.len(), prepared, activate) {
                        Ok(id) => {
                            if pending.path.is_some() {
                                self.watch.known_as(id, pending.stamp);
                            }
                            if let Some(destination) = pending.after_open {
                                self.apply_remote_destination(destination);
                            }
                            if let Some((layout, continuous)) = pending.display_override
                                && let Some(view) = self.views.iter_mut().find(|view| view.id == id)
                            {
                                view.set_display(layout, continuous);
                                self.launch_display_target = Some(id);
                            }
                            if let Some(meta) = &pending.recovered {
                                self.finish_recovery(meta);
                            }
                            let opened_bytes = self.session.get(id).map(|d| d.bytes.clone());
                            crate::tab_context::complete_ack_bytes(pending.open_ack, true, opened_bytes.as_deref().map(Vec::as_slice));
                            if !pending.launch_options.is_empty() {
                                self.launch_fallback_doc = None;
                                self.launch_fallback_pending = false;
                            } else if self.launch_fallback_pending {
                                self.launch_fallback_doc = Some(id);
                            }
                            self.run_or_defer_doc_then(id, pending.launch_options, pending.then);
                        }
                        Err(error) => {
                            self.notify_fmt("Couldn't open {name}: {e}", &[("name", &pending.name), ("e", &error)]);
                            crate::tab_context::complete_ack(pending.open_ack, false);
                            self.apply_failed_launch_options(&pending.launch_options);
                        }
                    }
                }
                Err(error @ (pdfcraft_render::OpenError::NeedsPassword | pdfcraft_render::OpenError::WrongPassword)) => {
                    let password_error =
                        matches!(error, pdfcraft_render::OpenError::WrongPassword).then(|| "Incorrect password. Try again.".to_string());
                    self.password_prompt = Some(PasswordPrompt {
                        name: pending.name,
                        path: pending.path,
                        bytes,
                        stamp: pending.stamp,
                        input: String::new(),
                        error: password_error,
                        activate: pending.activate,
                        recovered: pending.recovered,
                        then: pending.then,
                        after_open: pending.after_open,
                        display_override: pending.display_override,
                        launch_options: pending.launch_options,
                        open_ack: pending.open_ack,
                    });
                }
                Err(error) => {
                    self.notify_fmt("Couldn't open {name}: {e}", &[("name", &pending.name), ("e", &error.to_string())]);
                    crate::tab_context::complete_ack(pending.open_ack, false);
                    self.apply_failed_launch_options(&pending.launch_options);
                }
            },
        }
    }

    /// Open `bytes` on this thread: ask for a password if the document needs one, else add it
    /// as a tab (in front when `activate`).
    fn try_open(
        &mut self,
        name: &str,
        path: Option<String>,
        bytes: std::sync::Arc<Vec<u8>>,
        password: Option<&str>,
        activate: bool,
    ) -> Result<(), String> {
        self.try_open_with_xfa_mode(name, path, bytes, password, activate, false)
    }

    fn try_open_with_xfa_mode(
        &mut self,
        name: &str,
        path: Option<String>,
        bytes: std::sync::Arc<Vec<u8>>,
        password: Option<&str>,
        activate: bool,
        skip_xfa_on_open: bool,
    ) -> Result<(), String> {
        use pdfcraft_render::OpenError;
        // A new document opens with the remembered Highlight fields, which its scripts read; the
        // session keeps the document in front's.
        let mut context = self.session.open_context().with_highlight(self.view_defaults.highlight_fields);
        if skip_xfa_on_open {
            context = context.without_xfa_on_open();
        }
        let prepared = match context.prepare_open(name, path.clone(), bytes.clone(), password) {
            Ok(prepared) => prepared,
            Err(e @ (OpenError::NeedsPassword | OpenError::WrongPassword)) => {
                let error = matches!(e, OpenError::WrongPassword).then(|| "Incorrect password. Try again.".to_string());
                let stamp = path.as_deref().and_then(file_watch::Stamp::at);
                self.password_prompt = Some(PasswordPrompt {
                    name: name.to_string(),
                    path,
                    bytes,
                    stamp,
                    input: String::new(),
                    error,
                    activate,
                    recovered: None,
                    then: None,
                    after_open: None,
                    display_override: None,
                    launch_options: Vec::new(),
                    open_ack: None,
                });
                return Ok(());
            }
            Err(e) => return Err(e.to_string()),
        };
        self.finish_open(name, path, bytes.len(), prepared, activate).map(|_| ())
    }

    /// Add a prepared document as a tab: its view, the panels it opens with, a portfolio's file list
    /// and initial document, the recent-files entry, and what its scripts said while it opened (at
    /// once in front, or when a background tab is first selected).
    fn finish_open(
        &mut self,
        name: &str,
        path: Option<String>,
        size: usize,
        prepared: pdfcraft_engine::PreparedDocument,
        activate: bool,
    ) -> Result<DocId, String> {
        let id = self.session.commit_open(prepared);
        self.password_prompt = None;
        // A tab opening in front leaves a portfolio's tab, whose file list gives the panel back:
        // the document a portfolio presents opens with the panels any other would.
        if activate {
            self.leave_portfolio();
        }
        let right_before = self.right;
        // The reading-colours preference is app-wide: a newly opened document starts with it.
        // Idempotent: the engine returns `false` when the document has the setting already.
        self.session.set_reading_colors(id, self.reading_colors);
        let doc = self.session.get(id).ok_or("the document could not be opened")?;
        let pages = doc.info.pages.len();
        // Acrobat opens straight to the Comments panel when a document has comments.
        // Read mode opens with the panes closed; the rail still opens them (#932). A right panel
        // the user closed stays closed (#1590).
        let opening_mode = self.mode_override.unwrap_or(self.default_mode);
        let initial = doc.initial_view();
        // A portfolio presents the document its `/D` names (ISO 32000-2 Table 153), kept by its
        // name-tree key, which an edit meanwhile can't shift as it can an index.
        let portfolio_initial =
            doc.info.portfolio.as_ref().and_then(|p| p.initial).and_then(|i| doc.info.attachments.get(i)).and_then(|a| match &a.source {
                pdfcraft_render::AttachmentSource::Document { key } => Some(key.clone()),
                pdfcraft_render::AttachmentSource::Annotation { .. } => None,
            });
        if activate && self.right.is_none() && !self.right_panel_closed && opening_mode != Mode::Read {
            self.right = if !doc.info.annotations.is_empty() {
                Some(RightPanel::Comments)
            // A full-screen document names its panel for outside full screen, and with
            // `/NonFullScreenPageMode /UseNone` (the default) no outline is visible (Table 147).
            } else if !doc.info.outline.is_empty() && !initial.full_screen {
                Some(RightPanel::Bookmarks)
            } else {
                None
            };
        }
        let mut view = DocView::new(id, &doc.info, self.view_defaults);
        view.know_pages(doc);
        self.views.push(view);
        if activate {
            self.active = Some(self.views.len() - 1);
        }
        self.apply_initial_view(self.views.len() - 1, &initial);
        self.apply_viewer_preferences(self.views.len() - 1, &initial, activate);
        // Where the reader left off wins over the file's own initial view and the zoom its
        // viewer preferences open at (#1767).
        self.apply_last_view(self.views.len() - 1);
        // After all of them, so full screen shows one fitted page and leaving it comes back to them.
        if self.full_screen
            && let Some(view) = self.views.last_mut()
        {
            view.enter_presentation();
        }
        // Full screen is asked for, never taken: a document can't put the app in full screen on
        // its own (the prompt is `dialogs::full_screen_prompt`).
        if activate && initial.full_screen {
            self.pending_full_screen = Some(id);
        }
        if activate {
            // A portfolio's tab shows its files from the start, in place of the panel there was
            // before it opened, whichever panel its page mode asked for.
            if opening_mode != Mode::Read && self.lists_files(id) {
                self.show_portfolio_files(id, right_before);
            }
            // A document opening in front of a portfolio that hasn't presented its initial
            // document yet (files opened together) keeps the front.
            self.portfolio_initial = portfolio_initial.map(|key| (id, key));
        }
        // The document shows, not the expanded All tools view over it (whichever workspace opens).
        // First, so Klassisch's open tool counts as in use for it (`tool_in_use`).
        if activate {
            self.all_tools_full = false;
        }
        if activate
            && self.tool_in_use(LeftPanel::Tool("organize"))
            && let Some(view) = self.views.last_mut()
        {
            view.open_organize();
        }
        if activate && let Some(mode) = self.mode_override {
            // Explicit mode options do not reset independent --tool / --left choices.
            self.mode = mode;
        } else if activate && self.mode != self.default_mode {
            // Switch workspace like the mode bar, but a left panel the user (or `--left closed`)
            // closed stays closed, and an unchanged mode keeps the tool panel the user chose.
            let left_open = self.left_open;
            self.select_mode(self.default_mode);
            self.left_open = left_open;
        }
        if let Some(p) = path {
            #[cfg(target_os = "macos")]
            macos_association::repair(std::path::Path::new(&p));
            let entry = RecentFile { name: name.to_string(), path: p.clone(), pages, size };
            self.recent.retain(|r| r.path != p);
            self.recent_check.opened(&p);
            self.recent.insert(0, entry.clone());
            self.recent.truncate(self.recent_limit);
            if self.read_only_settings {
                self.local_recent_opens.retain(|r| r.path != p);
                self.local_recent_opens.insert(0, entry);
                self.local_recent_opens.truncate(self.recent_limit.max(1));
            }
        }
        // What the form's scripts said while it opened (messages, errors) shows now, not with
        // the next edit.
        // Background documents keep their script output until their tab is selected: a print
        // or save request must never act on the current document instead.
        if activate {
            let out = self.session.take_js_output(id);
            self.handle_js(id, out);
        }
        Ok(id)
    }

    /// Edit ▸ Attach a file…: choose a file, then attach it to the active document and show
    /// the Attachments panel with it.
    pub fn attach_file_dialog(&mut self) {
        if self.active_ids().is_none() {
            return;
        }
        let dialog = rfd::AsyncFileDialog::new().set_title(tl!("Attach a file").to_string());
        let target = self.active_ids().map(|(_, id)| id);
        self.ask_one(pickers::Ask::File(dialog), target, |app, path| app.attach_file(&path));
    }

    /// Attach the file at `path` to the active document (document level: the Attachments
    /// panel, not a paper-clip comment on a page).
    pub fn attach_file(&mut self, path: &std::path::Path) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) => {
                self.notify_fmt("Couldn't read {name}: {e}", &[("name", &name), ("e", &e.to_string())]);
                return;
            }
        };
        let mime = pdfcraft_engine::mime_for_name(&name).map(str::to_string);
        if self.apply_edit(pdfcraft_engine::Edit::AddAttachment { name, bytes, description: None, mime }) {
            self.choose_right_panel(Some(RightPanel::Attachments));
        }
    }

    /// Save an attachment to disk, or open a PDF attachment in a new tab (or go to the tab it is
    /// already open in). Only bytes that are a PDF open, whatever the file's name says; anything
    /// else asked to open is offered to save.
    pub fn attachment_action(&mut self, doc: DocId, index: usize, open: bool) {
        let Some(d) = self.session.get(doc) else { return };
        let Some(att) = d.info.attachments.get(index).cloned() else { return };
        let data = pdfcraft_render::attachment_data(&d.bytes, d.password.as_deref(), &att);
        let source = d.path.clone();
        match (data, open) {
            (Err(e), _) => self.notify_fmt("Couldn't read {name}: {e}", &[("name", &att.name), ("e", &e.to_string())]),
            (Ok(bytes), true) if looks_like_pdf(&bytes) => {
                // The tab name later names files written from the tab (Split, Extract pages).
                let name = crate::files::attachment_file_name(&att.name);
                // Already open: the tab opened from this attachment of this document (its bytes
                // may have grown since, as a form laid out on open appends its layout).
                let origin = (doc, att.name.clone());
                let open_in = self.views.iter().position(|v| v.from_attachment.as_ref() == Some(&origin) && self.session.get(v.id).is_some());
                if let Some(i) = open_in {
                    self.active = Some(i);
                    return;
                }
                let before = self.views.len();
                match self.open_bytes(&name, None, bytes) {
                    // Opening bytes adds their tab at once (unless a password is asked for first).
                    Ok(()) if self.views.len() > before => {
                        if let Some(v) = self.views.last_mut() {
                            v.from_attachment = Some(origin);
                        }
                    }
                    Ok(()) => {}
                    Err(e) => self.notify_fmt("Couldn't open {name}: {e}", &[("name", &att.name), ("e", &e.to_string())]),
                }
            }
            (Ok(bytes), _) => {
                self.ask_one(
                    pickers::Ask::Save(rfd::AsyncFileDialog::new().set_file_name(crate::files::attachment_file_name(&att.name))),
                    None,
                    move |app, path| match crate::editing::write_atomically(&path.to_string_lossy(), &bytes) {
                        Ok(()) => {
                            // Windows: the file keeps the document's Mark-of-the-Web (#3990). Best
                            // effort: a volume without alternate data streams can't carry it.
                            let _ = pdfcraft_platform::zone::mark_from(&path, source.as_deref().map(std::path::Path::new));
                            app.notify_fmt("Saved {name}", &[("name", &path.display().to_string())])
                        }
                        Err(e) => app.notify_fmt("Couldn't save: {e}", &[("e", &e.to_string())]),
                    },
                );
            }
        }
    }

    /// A PDF portfolio (ISO 32000-2 §7.11.6) shows its documents, not the cover sheet that its
    /// pages are. The document a portfolio that just opened presents first (`/D`) opens in a
    /// tab of its own, and a portfolio's tab shows its file list, the Attachments panel, even
    /// with the right panel closed, unless the portfolio keeps the list hidden (`/View /H`).
    /// Leaving the tab gives back the panel the list replaced, unless the reader changed panels
    /// meanwhile. Called every frame.
    pub(crate) fn present_portfolios(&mut self) {
        // A prompt or picker over the window belongs to the document it was raised for (the
        // password of a file opened together with the portfolio, say): the initial document
        // waits for its answer, and opening it then would close the prompt. A file still
        // opening in the background (in the open worker, or a browser read of a drop or a
        // picked file) comes to the front when it arrives, so it is waited for too.
        let busy = self.modal_open() || self.pickers.pending() || self.pending_opens.iter().any(|p| p.activate);
        if !busy
            && let Some((doc, key)) = self.portfolio_initial.take()
            && self.active_ids().is_some_and(|(_, id)| id == doc)
            && let Some(index) = self.portfolio_attachment(doc, &key)
        {
            self.open_portfolio_initial(doc, index);
            // A portfolio inside the portfolio waits until the reader opens it, so a nested
            // file can't open tab after tab on its own.
            self.portfolio_initial = None;
        }
        let active = self.active_ids().map(|(_, id)| id);
        if active == self.portfolio_seen {
            return;
        }
        self.leave_portfolio();
        if let Some(id) = active
            && self.mode != Mode::Read
            && self.right != Some(RightPanel::Attachments)
            && self.lists_files(id)
        {
            self.show_portfolio_files(id, self.right);
        }
        self.portfolio_seen = active;
    }

    /// The document is a portfolio whose tab shows its file list: one that doesn't keep the
    /// list hidden (`/View /H`).
    fn lists_files(&self, id: DocId) -> bool {
        self.session.get(id).and_then(|d| d.info.portfolio.as_ref()).is_some_and(|p| p.view != pdfcraft_render::PortfolioView::Hidden)
    }

    /// Show portfolio `id`'s file list in place of `before`, the panel given back when its tab
    /// is left.
    fn show_portfolio_files(&mut self, id: DocId, before: Option<RightPanel>) {
        self.portfolio_seen = Some(id);
        self.portfolio_panel = Some(before);
        self.right = Some(RightPanel::Attachments);
    }

    /// Where in `doc`'s attachments now the file its name tree keys `key` is: an attachment
    /// deleted since the portfolio opened moves it, or it is gone.
    fn portfolio_attachment(&self, doc: DocId, key: &str) -> Option<usize> {
        self.session
            .get(doc)?
            .info
            .attachments
            .iter()
            .position(|a| matches!(&a.source, pdfcraft_render::AttachmentSource::Document { key: k } if k == key))
    }

    /// Open portfolio `doc`'s attachment `index` in a tab of its own when its bytes are a PDF,
    /// whatever its name. A file of another kind, or one that can't be read, stays in the list.
    fn open_portfolio_initial(&mut self, doc: DocId, index: usize) {
        let Some(d) = self.session.get(doc) else { return };
        let Some(att) = d.info.attachments.get(index).cloned() else { return };
        let Ok(bytes) = pdfcraft_render::attachment_data(&d.bytes, d.password.as_deref(), &att) else { return };
        let bytes = std::sync::Arc::new(bytes);
        if pdfcraft_engine::source_kind(&att.name, &bytes) != Some(pdfcraft_engine::SourceKind::Pdf) {
            return;
        }
        // The only owner of the buffer: taken back without a copy.
        if let Err(e) = self.open_bytes(&crate::files::attachment_file_name(&att.name), None, std::sync::Arc::unwrap_or_clone(bytes)) {
            self.notify_fmt("Couldn't open {name}: {e}", &[("name", &att.name), ("e", &e.to_string())]);
        }
    }

    /// Leave a portfolio's tab: the panel its file list replaced comes back, unless the reader
    /// changed panels meanwhile. In Read mode, which put the list away and gives it back on
    /// leaving, it is the panel Read mode gives back that changes, and a panel the reader picked
    /// in Read mode stays.
    fn leave_portfolio(&mut self) {
        self.portfolio_seen = None;
        let Some(before) = self.portfolio_panel.take() else { return };
        if self.mode == Mode::Read {
            if self.right_before_read == Some(RightPanel::Attachments) {
                self.right_before_read = before;
            }
        } else if self.right == Some(RightPanel::Attachments) {
            self.right = before;
        }
    }

    /// [`Self::attachment_action`] for the file of the attachment comment at (page, index).
    pub fn comment_attachment_action(&mut self, doc: DocId, page: usize, index: usize, open: bool) {
        let source = pdfcraft_render::AttachmentSource::Annotation { page, index };
        // The menus offer the items only for a listed file, so a miss is a comment gone since.
        if let Some(i) = self.session.get(doc).and_then(|d| d.info.attachments.iter().position(|a| a.source == source)) {
            self.attachment_action(doc, i, open);
        }
    }

    /// Answer the password prompt (`None` cancels).
    pub fn submit_password(&mut self, password: Option<String>) {
        let Some(mut p) = self.password_prompt.take() else { return };
        zeroize::Zeroize::zeroize(&mut p.input);
        let Some(pw) = password.map(zeroize::Zeroizing::new) else {
            // A cancelled recovery goes back on offer; its snapshot stays in the store and must
            // not attach itself to whatever document is unlocked next (#813).
            if let Some(meta) = p.recovered.take() {
                self.recoverable.push(meta);
            }
            crate::tab_context::complete_ack(p.open_ack.take(), false);
            self.apply_failed_launch_options(&p.launch_options);
            self.settle_launch_layout();
            return;
        };
        if self.ctx.is_some() && !self.run_inline {
            let result = self.schedule_open_priority(OpenRequest {
                name: p.name.clone(),
                path: p.path.clone(),
                stamp: p.stamp,
                input: open_worker::Input::Bytes(p.bytes.clone()),
                password: Some(pw),
                activate: p.activate,
                after_open: p.after_open.clone(),
                recovered: p.recovered.clone(),
                then: p.then,
            });
            if let Ok(token) = &result
                && let Some(pending) = self.pending_opens.iter_mut().find(|pending| pending.token == *token)
            {
                pending.display_override = p.display_override;
                pending.launch_options = std::mem::take(&mut p.launch_options);
                pending.open_ack = p.open_ack.take();
                // Replies behind it that ask for a password wait for its outcome
                // (`poll_pending_opens`).
                self.password_retry = Some(*token);
            }
            if let Err(error) = result {
                let mut prompt = p;
                prompt.error = Some(error);
                self.password_prompt = Some(prompt);
            }
            return;
        }
        let (path_for_watch, stamp_for_watch) = (p.path.clone(), p.stamp);
        let after_open = p.after_open.clone();
        let skip_xfa = p.recovered.as_ref().is_some_and(|m| m.xfa_initialized);
        let opened = self.try_open_with_xfa_mode(&p.name, p.path.take(), p.bytes.clone(), Some(&pw), p.activate, skip_xfa);
        drop(pw);
        match opened {
            Err(e) => {
                self.notify_fmt("Couldn't open {name}: {e}", &[("name", &p.name), ("e", &e.to_string())]);
                crate::tab_context::complete_ack(p.open_ack.take(), false);
            }
            // A recovered encrypted document is open once its prompt is gone.
            Ok(()) if self.password_prompt.is_none() => {
                if let Some(path) = path_for_watch.as_deref()
                    && let Some(id) = self
                        .views
                        .iter()
                        .rev()
                        .find_map(|view| self.session.get(view.id).and_then(|doc| (doc.path.as_deref() == Some(path)).then_some(view.id)))
                {
                    self.watch.known_as(id, stamp_for_watch);
                }
                if let Some(destination) = after_open {
                    self.apply_remote_destination(destination);
                }
                if let Some((layout, continuous)) = p.display_override
                    && let Some(view) = self.views.last_mut()
                {
                    view.set_display(layout, continuous);
                    self.launch_display_target = Some(view.id);
                }
                if let Some(meta) = &p.recovered {
                    self.finish_recovery(meta);
                }
                let opened_bytes = self.views.last().and_then(|v| self.session.get(v.id)).map(|d| d.bytes.clone());
                crate::tab_context::complete_ack_bytes(p.open_ack.take(), true, opened_bytes.as_deref().map(Vec::as_slice));
                if let Some(doc) = self.views.last().map(|view| view.id) {
                    let opts = std::mem::take(&mut p.launch_options);
                    if !opts.is_empty() {
                        self.launch_fallback_doc = None;
                        self.launch_fallback_pending = false;
                    } else if self.launch_fallback_pending {
                        self.launch_fallback_doc = Some(doc);
                    }
                    self.run_or_defer_doc_then(doc, opts, p.then);
                }
            }
            // Wrong password: the new prompt is for the same bytes, so it keeps the snapshot
            // and the tool waiting for it.
            Ok(()) => {
                if let Some(prompt) = self.password_prompt.as_mut() {
                    prompt.recovered = p.recovered.take();
                    prompt.then = p.then;
                    prompt.after_open = after_open;
                    prompt.display_override = p.display_override;
                    prompt.launch_options = std::mem::take(&mut p.launch_options);
                    prompt.open_ack = p.open_ack.take();
                }
            }
        }
        self.settle_launch_layout();
    }

    /// Ask for the active document's permissions password, then run `then` (if any).
    pub(crate) fn request_unlock(&mut self, then: Option<&'static str>) {
        let Some(doc) = self.active_ids().and_then(|(_, id)| self.session.get(id)) else { return };
        self.unlock_prompt = Some(UnlockPrompt::new(doc, then));
    }

    /// Answer the permissions password prompt (`None` cancels).
    pub fn submit_unlock(&mut self, password: Option<String>) {
        let Some(mut p) = self.unlock_prompt.take() else { return };
        zeroize::Zeroize::zeroize(&mut p.input);
        let Some(mut pw) = password else { return };
        let unlocked = self.session.unlock(p.doc, &pw);
        zeroize::Zeroize::zeroize(&mut pw);
        match unlocked {
            // Carry on with what asked for the password, if its document is still the one shown.
            Ok(()) => match p.then {
                Some(command) if self.active_ids().is_some_and(|(_, id)| id == p.doc) => {
                    self.execute(command);
                }
                _ => self.notify_tr("Restrictions lifted"),
            },
            Err(pdfcraft_engine::EditError::WrongPassword) => {
                p.error = Some("Incorrect password. Try again.".to_string());
                self.unlock_prompt = Some(p);
            }
            Err(e) => self.notify_fmt("Couldn't unlock {name}: {e}", &[("name", &p.name), ("e", &e.to_string())]),
        }
    }

    /// The tab already showing the file at `path` (the same path, or one that names the same
    /// file once made absolute). Excludes documents whose path is only an unconfirmed recovery or
    /// handoff Save-As suggestion (`recovered_paths`, #3923) so users can still open the saved
    /// original from disk beside a handed-off draft.
    pub(crate) fn tab_showing(&self, path: &str) -> Option<usize> {
        self.views.iter().position(|v| {
            !self.recovered_paths.contains(&v.id) && self.session.get(v.id).and_then(|d| d.path.as_deref()).is_some_and(|p| same_file(p, path))
        })
    }

    /// Open a file from a recent list: focus the tab already showing it, else open it (File ▸
    /// Open Recent and the Home view's list share this).
    pub fn open_recent(&mut self, path: &str) {
        if let Some(i) = self.tab_showing(path) {
            self.active = Some(i);
        } else {
            self.open_path(path);
        }
    }

    pub fn open_path(&mut self, path: &str) -> OpenOutcome {
        self.open_path_then(path, None)
    }

    /// Keep a chosen tool with its file until preparation and any password entry finish. The
    /// return value is the programmatic open contract (#1620): callers that must know whether
    /// the file opened, focused its tab, was handed to the background worker, or failed.
    pub fn open_path_then(&mut self, path: &str, then: Option<&'static str>) -> OpenOutcome {
        self.open_path_request(path, then, None, Vec::new(), None)
    }

    fn open_path_request(
        &mut self,
        path: &str,
        then: Option<&'static str>,
        display_override: Option<(canvas::PageLayout, bool)>,
        launch_options: Vec<(String, String)>,
        open_ack: Option<(RecoveryStore, String)>,
    ) -> OpenOutcome {
        // `manual.pdf#nameddest=Intro`, as a help system starts a PDF reader (#3425): the file,
        // shown at that destination once open. A path that names a file is never split.
        match pdfcraft_engine::open_parameters::split(path, |p| std::path::Path::new(p).is_file()) {
            Some((file, destination)) => self.open_file_request(&file, Some(destination), then, display_override, launch_options, open_ack),
            None => self.open_file_request(path, None, then, display_override, launch_options, open_ack),
        }
    }

    /// Merge a repeated open request into a matching prompt/pending/deferred entry, or defer an
    /// actioned request that must wait behind an active modal, picker, export job or earlier action.
    fn coalesce_or_defer_open(
        &mut self,
        path: &str,
        after_open: &mut Option<pdfcraft_render::RemoteDestination>,
        then: Option<&'static str>,
        display_override: Option<(canvas::PageLayout, bool)>,
        launch_options: &mut Vec<(String, String)>,
        open_ack: &mut Option<(RecoveryStore, String)>,
    ) -> bool {
        // The same file named again while its password is being asked for joins that prompt
        // instead of queuing a second one; a display override, a place to open at or a tool it
        // brings is kept.
        if let Some(prompt) = self
            .password_prompt
            .as_mut()
            .filter(|p| p.path.as_deref().is_some_and(|p| same_file(p, path)) && (p.then.is_none() || then.is_none() || p.then == then))
        {
            if display_override.is_some() {
                prompt.display_override = display_override;
            }
            if let Some(dest) = after_open.take() {
                prompt.after_open = Some(dest);
                prompt.activate = true;
            }
            if then.is_some() {
                prompt.then = then;
                prompt.activate = true;
            }
            prompt.launch_options.append(launch_options);
            if prompt.open_ack.is_none() {
                prompt.open_ack = open_ack.take();
            }
            return true;
        }
        // Never replace an open dialog/picker, collide with an active fixed-PDF export, or reorder
        // ahead of an in-flight actioned open (even when this file is already opening in the background).
        if self.busy_for_then(then) || (then.is_some() && self.deferred_opens.iter().any(|d| d.then.is_some())) {
            if let Some(deferred) =
                self.deferred_opens.back_mut().filter(|d| same_file(&d.path, path) && (d.then.is_none() || then.is_none() || d.then == then))
            {
                merge_deferred(deferred, after_open.take(), then, display_override, launch_options, open_ack);
            } else {
                self.startup_superseded = true;
                self.deferred_opens.push_back(DeferredOpen {
                    path: path.to_string(),
                    after_open: after_open.take(),
                    then,
                    display_override,
                    launch_options: std::mem::take(launch_options),
                    open_ack: open_ack.take(),
                });
            }
            return true;
        }
        if let Some(pending) = self
            .pending_opens
            .iter_mut()
            .find(|p| p.path.as_deref().is_some_and(|p| same_file(p, path)) && (p.then.is_none() || then.is_none() || p.then == then))
        {
            if display_override.is_some() {
                pending.display_override = display_override;
            }
            if let Some(dest) = after_open.take() {
                pending.after_open = Some(dest);
                pending.activate = true;
            }
            if then.is_some() {
                pending.then = then;
                pending.activate = true;
            }
            pending.launch_options.append(launch_options);
            if pending.open_ack.is_none() {
                pending.open_ack = open_ack.take();
            }
            return true;
        }
        if let Some(deferred) =
            self.deferred_opens.iter_mut().find(|d| same_file(&d.path, path) && (d.then.is_none() || then.is_none() || d.then == then))
        {
            merge_deferred(deferred, after_open.take(), then, display_override, launch_options, open_ack);
            return true;
        }
        false
    }

    /// Open the file `path`, shown at `after_open` once open. A file that waits for room in the
    /// worker's queue keeps its destination with it, as its path is the file alone (#3425).
    fn open_file_request(
        &mut self,
        path: &str,
        mut after_open: Option<pdfcraft_render::RemoteDestination>,
        then: Option<&'static str>,
        display_override: Option<(canvas::PageLayout, bool)>,
        mut launch_options: Vec<(String, String)>,
        mut open_ack: Option<(RecoveryStore, String)>,
    ) -> OpenOutcome {
        if self.coalesce_or_defer_open(path, &mut after_open, then, display_override, &mut launch_options, &mut open_ack) {
            return OpenOutcome::Pending;
        }
        // One file, one tab (#2166): a file that is open already comes to the front instead,
        // and the tool it was opened for runs on it. Never switch away from the document a modal
        // dialog, full-screen prompt or file picker belongs to; wait until it closes.
        if let Some(i) = self.tab_showing(path) {
            if self.has_blocking_prompt()
                && (self.active != Some(i) || then.is_some() || after_open.is_some() || display_override.is_some() || !launch_options.is_empty())
            {
                self.startup_superseded = true;
                self.deferred_opens.push_back(DeferredOpen { path: path.to_string(), after_open, then, display_override, launch_options, open_ack });
                return OpenOutcome::Pending;
            }
            self.startup_superseded = true;
            self.active = Some(i);
            if let Some((layout, continuous)) = display_override
                && let Some(view) = self.views.get_mut(i)
            {
                view.set_display(layout, continuous);
                self.launch_display_target = Some(view.id);
            }
            if let Some(destination) = after_open {
                self.apply_destination_at(i, destination);
            }
            if let Some(doc) = self.views.get(i).map(|view| view.id) {
                self.run_or_defer_doc_then(doc, launch_options, then);
            }
            let opened_bytes = self.views.get(i).and_then(|v| self.session.get(v.id)).map(|d| d.bytes.clone());
            crate::tab_context::complete_ack_bytes(open_ack, true, opened_bytes.as_deref().map(Vec::as_slice));
            return OpenOutcome::Focused;
        }
        let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string());
        // Taken before reading: a build that rewrites the file meanwhile still counts as a change.
        let stamp = file_watch::Stamp::at(path);
        // Before the first frame there is no interaction to keep responsive; this also preserves
        // deterministic inline startup and test flows. Once live, reading and preparation use
        // the bounded worker and commit on the UI thread.
        // Keep later files behind an open password prompt: it belongs to an earlier file, and an
        // inline open would clear it. Keep flagged launch files behind any dialog or picker too.
        let held = self.password_prompt.is_some() || (display_override.is_some() && (self.modal_open() || self.pickers.pending()));
        if (self.ctx.is_none() || self.run_inline) && !held {
            match std::fs::read(path) {
                Ok(bytes) => {
                    let before = self.views.len();
                    let previous_prompt = self.password_prompt.as_ref().map(|p| p.bytes.clone());
                    if let Err(error) = self.open_bytes(&name, Some(path.to_string()), bytes) {
                        self.notify_fmt("Couldn't open {name}: {e}", &[("name", &name), ("e", &error)]);
                        crate::tab_context::complete_ack(open_ack, false);
                        return OpenOutcome::Failed;
                    }
                    if let Some(prompt) = self.password_prompt.as_mut().filter(|p| {
                        p.path.as_deref() == Some(path) && previous_prompt.as_ref().is_none_or(|bytes| !std::sync::Arc::ptr_eq(bytes, &p.bytes))
                    }) {
                        // Encrypted: the destination, the layout, options and the tool wait for the password.
                        prompt.then = then;
                        prompt.display_override = display_override;
                        prompt.after_open = after_open;
                        prompt.launch_options = launch_options;
                        prompt.open_ack = open_ack;
                    } else if self.views.len() > before {
                        if let Some((layout, continuous)) = display_override
                            && let Some(view) = self.views.last_mut()
                        {
                            view.set_display(layout, continuous);
                            self.launch_display_target = Some(view.id);
                        }
                        if let Some(doc) = self.views.last().map(|view| view.id) {
                            self.watch.known_as(doc, stamp);
                        }
                        if let Some(destination) = after_open {
                            self.apply_remote_destination(destination);
                        }
                        let opened_bytes = self.views.last().and_then(|v| self.session.get(v.id)).map(|d| d.bytes.clone());
                        crate::tab_context::complete_ack_bytes(open_ack, true, opened_bytes.as_deref().map(Vec::as_slice));
                        if let Some(doc) = self.views.last().map(|view| view.id) {
                            self.run_or_defer_doc_then(doc, launch_options, then);
                        }
                    } else {
                        // Open reported success but added no tab and raised no prompt; the
                        // control channel answers this as a failure to open.
                        crate::tab_context::complete_ack(open_ack, false);
                        return OpenOutcome::Failed;
                    }
                    OpenOutcome::Opened
                }
                Err(error) => {
                    self.notify_fmt("Couldn't read {name}: {e}", &[("name", &name), ("e", &error.to_string())]);
                    crate::tab_context::complete_ack(open_ack, false);
                    OpenOutcome::Failed
                }
            }
        } else {
            self.startup_superseded = true;
            // The worker queue is bounded. A long file list (a launch behind a password prompt,
            // or many files at once) waits here, in order, and is submitted as opens finish.
            if self.pending_opens.len() >= self.open_slots() || !self.deferred_opens.is_empty() {
                self.deferred_opens.push_back(DeferredOpen { path: path.to_string(), after_open, then, display_override, launch_options, open_ack });
                return OpenOutcome::Pending;
            }
            match self.schedule_open(OpenRequest {
                name: name.clone(),
                path: Some(path.to_string()),
                stamp,
                input: open_worker::Input::Path(std::path::PathBuf::from(path)),
                password: None,
                activate: true,
                after_open,
                recovered: None,
                then,
            }) {
                Ok(token) => {
                    if let Some(pending) = self.pending_opens.iter_mut().find(|pending| pending.token == token) {
                        pending.display_override = display_override;
                        pending.launch_options = launch_options;
                        pending.open_ack = open_ack;
                    }
                    OpenOutcome::Pending
                }
                Err(error) => {
                    self.notify_fmt("Couldn't open {name}: {e}", &[("name", &name), ("e", &error)]);
                    crate::tab_context::complete_ack(open_ack, false);
                    OpenOutcome::Failed
                }
            }
        }
    }

    /// Apply an explicit launch layout after the command-line display overrides settle.
    pub fn set_launch_layout(&mut self, value: &str) -> Result<(), String> {
        let (layout, continuous) = canvas::parse_display_token(value).ok_or("layout must be single, continuous, two-up or two-page")?;
        self.launch_layout = Some((layout, continuous));
        self.settle_launch_layout();
        Ok(())
    }

    fn settle_launch_layout(&mut self) {
        if self.pending_opens.iter().any(|open| open.display_override.is_some())
            || self.deferred_opens.iter().any(|open| open.display_override.is_some())
            || self.password_prompt.as_ref().is_some_and(|prompt| prompt.display_override.is_some())
        {
            return;
        }
        // Follow the existing completion/activation order, not a guessed tab index or path.
        // Failed or cancelled opens cannot cause the layout to land on a restored document.
        if let Some((layout, continuous)) = self.launch_layout.take()
            && let Some(id) = self.launch_display_target
            && let Some(view) = self.views.iter_mut().find(|view| view.id == id)
        {
            view.set_display(layout, continuous);
        }
    }

    /// Open one native file with a transient display override, including after a password prompt.
    pub fn open_path_with_display(&mut self, path: &str, layout: canvas::PageLayout, continuous: bool) {
        self.open_path_request(path, None, Some((layout, continuous)), Vec::new(), None);
    }

    /// Open one native file with a transient display override and a command to run once open.
    pub fn open_path_with_display_then(
        &mut self,
        path: &str,
        layout: canvas::PageLayout,
        continuous: bool,
        then: Option<&'static str>,
    ) -> OpenOutcome {
        self.open_path_request(path, then, Some((layout, continuous)), Vec::new(), None)
    }

    /// Open one native file with launch-time document options (`--page`, `--zoom`, `--layout`, …),
    /// an optional display override and a follow-up command, all preserved across password prompts
    /// and applied in order after open parameters (`#nameddest=…`) are parsed. Claims any pending
    /// `--open-ack` confirmation marker for this target file.
    pub fn open_path_with_launch_options(
        &mut self,
        path: &str,
        display_override: Option<(canvas::PageLayout, bool)>,
        then: Option<&'static str>,
        launch_options: Vec<(String, String)>,
    ) -> OpenOutcome {
        let open_ack = self.startup_open_ack.take();
        self.open_path_request(path, then, display_override, launch_options, open_ack)
    }

    /// Consume a one-shot `--handoff <name>` bundle staged by a parent window for an unsaved or
    /// pathless non-encrypted tab, restoring its title, dirty state, Save-As path suggestion
    /// (`recovered_paths`, #3923), Fill & Sign lock prompt state and redaction naming state,
    /// persisting a durable recovery snapshot before deleting the bundle or confirming `--open-ack`.
    pub fn open_handoff_with_launch_options(
        &mut self,
        name: &str,
        display_override: Option<(canvas::PageLayout, bool)>,
        launch_options: Vec<(String, String)>,
    ) -> Result<(), HandoffOpenError> {
        let open_ack = self.startup_open_ack.take();
        if let Some((store, ack)) = &open_ack
            && store.is_open_ack_cancelled(ack)
        {
            self.remove_handoff(name);
            store.remove_open_ack(ack);
            return Err(HandoffOpenError::CancelledOrMissing);
        }
        let (meta, bytes) = match self.read_handoff(name) {
            Ok(bundle) => bundle,
            Err(e) => {
                if e.kind() == std::io::ErrorKind::NotFound {
                    if let Some((store, ack)) = open_ack {
                        if store.is_open_ack_cancelled(&ack) {
                            store.remove_open_ack(&ack);
                        } else {
                            store.write_open_ack(&ack, false);
                        }
                    }
                    return Err(HandoffOpenError::CancelledOrMissing);
                }
                let msg = e.to_string();
                if let Some((store, ack)) = open_ack {
                    store.write_open_ack(&ack, false);
                }
                self.notify_fmt("Couldn't open the handed-off document: {e}", &[("e", &msg)]);
                return Err(HandoffOpenError::Failed(msg));
            }
        };
        let bytes = std::sync::Arc::new(bytes);
        self.startup_superseded = true;
        self.apply_status_captions(i18n::Lang::from_pref(&self.language));
        // Skip XFA open-time dataset import and opening scripts (`without_xfa_on_open`): the
        // parent window already initialized the form, so re-running opening scripts would overwrite
        // the user's edits before confirming the handoff.
        let context = self.session.open_context().with_highlight(self.view_defaults.highlight_fields).without_xfa_on_open();
        let prepared = match context.prepare_open(&meta.name, None, bytes.clone(), None) {
            Ok(prepared) => prepared,
            Err(pdfcraft_render::OpenError::NeedsPassword | pdfcraft_render::OpenError::WrongPassword) => {
                if let Some((store, ack)) = open_ack {
                    store.write_open_ack(&ack, false);
                } else {
                    self.remove_handoff(name);
                }
                let msg = "encrypted documents cannot be handed off".to_string();
                self.notify_fmt("Couldn't open the handed-off document: {e}", &[("e", &msg)]);
                return Err(HandoffOpenError::Failed(msg));
            }
            Err(e) => {
                let msg = e.to_string();
                if let Some((store, ack)) = open_ack {
                    store.write_open_ack(&ack, false);
                }
                self.notify_fmt("Couldn't open the handed-off document: {e}", &[("e", &msg)]);
                return Err(HandoffOpenError::Failed(msg));
            }
        };
        let id = match self.finish_open(&meta.name, None, bytes.len(), prepared, true) {
            Ok(id) => id,
            Err(e) => {
                if let Some((store, ack)) = open_ack {
                    store.write_open_ack(&ack, false);
                }
                self.notify_fmt("Couldn't open the handed-off document: {e}", &[("e", &e)]);
                return Err(HandoffOpenError::Failed(e));
            }
        };
        let view_idx = self.views.iter().rposition(|v| v.id == id);
        // Defense in depth: never accept an encrypted PDF via a handoff bundle (including
        // blank-password encrypted PDFs), so passwords and plaintext never cross process boundaries.
        let encrypted_or_missing = view_idx.is_none() || self.session.get(id).is_none_or(|d| d.info.encrypted);
        if encrypted_or_missing {
            if let Some(idx) = view_idx {
                self.close_tab(idx);
            }
            if let Some((store, ack)) = open_ack {
                store.write_open_ack(&ack, false);
            } else {
                self.remove_handoff(name);
            }
            let msg = "encrypted documents cannot be handed off".to_string();
            self.notify_fmt("Couldn't open the handed-off document: {e}", &[("e", &msg)]);
            return Err(HandoffOpenError::Failed(msg));
        }
        let Some(view_idx) = view_idx else {
            return Err(HandoffOpenError::Failed("the document could not be opened".into()));
        };
        let suggested_path = meta.path.filter(|p| !p.is_empty());
        // Every handed-off document (dirty OR pathless) has no confirmed on-disk file yet: clean
        // saved files open directly by path rather than through `--handoff`. Always mark it as an
        // unsaved handoff (disabling Revert and requiring Save As / recovery persistence) so even
        // a pathless attachment or crafted `dirty: false` sidecar is protected before the source
        // tab can close.
        self.session.mark_handed_off(id, suggested_path.clone(), true);
        if meta.xfa_scripts_off {
            self.session.disable_xfa_scripts(id);
        }
        if suggested_path.is_some() {
            self.recovered_paths.insert(id);
        }
        if meta.placed_signature {
            self.placed_signatures.insert(id);
        }
        if meta.redactions.applied > 0 || meta.redactions.restores_saved() {
            self.redactions.insert(id, meta.redactions);
        }
        // Check once more right before persisting a recovery snapshot in case the user closed the
        // source tab ("Don't save") while this child was parsing the handed-off PDF.
        if let Some((store, ack)) = &open_ack
            && store.is_open_ack_cancelled(ack)
        {
            self.close_tab(view_idx);
            self.remove_handoff(name);
            store.remove_open_ack(ack);
            return Err(HandoffOpenError::CancelledOrMissing);
        }
        // Persist a durable recovery snapshot BEFORE removing the handoff bundle or confirming
        // `--open-ack` so there is never a crash-recovery gap after the parent closes its tab.
        // On failure (e.g. full disk), leave the handoff bundle intact on disk: a live parent
        // removes it upon seeing `OpenAckState::Failed`, while if the parent already crashed this
        // bundle remains recoverable once disk space is freed.
        if !self.autosave_doc_now(id) {
            self.close_tab(view_idx);
            if let Some((store, ack)) = open_ack {
                store.write_open_ack(&ack, false);
            }
            let msg = "couldn't persist crash-recovery snapshot".to_string();
            self.notify_fmt("Couldn't open the handed-off document: {e}", &[("e", &msg)]);
            return Err(HandoffOpenError::Failed(msg));
        }
        let opened_fingerprint = self.session.get(id).map(|d| RecoveryStore::content_fingerprint(&d.bytes));
        // Atomically commit `--open-ack` under an exclusive file lock against parent cancellation:
        // if the user clicked "Don't save" while we were persisting our recovery snapshot, roll
        // back both the tab and its newly written recovery snapshot cleanly.
        if let Some((store, ack)) = open_ack {
            match store.commit_open_ack_if_pending(&ack, opened_fingerprint.as_deref()) {
                crate::persist::recovery::OpenAckCommit::Committed => {
                    // Only unlink the ack file here when the parent instance is positively known
                    // to have already exited (e.g. Quit during a move); if the parent is alive or
                    // uncertain, keep the committed ack so the parent observes `Opened`.
                    if store.is_instance_definitely_exited(meta.instance.as_deref()) {
                        store.remove_open_ack(&ack);
                    }
                }
                crate::persist::recovery::OpenAckCommit::Cancelled => {
                    self.close_tab(view_idx);
                    self.remove_handoff(name);
                    store.remove_open_ack(&ack);
                    return Err(HandoffOpenError::CancelledOrMissing);
                }
                crate::persist::recovery::OpenAckCommit::Missing => {
                    // Marker is missing (e.g. swept > 1 h after a crashed parent or removed on
                    // parent timeout): roll back the newly opened tab WITHOUT deleting the handoff
                    // bundle so it stays recoverable, schedule a recovery scan in case the parent
                    // crashed and orphaned it, and inform the user.
                    self.close_tab(view_idx);
                    self.recovery_scan_pending = true;
                    self.recovery_scan_backoff_step = 0;
                    self.last_recovery_scan_poll = None;
                    self.notify(tl!("Could not finish moving this document to a new window. Please try again from the original window."));
                    return Err(HandoffOpenError::Failed("handoff confirmation marker expired".into()));
                }
            }
        }
        if let Some((layout, continuous)) = display_override
            && let Some(view) = self.views.get_mut(view_idx)
        {
            view.set_display(layout, continuous);
        }
        self.run_or_defer_doc_then(id, launch_options, None);
        self.remove_handoff(name);
        // If the parent crashed mid-launch right before startup, `enable_recovery` may have listed
        // this bundle as orphaned; remove it now that we opened and persisted it directly.
        self.recoverable.retain(|m| m.key != name);
        if self.recoverable.is_empty() && matches!(self.dialog, Some(crate::Dialog::Recovery)) {
            self.dialog = None;
        }
        self.sync_recovery_prompt_lock();
        Ok(())
    }

    /// Whether a CLI view option targets the active document rather than app-wide settings.
    pub fn is_document_option(key: &str) -> bool {
        matches!(
            key,
            "page"
                | "zoom"
                | "layout"
                | "continuous"
                | "page-gaps"
                | "cover"
                | "panel"
                | "tool"
                | "organize"
                | "thumbnail-zoom"
                | "grid-zoom"
                | "rotate"
                | "layer"
                | "find"
                | "fields"
                | "select"
                | "notice"
                | "comment"
        )
    }

    /// Run startup opens inline while exposing `ctx` so follow-up commands (such as `--print`'s
    /// background printer discovery) can wake the window once their worker finishes.
    pub fn with_inline_context(&mut self, ctx: &egui::Context, f: impl FnOnce(&mut Self)) {
        let prev_ctx = self.ctx.replace(ctx.clone());
        let prev_inline = self.run_inline;
        self.run_inline = true;
        f(self);
        self.run_inline = prev_inline;
        self.ctx = prev_ctx;
    }

    /// The File ▸ Open picker's file types, in order; the first, PDF, is the default. Images and
    /// text open as new, unsaved PDFs.
    /// No "All files" on macOS, whose panel merges every type into one list
    /// rather than offering a choice.
    pub(crate) fn open_filters() -> Vec<(String, Vec<&'static str>)> {
        let mut filters = vec![("PDF".to_string(), vec!["pdf"]), (tl!("Images").to_string(), pdfcraft_engine::IMAGE_EXTENSIONS.to_vec())];
        filters.push((tl!("Text").to_string(), pdfcraft_engine::TEXT_EXTENSIONS.to_vec()));
        #[cfg(not(target_os = "macos"))]
        filters.push((tl!("All files").to_string(), vec!["*"]));
        filters
    }

    /// The File ▸ Open picker ([`Self::open_filters`]), each type matched in any letter case.
    pub(super) fn open_picker() -> rfd::AsyncFileDialog {
        Self::open_filters().into_iter().fold(rfd::AsyncFileDialog::new(), |dialog, (name, extensions)| dialog.add_filter(name, &extensions))
    }

    pub fn open_dialog(&mut self) {
        self.startup_superseded = true;
        self.pick(pickers::PickFor::Open, Self::open_picker(), true);
        // Browsers pick files asynchronously; the bytes arrive through `inbox`.
    }

    pub fn close_tab(&mut self, index: usize) {
        self.close_tab_inner(index, false);
    }

    /// Close tab `index` during Quit / Close All, keeping any already-launched `--handoff` bundle
    /// whose document state still matches the move so an already-spawned child window finishes
    /// opening the moved edits instead of losing them.
    pub(crate) fn close_tab_keeping_launched_moves(&mut self, index: usize) {
        self.close_tab_inner(index, true);
    }

    fn close_tab_inner(&mut self, index: usize, keep_launched_handoff: bool) {
        if index >= self.views.len() {
            return;
        }
        self.remember_view(index);
        let view = self.views.remove(index);
        self.release_pending_handoffs_for_tab(view.view_key(), keep_launched_handoff);
        let (id, place) = (view.id, view.place());
        // Another tab showing the same document (split view) keeps it open, and takes over text
        // that is in no document. (Typing a Save writes was asked about, and "Don't save" chosen.)
        for text in view.loose_texts() {
            if let Some(stays) = self.views.iter_mut().find(|v| v.id == id) {
                crate::page_moves::strand(&mut stays.stranded, text);
            }
        }
        if !self.views.iter().any(|v| v.id == id) {
            if let Some(path) = self.session.get(id).and_then(|d| d.path.clone()) {
                if self.closed_tabs.len() == 10 {
                    self.closed_tabs.remove(0);
                }
                self.closed_tabs.push(path);
            }
            self.placed_signatures.remove(&id);
            self.redactions.remove(&id);
            self.a11y_skipped.retain(|(doc, _)| *doc != id);
            if self.last_snapshot_of.is_some_and(|(doc, ..)| doc == id) {
                self.last_snapshot = None;
                self.last_snapshot_of = None;
            }
            self.forget_recovery(id);
            self.session.close(id);
        }
        self.active = match self.active {
            _ if self.views.is_empty() => None,
            Some(a) if a > index => Some(a - 1),
            // The tab after it in its strip comes forward (or the last).
            Some(a) if a == index => self.after_close(place, index),
            other => other,
        };
    }

    /// Moves the tab at `from` so it sits at `to` (#1537). The same document stays active
    /// wherever it lands; an index out of range changes nothing.
    pub fn move_tab(&mut self, from: usize, to: usize) {
        if from >= self.views.len() || to >= self.views.len() || from == to {
            return;
        }
        let active = self.active_ids().map(|(_, id)| id);
        let view = self.views.remove(from);
        self.views.insert(to, view);
        if let Some(id) = active {
            self.active = self.views.iter().position(|v| v.id == id);
        }
    }
}

/// Whether `bytes` are a PDF: a `%PDF-` header within the first 1024 bytes, as readers accept.
fn looks_like_pdf(bytes: &[u8]) -> bool {
    bytes.get(..1024).unwrap_or(bytes).windows(5).any(|w| w == b"%PDF-")
}

fn merge_deferred(
    deferred: &mut DeferredOpen,
    after_open: Option<pdfcraft_render::RemoteDestination>,
    then: Option<&'static str>,
    display_override: Option<(canvas::PageLayout, bool)>,
    launch_options: &mut Vec<(String, String)>,
    open_ack: &mut Option<(RecoveryStore, String)>,
) {
    if display_override.is_some() {
        deferred.display_override = display_override;
    }
    if after_open.is_some() {
        deferred.after_open = after_open;
    }
    if then.is_some() {
        deferred.then = then;
    }
    deferred.launch_options.append(launch_options);
    if deferred.open_ack.is_none() {
        deferred.open_ack = open_ack.take();
    }
}
