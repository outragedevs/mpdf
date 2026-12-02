//! What full screen remembers between frames: whether the current page is on screen yet, and the
//! pointer, which hides while it stays still. A page's transition (`/Trans`) and display time
//! (`/Dur`) are not played: mPDF has no presentation mode (`why/removed-features.md`).

use egui::Pos2;

use super::DocView;

/// Seconds the pointer stays still before full screen hides it.
pub(crate) const HIDE_POINTER_AFTER: f64 = 3.0;

/// What full screen remembers between frames.
#[derive(Default)]
pub(crate) struct Presenter {
    /// The page wholly in view: its raster (or why it can't be drawn) is in.
    shown: Option<usize>,
    /// Where the pointer last moved to, and when.
    pointer: Option<(Pos2, f64)>,
}

impl Presenter {
    /// Whether `page` is the page wholly in view: not while it waits for its raster, nor in the
    /// frame that turns to it (this frame's [`frame`] hasn't caught up yet).
    pub(crate) fn settled_on(&self, page: usize) -> bool {
        self.shown == Some(page)
    }
}

/// One frame of full screen for `view`, after its pages were drawn: note when the current page is
/// on screen. Returns whether the pointer has been still long enough to hide: the caller hides it
/// once the page has chosen its cursor, which would otherwise show it again over a link.
pub(super) fn frame(view: &mut DocView, ctx: &egui::Context, now: f64, pointer: Option<Pos2>) -> bool {
    let page = view.current;
    if view.presenter.shown != Some(page) {
        // On screen once drawn, not while it still says Rendering… (or at once for a page the
        // renderer can't draw, which never will be). In two-page view that is every page of the
        // spread.
        let drawn = |p: &usize| view.pages.contains_key(p) || view.errors.contains_key(p);
        let ready = drawn(&page) && view.screen_rects.iter().all(|(p, _)| drawn(p));
        view.presenter.shown = ready.then_some(page);
    }

    // The pointer hides once it has been still for a while, and comes back when it moves.
    match pointer {
        None => view.presenter.pointer = None,
        Some(p) if view.presenter.pointer.map(|(q, _)| q) != Some(p) => view.presenter.pointer = Some((p, now)),
        Some(_) => {}
    }
    let Some((_, since)) = view.presenter.pointer else { return false };
    let left = since + HIDE_POINTER_AFTER - now;
    if left > 0.0 {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(left));
    }
    left <= 0.0
}
