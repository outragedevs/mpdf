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

    /// A script of `pane` may have changed document `id`: the pane adopts the document as it is
    /// now, before anything the script asks of it is done (a page it added can be gone to), and
    /// the document's other panes catch up when it changed. The view the document is refreshed
    /// through is the script's own, never "the first tab showing it": that left the script's
    /// pane with the old page count whenever it was not the first.
    pub(crate) fn script_edited(&mut self, id: DocId, pane: ScriptPane) {
        let source = self.script_document_view(id, pane).map(ScriptView::index);
        self.document_changed_through(id, source);
    }
}
