//! How a view follows its document through a change.
//!
//! Everything a view holds about a page (typing, a selection, a drawing begun) names the page by
//! its index, and a change can delete, insert or move pages, or number every object anew. Two
//! ways of following a change, and both take each thing along with its page
//! ([`crate::page_moves::PageMoves`]), clear it, or set it aside; nothing stays at an index that
//! names another page:
//!
//! - [`DocView::adopt`]: the change came through this view (an edit, Undo, a script's, a save).
//!   The view keeps what it holds.
//! - [`DocView::follow_document`]: it came through another view of the document. The view is
//!   rebuilt, and keeps what the person is working on.
//!
//! An edit that waits in the queue ([`super::queue`]), and what else waits on a click (a trigger,
//! a toggle) is for something of the document as the view last knew it. Each time the view learns
//! of another version, which is the last thing before every queued edit is applied, it is looked
//! at whether that is still there, by its identity and not its name or place
//! ([`Document::follow_edit`]). What is not is not done: text a person typed for it is set
//! aside, and a click is said not to have been done.

use pdfcraft_engine::{Document, Edit, FieldValue, FormField, PagePlaces, PageRecord, TypedAt};

use super::{DocView, all_queued, queue_of};
use crate::forms_ui::Focus;
use crate::page_moves::{PageMoves, Stranded, strand};

/// What is said when something queued was not done.
pub(crate) const NOT_DONE: &str = "The document changed before this could be done. Please do it again.";

/// A change of the document as a view learns of it.
pub(crate) struct Changed {
    moves: PageMoves,
    /// The document as the view knew it and where its pages are now; `None` when the view knows
    /// this version, or knew none.
    from: Option<(PageRecord, PagePlaces)>,
}

impl DocView {
    /// The pages of `doc` as this view shows them from now on: where they are after a change is
    /// read off this. Called when a view of the document is made, and by every other method here.
    pub(crate) fn know_pages(&mut self, doc: &Document) {
        if self.known_pages.is_none() {
            self.known_pages = Some(doc.page_record());
        }
    }

    /// What changed in `doc` since the view knew it, which it knows as it is from now on. The page
    /// tree is walked only when the document is another version than the view last saw.
    fn changed(&mut self, doc: &Document) -> Changed {
        if self.known_pages.as_ref().is_some_and(|known| doc.is_recorded(known)) {
            return Changed { moves: PageMoves::still(doc.info.pages.len()), from: None };
        }
        let now = doc.page_record();
        let from = self.known_pages.take().map(|known| {
            let places = doc.page_places(&known, &now);
            (known, places)
        });
        self.known_pages = Some(now);
        let moves = from.as_ref().map_or_else(|| PageMoves::still(doc.info.pages.len()), |(_, places)| PageMoves::from(places.clone()));
        Changed { moves, from }
    }

