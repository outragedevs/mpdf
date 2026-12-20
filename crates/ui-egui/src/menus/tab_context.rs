//! PDF-tab actions. Closed history contains paths only, never bytes or passwords.
use pdfcraft_engine::DocId;

/// Minimum timeout the parent waits for a newly spawned child window to confirm it opened the
/// moved file before abandoning the close and keeping the source tab open.
const PENDING_WINDOW_MOVE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Upper bound on the scaled window-move confirmation timeout for large documents on busy hosts.
const MAX_PENDING_WINDOW_MOVE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);
/// Gentle poll cadence while waiting for a child window's open confirmation.
const PENDING_WINDOW_MOVE_POLL: std::time::Duration = std::time::Duration::from_millis(120);
const ORPHAN_HANDOFF_RETRY_POLL: std::time::Duration = std::time::Duration::from_secs(5);

/// Scale the child-open confirmation timeout with document size: 30 s base plus 1 s per 2 MiB,
/// capped at 3 minutes so large PDFs on a loaded RDS host don't time out prematurely.
fn pending_window_move_timeout(payload_bytes: usize) -> std::time::Duration {
    let extra_secs = u64::try_from(payload_bytes / (2 * 1024 * 1024)).unwrap_or(u64::MAX);
    PENDING_WINDOW_MOVE_TIMEOUT.saturating_add(std::time::Duration::from_secs(extra_secs)).min(MAX_PENDING_WINDOW_MOVE_TIMEOUT)
}

/// A staged `--handoff` bundle prepared on a background worker thread and ready for the UI thread
/// to launch a new window and register its [`PendingWindowMove`].
/// Owns cleanup via [`Drop`] until handed off to [`PendingWindowMove`], so cancelling or dropping
/// the channel mid-send can never orphan the bundle or its confirmation marker.
struct StagedHandoff {
    tab_key: u64,
    doc_id: DocId,
    expected_path: Option<String>,
    expected_generation: u64,
    expected_fingerprint: String,
    payload_bytes: usize,
    close_source_tab: bool,
    handoff_name: String,
    ack_name: Option<String>,
    store: crate::RecoveryStore,
    request: crate::new_window::NewWindowRequest,
    armed: bool,
}

/// An in-flight background worker staging a `--handoff` bundle off the UI thread so writing and
/// syncing large PDFs to slow/network storage cannot stall the UI.
pub(crate) struct PendingHandoffStage {
    tab_key: u64,
    doc_id: DocId,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    receiver: std::sync::mpsc::Receiver<Result<StagedHandoff, String>>,
}

impl StagedHandoff {
    fn cleanup(&self) {
        self.store.remove_handoff(&self.handoff_name);
        if let Some(ack) = &self.ack_name {
            self.store.remove_open_ack(ack);
        }
    }
}

impl Drop for StagedHandoff {
    fn drop(&mut self) {
        if self.armed {
            self.cleanup();
        }
    }
}

/// A source tab waiting for a newly spawned child window to confirm that the document opened
/// before closing it here (so a missing file, read error, replaced file on disk, active Save As
/// dialog, parent edit during launch, or cancelled password prompt never loses work).
pub(crate) struct PendingWindowMove {
    tab_key: u64,
    doc_id: DocId,
    expected_path: Option<String>,
    expected_generation: u64,
    expected_fingerprint: String,
    /// Whether the source tab should be closed once the child confirms opening (false when this
    /// window only has one tab or no confirmation channel could be created).
    close_source_tab: bool,
    /// When set, the document was transferred via a one-shot `--handoff <name>` bundle and the
    /// source tab may be closed without a Save prompt once the child confirms opening those exact
    /// bytes (and is cleaned up if the child fails, times out, or this window exits early).
    handoff_name: Option<String>,
    ack_name: Option<String>,
    store: crate::RecoveryStore,
    started: std::time::Instant,
    timeout: std::time::Duration,
    /// Once the child confirms opening, holds the reported fingerprint while waiting for any
    /// active picker/modal (such as Save As) to finish before re-checking and closing.
    confirmed: Option<Option<String>>,
    /// True once Quit / Close All closed the source tab while keeping this launched handoff alive:
    /// `on_exit` preserves the bundle for the child, and if this window stays open (Close All) and
    /// the child later fails or times out, the bundle is orphaned so Recovery offers it immediately.
    detached_by_close_all: bool,
}

/// Complete a per-request one-shot open confirmation marker once.
pub(crate) fn complete_ack(ack: Option<(crate::RecoveryStore, String)>, opened: bool) {
    complete_ack_bytes(ack, opened, None);
}

/// Complete a per-request one-shot open confirmation marker once, attaching the content
/// fingerprint of `bytes` when `opened` is `true`.
pub(crate) fn complete_ack_bytes(ack: Option<(crate::RecoveryStore, String)>, opened: bool, bytes: Option<&[u8]>) {
    if let Some((store, name)) = ack {
        let fp = (opened).then(|| bytes.map(crate::RecoveryStore::content_fingerprint)).flatten();
        store.write_open_ack_with_fingerprint(&name, opened, fp.as_deref());
    }
}

pub(crate) enum Action {
    /// Close a tab, by its view key (`DocView::view_key`: split view can show one document in two
    /// tabs).
    Close(u64),
    Reopen,
    Reveal(DocId),
    Rename(DocId),
    /// Split right (or down) with a tab, by its view key.
    Split {
        tab: u64,
        down: bool,
    },
    /// Open (or move, when other tabs remain) a tab in a new independent window, by its view key.
    OpenInNewWindow(u64),
}

/// Translate known internal new-window / handoff error messages for UI notices while keeping
/// raw English error strings on the programmatic `Result` APIs (control channel and tests).
fn localize_new_window_error(err: &str) -> String {
    if err.contains("handoff document is too large") {
        return tl!("This document has unsaved changes over 256 MiB. Save it first before opening it in a new window.").to_owned();
    }
    if let Some(rest) = err.strip_prefix("couldn't prepare document handoff: ") {
        return crate::i18n::fmt(tl!("couldn't prepare document handoff: {e}"), &[("e", rest)]);
    }
    if let Some(rest) = err.strip_prefix("couldn't start document handoff worker: ") {
        return crate::i18n::fmt(tl!("couldn't start document handoff worker: {e}"), &[("e", rest)]);
    }
    if let Some(rest) = err.strip_prefix("couldn't find the application executable: ") {
        return crate::i18n::fmt(tl!("couldn't find the application executable: {e}"), &[("e", rest)]);
    }
    crate::i18n::t(err).to_owned()
}

impl crate::PdfCraftApp {
    /// Reveal a local file without opening it or changing document/Recent state. The existence
    /// check and the file manager call can block (a disconnected network mount, a slow
    /// `explorer.exe`), so they run on a worker; a failure is shown by
    /// [`Self::show_reveal_errors`]. Tests run it inline ([`PdfCraftApp::run_inline`]).
    pub(crate) fn reveal_path(&mut self, path: &std::path::Path) {
        let path = path.to_path_buf();
        let errors = self.reveal_errors.clone();
        let ctx = self.ctx.clone();
        let work = move || {
            if let Err(e) = reveal(&path) {
                errors.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(e);
                if let Some(ctx) = &ctx {
                    ctx.request_repaint();
                }
            }
        };
        if self.run_inline {
            work();
        } else if let Err(e) = std::thread::Builder::new().name("pdfcraft-reveal".into()).spawn(work) {
            self.notify_error(e);
        }
    }

