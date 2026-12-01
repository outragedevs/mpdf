//! Acrobat JavaScript in the shell: what scripts ask for (alerts, printing, navigation, links),
//! the JavaScript console (⌘J), Document JavaScripts, and Preferences ▸ JavaScript.

use egui::{Align, Layout};
use pdfcraft_engine::js::{JsOutput, Message, MessageIcon, Panel, Request};
use pdfcraft_engine::{DocId, Edit};

use crate::script_pane::ScriptPane;
use crate::theme::{self, Tokens};
use crate::{PdfCraftApp, widgets};

/// Most lines of output the JavaScript console keeps, and most bytes of them. A document's
/// timer can write a line (or fail with an error) again and again for as long as the document is
/// read, also while the console is closed, and the console lays out every line it has: without
/// these limits a document left open would grow the app's memory, and the console's frame time,
/// without end. Past either limit the oldest lines go.
const MAX_CONSOLE_LINES: usize = 2_000;
const MAX_CONSOLE_BYTES: usize = 512 * 1024;

/// The JavaScript console: the input and the output so far.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JsConsole {
    pub input: String,
    /// The output, oldest first. Added to with [`JsConsole::say`], which keeps it within
    /// [`MAX_CONSOLE_LINES`] and [`MAX_CONSOLE_BYTES`].
    pub log: Vec<String>,
    /// Older lines were dropped to stay within the limits; the console says so above the rest.
    pub truncated: bool,
}

impl JsConsole {
    /// Add one line of output.
    pub fn say(&mut self, line: String) {
        self.say_all([line]);
    }

    /// Add lines of output, then drop the oldest lines past the limits.
    pub fn say_all(&mut self, lines: impl IntoIterator<Item = String>) {
        self.log.extend(lines);
        // A single line over the byte limit is cut (at a character), so the newest line always
        // stays and the limit holds all the same.
        if let Some(last) = self.log.last_mut()
            && last.len() > MAX_CONSOLE_BYTES
        {
            let mut end = MAX_CONSOLE_BYTES;
            while !last.is_char_boundary(end) {
                end = end.saturating_sub(1);
            }
            last.truncate(end);
            self.truncated = true;
        }
        // The newest lines that fit both limits stay.
        let mut bytes = 0usize;
        let kept = self
            .log
            .iter()
            .rev()
            .take(MAX_CONSOLE_LINES)
            .take_while(|line| {
                bytes = bytes.saturating_add(line.len());
                bytes <= MAX_CONSOLE_BYTES
            })
            .count();
        let dropped = self.log.len().saturating_sub(kept);
        if dropped > 0 {
            self.log.drain(..dropped);
            self.truncated = true;
        }
    }

    /// Empty the output (the console's Clear).
    pub fn clear(&mut self) {
        self.log.clear();
        self.truncated = false;
    }
}

/// Document JavaScripts: the script being edited.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DocJsDraft {
    pub name: String,
    pub script: String,
}

/// Most form script messages that wait for the toast; past it, more are left out and counted, and
/// the toast says how many once the rest have been shown. One run shows at most this many (the
/// script engine's own limit), so only runs in quick succession reach it.
const MAX_WAITING_MESSAGES: usize = 100;

/// The icon a script message's toast shows for `icon`.
pub(crate) fn message_icon(icon: MessageIcon) -> &'static str {
    match icon {
        MessageIcon::Error => "circle-x",
        MessageIcon::Warning => "triangle-alert",
        MessageIcon::Question => "circle-help",
        MessageIcon::Status => "info",
    }
}

/// What the user is told when a form's scripts were turned off: in a toast as it happens, then
/// on the notice bar for as long as the document is open.
pub(crate) fn scripts_off_notice() -> String {
    tl!("This form's scripts are turned off because one ran too long. Reopen the document to run them again.").to_string()
}

/// What the notice bar says about a document whose own scripts (opening, page and timer
/// scripts) were kept from running because Run scripts in documents automatically is off.
pub(crate) fn automatic_scripts_off_notice() -> String {
    tl!("This document has scripts that run by themselves (animations, for example). They are turned off, and can be turned on in the preferences, under JavaScript.")
        .to_string()
}

/// How long a frame waits for a page action or timer it started. Nearly all are done well
/// within it (an animation's step), and are then applied in the same frame, as if the frame
/// had run them itself; one that takes longer runs on while the frames go on.
const LIVE_SCRIPT_WAIT: std::time::Duration = std::time::Duration::from_millis(4);

/// How soon a frame looks again for the end of a page action or timer that is still running.
const LIVE_SCRIPT_LOOK: std::time::Duration = std::time::Duration::from_millis(10);

/// How soon a frame looks again when a script the reader asked for (a button's) is still running,
/// which has its own end looked for ([`crate::script_dialog`]).
const SCRIPT_LOOK: std::time::Duration = std::time::Duration::from_millis(50);

impl PdfCraftApp {
    /// Act on what scripts produced in document `id`: alerts are shown, console output goes to
    /// the console, print and page requests are carried out, links wait for the user's permission
    /// (form submissions are reported, never sent).
    pub fn handle_js(&mut self, id: DocId, out: JsOutput) {
        self.handle_js_from(ScriptPane::Document, id, out);
    }

    /// As [`Self::handle_js`], for scripts set off in `pane`. What they ask of that pane (a
    /// page to go to, a zoom, a field to focus) is done in it, the pane whose state they read
    /// ([`Self::script_pane`]): split view shows one document in two panes, and a page action
    /// setting `this.pageNum` moved the first of them, not the one it ran in. When that pane
    /// has closed meanwhile (a script that waited at a question), those requests go with it;
    /// printing and Save As are about the document, and use its view in front then.
    pub(crate) fn handle_js_from(&mut self, pane: ScriptPane, id: DocId, out: JsOutput) {
        // A script that ran away turned the form's scripts off: calculations and buttons stop
        // working, and the error is only in the console. Say so once, and bring the notice bar
        // (which keeps saying so) back if it was closed. A message of the form's own, below,
        // takes the toast's place.
        if let Some(v) = self.script_document_view(id, pane).and_then(|v| self.views.get_mut(v.index()))
            && !v.scripts_off_noted
            && self.session.get(id).is_some_and(|d| d.xfa_scripts_off())
        {
            v.scripts_off_noted = true;
            v.notice_dismissed = false;
            self.notify(scripts_off_notice());
        }
        if out.is_empty() {
            return;
        }
        self.js_console.say_all(out.console.iter().cloned().chain(out.errors.iter().map(|e| format!("Error: {e}"))));
        for r in out.requests {
            // Found for each request: one before it may have opened or moved a tab.
            let view = self.script_pane(id, pane);
            let of_document = self.script_document_view(id, pane);
            match r {
                Request::Print => {
                    if let Some(v) = of_document {
                        // The print dialog reads the active document throughout its lifetime.
                        // Keep the source selected; restoring the comparison tab would retarget it.
                        self.active = Some(v.index());
                        self.open_print();
                    }
                }
                Request::GoToPage(p) => {
                    if let Some(v) = view.and_then(|v| self.views.get_mut(v.index())) {
                        v.go_to_page(p);
                    }
                }
                Request::OpenDoc(path) => self.request_script_document(id, &path),
                Request::LaunchUrl(u) => self.request_document_url(&u, crate::LinkOrigin::Script),
                Request::Submit(u) => self.notify_fmt(
                    "The form asks to be submitted to {u}; PdfCraft doesn't send form data. Save the document to keep your entries.",
                    &[("u", &u)],
                ),
                Request::SaveAs => {
                    if let Some(v) = of_document {
                        self.save_view(v.index(), crate::SaveTarget::As);
                    }
                }
                Request::OpenAttachment { name, open } => self.open_script_attachment(id, &name, open),
                Request::ShowPanel(p) => {
                    let panel = match p {
                        Panel::Bookmarks => crate::RightPanel::Bookmarks,
                        Panel::Pages => crate::RightPanel::Pages,
                        Panel::Attachments => crate::RightPanel::Attachments,
                        Panel::Signatures => crate::RightPanel::Signatures,
                        Panel::Layers => crate::RightPanel::Layers,
                    };
                    // Show/Hide: a panel already showing closes.
                    self.right = (self.right != Some(panel)).then_some(panel);
                }
                Request::Zoom(z) => {
                    if let Some(v) = view.and_then(|v| self.views.get_mut(v.index())) {
                        v.zoom = (z / 100.0) as f32;
                        v.fit = crate::canvas::Fit::None;
                    }
                }
                Request::Highlight(on) => self.script_highlight(view, on),
                Request::Focus(name) => self.focus_script_field(id, view, &name, None),
                Request::FocusField { name, object_id } => self.focus_script_field(id, view, &name, Some(object_id)),
                // The engine applies these with the script's other changes (resets, templates).
                Request::Beep | Request::Reset(_) | Request::SpawnTemplate { .. } | Request::SetTemplateHidden { .. } => {}
            }
        }
        self.show_script_messages(out.alerts);
    }