    /// What waits on the form or on the queue goes with what it is for, or is not done
    /// (module docs). Everywhere a change is told to the view.
    fn follow_waiting(&mut self, doc: &Document, changed: &Changed) {
        // The document is as the view knows it: an edit waiting may still be for what is not in it.
        let known = || {
            let known = self.known_pages.clone().filter(|_| self.pending_edit.is_some())?;
            let places = doc.page_places(&known, &known);
            Some((known, places))
        };
        let known = if changed.from.is_none() { known() } else { None };
        let Some((before, places)) = changed.from.as_ref().or(known.as_ref()) else { return };
        let mut stranded = std::mem::take(&mut self.stranded);
        let mut not_done = false;
        let mut kept = Vec::new();
        let mut taken = false;
        for edit in self.pending_edit.take().map(all_queued).unwrap_or_default() {
            let draft = self.forms.committed.as_ref().filter(|draft| is_typed_for(&edit, draft));
            let typed = draft.map(|draft| TypedAt { field: draft.obj, widget: draft.at });
            match doc.follow_edit(before, places, edit.clone(), typed) {
                Some(edit) => {
                    taken |= typed.is_some();
                    kept.push(edit);
                }
                None => {
                    // The click that made it did nothing, and neither does its release.
                    if let Edit::SetFieldValue { name, .. } = &edit {
                        self.forms.triggers.retain(|((field, ..), t)| field != name || *t != pdfcraft_engine::FieldTrigger::MouseUp);
                    }
                    let said = self.strand_edit(&edit, before.form(), &mut stranded);
                    self.typing_lost |= said;
                    not_done |= !said;
                }
            }
        }
        self.pending_edit = queue_of(kept);
        self.forms.committed = self.forms.committed.take().filter(|_| taken).map(|draft| now_on(draft, doc, before));
        not_done |= self.follow_triggers(doc, before);
        // A list's row says nothing in another list of options.
        let same_options = |name: &String| {
            let options = |form: &[FormField]| form.iter().find(|f| f.name == *name).map(|f| f.options.clone());
            options(before.form()) == options(&doc.form)
        };
        self.forms.list_anchor = self.forms.list_anchor.take().filter(|(name, _)| same_options(name));
        self.stranded = stranded;
        if not_done {
            self.comments.notice = Some(NOT_DONE);
        }
    }

    /// The pointer triggers waiting to run are for the widgets they were for. Returns whether one
    /// was dropped that a click asked for.
    fn follow_triggers(&mut self, doc: &Document, before: &PageRecord) -> bool {
        let mut dropped = false;
        self.forms.triggers.retain_mut(|((name, object, widget), _)| {
            let was = before.form().iter().find(|f| f.name == *name && pdfcraft_engine::js::field_object_id(f.obj) == *object);
            let now = was.and_then(|was| {
                let now = doc.field_now(before, was)?;
                Some((pdfcraft_engine::js::field_object_id(now.obj), doc.widget_now(before, was, now, *widget)?))
            });
            dropped |= now.is_none();
            if let Some(now) = now {
                (*object, *widget) = now;
            }
            now.is_some()
        });
        dropped
    }

    /// The field being edited, when its pages are where they were: the editor stays on its field
    /// and widget, and closes when they are gone or are others by now.
    fn follow_focus(&mut self, doc: &Document, changed: &Changed) {
        let Some((before, _)) = &changed.from else { return };
        let Some(focus) = self.forms.focus.as_ref() else { return };
        let at = TypedAt { field: focus.obj, widget: focus.at };
        if doc.typed_field_now(before, &focus.name, at).is_some() {
            self.forms.focus = self.forms.focus.take().map(|focus| now_on(focus, doc, before));
        } else if doc.xfa.is_none()
            && let Some(focus) = self.forms.focus.take()
        {
            let focused = self.forms.focused.take();
            let mut stranded = std::mem::take(&mut self.stranded);
            self.close_gone(focus, focused, doc, changed, &mut stranded);
            self.stranded = stranded;
        }
    }

    /// [`crate::forms_ui::follow_draft`], and the toggle a click on the field asked for, which
    /// can't be made when its field is gone.
    fn close_gone(
        &mut self,
        focus: Focus,
        focused: Option<(String, Option<pdfcraft_cos::ObjRef>, usize)>,
        doc: &Document,
        changed: &Changed,
        stranded: &mut Vec<Stranded>,
    ) {
        crate::forms_ui::follow_draft(self, focus, focused, doc, changed.from.as_ref().map(|(before, _)| before), stranded);
        if self.forms.focus.is_none() && std::mem::take(&mut self.forms.toggle) {
            self.comments.notice = Some(NOT_DONE);
        }
    }

