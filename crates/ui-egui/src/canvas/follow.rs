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

use pdfcraft_engine::{Document, Edit, FieldValue, FormField};

use super::{DocView, QUEUED, all_queued, queue_of};
use crate::page_moves::{PageMoves, Stranded, strand};

/// What is said when something queued was not done.
const NOT_DONE: &str = "The document's pages changed before this could be done. Please do it again.";

impl DocView {
    /// The pages of `doc` as this view shows them from now on: where they are after a change is
    /// read off this. Called when a view of the document is made, and by every other method here.
    pub(crate) fn know_pages(&mut self, doc: &Document) {
        if self.known_pages.is_none() {
            self.known_pages = Some(doc.page_record());
        }
    }

    /// Where the pages this view knew are in `doc`, which it knows from now on. The page tree is
    /// walked only when the document is another version than the view last saw.
    fn page_moves(&mut self, doc: &Document) -> PageMoves {
        let count = doc.info.pages.len();
        match &self.known_pages {
            Some(known) if doc.is_recorded(known) => PageMoves::still(count),
            None => {
                self.known_pages = Some(doc.page_record());
                PageMoves::still(count)
            }
            Some(known) => {
                let now = doc.page_record();
                let moves = PageMoves::from(doc.page_places(known, &now));
                self.known_pages = Some(now);
                moves
            }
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
        let moves = self.page_moves(doc);
        if moves.moved() {
            self.adopt_moved(doc, &moves);
        } else {
            self.comments.follow_change(&doc.info, &moves, &mut self.stranded, true);
            self.document_changed(&doc.info);
        }
        moves.moved()
    }

    /// As [`Self::adopt`] when pages moved, came or went, or can't be told any more (which is
    /// returned), and otherwise nothing: for a change that is told to the view in a narrower way
    /// (one page's comments, the fields), and for a frame's look at the document of a view that
    /// was not told of a change at all. A field's script can move pages whatever the edit was.
    pub(crate) fn catch_up(&mut self, doc: &Document) -> bool {
        if self.known_pages.as_ref().is_some_and(|known| doc.is_recorded(known)) {
            return false;
        }
        let moves = self.page_moves(doc);
        if moves.moved() {
            self.adopt_moved(doc, &moves);
        }
        moves.moved()
    }

    fn adopt_moved(&mut self, doc: &Document, moves: &PageMoves) {
        self.follow_pages(doc, moves);
        let mut stranded = std::mem::take(&mut self.stranded);
        self.comments.follow_change(&doc.info, moves, &mut stranded, false);
        self.stranded = stranded;
        self.document_changed(&doc.info);
    }

    /// The document was replaced by another version of its file through this view (#431): the
    /// view starts afresh ([`Self::document_replaced`]). No page of the old version is known to
    /// be one of the new one, so what was being written is set aside. A form field's typing is
    /// the old version's unsaved change, which the reload was confirmed to discard, and so is an
    /// edit of the form that was waiting to be made of it.
    pub(crate) fn reloaded(&mut self, doc: &Document) {
        self.forms = Default::default();
        let kept = self.pending_edit.take().map(all_queued).unwrap_or_default();
        self.pending_edit = queue_of(kept.into_iter().filter(|edit| !matches!(edit, Edit::SetFieldValue { .. } | Edit::ResetForm { .. })));
        self.follow_document(doc);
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
        let moves = self.page_moves(doc);
        let continuous = self.continuous;
        let forms = std::mem::take(&mut self.forms);
        // A field's typing on its way into the document: the edit and the draft it came from.
        // Any other edit waiting names things of the old version. It is not applied to the new
        // one, and what was typed for it is not dropped.
        let committed = |edit: &Edit| matches!((edit, &forms.committed), (Edit::SetFieldValue { name, .. }, Some(draft)) if *name == draft.name);
        let (queued, dropped): (Vec<Edit>, Vec<Edit>) = self.pending_edit.take().map(all_queued).unwrap_or_default().into_iter().partition(committed);
        let line_editor = self.line_editor.take();
        let draft = self.content.draft.take();
        let fill_text = self.fill_text.take();
        let mut comments = std::mem::take(&mut self.comments);
        let mut measure = std::mem::take(&mut self.measure);
        let camera = self.camera.take();
        self.document_replaced(&doc.info);
        self.continuous = continuous;
        let mut stranded = std::mem::take(&mut self.stranded);
        for dropped in &dropped {
            self.strand_edit(dropped, &doc.form, &mut stranded);
        }
        if !queued.is_empty() {
            self.pending_edit = queue_of(queued);
            self.forms.committed = forms.committed;
        }
        if let Some(focus) = forms.focus {
            crate::forms_ui::follow_draft(self, focus, forms.focused, doc, moves.renumbered(), &mut stranded);
        }
        self.follow_editors(doc, &moves, line_editor, draft, fill_text, &mut stranded);
        comments.follow_change(&doc.info, &moves, &mut stranded, false);
        self.comments = comments;
        measure.follow_pages(&moves);
        self.measure = measure;
        self.camera = camera.and_then(|q| moves.of(q.page).map(|page| crate::camera_ui::CameraQuad { page, grab: None, ..q }));
        self.stranded = stranded;
    }

    /// Sets aside what a person typed for `edit`, which can't be made. A password is discarded
    /// instead, which the notice bar says. `false`: the edit has no typing.
    fn strand_edit(&mut self, edit: &Edit, form: &[FormField], stranded: &mut Vec<Stranded>) -> bool {
        let mut said = false;
        for edit in crate::canvas::single_edits(edit) {
            let typed = edit_text(edit).filter(|text| !text.trim().is_empty());
            if self.is_password_edit(edit, form) {
                let empty = matches!(edit, Edit::SetFieldValue { value: FieldValue::Secret(secret), .. } if secret.is_empty());
                self.password_discarded |= !empty;
                said |= !empty;
            } else if let Some(typed) = typed {
                strand(stranded, typed);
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
    fn typed_in(&self, edit: &Edit) -> Option<String> {
        match (edit, &self.forms.committed) {
            (Edit::SetFieldValue { name, value: FieldValue::Choice(_) }, Some(draft)) if *name == draft.name => Some(draft.text.clone()),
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
        let queued = queued.into_iter().filter(|edit| !self.is_password_edit(edit, &doc.form)).filter_map(|edit| self.typed_in(edit));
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
    fn follow_pages(&mut self, doc: &Document, moves: &PageMoves) {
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
                crate::forms_ui::follow_draft(self, focus, focused, doc, moves.renumbered(), &mut stranded);
            }
        }
        // What was typed.
        let (line_editor, draft, fill_text) = (self.line_editor.take(), self.content.draft.take(), self.fill_text.take());
        self.follow_editors(doc, moves, line_editor, draft, fill_text, &mut stranded);
        if let Some(edit) = self.pending_edit.take() {
            let (edit, lost) = follow_edit(edit, moves);
            self.pending_edit = edit;
            if let Some(lost) = lost
                && !self.strand_edit(&lost, &doc.form, &mut stranded)
            {
                self.comments.notice = Some(NOT_DONE);
            }
        }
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

/// `edit`, queued before the pages moved, for the pages where they are now: (the edit to make,
/// the edit that can't be made). One whose page is gone is not made on another, nor is one that
/// goes by the order of the pages.
fn follow_edit(mut edit: Edit, moves: &PageMoves) -> (Option<Edit>, Option<Edit>) {
    let one = match &mut edit {
        Edit::AddAnnotation(a) => Some(&mut a.page),
        Edit::AddMeasurement(m) => Some(&mut m.page),
        Edit::SetMeasurementScale { page, .. }
        | Edit::AddCustomStamp { page, .. }
        | Edit::AddModel3d { page, .. }
        | Edit::DeleteAnnotation { page, .. }
        | Edit::SetAnnotationContents { page, .. }
        | Edit::ReplyToAnnotation { page, .. }
        | Edit::SetAnnotationStatus { page, .. }
        | Edit::EraseInk { page, .. }
        | Edit::ReplaceText { page, .. }
        | Edit::MarkAnnotation { page, .. }
        | Edit::LockAnnotation { page, .. }
        | Edit::MoveAnnotation { page, .. }
        | Edit::ReshapeAnnotation { page, .. }
        | Edit::SetAnnotationPopup { page, .. }
        | Edit::ResizeAnnotation { page, .. }
        | Edit::StyleAnnotation { page, .. }
        | Edit::FillAnnotation { page, .. }
        | Edit::PartOpacity { page, .. }
        | Edit::FontSizeAnnotation { page, .. }
        | Edit::BorderColorAnnotation { page, .. }
        | Edit::BorderShapeAnnotation { page, .. }
        | Edit::SetAnnotationInfo { page, .. }
        | Edit::AddField { page, .. }
        | Edit::EditTextLine { page, .. }
        | Edit::EditTextBlock { page, .. }
        | Edit::EditPageImage { page, .. }
        | Edit::MoveObjects { page, .. }
        | Edit::DeleteObjects { page, .. }
        | Edit::PrepareText { page, .. }
        | Edit::AddText { page, .. }
        | Edit::AddImage { page, .. }
        | Edit::UpdateContent { page, .. }
        | Edit::DeleteContent { page, .. }
        | Edit::ReplaceImage { page, .. }
        | Edit::PasteObjects { page, .. }
        | Edit::PasteComments { page, .. } => Some(page),
        _ => None,
    };
    if let Some(page) = one {
        return match moves.of(*page) {
            Some(now) => {
                *page = now;
                (Some(edit), None)
            }
            None => (None, Some(edit)),
        };
    }
    match &mut edit {
        // By name, or of the document as a whole.
        Edit::SetFieldValue { .. }
        | Edit::ResetForm { .. }
        | Edit::SetFieldProps { .. }
        | Edit::SetFieldImage { .. }
        | Edit::SetInfo { .. }
        | Edit::DeleteField { .. } => (Some(edit), None),
        // Each on its own.
        Edit::Batch { label, edits } if label == QUEUED => {
            let (kept, lost): (Vec<_>, Vec<_>) = std::mem::take(edits).into_iter().map(|e| follow_edit(e, moves)).unzip();
            (queue_of(kept.into_iter().flatten()), queue_of(lost.into_iter().flatten()))
        }
        // One undo step of several: all of it or nothing.
        Edit::Batch { edits, .. } => {
            let followed: Option<Vec<Edit>> = edits.iter().cloned().map(|e| follow_edit(e, moves).0).collect();
            match followed {
                Some(followed) => {
                    *edits = followed;
                    (Some(edit), None)
                }
                None => (None, Some(edit)),
            }
        }
        _ => (None, Some(edit)),
    }
}
