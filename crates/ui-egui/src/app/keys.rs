// Upstream's own import, kept so its changes apply here; the names it brings in differ by platform.
#[allow(clippy::wildcard_imports)]
use super::*;
use crate::page_keys::PageKeys;

impl PdfCraftApp {
    pub(super) fn shortcuts(&mut self, ctx: &egui::Context) {
        use egui::Key;
        // "Save changes?" is modal: its keys are its own (⌘D is Don't save there, not Document
        // properties; Escape cancels it rather than clearing a selection), and nothing may run
        // underneath it. They are read here, before the canvas can consume them.
        if self.close_request.is_some() {
            // These dialogs are drawn after the save prompt and own the keyboard while open.
            // Don't let Escape or Return resolve unsaved work underneath one.
            if self.script_pending.as_ref().is_some_and(|pending| pending.has_prompt()) {
                return;
            }
            let covered = self.pending_link.is_some()
                || self.pending_remote_link.is_some()
                || self.pending_full_screen.is_some()
                || self.dialog.is_some()
                || self.unlock_prompt.is_some();
            if !covered && let Some(choice) = dialogs::save_prompt_key(ctx, &mut self.save_prompt_button) {
                self.resolve_close(ctx, choice);
            }
            return;
        }
        // The other dialogs and prompts are modal too (⌘W closed the file behind Preferences,
        // #870).
        if self.modal_open() {
            return;
        }
        if let Some(view) = self.active.and_then(|i| self.views.get_mut(i))
            && view.auto_scroll.escape(ctx)
        {
            return;
        }
        // The in-window menu bar holds the keys while one of its menus is open or it has the
        // keyboard (Alt, F10); a command shortcut has left it already (`logic`) and runs. The
        // chords wait meanwhile: the registered commands', Select all and the view's.
        let chords = !craft_menu::bar::is_open(ctx) && !craft_menu::bar::is_focused(ctx);
        // The pages' own chords (Select all, the view's) don't reach pages something covers: the
        // full-screen and update prompts (a dialog has returned above, and the palette holds the
        // keyboard).
        let page_chords = !self.covers_pages();
        if chords {
            self.registry_shortcuts(ctx);
        }
        // Esc closes one thing at a time: a Combine file shown large, an open menu, or the camera,
        // a selection or the find bar on the page go first, and full screen stays (#5302). With
        // the Esc leaves full screen preference off, only ⌘L / Ctrl+L leaves it.
        // Guard: this runs before the pages do, and takes the key from them. Whatever their own
        // Escape handling would end has to be asked here first (`pages_take_escape`), or the one
        // Esc leaves full screen and leaves that work standing: comments copied onto the pointer
        // stayed there while full screen left.
        if self.full_screen && self.full_screen_escape_exits && self.combine_tab.preview.is_none() {
            if self.pages_take_escape(ctx) {
                // Left to the pages, and looked at again once they have run
                // (`leave_full_screen_on_unanswered_escape`).
                if self.page_keys.pressed(ctx, Key::Escape) {
                    self.escape_left_to_pages = Some(self.escape_work(ctx, self.keyboard_before(ctx)));
                }
            // Taken: the Esc that leaves full screen closes nothing on the page as well.
            } else if self.page_keys.take(ctx, Key::Escape) {
                self.set_full_screen(ctx, false);
            }
        }
        if let Some(i) = self.active {
            if page_chords && chords {
                self.select_all_keys(i, ctx);
            }
            self.tool_keys(i, ctx);
            // Klassisch: Esc on the page closes the open tool, as its row's Close does, once the
            // pages hold nothing of their own for it to end and no field has the keyboard. Not in
            // Read mode, which hides the row and puts the tool down until it ends.
            if self.classic()
                && self.classic_document_shown()
                && self.mode != crate::Mode::Read
                && self.classic_open_tool().is_some()
                && !self.full_screen
                && ctx.memory(|m| m.focused()).is_none()
                && !self.pages_take_escape(ctx)
                && self.page_keys.take(ctx, Key::Escape)
            {
                self.close_classic_tool();
            }
            let keys = self.page_keys;
            if self.quick_tool == QuickTool::EditText
                && let Some(doc) = self.session.get(self.views[i].id).filter(|d| d.allows_modification())
            {
                object_ui::nudge_keys(ctx, keys, &mut self.views[i], doc);
                object_ui::delete_keys(ctx, keys, &mut self.views[i]);
            } else if let Some(doc) = self.session.get(self.views[i].id).filter(|d| d.allows_annotation()) {
                comments::nudge_keys(ctx, keys, &mut self.views[i], &doc.info);
            }
            // A selected field moves with the arrows too (Prepare a form, #2608), before the view
            // turns the page with them.
            if self.is_preparing()
                && let Some(doc) = self.session.get(self.views[i].id).filter(|d| d.allows_modification())
            {
                prepare::nudge_keys(ctx, keys, &mut self.views[i], doc);
            }
            canvas::shortcuts(&mut self.views[i], ctx, keys, chords && page_chords, self.scroll_speed);
            self.clipboard_keys(i, ctx);
            self.image_pick_keys(i, ctx);
        }
    }
}