    /// The document changed through this view: [`Self::document_changed`], with everything the
    /// view holds taken along with its page. Returns whether pages moved, came or went, or can't
    /// be told any more.
    ///
    /// A script run from the console, a button or a timer, an edit, Undo, and a save all come
    /// here. The view used to keep every index as it was, as long as it was in range: a draft
    /// was written to whatever page a script's `spawn` or a page edit had put there.
    pub(crate) fn adopt(&mut self, doc: &Document) -> bool {
        let changed = self.changed(doc);
        if changed.moves.moved() {
            self.adopt_moved(doc, &changed);
        } else {
            self.follow_waiting(doc, &changed);
            self.follow_focus(doc, &changed);
            self.comments.follow_change(&doc.info, &changed.moves, &mut self.stranded, true);
            self.document_changed(&doc.info);
        }
        changed.moves.moved()
    }

    /// As [`Self::adopt`] when pages moved, came or went, or can't be told any more (which is
    /// returned), and otherwise only what waits and the field being edited
    /// ([`Self::follow_waiting`]): for a change that is told to the view in a narrower way (one
    /// page's comments, the fields), and for a frame's look at the document of a view that was
    /// not told of a change at all. A field's script can move pages whatever the edit was.
    pub(crate) fn catch_up(&mut self, doc: &Document) -> bool {
        if self.known_pages.as_ref().is_some_and(|known| doc.is_recorded(known)) {
            return false;
        }
        let changed = self.changed(doc);
        if changed.moves.moved() {
            self.adopt_moved(doc, &changed);
        } else {
            self.follow_waiting(doc, &changed);
            self.follow_focus(doc, &changed);
        }
        changed.moves.moved()
    }

    fn adopt_moved(&mut self, doc: &Document, changed: &Changed) {
        self.follow_pages(doc, changed);
        let mut stranded = std::mem::take(&mut self.stranded);
        self.comments.follow_change(&doc.info, &changed.moves, &mut stranded, false);
        self.stranded = stranded;
        self.document_changed(&doc.info);
    }

    /// The document was replaced by another version of its file through this view (#431): the
    /// view starts afresh ([`Self::document_replaced`]). No page of the old version is known to
    /// be one of the new one, so what was being written is set aside. A form field's typing is
    /// the old version's unsaved change, which the reload was confirmed to discard, and so is an
    /// edit of the form that was waiting to be made of it.
    pub(crate) fn reloaded(&mut self, doc: &Document) {
        let queued = self.pending_edit.take().map(all_queued).unwrap_or_default();
        let mut stranded = std::mem::take(&mut self.stranded);
        let mut not_done = false;
        for edit in queued.into_iter().filter(|edit| !matches!(edit, Edit::SetFieldValue { .. } | Edit::ResetForm { .. })) {
            not_done |= !self.strand_edit(&edit, &doc.form, &mut stranded);
        }
        self.stranded = stranded;
        self.forms = Default::default();
        self.follow_document(doc);
        if not_done {
            self.comments.notice = Some(NOT_DONE);
        }
    }

