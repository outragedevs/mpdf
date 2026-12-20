use super::hooks::OsEvent;
use super::state::{
    Dialog, DocumentCopyJob, GridFile, LeftPanel, LinkOrigin, Mode, NumberDraft, PasswordPrompt, PendingLink, PropsTab, QuickTool, RecentFile,
    RightPanel, UnlockPrompt,
};
use super::state::{OpenOutcome, OpenRequest, PendingRemoteLink};
use super::*;

mod clipboard;
mod commands;
mod control;
mod files;
pub use files::HandoffOpenError;
pub(crate) mod frame;
mod input;
mod keys;
mod links;
mod prefs;
mod window;

pub(crate) use clipboard::{ObjectClipMark, copy_refused, print_refused};
pub(crate) use files::same_file;
use frame::migrate_panel_state;
pub(crate) use keys::EscapeWork;
pub(crate) use prefs::{MAX_AUTHOR_CHARS, date_text_for_pdf};

impl Default for PdfCraftApp {
    fn default() -> Self {
        Self::new()
    }
}

impl PdfCraftApp {
    /// Whichever way another tab came to the front, it shows instead of the expanded All tools view.
    /// Before the bars (Klassisch draws a document's toolbar only when its pages show) and again
    /// after the tab strip, which may have brought another tab to the front.
    fn drop_stale_all_tools(&mut self) {
        if self.all_tools_full && self.all_tools_tab != self.shown_tab() {
            self.all_tools_full = false;
        }
    }
}

