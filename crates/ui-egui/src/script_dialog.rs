//! Script prompts suspend the document worker, never the egui event loop.
use crate::PdfCraftApp;
use crate::script_pane::ScriptPane;
use pdfcraft_engine::{
    DocId,
    js::{InteractiveEvent, JsOutput, MenuItem, PendingScript, Prompt},
};
use std::sync::mpsc::{Sender, TryRecvError};
use std::time::{Duration, Instant};

pub(crate) struct Pending {
    run: PendingScript,
    prompt: Option<(Prompt, Sender<Option<String>>)>,
    text: String,
    focus: bool,
    started: Instant,
    zoom: f32,
    page: usize,
    /// The view whose zoom and page those are, by its key ([`crate::DocView::view_key`]): the
    /// pane the script was started in. A tab can close or move while the script waits at a
    /// question, so its index would name another pane by the time the script is done.
    view: u64,
    serial: u32,
}
impl Pending {
    /// Whether this invocation is waiting for an explicit user reply rather than worker execution.
    pub(crate) fn has_prompt(&self) -> bool {
        self.prompt.is_some()
    }
}

/// Draw the bounded menu tree and return only the selected enabled leaf value.
fn menu(ui: &mut egui::Ui, items: &[MenuItem], answer: &mut Option<String>) {
    for item in items {
        if item.name == "-" {
            ui.separator();
            continue;
        }
        ui.add_enabled_ui(item.enabled, |ui| {
            if item.children.is_empty() {
                if ui.selectable_label(item.marked, &item.name).clicked() {
                    *answer = Some(item.value.clone());
                }
            } else {
                egui::CollapsingHeader::new(&item.name).show(ui, |ui| menu(ui, &item.children, answer));
            }
        });
    }
}
/// Consume the current prompt before replying so two UI events cannot resume it twice.
fn reply_to_prompt(ctx: &egui::Context, pending: &mut Pending, answer: Option<String>, cancel: bool) {
    if let Some((prompt, reply)) = pending.prompt.take() {
        let answer = if cancel {
            match prompt {
                Prompt::Alert(m) => Some(
                    match m.buttons {
                        pdfcraft_engine::js::MessageButtons::Ok => "1",
                        pdfcraft_engine::js::MessageButtons::YesNo => "3",
                        _ => "2",
                    }
                    .into(),
                ),
                _ => None,
            }
        } else {
            answer
        };
        let _ = reply.send(answer);
    }
    pending.started = Instant::now();
    ctx.request_repaint();
}