/// What an Escape could end, as [`PdfCraftApp::escape_work`] finds it. Two of them are equal when
/// an Esc between them ended nothing.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct EscapeWork {
    keyboard: Option<egui::Id>,
    popup: bool,
    tool: QuickTool,
    view: Option<usize>,
    pages: Vec<usize>,
}

impl PdfCraftApp {
    /// Whether an Escape pressed now has something on the pages to close, cancel or deselect:
    /// the one check the Esc that leaves full screen makes, so that Esc ends one thing at a time
    /// and full screen leaves only on an Esc that finds nothing else (#5302).
    ///
    /// It names what the pages' Escape handling acts on, each with the condition its handler
    /// has. A page gesture or mode that Escape ends belongs here, with a row in
    /// `escape_tests::CASES`:
    ///
    /// - an open menu or popup, which closes;
    /// - a text field or another widget that has the keyboard, which gives it up
    ///   ([`Self::keyboard_before`]);
    /// - the view's own ([`DocView::escape_closes_something`]) and the page tools' that need no
    ///   tool to be asked ([`DocView::escape_ends_page_work`]);
    /// - a press held on the pages, which Escape cancels with whatever it was dragging, drawing,
    ///   moving or selecting (`canvas::cancel_on_escape`);
    /// - the fields selected in Prepare a form and its area selection (`prepare::keys`), the
    ///   selected added text or image (`content_ui::keys`);
    /// - a comment or Fill & Sign tool, which Escape drops for Select (`comments::keys`).
    ///
    /// The page grid (Organize) has its own keys and none of the above: there Escape drops the
    /// selected pages.
    ///
    /// A tool that places something at a click (a stamp, a field, a signature's area) is not
    /// dropped by Escape, in full screen or out of it, and is not named: only its press is.
    ///
    /// What is named here and then ends nothing does not keep full screen:
    /// [`Self::leave_full_screen_on_unanswered_escape`].
    pub(crate) fn pages_take_escape(&self, ctx: &egui::Context) -> bool {
        if egui::Popup::is_any_open(ctx) || self.keyboard_before(ctx).is_some() {
            return true;
        }
        let Some(view) = self.active.and_then(|i| self.views.get(i)) else { return false };
        if view.escape_closes_something() {
            return true;
        }
        let doc = self.session.get(view.id);
        if view.organize {
            return !view.selected.is_empty() && doc.is_some_and(|d| d.allows_assembly());
        }
        let held = view.holds_press_for_escape(ctx, self.modal_open());
        let editing_content = self.tool_in_use(LeftPanel::Tool("edit")) || matches!(self.quick_tool, QuickTool::AddText | QuickTool::EditText);
        // As `content_ui::keys` reads it: not while its text is being typed (asked above) or a
        // picture of the page is selected with it, which keeps the keys.
        let content = editing_content
            && view.content.selected.is_some()
            && view.content.draft.is_none()
            && !(self.quick_tool == QuickTool::EditText && view.image_selection.is_some())
            && !canvas::waiting(&view.pending_edit).iter().any(|e| matches!(e, pdfcraft_engine::Edit::EditPageImage { .. }));
        view.escape_ends_page_work()
            || held
            || self.is_preparing() && view.prepare.escape_ends_something()
            || content
            || matches!(self.quick_tool, QuickTool::Comment(_) | QuickTool::Fill(_))
    }

    /// The widget that had the keyboard when this pass began, before its keys were read: a text
    /// field, mostly. An Escape pressed now went to it, as it does outside full screen: egui
    /// has taken the keyboard from it already, and the field's own handling of the key (a
    /// draft dropped, a list closed) runs when it is drawn.
    ///
    /// The widget is the one focused at the end of the last pass, where it was still there at
    /// the start of this one: a field that went with its dialog is not asked.
    fn keyboard_before(&self, ctx: &egui::Context) -> Option<egui::Id> {
        self.keyboard_at_pass_end.filter(|id| ctx.memory(|m| m.had_focus_last_frame(*id)))
    }