impl PdfCraftApp {
    /// The window's title from the active document (#3640). Done in `logic` too, which also runs
    /// while the window is hidden.
    fn sync_titles(&mut self, ctx: &egui::Context) {
        // The window shows the active document's name (or title, if it asks for that), with •
        // while it has unsaved changes, as the other Craft apps write it (#3640). Unsaved means
        // what closing would ask about, so a draft not yet applied counts too.
        // In split view it names the main pane's document, whichever tab of it holds the work.
        let front = self.pane_front(panes::Place::Main);
        let dirty = front.and_then(|i| self.views.get(i)).is_some_and(|front| {
            self.document_has_unsaved_work(front.id) || self.views.iter().any(|v| v.id == front.id && !v.loose_texts().is_empty())
        });
        let mark = if dirty { " •" } else { "" };
        let titled = |name: Option<String>| {
            name.or_else(|| self.combine_showing().then(|| tl!("Combine files").to_owned()))
                .map_or_else(|| crate::i18n::product_name().to_owned(), |name| format!("{name}{mark} — {}", crate::i18n::product_name()))
        };
        let title = titled(front.and_then(|i| crate::canvas::tab_label(self, i)));
        // The window's title is what tells which file opened, so it
        // names the file even when the document asks to show its own title.
        let page_title = titled(front.and_then(|i| self.views.get(i)).and_then(|v| self.session.get(v.id)).map(|d| d.name.clone()));
        if title != self.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }
        if page_title != self.page_title {
            // eframe's web runner ignores Title: set the page's own.
            self.page_title = page_title;
        }
    }

    /// Construct default session, panels, theme and control state with no active property-edit session.
    pub fn new() -> Self {
        Self {
            panes: Default::default(),
            session: Session::new(),
            status_captions_lang: None,
            views: Vec::new(),
            closed_tabs: Vec::new(),
            rename_draft: None,
            rename_returned: rename_ui::Returned::default(),
            active: None,
            mode: Mode::AllTools,
            default_mode: Mode::AllTools,
            view_defaults: Default::default(),
            units: Default::default(),
            blank_paper: crate::paper::Paper::system(),
            date_format_draft: None,
            mode_override: None,
            left: LeftPanel::AllTools,
            side_panels: Default::default(),
            left_open: true,
            right: None,
            last_right: RightPanel::Pages,
            right_before_read: None,
            comments_panel_closed: false,
            right_panel_closed: false,
            portfolio_initial: None,
            portfolio_seen: None,
            portfolio_panel: None,
            quick_tool: QuickTool::Select,
            space_hand: None,
            full_screen_tool: None,
            escape_left_to_pages: None,
            keyboard_at_pass_end: None,
            comment_prefs: Default::default(),
            hotbar: Default::default(),
            theme: ThemeKind::Light,
            // A fresh install follows the desktop's appearance (#1248); saved settings override.
            theme_preference: ThemePreference::System,
            reading_colors: Default::default(),
            show_page_edge_shadows: true,
            effects: Default::default(),
            perf: Default::default(),
            scroll_speed: scroll_speed::ScrollSpeed::default(),
            invert_middle_drag: false,
            animation_effects: motion::AnimationEffects::default(),
            full_screen_escape_exits: true,
            motion: motion::Motion::default(),
            language: i18n::AUTO.to_string(),
            ui_scale: None,
            system_text_scale: 1.0,
            ui_scale_applied: None,
            flatten_fill_sign_on_save: false,
            ask_to_lock_signatures: true,
            placed_signatures: Default::default(),
            redactions: Default::default(),
            pending_lock: None,
            lock_answered: None,
            lock_remember: false,
            fill_text_size: fill_sign::TEXT_SIZE,
            fill_comb_pitch: pdfcraft_engine::DEFAULT_COMB_PITCH,
            comb_snap_worker: None,
            comb_snap_seq: 0,
            window_hidden_since: None,
            window_idle_released: false,
            fill_tool: fill_sign::FillTool::Signature,
            fill_text_color: [0.0; 3],
            fill_text_border: 0.0,
            fill_text_border_color: None,
            fill_text_border_shape: pdfcraft_engine::BorderShape::Rectangle,
            fill_text_default: fill_sign::TextBorder::NONE,
            dialog: None,
            printer_source: None,
            new_window_launcher: None,
            monitor_at: None,
            read_only_settings: false,
            settings_writer: None,
            settings_promoter: None,
            last_settings_probe: None,
            pending_settings_probe: None,
            deferred_promoted_settings: None,
            launch_fallback_doc: None,
            launch_fallback_pending: false,
            javascript_override: None,
            local_recent_opens: Vec::new(),
            initial_window_pos: None,
            pending_window_moves: Vec::new(),
            pending_handoff_stages: Vec::new(),
            tab_drag_detach_cache: None,
            startup_open_ack: None,
            options_source: None,
            default_paper_source: None,
            printer_papers_source: None,
            spooler: None,
            two_sided_source: None,
            print_tasks: print_ui::PrintTasks::default(),
            palette_open: false,
            palette_query: String::new(),
            all_tools_expanded: false,
            all_tools_full: false,
            all_tools_query: String::new(),
            all_tools_tab: (None, false),
            recent: Vec::new(),
            recent_limit: crate::RECENT_FILES_DEFAULT,
            reopen_last_session: false,
            restore_last_view: true,
            last_views: Vec::new(),
            last_session: Default::default(),
            preserve_last_session: false,
            quit_session: None,
            reload_changed_files: true,
            show_secured_notice: true,
            text_links: true,
            templates: pdfcraft_engine::templates::Templates::embedded(),
            always_default_view: false,
            watch: Default::default(),
            open_worker: None,
            pending_opens: Vec::new(),
            deferred_opens: Default::default(),
            deferred_os_events: Default::default(),
            password_retry: None,
            pending_destinations: Vec::new(),
            next_open_token: 0,
            launch_layout: None,
            launch_display_target: None,
            #[cfg(test)]
            open_prepare_gate: None,
            pinned: Default::default(),
            recent_check: Default::default(),
            reveal_errors: Default::default(),
            pinned_tools: Vec::new(),
            pin_tool_search: String::new(),
            toast: None,
            toast_script: None,
            script_messages: std::collections::VecDeque::new(),
            script_messages_dropped: 0,
            toast_dropped: 0,
            integrated_titlebar: false,
            titlebar_lights_right: None,
            window_controls: None,
            system_title_bar: false,
            app_frame_shown: None,
            password_prompt: None,
            document_copy: None,
            unlock_prompt: None,
            full_screen: false,
            inbox: Default::default(),
            startup_inbox: Default::default(),
            startup_superseded: false,
            failed_inbox: Default::default(),
            os_events: None,
            close_request: None,
            save_prompt_button: Default::default(),
            save_prompt_seen: false,
            save_prompt_attention: false,
            pending_overwrite: None,
            save_override: None,
            restart_store: None,
            props_draft: None,
            attachment_description_draft: None,
            view_draft: None,
            custom_draft: None,
            props_session: None,
            requests: Default::default(),
            pickers: Default::default(),
            pick_override: None,
            export_dir_override: None,
            fixed_pdf_path_override: None,
            split_draft: SplitDraft::default(),
            extract_draft: ExtractDraft::default(),
            rotate_draft: RotateDraft::default(),
            summary_sort: Default::default(),
            sign_draft: None,
            presign: None,
            digital_ids: Vec::new(),
            sig_expanded: Vec::new(),
            a11y_options: a11y_ui::A11yOptions::default(),
            ocr_draft: ocr_ui::OcrDraft::default(),
            ocr_run: None,
            ocr_batch: None,
            run_inline: false,
            panicking_frames: 0,
            frame_panicked: false,
            logic_without_ui: false,
            #[cfg(test)]
            panic_next: None,
            custom_actions: Vec::new(),
            wizard: Default::default(),
            action_run: None,
            action_files_override: None,
            pdfa: Default::default(),
            compare_old: None,
            compare_pages: String::new(),
            compare: None,
            js_console: Default::default(),
            script_pending: None,
            doc_js: Default::default(),
            a11y: a11y_ui::A11yState::default(),
            tags_state: Default::default(),
            a11y_skipped: Default::default(),
            alt_draft: Default::default(),
            os_key_store_ids: false,
            cert_viewer: None,
            combine_draft: Vec::new(),
            combine_conflicts: Default::default(),
            combine_tab: Default::default(),
            combine_columns: Default::default(),
            combine_view: Default::default(),
            combine_zoom: 1.0,
            organize_zoom: 1.0,
            combine_thumbs: Default::default(),
            image_import: None,
            custom_stamps: Vec::new(),
            stamp_draft: Default::default(),
            optimize_run: None,
            scan_clean_draft: scan_clean_ui::ScanCleanDraft::default(),
            scan_clean_run: None,
            progress_notice: None,
            page_clipboard: None,
            comment_clipboard: None,
            object_clipboard: None,
            object_clip_mark: Default::default(),
            grid_drop: None,
            last_snapshot: None,
            last_snapshot_of: None,
            last_copied_image: None,
            last_copied_file: None,
            system_clipboard: true,
            html_clipboard_override: None,
            os_clipboard: None,
            clipboard_override: None,
            attach_override: None,
            duplicate_draft: None,
            page_props_draft: None,
            field_table_draft: None,
            form_preview: false,
            window_title: String::new(),
            page_title: String::new(),
            autosave_writer: Default::default(),
            recovery: None,
            recovery_scan_pending: false,
            last_recovery_scan_poll: None,
            recovery_scan_backoff_step: 0,
            pending_handoff_cancels: Vec::new(),
            pending_clean_keys: std::collections::HashMap::new(),
            recoverable: Vec::new(),
            recovery_keys: Default::default(),
            orphaned_handoff_keys: Default::default(),
            recovered_paths: Default::default(),
            last_autosave: None,
            allow_quit: false,
            deferred_commands: Vec::new(),
            native_menu: None,
            menu_input: Vec::new(),
            menu_pastes: 0,
            page_keys: Default::default(),
            dialog_seen: None,
            dialog_epoch: 0,
            ctx: None,
            window_state: Default::default(),
            styled: false,
            fonts_ready: false,
            // The library's own arrangement; the desktop app starts from `installed`.
            ui_layout: classic::UiLayout::Modern,
            classic_menu_hidden: false,
            fonts_cjk: theme::CjkPreference::Default,
            control: None,
            bookmark_rename: None,
            bookmark_clipboard: None,
            last_opened_url: None,
            pending_link: None,
            pending_full_screen: None,
            pending_doc_then: None,
            pending_window: None,
            pending_remote_link: None,
            protect_draft: Default::default(),
            text_style_draft: Default::default(),
            boxes_draft: Default::default(),
            marks_draft: Default::default(),
            unmarked_page: Default::default(),
            export_draft: Default::default(),
            export_status: None,
            fixed_pdf_draft: Default::default(),
            fixed_pdf_job: None,
            signature: None,
            initials: None,
            signature_draft: Default::default(),
            signature_preview: None,
            signature_photo: None,
            saved_signature_previews: [None, None],
            sign_graphic: sign_ui::SignGraphic::Name,
            sign_graphic_preview: None,
            comment_props: None,
            field_props: None,
            bulk_field_props: None,
            redact_prefs: RedactPrefs::default(),
            redact_defaults: RedactPrefs::default(),
            redact_before: None,
            redact_pages_draft: RedactPagesDraft::default(),
            redact_search: RedactSearchDraft::default(),
            hidden_draft: HiddenDraft::default(),
            print_draft: PrintDraft::default(),
            link_draft: None,
            text_style: content_ui::default_style(),
            replace_draft: None,
            number_draft: NumberDraft { from: 1, to: 1, style: pdfcraft_engine::LabelStyle::Decimal, prefix: String::new(), start: 1 },
            word_count_draft: word_count_ui::Draft::default(),
        }
    }

    /// Fields are being edited (Prepare a form or its Calculation order is open, or a field tool
    /// is picked), unless the form is being previewed.
    pub fn is_preparing(&self) -> bool {
        ((self.tool_in_use(LeftPanel::Tool("form")) || self.tool_in_use(LeftPanel::CalculationOrder))
            || matches!(self.quick_tool, QuickTool::Field(_)))
            && !self.form_preview
    }

    /// A number that changes whenever the open dialog changes (opened, closed or replaced by
    /// another), checked every frame. A picker started from a dialog's Browse… button answers
    /// only into the same showing of that dialog.
    pub(crate) fn dialog_epoch(&mut self) -> u64 {
        if self.dialog != self.dialog_seen {
            self.dialog_seen = self.dialog;
            self.dialog_epoch = self.dialog_epoch.wrapping_add(1);
        }
        self.dialog_epoch
    }

    pub fn active_ids(&self) -> Option<(usize, DocId)> {
        self.active.and_then(|i| self.views.get(i).map(|v| (i, v.id)))
    }

    /// Whether something over the pages has the keyboard: what covers them
    /// ([`Self::covers_pages`]), the hotbar's tools window, a popup, a menu of the menu bar, or the
    /// bar holding the keyboard (Alt, F10).
    pub(crate) fn over_pages(&self, ctx: &egui::Context) -> bool {
        self.covers_pages()
            || self.hotbar.picker_over_pages(ctx)
            || egui::Popup::is_any_open(ctx)
            || craft_menu::bar::is_open(ctx)
            || craft_menu::bar::is_focused(ctx)
    }

    /// Edit ▸ Copy, Cut, Select all and Delete stand for keys, and Edit ▸ Paste for the paste the
    /// platform answers with. They go where the user's would: to a text field that has the
    /// keyboard, else to the pages. They join the input once the menu bar has let go of the keys,
    /// which an in-window menu's click does a pass later (craft-menu stores the menu as open on
    /// the pass its click closes it). A native menu's click leaves egui's popups and the Hotbar
    /// tools window open, which hold the pages' keys; a click anywhere else closes them, and so
    /// does this. Edit ▸ Paste asks the platform for the clipboard only then, so its answer, on a
    /// later pass, is an ordinary paste. With a text field focused, a native click on Copy, Cut,
    /// Paste or Select all doesn't come here: craft-menu taps the shortcut for the field instead.
    fn release_menu_input(&mut self, ctx: &egui::Context) {
        if self.menu_input.is_empty() && self.menu_pastes == 0 {
            return;
        }
        if craft_menu::bar::is_open(ctx) || craft_menu::bar::is_focused(ctx) {
            ctx.request_repaint();
            return;
        }
        if !ctx.text_edit_focused() {
            egui::Popup::close_all(ctx);
            self.hotbar.close_picker();
        }
        let events = std::mem::take(&mut self.menu_input);
        ctx.input_mut(|i| i.events.extend(events));
        for _ in 0..std::mem::take(&mut self.menu_pastes) {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
        }
    }

    /// Read mode and full screen hide the hotbar (the quick tools), and its tools window with it.
    pub(crate) fn hotbar_hidden(&self) -> bool {
        self.mode == crate::Mode::Read || self.full_screen
    }

    /// The pages are covered, and no page key reaches them, a menu click's included: by a dialog or
    /// prompt that turns the menus off (`modal_open`), by the full-screen and update prompts, which
    /// leave the menus on, or by the palette, which turns them off.
    pub(crate) fn covers_pages(&self) -> bool {
        // Full screen draws the page alone: not the palette it was entered over. Dialogs and
        // prompts show there too.
        let shown = !(self.full_screen && self.active.is_some());
        self.modal_open() || self.pending_full_screen.is_some() || self.palette_open && shown
    }

    /// A dialog or prompt is open over the window: the keyboard is its own, and nothing may act
    /// on the document underneath it.
    pub(crate) fn modal_open(&self) -> bool {
        self.open_modal().is_some()
    }

    /// The dialog or prompt that holds the window's input, by its English title (a dialog by its
    /// kind), for `ui.state`'s `modal`: whatever [`Self::modal_open`] counts, and the full-screen
    /// question. An agent turning the wheel learns from it that its input went to the prompt.
    pub(crate) fn modal_title(&self) -> Option<String> {
        let full_screen = || self.pending_full_screen.map(|_| std::borrow::Cow::Borrowed("Open in Full Screen mode?"));
        self.open_modal().or_else(full_screen).map(std::borrow::Cow::into_owned)
    }

    /// The one list of what [`Self::modal_open`] counts, each with its title, so the check and
    /// `ui.state`'s `modal` cannot disagree. Allocates only for an open dialog.
    fn open_modal(&self) -> Option<std::borrow::Cow<'static, str>> {
        use std::borrow::Cow;
        let title = if self.script_pending.as_ref().is_some_and(|pending| pending.has_prompt()) {
            "Script prompt"
        } else if let Some(dialog) = self.dialog {
            return Some(Cow::Owned(format!("{dialog:?}")));
        } else if self.close_request.is_some() {
            "Save changes?"
        } else if self.password_prompt.is_some() {
            "Password required"
        } else if self.unlock_prompt.is_some() {
            "Unlock"
        } else if let Some(link) = &self.pending_link {
            if link.url.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("mailto:")) { "Write this email?" } else { "Open this web page?" }
        } else if self.pending_remote_link.is_some() {
            "Open this local PDF?"
        } else {
            return None;
        };
        Some(Cow::Borrowed(title))
    }

    /// Show `msg` in the toast now, in place of whatever it showed. Script messages still waiting
    /// show after it.
    /// Whether pages draw their edge shadows and the viewport its edge fades: the preference,
    /// unless effects are reduced. The preference itself (saved, shown, reported) never changes.
    pub(crate) fn page_edge_shadows(&self) -> bool {
        self.show_page_edge_shadows && !self.effects.reduced()
    }

    /// Animation effects as they apply now. Reduced effects ask for none, the way the system
    /// setting does, so only the system choice gives way; an explicit On or Off stands.
    pub(crate) fn effective_animation_effects(&self) -> motion::AnimationEffects {
        if self.effects.reduced() && self.animation_effects == motion::AnimationEffects::System {
            motion::AnimationEffects::Off
        } else {
            self.animation_effects
        }
    }

    pub fn notify(&mut self, msg: impl Into<String>) {
        // A left-out count it replaces is said again once the toast is free.
        self.script_messages_dropped = self.script_messages_dropped.saturating_add(std::mem::take(&mut self.toast_dropped));
        self.toast = Some((msg.into(), 0.0));
        self.toast_script = None;
    }

    /// Notify with a static message in the UI language.
    pub fn notify_tr(&mut self, text: &str) {
        self.notify(tl!(text).to_string());
    }

    /// Notify with an error's own text. Engine and OS messages are not translated: matching their
    /// English wording would break silently whenever it changes. Nor is the app's name put in:
    /// the message may hold a file's name, which is shown as it is.
    pub fn notify_error(&mut self, error: impl std::fmt::Display) {
        self.notify(error.to_string());
    }

    /// Refuse a GIF, PCX or JPEG 2000 image (formats mPDF removed, recognised by signature alone)
    /// before it is used, saying so in the interface language. `true` when refused.
    pub(crate) fn refuse_removed_image(&mut self, name: &str, bytes: &std::sync::Arc<Vec<u8>>) -> bool {
        if !pdfcraft_engine::removed_image(bytes) {
            return false;
        }
        self.notify_removed_image(name);
        true
    }

    /// The notice [`refuse_removed_image`](Self::refuse_removed_image) gives, for a caller that
    /// classified the file itself.
    pub(crate) fn notify_removed_image(&mut self, name: &str) {
        self.notify_edit_error(&pdfcraft_engine::EditError::Create(pdfcraft_engine::CreateError::Unsupported(name.into())));
    }

    /// The notice for a removed image chosen as a watermark's or background's source, which takes
    /// a PDF page too, so the notice names PDF with the image kinds.
    pub(crate) fn notify_removed_mark_source(&mut self, name: &str) {
        self.notify_fmt("{name}: use a PDF, or a PNG, JPEG, TIFF or BMP image", &[("name", name)]);
    }

    /// [`refuse_removed_image`](Self::refuse_removed_image) for a signature or initials image,
    /// which is a PNG or a JPEG only, so the notice names those two.
    pub(crate) fn refuse_removed_signature_image(&mut self, name: &str, bytes: &std::sync::Arc<Vec<u8>>) -> bool {
        if !pdfcraft_engine::removed_image(bytes) {
            return false;
        }
        self.notify_fmt("{name}: use a PNG or JPEG image", &[("name", name)]);
        true
    }

    /// [`refuse_removed_signature_image`](Self::refuse_removed_signature_image) for a file a
    /// picker named, by its first bytes (as many as the PDF header search reads), and when those
    /// look like a removed image, by as much of the file as a signature image may hold, so the
    /// test can open it as a PDF; a file that can't be read is left to the caller's own read.
    pub(crate) fn refuse_removed_signature_image_file(&mut self, path: &std::path::Path) -> bool {
        use std::io::Read as _;
        let read = |limit: usize| -> std::io::Result<std::sync::Arc<Vec<u8>>> {
            let mut bytes = Vec::new();
            std::fs::File::open(path)?.take(limit as u64).read_to_end(&mut bytes)?;
            Ok(std::sync::Arc::new(bytes))
        };
        let Ok(mut head) = read(pdfcraft_engine::PDF_HEADER_SEARCH) else { return false };
        if pdfcraft_engine::removed_image(&head) {
            match read(pdfcraft_engine::signature_image::MAX_SIGNATURE_IMAGE_BYTES.saturating_add(1)) {
                Ok(whole) => head = whole,
                Err(_) => return false,
            }
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.refuse_removed_signature_image(&name, &head)
    }

    /// Notify an engine error, in the interface language where the engine names it by kind.
    pub fn notify_edit_error(&mut self, error: &pdfcraft_engine::EditError) {
        self.notify(edit_error_text(error));
    }

    /// Notify with a `{name}`-style template in the UI language (placeholders filled once).
    pub fn notify_fmt(&mut self, template: &str, args: &[(&str, &str)]) {
        self.notify(i18n::fmt(tl!(template), args));
    }

    /// `true` while any open document still waits for page renders (used by headless capture).
    pub fn render_pending(&self) -> bool {
        self.views.iter().any(|v| v.render_pending())
    }

    /// Check whether a tool group is pinned to Home.
    pub fn is_tool_pinned(&self, id: &str) -> bool {
        self.pinned_tools.iter().any(|t| t == id)
    }

    /// Pin a tool group to Home. Returns true if newly pinned.
    pub fn pin_tool(&mut self, id: &str) -> bool {
        if pdfcraft_engine::catalog::group(id).is_none() {
            return false;
        }
        if !self.is_tool_pinned(id) {
            self.pinned_tools.push(id.to_string());
            if let Some(g) = pdfcraft_engine::catalog::group(id) {
                self.notify_fmt("Pinned {tool} to Home", &[("tool", tl!(g.label))]);
            }
            return true;
        }
        false
    }

    /// Unpin a tool group from Home.
    pub fn unpin_tool(&mut self, id: &str) {
        if let Some(pos) = self.pinned_tools.iter().position(|t| t == id) {
            self.pinned_tools.remove(pos);
            if let Some(g) = pdfcraft_engine::catalog::group(id) {
                self.notify_fmt("Unpinned {tool} from Home", &[("tool", tl!(g.label))]);
            }
        }
    }

    /// Toggle a tool group's pinned state on Home. Returns whether it is now pinned.
    pub fn toggle_pin_tool(&mut self, id: &str) -> bool {
        if self.is_tool_pinned(id) {
            self.unpin_tool(id);
            false
        } else {
            self.pin_tool(id)
        }
    }
}