    fn focus_script_field(&mut self, id: DocId, view: Option<crate::script_pane::ScriptView>, name: &str, object_id: Option<u64>) {
        if let Some(i) = view.map(|v| v.index())
            && i < self.views.len()
            && let Some(d) = self.session.get(id)
            && let Some(f) =
                d.form.iter().find(|f| object_id.map_or_else(|| f.name == name, |key| pdfcraft_engine::js::field_object_id(f.obj) == key))
            && let Some((wi, widget)) = f.widgets.iter().enumerate().find(|(_, w)| d.widget_shown(f, w) && w.page.is_some())
        {
            let page = widget.page.unwrap_or(0);
            if self.views[i].page_screen_rect(page).is_none() {
                self.views[i].go_to_page(page);
            }
            self.views[i].forms.focus = Some(crate::forms_ui::open_focus(f, wi));
        }
    }

    /// Show form script messages `messages` in order, each in the toast with its title and icon.
    /// The first takes the toast at once when it is free; otherwise it waits, like the rest, for
    /// what the toast shows (another message, or a notice such as the run's own submit request)
    /// to go ([`Self::next_script_message`]).
    pub fn show_script_messages(&mut self, messages: Vec<Message>) {
        let room = MAX_WAITING_MESSAGES.saturating_sub(self.script_messages.len());
        let left_out = u64::try_from(messages.len().saturating_sub(room)).unwrap_or(u64::MAX);
        self.script_messages_dropped = self.script_messages_dropped.saturating_add(left_out);
        self.script_messages.extend(messages.into_iter().take(room));
        if self.toast.is_none() {
            self.next_script_message();
        }
    }

    /// A form button's `exportDataObject`: the attached file `name` (its key in the document's
    /// embedded files, else its file name), opened in a new tab when the script asks to open a
    /// PDF, and otherwise offered to save. Other files aren't launched in other programs.
    fn open_script_attachment(&mut self, id: DocId, name: &str, open: bool) {
        let Some(doc) = self.session.get(id) else { return };
        let keyed = |a: &pdfcraft_render::Attachment| matches!(&a.source, pdfcraft_render::AttachmentSource::Document { key } if key == name);
        let index = doc.info.attachments.iter().position(keyed).or_else(|| doc.info.attachments.iter().position(|a| a.name == name));
        let Some(i) = index else {
            // The name is the form's own text: shortened, as file names are elsewhere.
            let shown = crate::dialogs::shorten_middle(name, 80);
            self.notify_fmt("The form asks for the attached file {name}, which this document doesn't have.", &[("name", &shown)]);
            return;
        };
        // Whether it is a PDF is decided by its bytes, not its name (`attachment_action`).
        self.attachment_action(id, i, open);
    }

    /// A form's script turned field highlighting on or off (`app.runtimeHighlight`): as the
    /// Highlight fields button does, for the pane the script ran in (`view`: the pane whose
    /// setting the script reads, so the next one there reads this) and for the documents
    /// opened next. A pane that has closed is not there to change; the rest still applies.
    pub(crate) fn script_highlight(&mut self, view: Option<crate::script_pane::ScriptView>, on: bool) {
        if let Some(v) = view.and_then(|v| self.views.get_mut(v.index())) {
            v.highlight_fields = on;
        }
        self.view_defaults.highlight_fields = on;
        self.session.set_field_highlight(on);
    }

    /// Put the next waiting script message in the toast, or, once none waits, a notice of how many
    /// the queue had no room for. False when there is neither.
    pub fn next_script_message(&mut self) -> bool {
        let Some(m) = self.script_messages.pop_front() else {
            // Every message the queue held has been shown: say how many it had no room for.
            if self.script_messages_dropped == 0 {
                return false;
            }
            let n = std::mem::take(&mut self.script_messages_dropped);
            self.notify(crate::i18n::trn(
                crate::i18n::current(),
                n,
                "{n} more message from the form's scripts was left out.",
                "{n} more messages from the form's scripts were left out.",
            ));
            // Kept with the toast until it has been shown its time (the toast's own expiry).
            self.toast_dropped = n;
            return true;
        };
        self.toast = Some((m.text.clone(), 0.0));
        self.toast_script = Some(m);
        true
    }

    /// Tell the session how document `id` is being looked at, for what its scripts read of the
    /// viewer (`this.zoom`, `this.pageNum`, `app.runtimeHighlight`): its view's zoom, page and
    /// field highlight. The one place that state is gathered. Every entry to a document's
    /// scripts calls it first (a click, a link, the console, focus and pointer triggers, the
    /// actions around saving and printing, page actions and timers), and [`Self::script_tick`]
    /// calls it each frame for the document in front, so the scripts a form edit sets off read
    /// it too. A new entry point calls this; it never passes the fields itself, where one is
    /// easily left out (page actions once read the zoom of the last click).
    ///
    /// `pane` is the pane the script was set off in, where there is one (a click, a focus or
    /// pointer trigger, the console, a page action or timer): split view shows one document in
    /// two panes, each with its own zoom, page and highlight ([`Self::script_pane`]). What
    /// belongs to the document and no pane, such as the actions around saving and printing,
    /// reads the pane in front.
    pub(crate) fn script_view(&mut self, id: DocId, pane: ScriptPane) {
        let Some(view) = self.script_document_view(id, pane).and_then(|v| self.views.get(v.index())) else { return };
        let (zoom, page, highlight) = (view.zoom, view.current, view.highlight_fields);
        self.session.set_javascript_view(id, f64::from(zoom) * 100.0, highlight, page);
    }

    /// From here on a frame does not wait for a page action or timer to end: the app draws on
    /// the thread that calls [`Self::script_tick`], and a script may take the script worker's
    /// whole limit (ten seconds). A script that is done within [`LIVE_SCRIPT_WAIT`] is still
    /// applied in the frame that started it. The app calls this once as it starts; a caller
    /// that draws no frames (a test stepping the app) leaves it, and has each script done when
    /// the tick returns.
    pub fn draw_while_scripts_run(&mut self) {
        self.session.set_live_script_wait(Some(LIVE_SCRIPT_WAIT));
    }