    /// Another view of this document changed it (split view: a script, an edit, Undo,
    /// a reload): start afresh as a reload does, keeping the reader's place, so nothing here
    /// points into the old version.
    ///
    /// What the person was typing here is their work, and stays (the rebuild used to drop it,
    /// even when the change was to something else): each editor is looked at against `doc` as
    /// it is now and kept where what it writes to is still there. Those are a form field's
    /// draft and its typing waiting to be applied (`forms_ui::follow_draft`), the page text
    /// box (`ContentView::follow_draft`), the paragraph editor while its paragraph is the one
    /// it opened on, Fill & Sign's text box while its page exists, the comment notes and
    /// pop-ups and a drawing made of clicks (`CommentView::follow_change`), the points being
    /// measured and Camera image's corners. Selections, drags and everything else that
    /// names a place in the old version still start afresh.
    ///
    /// Each of them names its page by index, and the change may have deleted, inserted or
    /// moved pages: every editor goes with its page ([`Self::page_moves`]). Kept at its old
    /// index, a draft was written to whatever
    /// page had that index by then. One whose page is gone (or whose field, paragraph or
    /// comment is) has nowhere to go: what was typed in it is not applied anywhere and not
    /// dropped either, but set aside in `stranded`, which the notice bar shows.
    pub(crate) fn follow_document(&mut self, doc: &Document) {
        let changed = self.changed(doc);
        let continuous = self.continuous;
        // What waits, and what it was typed from.
        self.follow_waiting(doc, &changed);
        let queued = self.pending_edit.take();
        let notice = self.comments.notice.take();
        let forms = std::mem::take(&mut self.forms);
        let line_editor = self.line_editor.take();
        let draft = self.content.draft.take();
        let fill_text = self.fill_text.take();
        let mut comments = std::mem::take(&mut self.comments);
        let mut measure = std::mem::take(&mut self.measure);
        let camera = self.camera.take();
        self.document_replaced(&doc.info);
        self.continuous = continuous;
        let mut stranded = std::mem::take(&mut self.stranded);
        self.pending_edit = queued;
        self.forms.committed = forms.committed;
        self.forms.triggers = forms.triggers;
        self.forms.toggle = forms.toggle;
        let moves = &changed.moves;
        if let Some(focus) = forms.focus {
            self.close_gone(focus, forms.focused, doc, &changed, &mut stranded);
        } else {
            self.forms.toggle = false;
        }
        self.follow_editors(doc, moves, line_editor, draft, fill_text, &mut stranded);
        comments.follow_change(&doc.info, moves, &mut stranded, false);
        comments.notice = self.comments.notice.take().or(comments.notice).or(notice);
        self.comments = comments;
        measure.follow_pages(moves);
        self.measure = measure;
        self.camera = camera.and_then(|q| moves.of(q.page).map(|page| crate::camera_ui::CameraQuad { page, grab: None, ..q }));
        self.stranded = stranded;
    }

    /// Sets aside what a person typed for `edit`, which can't be made. A password is discarded
    /// instead, which the notice bar says. `false`: the edit has no typing. `form` is the form it
    /// was made for.
    fn strand_edit(&mut self, edit: &Edit, form: &[FormField], stranded: &mut Vec<Stranded>) -> bool {
        let mut said = false;
        for edit in crate::canvas::single_edits(edit) {
            let typed = self.typed_in(edit, form).filter(|text| !text.trim().is_empty());
            if self.is_password_edit(edit, form) {
                let empty = matches!(edit, Edit::SetFieldValue { value: FieldValue::Secret(secret), .. } if secret.is_empty());
                self.password_discarded |= !empty;
                said |= !empty;
            } else if let Some(typed) = typed {
                strand(stranded, &typed);
                said = true;
            }
        }
        said
    }

    /// Whether `edit` has a password as its text: it says so itself ([`FieldValue::Secret`]), or
    /// its field is a password field, or was one while the draft the edit came from was typed.
    fn is_password_edit(&self, edit: &Edit, form: &[FormField]) -> bool {
        let Edit::SetFieldValue { name, value } = edit else { return false };
        matches!(value, FieldValue::Secret(_))
            || self.forms.committed.as_ref().is_some_and(|draft| draft.name == *name && draft.password)
            || form.iter().any(|f| f.name == *name && f.has(pdfcraft_engine::field_flags::PASSWORD))
    }

    /// The text a person typed that the single edit `edit` was to put into the document. What was
    /// typed into an editable combo box is a choice, as one picked from its list is.
    /// So is the state a click turns a check box or radio button of `form` to.
    fn typed_in(&self, edit: &Edit, form: &[FormField]) -> Option<String> {
        use pdfcraft_engine::FormFieldKind::{CheckBox, Radio};
        match (edit, &self.forms.committed) {
            (Edit::SetFieldValue { name, .. }, _) if form.iter().any(|f| f.name == *name && matches!(f.kind, CheckBox | Radio)) => None,
            (Edit::SetFieldValue { value: FieldValue::Choice(_), .. }, Some(draft)) if is_typed_for(edit, draft) => Some(draft.text.clone()),
            _ => edit_text(edit).map(str::to_owned),
        }
    }