impl eframe::App for PdfCraftApp {
    /// Opaque, like the panels that cover it: the window isn't transparent. eframe's default is
    /// translucent, and a painter that repaints only what changed can't paint a translucent
    /// background over the pixels it keeps (they would show through), so it would repaint every
    /// frame whole (`platform/effects.rs`).
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_opaque().to_normalized_gamma_f32()
    }

    /// While files are dragged over the window the system sends no pointer moves, so egui
    /// would keep the place the pointer entered at: tell it where the pointer really is, so the
    /// page grid can show (and use) the gap under it.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        // A software rasterizer draws at most so many frames a second (`effects::FrameCap`). The
        // wait is at most one frame's interval; input meanwhile queues for the next frame.
        let scrolled = effects::take_scrolled(ctx);
        let wait = self.effects.frame_wait(std::time::Instant::now(), raw.screen_rect.map_or(egui::Vec2::ZERO, |r| r.size()));
        if let Some(wait) = wait {
            std::thread::sleep(wait);
        }
        self.perf.begin_pass(std::time::Instant::now(), wait, scrolled, &raw.events);
        // The button's release a window move or resize kept from egui.
        window_controls::release_after_desktop_grab(ctx, raw);
        // A tab drag whose native mouse-up was lost after `CursorLeft` cleared pointer position.
        drag_pointer::finish_lost_tab_drag(ctx, raw);
        // The wheel after Alt+Tab back, before the mouse has moved (#1518).
        let known = ctx.input(|i| i.pointer.latest_pos().is_some());
        let size = ctx.input(|i| i.viewport().inner_rect).map_or(egui::Vec2::ZERO, |r| r.size());
        drag_pointer::locate_wheel(raw, known, size, || drag_pointer::in_window(ctx));
        self.prepare_raw_input(ctx, raw);
        if raw.hovered_files.is_empty() && raw.dropped_files.is_empty() {
            return;
        }
        if let Some(pos) = drag_pointer::in_window(ctx) {
            raw.events.push(egui::Event::PointerMoved(pos));
        }
        ctx.request_repaint();
    }

    fn persist_egui_memory(&self) -> bool {
        !self.read_only_settings && self.settings_writer.is_none()
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if self.read_only_settings {
            return;
        }
        if let Some(writer) = &self.settings_writer {
            if let Err(e) = writer(&self.persist()) {
                log::warn!("couldn't save settings: {e}");
                self.notify_fmt("Couldn't save settings: {e}", &[("e", &e)]);
            }
            return;
        }
        // eframe has just stored the window as it is now: not while it is minimized.
        let minimized = self.ctx.as_ref().is_some_and(|c| c.input(|i| i.viewport().minimized == Some(true)));
        self.window_state.keep(storage, minimized);
        storage.set_string("pdfcraft", self.persist());
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.fail_unfinished_open_acks();
        self.cleanup_pending_window_moves();
    }

    /// Each frame's work before drawing: opens, operating-system and control-channel requests,
    /// the quit guard, shortcuts, and the background jobs' results.
    ///
    /// Last-resort guard (app-agents.md rule 13, #3914): a panic in a frame is reported and the app, with
    /// every open tab, keeps running; see `frame_guard`.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.begin_logic();
        // On its own: a frame whose logic panics must not keep the work from the next process.
        self.guarded_frame(|app| app.answer_restart(ctx));
        // Ready to restart, the documents are what their snapshots hold: nothing may change them
        // any more (a queued edit, a job's result, a key), as the next process wouldn't see it.
        if restart::ready(ctx) {
            return;
        }
        self.guarded_frame(|app| app.logic_unguarded(ctx));
        if self.frame_panicked {
            self.close_after_panic(ctx);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.begin_ui();
        // As in `logic`: after the restart's snapshots, no click or key reaches a document.
        if restart::ready(ui.ctx()) {
            self.end_ui();
            return;
        }
        self.guarded_frame(|app| app.ui_unguarded(ui));
        self.end_ui();
        if self.perf.enabled() {
            let window = (ui.ctx().content_rect().size(), ui.ctx().pixels_per_point());
            for record in self.perf.end_pass(std::time::Instant::now(), window) {
                log::debug!(target: perf::TARGET, "{record}");
            }
        }
    }
}

