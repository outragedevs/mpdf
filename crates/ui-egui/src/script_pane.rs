//! Which pane a document's script belongs to.
//!
//! Split view shows one document in two panes, each with its own page, zoom, field highlight
//! and field being typed in, and tabs are closed and moved while a script waits at a question.
//! So a script run names its pane by the view's key ([`crate::DocView::view_key`], which lasts
//! for the app's life), never by the tab's index and never by "the first tab showing the
//! document": every run carries a [`ScriptPane`], and the two places that need the view (what
//! the script reads of the viewer, and what it asks the viewer to do) find it here, through
//! [`PdfCraftApp::script_pane`]. The functions that act on a pane for a script take the
//! [`ScriptView`] it returns, which nothing else can make.
//!
//! The rule is checked by `tests::script_code_finds_a_pane_only_here`.

use pdfcraft_engine::DocId;

use crate::PdfCraftApp;

/// The pane a script run belongs to: whose view state it reads, and where what it asks of the
/// viewer is done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScriptPane {
    /// The view with this key: the pane the script was set off in (a click, a focus or pointer
    /// trigger, the console, a page action or timer).
    View(u64),
    /// No pane: the run belongs to the document (the actions around saving and printing, what
    /// a form said while it opened or was reloaded or signed). It reads the pane in front.
    Document,
}

/// A view found for a script run, good for the code that follows at once: tabs move, so it is
/// found again for each use rather than kept. Only [`PdfCraftApp::script_pane`] and
/// [`PdfCraftApp::script_document_view`] make one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScriptView {
    index: usize,
}

impl ScriptView {
    /// The view's place in `PdfCraftApp::views`, now.
    pub(crate) fn index(self) -> usize {
        self.index
    }
}

impl PdfCraftApp {
    /// The pane tab `index` is, for a script set off in it.
    pub(crate) fn script_pane_of(&self, index: usize) -> ScriptPane {
        self.views.get(index).map_or(ScriptPane::Document, |v| ScriptPane::View(v.view_key()))
    }

    /// The view of document `id` that `pane` names, now. A pane that has closed (or shows
    /// another document by now) is `None`: what a script asks of its pane goes with the pane,
    /// and is not done in another one. For [`ScriptPane::Document`], the document's view in
    /// front: the active view when it shows the document, else the first that does.
    pub(crate) fn script_pane(&self, id: DocId, pane: ScriptPane) -> Option<ScriptView> {
        let shows = |i: &usize| self.views.get(*i).is_some_and(|v| v.id == id);
        let index = match pane {
            ScriptPane::View(key) => self.tab_with_key(key).filter(shows),
            ScriptPane::Document => self.active.filter(shows).or_else(|| self.views.iter().position(|v| v.id == id)),
        };
        index.map(|index| ScriptView { index })
    }

    /// As [`Self::script_pane`], for what is about the document rather than the pane and only
    /// needs a view of it (printing, Save As, a notice): when `pane` has closed, the
    /// document's view in front.
    pub(crate) fn script_document_view(&self, id: DocId, pane: ScriptPane) -> Option<ScriptView> {
        self.script_pane(id, pane).or_else(|| self.script_pane(id, ScriptPane::Document))
    }

    /// The pane the next share of document `id`'s page actions belongs to, when `front` is the
    /// pane in front. Actions still waiting from a page change belong to the pane that change
    /// was taken in, for as long as they take: a page can carry more than a frame runs, and
    /// the reader may have clicked into the document's other pane meanwhile. They read their
    /// own pane and what they ask of the viewer is done there, or, once it has closed, not at
    /// all ([`Self::script_pane`]). With none waiting, the next change is `front`'s.
    pub(crate) fn page_actions_pane(&mut self, id: DocId, front: ScriptPane) -> ScriptPane {
        let session = &mut self.session;
        // One still running is the pane's too, and one whose output waits for the next look:
        // what it did is done there. Without the last, an edit or a click that brought the
        // action to its end handed its zoom or its page to whichever pane was in front.
        self.page_action_panes.retain(|doc, _| session.page_actions_unfinished(*doc));
        self.page_action_panes.get(&id).copied().unwrap_or(front)
    }

    /// A share of document `id`'s page actions ran for `pane`: those not done with yet stay
    /// `pane`'s ([`Self::page_actions_pane`]).
    pub(crate) fn page_actions_ran(&mut self, id: DocId, pane: ScriptPane) {
        if self.session.page_actions_unfinished(id) {
            self.page_action_panes.insert(id, pane);
        } else {
            self.page_action_panes.remove(&id);
        }
    }

    /// A script of `pane` ran in document `id`: every view of the document shows what it did.
    /// The one place a script's effect on the views is told to them, for every way a script
    /// runs (a button, a link, the console, a focus or pointer trigger, the actions around
    /// saving and printing, a page action, a timer), so that none of them leaves a pane out.
    ///
    /// With `edited` (the script changed the document, or may have), the script's pane adopts
    /// the document as it is now, before anything the script asks of it is done (a page it
    /// added can be gone to), and the document's other panes catch up when it changed. The
    /// view the document is refreshed through is the script's own, never "the first tab
    /// showing it": that left the script's pane with the old page count whenever it was not
    /// the first.
    ///
    /// What the script only shows another way is how the document looks in every pane, and
    /// the edit generation the per-frame catch-up goes by has not moved, so each of its views
    /// is told here: a layer turned on or off (found by the document's layers generation, so
    /// no caller has to pass it on) draws every page again, and `pages` are those showing a
    /// field a page action or timer showed, hid or gave another icon. A button's script that
    /// only turned a layer refreshed its own pane and left the other one of split view with
    /// the old layers.
    pub(crate) fn script_ran(&mut self, id: DocId, pane: ScriptPane, edited: bool, pages: &[usize]) {
        if edited {
            let source = self.script_document_view(id, pane).map(ScriptView::index);
            self.document_changed_through(id, source);
        }
        if !self.show_layers(id) {
            for view in self.views.iter_mut().filter(|v| v.id == id) {
                for p in pages {
                    view.page_changed(*p);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// The non-test part of a source file.
    fn code(source: &str) -> &str {
        source.split("#[cfg(test)]").next().unwrap_or(source)
    }

    /// Script code finds its pane through [`super::PdfCraftApp::script_pane`] alone. It used to
    /// look for "the first view showing the document", or keep a tab's index, in a dozen
    /// places: in split view that was the other pane, and after a tab moved or closed it was
    /// any pane at all.
    #[test]
    fn script_code_finds_a_pane_only_here() {
        let script_dialog = include_str!("script_dialog.rs");
        let js_ui = include_str!("workflows/js_ui.rs");
        for (file, source) in [("script_dialog.rs", script_dialog), ("workflows/js_ui.rs", js_ui)] {
            let code = code(source);
            for lookup in ["v.id ==", "views.iter()", "views.iter_mut()", "tab_with_key", "asking_tab"] {
                assert!(!code.contains(lookup), "{file} looks a view up with `{lookup}`: ask `script_pane` for it");
            }
        }
        // The entries to a document's scripts take the pane, not a tab's index.
        for (file, source) in [("script_dialog.rs", script_dialog), ("workflows/js_ui.rs", js_ui), ("editing.rs", include_str!("editing.rs"))] {
            assert!(!code(source).contains("from: Option<usize>"), "{file} passes a script's pane as an index");
        }
    }
}