    /// Each frame: the live scripts of the document being read (#169). Its page's open actions
    /// run when the page changes (after the close actions of the page it was at), and its timers
    /// when they fall due, such as an animation's frames (LaTeX `animate`). Only the active tab
    /// runs: an animation in another tab waits until its tab shows again.
    pub(crate) fn script_tick(&mut self, ctx: &egui::Context) {
        let now_ms = ctx.input(|input| input.time) * 1000.0;
        // Scripts of other tabs, and of this one under a dialog, are looked after as well: what
        // they ask is answered and their limit holds. What they did waits for their tab.
        if self.session.tend_live_scripts(now_ms) {
            ctx.request_repaint_after(LIVE_SCRIPT_LOOK);
        }
        // How the document in front is looked at now, for the page actions and timers below and
        // for any script an edit runs before the next frame.
        if let Some((i, id)) = self.active_ids() {
            self.script_view(id, self.script_pane_of(i));
        }
        // Nothing acts on the document under a dialog or prompt (`modal_open`): page actions and
        // timers wait, and an interval that fell behind runs once when it closes.
        if self.modal_open() {
            return;
        }
        let Some((i, id)) = self.active_ids() else { return };
        // The pane in front, by its key: what its scripts ask for is done in it.
        let front = self.script_pane_of(i);
        let page = self.views[i].current;
        // The page's actions, then its timers, if what the actions asked for left the viewer as it
        // was: a page they went to runs its close and open actions (next frame) before any timer,
        // and a dialog they opened holds the timers too.
        let mut held = false;
        for timers in [false, true] {
            // Timers wait for what the page waits for: they are looked at when it is.
            if timers && held {
                break;
            }
            // The pane is found again by its key: what the actions asked for may have moved tabs.
            let still = self.script_pane(id, front).map(|v| v.index()) == Some(i) && self.active_ids() == Some((i, id));
            if timers && (self.modal_open() || !still || self.views[i].current != page) {
                ctx.request_repaint();
                break;
            }
            // Timers run for the pane in front. Page actions that waited since an earlier frame
            // run for the pane their page change was taken in, which the reader may have left
            // for the document's other pane since: they read that pane, and what they ask of
            // the viewer is done there (or dropped with it, once it has closed).
            let pane = if timers { front } else { self.page_actions_pane(id, front) };
            // A frame's share of the page's actions (a page can carry thousands, and each runs
            // here, on the thread that draws), then of the timers that are due: one script at a
            // time. What each asked of its pane (a zoom, a page, the field highlight) is done,
            // and the pane as that left it is told to the script engine, before the next one
            // starts, so every script reads the viewer as the one before it left it. Run as
            // one batch they all read the pane as it was before the first, and what a page's
            // actions did depended on where the frame's bounds cut them.
            let mut share = page_share();
            let mut timers_run = 0usize;
            while !timers || timers_run < pdfcraft_engine::MAX_TIMER_RUNS {
                self.script_view(id, pane);
                // The field being edited as it was, so a script changing it shows in its editor
                // while a draft the user already typed into is kept (as `run_field_triggers` does).
                let editing = |app: &Self| app.script_pane(id, pane).map(|v| v.index());
                let before: Option<(String, Vec<String>)> = editing(self).and_then(|at| self.views.get(at)?.forms.focus.as_ref()).and_then(|e| {
                    crate::forms_ui::focused_field(e, &self.session.get(id)?.form).map(|f| (crate::forms_ui::draft_text(f), f.value.clone()))
                });
                let run =
                    if timers { self.session.run_timers_at_most(id, now_ms, 1) } else { self.session.show_page_step(id, page, now_ms, &mut share) };
                timers_run = timers_run.saturating_add(run.ran);
                if !timers {
                    self.page_actions_ran(id, pane);
                }
                // What waits for a script that is still running (a page action or timer the
                // script worker has, which no frame waits for, or a button's) is looked at
                // again shortly (below): the frames in between are the reader's. Page actions still
                // waiting, and a page change still to be taken, run at the next frame (the
                // timers wait for them).
                if run.held {
                    held = true;
                } else if run.waiting > 0 || run.page_waits {
                    ctx.request_repaint();
                }
                if !run.is_empty() {
                    self.script_ran(id, pane, run.edited, &run.pages);
                    if run.edited
                        && let Some(before) = &before
                        && let Some(draft) = editing(self).and_then(|at| self.views.get_mut(at)?.forms.focus.as_mut())
                        && let Some(f) = self.session.get(id).and_then(|d| crate::forms_ui::focused_field(draft, &d.form))
                    {
                        crate::forms_ui::refresh_draft(draft, (&before.0, &before.1), (crate::forms_ui::draft_text(f), &f.value));
                    }
                    self.handle_js_from(pane, id, run.output);
                    ctx.request_repaint();
                }
                // No script ran (none is due, the share is used up, or the script worker is
                // busy), or none is left.
                let ran = if timers { run.ran > 0 } else { run.actions > 0 && run.waiting > 0 };
                // A dialog the script opened holds the rest, as it holds them at the frame's
                // start. A timer that left the page, or whose request moved tabs, ends the
                // frame's timers: the page's change runs first.
                let front_moved = timers && (self.active_ids() != Some((i, id)) || self.views.get(i).is_none_or(|v| v.current != page));
                if !ran || self.modal_open() || front_moved {
                    break;
                }
            }
        }
        // Guard: one or the other. A timer that is due cannot run while a script does, and its
        // due time is past: a frame asked for then is a frame at once, again and again, which
        // is a window drawn at full speed for as long as the script runs.
        if held {
            let again = if self.session.live_script_pending(id) { LIVE_SCRIPT_LOOK } else { SCRIPT_LOOK };
            ctx.request_repaint_after(again);
        } else if let Some(at) = self.session.next_timer(id) {
            let wait = ((at - now_ms) / 1000.0).clamp(0.0, 3600.0);
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait));
        }
    }

    /// Run document `id`'s catalog JavaScript for `event` (Will Save before a save, Will Print
    /// before printing) and show what it said. What it changed is part of what is saved or
    /// printed. A failing script is reported and the save or print still goes ahead.
    pub(crate) fn run_document_actions(&mut self, id: DocId, event: pdfcraft_engine::js::DocumentScriptEvent) {
        let before = self.session.get(id).map(|d| d.edit_generation());
        self.script_view(id, ScriptPane::Document);
        let out = self.session.run_document_actions(id, event);
        let edited = self.session.get(id).map(|d| d.edit_generation()) != before;
        self.script_ran(id, ScriptPane::Document, edited, &[]);
        if !out.is_empty() {
            self.handle_js(id, out);
        }
    }

    /// Run a push button's JavaScript (its Mouse Up action).
    pub fn run_button_script(&mut self, id: DocId, field: &str, script: &str) {
        self.run_button_script_target(id, field, None, script);
    }
    /// Run the action of the exact clicked button, preserving legacy name-only entry points.
    pub fn run_button_script_target(&mut self, id: DocId, field: &str, identity: Option<u64>, script: &str) {
        self.run_button_script_from(ScriptPane::Document, id, field, identity, script);
    }
    /// As [`Self::run_button_script_target`], for a button clicked in `pane`: its script
    /// reads that pane's zoom, page and field highlight.
    pub(crate) fn run_button_script_from(&mut self, pane: ScriptPane, id: DocId, field: &str, identity: Option<u64>, script: &str) {
        // A script reads the fields: include what's still being typed in one (#166).
        if !self.commit_form_typing() {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.session.get(id).is_some_and(|d| d.info.xfa.is_none()) {
            self.start_ui_script(pane, id, script, Some(field), identity);
            return;
        }
        self.script_view(id, pane);
        match self.session.run_javascript_target(id, script, Some(field), identity) {
            Ok(o) => {
                self.script_ran(id, pane, true, &[]);
                let out = JsOutput {
                    alerts: o.alerts,
                    console: o.console,
                    requests: o.requests,
                    errors: o.error.into_iter().collect(),
                    doc_errors: Vec::new(),
                };
                self.handle_js_from(pane, id, out);
            }
            Err(e) => self.notify_fmt("{field}: {e}", &[("field", field), ("e", &e.to_string())]),
        }
    }

    /// `app.openDoc(path)`: resolve the path against document `id`'s folder (no file is touched)
    /// and ask before opening it, as for a link to another PDF given by an absolute path; a script
    /// never opens a file unasked. A request while another link waits for an answer is dropped,
    /// as a link's is (#2081).
    #[cfg(not(target_arch = "wasm32"))]
    fn request_script_document(&mut self, id: DocId, path: &str) {
        if self.pending_remote_link.is_some() || self.pending_link.is_some() {
            return;
        }
        let source = self.session.get(id).and_then(|d| d.path.clone());
        match pdfcraft_engine::js::resolve_javascript_document_path(source.as_deref().map(std::path::Path::new), path) {
            Ok(path) => {
                self.pending_remote_link =
                    Some(crate::PendingRemoteLink { source: id, path, destination: pdfcraft_render::RemoteDestination::Default })
            }
            Err(e) => self.notify_fmt("Couldn't follow linked PDF: {reason}", &[("reason", &e.to_string())]),
        }
    }
    #[cfg(target_arch = "wasm32")]
    fn request_script_document(&mut self, _id: DocId, _path: &str) {
        self.notify_tr("Local cross-PDF links require the desktop app");
    }

    /// Run the JavaScript action of link `index` on page `page` (0-based; its place in the page's
    /// annotations), clicked in document `id` (#2081). A failed script changes nothing.
    pub fn run_link_script(&mut self, id: DocId, page: usize, index: usize) {
        self.run_link_script_from(ScriptPane::Document, id, page, index);
    }
    /// As [`Self::run_link_script`], for a link clicked in `pane`: its script reads that
    /// pane's zoom, page and field highlight.
    pub(crate) fn run_link_script_from(&mut self, pane: ScriptPane, id: DocId, page: usize, index: usize) {
        if !self.commit_form_typing() {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.start_link_script(pane, id, page, index);
        }
        // Script getters read the clicked view's zoom, page and field highlight, as on the
        // desktop, where starting the script sets them.
        #[cfg(target_arch = "wasm32")]
        self.script_view(id, pane);
        #[cfg(target_arch = "wasm32")]
        match self.session.run_link_javascript(id, page, index, &[]) {
            Ok(o) => {
                self.script_ran(id, pane, true, &[]);
                let out = JsOutput {
                    alerts: o.alerts,
                    console: o.console,
                    requests: o.requests,
                    errors: o.error.into_iter().collect(),
                    doc_errors: Vec::new(),
                };
                self.handle_js_from(pane, id, out);
            }
            Err(e) => self.notify(e.to_string()),
        }
    }

    /// Prepare a form ▸ detect fields from the page's blanks, lines and boxes.
    pub fn detect_fields(&mut self) {
        let Some((i, id)) = self.active_ids() else { return };
        match self.session.auto_detect_fields(id, &[]) {
            Ok(names) if names.is_empty() => self.notify_tr("No form fields were detected"),
            Ok(names) => {
                if let Some(info) = self.session.get(id).map(|d| d.info.clone()) {
                    self.views[i].document_changed(&info);
                }
                if names.len() == 1 {
                    self.notify_tr("Detected 1 form field");
                } else {
                    self.notify_fmt("Detected {n} form fields", &[("n", &names.len().to_string())]);
                }
            }
            Err(e) => self.notify_error(e),
        }
    }

    /// The console's Run: evaluate the input in the active document.
    pub fn run_console(&mut self) {
        let Some((i, id)) = self.active_ids() else { return };
        let script = self.js_console.input.clone();
        if script.trim().is_empty() {
            return;
        }
        self.js_console.say(format!("> {}", script.trim()));
        let pane = self.script_pane_of(i);
        self.script_view(id, pane);
        match self.session.run_javascript(id, &script, None) {
            Ok(o) => {
                self.script_ran(id, pane, true, &[]);
                let (error, result) = (o.error.clone(), o.result.clone());
                let out = JsOutput { alerts: o.alerts, console: o.console, requests: o.requests, errors: Vec::new(), doc_errors: Vec::new() };
                self.handle_js_from(pane, id, out);
                match error {
                    Some(e) => self.js_console.say(format!("Error: {e}")),
                    None => self.js_console.say_all(result),
                }
            }
            Err(e) => self.js_console.say(format!("Error: {e}")),
        }
    }
}