impl PdfCraftApp {
    /// The window can no longer be shown and a restart was asked for (`platform::restart`): keep
    /// every unsaved change for the next process and close without the "save changes?" question,
    /// which nobody could see. Typing not yet in its document goes in first, as Save does; every
    /// document with unsaved changes then gets a recovery snapshot, also while autosave is off,
    /// which the next start offers through its usual recovery question. The paths of the other
    /// documents are written to the recovery folder, best effort, in a list of this restart's own
    /// (`RecoveryStore::write_restart_files`, named by `restart::files_to_open`) for the process
    /// it starts to open, and the recovery folder is let go.
    ///
    /// Unsaved work is never left behind: when typing can't go into its document, text is in no
    /// document, or a snapshot can't be written, the restart is refused and the window and its
    /// documents stay.
    ///
    /// What is not yet or not at all a document is deliberately neither kept nor a reason to
    /// refuse: the Combine files list, images waiting in "Create PDF from images", files still
    /// opening or waiting for their password, and saved documents in no file (a compare report,
    /// an attachment in its own tab). Each still has its source (a file, the attachment in its
    /// document, the control channel's client), a normal quit drops them without asking
    /// too, and refusing would keep a window that can no longer be shown waiting on a dialog
    /// nobody can see.
    fn cancel_handoffs_for_dirty_docs(&mut self, docs: &[DocId]) {
        for doc_id in docs {
            if self.session.get(*doc_id).is_some_and(|d| d.dirty) {
                self.cancel_pending_handoffs_async(*doc_id);
            }
        }
        let _ = self.wait_pending_handoff_cancels(None);
    }

