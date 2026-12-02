//! What a document's scripts read of the viewer, and the layers they turn in it. Every script
//! runs because of something the reader does (`why/live-scripts-off.md`): a button, a link, the
//! console, a field being filled in.

use pdfcraft_js::Request;

use crate::{DocId, Document, Session};

/// The document's layers as scripts see them (`getOCGs`), in the viewer's order.
fn js_layers(info: &pdfcraft_render::DocInfo) -> Vec<pdfcraft_js::Layer> {
    info.layers.iter().map(|l| pdfcraft_js::Layer { name: l.name.clone(), on: l.visible, initial: l.initial }).collect()
}

/// Which layer is at each place scripts are told of ([`js_layers`]).
pub(crate) fn layer_places(doc: &Document) -> Vec<(u32, u16)> {
    doc.info.layers.iter().map(|l| l.id).collect()
}

/// Turn layers on or off as a script set them (`ocg.state`), as the Layers panel does: how the
/// document is shown, not the document. A script names a layer by its place when it was started
/// (`places`); the edit it set off may have brought layers in since.
pub(crate) fn set_layers(doc: &mut Document, places: &[(u32, u16)], layers: &[(usize, bool)]) {
    let mut changed = false;
    for (place, on) in layers {
        if let Some(id) = places.get(*place)
            && let Some(l) = doc.info.layers.iter_mut().find(|l| l.id == *id)
            && l.visible != *on
        {
            l.visible = *on;
            changed = true;
        }
    }
    if changed {
        crate::layers::use_layer_choices(doc);
    }
}

/// Give a script run about to start what it reads of the viewer: the zoom, the layers, and
/// the page being read ([`Document::js_page`]). The one place a script gets them, for every
/// way a script runs (the console, a button's or field's script, an edit's calculations), so
/// that none of them reads a page of its own.
pub(crate) fn tell_view(doc: &Document, script: &mut pdfcraft_js::DocInfo) {
    ScriptView::of(doc).tell(&doc.info, script);
}

/// What [`tell_view`] tells of a document, for a caller that holds the document's working file
/// while it builds the script run (an edit).
#[derive(Clone, Copy)]
pub(crate) struct ScriptView {
    zoom: f64,
    page: usize,
}

impl ScriptView {
    pub(crate) fn of(doc: &Document) -> Self {
        Self { zoom: doc.js_zoom, page: doc.js_page }
    }

    pub(crate) fn tell(self, info: &pdfcraft_render::DocInfo, script: &mut pdfcraft_js::DocInfo) {
        script.zoom = self.zoom;
        // A page that has left since (deleted pages) is the last one there is.
        script.page = self.page.min(script.num_pages.saturating_sub(1));
        script.layers = js_layers(info);
    }
}

/// The page the last of `requests` that goes to one asks for (`this.pageNum = n`).
pub(crate) fn last_page(requests: &[Request]) -> Option<usize> {
    requests.iter().rev().find_map(|r| match r {
        Request::GoToPage(page) => Some(*page),
        _ => None,
    })
}

impl Document {
    /// What the viewer's own renderer reads this document's pages with: [`Document::display`]
    /// goes with it. For text that is put beside what the viewer read itself (a copy that covers
    /// pages the view has not read yet), so both come from the page as it is shown: the layers
    /// as they are turned now, comments hidden or not. Guard: it allows installed fonts, so it is
    /// never for a raster that is saved, printed or handed to a tool; those use the document's
    /// own configuration.
    pub fn viewer_config(&self) -> pdfcraft_render::RenderConfig {
        crate::display_config(&self.config)
    }
}

impl Session {
    /// Document `id` is read at page `page` (0-based) by a caller that is no viewer: a tool
    /// that ran a link on that page, or a script that went there. The next script reads it as
    /// `this.pageNum`, whichever way it runs. A viewer tells the page its pane shows before every
    /// script ([`Session::set_javascript_view`]), and that page stands: nothing is recorded here.
    pub(crate) fn read_at(&mut self, id: DocId, page: usize) {
        if let Some(doc) = self.docs.iter_mut().find(|d| d.id == id)
            && !doc.js_view_told
        {
            doc.js_page = page;
        }
    }
}

#[cfg(test)]
#[path = "script_view_tests.rs"]
mod tests;