fn buttons(ui: &mut egui::Ui, primary: &str, others: &[&str]) -> Option<String> {
    let mut clicked = None;
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            // Stable ids: the console's output above changes how many widgets come first.
            // Labels are translated for display; the returned id stays English.
            if ui.push_id(primary, |ui| widgets::pill_button(ui, tl!(primary), true)).inner.clicked() {
                clicked = Some(primary.to_string());
            }
            for o in others {
                if ui.push_id(o, |ui| widgets::pill_button(ui, tl!(o), false)).inner.clicked() {
                    clicked = Some(o.to_string());
                }
            }
        })
    });
    clicked
}

/// The JavaScript console. Returns `true` to close.
pub(crate) fn console_body(ui: &mut egui::Ui, app: &mut PdfCraftApp, t: &Tokens) -> bool {
    ui.label(egui::RichText::new(tl!("JavaScript Console")).font(theme::semibold(18.0)));
    ui.add_space(6.0);
    if !app.session.javascript() {
        ui.label(egui::RichText::new(tl!("JavaScript is turned off (Preferences ▸ JavaScript).")).small().color(t.text_muted));
    }
    egui::Frame::new().fill(t.hover).corner_radius(egui::CornerRadius::same(6)).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        egui::ScrollArea::vertical().max_height(220.0).stick_to_bottom(true).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_min_height(160.0);
            if app.js_console.log.is_empty() {
                ui.label(egui::RichText::new(tl!("Output appears here.")).color(t.text_muted));
            }
            if app.js_console.truncated {
                ui.label(egui::RichText::new(tl!("Earlier output was left out to keep the console small.")).small().color(t.text_muted));
            }
            for line in &app.js_console.log {
                ui.label(egui::RichText::new(line).monospace());
            }
        });
    });
    ui.add_space(6.0);
    let input = ui.add(
        crate::widgets::block(&mut app.js_console.input)
            .code_editor()
            .desired_rows(4)
            .desired_width(f32::INFINITY)
            .hint_text(tl!("JavaScript, e.g. getField(\"total\").value"))
            .id_salt("js-console-input"),
    );
    let run_key = input.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter) && i.modifiers.command);
    ui.add_space(8.0);
    match buttons(ui, "Run", &["Close", "Clear"]).as_deref() {
        Some("Run") => app.run_console(),
        Some("Clear") => app.js_console.clear(),
        Some("Close") => return true,
        _ if run_key => app.run_console(),
        _ => {}
    }
    false
}

/// Document JavaScripts: list, edit, add and delete. Returns `true` to close.
pub(crate) fn document_js_body(ui: &mut egui::Ui, app: &mut PdfCraftApp, t: &Tokens) -> bool {
    ui.label(egui::RichText::new(tl!("Document JavaScripts")).font(theme::semibold(18.0)));
    ui.add_space(6.0);
    let scripts = app.active_ids().and_then(|(_, id)| app.session.get(id)).map(|d| d.document_scripts()).unwrap_or_default();
    let mut edit: Option<Edit> = None;
    ui.horizontal(|ui| {
        ui.label(tl!("Script Name:"));
        ui.add(crate::widgets::line(&mut app.doc_js.name).desired_width(240.0).id_salt("doc-js-name"));
    });
    ui.add_space(4.0);
    egui::Frame::new().fill(t.hover).corner_radius(egui::CornerRadius::same(6)).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        egui::ScrollArea::vertical().max_height(120.0).id_salt("doc-js-list").show(ui, |ui| {
            ui.set_width(ui.available_width());
            if scripts.is_empty() {
                ui.label(egui::RichText::new(tl!("This document has no document-level scripts.")).color(t.text_muted));
            }
            for (name, js) in &scripts {
                if ui.selectable_label(app.doc_js.name == *name, name).clicked() {
                    app.doc_js = DocJsDraft { name: name.clone(), script: js.clone() };
                }
            }
        });
    });
    ui.add_space(6.0);
    ui.add(crate::widgets::block(&mut app.doc_js.script).code_editor().desired_rows(8).desired_width(f32::INFINITY).id_salt("doc-js-script"));
    ui.add_space(8.0);
    let name = app.doc_js.name.trim().to_string();
    let close = match buttons(ui, "Save", &["Close", "Delete"]).as_deref() {
        Some("Save") if !name.is_empty() => {
            edit = Some(Edit::SetDocumentScript { name, script: Some(app.doc_js.script.clone()) });
            false
        }
        Some("Delete") if scripts.iter().any(|(n, _)| *n == name) => {
            edit = Some(Edit::SetDocumentScript { name, script: None });
            app.doc_js = DocJsDraft::default();
            false
        }
        Some("Close") => true,
        _ => false,
    };
    if let Some(e) = edit {
        app.apply_edit(e);
    }
    close
}