    pub(crate) fn answer_restart(&mut self, ctx: &egui::Context) {
        let Some(reason) = restart::pending(ctx) else { return };
        log::warn!("getting ready to restart: {reason}");
        let mut typing: Vec<DocId> = Vec::new();
        for i in 0..self.views.len() {
            if let Some(id) = self.views.get(i).map(|v| v.id).filter(|id| !typing.contains(id))
                && self.has_unsaved_typing(i)
            {
                typing.push(id);
            }
        }
        // Typing that can't go into its document (text the standard fonts can't draw) would be
        // lost with the window, as Save refuses it too: such a document stops the restart.
        let mut failed: Vec<String> = Vec::new();
        for id in typing {
            if !self.commit_typing_in(id) {
                failed.extend(self.session.get(id).map(|d| d.name.clone()));
            }
        }
        // Text in no document (set aside, or a comment being written) is in no snapshot either,
        // as closing the window asks about it: its document stops the restart until it is
        // copied, finished or discarded.
        for view in &self.views {
            if !view.loose_texts().is_empty()
                && let Some(doc) = self.session.get(view.id)
                && !failed.contains(&doc.name)
            {
                failed.push(doc.name.clone());
            }
        }
        // Finish any background periodic autosave and detached handoff cancellations before
        // checking which documents are still due and releasing the recovery store for the
        // restarted process.
        let flushed = self.flush_autosave() && self.wait_pending_handoff_cancels(None);
        // Autosave off: snapshots just for the restart, where the next start looks for them.
        let one_off = self.recovery.is_none();
        let store = self.recovery.clone().or_else(|| self.restart_store.clone()).or_else(|| RecoveryStore::default_dir().map(RecoveryStore::new));
        if flushed && let Some(store) = &store {
            self.autosave_into(store);
        }
        // Each document with unsaved changes has its snapshot now, or it names itself here.
        let mut seen: Vec<DocId> = Vec::new();
        for view in &self.views {
            if seen.contains(&view.id) {
                continue;
            }
            seen.push(view.id);
            if let Some(doc) = self.session.get(view.id).filter(|d| d.dirty && (!flushed || store.is_none() || self.session.autosave_due(view.id)))
                && !failed.contains(&doc.name)
            {
                failed.push(doc.name.clone());
            }
        }
        if !failed.is_empty() {
            let why = format!("unsaved changes in {} could not be kept for a restart", failed.join(", "));
            log::error!("{why}; not restarting");
            if one_off && let Some(store) = &store {
                // Nothing removes these once the documents are saved: take them back, and leave
                // the documents due so the next attempt writes them again.
                for (doc, key) in std::mem::take(&mut self.recovery_keys) {
                    store.remove(&key);
                    self.session.autosave_failed(doc);
                }
            }
            restart::refuse(ctx, why);
            return;
        }
        if !flushed {
            let why = "pending autosave or handoff cancellation did not finish in time for a restart".to_string();
            log::error!("{why}; not restarting");
            restart::refuse(ctx, why);
            return;
        }
        // Every dirty document now has its current state persisted as a recovery snapshot; cancel
        // any still-unconfirmed `--handoff` transfers for those documents so the restarted process
        // doesn't offer both the recovery snapshot and a duplicate handoff bundle.
        self.cancel_handoffs_for_dirty_docs(&seen);
        // The saved documents, in tab order, for the next start to open as it opens any file.
        // A saved document in no file (a compare report, an attachment opened in its own tab)
        // has nothing to open again: like staging, it still has its source, and is dropped.
        let mut paths: Vec<String> = Vec::new();
        for view in &self.views {
            let Some(doc) = self.session.get(view.id).filter(|d| !d.dirty) else { continue };
            match &doc.path {
                Some(path) if !paths.contains(path) => paths.push(path.clone()),
                Some(_) => {}
                None => log::warn!("{} is in no file and doesn't open again after the restart", doc.name),
            }
        }
        let list = match &store {
            Some(store) => store.write_restart_files(&paths).unwrap_or_else(|e| {
                log::warn!("the files to open after the restart couldn't be written down ({e}); {} saved document(s) don't open again", paths.len());
                None
            }),
            None => {
                log::warn!("no recovery folder: {} saved document(s) don't open again after the restart", paths.len());
                None
            }
        };
        // Let go before the next process starts, so it offers the snapshots as it offers a
        // crash's. That is the whole handoff, on purpose: a window another launch opens in the
        // same moment (one turned away by this closing window) may offer them too, as two windows
        // started after a crash both do; whichever restores a document has it, and nothing is
        // deleted unasked. Reserving them for the next process would need a handoff of its own
        // for a rare event on top of a rare event.
        if let Some(store) = &self.recovery {
            store.release();
        }
        for event in std::mem::take(&mut self.deferred_os_events) {
            let (kind, count) = match event {
                OsEvent::Open(files) => ("open", files.len()),
                OsEvent::Combine(files) => ("combine", files.len()),
                OsEvent::Print(files) => ("print", files.len()),
                OsEvent::SaveFixed(files) => ("save-fixed", files.len()),
                OsEvent::Quit => continue,
            };
            if count > 0 {
                log::warn!("skipped {count} queued {kind} file(s) while the window was restarting");
            }
        }
        let deferred_count = std::mem::take(&mut self.deferred_opens).len();
        if deferred_count > 0 {
            log::warn!("skipped {deferred_count} deferred file open(s) while the window was restarting");
        }
        restart::answer(ctx, list, self.session.javascript());
        self.close_request = None;
        self.allow_quit = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn logic_unguarded(&mut self, ctx: &egui::Context) {
        #[cfg(test)]
        self.injected_panic(crate::frame_guard::FramePart::Logic);
        if self.ctx.is_none() {
            frame::register_ui_pass_tracker(ctx);
        }
        self.ctx = Some(ctx.clone());
        // How the window is shown, for a save while it is minimized (`window_state`).
        let zoom = ctx.zoom_factor();
        ctx.input(|i| self.window_state.observe(i.viewport(), zoom));
        self.poll_script_dialog(ctx);
        self.dialog_epoch();
        // Notices raised outside `ui` (opened files, OS events, the control channel) translate too.
        let lang = i18n::Lang::from_pref(&self.language);
        i18n::set_current(lang);
        self.apply_status_captions(lang);
        // Form date fields name months in the date language (Preferences ▸ Date format), which
        // follows the interface language until one is picked (#5303).
        pdfcraft_engine::dates::use_form_date_language(self.session.date_language().unwrap_or(lang.code()));
        if let Some(worker) = &self.open_worker {
            worker.set_context(ctx);
        }
        self.poll_pending_destinations();
        self.poll_pending_opens();
        self.sync_recovery_prompt_lock();
        self.drain_deferred_os_events();
        self.show_reveal_errors();
        self.poll_pending_window_moves(ctx);
        self.poll_settings_promotion();
        if let Some(pos) = self.initial_window_pos.take() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
        }
        self.check_restored_recent();
        // Chinese wants its own faces before the Japanese ones (one baseline per line).
        let cjk = theme::CjkPreference::for_language(lang.code());
        // Documents opened from now on draw their pages on fewer threads while a software
        // rasterizer needs the processors to draw the window.
        pdfcraft_engine::set_render_thread_limit(self.effects.render_thread_limit(effects::processors()));
        // Before the theme reads it: a change restyles the open window (shadows, the caret).
        if self.effects.publish(ctx) && self.styled {
            theme::apply(ctx, self.theme);
        }
        if !self.styled {
            egui_extras::install_image_loaders(ctx);
            theme::install_fonts_for(ctx, cjk);
            self.fonts_cjk = cjk;
            theme::apply(ctx, self.theme);
            self.styled = true;
        } else {
            self.fonts_ready = true;
            if cjk != self.fonts_cjk {
                // Same family names as before, so named fonts stay valid while the new set loads.
                theme::install_fonts_for(ctx, cjk);
                self.fonts_cjk = cjk;
            }
        }
        self.sync_theme(ctx);
        let native = ctx.native_pixels_per_point().unwrap_or(1.0);
        ui_scale::sync(ctx, ui_scale::zoom(self.ui_scale, self.system_text_scale, native), &mut self.ui_scale_applied);
        // Remember user work even if its tab is subsequently closed or Home is selected.
        self.startup_superseded |= !self.views.is_empty() || self.combine_showing() || self.dialog.is_some() || self.password_prompt.is_some();
        // Also done in `raw_input_hook`, before input; here for hosts that don't call the hook.
        self.scroll_speed.set_line_speed(ctx);
        // Motion reads this frame's wheel input, so it begins in `ui`, in a known UI phase:
        // `logic` also runs alone while hidden, where the input events and time are stale.
        // Before taking this frame's drop: the grid must be drawn once with the pointer where
        // the files were let go before the gap is read.
        self.finish_grid_drop(ctx);
        // Showing a document hides the Combine files tab.
        if self.active.is_some() {
            self.combine_tab.focused = false;
        }
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        let dropped = self.drop_on_signature_pad(dropped);
        let dropped = self.drop_on_grid(dropped, ctx);
        // Files dropped on the Combine files tab join its list, all at once, instead of opening.
        if self.combine_showing() && !dropped.is_empty() {
            self.drop_into_combine(dropped, ctx);
        } else {
            for f in dropped {
                self.open_dropped(f, ctx);
            }
        }
        let arrived: Vec<(String, Vec<u8>)> = self.inbox.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default();
        for (name, bytes) in arrived {
            if let Err(e) = self.open_bytes(&name, None, bytes) {
                self.notify_fmt("Couldn't open {name}: {e}", &[("name", &name), ("e", &e.to_string())]);
            }
        }
        // Don't replace a pending prompt or import. A startup file may need its own password
        // prompt, so its bytes stay queued until the current interaction finishes.
        let opening = !self.pending_opens.is_empty() || !self.deferred_opens.is_empty();
        if !opening
            && self.password_prompt.is_none()
            && self.image_import.is_none()
            && self.dialog.is_none()
            && self.close_request.is_none()
            && self.pending_link.is_none()
            && self.pending_remote_link.is_none()
        {
            let startup = self.startup_inbox.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default();
            for (name, bytes) in startup {
                let activate = !self.startup_superseded;
                if let Err(e) = self.open_bytes_with_focus(&name, None, bytes, activate) {
                    self.notify_fmt("Couldn't open {name}: {e}", &[("name", &name), ("e", &e)]);
                }
            }
        }
        let failed: Vec<(String, String)> = self.failed_inbox.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default();
        for (name, e) in failed {
            self.notify_fmt("Couldn't open {name}: {e}", &[("name", &name), ("e", &e)]);
        }
        let os_events = self.os_events.as_mut().map(|poll| poll()).unwrap_or_default();
        for e in os_events {
            if matches!(e, OsEvent::Quit) {
                // Like closing the window: `guard_quit` asks about unsaved changes.
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                continue;
            }
            // Requests handed to the running app bring its window forward immediately, and pass
            // through one FIFO queue so arrival order and modal/action admission never diverge.
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            self.deferred_os_events.push_back(e);
        }
        self.drain_deferred_os_events();
        self.present_portfolios();
        if let Some((_, id)) = self.active_ids() {
            let out = self.session.take_js_output(id);
            self.handle_js(id, out);
        }
        self.tell_scripts_the_view();
        if let Some(mut control) = self.control.take() {
            control.tick(ctx, self);
            self.control = Some(control);
        }
        self.guard_quit(ctx);
        // macOS: quit through `terminate:` instead of dropping the window (Touch Bar crash, #1136).
        #[cfg(target_os = "macos")]
        craft_quit::on_close_request(ctx);
        self.autosave_tick(ctx, std::time::Instant::now());
        // Reload documents whose files a build rewrote (#431).
        self.watch_files(ctx);
        self.poll_print();
        // Shortcuts deferred last frame: the text field has taken that frame's typing since.
        let deferred = std::mem::take(&mut self.deferred_commands);
        self.native_menu_clicks(ctx);
        // The input a menu click stands for (⌘C, Delete…), before anything reads this frame's keys.
        self.release_menu_input(ctx);
        // A command's chord pressed with the keyboard on the menu bar (Alt, F10) takes it off the
        // bar, so the chord runs in the same press, the pages' as well as the registry's.
        craft_menu::bar::leave_for_shortcut(ctx);
        self.hotbar.close_hidden_picker(ctx, self.hotbar_hidden());
        self.page_keys = page_keys::PageKeys::new(self.over_pages(ctx));
        // Snapshot Escape before shortcuts (e.g. an active tool in Classic mode) can consume it,
        // so an in-progress tab tear-off drag still cancels if Escape and release share a frame.
        drag_pointer::record_frame_escape(ctx);
        self.shortcuts(ctx);
        // Scrolling and group-drag previews are transient: never resume after changing tabs,
        // opening a modal/palette, or returning to a window that lost focus.
        let blocked = self.modal_open() || self.palette_open || !ctx.input(|i| i.focused);
        for (index, view) in self.views.iter_mut().enumerate() {
            let shut = blocked || self.active != Some(index);
            view.objects.set_input_blocked(shut);
            if shut {
                view.auto_scroll.cancel();
                // Edit text and Add text's drags end while their input is blocked rather than wait, to
                // land wherever the pointer is once it opens again.
                if matches!(self.quick_tool, QuickTool::EditText | QuickTool::AddText) {
                    view.cancel_edit_text_gestures();
                }
            }
        }
        // A field that refused its value this frame keeps the shortcut from saving or printing
        // behind the user's back; so does a save prompt opened since.
        if self.process_pending_edits() && self.close_request.is_none() {
            for (id, doc) in deferred {
                // Only in the document the shortcut was pressed in.
                if self.active_ids().map(|(_, active)| active) == doc {
                    self.execute(id);
                }
            }
        }
        self.poll_export();
        self.poll_fixed_pdf(false);
        self.auto_ocr_scanned_page();
        self.poll_ocr();
        self.poll_optimize();
        self.poll_scan_clean();
        self.poll_comb_snap(ctx);
        self.poll_action();
        self.process_file_requests();
        self.process_picked();
        self.reopen_returned_rename();
        self.settle_presign();
        // Last, after everything that can open or answer the "save changes?" question.
        self.attend_save_prompt(ctx);
        self.sync_native_menu(ctx);
        self.sync_titles(ctx);
        self.maintain_hidden_window(ctx);
    }