    /// Everything an Escape could end, as it stands: taken when an Esc in full screen is left to
    /// the pages, and again once they have run. `keyboard` is the widget that has, or had, the
    /// keyboard.
    fn escape_work(&self, ctx: &egui::Context, keyboard: Option<egui::Id>) -> EscapeWork {
        let view = self.active.and_then(|i| self.views.get(i));
        EscapeWork {
            keyboard,
            popup: egui::Popup::is_any_open(ctx),
            tool: self.quick_tool,
            view: self.active,
            pages: view.map(DocView::escape_work).unwrap_or_default(),
        }
    }

    /// Guard: an Esc in full screen that was left to the pages and ended nothing there leaves
    /// full screen after all, in the same pass. [`Self::pages_take_escape`] says what the pages
    /// would end before they run, and can be wrong about it: a comment's card scrolled out of
    /// the window is not drawn to see the key, a comparison shows in place of the pages, a
    /// document refuses the change. Without this such an Esc did nothing, and neither did the
    /// next: full screen could not be left by the key that leaves it.
    ///
    /// Called once the pages have run, by `finish_render_frame`, which also notes who has the
    /// keyboard for the next pass.
    pub(crate) fn leave_full_screen_on_unanswered_escape(&mut self, ctx: &egui::Context) {
        let now = ctx.memory(|m| m.focused());
        if let Some(before) = self.escape_left_to_pages.take()
            && self.full_screen
            && before == self.escape_work(ctx, now)
        {
            self.set_full_screen(ctx, false);
        }
        self.keyboard_at_pass_end = now;
    }

    /// ⌘A selects all of the document or the page grid, unless a text field or overlay owns the
    /// keyboard.
    fn select_all_keys(&mut self, i: usize, ctx: &egui::Context) {
        use egui::Key;
        let pages_owns_keyboard =
            self.right == Some(RightPanel::Pages) && self.views[i].pages_focus_id.is_some_and(|id| ctx.memory(|m| m.has_focus(id)));
        if self.dialog.is_none()
            && !self.palette_open
            && (pages_owns_keyboard || !ctx.egui_wants_keyboard_input())
            && ctx.input_mut(|input| input.consume_shortcut(&egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, Key::A)))
        {
            let view = &self.views[i];
            // A paragraph or text box open for typing keeps ⌘A for its own text.
            let edit_objects = self.quick_tool == QuickTool::EditText && view.line_editor.is_none() && view.content.draft.is_none();
            if pages_owns_keyboard {
                self.views[i].select_all_pages();
            } else if let Some(doc) = self.session.get(view.id).filter(|d| edit_objects && d.allows_modification()) {
                object_ui::select_all(&mut self.views[i], doc);
            } else if self.is_preparing() {
                if let Some(doc) = self.session.get(self.views[i].id) {
                    prepare::select_all(&mut self.views[i], &doc.form);
                }
            } else {
                self.views[i].select_all();
            }
        }
    }

    /// The quick tools' keys, as in Acrobat: V selects, H pans, and holding Space pans until it
    /// is released. Plain letters, so not while a text field, a form field, a dialog, the palette
    /// or a menu has the keyboard.
    fn tool_keys(&mut self, i: usize, ctx: &egui::Context) {
        use egui::Key;
        let keys = self.page_keys;
        let free = self.dialog.is_none() && !self.palette_open && !ctx.egui_wants_keyboard_input() && self.views[i].forms.focus.is_none();
        let free = free && !keys.over();
        let (plain, space) = (ctx.input(|input| input.modifiers.is_none()), PageKeys::held(ctx, Key::Space));
        if let Some(previous) = self.space_hand
            && !space
        {
            self.space_hand = None;
            if self.quick_tool == QuickTool::Hand {
                self.quick_tool = previous;
            }
        }
        if !free || !plain {
            return;
        }
        if keys.pressed(ctx, Key::V) {
            self.quick_tool = QuickTool::Select;
            self.space_hand = None;
        }
        if keys.pressed(ctx, Key::H) {
            self.quick_tool = QuickTool::Hand;
            self.space_hand = None;
        }
        if space && self.space_hand.is_none() && self.quick_tool != QuickTool::Hand {
            self.space_hand = Some(self.quick_tool);
            self.quick_tool = QuickTool::Hand;
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod escape_tests;