    /// Whether a password is typed here that `doc` does not have: it goes with this view, as it
    /// is not set aside in another one.
    pub(crate) fn has_typed_password(&self, doc: &Document) -> bool {
        let draft = self.forms.focus.as_ref().is_some_and(|f| f.password && !f.text.is_empty() && not_in(f, doc));
        let emptied = |edit: &Edit| matches!(edit, Edit::SetFieldValue { value: FieldValue::Secret(secret), .. } if secret.is_empty());
        let queued = self.pending_edit.as_ref().map(crate::canvas::single_edits).unwrap_or_default();
        draft || queued.into_iter().any(|edit| self.is_password_edit(edit, &doc.form) && !emptied(edit))
    }

    /// What is typed here that a Save of `doc` would write: fields, page text, Fill & Sign's text,
    /// and an edit waiting to be made; and what was typed in a field that takes it no more, which
    /// the Save would set aside. Not a password, as these texts are set aside where they
    /// are shown.
    pub(crate) fn typing_to_save(&self, doc: &Document) -> Vec<String> {
        let field = self.forms.focus.as_ref().filter(|f| !f.password && not_in(f, doc));
        let queued = self.pending_edit.as_ref().map(crate::canvas::single_edits).unwrap_or_default();
        let queued = queued.into_iter().filter(|edit| !self.is_password_edit(edit, &doc.form)).filter_map(|edit| self.typed_in(edit, &doc.form));
        let texts = [
            self.content.draft.as_ref().filter(|d| d.has_unapplied_typing()).map(|d| d.text.clone()),
            self.line_editor.as_ref().and_then(|ed| ed.typed()).map(str::to_owned),
            self.fill_text.as_ref().map(|t| t.text.clone()),
        ];
        let texts = field.map(|f| f.text.clone()).into_iter().chain(queued).chain(texts.into_iter().flatten());
        texts.filter(|text| !text.trim().is_empty()).collect()
    }

    /// Drops what [`Self::typing_to_save`] says, as Revert was confirmed to: a later Save would
    /// write it into the reverted document. No exit of the field that had the focus runs: a
    /// script changing the document just reverted would only make it unsaved again.
    pub(crate) fn discard_typing(&mut self) {
        self.forms.focus = None;
        self.forms.focused = None;
        self.forms.committed = None;
        self.forms.unbaked.clear();
        self.pending_edit = None;
        self.content.draft = None;
        self.content.select_added = None;
        self.line_editor = None;
        self.fill_text = None;
    }

    /// What was typed here, is in no document and would not be written by a Save either: what was
    /// set aside and not copied, and comments being written.
    pub(crate) fn loose_texts(&self) -> Vec<&str> {
        let aside = self.stranded.iter().filter(|s| !s.copied).map(|s| s.text.as_str());
        aside.chain(self.comments.typed_texts()).collect()
    }

    /// Everything typed here that is in no document, as this view goes and another one of `doc`
    /// stays, but a password ([`Self::has_typed_password`]).
    pub(crate) fn texts_to_hand_over(&self, doc: Option<&Document>) -> Vec<String> {
        let typing = doc.map(|doc| self.typing_to_save(doc)).unwrap_or_default();
        self.loose_texts().into_iter().map(str::to_owned).chain(typing).collect()
    }

    /// The editors on a page go with their pages, or what was typed in them is set aside.
    fn follow_editors(
        &mut self,
        doc: &Document,
        moves: &PageMoves,
        line_editor: Option<crate::edit_text_ui::LineEditor>,
        draft: Option<crate::content_ui::TextDraft>,
        fill_text: Option<crate::fill_sign::TypeBox>,
        stranded: &mut Vec<Stranded>,
    ) {
        let count = doc.info.pages.len();
        let place = |page: usize| moves.of(page).filter(|p| *p < count);
        if let Some(mut ed) = line_editor {
            let page = place(ed.page);
            if let Some(page) = page {
                ed.page = page;
            }
            if page.is_some() && ed.still_on(doc) {
                self.line_editor = Some(ed);
            } else if let Some(typed) = ed.typed() {
                strand(stranded, typed);
            }
        }
        if let Some(mut draft) = draft {
            match place(draft.page) {
                Some(page) => {
                    draft.page = page;
                    self.content.follow_draft(draft, doc.added());
                }
                None if draft.has_unapplied_typing() => strand(stranded, &draft.text),
                None => {}
            }
        }
        if let Some(mut text) = fill_text {
            match place(text.page) {
                Some(page) => {
                    text.page = page;
                    self.fill_text = Some(text);
                }
                None => strand(stranded, &text.text),
            }
        }
    }