    fn poll_comb_snap(&mut self, ctx: &egui::Context) {
        use crate::fill_sign::{CombSnapRun, CombSnapState, CombSnapWorker};

        for view in &mut self.views {
            if view.fill_text.is_none() {
                view.comb_snap = None;
                continue;
            }
            let Some(run) = view.comb_snap.take() else { continue };
            let Some(doc) = self.session.get(view.id) else { continue };
            let (edit_now, layers_now) = (doc.edit_generation(), doc.layers_generation());
            let still_matches = |tb: &crate::fill_sign::TypeBox| {
                tb.page == run.page && tb.at == run.initial_at && tb.size == run.initial_size && tb.comb_pitch == Some(run.initial_pitch)
            };
            if !view.fill_text.as_ref().is_some_and(still_matches) {
                continue;
            }
            match run.state {
                CombSnapState::Requested { at_user } => {
                    let Some(job) = doc.comb_snap_job(run.page, at_user) else { continue };
                    if self.run_inline {
                        if let Some(snap) = job.run()
                            && let Some(tb) = view.fill_text.as_mut().filter(|tb| still_matches(tb))
                        {
                            tb.at = snap.at;
                            tb.comb_pitch = Some(snap.comb_pitch);
                            tb.size = snap.font_size;
                        }
                    } else {
                        if self.comb_snap_worker.is_none() {
                            self.comb_snap_worker = CombSnapWorker::spawn();
                        }
                        if let Some(worker) = &self.comb_snap_worker {
                            self.comb_snap_seq = self.comb_snap_seq.wrapping_add(1).max(1);
                            let token = self.comb_snap_seq;
                            worker.submit(token, job, ctx.clone());
                            view.comb_snap =
                                Some(CombSnapRun { state: CombSnapState::Submitted { token, edit_gen: edit_now, layers_gen: layers_now }, ..run });
                        }
                    }
                }
                CombSnapState::Submitted { token, edit_gen, layers_gen } => {
                    if edit_now != edit_gen || layers_now != layers_gen {
                        continue;
                    }
                    let Some(worker) = &self.comb_snap_worker else { continue };
                    match worker.take_done(token) {
                        Some(Some(snap)) => {
                            if let Some(tb) = view.fill_text.as_mut().filter(|tb| still_matches(tb)) {
                                tb.at = snap.at;
                                tb.comb_pitch = Some(snap.comb_pitch);
                                tb.size = snap.font_size;
                            }
                        }
                        Some(None) => {}
                        None => {
                            view.comb_snap = Some(CombSnapRun { state: CombSnapState::Submitted { token, edit_gen, layers_gen }, ..run });
                        }
                    }
                }
            }
        }
    }