    /// Show the failures the reveal worker has reported (called each frame).
    pub(crate) fn show_reveal_errors(&mut self) {
        let errors = std::mem::take(&mut *self.reveal_errors.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        for e in errors {
            self.notify_error(e);
        }
    }

    /// Invoke [`Self::new_window_launcher`] directly and return the raw result (used by the UI
    /// control channel so callers receive launch errors rather than a silent success reply).
    /// Always forwards the parent window's current JavaScript switch unless the caller set one
    /// explicitly, so a recent toggle takes effect before `app.ron` is flushed.
    pub(crate) fn launch_new_window(&self, request: &crate::new_window::NewWindowRequest) -> Result<(), String> {
        let Some(launcher) = self.new_window_launcher.as_ref() else {
            return Err("New windows are not available here".into());
        };
        let mut req = request.clone();
        if req.javascript.is_none() {
            req.javascript = Some(self.session.javascript());
        }
        launcher(&req)
    }

    /// Launch a new independent window using [`Self::new_window_launcher`], reporting any error
    /// through the UI notice bar. Returns `true` when the new process was started.
    pub fn open_new_window(&mut self, request: crate::new_window::NewWindowRequest) -> bool {
        if self.new_window_launcher.is_none() {
            self.notify_tr("New windows are not available here");
            return false;
        }
        match self.launch_new_window(&request) {
            Ok(()) => true,
            Err(e) => {
                let localized = localize_new_window_error(&e);
                self.notify_fmt("Couldn't open a new window: {e}", &[("e", &localized)]);
                false
            }
        }
    }

    /// Record the one-shot `--open-ack` confirmation marker that will be bound to this child
    /// window's startup target document open request.
    pub fn set_open_ack(&mut self, store: crate::RecoveryStore, name: String) {
        if crate::RecoveryStore::is_open_ack_name(&name) {
            self.startup_open_ack = Some((store, name));
        }
    }

    /// Whether a startup `--open-ack` marker has not yet been claimed by a document open request.
    pub fn startup_open_ack_pending(&self) -> bool {
        self.startup_open_ack.is_some()
    }

    /// Complete any still-unclaimed or in-flight open confirmation markers as failed (called when
    /// startup has no target file or when the window exits before opening completes).
    pub fn fail_unfinished_open_acks(&mut self) {
        complete_ack(self.startup_open_ack.take(), false);
        if let Some(prompt) = self.password_prompt.as_mut() {
            complete_ack(prompt.open_ack.take(), false);
        }
        for pending in &mut self.pending_opens {
            complete_ack(pending.open_ack.take(), false);
        }
        for deferred in &mut self.deferred_opens {
            complete_ack(deferred.open_ack.take(), false);
        }
    }

    fn settings_promotion_deferred(&self) -> bool {
        // Defer promotion while signing, picking a file, showing a non-Preferences modal, or
        // actively placing a locally created signature/initials so `restore` never invalidates a
        // live `SignDraft` index or replaces a pending signature before use.
        self.sign_draft.is_some()
            || self.pickers.pending()
            || (self.dialog.is_some() && !matches!(self.dialog, Some(crate::Dialog::Preferences)))
            || matches!(self.quick_tool, crate::QuickTool::Fill(crate::fill_sign::FillTool::Signature | crate::fill_sign::FillTool::Initials))
    }

    fn apply_promoted_settings(&mut self, promoted: crate::PromotedSettings) {
        let selected_stamp = match self.quick_tool {
            crate::QuickTool::CustomStamp(i) => self.custom_stamps.get(i).cloned(),
            _ => None,
        };
        let local_recent = std::mem::take(&mut self.local_recent_opens);
        if let Some(json) = promoted.saved_json {
            self.restore(&json);
            if self.os_key_store_ids {
                self.refresh_os_key_store_ids();
            }
            if let Some(chosen) = selected_stamp {
                self.quick_tool =
                    self.custom_stamps.iter().position(|s| s == &chosen).map_or(crate::QuickTool::Select, crate::QuickTool::CustomStamp);
            }
        }
        // Keep an explicit `--javascript=off` launch override active even if the closing primary
        // window saved `true`, but never let an inherited `on` override a newer saved `false`.
        if self.javascript_override == Some(false) {
            self.session.set_javascript(false);
        } else if self.javascript_override == Some(true) {
            self.javascript_override = None;
        }
        // Merge files opened locally while this window was read-only onto the front of `recent`.
        if !local_recent.is_empty() && self.recent_limit > 0 {
            for entry in local_recent.into_iter().rev() {
                self.recent.retain(|r| r.path != entry.path);
                self.recent.insert(0, entry);
            }
            self.recent.truncate(self.recent_limit);
        }
        self.read_only_settings = false;
        self.settings_writer = Some(promoted.writer);
        self.settings_promoter = None;
        self.last_settings_probe = None;
        self.pending_settings_probe = None;
        self.deferred_promoted_settings = None;
    }

    /// If this window started with read-only settings because another mPDF window held
    /// `settings.lock`, check whether that lock is now free, reload the latest `app.ron`, and
    /// promote this window to settings owner so preferences/stamps/pinned folders/recent files
    /// can be saved. Returns `true` when this window owns settings.
    pub fn try_promote_settings(&mut self) -> bool {
        if !self.read_only_settings {
            return true;
        }
        if self.settings_promotion_deferred() {
            return false;
        }
        if let Some(promoted) = self.deferred_promoted_settings.take() {
            self.apply_promoted_settings(promoted);
            return true;
        }
        let Some(promoter) = self.settings_promoter.as_ref() else {
            return false;
        };
        let Some(promoted) = promoter() else {
            return false;
        };
        self.apply_promoted_settings(promoted);
        true
    }

    /// Periodically probe `settings.lock` (every 10 s on a background thread so redirected network
    /// AppData shares never stall the UI thread, or every 2 s while Preferences is open) so the
    /// remaining secondary window automatically becomes writable once the primary closes.
    pub(crate) fn poll_settings_promotion(&mut self) {
        if !self.read_only_settings {
            return;
        }
        if let Some(rx) = self.pending_settings_probe.take() {
            match rx.try_recv() {
                Ok(Some(promoted)) => {
                    if self.settings_promotion_deferred() {
                        self.deferred_promoted_settings = Some(promoted);
                    } else {
                        self.apply_promoted_settings(promoted);
                    }
                    return;
                }
                Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.pending_settings_probe = Some(rx);
                    return;
                }
            }
        }
        if self.deferred_promoted_settings.is_some() {
            if !self.settings_promotion_deferred()
                && let Some(promoted) = self.deferred_promoted_settings.take()
            {
                self.apply_promoted_settings(promoted);
            }
            return;
        }
        let Some(promoter) = self.settings_promoter.clone() else {
            return;
        };
        if self.settings_promotion_deferred() {
            return;
        }
        const IDLE_PROBE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);
        const PREFS_PROBE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);
        let in_prefs = matches!(self.dialog, Some(crate::Dialog::Preferences));
        let interval = if in_prefs { PREFS_PROBE_INTERVAL } else { IDLE_PROBE_INTERVAL };
        let now = std::time::Instant::now();
        if let Some(last) = self.last_settings_probe {
            let elapsed = now.saturating_duration_since(last);
            if elapsed < interval {
                if in_prefs && let Some(ctx) = self.ctx.as_ref() {
                    ctx.request_repaint_after(interval.saturating_sub(elapsed));
                }
                return;
            }
        }
        self.last_settings_probe = Some(now);
        if self.run_inline || self.ctx.is_none() {
            self.try_promote_settings();
            return;
        }
        let Some(ctx) = self.ctx.clone() else {
            self.try_promote_settings();
            return;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        if std::thread::Builder::new()
            .name("pdfcraft-settings-probe".into())
            .spawn(move || {
                let res = promoter();
                let _ = tx.send(res);
                ctx.request_repaint();
            })
            .is_ok()
        {
            self.pending_settings_probe = Some(rx);
        }
    }

    /// Poll background handoff staging workers and child windows opening tabs moved from this
    /// window; close a source tab only after its child confirms the exact same document bytes
    /// opened, no Save As / modal dialog is in flight, and no new edits or typing occurred in this
    /// window since the launch.
    pub(crate) fn poll_pending_window_moves(&mut self, ctx: &egui::Context) {
        if self.pending_handoff_stages.is_empty() && self.pending_window_moves.is_empty() {
            return;
        }
        let defer_close = self.pickers.pending()
            || self.modal_open()
            || self.close_request.is_some()
            || self.fixed_pdf_job.is_some()
            || self.optimize_run.is_some()
            || self.scan_clean_run.is_some();
        let mut ready_stages = Vec::new();
        let mut stage_errors = Vec::new();
        let mut next_poll: Option<std::time::Duration> = None;
        let mut schedule_poll = |delay: std::time::Duration| {
            next_poll = Some(next_poll.map_or(delay, |d| d.min(delay)));
        };
        if defer_close {
            if !self.pending_handoff_stages.is_empty() {
                schedule_poll(PENDING_WINDOW_MOVE_POLL);
            }
        } else {
            self.pending_handoff_stages.retain(|stage| match stage.receiver.try_recv() {
                Ok(Ok(staged)) => {
                    ready_stages.push(staged);
                    false
                }
                Ok(Err(err)) => {
                    stage_errors.push(err);
                    false
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    schedule_poll(PENDING_WINDOW_MOVE_POLL);
                    true
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    stage_errors.push("document handoff worker stopped unexpectedly".into());
                    false
                }
            });
            for err in stage_errors {
                let localized = localize_new_window_error(&err);
                self.notify_fmt("Couldn't open a new window: {e}", &[("e", &localized)]);
            }
            for staged in ready_stages {
                if let Err(err) = self.finish_staged_handoff(staged) {
                    let localized = localize_new_window_error(&err);
                    self.notify_fmt("Couldn't open a new window: {e}", &[("e", &localized)]);
                }
            }
        }
        let mut to_close = Vec::new();
        let mut orphaned_detached = false;
        self.pending_window_moves.retain_mut(|pending| {
            if pending.confirmed.is_none() {
                if let Some(ack) = pending.ack_name.clone() {
                    match pending.store.poll_open_ack(&ack) {
                        crate::OpenAckState::Opened(fp) => {
                            if pending.detached_by_close_all || !pending.close_source_tab {
                                return false;
                            }
                            pending.confirmed = Some(fp);
                        }
                        crate::OpenAckState::Failed => {
                            if let Some(handoff) = &pending.handoff_name {
                                if pending.detached_by_close_all {
                                    match pending.store.orphan_handoff(handoff) {
                                        Ok(true) => orphaned_detached = true,
                                        Ok(false) => {}
                                        Err(e) => {
                                            log::warn!("couldn't orphan failed handoff {handoff} for recovery (will retry): {e}");
                                            pending.store.remove_open_ack(&ack);
                                            pending.ack_name = None;
                                            pending.started = std::time::Instant::now();
                                            pending.timeout = ORPHAN_HANDOFF_RETRY_POLL;
                                            schedule_poll(ORPHAN_HANDOFF_RETRY_POLL);
                                            return true;
                                        }
                                    }
                                } else {
                                    pending.store.remove_handoff(handoff);
                                }
                            }
                            return false;
                        }
                        crate::OpenAckState::Pending => {
                            if pending.started.elapsed() >= pending.timeout {
                                pending.store.remove_open_ack(&ack);
                                if let Some(handoff) = &pending.handoff_name {
                                    if pending.detached_by_close_all {
                                        match pending.store.orphan_handoff(handoff) {
                                            Ok(true) => orphaned_detached = true,
                                            Ok(false) => {}
                                            Err(e) => {
                                                log::warn!("couldn't orphan timed-out handoff {handoff} for recovery (will retry): {e}");
                                                pending.ack_name = None;
                                                pending.started = std::time::Instant::now();
                                                pending.timeout = ORPHAN_HANDOFF_RETRY_POLL;
                                                schedule_poll(ORPHAN_HANDOFF_RETRY_POLL);
                                                return true;
                                            }
                                        }
                                    } else {
                                        pending.store.remove_handoff(handoff);
                                    }
                                }
                                return false;
                            }
                            schedule_poll(PENDING_WINDOW_MOVE_POLL);
                            return true;
                        }
                    }
                } else if let Some(handoff) = &pending.handoff_name {
                    if !pending.store.has_handoff(handoff) {
                        return false;
                    }
                    let elapsed = pending.started.elapsed();
                    if elapsed >= pending.timeout {
                        if pending.detached_by_close_all {
                            match pending.store.orphan_handoff(handoff) {
                                Ok(true) => orphaned_detached = true,
                                Ok(false) => {}
                                Err(e) => {
                                    log::warn!("couldn't orphan handoff {handoff} for recovery (will retry): {e}");
                                    pending.started = std::time::Instant::now();
                                    pending.timeout = ORPHAN_HANDOFF_RETRY_POLL;
                                    schedule_poll(ORPHAN_HANDOFF_RETRY_POLL);
                                    return true;
                                }
                            }
                        } else {
                            pending.store.remove_handoff(handoff);
                        }
                        return false;
                    }
                    let wait = if pending.detached_by_close_all {
                        pending.timeout.saturating_sub(elapsed).max(PENDING_WINDOW_MOVE_POLL)
                    } else {
                        PENDING_WINDOW_MOVE_POLL
                    };
                    schedule_poll(wait);
                    return true;
                } else {
                    return false;
                }
            }
            if defer_close {
                // Keep waiting until Save As / modal finishes so we never close a tab out from
                // under an active save dialog, then re-verify path and generation afterwards.
                schedule_poll(PENDING_WINDOW_MOVE_POLL);
                return true;
            }
            if let Some(confirmed_fp) = pending.confirmed.take() {
                to_close.push((
                    pending.tab_key,
                    pending.doc_id,
                    pending.expected_path.clone(),
                    pending.expected_generation,
                    pending.expected_fingerprint.clone(),
                    pending.handoff_name.is_some(),
                    confirmed_fp,
                ));
            }
            false
        });
        for (tab_key, doc_id, expected_path, expected_generation, expected_fingerprint, via_handoff, confirmed_fp) in to_close {
            let doc_matches = self.session.get(doc_id).is_some_and(|d| {
                d.path.as_deref().filter(|p| !p.is_empty()) == expected_path.as_deref()
                    && d.edit_generation() == expected_generation
                    && (via_handoff || crate::RecoveryStore::content_fingerprint(&d.bytes) == expected_fingerprint)
            });
            let work_unchanged = if via_handoff {
                !self.views.iter().enumerate().any(|(i, v)| v.id == doc_id && self.has_unsaved_typing(i))
            } else {
                !self.document_has_unsaved_work(doc_id)
            };
            if self.views.len() > 1
                && confirmed_fp.as_deref() == Some(expected_fingerprint.as_str())
                && let Some(index) = self.tab_with_key(tab_key)
                && self.views.get(index).is_some_and(|v| v.id == doc_id)
                && doc_matches
                && work_unchanged
                && self.texts_lost_with(index).is_empty()
            {
                self.close_tab(index);
            }
        }
        if orphaned_detached {
            self.recovery_scan_pending = true;
            self.recovery_scan_backoff_step = 0;
            self.last_recovery_scan_poll = None;
            self.sync_recovery_prompt_lock();
            ctx.request_repaint();
        }
        if let Some(delay) = next_poll {
            ctx.request_repaint_after(delay);
        }
    }

    /// Launch the new window for a staged handoff bundle and register its [`PendingWindowMove`],
    /// cleaning up the bundle and confirmation marker immediately (via [`StagedHandoff::drop`]) if
    /// the source tab was closed, edited while staging (e.g. redaction/sanitization), or if
    /// spawning fails.
    fn finish_staged_handoff(&mut self, mut staged: StagedHandoff) -> Result<(), String> {
        let source_still_fresh = self.tab_with_key(staged.tab_key).and_then(|i| self.views.get(i)).is_some_and(|v| {
            v.id == staged.doc_id
                && self.session.get(v.id).is_some_and(|d| {
                    d.edit_generation() == staged.expected_generation
                        && d.path.as_deref().filter(|p| !p.is_empty()) == staged.expected_path.as_deref()
                })
        });
        if !source_still_fresh {
            return Ok(());
        }
        self.launch_new_window(&staged.request)?;
        // Ownership of cleanup now moves to `PendingWindowMove`.
        staged.armed = false;
        self.pending_window_moves.push(PendingWindowMove {
            tab_key: staged.tab_key,
            doc_id: staged.doc_id,
            expected_path: staged.expected_path.take(),
            expected_generation: staged.expected_generation,
            expected_fingerprint: std::mem::take(&mut staged.expected_fingerprint),
            close_source_tab: staged.close_source_tab && staged.ack_name.is_some(),
            handoff_name: Some(std::mem::take(&mut staged.handoff_name)),
            ack_name: staged.ack_name.take(),
            store: staged.store.clone(),
            started: std::time::Instant::now(),
            timeout: pending_window_move_timeout(staged.payload_bytes),
            confirmed: None,
            detached_by_close_all: false,
        });
        if let Some(ctx) = &self.ctx {
            ctx.request_repaint_after(PENDING_WINDOW_MOVE_POLL);
        }
        Ok(())
    }

    /// Cancel any in-flight background handoff staging for `tab_key` and either cancel or detach
    /// any unconfirmed launched handoff move.
    ///
    /// On a single-tab close (`keep_launched_handoff == false`, e.g. closing one tab and choosing
    /// "Don't save"), launched unconfirmed handoffs are cancelled and removed so discarded drafts
    /// never open in another window. On Quit / Close All (`keep_launched_handoff == true`), a
    /// launched handoff whose document state still matches the move is left intact for the
    /// already-spawned child window (while stale pre-edit/pre-save bundles are still cancelled).
    pub(crate) fn release_pending_handoffs_for_tab(&mut self, tab_key: u64, keep_launched_handoff: bool) {
        self.pending_handoff_stages.retain(|stage| {
            if stage.tab_key != tab_key {
                return true;
            }
            stage.cancelled.store(true, std::sync::atomic::Ordering::Release);
            false
        });
        let session = &self.session;
        self.pending_window_moves.retain_mut(|pending| {
            if pending.tab_key != tab_key || pending.confirmed.is_some() {
                return true;
            }
            if let Some(handoff) = &pending.handoff_name {
                let still_current = keep_launched_handoff
                    && session
                        .get(pending.doc_id)
                        .is_some_and(|d| d.edit_generation() == pending.expected_generation && (d.dirty || d.path.is_none()));
                if still_current {
                    // Keep monitoring: `on_exit` preserves it if quitting, and if this window stays
                    // open after Close All and the child later fails, `poll_pending_window_moves`
                    // orphans it so Recovery offers it immediately without a restart.
                    pending.detached_by_close_all = true;
                    true
                } else {
                    if let Some(ack) = &pending.ack_name {
                        pending.store.cancel_open_ack(ack);
                    }
                    pending.store.remove_handoff(handoff);
                    false
                }
            } else if keep_launched_handoff {
                if let Some(ack) = &pending.ack_name {
                    pending.store.remove_open_ack(ack);
                }
                false
            } else {
                true
            }
        });
    }

    /// Cancel any in-flight background handoff staging AND any unconfirmed launched handoff move
    /// for document `doc_id` (e.g. after Apply Redactions, Sanitize or Remove Hidden Information
    /// invalidates pre-edit copies so an unredacted bundle cannot be committed by a child window).
    /// Cancel in-flight handoff staging workers for `doc_id` and detach any launched, unconfirmed
    /// `--handoff` transfers so callers can cancel their ack markers and delete their bundles
    /// (either synchronously or on a background worker).
    pub(crate) fn take_pending_handoffs_for_doc(&mut self, doc_id: DocId) -> Vec<(crate::RecoveryStore, Option<String>, Option<String>)> {
        self.pending_handoff_stages.retain(|stage| {
            if stage.doc_id != doc_id {
                return true;
            }
            stage.cancelled.store(true, std::sync::atomic::Ordering::Release);
            false
        });
        let mut removed = Vec::new();
        self.pending_window_moves.retain(|pending| {
            if pending.doc_id != doc_id || pending.confirmed.is_some() || pending.handoff_name.is_none() {
                return true;
            }
            removed.push((pending.store.clone(), pending.ack_name.clone(), pending.handoff_name.clone()));
            false
        });
        removed
    }

    /// Cancel any in-flight or unconfirmed `--handoff` transfers for `doc_id` synchronously.
    pub(crate) fn cancel_pending_handoffs_for_doc(&mut self, doc_id: DocId) {
        for (store, ack, handoff) in self.take_pending_handoffs_for_doc(doc_id) {
            if let Some(ack) = &ack {
                store.cancel_open_ack(ack);
            }
            if let Some(handoff) = &handoff {
                store.remove_handoff(handoff);
            }
        }
    }

    /// Cancel unlaunched handoff staging workers and remove plain-path confirmation markers when
    /// this window exits. Launched, unconfirmed `--handoff` bundles (and their markers) are kept
    /// intact only while they still match the document's current unsaved state so an already-spawned
    /// child window can finish opening them—or Recovery can offer them if the child fails—instead
    /// of dropping edits when the parent quits early; bundles made stale by later edits or saves
    /// are cancelled and removed.
    pub(crate) fn cleanup_pending_window_moves(&mut self) {
        for stage in self.pending_handoff_stages.drain(..) {
            stage.cancelled.store(true, std::sync::atomic::Ordering::Release);
        }
        for pending in self.pending_window_moves.drain(..) {
            if pending.confirmed.is_some() {
                continue;
            }
            if let Some(handoff) = &pending.handoff_name {
                let still_current = pending.detached_by_close_all
                    || self
                        .session
                        .get(pending.doc_id)
                        .is_some_and(|d| d.edit_generation() == pending.expected_generation && (d.dirty || d.path.is_none()));
                if !still_current {
                    if let Some(ack) = &pending.ack_name {
                        pending.store.cancel_open_ack(ack);
                    }
                    pending.store.remove_handoff(handoff);
                }
            } else if let Some(ack) = &pending.ack_name {
                pending.store.remove_open_ack(ack);
            }
        }
    }

    /// Cached version of [`Self::tab_detach_block_reason`] for the per-frame tear-off drag badge,
    /// avoiding repeated AcroForm/XFA scans while hovering outside the window. On drop,
    /// [`Self::open_tab_in_new_window_result`] always re-runs the full uncached check.
    pub(crate) fn cached_tab_detach_block_reason(&mut self, index: usize) -> Option<&'static str> {
        let view = self.views.get(index)?;
        let doc = self.session.get(view.id)?;
        let key = (view.view_key(), view.id, doc.edit_generation(), doc.dirty);
        if let Some((k_view, k_doc, k_gen, k_dirty, reason)) = self.tab_drag_detach_cache
            && (k_view, k_doc, k_gen, k_dirty) == key
        {
            return reason;
        }
        let reason = self.tab_detach_block_reason(index);
        self.tab_drag_detach_cache = Some((key.0, key.1, key.2, key.3, reason));
        reason
    }

    /// If tab `index` cannot currently be opened in a new window, returns the English UI message
    /// explaining why (used by both [`Self::open_tab_in_new_window_result`] and the drag tear-off
    /// badge so hints and enforcement always match).
    pub(crate) fn tab_detach_block_reason(&self, index: usize) -> Option<&'static str> {
        let id = self.views.get(index).map(|v| v.id)?;
        let doc = self.session.get(id)?;
        let has_path = doc.path.as_deref().is_some_and(|p| !p.is_empty());
        let has_unsaved = self.document_has_unsaved_work(id);
        let has_loose_texts = !self.texts_lost_with(index).is_empty();
        // Clean saved file on disk: always allowed directly via its path (even if encrypted or
        // without a recovery folder).
        if has_path && !has_unsaved && !has_loose_texts {
            return None;
        }
        // Encrypted unsaved/pathless documents are never handed off across processes so passwords
        // and plaintext never leave this process.
        if doc.info.encrypted {
            return Some("Save the encrypted document first to open it in a new window.");
        }
        // In-memory password field values are intentionally omitted when writing bytes (#3926,
        // #3944), so handing off and closing the source tab would silently drop them.
        if doc.has_password_field_values() || self.views.iter().any(|v| v.id == id && v.has_typed_password(doc)) {
            return Some("Clear password fields or save the document first to open it in a new window.");
        }
        // Loose comment/reply drafts or blocked/pending edits cannot be serialized into the PDF yet.
        let blocked_typing = self.views.iter().any(|v| v.id == id && (v.pending_edit.is_some() || v.content.blocked().is_some()));
        if has_loose_texts || blocked_typing {
            return Some("Finish or discard the current text edit before opening in a new window.");
        }
        // Non-encrypted unsaved/pathless documents transfer through the private recovery folder.
        if self.recovery.is_none() && self.restart_store.is_none() {
            return Some("Save the document first to open it in a new window.");
        }
        None
    }

    /// Open tab `index` in a new window, returning an actionable error string on refusal or
    /// launch failure (stages handoffs on a background worker when running interactively with a
    /// live UI context so slow storage never freezes the window).
    pub(crate) fn open_tab_in_new_window_result(&mut self, index: usize, position: Option<egui::Pos2>) -> Result<(), String> {
        self.open_tab_in_new_window_inner(index, position, false)
    }

    /// Synchronous variant of [`Self::open_tab_in_new_window_result`] used by the UI control
    /// channel (`ui.command`) so callers always receive the real staging and launch outcome
    /// directly instead of an early acknowledgement while a background worker is still running.
    pub(crate) fn open_tab_in_new_window_sync(&mut self, index: usize, position: Option<egui::Pos2>) -> Result<(), String> {
        self.open_tab_in_new_window_inner(index, position, true)
    }

    fn open_tab_in_new_window_inner(&mut self, index: usize, position: Option<egui::Pos2>, force_sync: bool) -> Result<(), String> {
        let Some(view) = self.views.get(index) else {
            return Err("tab no longer exists".into());
        };
        let (tab_key, id, page, zoom_percent) = (
            view.view_key(),
            view.id,
            view.current.saturating_add(1),
            (view.fit == crate::canvas::Fit::None && view.zoom.is_finite() && view.zoom > 0.0)
                .then(|| (view.zoom * 100.0).round().clamp(8.0, 6400.0) as u32),
        );
        if let Some(reason) = self.tab_detach_block_reason(index) {
            return Err(reason.into());
        }
        // Commit any active form/text typing into the document before deciding whether it is clean
        // or needs a one-shot handoff bundle, so typed text travels with the tab.
        if !self.commit_typing_in(id) {
            return Err("Finish or discard the current text edit before opening in a new window.".into());
        }
        let Some(index) = self.tab_with_key(tab_key) else {
            return Err("tab no longer exists".into());
        };
        if let Some(reason) = self.tab_detach_block_reason(index) {
            return Err(reason.into());
        }
        let Some(doc) = self.session.get(id) else {
            return Err("tab no longer exists".into());
        };
        let clean_path = doc.path.clone().filter(|p| !p.is_empty());
        let needs_handoff = clean_path.is_none() || self.document_has_unsaved_work(id);

        if !needs_handoff {
            let Some(path) = clean_path else {
                return Err("Save the document first to open it in a new window.".into());
            };
            let expected_generation = doc.edit_generation();
            let expected_fingerprint = crate::RecoveryStore::content_fingerprint(&doc.bytes);
            let ack_store = (self.views.len() > 1).then(|| self.recovery.clone().or_else(|| self.restart_store.clone())).flatten();
            let ack_name = ack_store.as_ref().and_then(|store| match store.create_open_ack() {
                Ok(name) => Some(name),
                Err(e) => {
                    log::warn!("couldn't create open confirmation marker: {e}");
                    None
                }
            });
            let request = crate::new_window::NewWindowRequest {
                path: Some(path.clone()),
                handoff: None,
                page: Some(page),
                zoom_percent,
                position,
                position_physical: position.is_some() && !cfg!(target_os = "macos"),
                open_ack: ack_name.clone(),
                javascript: Some(self.session.javascript()),
            };
            if let Err(e) = self.launch_new_window(&request) {
                if let (Some(store), Some(name)) = (ack_store, ack_name) {
                    store.remove_open_ack(&name);
                }
                return Err(e);
            }
            if let (Some(store), Some(name)) = (ack_store, ack_name) {
                self.pending_window_moves.push(PendingWindowMove {
                    tab_key,
                    doc_id: id,
                    expected_path: Some(path),
                    expected_generation,
                    expected_fingerprint,
                    close_source_tab: true,
                    handoff_name: None,
                    ack_name: Some(name),
                    store,
                    started: std::time::Instant::now(),
                    timeout: pending_window_move_timeout(doc.bytes.len()),
                    confirmed: None,
                    detached_by_close_all: false,
                });
                if let Some(ctx) = &self.ctx {
                    ctx.request_repaint_after(PENDING_WINDOW_MOVE_POLL);
                }
            }
            return Ok(());
        }

        // Unsaved or pathless non-encrypted document: stage a private one-shot handoff bundle.
        if doc.info.encrypted {
            return Err("Save the encrypted document first to open it in a new window.".into());
        }
        if doc.has_password_field_values() || self.views.iter().any(|v| v.id == id && v.has_typed_password(doc)) {
            return Err("Clear password fields or save the document first to open it in a new window.".into());
        }
        let Some(store) = self.recovery.clone().or_else(|| self.restart_store.clone()) else {
            return Err("Save the document first to open it in a new window.".into());
        };
        if self.pending_handoff_stages.iter().any(|s| s.tab_key == tab_key) {
            return Ok(());
        }
        let meta = crate::HandoffMeta {
            name: doc.name.clone(),
            path: clean_path.clone(),
            dirty: doc.dirty,
            placed_signature: self.placed_signatures.contains(&id),
            redactions: self.redactions.get(&id).copied().unwrap_or_default(),
            instance: store.instance(),
            xfa_scripts_off: doc.xfa_scripts_off(),
        };
        let expected_generation = doc.edit_generation();
        // Enforce `MAX_HANDOFF_BYTES` before allocating, then apply the normal save filter
        // (`drop_unlinked: true`) so deleted comments or cleared redaction marks cannot leak into
        // the handed-off baseline while keeping signed PDFs incremental.
        let max_bytes = usize::try_from(crate::recovery::MAX_HANDOFF_BYTES).unwrap_or(usize::MAX);
        let bytes = self.session.handoff_bytes(id, max_bytes).map_err(|e| match e {
            pdfcraft_engine::EditError::Write(ref msg) if msg == "handoff document is too large" => {
                "This document has unsaved changes over 256 MiB. Save it first before opening it in a new window.".to_owned()
            }
            other => format!("couldn't prepare document handoff: {other}"),
        })?;
        let payload_bytes = bytes.len();
        let close_source_tab = self.views.len() > 1;
        let position_physical = position.is_some() && !cfg!(target_os = "macos");
        let build_staged = move || -> Result<StagedHandoff, String> {
            let expected_fingerprint = crate::RecoveryStore::content_fingerprint(&bytes);
            let handoff_name = store.write_handoff(&meta, &bytes).map_err(|e| format!("couldn't prepare document handoff: {e}"))?;
            // Always try to create an open confirmation marker for staged handoffs (even when this
            // window keeps its single tab) so failed or crashed child launches clean up the bundle.
            let ack_name = match store.create_open_ack() {
                Ok(name) => Some(name),
                Err(e) => {
                    log::warn!("couldn't create open confirmation marker: {e}");
                    None
                }
            };
            let request = crate::new_window::NewWindowRequest {
                path: None,
                handoff: Some(handoff_name.clone()),
                page: Some(page),
                zoom_percent,
                position,
                position_physical,
                open_ack: ack_name.clone(),
                // Leave unset so `launch_new_window` forwards the live JavaScript preference at
                // spawn time rather than a stale value captured before background staging finished.
                javascript: None,
            };
            Ok(StagedHandoff {
                tab_key,
                doc_id: id,
                expected_path: clean_path,
                expected_generation,
                expected_fingerprint,
                payload_bytes,
                close_source_tab,
                handoff_name,
                ack_name,
                store,
                request,
                armed: true,
            })
        };
        if force_sync || self.run_inline || self.ctx.is_none() {
            let staged = build_staged()?;
            return self.finish_staged_handoff(staged);
        }
        let Some(ctx) = self.ctx.clone() else {
            let staged = build_staged()?;
            return self.finish_staged_handoff(staged);
        };
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_cancelled = std::sync::Arc::clone(&cancelled);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("pdfcraft-handoff".into())
            .spawn(move || {
                if worker_cancelled.load(std::sync::atomic::Ordering::Acquire) {
                    return;
                }
                let result = build_staged();
                if worker_cancelled.load(std::sync::atomic::Ordering::Acquire) {
                    // Dropping `result` triggers `StagedHandoff::drop` and removes the bundle.
                    return;
                }
                // If the receiver was already dropped (tab closed or window exited), dropping the
                // returned `SendError` drops `StagedHandoff` and cleans up automatically.
                let _ = tx.send(result);
                ctx.request_repaint();
            })
            .map_err(|e| format!("couldn't start document handoff worker: {e}"))?;
        self.pending_handoff_stages.push(PendingHandoffStage { tab_key, doc_id: id, cancelled, receiver: rx });
        Ok(())
    }

    /// Open tab `index` in a new window at optional `position` (physical desktop pixels on Windows
    /// and X11; logical screen points on macOS). When other tabs remain in this window and a
    /// recovery store is available to confirm the child opened the exact same document bytes, the
    /// source tab stays open until the child confirms success (and any active Save As / modal
    /// finishes) and is then closed automatically. When it is the only tab (or no confirmation
    /// channel exists), this window keeps its view open. Returns `true` when the new window was
    /// launched.
    pub fn open_tab_in_new_window(&mut self, index: usize, position: Option<egui::Pos2>) -> bool {
        match self.open_tab_in_new_window_result(index, position) {
            Ok(()) => true,
            Err(e) if e == "Save the document first to open it in a new window." => {
                self.notify_tr("Save the document first to open it in a new window.");
                false
            }
            Err(e) if e == "Save the encrypted document first to open it in a new window." => {
                self.notify_tr("Save the encrypted document first to open it in a new window.");
                false
            }
            Err(e) if e == "Clear password fields or save the document first to open it in a new window." => {
                self.notify_tr("Clear password fields or save the document first to open it in a new window.");
                false
            }
            Err(e) if e == "Finish or discard the current text edit before opening in a new window." => {
                self.notify_tr("Finish or discard the current text edit before opening in a new window.");
                false
            }
            Err(e) if e == "This document has unsaved changes over 256 MiB. Save it first before opening it in a new window." => {
                self.notify_tr("This document has unsaved changes over 256 MiB. Save it first before opening it in a new window.");
                false
            }
            Err(e) if e == "New windows are not available here" => {
                self.notify_tr("New windows are not available here");
                false
            }
            Err(e) => {
                let localized = localize_new_window_error(&e);
                self.notify_fmt("Couldn't open a new window: {e}", &[("e", &localized)]);
                false
            }
        }
    }

    pub(crate) fn tab_action(&mut self, action: Action) {
        match action {
            Action::Close(tab) => {
                if let Some(i) = self.tab_with_key(tab) {
                    self.request_close_tab(i);
                }
            }
            Action::Split { tab, down } => {
                if let Some(i) = self.tab_with_key(tab) {
                    self.split_tab(i, down);
                }
            }
            Action::OpenInNewWindow(tab) => {
                if let Some(i) = self.tab_with_key(tab) {
                    self.open_tab_in_new_window(i, None);
                }
            }
            Action::Reopen => {
                if let Some(path) = self.closed_tabs.last().cloned() {
                    // A tab may already have been reopened through File > Open (ignore handed-off
                    // or recovered drafts whose path is only a Save-As suggestion).
                    if let Some(index) = self.tab_showing(&path) {
                        self.active = Some(index);
                        self.closed_tabs.pop();
                    } else {
                        let tabs = self.views.len();
                        self.open_path(&path);
                        // open_path reports errors through notifications, not a Result.
                        // Keep the entry until an actual document tab has been opened.
                        if self.views.len() > tabs {
                            self.closed_tabs.pop();
                        }
                    }
                }
            }
            Action::Reveal(id) => {
                if let Some(path) = self.session.get(id).and_then(|d| d.path.clone()) {
                    self.reveal_path(std::path::Path::new(&path));
                }
            }
            Action::Rename(id) => self.start_rename(id),
        }
    }
}