#[expect(unused_imports, reason = "re-exported for tests and backward compatibility")]
pub(crate) use crate::dialogs::preferences::{
    PREFERENCES_BUTTON_ROW, PREFERENCES_MIN_SCROLL, date_language_picker_name, preferences_body, preferences_buttons, preferences_header,
};

#[cfg(test)]
thread_local! {
    /// The time a frame's share of page actions lasts in a test on this thread, when the test
    /// sets one ([`pdfcraft_engine::PageShare::lasting`]); the viewer's own otherwise.
    static FRAME_TIME: std::cell::Cell<Option<Option<std::time::Duration>>> = const { std::cell::Cell::new(None) };
}

/// A frame's share of page actions: at most sixteen, and none started after about two frames'
/// time. A test sets the time (`FRAME_TIME`), so that where a frame ends does not depend on
/// how fast the machine is.
fn page_share() -> pdfcraft_engine::PageShare {
    #[cfg(test)]
    if let Some(time) = FRAME_TIME.with(std::cell::Cell::get) {
        return pdfcraft_engine::PageShare::lasting(time);
    }
    pdfcraft_engine::PageShare::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The console keeps the newest output within its limits of lines and of bytes, and says
    /// that older output went; Clear starts over.
    #[test]
    fn the_console_keeps_the_newest_output_within_its_limits() {
        let mut console = JsConsole::default();
        for i in 0..MAX_CONSOLE_LINES + 500 {
            console.say(format!("tick {i}"));
            assert!(console.log.len() <= MAX_CONSOLE_LINES);
        }
        assert_eq!(console.log.len(), MAX_CONSOLE_LINES);
        assert_eq!(console.log.first().map(String::as_str), Some("tick 500"));
        assert_eq!(console.log.last().map(String::as_str), Some(format!("tick {}", MAX_CONSOLE_LINES + 499).as_str()));
        assert!(console.truncated);
        console.clear();
        assert!(console.log.is_empty() && !console.truncated);

        // Few lines, but long ones: the bytes are limited too.
        console.say_all((0..10).map(|i| format!("{i}{}", "x".repeat(100 * 1024))));
        let bytes: usize = console.log.iter().map(String::len).sum();
        assert!(bytes <= MAX_CONSOLE_BYTES, "{bytes}");
        assert_eq!(console.log.len(), 5);
        assert!(console.log.last().is_some_and(|l| l.starts_with('9')), "the newest stay");
        assert!(console.truncated);

        // One line over the limit by itself is cut at a character, not dropped.
        console.clear();
        console.say("é".repeat(MAX_CONSOLE_BYTES));
        assert_eq!(console.log.len(), 1);
        assert!(console.log[0].len() <= MAX_CONSOLE_BYTES && console.log[0].chars().all(|c| c == 'é'));
        assert!(console.truncated);

        // Output within the limits is all kept, and nothing is said to be missing.
        console.clear();
        console.say_all(["a".to_string(), "b".to_string()]);
        assert_eq!((console.log.as_slice(), console.truncated), (["a".to_string(), "b".to_string()].as_slice(), false));
    }

    /// Two pages and a field `log`. The first page's open action starts an interval that writes
    /// the zoom it reads into `log`; the second's zooms, and goes nowhere.
    fn zooming_page() -> Vec<u8> {
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> >>",
            "<< /Type /Pages /Kids [3 0 R 6 0 R] /Count 2 /MediaBox [0 0 200 300] >>",
            "<< /Type /Page /Parent 2 0 R /Annots [4 0 R] /AA << /O << /S /JavaScript /JS (app.setInterval\\(\"getField\\('log'\\).value = String\\(this.zoom\\);\", 10\\);) >> >> >>",
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (log) /V () /Rect [20 250 180 270] /P 3 0 R /F 4 >>",
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
            "<< /Type /Page /Parent 2 0 R /AA << /O << /S /JavaScript /JS (this.zoom = 250;) >> >> >>",
        ];
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offsets {
            pdf.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
        pdf
    }

    /// A timer that falls due in the frame a page action changed the zoom reads the new zoom:
    /// the pane's state is told to the script engine again between the page's actions and the
    /// timers. The timer read the zoom from before the page action, which the view no longer had.
    #[test]
    fn a_timer_due_in_the_frame_of_a_page_action_reads_the_zoom_it_set() {
        let mut app = PdfCraftApp::new();
        app.session.set_automatic_scripts(true);
        app.open_bytes("zooming.pdf", None, zooming_page()).unwrap();
        let id = app.active_ids().unwrap().1;
        assert!((app.views[0].zoom - 2.5).abs() > 0.01);
        let log = |app: &PdfCraftApp| app.session.get(id).unwrap().form.iter().find(|f| f.name == "log").unwrap().value.join("");
        let ctx = egui::Context::default();
        // The first page is shown: its open action starts the interval.
        app.script_tick(&ctx);
        assert!(app.session.next_timer(id).is_some(), "the interval is set");
        assert_eq!(log(&app), "");
        // A second later the reader is on the second page. One frame: its open action zooms,
        // then the interval, long due, runs.
        let mut frame = ctx.run_ui(egui::RawInput { time: Some(1.0), ..Default::default() }, |_| {});
        frame.textures_delta.clear();
        app.views[0].current = 1;
        app.script_tick(&ctx);
        assert_eq!(app.views[0].zoom, 2.5, "the page action zoomed the view");
        assert_eq!(log(&app), "250", "and the timer reads that zoom");
    }

    /// One page with 40 screen annotations, each with a page-open action that writes the zoom
    /// it reads to the console and then zooms to 300%: more than a frame runs.
    fn many_zooming_actions() -> Vec<u8> {
        let annots: String = (0..40).map(|i| format!("{} 0 R ", 4 + i)).collect();
        let mut objs = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
            format!("<< /Type /Page /Parent 2 0 R /Annots [{annots}] >>"),
        ];
        objs.extend((0..40).map(|_| {
            "<< /Type /Annot /Subtype /Screen /Rect [0 0 1 1] /AA << /PO << /S /JavaScript /JS (console.println\\(this.zoom\\); this.zoom = 300;) >> >> >>"
                .to_string()
        }));
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offsets {
            pdf.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
        pdf
    }

    /// Split view of [`many_zooming_actions`] with the second pane in front, after the frame
    /// that took the page's change there and ran a share of its actions. Returns the app, the
    /// document and the context its frames run in.
    fn page_actions_waiting_for_the_second_pane() -> (PdfCraftApp, DocId, egui::Context) {
        let mut app = PdfCraftApp::new();
        app.session.set_automatic_scripts(true);
        app.open_bytes("many.pdf", None, many_zooming_actions()).unwrap();
        let id = app.active_ids().unwrap().1;
        app.split_tab(0, false);
        app.settle_panes();
        assert_eq!((app.views.len(), app.active), (2, Some(1)), "the second pane is in front");
        let ctx = egui::Context::default();
        app.script_tick(&ctx);
        assert_eq!(app.views[1].zoom, 3.0, "the page's actions zoomed the pane they were set off in");
        assert!(app.session.page_actions_waiting(id) > 0, "and some of them wait for the next frame");
        (app, id, ctx)
    }

    /// Page actions that wait for a later frame stay with the pane their page change was taken
    /// in. The reader clicks into the document's other pane meanwhile: the waiting actions
    /// still read the first pane's zoom and zoom that pane. They read and zoomed whichever
    /// pane was in front in the frame they ran in.
    #[test]
    fn waiting_page_actions_stay_with_the_pane_they_were_set_off_in() {
        let (mut app, id, ctx) = page_actions_waiting_for_the_second_pane();
        app.views[0].zoom = 1.0;
        app.views[1].zoom = 2.0;
        app.active = Some(0);
        app.js_console.clear();
        app.script_tick(&ctx);
        assert_eq!(app.js_console.log.first().map(String::as_str), Some("200"), "they read the zoom of their own pane");
        assert_eq!((app.views[0].zoom, app.views[1].zoom), (1.0, 3.0), "and zoom it, not the pane in front");
        // Every action runs, each once, however many frames that takes.
        let mut frames = 0;
        while app.session.page_actions_waiting(id) > 0 {
            app.script_tick(&ctx);
            frames += 1;
            assert!(frames < 100);
        }
        assert_eq!(app.views[0].zoom, 1.0, "the pane in front is left as it was to the end");
        assert!(app.page_action_panes.is_empty(), "nothing is kept once none waits");
    }

    /// The pane the waiting page actions belong to closes: they still run (what they do to the
    /// document applies, and what they write to the console is there), and what they ask of
    /// their pane goes with it rather than to the document's other pane.
    #[test]
    fn waiting_page_actions_of_a_closed_pane_ask_nothing_of_another() {
        let (mut app, id, ctx) = page_actions_waiting_for_the_second_pane();
        app.views[0].zoom = 1.0;
        app.close_tab(1);
        assert_eq!((app.views.len(), app.active), (1, Some(0)), "the other pane of the document is left");
        app.js_console.clear();
        let mut frames = 0;
        while app.session.page_actions_waiting(id) > 0 {
            app.script_tick(&ctx);
            frames += 1;
            assert!(frames < 100);
        }
        assert!(!app.js_console.log.is_empty(), "the waiting actions ran");
        assert_eq!(app.views[0].zoom, 1.0, "and did not zoom the pane that is left");
    }

    /// One page with a field `log` and screen annotations with page-open actions: `fill` that
    /// do nothing, then one that zooms to 250%, then one that writes the zoom it reads to `log`.
    fn zoom_then_read(fill: usize) -> Vec<u8> {
        let annots: String = (0..fill + 2).map(|i| format!("{} 0 R ", 6 + i)).collect();
        let mut objs = vec![
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
            format!("<< /Type /Page /Parent 2 0 R /Annots [4 0 R {annots}] >>"),
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (log) /V () /Rect [20 250 180 270] /P 3 0 R /F 4 >>".into(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        ];
        let screen = |js: &str| format!("<< /Type /Annot /Subtype /Screen /Rect [0 0 1 1] /AA << /PO << /S /JavaScript /JS ({js}) >> >> >>");
        objs.extend((0..fill).map(|_| screen("var nothing = 0;")));
        objs.push(screen("this.zoom = 250;"));
        objs.push(screen("getField\\('log'\\).value = String\\(this.zoom\\);"));
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offsets {
            pdf.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
        pdf
    }

    /// A page action reads the viewer as the action before it left it, wherever the frame's
    /// bounds put the two. With nothing before them and no time bound, the action that zooms
    /// and the one that reads the zoom share a frame; with fifteen before them the first is
    /// the last of its frame's sixteen and the second waits for the next; with a frame that
    /// has no time at all each action is a frame of its own. All read 250%. Run as one batch,
    /// the second read the zoom from before the first whenever they shared a frame, so the
    /// same page gave two results.
    ///
    /// The frame's time is set here ([`FRAME_TIME`]) and not left to the clock: on a slow
    /// machine the viewer's 30 ms can end before sixteen actions have run, and the frames
    /// would then be cut somewhere else than this test says.
    #[test]
    fn a_page_action_reads_what_the_one_before_it_asked_for_in_any_frame() {
        let whole = pdfcraft_engine::MAX_PAGE_ACTION_RUNS;
        // (actions before the two, the frame's time, actions the first frame runs)
        for (fill, time, first) in
            [(0, None, 2), (whole - 1, None, whole), (0, Some(std::time::Duration::ZERO), 1), (3, Some(std::time::Duration::ZERO), 1)]
        {
            FRAME_TIME.with(|t| t.set(Some(time)));
            let mut app = PdfCraftApp::new();
            app.session.set_automatic_scripts(true);
            app.open_bytes("zoom-then-read.pdf", None, zoom_then_read(fill)).unwrap();
            let id = app.active_ids().unwrap().1;
            assert!((app.views[0].zoom - 2.5).abs() > 0.01);
            let log = |app: &PdfCraftApp| app.session.get(id).unwrap().form.iter().find(|f| f.name == "log").unwrap().value.join("");
            let ctx = egui::Context::default();
            app.script_tick(&ctx);
            let what = format!("{fill} actions before them, a frame of {time:?}");
            assert_eq!(app.session.page_actions_waiting(id), fill + 2 - first, "the first frame runs {first}: {what}");
            // Whether the first frame got as far as the zoom, and as far as the read.
            let (zoomed, read) = (first > fill, first > fill + 1);
            assert_eq!(app.views[0].zoom == 2.5, zoomed, "{what}");
            assert_eq!(log(&app), if read { "250" } else { "" }, "{what}");
            let mut frames = 1;
            while app.session.page_actions_waiting(id) > 0 {
                app.script_tick(&ctx);
                frames += 1;
                assert!(frames < 100);
            }
            assert_eq!(frames, (fill + 2).div_ceil(first), "{what}");
            assert_eq!((app.views[0].zoom, log(&app).as_str()), (2.5, "250"), "{what}");
        }
        FRAME_TIME.with(|t| t.set(None));
    }

    /// One page with a field `log` and one screen annotation for each of `scripts`, which is
    /// its page-open action.
    fn page_with_actions(scripts: &[&str]) -> Vec<u8> {
        let annots: String = (0..scripts.len()).map(|i| format!("{} 0 R ", 6 + i)).collect();
        let mut objs = vec![
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
            format!("<< /Type /Page /Parent 2 0 R /Annots [4 0 R {annots}] >>"),
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (log) /V () /Rect [20 250 180 270] /P 3 0 R /F 4 >>".into(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        ];
        objs.extend(
            scripts.iter().map(|js| format!("<< /Type /Annot /Subtype /Screen /Rect [0 0 1 1] /AA << /PO << /S /JavaScript /JS ({js}) >> >> >>")),
        );
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offsets {
            pdf.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
        pdf
    }

    /// One test at a time starts scripts that outlive a frame: each holds script workers a
    /// moment longer than its documents, and the workers of a process are capped for every
    /// test in it.
    fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        ONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The app as it runs (no frame waits for a page action or timer), with `bytes` open and
    /// its first frame's scripts started. With no wait at all, so that a script is never found
    /// done by the frame that started it and what a frame finds does not depend on the clock.
    ///
    /// The script workers of a process are capped, for every test running beside this one
    /// too: a first frame that found none free is taken again with a new app.
    fn app_that_draws_while_scripts_run(bytes: &[u8]) -> (PdfCraftApp, DocId, egui::Context) {
        for _ in 0..10_000 {
            let mut app = PdfCraftApp::new();
            app.session.set_automatic_scripts(true);
            app.session.set_live_script_wait(Some(std::time::Duration::ZERO));
            app.open_bytes("slow.pdf", None, bytes.to_vec()).unwrap();
            let id = app.active_ids().unwrap().1;
            let ctx = egui::Context::default();
            app.script_tick(&ctx);
            if !app.js_console.log.iter().any(|l| l.contains("worker limit reached")) {
                return (app, id, ctx);
            }
            drop(app);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("no script worker came free");
    }

    /// Frames until no page action runs or waits. The script worker is another thread: the
    /// frames wait for it, not for a time.
    fn frames_until_idle(app: &mut PdfCraftApp, id: DocId, ctx: &egui::Context) -> usize {
        for frames in 1..100_000 {
            app.script_tick(ctx);
            if !app.session.live_script_pending(id) && app.session.page_actions_waiting(id) == 0 {
                return frames;
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        panic!("the page's actions never came to an end");
    }

    const WAITS_THEN_ZOOMS: &str = "app.response\\('wait'\\); this.zoom = 250;";
    const READS_THE_ZOOM: &str = "getField\\('log'\\).value = String\\(this.zoom\\);";

    fn log(app: &PdfCraftApp, id: DocId) -> String {
        app.session.get(id).unwrap().form.iter().find(|f| f.name == "log").unwrap().value.join("")
    }

    /// The frame that starts a page action does not wait for it. Here the action waits at a
    /// prompt that only a later frame answers, so it cannot be done when its frame ends: the
    /// frame is back with the action still running, the action behind it has not started, and
    /// nothing it does shows yet. Once it is done its zoom is applied, and only then the next
    /// action runs, which reads that zoom. The frame ran the script itself and came back when
    /// the script did, after as long as ten seconds.
    #[test]
    fn a_frame_does_not_wait_for_a_page_action_and_the_next_action_waits_for_it() {
        let _one = one_at_a_time();
        let (mut app, id, ctx) = app_that_draws_while_scripts_run(&page_with_actions(&[WAITS_THEN_ZOOMS, READS_THE_ZOOM]));
        assert!(app.session.live_script_pending(id), "the action runs on while the frame is back");
        assert_eq!(app.session.page_actions_waiting(id), 1, "the one behind it waits");
        assert!((app.views[0].zoom - 2.5).abs() > 0.01);
        assert_eq!(log(&app, id), "");
        frames_until_idle(&mut app, id, &ctx);
        assert_eq!((app.views[0].zoom, log(&app, id).as_str()), (2.5, "250"), "in order, each applied before the next started");
        assert!(app.js_console.log.is_empty(), "{:?}", app.js_console.log);
    }

    /// What a page action did is dropped, and the console says so, when the reader changed the
    /// document while it ran: the edit stands whole, and the action's zoom is not done.
    #[test]
    fn a_page_action_the_reader_edited_past_is_skipped() {
        let _one = one_at_a_time();
        let (mut app, id, ctx) = app_that_draws_while_scripts_run(&page_with_actions(&[WAITS_THEN_ZOOMS]));
        assert!(app.session.live_script_pending(id));
        app.session.apply(id, Edit::SetFieldValue { name: "log".into(), value: pdfcraft_engine::FieldValue::Text("mine".into()) }).unwrap();
        frames_until_idle(&mut app, id, &ctx);
        assert!((app.views[0].zoom - 2.5).abs() > 0.01, "nothing the action asked for is done");
        assert_eq!(log(&app, id), "mine");
        assert!(app.js_console.log.iter().any(|l| l.contains("was skipped") && l.contains("the document changed")), "{:?}", app.js_console.log);
    }

    /// Closing the tab while a page action runs ends it with the document: later frames, and
    /// the next document, are not touched by it.
    #[test]
    fn closing_the_tab_ends_a_page_action_still_running() {
        let _one = one_at_a_time();
        let (mut app, id, ctx) = app_that_draws_while_scripts_run(&page_with_actions(&[WAITS_THEN_ZOOMS]));
        assert!(app.session.live_script_pending(id));
        app.close_tab(0);
        assert!(app.session.get(id).is_none() && !app.session.live_script_pending(id));
        app.script_tick(&ctx);
        app.open_bytes("next.pdf", None, page_with_actions(&[])).unwrap();
        let next = app.active_ids().unwrap().1;
        for _ in 0..3 {
            app.script_tick(&ctx);
        }
        assert_eq!(app.views[0].zoom, 1.0);
        assert!(!app.session.live_script_pending(next));
        assert!(app.js_console.log.is_empty(), "{:?}", app.js_console.log);
    }

    /// A page action that does not end in time (it asks more than the frames before the limit
    /// answer) is stopped ten seconds on, by the frames' own clock, and
    /// said in the console; every frame before that returns with it still running.
    #[test]
    fn a_page_action_that_never_ends_is_stopped_while_the_frames_go_on() {
        let _one = one_at_a_time();
        let (mut app, id, ctx) =
            app_that_draws_while_scripts_run(&page_with_actions(&["for \\(var i = 0; i < 100000; i++\\) app.response\\('more'\\);", READS_THE_ZOOM]));
        for seconds in [1.0, 5.0, 9.9] {
            let mut frame = ctx.run_ui(egui::RawInput { time: Some(seconds), ..Default::default() }, |_| {});
            frame.textures_delta.clear();
            app.script_tick(&ctx);
            assert!(app.session.live_script_pending(id) && app.js_console.log.is_empty(), "after {seconds} s: {:?}", app.js_console.log);
        }
        let mut frame = ctx.run_ui(egui::RawInput { time: Some(10.0), ..Default::default() }, |_| {});
        frame.textures_delta.clear();
        app.script_tick(&ctx);
        assert!(!app.session.live_script_pending(id));
        assert!(app.js_console.log.iter().any(|l| l.contains("did not complete within its limit")), "{:?}", app.js_console.log);
        assert_eq!(log(&app, id), "", "the action behind it is given up");
    }

    /// Split view of `bytes` with the second pane in front, whose page's first action is running.
    fn split_with_an_action_running(bytes: &[u8]) -> (PdfCraftApp, DocId, egui::Context) {
        for _ in 0..10_000 {
            let mut app = PdfCraftApp::new();
            app.session.set_automatic_scripts(true);
            app.session.set_live_script_wait(Some(std::time::Duration::ZERO));
            app.open_bytes("slow.pdf", None, bytes.to_vec()).unwrap();
            let id = app.active_ids().unwrap().1;
            app.split_tab(0, false);
            app.settle_panes();
            assert_eq!((app.views.len(), app.active), (2, Some(1)), "the second pane is in front");
            let ctx = egui::Context::default();
            app.script_tick(&ctx);
            if !app.js_console.log.iter().any(|l| l.contains("worker limit reached")) {
                assert!(app.session.live_script_pending(id));
                return (app, id, ctx);
            }
            drop(app);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("no script worker came free");
    }

    /// Bring the action running to its end outside a frame, as any step of the reader's does:
    /// undo, with nothing to undo.
    fn end_outside_a_frame(app: &mut PdfCraftApp, id: DocId) {
        for _ in 0..100_000 {
            assert!(app.session.undo(id).is_err());
            if !app.session.live_script_pending(id) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        panic!("the action never came to an end");
    }

    /// A page action that came to its end between two frames (the reader's undo waited for it)
    /// zooms the pane it was set off in, when the reader has clicked into the document's other
    /// pane by the next frame; with its pane closed it zooms none. Its pane was forgotten as
    /// soon as it was done, and the pane in front was zoomed.
    #[test]
    fn what_a_page_action_settled_between_frames_goes_to_its_own_pane() {
        let _one = one_at_a_time();
        let (mut app, id, ctx) = split_with_an_action_running(&page_with_actions(&[WAITS_THEN_ZOOMS]));
        let before = app.views[0].zoom;
        app.active = Some(0);
        end_outside_a_frame(&mut app, id);
        app.script_tick(&ctx);
        assert_eq!((app.views[0].zoom, app.views[1].zoom), (before, 2.5));
        app.script_tick(&ctx);
        assert!(app.page_action_panes.is_empty(), "nothing is kept once it is delivered");
        drop(app);

        let (mut app, id, ctx) = split_with_an_action_running(&page_with_actions(&[WAITS_THEN_ZOOMS]));
        app.close_tab(1);
        let before = app.views[0].zoom;
        end_outside_a_frame(&mut app, id);
        app.script_tick(&ctx);
        app.script_tick(&ctx);
        assert_eq!(app.views[0].zoom, before, "it goes with its pane");
        assert!(app.page_action_panes.is_empty());
    }

    /// The waiting actions of a page go with it when it is deleted. The page the other pane
    /// shows is a change of that pane, taken in the next frame: its open action zooms that
    /// pane, not the one the deleted page's actions belonged to.
    #[test]
    fn the_next_pages_actions_are_not_the_deleted_pages_panes() {
        let many: String = "app.beep\\(0\\);".into();
        let annots: String = (0..40).map(|i| format!("{} 0 R ", 5 + i)).collect();
        let mut objs = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 300] >>".into(),
            format!("<< /Type /Page /Parent 2 0 R /Annots [{annots}] >>"),
            "<< /Type /Page /Parent 2 0 R /AA << /O << /S /JavaScript /JS (this.zoom = 250;) >> >> >>".into(),
        ];
        objs.extend((0..40).map(|_| format!("<< /Type /Annot /Subtype /Screen /Rect [0 0 1 1] /AA << /PO << /S /JavaScript /JS ({many}) >> >> >>")));
        let mut pdf = b"%PDF-1.7\n".to_vec();
        for (i, o) in objs.iter().enumerate() {
            pdf.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        pdf.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\n%%EOF\n", objs.len() + 1).as_bytes());
        let mut app = PdfCraftApp::new();
        app.session.set_automatic_scripts(true);
        app.open_bytes("two.pdf", None, pdf).unwrap();
        let id = app.active_ids().unwrap().1;
        app.split_tab(0, false);
        app.settle_panes();
        let ctx = egui::Context::default();
        app.script_tick(&ctx);
        assert!(app.session.page_actions_waiting(id) > 0);
        app.active = Some(0);
        let second = app.views[1].zoom;
        app.session.apply(id, Edit::DeletePages { pages: vec![0] }).unwrap();
        let info = app.session.get(id).unwrap().info.clone();
        for view in &mut app.views {
            view.document_changed(&info);
            view.current = 0;
        }
        app.script_tick(&ctx);
        assert_eq!((app.views[0].zoom, app.views[1].zoom), (2.5, second), "the pane in front opened the page");
    }

    /// When the frame at `seconds` asks for the next one, after the frames a new context asks
    /// for by itself.
    fn next_frame(app: &mut PdfCraftApp, ctx: &egui::Context, seconds: f64) -> std::time::Duration {
        for _ in 0..4 {
            let mut frame = ctx.run_ui(egui::RawInput { time: Some(seconds), ..Default::default() }, |_| {});
            frame.textures_delta.clear();
        }
        let mut frame = ctx.run_ui(egui::RawInput { time: Some(seconds), ..Default::default() }, |ui| app.script_tick(&ui.ctx().clone()));
        frame.textures_delta.clear();
        frame.viewport_output.get(&egui::ViewportId::ROOT).map_or(std::time::Duration::MAX, |v| v.repaint_delay)
    }

    /// Two pages: the first sets an interval, the second's action never comes to an end (and one
    /// behind it waits).
    fn interval_then_endless() -> Vec<u8> {
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 300] >>".into(),
            "<< /Type /Page /Parent 2 0 R /AA << /O << /S /JavaScript /JS (app.setInterval\\('1', 20\\);) >> >> >>".into(),
            "<< /Type /Page /Parent 2 0 R /Annots [5 0 R] /AA << /O << /S /JavaScript /JS (for \\(var i = 0; i < 100000; i++\\) app.response\\('more'\\);) >> >> >>".into(),
            "<< /Type /Annot /Subtype /Screen /Rect [0 0 1 1] /AA << /PO << /S /JavaScript /JS (app.beep\\(0\\);) >> >> >>".into(),
        ];
        let mut pdf = b"%PDF-1.7\n".to_vec();
        for (i, o) in objs.iter().enumerate() {
            pdf.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        pdf.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\n%%EOF\n", objs.len() + 1).as_bytes());
        pdf
    }

    /// While a script is on the worker the next frame is asked for at the poll interval, also
    /// when a timer is long due and page actions wait: a due timer asked for a frame at once,
    /// in every frame, and the window was drawn at full speed until the script ended. Under a
    /// dialog and behind another tab it is the same, and with nothing running and no timer
    /// due no frame is asked for at all.
    #[test]
    fn frames_are_asked_for_at_the_poll_interval_while_a_script_runs() {
        let _one = one_at_a_time();
        let (mut app, id, ctx) = app_that_draws_while_scripts_run(&interval_then_endless());
        for _ in 0..100_000 {
            app.script_tick(&ctx);
            if !app.session.live_script_pending(id) && app.session.next_timer(id).is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        assert!(app.session.next_timer(id).is_some(), "the interval is set");
        // The reader turns the page, and its action starts.
        app.views[0].current = 1;
        for _ in 0..1_000 {
            app.script_tick(&ctx);
            if app.session.page_action_running(id) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        assert!(app.session.page_action_running(id));
        for seconds in [1.0, 2.0, 3.0] {
            let delay = next_frame(&mut app, &ctx, seconds);
            assert!(app.session.page_action_running(id) && app.session.next_timer(id).is_some_and(|at| at < seconds * 1000.0), "a timer is due");
            assert!(delay >= LIVE_SCRIPT_LOOK && delay < std::time::Duration::from_secs(1), "at {seconds} s: {delay:?}");
        }
        // Behind another tab it is looked after at the same pace.
        app.open_bytes("other.pdf", None, page_with_actions(&[])).unwrap();
        let delay = next_frame(&mut app, &ctx, 4.0);
        assert!(app.session.page_action_running(id), "it runs on behind the other tab");
        assert!(delay >= LIVE_SCRIPT_LOOK && delay < std::time::Duration::from_secs(1), "{delay:?}");
        // Stopped at its limit, with no timer of the tab in front: nothing is asked for.
        next_frame(&mut app, &ctx, 60.0);
        assert_eq!(next_frame(&mut app, &ctx, 60.0), std::time::Duration::MAX, "nothing runs and nothing is due");
    }

    /// A button's script that is still running holds the page's waiting actions, and no frame is
    /// asked for at once meanwhile: each frame did, for the actions it could not run.
    #[test]
    fn waiting_page_actions_ask_for_no_frame_at_once_while_a_buttons_script_runs() {
        let _one = one_at_a_time();
        let (mut app, id, ctx) = page_actions_waiting_for_the_second_pane();
        app.start_ui_script(ScriptPane::Document, id, "app.response({cQuestion:'Wait'});", None, None);
        assert!(app.script_pending.is_some(), "{:?}", app.toast);
        let delay = next_frame(&mut app, &ctx, 1.0);
        assert!(app.session.page_actions_waiting(id) > 0);
        assert!(delay >= LIVE_SCRIPT_LOOK && delay < std::time::Duration::from_secs(1), "{delay:?}");
    }

    /// A page action that asks something while its tab is behind another comes to its end there
    /// (cancelled), and what it did is done when its tab is looked at again, however late: it
    /// hung at its question, and was stopped for having taken too long.
    #[test]
    fn a_page_action_behind_another_tab_ends_and_is_applied_when_the_tab_comes_back() {
        let _one = one_at_a_time();
        let (mut app, id, ctx) = app_that_draws_while_scripts_run(&page_with_actions(&[WAITS_THEN_ZOOMS, READS_THE_ZOOM]));
        app.open_bytes("other.pdf", None, page_with_actions(&[])).unwrap();
        let other = app.views[1].zoom;
        for frame in 0..100_000 {
            app.script_tick(&ctx);
            if frame > 3 && !app.session.tend_live_scripts(0.0) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        assert!(app.session.live_script_pending(id) && log(&app, id).is_empty(), "nothing is applied behind another tab");
        app.active = Some(0);
        let mut frame = ctx.run_ui(egui::RawInput { time: Some(60.0), ..Default::default() }, |_| {});
        frame.textures_delta.clear();
        frames_until_idle(&mut app, id, &ctx);
        assert_eq!((app.views[0].zoom, log(&app, id).as_str(), app.views[1].zoom), (2.5, "250", other));
        assert!(app.js_console.log.is_empty(), "{:?}", app.js_console.log);
    }

    #[test]
    fn date_language_names_fall_back_when_the_native_name_cannot_be_drawn() {
        if !crate::i18n::needs_catalogs() {
            return;
        }
        let date_language = |code: &str| pdfcraft_engine::dates::DATE_LANGUAGES.iter().find(|l| l.code == code).expect("date language");
        let hindi = date_language("hi");
        assert_eq!(date_language_picker_name(hindi, |_| true), hindi.name, "the native name is kept when it can be drawn");
        assert_eq!(date_language_picker_name(hindi, |_| false), "Hindi", "no Devanagari face: show the English name");
        let chinese = date_language("zh-hans");
        assert_eq!(date_language_picker_name(chinese, |_| false), "Simplified Chinese");
        for language in &pdfcraft_engine::dates::DATE_LANGUAGES {
            assert!(!date_language_picker_name(language, |_| false).is_empty(), "{}", language.code);
        }
    }
}