    fn ui_unguarded(&mut self, ui: &mut egui::Ui) {
        #[cfg(test)]
        self.injected_panic(crate::frame_guard::FramePart::Ui);
        let ctx = ui.ctx().clone();
        i18n::set_current(i18n::Lang::from_pref(&self.language));
        // A language change switches stock chrome between LTR and RTL before anything is drawn.
        theme::sync_direction(&ctx);
        // Fonts registered via set_fonts only take effect next frame; named families would panic now.
        if !self.fonts_ready {
            ctx.request_repaint();
            return;
        }
        // Before any widget reads this frame's wheel input or draws.
        self.motion.begin_pass(&ctx, self.effective_animation_effects());
        // One-time 0.36 -> 0.37 panel persistence migration, before any panel stores or reads state.
        migrate_panel_state(ui);
        // Another tool lets go of a click whose picture is still being found, whether or not its
        // page is drawn to see the change.
        let picks = self.quick_tool == QuickTool::Select;
        for view in &mut self.views {
            view.begin_render_frame();
            if !picks {
                view.pending_pick = None;
            }
        }
        panes::frame(self);
        // Forms' scripts read Highlight fields as `app.runtimeHighlight`.
        let highlight = self.active.and_then(|i| self.views.get(i)).map_or(self.view_defaults.highlight_fields, |v| v.highlight_fields);
        self.session.set_field_highlight(highlight);
        self.sync_titles(&ctx);
        // The accessible window takes the same name, so a screen reader (AT-SPI on Linux, UIA on
        // Windows) can tell it apart (#4614). egui builds the root node afresh every pass.
        ctx.accesskit_node_builder(egui::accesskit_root_id(), |root| root.set_label(self.window_title.as_str()));
        if self.full_screen && self.active.is_some() {
            // Full screen: the page on black, nothing else, as Acrobat's Full Screen Mode (Esc
            // or ⌘L to leave).
            egui::CentralPanel::default().frame(egui::Frame::NONE.fill(egui::Color32::BLACK)).show(ui, |ui| {
                if let Some(i) = self.active {
                    match compare_ui::side_by_side(self, i) {
                        Some((old, new)) => compare_ui::compare_area(self, old, new, ui),
                        None => canvas::document_area(self, i, ui),
                    }
                }
            });
            dialogs::show(self, &ctx);
            // Notices too: a refused field value or a failed save must be seen in full screen.
            self.show_progress(&ctx);
            widgets::toast(self, &ctx);
            self.finish_render_frame(&ctx);
            if let Some(mut control) = self.control.take() {
                control.finish_frame(&ctx, self);
                self.control = Some(control);
            }
            return;
        }
        self.sync_window_frame(&ctx);
        if self.draws_window_frame() {
            window_controls::resize_edges(&ctx);
        }
        self.drop_stale_all_tools();
        // A document can hide the toolbars, the menu and the panels around it in its tab (ISO
        // 32000-2 Table 147); the tab strip stays, and F8 brings the rest back (`viewer_prefs`).
        // Asked after the tab strip, which may bring another document to the front.
        let hidden = if self.classic() {
            classic::top_bars(self, ui);
            self.hidden_interface()
        } else {
            chrome::tab_strip(self, ui);
            let hidden = self.hidden_interface();
            if !hidden.mode_bar(self.native_menu.is_some()) {
                chrome::mode_bar(self, ui);
            }
            hidden
        };
        self.drop_stale_all_tools();
        if !hidden.window_ui {
            side_panels::show(self, ui);
        }
        let t = theme::Tokens::get(&ctx);
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(t.pasteboard)).show(ui, |ui| {
            if self.mode == Mode::AllTools && self.all_tools_full && !hidden.window_ui {
                all_tools_ui::show(self, ui);
            } else {
                panes::page_area(self, ui);
            }
        });
        // FitWindow and CenterWindow, once the document just opened is laid out.
        self.window_preferences_frame(&ctx);
        self.process_pending_edits();
        palette::show(self, &ctx);
        dialogs::show(self, &ctx);
        self.show_progress(&ctx);
        widgets::toast(self, &ctx);
        self.finish_render_frame(&ctx);
        // Screenshots are issued only after a settled pass that really drew the window.
        if let Some(mut control) = self.control.take() {
            control.finish_frame(&ctx, self);
            self.control = Some(control);
        }
    }
}