/// Blocking: call it from a worker thread ([`crate::PdfCraftApp::reveal_path`]).
fn reveal(path: &std::path::Path) -> Result<(), String> {
    // Absolute paths also prevent a filename starting with '-' becoming an option.
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    if !path.try_exists().map_err(|e| e.to_string())? {
        return Err("The file no longer exists".into());
    }
    let platform = std::env::consts::OS;
    let run =
        |program: &str, args: &[std::ffi::OsString]| reveal_process(program, args).output().map(|o| o.status.success()).map_err(|e| e.to_string());
    reveal_via(platform, &path, run)
}

/// The process that runs `program` with `args`. Windows: `reveal_command` already quotes what
/// Explorer needs quoted, and Rust's own quoting of an argument with a space breaks `/select,`
/// (#2579), so the arguments go on the command line as written.
fn reveal_process(program: &str, args: &[std::ffi::OsString]) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        for arg in args {
            command.raw_arg(arg);
        }
    }
    #[cfg(not(windows))]
    command.args(args);
    command
}

fn reveal_via(
    platform: &str,
    path: &std::path::Path,
    mut run: impl FnMut(&str, &[std::ffi::OsString]) -> Result<bool, String>,
) -> Result<(), String> {
    let (program, args) = reveal_command(platform, path)?;
    if run(program, &args).unwrap_or(false) {
        return Ok(());
    }
    Err("Could not reveal the file in the system file manager".into())
}