impl PdfCraftApp {
    /// Start one explicit button interaction with captured document/view state and leave egui responsive.
    /// `pane` is the pane it was clicked in, whose zoom, page and field highlight the script reads.
    pub(crate) fn start_ui_script(&mut self, pane: ScriptPane, id: DocId, script: &str, field: Option<&str>, identity: Option<u64>) {
        self.start_script_with(pane, id, |s| s.start_javascript_target(id, script, field, identity));
    }
    /// Start link `index` on page `page`'s JavaScript action (0-based) as a button's runs: its
    /// menus and questions are asked without blocking the window (#2081).
    pub(crate) fn start_link_script(&mut self, pane: ScriptPane, id: DocId, page: usize, index: usize) {
        self.start_script_with(pane, id, |s| s.start_link_javascript(id, page, index));
    }
    fn start_script_with(
        &mut self,
        pane: ScriptPane,
        id: DocId,
        start: impl FnOnce(&mut pdfcraft_engine::Session) -> Result<PendingScript, pdfcraft_engine::EditError>,
    ) {
        if self.script_pending.is_some() {
            self.notify("Another form script is active; this click was not run");
            return;
        }
        // The pane the run belongs to from here on: the one it was started in, or for a run
        // that names none, the document's pane in front now.
        let Some(view) = self.script_document_view(id, pane).and_then(|v| self.views.get(v.index())) else { return };
        let (zoom, page, key) = (view.zoom, view.current, view.view_key());
        self.script_view(id, ScriptPane::View(key));
        match start(&mut self.session) {
            Ok(run) => {
                self.script_pending =
                    Some(Pending { run, prompt: None, text: String::new(), focus: false, started: Instant::now(), zoom, page, view: key, serial: 0 })
            }
            Err(e) => self.notify(e.to_string()),
        }
    }
    /// Receive worker prompts/results and invalidate stale or timed-out interactions before applying their edits.
    pub(crate) fn poll_script_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut pending) = self.script_pending.take() else { return };
        let current = (self.active_ids().is_some_and(|(_, id)| id == pending.run.id)
            || self.compare.as_ref().is_some_and(|c| {
                c.side_by_side
                    && (c.old == pending.run.id || c.new == pending.run.id)
                    && self.active_ids().is_some_and(|(_, active)| active == c.old || active == c.new)
            }))
            && self.session.script_pending_current(&pending.run)
            // The pane it runs for is where it was (its page and zoom are what the script read).
            // A pane that closed has no say: the document is still open in another, the run goes
            // on for it, and what it asks of its pane is dropped when it is done.
            && self
                .script_pane(pending.run.id, ScriptPane::View(pending.view))
                .and_then(|v| self.views.get(v.index()))
                .is_none_or(|v| v.zoom == pending.zoom && v.current == pending.page);
        if !current {
            self.session.discard_javascript(&pending.run);
            return;
        }
        if (pending.prompt.is_none() && pending.started.elapsed() > Duration::from_secs(10))
            || (pending.prompt.is_some() && pending.started.elapsed() > Duration::from_secs(300))
        {
            self.session.timeout_javascript(pending.run);
            self.notify("The form script timed out; its result was discarded");
            return;
        }
        if pending.prompt.is_none() {
            match pending.run.receiver.try_recv() {
                Ok(InteractiveEvent::Prompt(prompt, reply)) => {
                    pending.text = match &prompt {
                        Prompt::Text { default, .. } => default.clone(),
                        _ => String::new(),
                    };
                    pending.serial = pending.serial.saturating_add(1);
                    pending.focus = true;
                    pending.started = Instant::now();
                    pending.prompt = Some((prompt, reply));
                }
                Ok(InteractiveEvent::Complete(out)) => {
                    let (id, from) = (pending.run.id, ScriptPane::View(pending.view));
                    match self.session.finish_javascript(pending.run, out) {
                        Ok(out) => {
                            self.script_ran(id, from, true, &[]);
                            self.handle_js_from(
                                from,
                                id,
                                JsOutput {
                                    alerts: Vec::new(),
                                    console: out.console,
                                    requests: out.requests,
                                    errors: out.error.into_iter().chain(out.doc_errors).collect(),
                                    doc_errors: Vec::new(),
                                },
                            );
                        }
                        Err(e) => self.notify(e.to_string()),
                    }
                    return;
                }
                Err(TryRecvError::Disconnected) => {
                    self.session.discard_javascript(&pending.run);
                    self.notify("The form script stopped unexpectedly");
                    return;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        // Input events wake egui immediately; idle prompts only need a coarse timeout check.
        ctx.request_repaint_after(if pending.has_prompt() { Duration::from_secs(1) } else { Duration::from_millis(16) });
        self.script_pending = Some(pending);
    }
    /// Display the current typed prompt and send one answer/cancellation without replaying script side effects.
    pub(crate) fn show_script_dialog(&mut self, ctx: &egui::Context) {
        self.show_script_dialog_with_menu(ctx, |_, _, _| None);
    }

    /// Let an alternative renderer own a menu until it returns a selection or cancellation.
    /// Returning `None` uses the built-in modal; the renderer never receives the reply sender.
    pub fn show_script_dialog_with_menu(
        &mut self,
        ctx: &egui::Context,
        render_menu: impl FnOnce(&egui::Context, DocId, &[MenuItem]) -> Option<std::task::Poll<Option<String>>>,
    ) {
        let Some(pending) = self.script_pending.as_mut() else { return };
        let Some((prompt, _)) = pending.prompt.as_ref() else { return };
        let Some(doc) = self.session.get(pending.run.id) else { return };
        if let Prompt::Menu(items) = prompt
            && let Some(reply) = render_menu(ctx, pending.run.id, items)
        {
            if let std::task::Poll::Ready(answer) = reply {
                let cancel = answer.is_none();
                reply_to_prompt(ctx, pending, answer, cancel);
            }
            return;
        }
        // Keep the filename in a separate, single-line label. It is document data too.
        let document_name: String = doc
            .name
            .chars()
            .filter(|c| !c.is_control() && !matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
            .take(160)
            .collect();
        let mut answer = None;
        let mut cancel = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let prompt_modal = crate::widgets::modal(ctx, ("document-script-prompt", pending.run.id.0, pending.serial));
        // A different dialog may have been opened after this prompt. Drawing last alone
        // does not reorder retained egui areas, so explicitly retain modal input priority.
        ctx.move_to_top(prompt_modal.area.layer());
        let modal = prompt_modal.show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading(tl!("This document's script is asking"));
            ui.add(egui::Label::new(crate::i18n::fmt(tl!("Document: {name}"), &[("name", &document_name)])).truncate());
            ui.separator();
            match prompt {
                Prompt::Menu(items) => {
                    egui::ScrollArea::vertical().max_height(400.0).show(ui, |ui| menu(ui, items, &mut answer));
                }
                Prompt::Text { title, question, password, label, .. } => {
                    if *password {
                        ui.label(tl!("This request comes from the document, not PdfCraft. Only enter a password if you trust this document."));
                    }
                    if !title.is_empty() {
                        ui.label(title);
                    }
                    ui.label(question);
                    if !label.is_empty() {
                        ui.label(label);
                    }
                    let field = ui.add(egui::TextEdit::singleline(&mut pending.text).password(*password).char_limit(4096));
                    if pending.focus {
                        field.request_focus();
                        pending.focus = false;
                    }
                    if ui.add_enabled(pending.text.len() <= 4096, egui::Button::new(tl!("OK"))).clicked() {
                        answer = Some(pending.text.clone());
                    }
                }
                Prompt::Alert(message) => {
                    if let Some(title) = &message.title {
                        ui.label(title);
                    }
                    ui.label(&message.text);
                    use pdfcraft_engine::js::MessageButtons as B;
                    ui.horizontal(|ui| match message.buttons {
                        B::Ok | B::OkCancel => {
                            if ui.button(tl!("OK")).clicked() {
                                answer = Some("1".into());
                            }
                        }
                        B::YesNo | B::YesNoCancel => {
                            if ui.button(tl!("Yes")).clicked() {
                                answer = Some("4".into());
                            }
                            if ui.button(tl!("No")).clicked() {
                                answer = Some("3".into());
                            }
                        }
                    });
                }
            }
            if ui.button(tl!("Cancel")).clicked() {
                cancel = true;
            }
        });
        cancel |= answer.is_none() && modal.should_close();
        if answer.is_some() || cancel {
            reply_to_prompt(ctx, pending, answer, cancel);
        }
    }
}