impl PdfCraftApp {
    /// Whether a modal dialog, the full-screen confirmation prompt, or a native file picker is
    /// currently waiting for the user on the active document.
    pub fn has_blocking_prompt(&self) -> bool {
        self.modal_open() || self.pending_full_screen.is_some() || self.pickers.pending()
    }

    fn dispatch_os_event(&mut self, event: OsEvent) {
        match event {
            OsEvent::Open(paths) => {
                paths.iter().for_each(|p| {
                    self.open_path(p);
                });
            }
            OsEvent::Combine(paths) => self.combine_paths(&paths),
            OsEvent::Print(paths) => {
                paths.iter().for_each(|p| {
                    self.open_path_then(p, Some("print.dialog"));
                });
            }
            OsEvent::SaveFixed(paths) => {
                paths.iter().for_each(|p| {
                    self.open_path_then(p, Some("file.save_fixed"));
                });
            }
            OsEvent::Quit => {}
        }
    }

    fn drain_deferred_os_events(&mut self) {
        while let Some(front) = self.deferred_os_events.front() {
            let blocked = self.has_blocking_prompt()
                || self.pending_doc_then.is_some()
                || !self.deferred_opens.is_empty()
                || self.pending_opens.iter().any(|p| p.then.is_some())
                || (matches!(front, OsEvent::SaveFixed(_))
                    && (self.fixed_pdf_job.is_some() || self.optimize_run.is_some() || self.scan_clean_run.is_some()));
            if blocked {
                break;
            }
            let Some(event) = self.deferred_os_events.pop_front() else { break };
            self.dispatch_os_event(event);
        }
    }
}

/// Why a file can't be used because Create doesn't convert its type, in the interface language.
pub(crate) fn unconvertible_reason() -> &'static str {
    tl!("this file type can't be converted; use a PDF, a PNG, JPEG, TIFF or BMP image, or a .txt file")
}

/// An engine error as the interface says it: in its language where the engine names the kind,
/// otherwise the engine's own words.
pub(crate) fn edit_error_text(error: &pdfcraft_engine::EditError) -> String {
    // The page a user counts, from the engine's 0-based index.
    if let Some(page) = error.missing_page() {
        return i18n::fmt(tl!("page {page} does not exist"), &[("page", &page.saturating_add(1).to_string())]);
    }
    match error {
        pdfcraft_engine::EditError::Unconvertible(name) => {
            i18n::fmt(tl!("Couldn't use {name}: {why}"), &[("name", name), ("why", unconvertible_reason())])
        }
        pdfcraft_engine::EditError::Create(pdfcraft_engine::CreateError::Unsupported(name)) => {
            i18n::fmt(tl!("{name}: use a PNG, JPEG, TIFF or BMP image"), &[("name", name)])
        }
        pdfcraft_engine::EditError::NoDocument => tl!("no such document").to_owned(),
        pdfcraft_engine::EditError::WrongPassword => tl!("the password is incorrect").to_owned(),
        pdfcraft_engine::EditError::NothingToUndo => tl!("nothing to undo").to_owned(),
        pdfcraft_engine::EditError::NothingToRedo => tl!("nothing to redo").to_owned(),
        pdfcraft_engine::EditError::Cancelled => tl!("cancelled").to_owned(),
        pdfcraft_engine::EditError::PrintMemoryLimit { limit_mib, page, approx_pages } => {
            if *approx_pages > 0 {
                i18n::fmt(
                    tl!(
                        "Print as image exceeded the {limit} MiB memory limit (about {pages} pages fit at this DPI). Choose a lower DPI or a smaller page range."
                    ),
                    &[("limit", &limit_mib.to_string()), ("pages", &approx_pages.to_string())],
                )
            } else {
                i18n::fmt(
                    tl!("Print as image exceeded the {limit} MiB memory limit on page {page}. Choose a lower DPI or a smaller page range."),
                    &[("limit", &limit_mib.to_string()), ("page", &page.to_string())],
                )
            }
        }
        pdfcraft_engine::EditError::ScanCleanMemoryLimit { limit_mib, page } => i18n::fmt(
            tl!("Enhancing scans exceeded the {limit} MiB memory limit on page {page}. Choose a smaller page range."),
            &[("limit", &limit_mib.to_string()), ("page", &page.to_string())],
        ),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The mark in the window's title is the document's, whichever tab of it holds the work: in
    /// split view each tab holds typing of its own, and the main pane's tab used to answer alone.
    #[test]
    fn the_title_marks_work_held_by_the_second_pane() {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.open_bytes("form.pdf", None, include_bytes!("../tests/data/form.pdf").to_vec()).unwrap();
        app.split_tab(0, false);
        let ctx = egui::Context::default();
        app.sync_titles(&ctx);
        assert!(app.window_title.starts_with("form.pdf — "), "{}", app.window_title);
        let typed = pdfcraft_engine::FieldValue::Text("typed in the second pane".into());
        app.views[1].pending_edit = Some(pdfcraft_engine::Edit::SetFieldValue { name: "name".into(), value: typed });
        assert!(!app.has_unsaved_work(0) && app.has_unsaved_work(1), "only the second tab holds work");
        app.sync_titles(&ctx);
        assert!(app.window_title.starts_with("form.pdf • — "), "{}", app.window_title);
    }
}