    /// Pages of the document moved, came or went through this view (or its objects were
    /// numbered anew, so that its pages can't be told): everything the view holds about a page
    /// goes with it, and goes when the page did. Called before [`Self::document_changed`]. The
    /// comments have their own ([`crate::comments::CommentView::follow_change`]), and the
    /// reading position (the page shown and the scroll) stays where it is.
    fn follow_pages(&mut self, doc: &Document, changed: &Changed) {
        self.follow_waiting(doc, changed);
        let moves = &changed.moves;
        let mut stranded = std::mem::take(&mut self.stranded);
        // A field change lays a dynamic XFA form out again, as pages of new objects, in the
        // middle of the click that left the field: that click and the fields are the form's, by
        // name, and stay.
        let relaid = doc.xfa.is_some();
        if !relaid {
            // What the button is holding was pressed on the page as it was.
            let gesture = self.comments.gesture.take();
            self.cancel_pointer_gestures();
            self.comments.gesture = gesture;
            if let Some(focus) = self.forms.focus.take() {
                let focused = self.forms.focused.take();
                self.close_gone(focus, focused, doc, changed, &mut stranded);
            }
        } else {
            self.follow_focus(doc, changed);
        }
        // What was typed.
        let (line_editor, draft, fill_text) = (self.line_editor.take(), self.content.draft.take(), self.fill_text.take());
        self.follow_editors(doc, moves, line_editor, draft, fill_text, &mut stranded);
        self.applied_editor = None;
        let page = |p: usize| moves.of(p);
        // The page grid's selection, and the gap chosen in it.
        self.selected = self.selected.iter().filter_map(|p| page(*p)).collect();
        self.select_anchor = self.select_anchor.and_then(page);
        self.insert_at = self.insert_at.and_then(|at| match at.checked_sub(1) {
            // The gap after a page is after that page still.
            Some(before) => page(before).map(|p| p.saturating_add(1)),
            None => Some(0),
        });
        self.grid_anchor = None;
        self.grid_reveal = None;
        self.panel_followed = None;
        // Selections on a page.
        self.objects = Default::default();
        self.image_selection = self.image_selection.take().and_then(|s| page(s.page).map(|page| crate::edit_text_ui::ImageSelection { page, ..s }));
        self.picked_image = None;
        self.pending_pick = None;
        self.grouped_text_click = self.grouped_text_click.take().and_then(|(p, at)| page(p).map(|p| (p, at)));
        self.pending_text_open = self.pending_text_open.take().and_then(|(p, key)| page(p).map(|p| (p, key)));
        let pair = |k: (usize, usize)| page(k.0).map(|p| (p, k.1));
        self.content.selected = self.content.selected.and_then(pair);
        self.content.select_added = self.content.select_added.and_then(pair);
        self.links.follow_pages(moves);
        // What waits to be done on a page.
        self.sign.drawn = self.sign.drawn.take().and_then(|(p, rect)| page(p).map(|p| (p, rect)));
        self.fill_signature_page = self.fill_signature_page.and_then(page);
        if let Some((tool, marks, last)) = self.pending_redaction.take() {
            let marks: super::PageMarks = marks.into_iter().filter_map(|(p, quads)| page(p).map(|p| (p, quads))).collect();
            match page(last).or(marks.last().map(|(p, _)| *p)) {
                Some(last) if !marks.is_empty() => self.pending_redaction = Some((tool, marks, last)),
                _ => self.comments.notice = Some(NOT_DONE),
            }
        }
        self.marks_across_pages = self.marks_across_pages.and_then(page);
        self.signature_drag = Default::default();
        self.menu_for = None;
        // Measuring, and Camera image.
        self.measure.follow_pages(moves);
        self.camera = self.camera.and_then(|q| page(q.page).map(|page| crate::camera_ui::CameraQuad { page, grab: None, ..q }));
        self.camera_done = self.camera_done.and_then(|d| page(d.page).map(|page| crate::camera_ui::CameraDone { page, ..d }));
        // What is kept by page.
        self.compare_marks = std::mem::take(&mut self.compare_marks).into_iter().filter_map(|(p, rect, c)| page(p).map(|p| (p, rect, c))).collect();
        self.cut_notice_dismissed = self.cut_notice_dismissed.iter().filter_map(|p| page(*p)).collect();
        self.auto_ocr_tried = self.auto_ocr_tried.iter().filter_map(|p| page(*p)).collect();
        self.auto_ocr_skipped = self.auto_ocr_skipped.iter().filter_map(|(p, g)| page(*p).map(|p| (p, *g))).collect();
        self.auto_ocr_awaiting_models = self.auto_ocr_awaiting_models.iter().filter_map(|(p, g)| page(*p).map(|p| (p, *g))).collect();
        // The pages read before and after, for Previous view and Next view.
        self.back = self.back.iter().filter_map(|p| page(*p)).collect();
        self.forward = self.forward.iter().filter_map(|p| page(*p)).collect();
        self.stranded = stranded;
    }
}

