//! Text that was typed and is in no document: set aside as the place it was typed in is gone
//! (`DocView::stranded`), or a comment still being written. A Save does not write it and crash
//! recovery does not hold it (that keeps documents), so a view does not close over the only copy:
//! another view of the document takes it over, or the person copies or discards it first.

use pdfcraft_engine::{DocId, Edit};

use super::{CloseRequest, PdfCraftApp};
use crate::DocView;

/// Said with the texts, and when a step that may set more aside is not done, once there are many.
pub(crate) const TOO_MUCH: &str = "Copy or discard the text that was set aside before pages are removed or steps undone.";

/// Whether `edit` removes pages, and with them the place of what is typed on them.
fn removes_pages(edit: &Edit) -> bool {
    match edit {
        Edit::DeletePages { .. } | Edit::ReplacePages { .. } => true,
        Edit::Batch { edits, .. } => edits.iter().any(removes_pages),
        _ => false,
    }
}

/// The question asked before text that is in no document goes with its view.
pub(crate) struct LooseTexts {
    /// The texts, each once.
    pub texts: Vec<String>,
    /// The tabs asked about.
    pub tabs: Vec<usize>,
}

impl PdfCraftApp {
    /// The texts that are gone for good when tab `index` closes: those no other tab of its
    /// document has set aside too.
    pub(crate) fn texts_lost_with(&self, index: usize) -> Vec<&str> {
        let Some(view) = self.views.get(index) else { return Vec::new() };
        let twins = || self.views.iter().enumerate().filter(|(i, v)| *i != index && v.id == view.id);
        view.loose_texts().into_iter().filter(|text| !twins().any(|(_, v)| v.stranded.iter().any(|s| s.text == **text))).collect()
    }

    /// Whether a comment is being written in tab `index`.
    pub(crate) fn has_comment_typing(&self, index: usize) -> bool {
        self.views.get(index).is_some_and(|v| !v.comments.typed_texts().is_empty())
    }

    /// Whether any tab holds text that is in no document.
    pub(crate) fn has_loose_texts(&self) -> bool {
        self.views.iter().any(|v| !v.loose_texts().is_empty())
    }

    /// Whether closing every tab would lose anything: unsaved work, or text in no document.
    pub(crate) fn asks_before_closing_all(&self) -> bool {
        self.first_dirty().is_some() || self.has_loose_texts()
    }

    /// The texts close request `req` is to be asked about first, if any.
    pub(crate) fn loose_texts_of(&self, req: CloseRequest) -> Option<LooseTexts> {
        let tabs: Vec<usize> = match req {
            CloseRequest::Tab(id) => self.asking_tab(id).into_iter().collect(),
            CloseRequest::Quit | CloseRequest::All => (0..self.views.len()).collect(),
        };
        let mut texts: Vec<String> = Vec::new();
        for &i in &tabs {
            let here = match req {
                CloseRequest::Tab(_) => self.texts_lost_with(i),
                // Every view goes, so a text in two of them goes too: it is asked about once.
                CloseRequest::Quit | CloseRequest::All => self.views.get(i).map(DocView::loose_texts).unwrap_or_default(),
            };
            for text in here {
                if !texts.iter().any(|t| t == text) {
                    texts.push(text.to_owned());
                }
            }
        }
        (!texts.is_empty()).then_some(LooseTexts { texts, tabs })
    }

    /// The answer to the question about `asked`: copied to the clipboard, or discarded. What was
    /// copied stays set aside, in case the close is called off at a later question.
    pub(crate) fn answer_loose_texts(&mut self, ctx: &egui::Context, asked: &LooseTexts, copy: bool) {
        if copy {
            ctx.copy_text(asked.texts.join("\n\n"));
        }
        let ids: Vec<DocId> = asked.tabs.iter().filter_map(|&i| self.views.get(i)).map(|v| v.id).collect();
        for (i, view) in self.views.iter_mut().enumerate() {
            if asked.tabs.contains(&i) {
                let written: Vec<String> = view.comments.typed_texts().into_iter().map(str::to_owned).collect();
                view.comments.drop_texts();
                for text in written {
                    crate::page_moves::strand(&mut view.stranded, &text);
                }
            }
            if !ids.contains(&view.id) {
                continue;
            }
            let answered = |text: &str| asked.texts.iter().any(|t| t == text);
            if copy {
                view.stranded.iter_mut().filter(|s| answered(&s.text)).for_each(|s| s.copied = true);
            } else {
                view.stranded.retain(|s| !answered(&s.text));
            }
        }
    }

    /// `view` was removed: what was typed in it and is in no document is set aside in another
    /// view of its document. A password is discarded, which that view says.
    pub(crate) fn hand_over_texts(&mut self, view: &DocView) {
        let doc = self.session.get(view.id);
        let texts = view.texts_to_hand_over(doc);
        let password = view.password_discarded || doc.is_some_and(|doc| view.has_typed_password(doc));
        if let Some(stays) = self.views.iter_mut().find(|v| v.id == view.id) {
            stays.password_discarded |= password;
            texts.iter().for_each(|text| crate::page_moves::strand(&mut stays.stranded, text));
        }
    }

    /// The active tab and its document, for `edit` to be made in; `None` also when the edit waits
    /// ([`Self::too_much_set_aside`]).
    pub(crate) fn edit_target(&mut self, edit: &Edit) -> Option<(usize, DocId)> {
        let target = self.active_ids()?;
        (!removes_pages(edit) || !self.too_much_set_aside(target.1)).then_some(target)
    }

    /// Whether a step that may set typing of document `id` aside waits, as a view of it has set
    /// plenty aside and holds more typing. Says so.
    pub(crate) fn too_much_set_aside(&mut self, id: DocId) -> bool {
        let Some(doc) = self.session.get(id) else { return false };
        let full = self
            .views
            .iter()
            .filter(|v| v.id == id)
            .any(|v| crate::page_moves::is_plenty(&v.stranded) && (!v.comments.typed_texts().is_empty() || !v.typing_to_save(doc).is_empty()));
        if full {
            self.notify_tr(TOO_MUCH);
        }
        full
    }
}