fn reveal_command(platform: &str, path: &std::path::Path) -> Result<(&'static str, Vec<std::ffi::OsString>), String> {
    match platform {
        "windows" => {
            // Explorer reads `/select,"<object>"`: the path quoted after the comma (#2579). Quoting
            // the whole argument instead ("/select,C:\a b.pdf", what an ordinary argument with a
            // space becomes) opens Documents. A Windows path can't contain `"`, so the quotes
            // can't be closed early; one that does is refused.
            if path.as_os_str().as_encoded_bytes().contains(&b'"') {
                return Err("The file name can't be shown in File Explorer".into());
            }
            let mut selection = std::ffi::OsString::from("/select,\"");
            selection.push(path);
            selection.push("\"");
            Ok(("explorer.exe", vec![selection]))
        }
        "macos" => Ok(("open", vec!["-R".into(), path.as_os_str().into()])),
        _ => Err("File reveal is not available on this platform".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const PDF: &[u8] = include_bytes!("../../tests/data/form.pdf");

    #[test]
    fn confirmed_close_uses_id_and_cancel_keeps_history_empty() {
        let mut app = crate::PdfCraftApp::new();
        app.open_bytes("first.pdf", Some("/tmp/first.pdf".into()), PDF.to_vec()).unwrap();
        let (first, first_tab) = (app.views[0].id, app.views[0].view_key());
        app.open_bytes("second.pdf", None, PDF.to_vec()).unwrap();
        app.session.apply(first, pdfcraft_engine::Edit::InsertBlankPage { at: 0, width: 300.0, height: 400.0 }).unwrap();
        app.tab_action(Action::Close(first_tab));
        assert_eq!(app.views.len(), 2);
        assert!(app.closed_tabs.is_empty());
        app.resolve_close(&egui::Context::default(), None);
        assert!(app.closed_tabs.is_empty());
        app.tab_action(Action::Close(first_tab));
        app.resolve_close(&egui::Context::default(), Some(false));
        assert_eq!(app.views.len(), 1);
        assert_eq!(app.closed_tabs, ["/tmp/first.pdf"]);
        assert_eq!(app.active, Some(0));
        app.close_tab(0);
        assert_eq!(app.closed_tabs.len(), 1, "pathless tabs are not recorded");
    }

    #[test]
    fn reopen_reads_saved_file_and_history_is_bounded() {
        use std::io::Write as _;
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("pdfcraft-tab-{}-{nonce}-年度 report.pdf", std::process::id()));
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).unwrap();
        file.write_all(PDF).unwrap();
        drop(file);
        let mut app = crate::PdfCraftApp::new();
        let path_text = path.to_str().unwrap();
        for _ in 0..12 {
            app.open_path(path_text);
            app.close_tab(0);
        }
        assert_eq!(app.closed_tabs.len(), 10);
        app.tab_action(Action::Reopen);
        assert_eq!(app.views.len(), 1);
        let doc = app.session.get(app.views[0].id).unwrap();
        assert_eq!(doc.path.as_deref(), Some(path_text));
        assert!(!doc.dirty);
        assert_eq!(app.closed_tabs.len(), 9);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn failed_reopen_keeps_history_and_retry_does_not_duplicate_tabs() {
        use std::io::Write as _;
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("pdfcraft-retry-{}-{nonce}.pdf", std::process::id()));
        let text = path.to_str().unwrap();
        let mut file = std::fs::OpenOptions::new().create_new(true).write(true).open(&path).unwrap();
        file.write_all(PDF).unwrap();
        drop(file);
        let mut app = crate::PdfCraftApp::new();
        app.open_path(text);
        app.close_tab(0);
        std::fs::remove_file(&path).unwrap();
        app.tab_action(Action::Reopen);
        assert!(app.views.is_empty());
        assert_eq!(app.closed_tabs, [text]);
        std::fs::write(&path, PDF).unwrap();
        app.tab_action(Action::Reopen);
        assert_eq!(app.views.len(), 1);
        assert!(app.closed_tabs.is_empty());
        app.closed_tabs.push(text.into());
        app.tab_action(Action::Reopen);
        assert_eq!(app.views.len(), 1, "an already-open file is selected, not duplicated");
        assert!(app.closed_tabs.is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_failed_reveal_is_reported_back_to_the_ui_thread() {
        let mut app = crate::PdfCraftApp::new();
        app.run_inline = true;
        app.reveal_path(std::path::Path::new("/pdfcraft-no-such-dir/missing.pdf"));
        assert!(app.toast.is_none(), "nothing is shown until the UI thread takes the report");
        app.show_reveal_errors();
        assert_eq!(app.toast.as_ref().map(|t| t.0.as_str()), Some("The file no longer exists"));
    }

    #[test]
    fn an_unavailable_file_manager_is_reported() {
        let path = std::path::Path::new("/tmp/年度 & reports/file.pdf");
        for platform in ["macos", "windows"] {
            assert!(reveal_via(platform, path, |_, _| Ok(false)).is_err(), "{platform}");
            assert!(reveal_via(platform, path, |_, _| Err("command missing".into())).is_err(), "{platform}");
        }
        assert!(reveal_via("linux", path, |_, _| Ok(true)).is_err(), "no other platform reveals");
    }

    /// #2579 (review of #2625): the `/select,"…"` argument reaches the process exactly as written.
    /// `cmd /c echo` prints its command line back; with Rust's own quoting (`args`) it would come
    /// back wrapped in quotes with the inner ones escaped, which Explorer reads as no selection.
    #[cfg(windows)]
    #[test]
    fn the_reveal_argument_reaches_the_process_as_written() {
        let (_, args) = reveal_command("windows", std::path::Path::new(r"C:\Reports\annual report.pdf")).unwrap();
        let mut echo: Vec<std::ffi::OsString> = ["/d", "/c", "echo"].map(std::ffi::OsString::from).to_vec();
        echo.extend(args);
        let out = reveal_process("cmd", &echo).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), r#"/select,"C:\Reports\annual report.pdf""#);
    }

    #[test]
    fn reveal_arguments_preserve_spaces_and_unicode() {
        let path = std::path::Path::new("/tmp/年度 report.pdf");
        let (exe, args) = reveal_command("macos", path).unwrap();
        assert_eq!(exe, "open");
        assert_eq!(args, [std::ffi::OsString::from("-R"), path.as_os_str().into()]);
        let (exe, args) = reveal_command("windows", path).unwrap();
        assert_eq!(exe, "explorer.exe");
        assert_eq!(args, [std::ffi::OsString::from("/select,\"/tmp/年度 report.pdf\"")]);
        // #2579: the path is quoted after the comma, never the whole argument, which Explorer
        // reads as no selection and answers by opening Documents.
        let special = std::path::Path::new(r"C:\Reports\年度 report, #1 & (draft).pdf");
        let (_, windows) = reveal_command("windows", special).unwrap();
        assert_eq!(windows, [std::ffi::OsString::from(r#"/select,"C:\Reports\年度 report, #1 & (draft).pdf""#)]);
        assert!(reveal_command("windows", std::path::Path::new(r#"C:\a" b.pdf"#)).is_err(), "a quote can't end the path early");
    }

    #[test]
    fn open_in_new_window_waits_for_child_confirmation_before_closing_source_tab() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("pdfcraft-open-ack-{}-{nonce}", std::process::id()));
        let store = crate::RecoveryStore::new(&dir);
        let launched = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = std::sync::Arc::clone(&launched);
        let mut app = crate::PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.enable_recovery(store.clone());
        app.new_window_launcher = Some(std::sync::Arc::new(move |req| {
            sink.lock().unwrap().push(req.clone());
            Ok(())
        }));

        // File ▸ New window launches a blank window forwarding the parent's current JS setting.
        app.session.set_javascript(false);
        assert!(app.execute("file.new_window"));
        assert_eq!(launched.lock().unwrap().as_slice(), &[crate::new_window::NewWindowRequest { javascript: Some(false), ..Default::default() }]);
        launched.lock().unwrap().clear();

        // Two saved tabs: moving the first passes its page/zoom/position and keeps the tab until
        // the child confirms the document opened.
        let two_page = pdfcraft_engine::Session::new().create_blank(595.0, 842.0, 3).unwrap();
        app.open_bytes("first.pdf", Some("/tmp/first.pdf".into()), two_page.to_vec()).unwrap();
        app.open_bytes("second.pdf", Some("/tmp/second.pdf".into()), two_page.to_vec()).unwrap();
        app.views[0].go_to_page(2);
        app.views[0].set_zoom(1.5);
        assert!(app.open_tab_in_new_window(0, Some(egui::pos2(300.0, 120.0))));
        assert_eq!(app.views.len(), 2, "source tab stays open while child open is pending");
        let req = launched.lock().unwrap().remove(0);
        assert_eq!(req.path.as_deref(), Some("/tmp/first.pdf"));
        assert_eq!(req.page, Some(3));
        assert_eq!(req.zoom_percent, Some(150));
        assert_eq!(req.position, Some(egui::pos2(300.0, 120.0)));
        assert_eq!(req.javascript, Some(false), "child inherits disabled JavaScript immediately");
        let ack = req.open_ack.expect("multi-tab move creates an open confirmation marker");

        // Still pending: polling keeps the tab open.
        let ctx = egui::Context::default();
        app.poll_pending_window_moves(&ctx);
        assert_eq!(app.views.len(), 2);

        // Child confirms open with matching bytes fingerprint: polling closes the source tab.
        let fp = crate::RecoveryStore::content_fingerprint(&two_page);
        store.write_open_ack_with_fingerprint(&ack, true, Some(&fp));
        app.poll_pending_window_moves(&ctx);
        assert_eq!(app.views.len(), 1);
        assert_eq!(app.session.get(app.views[0].id).unwrap().name, "second.pdf");

        // If the child opened a different on-disk version (different fingerprint), source stays open.
        app.open_bytes("replaced.pdf", Some("/tmp/replaced.pdf".into()), two_page.to_vec()).unwrap();
        assert!(app.open_tab_in_new_window(1, None));
        let replaced_ack = launched.lock().unwrap().remove(0).open_ack.unwrap();
        let other_pdf = pdfcraft_engine::Session::new().create_blank(400.0, 500.0, 1).unwrap();
        let other_fp = crate::RecoveryStore::content_fingerprint(&other_pdf);
        store.write_open_ack_with_fingerprint(&replaced_ack, true, Some(&other_fp));
        app.poll_pending_window_moves(&ctx);
        assert_eq!(app.views.len(), 2, "source tab stays open when child opened a different file version");
        app.close_tab(1);

        // If a modal dialog / Save As is active when confirmation arrives, auto-close defers
        // until it closes and then re-checks path & generation.
        app.open_bytes("modal-wait.pdf", Some("/tmp/modal-wait.pdf".into()), two_page.to_vec()).unwrap();
        assert!(app.open_tab_in_new_window(1, None));
        let modal_ack = launched.lock().unwrap().remove(0).open_ack.unwrap();
        app.dialog = Some(crate::Dialog::Properties(crate::PropsTab::Description));
        store.write_open_ack_with_fingerprint(&modal_ack, true, Some(&fp));
        app.poll_pending_window_moves(&ctx);
        assert_eq!(app.views.len(), 2, "auto-close defers while modal/picker is active");
        app.dialog = None;
        app.poll_pending_window_moves(&ctx);
        assert_eq!(app.views.len(), 1, "deferred close completes once modal ends with unchanged doc");

        // If the child reports a failure (e.g., file moved or password cancelled), source tab stays.
        app.open_bytes("third.pdf", Some("/tmp/third.pdf".into()), two_page.to_vec()).unwrap();
        assert!(app.open_tab_in_new_window(1, None));
        let fail_ack = launched.lock().unwrap().remove(0).open_ack.unwrap();
        store.write_open_ack(&fail_ack, false);
        app.poll_pending_window_moves(&ctx);
        assert_eq!(app.views.len(), 2, "failed child open preserves the source tab");

        // If the user edits the source tab before confirmation arrives, keep it even on ok.
        let third_id = app.views[1].id;
        assert!(app.open_tab_in_new_window(1, None));
        let edited_ack = launched.lock().unwrap().remove(0).open_ack.unwrap();
        app.session.apply(third_id, pdfcraft_engine::Edit::InsertBlankPage { at: 0, width: 300.0, height: 400.0 }).unwrap();
        store.write_open_ack_with_fingerprint(&edited_ack, true, Some(&fp));
        app.poll_pending_window_moves(&ctx);
        assert_eq!(app.views.len(), 2, "source tab edited while pending is never discarded");

        // If the user performs Save As on the source tab while pending (clean, new path/generation),
        // the source tab must still stay open when the old copy's confirmation arrives.
        let save_as_path = dir.join("saved-as.pdf");
        let saved_as_str = save_as_path.to_str().unwrap().to_string();
        app.close_tab(1);
        app.open_bytes("fourth.pdf", Some("/tmp/fourth.pdf".into()), two_page.to_vec()).unwrap();
        let fourth_id = app.views[1].id;
        assert!(app.open_tab_in_new_window(1, None));
        let save_as_ack = launched.lock().unwrap().remove(0).open_ack.unwrap();
        app.session.mark_saved(fourth_id, two_page.clone(), Some(saved_as_str)).unwrap();
        assert!(!app.session.get(fourth_id).unwrap().dirty);
        store.write_open_ack_with_fingerprint(&save_as_ack, true, Some(&fp));
        app.poll_pending_window_moves(&ctx);
        assert_eq!(app.views.len(), 2, "source tab saved under a new path while pending must not close");

        // Single remaining tab: launches the new window without requesting a move close.
        app.close_tab(1);
        assert!(app.open_tab_in_new_window(0, None));
        assert_eq!(app.views.len(), 1);
        let single_req = launched.lock().unwrap().remove(0);
        assert_eq!(single_req.path.as_deref(), Some("/tmp/second.pdf"));
        assert!(single_req.open_ack.is_none());

        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_ack_stays_bound_to_its_target_open_request() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("pdfcraft-ack-bound-{}-{nonce}", std::process::id()));
        let store = crate::RecoveryStore::new(&dir);
        let two_page = pdfcraft_engine::Session::new().create_blank(595.0, 842.0, 2).unwrap();
        let enc_path = dir.join("enc.pdf");
        let other_path = dir.join("other.pdf");
        std::fs::create_dir_all(&dir).unwrap();
        let mut enc_session = pdfcraft_engine::Session::new();
        let enc_id = enc_session.open_new("enc.pdf", two_page.clone()).unwrap();
        enc_session
            .apply(enc_id, pdfcraft_engine::Edit::Protect(pdfcraft_engine::Protection { open_password: Some("secret".into()), ..Default::default() }))
            .unwrap();
        std::fs::write(&enc_path, &*enc_session.save_bytes(enc_id).unwrap()).unwrap();
        std::fs::write(&other_path, &*two_page).unwrap();

        let ack = store.create_open_ack().unwrap();
        let mut child = crate::PdfCraftApp::new();
        child.set_open_ack(store.clone(), ack.clone());
        child.open_path_with_launch_options(enc_path.to_str().unwrap(), None, None, Vec::new());
        assert!(child.password_prompt.is_some());
        assert_eq!(store.poll_open_ack(&ack), crate::OpenAckState::Pending);

        // Another unrelated background open finishing while the password prompt is up must not
        // consume or confirm the encrypted document's ack.
        let (sender, receiver) = std::sync::mpsc::channel();
        let prepared = child.session.prepare_open("other.pdf", Some(other_path.to_str().unwrap().into()), two_page.clone(), None);
        child.pending_opens.push(crate::PendingOpen {
            token: 99,
            receiver,
            name: "other.pdf".into(),
            path: Some(other_path.to_str().unwrap().into()),
            stamp: None,
            activate: false,
            after_open: None,
            recovered: None,
            then: None,
            display_override: None,
            launch_options: Vec::new(),
            open_ack: None,
            ready: None,
        });
        sender
            .send(crate::open_worker::ResultMessage {
                token: 99,
                kind: crate::open_worker::ResultKind::Prepared { bytes: two_page.clone(), result: Box::new(prepared) },
            })
            .unwrap();
        // `finish_open` runs on `other.pdf`; keep verifying the target ack was NOT confirmed as Opened.
        child.poll_pending_opens();
        assert!(!matches!(store.poll_open_ack(&ack), crate::OpenAckState::Opened(_)), "unrelated open must never confirm target ack");

        // Fresh check with explicit cancel: cancelling the password prompt marks target ack Failed.
        let ack2 = store.create_open_ack().unwrap();
        let mut child2 = crate::PdfCraftApp::new();
        child2.set_open_ack(store.clone(), ack2.clone());
        child2.open_path_with_launch_options(enc_path.to_str().unwrap(), None, None, Vec::new());
        assert!(child2.password_prompt.is_some());
        assert_eq!(store.poll_open_ack(&ack2), crate::OpenAckState::Pending);
        child2.submit_password(None);
        assert_eq!(store.poll_open_ack(&ack2), crate::OpenAckState::Failed);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_in_new_window_refuses_unsaved_or_pathless_and_keeps_tab_on_spawn_error() {
        let launched = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = std::sync::Arc::clone(&launched);
        let mut app = crate::PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.new_window_launcher = Some(std::sync::Arc::new(move |req| {
            sink.lock().unwrap().push(req.clone());
            Err("spawn failed".into())
        }));

        app.open_bytes("unsaved.pdf", None, PDF.to_vec()).unwrap();
        app.open_bytes("dirty.pdf", Some("/tmp/dirty.pdf".into()), PDF.to_vec()).unwrap();
        let dirty_id = app.views[1].id;
        app.session.apply(dirty_id, pdfcraft_engine::Edit::InsertBlankPage { at: 0, width: 300.0, height: 400.0 }).unwrap();
        app.open_bytes("clean.pdf", Some("/tmp/clean.pdf".into()), PDF.to_vec()).unwrap();

        assert!(!app.open_tab_in_new_window(0, None));
        assert_eq!(app.toast.as_ref().map(|t| t.0.as_str()), Some("Save the document first to open it in a new window."));
        assert!(!app.open_tab_in_new_window(1, None));
        assert_eq!(app.toast.as_ref().map(|t| t.0.as_str()), Some("Save the document first to open it in a new window."));
        assert!(launched.lock().unwrap().is_empty());

        // Spawn error keeps the tab open and surfaces the error.
        assert!(!app.open_tab_in_new_window(2, None));
        assert_eq!(app.views.len(), 3);
        assert_eq!(app.toast.as_ref().map(|t| t.0.as_str()), Some("Couldn't open a new window: spawn failed"));
    }

    #[test]
    fn unsaved_and_pathless_handoff_transfers_edits_protects_encrypted_and_cleans_up_failures() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("pdfcraft-handoff-unit-{}-{nonce}", std::process::id()));
        let store = crate::RecoveryStore::new(&dir);
        let launched = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = std::sync::Arc::clone(&launched);
        let fail_next = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fail_flag = std::sync::Arc::clone(&fail_next);

        let mut parent = crate::PdfCraftApp::new();
        parent.enable_recovery(store.clone());
        parent.new_window_launcher = Some(std::sync::Arc::new(move |req| {
            if fail_flag.swap(false, std::sync::atomic::Ordering::SeqCst) {
                return Err("spawn failed".into());
            }
            sink.lock().unwrap().push(req.clone());
            Ok(())
        }));

        let base_pdf = pdfcraft_engine::Session::new().create_blank(595.0, 842.0, 2).unwrap();
        parent.open_bytes("draft.pdf", Some("/tmp/draft.pdf".into()), base_pdf.to_vec()).unwrap();
        parent.open_bytes("stay.pdf", Some("/tmp/stay.pdf".into()), base_pdf.to_vec()).unwrap();
        // Edit `draft.pdf` to add a 3rd page so it is dirty.
        let draft_id = parent.views[0].id;
        parent.session.apply(draft_id, pdfcraft_engine::Edit::InsertBlankPage { at: 2, width: 595.0, height: 842.0 }).unwrap();
        assert!(parent.session.get(draft_id).unwrap().dirty);
        parent.views[0].go_to_page(2);
        parent.views[0].set_zoom(1.25);

        // 1. Hand off dirty document to a new window and open it in a simulated child app.
        assert!(parent.open_tab_in_new_window(0, None));
        assert_eq!(parent.views.len(), 2, "dirty source tab waits for child confirmation before closing");
        let req = launched.lock().unwrap().remove(0);
        assert!(req.path.is_none());
        let handoff_name = req.handoff.clone().expect("dirty doc uses --handoff");
        let ack_name = req.open_ack.clone().expect("multi-tab move creates --open-ack");

        let mut child = crate::PdfCraftApp::new();
        child.enable_recovery(store.clone());
        child.set_open_ack(store.clone(), ack_name);
        let child_opts = vec![("page".into(), "3".into()), ("zoom".into(), "125".into())];
        child.open_handoff_with_launch_options(&handoff_name, None, child_opts).unwrap();
        assert_eq!(child.views.len(), 1);
        let child_id = child.views[0].id;
        let child_doc = child.session.get(child_id).unwrap();
        assert_eq!(child_doc.info.pages.len(), 3, "edited 3rd page transferred");
        assert!(child_doc.dirty, "child tab stays dirty");
        assert_eq!(child_doc.path.as_deref(), Some("/tmp/draft.pdf"));
        assert!(child.recovered_paths.contains(&child_id), "sidecar path stays gated by Save As (#3923)");
        assert_eq!(child.views[0].current, 2);

        // Once child confirmed with the exact fingerprint, parent closes the dirty tab without a
        // Save prompt.
        let ctx = egui::Context::default();
        parent.poll_pending_window_moves(&ctx);
        assert_eq!(parent.views.len(), 1, "dirty source tab closed cleanly after child confirmed");
        assert!(parent.close_request.is_none(), "no save prompt shown on confirmed handoff");
        assert_eq!(parent.session.get(parent.views[0].id).unwrap().name, "stay.pdf");

        // 2. If the user edits the source tab while handoff is still pending, parent keeps it open.
        parent.open_bytes("untitled.pdf", None, base_pdf.to_vec()).unwrap();
        let untitled_id = parent.views[1].id;
        assert!(parent.open_tab_in_new_window(1, None));
        let req2 = launched.lock().unwrap().remove(0);
        let handoff2 = req2.handoff.unwrap();
        let ack2 = req2.open_ack.unwrap();
        // Edit in parent BEFORE child confirmation is polled.
        parent.session.apply(untitled_id, pdfcraft_engine::Edit::InsertBlankPage { at: 0, width: 300.0, height: 400.0 }).unwrap();
        let mut child2 = crate::PdfCraftApp::new();
        child2.enable_recovery(store.clone());
        child2.set_open_ack(store.clone(), ack2);
        child2.open_handoff_with_launch_options(&handoff2, None, Vec::new()).unwrap();
        parent.poll_pending_window_moves(&ctx);
        assert_eq!(parent.views.len(), 2, "source tab edited mid-handoff is never closed");

        // 3. Failed child open removes the handoff bundle and preserves the source tab.
        assert!(parent.open_tab_in_new_window(1, None));
        let req3 = launched.lock().unwrap().remove(0);
        let handoff3 = req3.handoff.unwrap();
        let ack3 = req3.open_ack.unwrap();
        store.write_open_ack(&ack3, false);
        parent.poll_pending_window_moves(&ctx);
        assert_eq!(parent.views.len(), 2, "failed child open keeps dirty source tab");
        assert!(store.take_handoff(&handoff3).is_err(), "failed move cleans up handoff bundle");

        // 4. Spawn error immediately removes the handoff bundle and keeps the source tab.
        fail_next.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(!parent.open_tab_in_new_window(1, None));
        assert_eq!(parent.views.len(), 2);
        let leftover = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("handoff-")).count();
        assert_eq!(leftover, 0, "spawn failure leaves zero handoff files behind");

        // 5. Encrypted unsaved document is refused, and tampered encrypted handoff bundles are
        //    rejected on the child side too.
        parent.open_bytes("secret.pdf", None, base_pdf.to_vec()).unwrap();
        let secret_id = parent.views[2].id;
        parent
            .session
            .apply(secret_id, pdfcraft_engine::Edit::Protect(pdfcraft_engine::Protection { open_password: Some("pw".into()), ..Default::default() }))
            .unwrap();
        assert!(!parent.open_tab_in_new_window(2, None));
        assert_eq!(parent.toast.as_ref().map(|t| t.0.as_str()), Some("Save the encrypted document first to open it in a new window."));
        let enc_bytes = parent.session.save_bytes(secret_id).unwrap();
        let tampered = store
            .write_handoff(
                &crate::HandoffMeta {
                    name: "secret.pdf".into(),
                    path: None,
                    dirty: true,
                    placed_signature: false,
                    redactions: crate::Redactions::default(),
                    instance: store.instance(),
                    xfa_scripts_off: false,
                },
                &enc_bytes,
            )
            .unwrap();
        let tampered_ack = store.create_open_ack().unwrap();
        let mut child_enc = crate::PdfCraftApp::new();
        child_enc.enable_recovery(store.clone());
        child_enc.set_open_ack(store.clone(), tampered_ack.clone());
        assert!(child_enc.open_handoff_with_launch_options(&tampered, None, Vec::new()).is_err());
        assert!(child_enc.password_prompt.is_none());
        assert_eq!(store.poll_open_ack(&tampered_ack), crate::OpenAckState::Failed);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn handoff_preserves_xfa_edits_disables_revert_persists_recovery_blocks_passwords_and_cleans_single_tab() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("pdfcraft-handoff-round1-{}-{nonce}", std::process::id()));
        let store = crate::RecoveryStore::new(&dir);
        let launched = std::sync::Arc::new(std::sync::Mutex::new(Vec::<crate::new_window::NewWindowRequest>::new()));
        let sink = std::sync::Arc::clone(&launched);
        let ctx = egui::Context::default();

        // 1. XFA form whose `initialize` script overwrites `note` on open: user edits must survive
        //    handoff with JavaScript enabled, and Revert stays disabled until the child saves.
        let xdp = r##"<?xml version="1.0" encoding="UTF-8"?>
<xdp:xdp xmlns:xdp="http://ns.adobe.com/xdp/">
<template xmlns="http://www.xfa.org/schema/xfa-template/3.3/">
<subform name="form" layout="tb">
 <pageSet><pageArea name="front"><contentArea x="0.5in" y="0.5in" w="7.5in" h="10in"/><medium short="8.5in" long="11in"/></pageArea></pageSet>
 <subform w="7in" h="9in">
  <field name="note" w="3in" h="0.4in"><ui><textEdit/></ui>
   <event activity="initialize"><script contentType="application/x-javascript">this.rawValue = "InitDefault";</script></event></field>
 </subform>
</subform>
</template>
</xdp:xdp>
"##;
        let xfa_pdf = pdfcraft_xfa::fixtures::shell(xdp);
        let mut parent = crate::PdfCraftApp::new();
        parent.enable_recovery(store.clone());
        parent.session.set_javascript(true);
        parent.new_window_launcher = Some(std::sync::Arc::new(move |req| {
            sink.lock().unwrap().push(req.clone());
            Ok(())
        }));
        let base_pdf = include_bytes!("../../tests/data/form.pdf");
        parent.open_bytes("keep.pdf", Some("/tmp/keep.pdf".into()), base_pdf.to_vec()).unwrap();
        parent.open_bytes("xfa.pdf", Some("/tmp/xfa.pdf".into()), xfa_pdf).unwrap();
        let xfa_id = parent.views[1].id;
        let field_name = parent.session.get(xfa_id).unwrap().form.iter().find(|f| f.name.ends_with("note")).unwrap().name.clone();
        assert_eq!(
            parent.session.get(xfa_id).unwrap().form.iter().find(|f| f.name == field_name).unwrap().value,
            vec!["InitDefault".to_string()],
            "initialize script ran when parent opened the XFA form"
        );
        parent
            .session
            .apply(
                xfa_id,
                pdfcraft_engine::Edit::SetFieldValue { name: field_name.clone(), value: pdfcraft_engine::FieldValue::Text("UserEdit".into()) },
            )
            .unwrap();
        parent.placed_signatures.insert(xfa_id);
        parent.redactions.insert(xfa_id, crate::Redactions { applied: 1, ..Default::default() });
        assert!(parent.open_tab_in_new_window(1, None));
        let req = launched.lock().unwrap().remove(0);
        let handoff = req.handoff.expect("XFA handoff staged");
        let ack = req.open_ack.expect("open_ack created");

        let mut child = crate::PdfCraftApp::new();
        child.enable_recovery(store.clone());
        child.session.set_javascript(true);
        child.set_open_ack(store.clone(), ack.clone());
        child.open_handoff_with_launch_options(&handoff, None, Vec::new()).unwrap();
        let child_id = child.views[0].id;
        let child_doc = child.session.get(child_id).unwrap();
        assert_eq!(
            child_doc.form.iter().find(|f| f.name == field_name).unwrap().value,
            vec!["UserEdit".to_string()],
            "user edit in XFA form survives handoff with JS enabled"
        );
        assert!(child.placed_signatures.contains(&child_id), "placed_signatures survives handoff");
        assert_eq!(child.redactions.get(&child_id).copied().unwrap_or_default().applied, 1, "redactions survive handoff");
        assert!(child.session.autosave_snapshots().is_empty(), "child persisted its own recovery snapshot before confirming");
        assert!(!store.has_handoff(&handoff), "handoff bundle removed after durable autosave");
        // Even after another edit in the child, File ▸ Revert stays disabled until saved.
        child.session.apply(child_id, pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 }).unwrap();
        let revert_spec = pdfcraft_engine::commands::command("file.revert").unwrap();
        assert!(!child.command_enabled(revert_spec), "File ▸ Revert disabled on handed-off dirty doc until saved");
        assert!(child.session.revert(child_id).is_err(), "Session::revert refuses handed-off dirty doc");
        let saved_bytes = child.session.save_bytes(child_id).unwrap();
        child.session.mark_saved(child_id, saved_bytes, Some("/tmp/xfa-saved.pdf".into())).unwrap();
        child.session.apply(child_id, pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 }).unwrap();
        assert!(child.command_enabled(revert_spec), "File ▸ Revert re-enabled once saved");

        // Parent closes its XFA tab once child confirmed the exact post-open bytes.
        parent.poll_pending_window_moves(&ctx);
        assert_eq!(parent.views.len(), 1, "parent closed XFA source tab after child confirmed");

        // 2. If the child cannot persist a recovery snapshot for a dirty handoff (no recovery store
        //    enabled), open_handoff fails and fails open_ack so the parent keeps its tab open.
        parent.open_bytes("dirty.pdf", Some("/tmp/dirty.pdf".into()), base_pdf.to_vec()).unwrap();
        let dirty_id = parent.views[1].id;
        parent.session.apply(dirty_id, pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 }).unwrap();
        assert!(parent.open_tab_in_new_window(1, None));
        let req2 = launched.lock().unwrap().remove(0);
        let handoff2 = req2.handoff.unwrap();
        let ack2 = req2.open_ack.unwrap();
        let mut child_no_rec = crate::PdfCraftApp::new();
        child_no_rec.restart_store = Some(store.clone());
        child_no_rec.set_open_ack(store.clone(), ack2);
        assert!(child_no_rec.open_handoff_with_launch_options(&handoff2, None, Vec::new()).is_err());
        assert!(child_no_rec.views.is_empty());
        parent.poll_pending_window_moves(&ctx);
        assert_eq!(parent.views.len(), 2, "parent keeps source tab when child cannot persist recovery snapshot");
        assert!(!store.has_handoff(&handoff2), "failed handoff bundle removed");

        // 3. In-memory password form field values block handoff so save_bytes cannot silently drop them.
        parent
            .session
            .apply(
                dirty_id,
                pdfcraft_engine::Edit::AddField {
                    page: 0,
                    rect: [72.0, 700.0, 220.0, 724.0],
                    kind: pdfcraft_engine::NewField::Text { multiline: false },
                    name: Some("secret_pin".into()),
                },
            )
            .unwrap();
        parent
            .session
            .apply(
                dirty_id,
                pdfcraft_engine::Edit::SetFieldProps {
                    name: "secret_pin".into(),
                    props: Box::new(pdfcraft_engine::FieldProps {
                        flags: vec![(pdfcraft_engine::field_flags::PASSWORD, true)],
                        ..Default::default()
                    }),
                },
            )
            .unwrap();
        parent
            .session
            .apply(
                dirty_id,
                pdfcraft_engine::Edit::SetFieldValue {
                    name: "secret_pin".into(),
                    value: pdfcraft_engine::FieldValue::Secret(pdfcraft_engine::Secret::new("1234")),
                },
            )
            .unwrap();
        assert_eq!(parent.tab_detach_block_reason(1), Some("Clear password fields or save the document first to open it in a new window."));
        assert!(!parent.open_tab_in_new_window(1, None));
        assert!(launched.lock().unwrap().is_empty(), "password-filled form does not stage handoff");

        // 4. Launched, unconfirmed single-tab handoff is preserved on parent exit so the spawned
        //    child window can still open it (or Recovery can offer it if the child failed).
        let mut solo = crate::PdfCraftApp::new();
        solo.enable_recovery(store.clone());
        let solo_launched = std::sync::Arc::new(std::sync::Mutex::new(Vec::<crate::new_window::NewWindowRequest>::new()));
        let solo_sink = std::sync::Arc::clone(&solo_launched);
        solo.new_window_launcher = Some(std::sync::Arc::new(move |req| {
            solo_sink.lock().unwrap().push(req.clone());
            Ok(())
        }));
        solo.open_bytes("solo.pdf", None, base_pdf.to_vec()).unwrap();
        assert!(solo.open_tab_in_new_window(0, None));
        let solo_req = solo_launched.lock().unwrap().remove(0);
        let solo_handoff = solo_req.handoff.unwrap();
        assert!(store.has_handoff(&solo_handoff));
        solo.cleanup_pending_window_moves();
        assert!(store.has_handoff(&solo_handoff), "launched unconfirmed handoff stays available for child/recovery on parent exit");
        assert_eq!(solo.views.len(), 1, "single tab stays open");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn undoing_back_to_clean_cancels_pending_handoff_so_exit_does_not_preserve_undone_edits() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("pdfcraft-undo-clean-handoff-{}-{nonce}", std::process::id()));
        let base_pdf = include_bytes!("../../tests/data/form.pdf");
        let clean_store = crate::RecoveryStore::new(&dir);
        let mut undo_app = crate::PdfCraftApp::new();
        undo_app.enable_recovery(clean_store.clone());
        let undo_launched = std::sync::Arc::new(std::sync::Mutex::new(Vec::<crate::new_window::NewWindowRequest>::new()));
        let undo_sink = std::sync::Arc::clone(&undo_launched);
        undo_app.new_window_launcher = Some(std::sync::Arc::new(move |req| {
            undo_sink.lock().unwrap().push(req.clone());
            Ok(())
        }));
        undo_app.open_bytes("undo.pdf", Some("/tmp/undo.pdf".into()), base_pdf.to_vec()).unwrap();
        let undo_id = undo_app.views[0].id;
        undo_app.session.apply(undo_id, pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 }).unwrap();
        assert!(undo_app.open_tab_in_new_window(0, None));
        let undo_req = undo_launched.lock().unwrap().remove(0);
        let undo_handoff = undo_req.handoff.unwrap();
        let undo_ack = undo_req.open_ack.unwrap();
        assert!(clean_store.has_handoff(&undo_handoff));
        undo_app.undo();
        assert!(!undo_app.session.get(undo_id).unwrap().dirty);
        assert!(undo_app.pending_window_moves.is_empty(), "pending handoff cancelled on undo to clean");
        assert!(!clean_store.has_handoff(&undo_handoff), "staged handoff bundle removed on undo to clean");
        assert_eq!(clean_store.poll_open_ack(&undo_ack), crate::persist::recovery::OpenAckState::Failed);
        undo_app.cleanup_pending_window_moves();
        clean_store.release();
        drop(undo_app);
        let next = crate::RecoveryStore::new(&dir);
        next.claim();
        assert!(next.list().is_empty(), "undone handoff bundle must not be offered for recovery");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn handoff_crash_recovery_preserves_xfa_edits_protects_pathless_and_blocks_rename() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("pdfcraft-handoff-round2-{}-{nonce}", std::process::id()));
        let base_pdf = include_bytes!("../../tests/data/form.pdf");
        let xdp = r##"<?xml version="1.0" encoding="UTF-8"?>