/// Whether the editor `draft` holds something that `doc` doesn't.
fn not_in(draft: &crate::forms_ui::Focus, doc: &Document) -> bool {
    crate::forms_ui::draft_end(draft, &doc.form) != crate::forms_ui::DraftEnd::Unchanged
}

/// The text a person typed that the single edit `edit` was to put into the document: not a
/// password.
fn edit_text(edit: &Edit) -> Option<&str> {
    let text = match edit {
        Edit::AddText { text, .. } => Some(text.text.as_str()),
        Edit::EditTextLine { text, .. }
        | Edit::EditTextBlock { text, .. }
        | Edit::SetAnnotationContents { text, .. }
        | Edit::ReplyToAnnotation { text, .. }
        | Edit::ReplaceText { text, .. } => Some(text.as_str()),
        Edit::UpdateContent { content: pdfcraft_engine::AddedContent::Text(text), .. } => Some(text.text.as_str()),
        Edit::AddAnnotation(a) => Some(a.contents.as_str()),
        Edit::SetFieldValue { value: FieldValue::Text(text), .. } => Some(text.as_str()),
        _ => None,
    };
    text.filter(|text| !text.trim().is_empty())
}

/// Whether `edit` puts what was typed in `draft` into its field.
fn is_typed_for(edit: &Edit, draft: &Focus) -> bool {
    let Edit::SetFieldValue { name, value } = edit else { return false };
    *name == draft.name
        && match value {
            FieldValue::Text(text) => *text == draft.text,
            FieldValue::Secret(secret) => secret.expose() == draft.text,
            FieldValue::Choice(values) => values.iter().all(|value| *value == draft.text),
            _ => false,
        }
}

/// `draft` on the objects that its field and widget of `before` are in `doc`.
fn now_on(mut draft: Focus, doc: &Document, before: &PageRecord) -> Focus {
    let at = TypedAt { field: draft.obj, widget: draft.at };
    if let Some((field, widget)) = doc.typed_field_now(before, &draft.name, at) {
        draft.obj = draft.obj.map(|_| field.obj);
        if let Some(widget) = widget {
            draft.widget = widget;
            draft.at = field.widgets.get(widget).map(|w| w.obj);
        }
    }
    draft
}