#[cfg(test)]
mod review_tests {
    use super::*;
    /// The central shortcut/page-input gate must see a real pending script prompt.
    #[test]
    fn a_script_prompt_blocks_document_input_until_answered() {
        let mut app = PdfCraftApp::new();
        let bytes = app.session.create_blank(200.0, 300.0, 1).unwrap();
        app.open_bytes("synthetic.pdf", None, bytes.to_vec()).unwrap();
        let id = app.active_ids().unwrap().1;
        app.start_ui_script(ScriptPane::Document, id, "app.response({cQuestion:'Wait'});", None, None);
        let ctx = egui::Context::default();
        for _ in 0..300 {
            app.poll_script_dialog(&ctx);
            if app.script_pending.as_ref().is_some_and(|p| p.prompt.is_some()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.script_pending.as_ref().unwrap().prompt.is_some());
        assert!(app.modal_open(), "an unanswered script prompt must block document input");
        let (_, reply) = app.script_pending.as_mut().unwrap().prompt.take().unwrap();
        reply.send(None).unwrap();
        for _ in 0..300 {
            app.poll_script_dialog(&ctx);
            if app.script_pending.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.script_pending.is_none());
        assert!(!app.modal_open());
    }
}

#[cfg(test)]
mod review13_ui_tests {
    use super::*;
    /// Create a native app with a visible synthetic blank document and no renderer.
    fn app() -> (PdfCraftApp, DocId) {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        let bytes = app.session.create_blank(200.0, 300.0, 2).unwrap();
        app.open_bytes("synthetic.pdf", None, bytes.to_vec()).unwrap();
        let id = app.active_ids().unwrap().1;
        (app, id)
    }
    /// Refused clicks and execution/prompt timeouts are visible, while stale runs stay silent.
    #[test]
    fn busy_and_timeout_notices_do_not_claim_worker_termination() {
        let ctx = egui::Context::default();
        for (timeout, prompt) in [(true, false), (true, true), (false, false)] {
            let (mut app, id) = app();
            app.start_ui_script(ScriptPane::Document, id, "app.response({cQuestion:'Wait'});", None, None);
            app.start_ui_script(ScriptPane::Document, id, "var shouldNotRun=1;", None, None);
            assert!(app.toast.as_ref().unwrap().0.contains("not run"));
            app.toast = None;
            if prompt {
                let deadline = Instant::now() + Duration::from_secs(5);
                while app.script_pending.as_ref().unwrap().prompt.is_none() && Instant::now() < deadline {
                    app.poll_script_dialog(&ctx);
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert!(app.script_pending.as_ref().unwrap().prompt.is_some());
            }
            if timeout {
                app.script_pending.as_mut().unwrap().started = Instant::now() - Duration::from_secs(if prompt { 301 } else { 11 });
            } else {
                app.views.iter_mut().find(|v| v.id == id).unwrap().zoom += 1.0;
            }
            app.poll_script_dialog(&ctx);
            assert!(app.script_pending.is_none());
            if timeout {
                assert_eq!(app.toast.as_ref().unwrap().0, "The form script timed out; its result was discarded");
            } else {
                assert!(app.toast.is_none());
            }
        }
    }
    /// Comparison completion preserves globals and sends Save As/Print to its source document.
    #[test]
    fn non_active_comparison_document_completes_native_script() {
        for request in ["", "app.execMenuItem('SaveAs');", "print();"] {
            let (mut app, old) = app();
            app.views.iter_mut().find(|v| v.id == old).unwrap().current = 1;
            let bytes = app.session.create_blank(200.0, 300.0, 1).unwrap();
            app.open_bytes("new.pdf", None, bytes.to_vec()).unwrap();
            let new = app.active_ids().unwrap().1;
            assert_ne!(new, old);
            let new_before = app.session.save_bytes(new).unwrap();
            app.compare_old = Some(old);
            app.run_compare();
            assert!(app.compare.as_ref().unwrap().side_by_side);
            let dir = std::env::temp_dir().join(format!(
                "pdfcraft-comparison-request-{}-{}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
            ));
            std::fs::create_dir(&dir).unwrap();
            let saved = dir.join("source.pdf");
            app.save_override = Some(saved.to_string_lossy().into_owned());
            app.printer_source = Some(std::sync::Arc::new(Vec::new));
            app.start_ui_script(ScriptPane::Document, old, &format!("var comparisonKept=42;{request}"), None, None);
            let ctx = egui::Context::default();
            let deadline = Instant::now() + Duration::from_secs(12);
            while app.script_pending.is_some() && Instant::now() < deadline {
                app.poll_script_dialog(&ctx);
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(app.script_pending.is_none());
            assert_eq!(app.session.run_javascript(old, "comparisonKept", None).unwrap().result.as_deref(), Some("42"));
            assert_eq!(app.session.save_bytes(new).unwrap(), new_before);
            assert!(app.session.get(new).unwrap().path.is_none());
            if request.contains("SaveAs") {
                assert_eq!(app.active_ids().unwrap().1, new, "Save As need not change the comparison tab");
                assert_eq!(app.session.get(old).unwrap().path.as_deref(), saved.to_str());
                let mut reopened = pdfcraft_engine::Session::new();
                let id = reopened.open("saved.pdf", None, std::sync::Arc::new(std::fs::read(&saved).unwrap()), None).unwrap();
                assert_eq!(reopened.get(id).unwrap().info.pages.len(), 2, "the saved file is the two-page source, not the one-page active file");
            } else if request == "print();" {
                assert_eq!(app.active_ids().unwrap().1, old, "Print must retain its source as the active document");
                assert!(matches!(app.dialog, Some(crate::Dialog::Print)));
                assert_eq!(app.print_draft.current_page, 1);
                assert!(!saved.exists());
            } else {
                assert_eq!(app.active_ids().unwrap().1, new);
                assert!(!saved.exists());
            }
            drop(app);
            if saved.exists() {
                std::fs::remove_file(saved).unwrap();
            }
            std::fs::remove_dir(dir).unwrap();
        }
    }
    /// Script focus reveals the requested field page before opening its editor.
    #[test]
    fn script_focus_reveals_an_offscreen_widget() {
        let (mut app, id) = app();
        app.session
            .apply(
                id,
                pdfcraft_engine::Edit::AddField {
                    page: 1,
                    rect: [20.0, 20.0, 120.0, 40.0],
                    kind: pdfcraft_engine::NewField::Text { multiline: false },
                    name: Some("later".into()),
                },
            )
            .unwrap();
        app.handle_js(id, JsOutput { requests: vec![pdfcraft_engine::js::Request::Focus("later".into())], ..Default::default() });
        let view = app.views.iter().find(|v| v.id == id).unwrap();
        assert_eq!(view.current, 1);
        assert_eq!(view.forms.focus.as_ref().unwrap().name, "later");
    }
}

#[cfg(test)]
mod link_script_tests {
    use super::*;

    /// A PDF of `objs`, numbered from 1, the first its catalog.
    fn pdf_of(objs: &[String]) -> Vec<u8> {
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

    /// A one-page PDF whose only annotation is a link running `script`, and a field `log`.
    fn linked(script: &str) -> Vec<u8> {
        pdf_of(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
            "<< /Type /Page /Parent 2 0 R /Annots [6 0 R 4 0 R] >>".into(),
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (log) /V () /Rect [20 250 180 270] /P 3 0 R /F 4 >>".into(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
            format!("<< /Type /Annot /Subtype /Link /Rect [20 20 180 60] /Border [0 0 0] /A << /S /JavaScript /JS ({script}) >> >>"),
        ])
    }

    /// One visible page and a hidden page template named `More`, which a script can add a
    /// page from.
    fn with_a_template() -> Vec<u8> {
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R /Names << /Templates 6 0 R >> >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
            "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F1 8 0 R >> >> >>",
            "<< /Length 40 >>\nstream\nBT /F1 12 Tf 20 20 Td (Visible) Tj ET\nendstream",
            "<< /Type /Template /Contents 7 0 R /Resources << /Font << /F1 8 0 R >> >> >>",
            "<< /Names [(More) 5 0 R] >>",
            "<< /Length 41 >>\nstream\nBT /F1 12 Tf 20 20 Td (Template) Tj ET\nendstream",
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        ];
        pdf_of(&objs.map(String::from))
    }

    /// Run `script` as a button's in tab `from` and wait for it to finish.
    fn run_in(app: &mut PdfCraftApp, from: usize, id: DocId, script: &str) {
        app.start_ui_script(app.script_pane_of(from), id, script, None, None);
        let ctx = egui::Context::default();
        for _ in 0..400 {
            app.poll_script_dialog(&ctx);
            if app.script_pending.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.script_pending.is_none());
    }

    /// A button's script in the second pane of split view adds a page from a template. Its own
    /// pane has the new page at once, the other pane catches up too, and the next script there
    /// can go to the page. The document's first pane was refreshed instead, and the script's
    /// (the pane in front, which the per-frame catch-up takes to be up to date) kept the old
    /// page count and refused the new page.
    #[test]
    fn a_script_adding_a_page_refreshes_the_pane_it_ran_in() {
        let mut app = PdfCraftApp::new();
        app.open_bytes("template.pdf", None, with_a_template()).unwrap();
        let id = app.active_ids().unwrap().1;
        app.split_tab(0, false);
        app.settle_panes();
        assert_eq!((app.views.len(), app.active), (2, Some(1)), "the second pane is in front");
        assert_eq!((app.views[0].page_count(), app.views[1].page_count()), (1, 1));
        run_in(&mut app, 1, id, "this.getTemplate('More').spawn({nPage: 1, bRename: false, bOverlay: false});");
        assert_eq!(app.session.get(id).unwrap().info.pages.len(), 2, "the script added a page");
        assert_eq!(app.views[1].page_count(), 2, "the script's pane has the page as soon as the script is done");
        // The next frame's catch-up, as before anything is drawn.
        app.settle_panes();
        assert_eq!((app.views[0].page_count(), app.views[1].page_count()), (2, 2), "both panes have it");
        run_in(&mut app, 1, id, "this.pageNum = 1;");
        assert_eq!((app.views[1].current, app.views[0].current), (1, 0), "the script's pane goes to the new page, the other stays");
    }

    /// A script turning field highlighting on or off (`app.runtimeHighlight`) does so in the
    /// pane it ran in, which is the pane whose setting it reads: the next script there reads
    /// what the last one set. It changed the document's first pane, so in the second pane of
    /// split view the script's own pane kept its setting and read the old value back.
    #[test]
    fn a_script_sets_field_highlighting_in_the_pane_it_ran_in() {
        let mut app = PdfCraftApp::new();
        app.open_bytes("split.pdf", None, linked("")).unwrap();
        let id = app.active_ids().unwrap().1;
        app.split_tab(0, false);
        app.settle_panes();
        assert_eq!((app.views.len(), app.active), (2, Some(1)), "the second pane is in front");
        let was = app.views[1].highlight_fields;
        assert_eq!(app.views[0].highlight_fields, was);
        run_in(&mut app, 1, id, &format!("app.runtimeHighlight = {};", !was));
        assert_eq!(app.views[1].highlight_fields, !was, "the pane the script ran in");
        assert_eq!(app.views[0].highlight_fields, was, "the other pane keeps its own");
        assert_eq!(app.view_defaults.highlight_fields, !was, "and documents opened next start with it, as before");
        run_in(&mut app, 1, id, "getField('log').value = String(app.runtimeHighlight);");
        let log = app.session.get(id).unwrap().form.iter().find(|f| f.name == "log").unwrap().value.clone();
        assert_eq!(log, [(!was).to_string()], "the next script in that pane reads what was set");
    }

    /// Two text fields: `a`, and `log`, which is calculated as the zoom its script reads.
    fn calculated_zoom() -> Vec<u8> {
        pdf_of(
            &[
                "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 6 0 R] /CO [6 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> >>",
                "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
                "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 6 0 R] >>",
                "<< /Type /Annot /Subtype /Widget /FT /Tx /T (a) /V () /Rect [20 250 180 270] /P 3 0 R /F 4 >>",
                "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
                "<< /Type /Annot /Subtype /Widget /FT /Tx /T (log) /V () /Rect [20 200 180 220] /P 3 0 R /F 4 /AA << /C << /S /JavaScript /JS (event.value = String\\(this.zoom\\);) >> >> >>",
            ]
            .map(String::from),
        )
    }

    /// The scripts an edit sets off (a calculation here) read the pane the edit was made in.
    /// They read what the frame's start had told the script engine, which was the pane in
    /// front then: an edit in the pane just clicked into read the other pane's zoom.
    #[test]
    fn an_edits_scripts_read_the_pane_the_edit_was_made_in() {
        let mut app = PdfCraftApp::new();
        app.open_bytes("calc.pdf", None, calculated_zoom()).unwrap();
        let id = app.active_ids().unwrap().1;
        app.split_tab(0, false);
        app.settle_panes();
        assert_eq!((app.views.len(), app.active), (2, Some(1)), "the second pane is in front");
        app.views[0].zoom = 1.0;
        app.views[1].zoom = 2.0;
        // A frame begins with the second pane in front; then the first is clicked into and a
        // field there is filled in.
        app.script_tick(&egui::Context::default());
        app.active = Some(0);
        assert!(app.apply_edit(pdfcraft_engine::Edit::SetFieldValue { name: "a".into(), value: pdfcraft_engine::FieldValue::Text("x".into()) }));
        let log = app.session.get(id).unwrap().form.iter().find(|f| f.name == "log").unwrap().value.clone();
        assert_eq!(log, ["100"], "the calculation reads the zoom of the pane the edit was made in");
    }

    /// Clicking a JavaScript link runs its action without blocking: its popup menu is the
    /// window's prompt, the answer resumes it, and its field change and openDoc consent apply.
    #[test]
    fn a_javascript_link_asks_its_menu_and_applies_its_result() {
        // An absolute path on this system (the document has no folder): on Windows, Acrobat's
        // `/C/…` form, which reads as `C:/…`.
        let path = if cfg!(windows) { "/C/abs/other.pdf" } else { "/abs/other.pdf" };
        let script = format!("getField\\('log'\\).value = app.popUpMenuEx\\({{cName:'A', cReturn:'a'}}\\) + event.type; app.openDoc\\('{path}'\\);");
        let mut app = PdfCraftApp::new();
        app.open_bytes("link.pdf", None, linked(&script)).unwrap();
        let id = app.active_ids().unwrap().1;
        app.run_link_script(id, 0, 0);
        let ctx = egui::Context::default();
        for _ in 0..400 {
            app.poll_script_dialog(&ctx);
            if app.script_pending.as_ref().is_some_and(|p| p.prompt.is_some()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let (prompt, reply) = app.script_pending.as_mut().unwrap().prompt.take().unwrap();
        assert!(matches!(&prompt, Prompt::Menu(items) if items.len() == 1 && items[0].value == "a"), "{prompt:?}");
        reply.send(Some("a".into())).unwrap();
        for _ in 0..400 {
            app.poll_script_dialog(&ctx);
            if app.script_pending.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.script_pending.is_none());
        let log = app.session.get(id).unwrap().form.iter().find(|f| f.name == "log").unwrap().value.clone();
        assert_eq!(log, ["aLink"]);
        assert!(app.pending_remote_link.as_ref().is_some_and(|p| p.path.ends_with("other.pdf")), "openDoc waits for consent");
    }

    /// One document in both panes of split view, a script started in the second and waiting at
    /// its question. Returns the app, the document, and the keys of the script's pane and of
    /// the other one.
    fn asking_in_the_second_pane(script: &str) -> (PdfCraftApp, DocId, u64, u64) {
        let mut app = PdfCraftApp::new();
        app.open_bytes("split.pdf", None, linked("")).unwrap();
        let id = app.active_ids().unwrap().1;
        app.split_tab(0, false);
        assert_eq!((app.views.len(), app.active), (2, Some(1)), "the second pane is in front");
        let (source, other) = (app.views[1].view_key(), app.views[0].view_key());
        app.start_ui_script(app.script_pane_of(1), id, script, None, None);
        let ctx = egui::Context::default();
        for _ in 0..400 {
            app.poll_script_dialog(&ctx);
            if app.script_pending.as_ref().is_some_and(|p| p.prompt.is_some()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.script_pending.as_ref().is_some_and(|p| p.prompt.is_some()), "the script asks its question");
        (app, id, source, other)
    }

    fn answer_and_finish(app: &mut PdfCraftApp) {
        let (_, reply) = app.script_pending.as_mut().unwrap().prompt.take().unwrap();
        reply.send(Some("yes".into())).unwrap();
        let ctx = egui::Context::default();
        for _ in 0..400 {
            app.poll_script_dialog(&ctx);
            if app.script_pending.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.script_pending.is_none());
    }

    fn zoom_of(app: &PdfCraftApp, key: u64) -> f32 {
        app.views.iter().find(|v| v.view_key() == key).unwrap().zoom
    }

    /// A tab moved while a script waits at its question: what the script asks of the viewer
    /// is still done in the pane it was started in. The run remembered that pane by its place
    /// among the tabs, which was another pane of the document after the move.
    #[test]
    fn a_tab_moved_while_a_script_asks_leaves_its_result_with_its_pane() {
        let (mut app, _, source, other) = asking_in_the_second_pane("app.response({cQuestion:'Wait'}); this.zoom = 250;");
        let before = zoom_of(&app, other);
        assert!((before - 2.5).abs() > 0.01);
        // The script's tab is dragged in front of the other one, and stays the tab in front.
        app.views.swap(0, 1);
        app.active = Some(0);
        answer_and_finish(&mut app);
        assert_eq!(zoom_of(&app, source), 2.5, "the pane the script ran in");
        assert_eq!(zoom_of(&app, other), before, "the other pane is as the reader left it");
    }

    /// The script's pane closed while it waits at its question: what it changed in the document
    /// is kept, and what it asks of its pane goes with the pane. It was done in the document's
    /// other pane instead.
    #[test]
    fn a_pane_closed_while_a_script_asks_takes_its_view_requests_with_it() {
        let (mut app, id, source, other) =
            asking_in_the_second_pane("app.response({cQuestion:'Wait'}); getField('log').value = 'ran'; this.zoom = 250;");
        let before = zoom_of(&app, other);
        // Split view ends by closing the script's pane: the document's other tab comes forward.
        let at = app.views.iter().position(|v| v.view_key() == source).unwrap();
        app.views.remove(at);
        app.active = Some(0);
        answer_and_finish(&mut app);
        let log = app.session.get(id).unwrap().form.iter().find(|f| f.name == "log").unwrap().value.clone();
        assert_eq!(log, ["ran"], "the document keeps what the script changed");
        assert_eq!(zoom_of(&app, other), before, "the other pane is not zoomed for a pane that is gone");
    }
}