<xdp:xdp xmlns:xdp="http://ns.adobe.com/xdp/">
<template xmlns="http://www.xfa.org/schema/xfa-template/3.3/">
<subform name="form" layout="tb">
 <pageSet><pageArea name="front"><contentArea x="0.5in" y="0.5in" w="7.5in" h="10in"/><medium short="8.5in" long="11in"/></pageArea></pageSet>
 <subform w="7in" h="9in">
  <field name="note" w="3in" h="0.4in"><ui><textEdit/></ui>
   <event activity="initialize"><script contentType="application/x-javascript">this.rawValue = "InitDefault";</script></event></field>
 </subform>
</subform>
</template>
</xdp:xdp>
"##;

        // 1. Crash recovery of a handed-off XFA form preserves user edits (does not re-run XFA
        //    initialize scripts).
        let crash_dir = dir.join("xfa-crash");
        let crash_store = crate::RecoveryStore::new(&crash_dir);
        let mut xfa_child = crate::PdfCraftApp::new();
        xfa_child.enable_recovery(crash_store.clone());
        xfa_child.session.set_javascript(true);
        let xfa_pdf2 = pdfcraft_xfa::fixtures::shell(xdp);
        let mut xfa_parent = crate::PdfCraftApp::new();
        xfa_parent.enable_recovery(crash_store.clone());
        xfa_parent.session.set_javascript(true);
        xfa_parent.open_bytes("xfa2.pdf", Some("/tmp/xfa2.pdf".into()), xfa_pdf2).unwrap();
        let xfa_parent_id = xfa_parent.views[0].id;
        let field_name = xfa_parent.session.get(xfa_parent_id).unwrap().form.iter().find(|f| f.name.ends_with("note")).unwrap().name.clone();
        xfa_parent
            .session
            .apply(
                xfa_parent_id,
                pdfcraft_engine::Edit::SetFieldValue { name: field_name.clone(), value: pdfcraft_engine::FieldValue::Text("AfterCrash".into()) },
            )
            .unwrap();
        let xfa_bytes = xfa_parent.session.save_bytes(xfa_parent_id).unwrap();
        let xfa_handoff = crash_store
            .write_handoff(
                &crate::HandoffMeta {
                    name: "xfa2.pdf".into(),
                    path: Some("/tmp/xfa2.pdf".into()),
                    dirty: true,
                    placed_signature: false,
                    redactions: crate::Redactions::default(),
                    instance: crash_store.instance(),
                    xfa_scripts_off: false,
                },
                &xfa_bytes,
            )
            .unwrap();
        xfa_child.open_handoff_with_launch_options(&xfa_handoff, None, Vec::new()).unwrap();
        // Simulate abrupt child crash (release lock without shutdown_recovery).
        crash_store.release();
        let mut recovered_app = crate::PdfCraftApp::new();
        recovered_app.session.set_javascript(true);
        recovered_app.enable_recovery(crate::RecoveryStore::new(&crash_dir));
        let keys: Vec<String> = recovered_app.recoverable.iter().map(|m| m.key.clone()).collect();
        assert_eq!(keys.len(), 1, "child crash left one recoverable XFA snapshot");
        assert!(recovered_app.recoverable[0].xfa_initialized, "recovery metadata records xfa_initialized");
        recovered_app.recover(&keys);
        let rec_id = recovered_app.views[0].id;
        assert_eq!(
            recovered_app.session.get(rec_id).unwrap().form.iter().find(|f| f.name == field_name).unwrap().value,
            vec!["AfterCrash".to_string()],
            "XFA user edits survive crash recovery with JS enabled"
        );

        // 2. Pathless clean PDF (dirty == false, path == None) still persists a recovery snapshot
        //    before confirming handoff, and a crafted `dirty: false` sidecar pointing at a real
        //    file on disk cannot be renamed through Rename until saved by the user.
        let disk_file = dir.join("real-on-disk.pdf");
        std::fs::write(&disk_file, base_pdf).unwrap();
        let pathless_store = crate::RecoveryStore::new(dir.join("pathless-rec"));
        let crafted = pathless_store
            .write_handoff(
                &crate::HandoffMeta {
                    name: "real-on-disk.pdf".into(),
                    path: Some(disk_file.to_string_lossy().into_owned()),
                    dirty: false,
                    placed_signature: false,
                    redactions: crate::Redactions::default(),
                    instance: None,
                    xfa_scripts_off: false,
                },
                base_pdf,
            )
            .unwrap();
        let mut child_crafted = crate::PdfCraftApp::new();
        child_crafted.enable_recovery(pathless_store.clone());
        child_crafted.open_handoff_with_launch_options(&crafted, None, Vec::new()).unwrap();
        let crafted_id = child_crafted.views[0].id;
        assert!(child_crafted.session.get(crafted_id).unwrap().dirty, "handed-off document is always marked unsaved");
        assert!(child_crafted.recovered_paths.contains(&crafted_id));
        child_crafted.start_rename(crafted_id);
        assert!(child_crafted.rename_draft.is_none(), "Rename refuses unverified sidecar path until saved");
        assert!(disk_file.exists(), "real file on disk untouched");

        // Pathless clean handoff without recovery store fails rather than dropping crash protection.
        let pathless_handoff = pathless_store
            .write_handoff(
                &crate::HandoffMeta {
                    name: "att.pdf".into(),
                    path: None,
                    dirty: false,
                    placed_signature: false,
                    redactions: crate::Redactions::default(),
                    instance: None,
                    xfa_scripts_off: false,
                },
                base_pdf,
            )
            .unwrap();
        let mut child_no_rec_clean = crate::PdfCraftApp::new();
        child_no_rec_clean.restart_store = Some(pathless_store.clone());
        assert!(child_no_rec_clean.open_handoff_with_launch_options(&pathless_handoff, None, Vec::new()).is_err());
        // Failed autosave leaves the handoff bundle intact on disk so a dead parent's work is not lost.
        assert!(pathless_store.has_handoff(&pathless_handoff), "failed child autosave leaves handoff bundle recoverable");

        // 3. `renew_recovery` (e.g. Sanitize / Apply Redactions) preserves `recovered_paths`, so a
        //    subsequent Save still requires Save As instead of overwriting the sidecar path.
        child_crafted.renew_recovery(crafted_id);
        assert!(child_crafted.recovered_paths.contains(&crafted_id), "renew_recovery keeps recovered_paths intact (#3923)");

        // 4. Orphaned handoff recovery preserves placed_signature and redactions across a crash
        //    and promotes the bundle into a normal recovery key (never storing `handoff-*` in
        //    `recovery_keys`).
        let orphan_dir = dir.join("orphan-meta");
        let orphan_store = crate::RecoveryStore::new(&orphan_dir);
        let orphan_name = orphan_store
            .write_handoff(
                &crate::HandoffMeta {
                    name: "signed-redacted.pdf".into(),
                    path: Some("/tmp/signed-redacted.pdf".into()),
                    dirty: true,
                    placed_signature: true,
                    redactions: crate::Redactions { applied: 2, ..Default::default() },
                    instance: None,
                    xfa_scripts_off: false,
                },
                base_pdf,
            )
            .unwrap();
        let mut recover_app = crate::PdfCraftApp::new();
        recover_app.enable_recovery(crate::RecoveryStore::new(&orphan_dir));
        assert_eq!(recover_app.recoverable.len(), 1);
        assert!(recover_app.recoverable[0].placed_signature);
        assert_eq!(recover_app.recoverable[0].redactions.applied, 2);
        recover_app.recover(std::slice::from_ref(&orphan_name));
        let rec_id = recover_app.views[0].id;
        assert!(recover_app.placed_signatures.contains(&rec_id), "placed_signature restored from orphaned handoff");
        assert_eq!(recover_app.redactions.get(&rec_id).copied().unwrap_or_default().applied, 2, "redactions restored from orphaned handoff");
        assert!(!orphan_store.has_handoff(&orphan_name), "promoted orphaned handoff removed once normal snapshot persisted");
        // Missing Revert baseline survives crash recovery from an orphaned handoff bundle too.
        recover_app.session.apply(rec_id, pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 }).unwrap();
        let revert_spec = pdfcraft_engine::commands::command("file.revert").unwrap();
        assert!(!recover_app.command_enabled(revert_spec), "Revert stays disabled after recovering orphaned handoff");
        assert!(recover_app.session.revert(rec_id).is_err());
        assert_eq!(child_crafted.tab_showing(&disk_file.to_string_lossy()), None, "handed-off draft does not shadow the saved original");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn handoff_cancellation_on_close_and_sync_rpc_launch_errors() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("pdfcraft-handoff-round4-{}-{nonce}", std::process::id()));
        let base_pdf = include_bytes!("../../tests/data/form.pdf");

        // 1. Closing the source tab cancels a pending background handoff stage and cleans up its
        //    bundle so a discarded draft never opens in a new window.
        let cancel_store = crate::RecoveryStore::new(dir.join("cancel-stage"));
        cancel_store.claim();
        let mut cancel_app = crate::PdfCraftApp::new();
        cancel_app.enable_recovery(cancel_store.clone());
        let cancel_launched = std::sync::Arc::new(std::sync::Mutex::new(Vec::<crate::new_window::NewWindowRequest>::new()));
        let cancel_sink = std::sync::Arc::clone(&cancel_launched);
        cancel_app.new_window_launcher = Some(std::sync::Arc::new(move |req| {
            cancel_sink.lock().unwrap().push(req.clone());
            Ok(())
        }));
        cancel_app.open_bytes("discarded.pdf", None, base_pdf.to_vec()).unwrap();
        let tab_key = cancel_app.views[0].view_key();
        let doc_id = cancel_app.views[0].id;
        let staged_handoff = cancel_store
            .write_handoff(
                &crate::HandoffMeta {
                    name: "discarded.pdf".into(),
                    path: None,
                    dirty: true,
                    placed_signature: false,
                    redactions: crate::Redactions::default(),
                    instance: cancel_store.instance(),
                    xfa_scripts_off: false,
                },
                base_pdf,
            )
            .unwrap();
        let staged_ack = cancel_store.create_open_ack().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok(StagedHandoff {
            tab_key,
            doc_id,
            expected_path: None,
            expected_generation: 0,
            expected_fingerprint: crate::RecoveryStore::content_fingerprint(base_pdf),
            payload_bytes: base_pdf.len(),
            close_source_tab: false,
            handoff_name: staged_handoff.clone(),
            ack_name: Some(staged_ack.clone()),
            store: cancel_store.clone(),
            request: crate::new_window::NewWindowRequest { handoff: Some(staged_handoff.clone()), ..Default::default() },
            armed: true,
        }))
        .unwrap();
        cancel_app.pending_handoff_stages.push(PendingHandoffStage {
            tab_key,
            doc_id,
            cancelled: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            receiver: rx,
        });
        cancel_app.close_tab(0);
        cancel_app.poll_pending_window_moves(&egui::Context::default());
        assert!(cancel_launched.lock().unwrap().is_empty(), "closed tab's pending handoff does not launch");
        assert!(!cancel_store.has_handoff(&staged_handoff), "cancelled handoff bundle cleaned up via Drop");

        // 1b. Editing the document (e.g. Apply Redactions / Sanitize) while staging is in flight
        //     aborts launching the stale pre-edit copy and removes its bundle.
        cancel_app.open_bytes("redacted.pdf", None, base_pdf.to_vec()).unwrap();
        let tab_key2 = cancel_app.views[0].view_key();
        let doc_id2 = cancel_app.views[0].id;
        let gen_before = cancel_app.session.get(doc_id2).unwrap().edit_generation();
        let stale_handoff = cancel_store
            .write_handoff(
                &crate::HandoffMeta {
                    name: "redacted.pdf".into(),
                    path: None,
                    dirty: true,
                    placed_signature: false,
                    redactions: crate::Redactions::default(),
                    instance: cancel_store.instance(),
                    xfa_scripts_off: false,
                },
                base_pdf,
            )
            .unwrap();
        let stale_ack = cancel_store.create_open_ack().unwrap();
        cancel_app.session.apply(doc_id2, pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 }).unwrap();
        let (tx2, rx2) = std::sync::mpsc::channel();
        tx2.send(Ok(StagedHandoff {
            tab_key: tab_key2,
            doc_id: doc_id2,
            expected_path: None,
            expected_generation: gen_before,
            expected_fingerprint: crate::RecoveryStore::content_fingerprint(base_pdf),
            payload_bytes: base_pdf.len(),
            close_source_tab: false,
            handoff_name: stale_handoff.clone(),
            ack_name: Some(stale_ack),
            store: cancel_store.clone(),
            request: crate::new_window::NewWindowRequest { handoff: Some(stale_handoff.clone()), ..Default::default() },
            armed: true,
        }))
        .unwrap();
        cancel_app.pending_handoff_stages.push(PendingHandoffStage {
            tab_key: tab_key2,
            doc_id: doc_id2,
            cancelled: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            receiver: rx2,
        });
        cancel_app.poll_pending_window_moves(&egui::Context::default());
        assert!(cancel_launched.lock().unwrap().is_empty(), "stale pre-edit handoff is never launched");
        assert!(!cancel_store.has_handoff(&stale_handoff), "stale handoff bundle cleaned up");

        // 1c. A ready staged handoff waits while a Save Changes prompt (`close_request`) is open
        //     and is discarded without launching if the user chooses "Don't save" (`close_tab`).
        let gen_now = cancel_app.session.get(doc_id2).unwrap().edit_generation();
        let held_handoff = cancel_store
            .write_handoff(
                &crate::HandoffMeta {
                    name: "redacted.pdf".into(),
                    path: None,
                    dirty: true,
                    placed_signature: false,
                    redactions: crate::Redactions::default(),
                    instance: cancel_store.instance(),
                    xfa_scripts_off: false,
                },
                base_pdf,
            )
            .unwrap();
        let held_ack = cancel_store.create_open_ack().unwrap();
        let (tx3, rx3) = std::sync::mpsc::channel();
        tx3.send(Ok(StagedHandoff {
            tab_key: tab_key2,
            doc_id: doc_id2,
            expected_path: None,
            expected_generation: gen_now,
            expected_fingerprint: crate::RecoveryStore::content_fingerprint(base_pdf),
            payload_bytes: base_pdf.len(),
            close_source_tab: false,
            handoff_name: held_handoff.clone(),
            ack_name: Some(held_ack),
            store: cancel_store.clone(),
            request: crate::new_window::NewWindowRequest { handoff: Some(held_handoff.clone()), ..Default::default() },
            armed: true,
        }))
        .unwrap();
        cancel_app.pending_handoff_stages.push(PendingHandoffStage {
            tab_key: tab_key2,
            doc_id: doc_id2,
            cancelled: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            receiver: rx3,
        });
        cancel_app.close_request = Some(crate::CloseRequest::Tab(doc_id2));
        cancel_app.poll_pending_window_moves(&egui::Context::default());
        assert!(cancel_launched.lock().unwrap().is_empty(), "staged handoff pauses while Save Changes prompt is open");
        assert!(cancel_store.has_handoff(&held_handoff));
        cancel_app.close_request = None;
        cancel_app.close_tab(0);
        cancel_app.poll_pending_window_moves(&egui::Context::default());
        assert!(cancel_launched.lock().unwrap().is_empty(), "discarding via Don't save prevents launch");
        assert!(!cancel_store.has_handoff(&held_handoff), "discarded handoff bundle cleaned up");

        // 2. Saving a handed-off draft to its suggested path refuses when the saved original is
        //    also open in another tab (sidecar path is not treated as `own`).
        let orig_path = dir.join("shared-orig.pdf");
        std::fs::write(&orig_path, base_pdf).unwrap();
        let mut two_tab = crate::PdfCraftApp::new();
        two_tab.enable_recovery(cancel_store.clone());
        let draft_handoff = cancel_store
            .write_handoff(
                &crate::HandoffMeta {
                    name: "shared-orig.pdf".into(),
                    path: Some(orig_path.to_string_lossy().into_owned()),
                    dirty: true,
                    placed_signature: false,
                    redactions: crate::Redactions::default(),
                    instance: cancel_store.instance(),
                    xfa_scripts_off: false,
                },
                base_pdf,
            )
            .unwrap();
        two_tab.open_handoff_with_launch_options(&draft_handoff, None, Vec::new()).unwrap();
        two_tab.open_bytes("shared-orig.pdf", Some(orig_path.to_string_lossy().into_owned()), base_pdf.to_vec()).unwrap();
        assert_eq!(two_tab.views.len(), 2, "original file opens beside handed-off draft");
        two_tab.active = Some(0);
        two_tab.save_override = Some(orig_path.to_string_lossy().into_owned());
        assert!(!two_tab.save_active(crate::SaveTarget::As), "saving handed-off draft refuses to overwrite path owned by another open tab");
        // Conversely, the handed-off draft's sidecar path suggestion must NOT block renaming the
        // saved original open beside it.
        let orig_id = two_tab.views[1].id;
        assert!(two_tab.session.rename_check(orig_id, "renamed-orig.pdf").is_ok(), "handed-off draft does not block renaming the saved original");

        // 2b. Closing a tab after a handoff window was already launched (but before the child read
        //     the bundle) cancels the unconfirmed PendingWindowMove and removes its bundle.
        let mut abort_app = crate::PdfCraftApp::new();
        abort_app.enable_recovery(cancel_store.clone());
        abort_app.new_window_launcher = Some(std::sync::Arc::new(|_| Ok(())));
        abort_app.open_bytes("abort-move.pdf", None, base_pdf.to_vec()).unwrap();
        assert!(abort_app.open_tab_in_new_window(0, None));
        assert_eq!(abort_app.pending_window_moves.len(), 1);
        let abort_handoff = abort_app.pending_window_moves[0].handoff_name.clone().unwrap();
        assert!(cancel_store.has_handoff(&abort_handoff));
        abort_app.close_tab(0);
        assert!(abort_app.pending_window_moves.is_empty(), "closing tab drops unconfirmed handoff move");
        assert!(!cancel_store.has_handoff(&abort_handoff), "closing tab removes unconsumed handoff bundle");

        // 2c. `xfa_scripts_off` lockout is preserved across handoff and crash recovery.
        let xfa_off_store = crate::RecoveryStore::new(dir.join("xfa-off"));
        let xfa_off_handoff = xfa_off_store
            .write_handoff(
                &crate::HandoffMeta {
                    name: "locked-xfa.pdf".into(),
                    path: None,
                    dirty: true,
                    placed_signature: false,
                    redactions: crate::Redactions::default(),
                    instance: None,
                    xfa_scripts_off: true,
                },
                base_pdf,
            )
            .unwrap();
        let mut xfa_off_child = crate::PdfCraftApp::new();
        xfa_off_child.enable_recovery(xfa_off_store.clone());
        xfa_off_child.open_handoff_with_launch_options(&xfa_off_handoff, None, Vec::new()).unwrap();
        assert!(xfa_off_child.session.get(xfa_off_child.views[0].id).unwrap().xfa_scripts_off(), "xfa_scripts_off preserved across handoff");
        xfa_off_store.release();
        let mut xfa_off_rec = crate::PdfCraftApp::new();
        xfa_off_rec.enable_recovery(crate::RecoveryStore::new(dir.join("xfa-off")));
        let rec_keys: Vec<String> = xfa_off_rec.recoverable.iter().map(|m| m.key.clone()).collect();
        assert_eq!(rec_keys.len(), 1);
        assert!(xfa_off_rec.recoverable[0].xfa_scripts_off, "xfa_scripts_off persisted in recovery metadata");
        xfa_off_rec.recover(&rec_keys);
        assert!(xfa_off_rec.session.get(xfa_off_rec.views[0].id).unwrap().xfa_scripts_off(), "xfa_scripts_off restored after crash recovery");

        // 3. `ui.command("file.open_in_new_window")` (`open_tab_in_new_window_sync`) returns real
        //    launch errors synchronously even when `ctx` is live and `!run_inline`.
        let mut live_app = crate::PdfCraftApp::new();
        live_app.enable_recovery(cancel_store.clone());
        live_app.ctx = Some(egui::Context::default());
        live_app.run_inline = false;
        live_app.new_window_launcher = Some(std::sync::Arc::new(|_| Err("spawn boom".into())));
        live_app.open_bytes("rpc.pdf", None, base_pdf.to_vec()).unwrap();
        let err = live_app.open_tab_in_new_window_sync(0, None).expect_err("sync RPC reports launch failure");
        assert!(err.contains("spawn boom"), "{err}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn handoff_filters_unlinked_objects_honors_cancel_and_skips_file_watch() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("pdfcraft-handoff-round8-{}-{nonce}", std::process::id()));
        let base_pdf = include_bytes!("../../tests/data/form.pdf");
        let store = crate::RecoveryStore::new(dir.join("rec"));
        store.claim();

        // 1. Deleted unsaved comments are filtered out via `drop_unlinked` before handoff so they
        //    never leak into the handed-off baseline.
        let mut filter_app = crate::PdfCraftApp::new();
        filter_app.enable_recovery(store.clone());
        let filter_launched = std::sync::Arc::new(std::sync::Mutex::new(Vec::<crate::new_window::NewWindowRequest>::new()));
        let filter_sink = std::sync::Arc::clone(&filter_launched);
        filter_app.new_window_launcher = Some(std::sync::Arc::new(move |req| {
            filter_sink.lock().unwrap().push(req.clone());
            Ok(())
        }));
        filter_app.open_bytes("notes.pdf", None, base_pdf.to_vec()).unwrap();
        let note_id = filter_app.views[0].id;
        filter_app
            .session
            .apply(
                note_id,
                pdfcraft_engine::Edit::AddAnnotation(pdfcraft_engine::NewAnnotation {
                    page: 0,
                    shape: pdfcraft_engine::Shape::Note { at: [100.0, 700.0], icon: pdfcraft_engine::NoteIcon::Comment },
                    style: pdfcraft_engine::Style::default(),
                    contents: "TOP_SECRET_DELETED_NOTE".into(),
                    author: String::new(),
                }),
            )
            .unwrap();
        let last_annot = filter_app.session.get(note_id).unwrap().info.annotations.last().unwrap().index;
        filter_app.session.apply(note_id, pdfcraft_engine::Edit::DeleteAnnotation { page: 0, index: last_annot }).unwrap();
        assert!(filter_app.open_tab_in_new_window(0, None));
        let filter_req = filter_launched.lock().unwrap().remove(0);
        let (_, handoff_bytes) = store.take_handoff(&filter_req.handoff.unwrap()).unwrap();
        assert!(
            !handoff_bytes.windows(b"TOP_SECRET_DELETED_NOTE".len()).any(|w| w == b"TOP_SECRET_DELETED_NOTE"),
            "deleted unsaved comment must be stripped before handoff"
        );

        // 2. Parent cancellation via `cancel_open_ack` aborts a child that opens the bundle
        //    before it persists any recovery snapshot or keeps the discarded draft open.
        let cancel_proto_store = crate::RecoveryStore::new(dir.join("cancel-proto"));
        cancel_proto_store.claim();
        let proto_handoff = cancel_proto_store
            .write_handoff(
                &crate::HandoffMeta {
                    name: "cancelled.pdf".into(),
                    path: None,
                    dirty: true,
                    placed_signature: false,
                    redactions: crate::Redactions::default(),
                    instance: cancel_proto_store.instance(),
                    xfa_scripts_off: false,
                },
                base_pdf,
            )
            .unwrap();
        let proto_ack = cancel_proto_store.create_open_ack().unwrap();
        cancel_proto_store.cancel_open_ack(&proto_ack);
        let mut cancelled_child = crate::PdfCraftApp::new();
        cancelled_child.enable_recovery(cancel_proto_store.clone());
        cancelled_child.set_open_ack(cancel_proto_store.clone(), proto_ack);
        assert!(cancelled_child.open_handoff_with_launch_options(&proto_handoff, None, Vec::new()).is_err());
        assert!(cancelled_child.views.is_empty(), "cancelled child opens no tab");
        assert!(!cancel_proto_store.has_handoff(&proto_handoff), "cancelled child removes handoff bundle");
        // Locked commit vs cancel: commit_open_ack_if_pending returns false after cancel_open_ack,
        // and cancel_open_ack cannot overwrite an already-committed ack.
        let lock_ack = cancel_proto_store.create_open_ack().unwrap();
        cancel_proto_store.cancel_open_ack(&lock_ack);
        assert_eq!(cancel_proto_store.commit_open_ack_if_pending(&lock_ack, Some("abc")), crate::persist::recovery::OpenAckCommit::Cancelled);
        let lock_ack2 = cancel_proto_store.create_open_ack().unwrap();
        assert_eq!(cancel_proto_store.commit_open_ack_if_pending(&lock_ack2, Some("def")), crate::persist::recovery::OpenAckCommit::Committed);
        cancel_proto_store.cancel_open_ack(&lock_ack2);
        assert_eq!(cancel_proto_store.poll_open_ack(&lock_ack2), crate::OpenAckState::Opened(Some("def".into())));

        // 3. `watch_files` ignores documents in `recovered_paths` so disk edits to the original
        //    file never trigger a reload prompt or overwrite a handed-off draft.
        let orig_path = dir.join("watched-orig.pdf");
        std::fs::write(&orig_path, base_pdf).unwrap();
        let draft_handoff = store
            .write_handoff(
                &crate::HandoffMeta {
                    name: "watched-orig.pdf".into(),
                    path: Some(orig_path.to_string_lossy().into_owned()),
                    dirty: true,
                    placed_signature: false,
                    redactions: crate::Redactions::default(),
                    instance: store.instance(),
                    xfa_scripts_off: false,
                },
                base_pdf,
            )
            .unwrap();
        let mut watch_app = crate::PdfCraftApp::new();
        watch_app.enable_recovery(store.clone());
        watch_app.open_handoff_with_launch_options(&draft_handoff, None, Vec::new()).unwrap();
        let watch_ctx = egui::Context::default();
        watch_app.reload_changed_files = true;
        watch_app.run_inline = true;
        watch_app.watch_files(&watch_ctx);
        let mut modified = base_pdf.to_vec();
        modified.extend_from_slice(b"\n%disk-edit\n");
        std::fs::write(&orig_path, &modified).unwrap();
        watch_app.watch_files(&watch_ctx);
        assert!(!watch_app.views[0].disk_changed, "handed-off draft is not watched for disk reloads");

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod ui_tests {
    use crate::PdfCraftApp;
    use egui_kittest::{
        Harness,
        kittest::{NodeT, Queryable},
    };

    #[test]
    fn inactive_tab_menu_closes_target_and_disables_unavailable_actions() {
        let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(|_| {
            let mut app = PdfCraftApp::new();
            app.set_option("language", "en").unwrap();
            for name in ["first.pdf", "second.pdf"] {
                app.open_bytes(name, None, include_bytes!("../../tests/data/form.pdf").to_vec()).unwrap();
            }
            app
        });
        h.run_steps(8);
        h.get_by_role_and_label(egui::accesskit::Role::Tab, "first.pdf").click_secondary();
        h.run_steps(2);
        assert!(h.get_by_label("Reopen Closed Tab").accesskit_node().is_disabled());
        let reveal_label = if cfg!(target_os = "macos") { "Reveal in Finder" } else { "Reveal in File Explorer" };
        assert!(h.get_by_label(reveal_label).accesskit_node().is_disabled());
        assert_eq!(h.state().active, Some(1));
        h.get_by_label("Close Tab").click();
        h.run_steps(3);
        assert_eq!(h.state().views.len(), 1);
        assert_eq!(h.state().session.get(h.state().views[0].id).unwrap().name, "second.pdf");
    }

    #[test]
    fn tab_context_menu_opens_tab_in_new_window() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("pdfcraft-tab-ui-ack-{}-{nonce}", std::process::id()));
        let store = crate::RecoveryStore::new(&dir);
        let ack_store = store.clone();
        let launched = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = std::sync::Arc::clone(&launched);
        let form_fp = crate::RecoveryStore::content_fingerprint(include_bytes!("../../tests/data/form.pdf"));
        let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_| {
            let mut app = PdfCraftApp::new();
            app.set_option("language", "en").unwrap();
            app.enable_recovery(store.clone());
            app.new_window_launcher = Some(std::sync::Arc::new(move |req| {
                sink.lock().unwrap().push(req.clone());
                let fp = if let Some(handoff) = &req.handoff {
                    let (_, bytes) = ack_store.take_handoff(handoff).unwrap();
                    crate::RecoveryStore::content_fingerprint(&bytes)
                } else {
                    form_fp.clone()
                };
                if let Some(ack) = &req.open_ack {
                    ack_store.write_open_ack_with_fingerprint(ack, true, Some(&fp));
                }
                Ok(())
            }));
            app.open_bytes("first.pdf", Some("/tmp/first.pdf".into()), include_bytes!("../../tests/data/form.pdf").to_vec()).unwrap();
            app.open_bytes("second.pdf", Some("/tmp/second.pdf".into()), include_bytes!("../../tests/data/form.pdf").to_vec()).unwrap();
            app
        });
        h.run_steps(8);
        h.get_by_role_and_label(egui::accesskit::Role::Tab, "first.pdf").click_secondary();
        h.run_steps(2);
        h.get_by_label("Open in new window").click();
        h.run_steps(3);
        assert_eq!(h.state().views.len(), 1);
        assert_eq!(h.state().session.get(h.state().views[0].id).unwrap().name, "second.pdf");
        let calls = launched.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].path.as_deref(), Some("/tmp/first.pdf"));
        assert_eq!(calls[0].page, Some(1));
        assert!(calls[0].open_ack.is_some());
        drop(calls);
        drop(h);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn secondary_window_blocks_clear_recent_until_promoted_to_settings_owner() {
        let mut app = crate::PdfCraftApp::new();
        app.recent.push(crate::RecentFile { name: "a.pdf".into(), path: "/tmp/a.pdf".into(), pages: 1, size: 1024 });
        app.read_only_settings = true;
        app.javascript_override = Some(false);
        app.session.set_javascript(false);
        let pdf = pdfcraft_engine::Session::new().create_blank(595.0, 842.0, 1).unwrap();
        app.open_bytes("local.pdf", Some("/tmp/local.pdf".into()), pdf.to_vec()).unwrap();

        // While read-only, clearing recent files is blocked with a clear notice.
        app.execute("file.clear_recent");
        assert_eq!(app.recent.len(), 2);
        assert!(app.toast.is_some());

        // Once the primary window closes and the promoter grants ownership, latest settings are
        // reloaded while preserving the explicit `--javascript=off` override and locally opened
        // recent files.
        let lock_free = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&lock_free);
        let saved = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let saved_sink = std::sync::Arc::clone(&saved);
        app.settings_promoter = Some(std::sync::Arc::new(move || {
            if !flag.load(std::sync::atomic::Ordering::Acquire) {
                return None;
            }
            let sink = std::sync::Arc::clone(&saved_sink);
            Some(crate::PromotedSettings {
                saved_json: Some(
                    serde_json::json!({
                        "javascript": true,
                        "recent": [{"name": "primary.pdf", "path": "/tmp/primary.pdf", "pages": 2, "size": 512}]
                    })
                    .to_string(),
                ),
                writer: std::sync::Arc::new(move |json| {
                    sink.lock().unwrap().push(json.to_owned());
                    Ok(())
                }),
            })
        }));

        assert!(!app.try_promote_settings());
        assert!(app.read_only_settings);

        lock_free.store(true, std::sync::atomic::Ordering::Release);
        assert!(app.try_promote_settings());
        assert!(!app.read_only_settings);
        assert!(!app.session.javascript(), "explicit --javascript=off override survives promotion");
        assert_eq!(
            app.recent.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
            ["/tmp/local.pdf", "/tmp/primary.pdf"],
            "locally opened recent files are merged ahead of primary app.ron entries"
        );
        assert!(app.settings_writer.is_some());

        app.execute("file.clear_recent");
        assert!(app.recent.is_empty());

        // Conversely, an inherited `--javascript=on` must never re-enable JavaScript when the
        // closing primary window saved `false`, and deleted signature/initials (`null`) are cleared.
        let mut child = crate::PdfCraftApp::new();
        child.read_only_settings = true;
        child.javascript_override = Some(true);
        child.session.set_javascript(true);
        child.signature = Some(crate::fill_sign::SavedSig::Typed("Alice".into()));
        child.initials = Some(crate::fill_sign::SavedSig::Typed("A".into()));
        child.settings_promoter = Some(std::sync::Arc::new(|| {
            Some(crate::PromotedSettings {
                saved_json: Some(
                    serde_json::json!({
                        "javascript": false,
                        "signature": null,
                        "signature_text": null,
                        "signature_image": null,
                        "initials": null
                    })
                    .to_string(),
                ),
                writer: std::sync::Arc::new(|_| Ok(())),
            })
        }));
        assert!(child.try_promote_settings());
        assert!(!child.session.javascript(), "inherited --javascript=on must not override saved false");
        assert!(child.signature.is_none(), "deleted signature is cleared on promotion");
        assert!(child.initials.is_none(), "deleted initials are cleared on promotion");

        // Promotion is deferred while a signing dialog / SignDraft is active so `digital_ids`
        // indices are never invalidated underneath an open signing session.
        let mut signing = crate::PdfCraftApp::new();
        signing.read_only_settings = true;
        signing.sign_draft = Some(crate::sign_ui::SignDraft::new(0, None, None, None, &[]));
        signing.settings_promoter =
            Some(std::sync::Arc::new(|| Some(crate::PromotedSettings { saved_json: None, writer: std::sync::Arc::new(|_| Ok(())) })));
        assert!(!signing.try_promote_settings(), "promotion waits while signing is active");
        assert!(signing.read_only_settings);
        signing.sign_draft = None;
        assert!(signing.try_promote_settings(), "promotion completes once signing ends");
        assert!(!signing.read_only_settings);
    }

    #[test]
    fn dragging_a_tab_outside_the_window_opens_it_in_a_new_window_and_escape_cancels() {
        use egui::{Event, Key, Modifiers, PointerButton};
        use egui_kittest::Harness;
        use egui_kittest::kittest::Queryable as _;

        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("pdfcraft-tear-off-ui-{}-{nonce}", std::process::id()));
        let store = crate::RecoveryStore::new(&dir);
        let ack_store = store.clone();
        let launched = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = std::sync::Arc::clone(&launched);
        let form_fp = crate::RecoveryStore::content_fingerprint(include_bytes!("../../tests/data/form.pdf"));

        let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_| {
            let mut app = PdfCraftApp::new();
            app.set_option("language", "en").unwrap();
            app.enable_recovery(store.clone());
            app.new_window_launcher = Some(std::sync::Arc::new(move |req| {
                sink.lock().unwrap().push(req.clone());
                let fp = if let Some(handoff) = &req.handoff {
                    let (_, bytes) = ack_store.take_handoff(handoff).unwrap();
                    crate::RecoveryStore::content_fingerprint(&bytes)
                } else {
                    form_fp.clone()
                };
                if let Some(ack) = &req.open_ack {
                    ack_store.write_open_ack_with_fingerprint(ack, true, Some(&fp));
                }
                Ok(())
            }));
            app.open_bytes("first.pdf", Some("/tmp/first.pdf".into()), include_bytes!("../../tests/data/form.pdf").to_vec()).unwrap();
            app.open_bytes("second.pdf", Some("/tmp/second.pdf".into()), include_bytes!("../../tests/data/form.pdf").to_vec()).unwrap();
            app
        });
        h.run_steps(6);

        let outside = egui::pos2(1500.0, 200.0);

        // 1. Pressing Escape and releasing the mouse outside in the SAME frame cancels tear-off
        //    cleanly — even in Classic mode with an active tool that consumes Escape before
        //    `tab_drag` runs (`Harness::input_mut().events` puts both events in one frame).
        h.state_mut().set_option("ui-layout", "classic").unwrap();
        h.state_mut().set_option("tool", "comment").unwrap();
        h.run_steps(2);
        let tab_pos = h.get_by_role_and_label(egui::accesskit::Role::Tab, "first.pdf").rect().center();
        h.hover_at(tab_pos);
        h.run_steps(1);
        h.event(Event::PointerButton { pos: tab_pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
        h.run_steps(1);
        h.hover_at(outside);
        h.run_steps(2);
        // Tear-off badge is shown while armed outside the window.
        assert!(h.query_by_label("Open in new window").is_some(), "tear-off hint badge is visible while armed");
        h.input_mut().events.push(Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
        h.input_mut().events.push(Event::PointerButton { pos: outside, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        h.run_steps(3);
        assert!(launched.lock().unwrap().is_empty(), "same-frame Escape + release cancels tear-off even when a tool consumes Escape");
        assert_eq!(h.state().views.len(), 2);

        // 1b. Releasing inside the window followed by PointerMoved outside in the SAME frame uses
        //     the release position and does NOT tear off.
        let tab_pos = h.get_by_role_and_label(egui::accesskit::Role::Tab, "first.pdf").rect().center();
        h.hover_at(tab_pos);
        h.run_steps(1);
        h.event(Event::PointerButton { pos: tab_pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
        h.run_steps(1);
        h.hover_at(egui::pos2(tab_pos.x + 20.0, tab_pos.y));
        h.run_steps(1);
        h.input_mut().events.push(Event::PointerButton { pos: tab_pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        h.input_mut().events.push(Event::PointerMoved(outside));
        h.run_steps(3);
        assert!(launched.lock().unwrap().is_empty(), "same-frame post-release PointerMoved outside does not trigger tear-off");
        assert_eq!(h.state().views.len(), 2);

        // 1c. Middle-button dragging a tab past the second tab reorders along the strip without
        //     tearing off into a new window.
        let second_rect = h.get_by_role_and_label(egui::accesskit::Role::Tab, "second.pdf").rect();
        let past_second = egui::pos2(second_rect.right() + 20.0, second_rect.center().y);
        h.hover_at(tab_pos);
        h.run_steps(1);
        h.event(Event::PointerButton { pos: tab_pos, button: PointerButton::Middle, pressed: true, modifiers: Modifiers::NONE });
        h.run_steps(1);
        h.hover_at(past_second);
        h.run_steps(2);
        h.event(Event::PointerButton { pos: past_second, button: PointerButton::Middle, pressed: false, modifiers: Modifiers::NONE });
        h.run_steps(3);
        assert!(launched.lock().unwrap().is_empty(), "middle-button drag never tears off");
        assert_eq!(h.state().session.get(h.state().views[0].id).unwrap().name, "second.pdf");
        assert_eq!(h.state().session.get(h.state().views[1].id).unwrap().name, "first.pdf");

        // 2. Dragging past the window edge and releasing spawns a new window and closes the source
        //    tab once the child confirms opening the file.
        let tab_pos = h.get_by_role_and_label(egui::accesskit::Role::Tab, "first.pdf").rect().center();
        h.hover_at(tab_pos);
        h.run_steps(1);
        h.event(Event::PointerButton { pos: tab_pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
        h.run_steps(1);
        h.hover_at(outside);
        h.run_steps(2);
        h.event(Event::PointerButton { pos: outside, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        h.run_steps(4);
        assert_eq!(launched.lock().unwrap().len(), 1);
        assert_eq!(launched.lock().unwrap()[0].path.as_deref(), Some("/tmp/first.pdf"));
        assert_eq!(h.state().views.len(), 1, "source tab closed after child confirmed open");
        assert_eq!(h.state().session.get(h.state().views[0].id).unwrap().name, "second.pdf");

        // 3. Dragging a non-encrypted unsaved/pathless tab outside shows "Open in new window"
        //    and hands it off via `--handoff`, closing the source tab once the child confirms.
        h.state_mut().open_bytes("unsaved.pdf", None, include_bytes!("../../tests/data/form.pdf").to_vec()).unwrap();
        h.run_steps(3);
        let unsaved_pos = h.get_by_role_and_label(egui::accesskit::Role::Tab, "unsaved.pdf").rect().center();
        h.hover_at(unsaved_pos);
        h.run_steps(1);
        h.event(Event::PointerButton { pos: unsaved_pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
        h.run_steps(1);
        h.hover_at(outside);
        h.run_steps(2);
        assert!(h.query_by_label("Open in new window").is_some(), "non-encrypted unsaved tab is detachable via handoff");
        h.event(Event::PointerButton { pos: outside, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        // Background handoff staging runs off the UI thread when `ctx` is live; pump frames until it finishes.
        for _ in 0..80 {
            h.run_steps(2);
            if launched.lock().unwrap().len() >= 2 && h.state().views.len() == 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(launched.lock().unwrap().len(), 2, "non-encrypted unsaved tab launches via --handoff");
        assert!(launched.lock().unwrap()[1].handoff.is_some());
        assert_eq!(h.state().views.len(), 1, "unsaved source tab closed after child confirmed handoff");

        // 3b. Dragging an ENCRYPTED unsaved tab outside shows the encrypted save-first hint
        //     BEFORE release and leaves the tab open on drop.
        h.state_mut().open_bytes("secret.pdf", None, include_bytes!("../../tests/data/form.pdf").to_vec()).unwrap();
        let secret_id = h.state().views[1].id;
        h.state_mut()
            .session
            .apply(secret_id, pdfcraft_engine::Edit::Protect(pdfcraft_engine::Protection { open_password: Some("pw".into()), ..Default::default() }))
            .unwrap();
        h.run_steps(3);
        let secret_pos = h
            .get_all_by_role(egui::accesskit::Role::Tab)
            .find(|n| n.accesskit_node().label().is_some_and(|l| l.contains("secret.pdf")))
            .expect("secret.pdf tab visible")
            .rect()
            .center();
        h.hover_at(secret_pos);
        h.run_steps(1);
        h.event(Event::PointerButton { pos: secret_pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
        h.run_steps(1);
        h.hover_at(outside);
        h.run_steps(2);
        assert!(
            h.query_by_label("Save the encrypted document first to open it in a new window.").is_some(),
            "encrypted unsaved tab shows encrypted save-first hint before release"
        );
        h.event(Event::PointerButton { pos: outside, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        h.run_steps(3);
        assert_eq!(launched.lock().unwrap().len(), 2, "encrypted unsaved tab does not launch a new window");
        assert_eq!(h.state().views.len(), 2);
        h.state_mut().close_tab(1);
        h.run_steps(2);

        // 4. Dragging the sole remaining tab outside the window does NOT tear off.
        let sole_pos = h.get_by_role_and_label(egui::accesskit::Role::Tab, "second.pdf").rect().center();
        h.hover_at(sole_pos);
        h.run_steps(1);
        h.event(Event::PointerButton { pos: sole_pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
        h.run_steps(1);
        h.hover_at(outside);
        h.run_steps(2);
        assert!(h.query_by_label("Open in new window").is_none(), "single tab shows no tear-off badge");
        h.event(Event::PointerButton { pos: outside, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        h.run_steps(3);
        assert_eq!(launched.lock().unwrap().len(), 2, "single tab does not launch a new window");
        assert_eq!(h.state().views.len(), 1);

        drop(h);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quit_dont_save_during_launched_move_keeps_bundle_for_child() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-r1-quit-move-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::RecoveryStore::new(dir.join("recovery"));
        let launched = std::sync::Arc::new(std::sync::Mutex::new(Vec::<crate::new_window::NewWindowRequest>::new()));
        let sink = launched.clone();

        let mut app = PdfCraftApp::new();
        app.enable_recovery(store.clone());
        app.new_window_launcher = Some(std::sync::Arc::new(move |req| {
            sink.lock().unwrap().push(req.clone());
            Ok(())
        }));
        let pdf = include_bytes!("../../tests/data/form.pdf");
        app.open_bytes("first.pdf", Some(dir.join("first.pdf").to_string_lossy().into_owned()), pdf.to_vec()).unwrap();
        app.open_bytes("moved.pdf", Some(dir.join("moved.pdf").to_string_lossy().into_owned()), pdf.to_vec()).unwrap();
        let moved_id = app.views[1].id;
        app.session.apply(moved_id, pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 }).unwrap();
        assert!(app.session.get(moved_id).unwrap().dirty);

        // Move the dirty tab to a new window (child hasn't confirmed yet).
        assert!(app.open_tab_in_new_window(1, None));
        let req = launched.lock().unwrap().pop().expect("child window launched");
        let handoff = req.handoff.clone().expect("dirty move creates handoff bundle");
        let ack = req.open_ack.clone().expect("dirty move creates open ack");
        assert!(store.has_handoff(&handoff));

        // User quits the source window and answers "Don't save" before the child confirms.
        let ctx = egui::Context::default();
        assert!(!app.request_quit(&ctx), "dirty tab prompts before quitting");
        app.resolve_close(&ctx, Some(false));
        assert!(app.allow_quit, "Quit finishes after resolving the dirty tab");
        eframe::App::on_exit(&mut app, None);
        drop(app);
        store.release();

        // The launched handoff bundle and pending ack must survive so the child opens the edits!
        assert!(store.has_handoff(&handoff), "Quit + Don't save must preserve launched handoff bundle");
        assert_eq!(store.poll_open_ack(&ack), crate::OpenAckState::Pending, "open ack must remain pending for the child");

        let child_store = crate::RecoveryStore::new(dir.join("recovery"));
        let mut child = PdfCraftApp::new();
        child.enable_recovery(child_store.clone());
        child.set_open_ack(child_store.clone(), ack.clone());
        child.open_handoff_with_launch_options(&handoff, None, Vec::new()).expect("child opens moved draft");
        assert_eq!(child.views.len(), 1);
        let child_id = child.views[0].id;
        assert!(child.session.get(child_id).unwrap().dirty, "child keeps the moved unsaved edits");
        assert_eq!(child.session.get(child_id).unwrap().info.pages[0].rotation, 90);
        assert!(!child_store.has_handoff(&handoff), "child cleans up handoff bundle after opening");
        assert_eq!(
            child_store.poll_open_ack(&ack),
            crate::OpenAckState::Failed,
            "child removes leftover open-ack file when the parent already exited"
        );

        // Cancelled / missing handoff returns CancelledOrMissing and leaves no stale ack file
        // so a dedicated child window exits cleanly instead of opening an empty Home tab (P3).
        let cancel_store = crate::RecoveryStore::new(dir.join("recovery-cancel"));
        cancel_store.claim();
        let cancel_ack = cancel_store.create_open_ack().unwrap();
        cancel_store.cancel_open_ack(&cancel_ack);
        let mut cancelled_child = PdfCraftApp::new();
        cancelled_child.enable_recovery(cancel_store.clone());
        cancelled_child.set_open_ack(cancel_store.clone(), cancel_ack.clone());
        assert_eq!(
            cancelled_child.open_handoff_with_launch_options("handoff-1-2-3", None, Vec::new()),
            Err(crate::HandoffOpenError::CancelledOrMissing)
        );
        assert!(cancelled_child.views.is_empty());
        assert_eq!(cancel_store.poll_open_ack(&cancel_ack), crate::OpenAckState::Failed, "cancelled ack cleaned up");

        // Localize > 256 MiB dirty handoff refusal cleanly (English always, German when catalog is embedded; P4).
        let en_msg = super::localize_new_window_error("couldn't prepare document handoff: handoff document is too large");
        assert!(en_msg.contains("256 MiB") && en_msg.contains("Save it first"), "got {en_msg:?}");
        if let Some(de) = crate::i18n::Lang::from_code("de") {
            let prev_lang = crate::i18n::current();
            crate::i18n::set_current(de);
            let de_msg = super::localize_new_window_error("couldn't prepare document handoff: handoff document is too large");
            crate::i18n::set_current(prev_lang);
            assert!(de_msg.contains("256 MiB") && de_msg.contains("Speichere"), "got {de_msg:?}");
        }

        // Close All + Don't save while move is pending, followed by child failure: parent stays
        // open, orphans the bundle, and offers Recovery immediately without needing a restart.
        let close_all_store = crate::RecoveryStore::new(dir.join("recovery-close-all"));
        let ca_launched = std::sync::Arc::new(std::sync::Mutex::new(Vec::<crate::new_window::NewWindowRequest>::new()));
        let ca_sink = ca_launched.clone();
        let mut ca_app = PdfCraftApp::new();
        ca_app.enable_recovery(close_all_store.clone());
        ca_app.new_window_launcher = Some(std::sync::Arc::new(move |req| {
            ca_sink.lock().unwrap().push(req.clone());
            Ok(())
        }));
        ca_app.open_bytes("a.pdf", Some(dir.join("a.pdf").to_string_lossy().into_owned()), pdf.to_vec()).unwrap();
        ca_app.open_bytes("b.pdf", Some(dir.join("b.pdf").to_string_lossy().into_owned()), pdf.to_vec()).unwrap();
        let b_id = ca_app.views[1].id;
        ca_app.session.apply(b_id, pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 180 }).unwrap();
        assert!(ca_app.open_tab_in_new_window(1, None));
        let ca_req = ca_launched.lock().unwrap().pop().expect("child launched");
        let ca_handoff = ca_req.handoff.expect("handoff bundle");
        let ca_ack = ca_req.open_ack.expect("open ack");

        ca_app.close_all();
        ca_app.resolve_close(&ctx, Some(false));
        assert!(ca_app.views.is_empty(), "Close All closed all tabs");
        assert!(close_all_store.has_handoff(&ca_handoff), "Close All preserves launched handoff");

        // Simulate child failing to open: parent detects Failed, orphans bundle, and opens Recovery.
        close_all_store.write_open_ack(&ca_ack, false);
        ca_app.poll_pending_window_moves(&ctx);
        assert_eq!(ca_app.dialog, Some(crate::Dialog::Recovery), "failed child after Close All surfaces Recovery immediately");
        assert_eq!(ca_app.recoverable.len(), 1);
        assert_eq!(ca_app.recoverable[0].name, "b.pdf");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
