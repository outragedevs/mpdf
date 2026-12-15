//! Split view (`view.split-window`): the main window's page area in two panes, and which pane
//! shows each tab.
//!
//! Every tab is a [`DocView`](crate::DocView) in `PdfCraftApp::views`, and its [`Place`] says where
//! it shows. The window's tab strip holds the [`Place::Main`] tabs; split view adds a second pane,
//! to the right or below, with a small strip of its own ([`Place::Second`]). Each pane shows the
//! tab of it that was active last, and `PdfCraftApp::active` is the tab of the pane last clicked:
//! menus, keyboard shortcuts and the side panels act on it.
//!
//! One document can show in both panes at once (page 2 beside page 40): two views with one
//! `DocId`. The document, its edits and its undo history are the session's, so an edit made in one
//! view is the other's too ([`PdfCraftApp::settle_panes`] refreshes the other view), while each view
//! keeps its own scroll, zoom and selection. Closing one of them closes only that view.
//!
//! Nothing here is kept across restarts: the second pane's tabs are ordinary tabs, so the last
//! session reopens them in the one strip, unsplit.

use std::collections::{HashMap, HashSet};

use egui::{Pos2, Rect, Sense, Stroke, vec2};
use pdfcraft_engine::DocId;

use crate::theme::Tokens;
use crate::{CloseRequest, PdfCraftApp};

/// Where a tab is shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Place {
    /// The window's tab strip and page area (the left or top pane when split).
    #[default]
    Main,
    /// The second pane of split view (right or bottom).
    Second,
}

/// A tab's place among the panes (`DocView::pane`).
#[derive(Clone, Debug)]
pub(crate) struct ViewPane {
    /// This view among all of the app's views, unique for the app's life: two views of one
    /// document keep their own scroll position and floating bars under it (`DocView::view_key`).
    pub(crate) key: u64,
    /// Where the tab shows.
    pub(crate) place: Place,
    /// Whether `place` was chosen yet (a new tab opens in the pane the user was working in).
    pub(crate) placed: bool,
    /// When this tab was last the active one (each pane shows its latest).
    pub(crate) shown_seq: u64,
    /// The document's render queue was last set for both of its views at once.
    pub(crate) shared: bool,
}

impl Default for ViewPane {
    fn default() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self { key: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed), place: Place::Main, placed: false, shown_seq: 0, shared: false }
    }
}

/// The page area in two panes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Split {
    /// The second pane is below the first (Split down) rather than beside it (Split right).
    pub down: bool,
    /// The first pane's share of the page area.
    pub fraction: f32,
}

impl Split {
    fn new(down: bool) -> Self {
        Self { down, fraction: 0.5 }
    }
}

/// How far the divider between the panes may go, as a share of the page area.
const FRACTION: std::ops::RangeInclusive<f32> = 0.15..=0.85;
/// The divider's width, and the height of the second pane's tab strip.
const DIVIDER: f32 = 1.0;
const PANE_STRIP: f32 = 30.0;

/// How far past any edge of the window (in egui points) a dragged tab must travel before
/// releasing it opens the tab in a new window instead of reordering or splitting.
pub(crate) const TEAR_OFF_MARGIN: f32 = 24.0;

/// Where a dragged tab goes if it is let go now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TabDrop {
    /// Its own strip: it moves along it (the strip does that).
    Strip,
    /// The other pane.
    Pane(Place),
    /// The right half of a page area that isn't split: split right with it.
    SplitRight,
    /// Past the window's edges: detach into a new independent mPDF window.
    NewWindow,
}

/// Split view's state: see the module docs.
#[derive(Default)]
pub struct Panes {
    /// Split view, while it is on.
    pub split: Option<Split>,
    /// The latest [`ViewPane::shown_seq`] handed out.
    top_seq: u64,
    /// The pane of the tab active last: a new tab opens there.
    focus: Place,
    /// The main tab strip and the page area, last frame.
    pub(crate) main_strip: Option<Rect>,
    pub(crate) page_rect: Option<Rect>,
    /// Each open document's edit generation as last seen.
    generations: HashMap<DocId, u64>,
    /// Each open document's layers generation as its scripts' views last saw it
    /// ([`PdfCraftApp::layers_turned`]).
    layer_generations: HashMap<DocId, u64>,
    /// The pane being drawn now (for what belongs to one pane only).
    pub(crate) drawing: Place,
    /// Where a dragged tab would land, painted over the page area this frame.
    pub(crate) drop_hint: Option<Rect>,
}

impl Panes {
    /// An egui id for something drawn once per pane (the floating tools bar): the main pane keeps
    /// the plain id.
    pub(crate) fn area_id(&self, name: &'static str) -> egui::Id {
        match self.drawing {
            Place::Main => egui::Id::unique(name),
            place => egui::Id::unique((name, place)),
        }
    }
}

/// The two panes and the divider between them, in `area`.
fn layout(area: Rect, split: Split) -> (Rect, Rect, Rect) {
    let f = if split.fraction.is_finite() { split.fraction.clamp(*FRACTION.start(), *FRACTION.end()) } else { 0.5 };
    if split.down {
        let y = (area.top() + area.height() * f).round();
        (
            Rect::from_min_max(area.min, egui::pos2(area.right(), y)),
            Rect::from_min_max(egui::pos2(area.left(), y), egui::pos2(area.right(), y + DIVIDER)),
            Rect::from_min_max(egui::pos2(area.left(), y + DIVIDER), area.max),
        )
    } else {
        let x = (area.left() + area.width() * f).round();
        (
            Rect::from_min_max(area.min, egui::pos2(x, area.bottom())),
            Rect::from_min_max(egui::pos2(x, area.top()), egui::pos2(x + DIVIDER, area.bottom())),
            Rect::from_min_max(egui::pos2(x + DIVIDER, area.top()), area.max),
        )
    }
}

impl PdfCraftApp {
    /// The tabs shown in `place`, in their strip's order (indexes into `views`).
    pub fn tabs_in(&self, place: Place) -> Vec<usize> {
        self.views.iter().enumerate().filter(|(_, v)| v.pane.place == place).map(|(i, _)| i).collect()
    }

    /// The tab `place` shows: the active tab when it is there, else the one active there last.
    /// `None` for the main pane while Home (or Combine files) shows.
    pub fn pane_front(&self, place: Place) -> Option<usize> {
        if let Some(a) = self.active
            && self.views.get(a).is_some_and(|v| v.pane.place == place)
        {
            return Some(a);
        }
        if place == Place::Main && self.active.is_none() {
            return None;
        }
        self.latest_in(place)
    }

    /// The tab of `place` active last (the first one when none has been).
    fn latest_in(&self, place: Place) -> Option<usize> {
        self.views
            .iter()
            .enumerate()
            .filter(|(_, v)| v.pane.place == place)
            .max_by_key(|(i, v)| (v.pane.shown_seq, std::cmp::Reverse(*i)))
            .map(|(i, _)| i)
    }

    /// Where tab `index` shows.
    pub fn place_of(&self, index: usize) -> Option<Place> {
        self.views.get(index).map(|v| v.pane.place)
    }

    /// Whether another tab shows the same document as tab `index`.
    pub(crate) fn has_twin(&self, index: usize) -> bool {
        let Some(id) = self.views.get(index).map(|v| v.id) else { return false };
        self.views.iter().enumerate().any(|(k, v)| k != index && v.id == id)
    }

    /// The tab with view key `key` ([`crate::DocView::view_key`]).
    pub(crate) fn tab_with_key(&self, key: u64) -> Option<usize> {
        self.views.iter().position(|v| v.pane.key == key)
    }

    fn active_key(&self) -> Option<u64> {
        self.active.and_then(|i| self.views.get(i)).map(|v| v.pane.key)
    }

    /// Bring forward the tab `place` shows (a click in that pane).
    pub fn activate_place(&mut self, place: Place) {
        if self.active.and_then(|i| self.views.get(i)).is_some_and(|v| v.pane.place == place) {
            return;
        }
        if let Some(i) = self.latest_in(place) {
            self.active = Some(i);
            self.combine_tab.focused = false;
        }
    }

    /// Keep the panes consistent, once a frame before anything is drawn and before every change
    /// here: new tabs go to the pane the user was working in, a pane left without tabs ends split
    /// view, the views of a document changed through another view catch up, and the active tab
    /// becomes its pane's latest.
    pub(crate) fn settle_panes(&mut self) {
        let split = self.panes.split.is_some();
        let focus = if split { self.panes.focus } else { Place::Main };
        for v in &mut self.views {
            if !v.pane.placed {
                v.pane.place = focus;
                v.pane.placed = true;
            }
            if v.pane.place == Place::Second && !split {
                v.pane.place = Place::Main;
            }
        }
        if split {
            let has = |p: Place| self.views.iter().any(|v| v.pane.place == p);
            if !has(Place::Main) || !has(Place::Second) {
                self.unsplit();
            }
        }
        self.sync_views();
        if let Some(v) = self.active.and_then(|i| self.views.get_mut(i)) {
            self.panes.focus = v.pane.place;
            if v.pane.shown_seq != self.panes.top_seq || self.panes.top_seq == 0 {
                self.panes.top_seq = self.panes.top_seq.saturating_add(1);
                v.pane.shown_seq = self.panes.top_seq;
            }
        }
    }

    /// Document `id` was changed through tab `source` by something that knows which tab that
    /// was (a script, which runs in one pane of split view: `PdfCraftApp::script_ran`).
    /// That tab adopts the document as after an edit of its own, at once, since what follows
    /// may go to a page the change added; the document's other tabs start afresh at the same
    /// place when it really is another version than the tabs last saw, keeping what is being
    /// typed in them (`DocView::follow_document`).
    ///
    /// [`Self::sync_views`] does this once a frame for a change whose tab it has to guess (the
    /// active one, else the first): the guess is wrong for a script in a pane that is not the
    /// first, when the tab that was refreshed by hand was the first. So the version is
    /// recorded here, and the per-frame pass finds nothing left to do.
    pub(crate) fn document_changed_through(&mut self, id: pdfcraft_engine::DocId, source: Option<usize>) {
        let Some(doc) = self.session.get(id) else { return };
        let generation = doc.edit_generation();
        let edited = self.panes.generations.insert(id, generation).is_none_or(|g| g != generation);
        for (j, v) in self.views.iter_mut().enumerate() {
            if v.id != id {
                continue;
            }
            if Some(j) == source {
                v.adopt(doc);
            } else if edited {
                v.follow_document(doc);
            }
        }
    }

    /// Every view of document `id` was just brought up to date: [`Self::sync_views`] has nothing
    /// left to do for this version.
    pub(crate) fn views_know(&mut self, id: pdfcraft_engine::DocId) {
        if let Some(doc) = self.session.get(id) {
            self.panes.generations.insert(id, doc.edit_generation());
        }
    }

    /// Whether a layer of document `id` was turned on or off since this was last asked
    /// (`Document::layers_generation`): the document is drawn another way in every view,
    /// and its edit generation, which [`Self::sync_views`] goes by, has not moved.
    pub(crate) fn layers_turned(&mut self, id: pdfcraft_engine::DocId) -> bool {
        let Some(now) = self.session.get(id).map(|d| d.layers_generation()) else { return false };
        self.panes.layer_generations.insert(id, now).unwrap_or(0) != now
    }

    /// The layers shown of document `id` changed, or may have: every view of it draws its
    /// pages again, when they did ([`Self::layers_turned`]). The one place the views are told,
    /// for every way a layer is turned (the Layers panel, a link's or a button's set-layer
    /// action, a script, the control channel): each of them used to refresh the view it acted
    /// in, which left the other pane of split view showing the old layers. Returns whether
    /// they changed.
    pub(crate) fn show_layers(&mut self, id: pdfcraft_engine::DocId) -> bool {
        let turned = self.layers_turned(id);
        if turned {
            self.views.iter_mut().filter(|v| v.id == id).for_each(|v| v.invalidate_content());
        }
        turned
    }

    /// The Layers panel's eye, and the control channel's `layer`: show or hide layer `layer`
    /// of document `id` in every view of it.
    pub(crate) fn turn_layer(&mut self, id: pdfcraft_engine::DocId, layer: usize, visible: bool) {
        self.session.set_layer_visible(id, layer, visible);
        self.show_layers(id);
    }

    /// The Layers panel's Reset: the layers as the document sets them, in every view of it.
    pub(crate) fn reset_layers(&mut self, id: pdfcraft_engine::DocId) {
        self.session.reset_layers(id);
        self.show_layers(id);
    }

    /// A document changed through one of its views (an edit, Undo, a reload): its other view
    /// starts afresh at the same place, as after a reload, keeping what is being typed in it
    /// (`DocView::follow_document`).
    fn sync_views(&mut self) {
        let mut seen = HashSet::new();
        for k in 0..self.views.len() {
            let Some(id) = self.views.get(k).map(|v| v.id) else { continue };
            if !seen.insert(id) {
                continue;
            }
            // Layers turned by something that did not say so itself.
            self.show_layers(id);
            let Some(doc) = self.session.get(id) else { continue };
            let generation = doc.edit_generation();
            let before = self.panes.generations.insert(id, generation);
            let shared = self.views.iter().filter(|v| v.id == id).count() > 1;
            if before.is_none_or(|g| g == generation) || !shared {
                // The view the change came through, or a first look at the document.
                for v in self.views.iter_mut().filter(|v| v.id == id) {
                    v.know_pages(doc);
                    v.catch_up(doc);
                }
                continue;
            }
            // The view the change came through: the active one, else the first (as the code that
            // made the change finds a document's tab).
            let acting = self.active.filter(|&a| self.views.get(a).is_some_and(|v| v.id == id)).unwrap_or(k);
            for (j, v) in self.views.iter_mut().enumerate() {
                if v.id != id {
                    continue;
                }
                if j == acting {
                    v.know_pages(doc);
                    v.catch_up(doc);
                } else {
                    v.follow_document(doc);
                }
            }
        }
        self.panes.generations.retain(|id, _| seen.contains(id));
        self.panes.layer_generations.retain(|id, _| seen.contains(id));
    }

    /// Move tab `from` along its strip: `to` is where it lands among the strip's tabs (`slots`, the
    /// strip's tabs in order, from first to last; `chrome::drop_index`). In split view a strip
    /// holds only some of the tabs, so this goes by the tab it lands next to rather than by index
    /// in `views`.
    pub(crate) fn move_tab_in_strip(&mut self, from: usize, slots: &[(usize, Rect)], to: usize) {
        let others: Vec<usize> = slots.iter().map(|(i, _)| *i).filter(|&i| i != from).collect();
        let (anchor, before) = match others.get(to) {
            Some(&a) => (a, true),
            None => match others.last() {
                Some(&a) => (a, false),
                None => return,
            },
        };
        if from >= self.views.len() || slots.iter().position(|(i, _)| *i == from) == Some(to) {
            return;
        }
        let Some(anchor) = self.views.get(anchor).map(|v| v.pane.key) else { return };
        let active = self.active_key();
        let view = self.views.remove(from);
        let Some(a) = self.tab_with_key(anchor) else {
            self.views.insert(from.min(self.views.len()), view);
            return;
        };
        let at = if before { a } else { a.saturating_add(1) };
        self.views.insert(at.min(self.views.len()), view);
        self.active = active.and_then(|k| self.tab_with_key(k));
    }

    /// Remove tab `index` but not its document, which another tab still shows. When it was the
    /// active tab, that other tab of the document becomes active. Nobody asks about what was
    /// typed in it, so that is set aside in the other one.
    fn drop_view(&mut self, index: usize) {
        let Some((key, id)) = self.views.get(index).map(|v| (v.pane.key, v.id)) else { return };
        let active = self.active_key();
        let view = self.views.remove(index);
        self.hand_over_texts(&view);
        self.active = if active == Some(key) { self.views.iter().position(|v| v.id == id) } else { active.and_then(|k| self.tab_with_key(k)) };
    }

    /// Tab `index`'s right-click Split right (or Split down). The tab the main pane shows gets a
    /// second view in the second pane (the same document, twice); another tab moves there (two
    /// documents side by side). A tab of the second pane only turns the split.
    pub fn split_tab(&mut self, index: usize, down: bool) {
        self.settle_panes();
        let Some(place) = self.place_of(index) else { return };
        match place {
            Place::Second => {
                if let Some(s) = self.panes.split.as_mut() {
                    s.down = down;
                }
                self.active = Some(index);
            }
            Place::Main => {
                let alone = self.tabs_in(Place::Main).len() <= 1;
                let shown = self.pane_front(Place::Main) == Some(index) || (self.active.is_none() && self.latest_in(Place::Main) == Some(index));
                match self.panes.split.as_mut() {
                    Some(s) => s.down = down,
                    None => self.panes.split = Some(Split::new(down)),
                }
                if shown || alone {
                    self.show_twin(index, Place::Second);
                } else {
                    self.move_tab_to(index, Place::Second);
                }
            }
        }
    }

    /// Show tab `index`'s document in `place` too (a second view of it), or bring forward the
    /// view of it already there.
    fn show_twin(&mut self, index: usize, place: Place) {
        let Some(view) = self.views.get(index) else { return };
        let id = view.id;
        if let Some(there) = self.views.iter().position(|v| v.id == id && v.pane.place == place) {
            self.active = Some(there);
            return;
        }
        let Some(doc) = self.session.get(id) else { return };
        let mut twin = view.twin(&doc.info);
        twin.know_pages(doc);
        twin.pane.place = place;
        twin.pane.placed = true;
        self.views.push(twin);
        self.active = Some(self.views.len() - 1);
    }

    /// View ▸ Split (⌘\): split the current document into two panes, or end split view.
    pub fn toggle_split(&mut self) {
        self.settle_panes();
        if self.panes.split.is_some() {
            self.unsplit();
        } else if let Some(i) = self.active {
            self.split_tab(i, false);
        }
    }

    /// End split view: the second pane's tabs join the main strip, except second views of
    /// documents the main pane has open already, which close.
    pub fn unsplit(&mut self) {
        self.panes.split = None;
        for i in (0..self.views.len()).rev() {
            let Some((id, place)) = self.views.get(i).map(|v| (v.id, v.pane.place)) else { continue };
            if place != Place::Second {
                continue;
            }
            if self.views.iter().any(|v| v.id == id && v.pane.place == Place::Main) {
                self.drop_view(i);
            } else if let Some(v) = self.views.get_mut(i) {
                v.pane.place = Place::Main;
            }
        }
    }

    /// Move tab `index` to `place` and make it active. A pane that shows its document already
    /// keeps the view it has, and the moving one closes. Returns the tab's index afterwards.
    pub fn move_tab_to(&mut self, index: usize, place: Place) -> Option<usize> {
        let (id, key, from) = self.views.get(index).map(|v| (v.id, v.pane.key, v.pane.place))?;
        if from == place {
            self.active = Some(index);
            return Some(index);
        }
        if place == Place::Second && self.panes.split.is_none() {
            self.panes.split = Some(Split::new(false));
        }
        if let Some(there) = self.views.iter().position(|v| v.id == id && v.pane.place == place && v.pane.key != key) {
            let keep = self.views.get(there).map(|v| v.pane.key);
            self.drop_view(index);
            self.active = keep.and_then(|k| self.tab_with_key(k));
            return self.active;
        }
        if let Some(v) = self.views.get_mut(index) {
            v.pane.place = place;
            v.pane.placed = true;
        }
        self.active = Some(index);
        self.combine_tab.focused = false;
        Some(index)
    }

    /// Quitting or File ▸ Close all with unsaved documents: one tab per document first, so each
    /// document is asked about once (a tab with typing of its own stays, to be asked about).
    fn one_tab_per_document(&mut self) {
        for i in (0..self.views.len()).rev() {
            let Some(id) = self.views.get(i).map(|v| v.id) else { continue };
            if self.views.iter().take(i).any(|v| v.id == id) && !self.has_unsaved_typing(i) && !self.has_comment_typing(i) {
                self.drop_view(i);
            }
        }
    }

    /// The tabs, one per document (the last session lists each file once).
    pub(crate) fn first_views(&self) -> impl Iterator<Item = &crate::DocView> {
        self.views.iter().enumerate().filter(|(i, v)| !self.views.iter().take(*i).any(|w| w.id == v.id)).map(|(_, v)| v)
    }

    /// Whether closing tab `index` asks about unsaved changes first: the document's changes are
    /// asked about by its last tab only (another tab of it keeps them open); typing a tab holds
    /// of its own, by that tab. So is text that is in no document.
    pub(crate) fn asks_before_closing(&self, index: usize) -> bool {
        let unsaved = if self.has_twin(index) { self.has_unsaved_typing(index) } else { self.has_unsaved_work(index) };
        unsaved || !self.texts_lost_with(index).is_empty()
    }

    /// The tab that comes forward when the active tab closes (it was at `index`, in `place`, and
    /// is gone from `views`): the one that took its place in the same strip, else the strip's last,
    /// else the tab the other pane shows.
    pub(crate) fn after_close(&self, place: Place, index: usize) -> Option<usize> {
        let tabs = self.tabs_in(place);
        tabs.iter().copied().find(|&i| i >= index).or_else(|| tabs.last().copied()).or_else(|| match place {
            Place::Main if self.panes.split.is_some() => self.latest_in(Place::Second),
            Place::Main => None,
            Place::Second => self.latest_in(Place::Main),
        })
    }

    /// Where a tab dragged from `from`'s strip lands if let go at `pos`: past the window's edges
    /// (with another tab remaining and multi-window launching available) into a new window, the
    /// other pane, the right half of a page area that isn't split, or else its own strip.
    pub(crate) fn drop_target(&self, pos: Pos2, from: Place, window: Rect) -> TabDrop {
        if self.views.len() > 1
            && self.new_window_launcher.is_some()
            && window.is_positive()
            && pos.x.is_finite()
            && pos.y.is_finite()
            && !window.expand(TEAR_OFF_MARGIN).contains(pos)
        {
            return TabDrop::NewWindow;
        }
        if from != Place::Main && self.panes.main_strip.is_some_and(|r| r.contains(pos)) {
            return TabDrop::Pane(Place::Main);
        }
        let Some(page) = self.panes.page_rect.filter(|r| r.contains(pos)) else { return TabDrop::Strip };
        match self.panes.split {
            Some(split) => {
                let (first, _, second) = layout(page, split);
                if second.contains(pos) && from != Place::Second {
                    TabDrop::Pane(Place::Second)
                } else if first.contains(pos) && from != Place::Main {
                    TabDrop::Pane(Place::Main)
                } else {
                    TabDrop::Strip
                }
            }
            None if pos.x >= page.center().x => TabDrop::SplitRight,
            None => TabDrop::Strip,
        }
    }

    /// The area a [`TabDrop`] would fill, for the hint drawn while dragging.
    pub(crate) fn drop_hint_rect(&self, drop: TabDrop) -> Option<Rect> {
        let page = self.panes.page_rect?;
        match drop {
            TabDrop::Pane(p) => {
                let split = self.panes.split?;
                let (first, _, second) = layout(page, split);
                Some(if p == Place::Second { second } else { first })
            }
            TabDrop::SplitRight => Some(Rect::from_min_max(egui::pos2(page.center().x, page.top()), page.max)),
            TabDrop::Strip | TabDrop::NewWindow => None,
        }
    }

    /// Let tab `index` go at `drop`.
    pub(crate) fn drop_tab(&mut self, index: usize, drop: TabDrop) {
        match drop {
            TabDrop::Strip | TabDrop::NewWindow => {}
            TabDrop::Pane(place) => {
                self.move_tab_to(index, place);
            }
            TabDrop::SplitRight => self.split_tab(index, false),
        }
    }

    /// Calls `visit` once for each tab on screen now: what each visible pane shows (and a
    /// comparison's other half), without allocating.
    pub(crate) fn for_each_view_on_screen(&self, mut visit: impl FnMut(usize)) {
        let mut seen = [None; 3];
        let mut count = 0_usize;
        let mut add = |i: Option<usize>| {
            if let Some(i) = i
                && seen.get(..count).is_some_and(|prev| !prev.contains(&Some(i)))
                && let Some(slot) = seen.get_mut(count)
            {
                *slot = Some(i);
                count += 1;
                visit(i);
            }
        };
        let main = if self.full_screen { self.active } else { self.pane_front(Place::Main) };
        add(main);
        add(main.and_then(|i| crate::compare_ui::side_by_side(self, i)).map(|(old, _)| old));
        if !self.full_screen && self.panes.split.is_some() {
            add(self.pane_front(Place::Second));
        }
    }

    /// The tabs on screen now: what each pane shows (and a comparison's other half).
    pub(crate) fn views_on_screen(&self) -> Vec<usize> {
        let mut shown = Vec::new();
        self.for_each_view_on_screen(|i| shown.push(i));
        shown
    }
}

/// Once a frame, before anything is drawn: the panes settle (and a quit or Close all asks about
/// each document once).
pub(crate) fn frame(app: &mut PdfCraftApp) {
    if matches!(app.close_request, Some(CloseRequest::Quit | CloseRequest::All)) {
        app.one_tab_per_document();
    }
    app.settle_panes();
}

/// The page area: the main pane's tab (Home or Combine files while it has none, a comparison's
/// two halves), or split view's two panes.
pub(crate) fn page_area(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    app.panes.page_rect = Some(ui.max_rect());
    app.panes.drawing = Place::Main;
    if let Some(hint) = app.panes.drop_hint.take() {
        let t = Tokens::get(ui.ctx());
        let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("pane-drop-hint")));
        painter.rect(hint.shrink(4.0), 6.0, t.accent.gamma_multiply(0.12), Stroke::new(2.0, t.accent), egui::StrokeKind::Inside);
    }
    let main = app.pane_front(Place::Main);
    match app.panes.split.and_then(|s| Some((s, app.pane_front(Place::Second)?))) {
        Some((split, second)) => split_area(app, split, main, second, ui),
        None => main_pane(app, main, ui),
    }
}

/// What the main pane shows: tab `main`, or Home or Combine files while it has none.
fn main_pane(app: &mut PdfCraftApp, main: Option<usize>, ui: &mut egui::Ui) {
    match main {
        None if app.combine_showing() => crate::combine_ui::page(app, ui),
        None => crate::home::show(app, ui),
        Some(index) => match crate::compare_ui::side_by_side(app, index) {
            Some((old, new)) => crate::compare_ui::compare_area(app, old, new, ui),
            None => crate::canvas::document_area(app, index, ui),
        },
    }
}

/// Whether a press this frame began in `rect` on the page area itself, or on one of the floating
/// bars of the view drawn there (not on a dialog, menu or panel over it).
fn pressed_in(ui: &egui::Ui, rect: Rect, place: Place, view: Option<&crate::DocView>) -> bool {
    let Some(pos) = ui.input(|i| if i.pointer.any_pressed() { i.pointer.press_origin() } else { None }) else { return false };
    if !rect.contains(pos) {
        return false;
    }
    match ui.ctx().layer_id_at(pos) {
        None => true,
        Some(layer) => {
            let quick = if place == Place::Main { egui::Id::unique("quick-bar") } else { egui::Id::unique(("quick-bar", place)) };
            layer == ui.layer_id()
                || [quick, egui::Id::unique("camera-bar")].contains(&layer.id)
                || view.is_some_and(|v| egui::Id::unique(("find-bar", v.view_key())) == layer.id)
        }
    }
}

/// Split view: the main pane, the divider and the second pane with its strip. A press in a pane
/// makes it the active one before it is drawn, so the click acts there.
fn split_area(app: &mut PdfCraftApp, split: Split, main: Option<usize>, second: usize, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let area = ui.max_rect();
    let (first, divider, other) = layout(area, split);
    if !app.modal_open() && !app.palette_open {
        // (While Home shows in the main pane, a click there stays on Home.)
        if main.is_some() && pressed_in(ui, first, Place::Main, main.and_then(|i| app.views.get(i))) {
            app.activate_place(Place::Main);
        } else if pressed_in(ui, other, Place::Second, app.views.get(second)) {
            app.activate_place(Place::Second);
        }
    }
    // The divider, dragged to share the area differently.
    let grab = if split.down { divider.expand2(vec2(0.0, 3.0)) } else { divider.expand2(vec2(3.0, 0.0)) };
    let response = ui.interact(grab, ui.scope_id().with("pane-divider"), Sense::drag());
    if response.hovered() || response.dragged() {
        ui.ctx().set_cursor_icon(if split.down { egui::CursorIcon::ResizeVertical } else { egui::CursorIcon::ResizeHorizontal });
    }
    if response.dragged()
        && let Some(p) = ui.ctx().pointer_latest_pos()
        && let Some(s) = app.panes.split.as_mut()
    {
        let f = if split.down { (p.y - area.top()) / area.height().max(1.0) } else { (p.x - area.left()) / area.width().max(1.0) };
        if f.is_finite() {
            s.fraction = f.clamp(*FRACTION.start(), *FRACTION.end());
        }
    }
    ui.painter().rect_filled(divider, 0.0, if response.dragged() || response.hovered() { t.accent } else { t.divider });
    let active = app.active.and_then(|i| app.views.get(i)).map(|v| v.pane.place);
    pane(app, ui, first, Place::Main, main, active == Some(Place::Main));
    pane(app, ui, other, Place::Second, Some(second), active == Some(Place::Second));
}

/// One pane of split view: the second has its own tab strip above its page area.
fn pane(app: &mut PdfCraftApp, ui: &mut egui::Ui, rect: Rect, place: Place, front: Option<usize>, active: bool) {
    let t = Tokens::get(ui.ctx());
    let salt = if place == Place::Second { "second-pane" } else { "main-pane" };
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt(salt));
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    let body = if place == Place::Second {
        let strip = Rect::from_min_size(rect.min, vec2(rect.width(), PANE_STRIP));
        crate::chrome::pane_tab_strip(app, &mut child, strip, place);
        Rect::from_min_max(egui::pos2(rect.left(), strip.bottom()), rect.max)
    } else {
        rect
    };
    // The strip may have closed or moved a tab just now: look the pane's tab up again (a pane
    // left empty ends split view next frame).
    let front = if place == Place::Second { app.pane_front(place) } else { front.filter(|&i| i < app.views.len()) };
    let mut body_ui = child.new_child(egui::UiBuilder::new().max_rect(body).id_salt("body"));
    body_ui.set_clip_rect(body.intersect(ui.clip_rect()));
    app.panes.drawing = place;
    match (place, front) {
        (Place::Main, _) => main_pane(app, front, &mut body_ui),
        (Place::Second, Some(index)) => crate::canvas::document_area(app, index, &mut body_ui),
        (Place::Second, None) => {}
    }
    app.panes.drawing = Place::Main;
    // The active pane is marked along its top edge, on the pane's own layer after its pages: over
    // them, and under every menu, popup and floating bar (#7010). A layer of its own, which no
    // area owns, is drawn after every area of its order, so the line crossed open menus.
    if active {
        let edge = Rect::from_min_size(rect.min, vec2(rect.width(), 2.0));
        child.painter().rect_filled(edge, 0.0, t.accent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_panes_share_the_area_and_the_divider_stays_inside() {
        let area = Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(1000.0, 600.0));
        let (a, d, b) = layout(area, Split { down: false, fraction: 0.5 });
        assert_eq!(a.right(), d.left());
        assert_eq!(d.right(), b.left());
        assert_eq!(b.right(), 1000.0);
        let (a, _, b) = layout(area, Split { down: true, fraction: 2.0 });
        assert!(a.height() <= 600.0 * 0.85 + 1.0 && b.height() > 0.0, "a fraction past the end is held back");
        let (a, _, _) = layout(area, Split { down: false, fraction: f32::NAN });
        assert_eq!(a.width(), 500.0, "a fraction that isn't a number shares evenly");
    }

    /// A PDF of `objs`, numbered from 1 (the first is the catalog).
    fn pdf(objs: &[String]) -> Vec<u8> {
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

    /// [`counting_form`] in split view, the second pane in front.
    fn split_form() -> (crate::PdfCraftApp, pdfcraft_engine::DocId) {
        let mut app = crate::PdfCraftApp::new();
        app.open_bytes("counting.pdf", None, counting_form()).unwrap();
        let id = app.views[0].id;
        app.split_tab(0, false);
        app.settle_panes();
        assert_eq!((app.views.len(), app.active), (2, Some(1)), "the second pane is in front");
        (app, id)
    }

    /// One page with the text fields `name` ("old") and `other` ("0").
    fn counting_form() -> Vec<u8> {
        pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 6 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> >>"
                .to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
            "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 6 0 R] >>".into(),
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /V (old) /Rect [20 250 180 270] /P 3 0 R /F 4 >>".into(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (other) /V (0) /Rect [20 200 180 220] /P 3 0 R /F 4 >>".into(),
        ])
    }

    /// The reader opens `field`'s editor in tab `tab` and, with `typed`, types that there.
    fn edit_field(app: &mut crate::PdfCraftApp, tab: usize, field: &str, typed: Option<&str>) {
        let id = app.views[tab].id;
        let mut focus = crate::forms_ui::open_focus(app.session.get(id).unwrap().form.iter().find(|f| f.name == field).unwrap(), 0);
        if let Some(typed) = typed {
            focus.text = typed.into();
        }
        app.views[tab].forms.focused = Some((focus.name.clone(), focus.obj, focus.widget));
        app.views[tab].forms.focus = Some(focus);
    }

    fn draft(app: &crate::PdfCraftApp, tab: usize) -> Option<&str> {
        app.views[tab].forms.focus.as_ref().map(|f| f.text.as_str())
    }

    fn value(app: &crate::PdfCraftApp, id: pdfcraft_engine::DocId, field: &str) -> String {
        app.session.get(id).unwrap().form.iter().find(|f| f.name == field).unwrap().value.join("")
    }

    /// A script of one pane of split view changes a field while the reader has typed in the other
    /// pane. That pane is rebuilt around the changed document, and the typing stays: a draft
    /// typed into is kept as typed (in the field the script changed, too), and an untouched one
    /// shows the field's new value. The rebuild dropped the editor with whatever was typed in
    /// it, even when the script changed another field.
    #[test]
    fn a_script_in_one_pane_keeps_the_draft_typed_in_the_other() {
        for (field, typed, expected) in [("name", Some("typed"), "typed"), ("other", Some("typed"), "typed"), ("other", None, "1")] {
            let (mut app, id) = split_form();
            edit_field(&mut app, 0, field, typed);
            console(&mut app, "var f = getField('other'); f.value = String(Number(f.value) + 1);");
            assert_eq!(value(&app, id, "other"), "1", "the second pane's script changed the form");
            assert_eq!(draft(&app, 0), Some(expected), "{field}, typed: {typed:?}");
            assert_eq!(app.views[0].forms.focused.as_ref().map(|f| f.0.as_str()), Some(field), "the focus has not moved: no second enter runs");
        }
    }

    /// The same for a change that is no script's (an edit made through the other pane, which
    /// the per-frame pass tells this pane of), and for the other editors a pane holds: Fill &
    /// Sign's text box and the Comments panel's boxes keep what was typed. A field deleted or
    /// made read-only meanwhile closes its editor; one a script hid closes as it does on
    /// losing the focus, with what was typed on its way into the document.
    #[test]
    fn an_edit_through_one_pane_keeps_what_is_typed_in_the_other() {
        use pdfcraft_engine::{Edit, FieldValue};
        let typing = |app: &mut crate::PdfCraftApp| {
            edit_field(app, 0, "name", Some("typed"));
            app.views[0].fill_text = Some(crate::fill_sign::TypeBox {
                page: 0,
                at: [10.0, 10.0],
                text: "on the page".into(),
                size: crate::fill_sign::TEXT_SIZE,
                color: [0.0; 3],
                border: crate::fill_sign::TextBorder::NONE,
                comb_pitch: None,
                focus: false,
            });
            app.views[0].comments.add_box = "a note".into();
        };
        let (mut app, _) = split_form();
        typing(&mut app);
        assert!(app.apply_edit(Edit::SetFieldValue { name: "other".into(), value: FieldValue::Text("changed".into()) }));
        app.settle_panes();
        assert_eq!(draft(&app, 0), Some("typed"));
        assert_eq!(app.views[0].fill_text.as_ref().map(|t| t.text.as_str()), Some("on the page"));
        assert_eq!(app.views[0].comments.add_box, "a note");
        // The field being typed into is changed through the other pane: the typing stays, and
        // an untouched editor shows the new value.
        assert!(app.apply_edit(Edit::SetFieldValue { name: "name".into(), value: FieldValue::Text("theirs".into()) }));
        app.settle_panes();
        assert_eq!(draft(&app, 0), Some("typed"));
        edit_field(&mut app, 0, "name", None);
        assert!(app.apply_edit(Edit::SetFieldValue { name: "name".into(), value: FieldValue::Text("newer".into()) }));
        app.settle_panes();
        assert_eq!(draft(&app, 0), Some("newer"));

        // Read-only by now: nothing can be written to it, so what was typed is set aside.
        let (mut app, _) = split_form();
        typing(&mut app);
        let props = pdfcraft_engine::FieldProps { read_only: Some(true), ..Default::default() };
        assert!(app.apply_edit(Edit::SetFieldProps { name: "name".into(), props: Box::new(props) }));
        app.settle_panes();
        assert_eq!((draft(&app, 0), app.views[0].pending_edit.is_some()), (None, false));
        assert_eq!(app.views[0].stranded.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), ["typed"]);

        // Gone: the editor closes.
        let (mut app, _) = split_form();
        typing(&mut app);
        assert!(app.apply_edit(Edit::DeleteField { name: "name".into() }));
        app.settle_panes();
        assert_eq!((draft(&app, 0), app.views[0].pending_edit.is_some(), app.views[0].forms.focused.is_some()), (None, false, false));

        // Hidden by a script of the other pane: what was typed is committed, an untouched
        // editor only closes.
        for typed in [true, false] {
            let (mut app, id) = split_form();
            edit_field(&mut app, 0, "name", typed.then_some("typed"));
            app.session.run_javascript_target(id, "getField('name').display = display.hidden;", None, None).unwrap();
            assert!(app.session.get(id).unwrap().form.iter().find(|f| f.name == "name").unwrap().widgets[0].hidden);
            app.script_ran(id, crate::script_pane::ScriptPane::View(app.views[1].view_key()), true);
            assert_eq!(draft(&app, 0), None, "typed: {typed}");
            let queued = matches!(&app.views[0].pending_edit, Some(Edit::SetFieldValue { name, value: FieldValue::Text(t) }) if name == "name" && t == "typed");
            assert_eq!((queued, app.views[0].forms.committed.is_some()), (typed, typed), "typed: {typed}");
            // A further change through the other pane leaves the queued typing in place.
            assert!(app.apply_edit(Edit::SetFieldValue { name: "other".into(), value: FieldValue::Text("more".into()) }));
            app.settle_panes();
            assert_eq!(app.views[0].pending_edit.is_some(), typed, "typed: {typed}");
        }
    }

    /// Three pages, each with a paragraph ("Page 1"…), a text field (`f1`…) and a note with no
    /// name of its own, the second thing in the page's `/Annots`: by their places the three
    /// notes are alike, as the three paragraphs are. The field `both` has a widget on each of
    /// the first two pages.
    fn three_pages() -> Vec<u8> {
        let mut objs = vec![
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [9 0 R 10 0 R 11 0 R 16 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 12 0 R >> >> >> >>"
                .to_string(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 /MediaBox [0 0 200 300] >>".into(),
        ];
        for k in 0..3 {
            let more = match k {
                0 => " 17 0 R",
                1 => " 18 0 R",
                _ => "",
            };
            objs.push(format!(
                "<< /Type /Page /Parent 2 0 R /Contents {} 0 R /Resources << /Font << /Helv 12 0 R >> >> /Annots [{} 0 R {} 0 R{more}] >>",
                6 + k,
                9 + k,
                13 + k
            ));
        }
        for k in 1..=3 {
            let text = format!("BT /Helv 12 Tf 20 150 Td (Page {k}) Tj ET");
            objs.push(format!("<< /Length {} >>\nstream\n{text}\nendstream", text.len()));
        }
        for k in 1..=3 {
            objs.push(format!("<< /Type /Annot /Subtype /Widget /FT /Tx /T (f{k}) /V (v{k}) /Rect [20 250 180 270] /P {} 0 R /F 4 >>", 2 + k));
        }
        objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into());
        for k in 1..=3 {
            objs.push(format!("<< /Type /Annot /Subtype /Text /Contents (note {k}) /Rect [20 50 40 70] /P {} 0 R /F 4 >>", 2 + k));
        }
        objs.push("<< /FT /Tx /T (both) /V (same) /Kids [17 0 R 18 0 R] >>".into());
        objs.push("<< /Type /Annot /Subtype /Widget /Parent 16 0 R /Rect [20 200 180 220] /P 3 0 R /F 4 >>".into());
        objs.push("<< /Type /Annot /Subtype /Widget /Parent 16 0 R /Rect [20 200 180 220] /P 4 0 R /F 4 >>".into());
        pdf(&objs)
    }

    /// What the first pane of [`three_pages`] in split view holds unfinished, each thing on the
    /// second page: a field's draft, a paragraph being rewritten, new page text, Fill & Sign's
    /// text box, a note being edited in the panel and a reply typed in its pop-up.
    const TYPED: [&str; 6] = ["typed field", "typed paragraph", "typed text", "typed fill", "typed note", "typed reply"];

    fn type_box(page: usize) -> crate::fill_sign::TypeBox {
        crate::fill_sign::TypeBox {
            page,
            at: [10.0, 10.0],
            text: TYPED[3].into(),
            size: crate::fill_sign::TEXT_SIZE,
            color: [0.0; 3],
            border: crate::fill_sign::TextBorder::NONE,
            comb_pitch: None,
            focus: false,
        }
    }

    fn type_on_the_second_page(view: &mut crate::DocView, editor: crate::edit_text_ui::LineEditor) {
        view.line_editor = Some(editor);
        view.content.draft = Some(crate::content_ui::TextDraft {
            page: 1,
            index: None,
            rect: [10.0, 10.0, 100.0, 30.0],
            text: TYPED[2].into(),
            style: crate::content_ui::default_style(),
            focus: false,
            selection: None,
            typing_from: None,
        });
        view.fill_text = Some(type_box(1));
        view.comments.editing = Some((1, 1, TYPED[4].into()));
        view.comments.popup_reply = Some((1, 1, TYPED[5].into()));
    }

    fn typing_on_the_second_page() -> (crate::PdfCraftApp, pdfcraft_engine::DocId) {
        let mut app = crate::PdfCraftApp::new();
        app.open_bytes("three.pdf", None, three_pages()).unwrap();
        let id = app.views[0].id;
        app.split_tab(0, false);
        app.settle_panes();
        assert_eq!((app.views.len(), app.active), (2, Some(1)), "the second pane is in front");
        let doc = app.session.get(id).unwrap();
        assert_eq!(doc.info.annotations.iter().map(|a| (a.page, a.index)).collect::<Vec<_>>(), [(0, 1), (1, 1), (2, 1)]);
        let editor = crate::edit_text_ui::LineEditor::typing_on(doc, 1, 0, TYPED[1]).expect("the second page has a paragraph");
        edit_field(&mut app, 0, "f2", Some(TYPED[0]));
        type_on_the_second_page(&mut app.views[0], editor);
        (app, id)
    }

    /// The page each of the first pane's editors is on, in the order of [`TYPED`]; `None`: closed.
    fn pages_typed_on(app: &crate::PdfCraftApp, id: pdfcraft_engine::DocId) -> [Option<usize>; 6] {
        let view = &app.views[0];
        let form = &app.session.get(id).unwrap().form;
        let field = view.forms.focus.as_ref().and_then(|focus| {
            let f = crate::forms_ui::focused_field(focus, form)?;
            assert_eq!(focus.text, TYPED[0]);
            f.widgets.get(focus.widget)?.page
        });
        [
            field,
            view.line_editor.as_ref().map(|ed| ed.page),
            view.content.draft.as_ref().map(|d| d.page),
            view.fill_text.as_ref().map(|t| t.page),
            view.comments.editing.as_ref().map(|(p, ..)| *p),
            view.comments.popup_reply.as_ref().map(|(p, ..)| *p),
        ]
    }

    /// While something is typed on the second page in one pane, the other pane deletes the page
    /// before it, inserts one before it, or moves it: everything typed goes with its page, found
    /// by the page's object. Each editor kept its page's index, which named the page that
    /// followed (or the one before): Fill & Sign's text and the new page text would have been
    /// written there, and the note saved into that page's note, which has the same place.
    #[test]
    fn what_is_typed_follows_its_page_when_the_other_pane_changes_the_pages() {
        use pdfcraft_engine::Edit;
        let changes = [
            ("the page before deleted", Edit::DeletePages { pages: vec![0] }),
            ("a page inserted before", Edit::InsertBlankPage { at: 0, width: 200.0, height: 300.0 }),
            ("the page moved to the front", Edit::MovePages { pages: vec![1], to: 0 }),
            ("the page before moved behind it", Edit::MovePages { pages: vec![0], to: 3 }),
        ];
        for (what, change) in changes {
            let (mut app, id) = typing_on_the_second_page();
            let second = app.session.get(id).unwrap().page_objects()[1];
            assert!(app.apply_edit(change), "{what}");
            app.settle_panes();
            let now = app.session.get(id).unwrap().page_objects().iter().position(|p| *p == second);
            assert!(now.is_some_and(|p| p != 1), "{what}: the page is at another index now ({now:?})");
            assert_eq!(pages_typed_on(&app, id), [now; 6], "{what}");
            assert!(app.views[0].stranded.is_empty(), "{what}: nothing lost its place");
            let ed = app.views[0].line_editor.as_ref().unwrap();
            assert!(ed.still_on(app.session.get(id).unwrap()), "{what}: the editor is on its own paragraph");
        }
    }

    /// The other pane deletes the very page that is typed on. Nothing typed is written to the
    /// page that takes its index, and nothing is dropped unseen: every editor closes, and what
    /// was typed in each is set aside for the notice bar, with the document left as the
    /// deletion made it.
    #[test]
    fn what_is_typed_on_a_page_the_other_pane_deletes_is_set_aside_not_applied() {
        use pdfcraft_engine::Edit;
        let (mut app, id) = typing_on_the_second_page();
        assert!(app.apply_edit(Edit::DeletePages { pages: vec![1] }));
        app.settle_panes();
        assert_eq!(pages_typed_on(&app, id), [None; 6]);
        let mut aside: Vec<&str> = app.views[0].stranded.iter().map(|s| s.text.as_str()).collect();
        aside.sort_unstable();
        let mut typed = TYPED.to_vec();
        typed.sort_unstable();
        assert_eq!(aside, typed);
        assert!(app.views[0].pending_edit.is_none(), "nothing typed is on its way into the document");
        let doc = app.session.get(id).unwrap();
        assert_eq!(doc.info.annotations.iter().map(|a| a.contents.as_deref()).collect::<Vec<_>>(), [Some("note 1"), Some("note 3")]);
        // A further change through the other pane leaves what was set aside where it is.
        assert!(app.apply_edit(Edit::DeletePages { pages: vec![1] }));
        app.settle_panes();
        assert_eq!(app.views[0].stranded.len(), TYPED.len());
    }

    /// A field with a widget on each of two pages, typed into on the second: the editor names
    /// its widget by its place among the field's widgets. With the first page deleted through
    /// the other pane that place is gone, and the editor stays on its own widget, found by its
    /// object; with the second page deleted the widget is gone, and what was typed is set
    /// aside rather than written to the field through the widget left on another page.
    #[test]
    fn a_field_editor_follows_its_widget_when_the_other_pane_deletes_a_page() {
        use pdfcraft_engine::Edit;
        let open = || {
            let mut app = crate::PdfCraftApp::new();
            app.open_bytes("three.pdf", None, three_pages()).unwrap();
            let id = app.views[0].id;
            app.split_tab(0, false);
            app.settle_panes();
            let both = app.session.get(id).unwrap().form.iter().find(|f| f.name == "both").unwrap();
            assert_eq!(both.widgets.iter().map(|w| w.page).collect::<Vec<_>>(), [Some(0), Some(1)]);
            let mut focus = crate::forms_ui::open_focus(both, 1);
            focus.text = "typed".into();
            app.views[0].forms.focused = Some((focus.name.clone(), focus.obj, focus.widget));
            app.views[0].forms.focus = Some(focus);
            (app, id)
        };
        let (mut app, id) = open();
        assert!(app.apply_edit(Edit::DeletePages { pages: vec![0] }));
        app.settle_panes();
        let focus = app.views[0].forms.focus.as_ref().expect("the editor stays open");
        let both = app.session.get(id).unwrap().form.iter().find(|f| f.name == "both").unwrap();
        assert_eq!((focus.text.as_str(), both.widgets.get(focus.widget).map(|w| w.page)), ("typed", Some(Some(0))));
        assert_eq!(app.views[0].forms.focused.as_ref().map(|f| f.2), Some(focus.widget));

        let (mut app, id) = open();
        assert!(app.apply_edit(Edit::DeletePages { pages: vec![1] }));
        app.settle_panes();
        assert_eq!((draft(&app, 0), app.views[0].pending_edit.is_some()), (None, false));
        assert_eq!(app.views[0].stranded.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), ["typed"]);
        assert_eq!(value(&app, id, "both"), "same");
    }

    /// [`three_pages`] whose third page is also the template `T`.
    fn with_template() -> Vec<u8> {
        String::from_utf8(three_pages())
            .unwrap()
            .replacen("/Pages 2 0 R", "/Pages 2 0 R /Names << /Pages << /Names [(Before) 3 0 R (T) 5 0 R] >> >>", 1)
            .into_bytes()
    }

    /// What else a view holds on the second page: a note being written, a cloud begun, Camera
    /// image's corners, the page selected in the grid, and a link and an
    /// added item selected.
    fn hold_more(view: &mut crate::DocView) {
        use crate::comments::{CommentTool, Composer, ComposerKind, Gesture};
        view.comments.composer = Some(Composer { page: 1, at: [10.0, 10.0], kind: ComposerKind::Note, text: "typed composer".into(), focus: false });
        view.comments.gesture = Some(Gesture::Draw { page: 1, tool: CommentTool::Cloud, points: vec![[10.0, 10.0], [30.0, 20.0]] });
        view.comments.paste_request = Some((1, [5.0, 5.0]));
        view.comments.selected = Some((1, 1));
        view.camera = Some(crate::camera_ui::CameraQuad::inset(1, 200.0, 300.0));
        view.selected = [1].into();
        view.links.selected = Some((1, 0));
        view.content.selected = Some((1, 0));
    }

    /// The pages of everything [`hold_more`] put in `view`; the grid's selection and what else is
    /// only selected goes in `selections`.
    fn pages_held_on(view: &crate::DocView) -> (Vec<Option<usize>>, Vec<Option<usize>>) {
        let drawn = match &view.comments.gesture {
            Some(crate::comments::Gesture::Draw { page, points, .. }) if points.len() == 2 => Some(*page),
            _ => None,
        };
        (
            vec![view.comments.composer.as_ref().filter(|c| c.text == "typed composer").map(|c| c.page), drawn, view.camera.map(|q| q.page)],
            vec![
                view.comments.paste_request.map(|r| r.0),
                view.comments.selected.map(|k| k.0),
                view.selected.first().copied().filter(|_| view.selected.len() == 1),
                view.links.selected.map(|k| k.0),
                view.content.selected.map(|k| k.0),
            ],
        )
    }

    /// The app with [`with_template`] open, `split` or not, everything a view can hold unfinished
    /// on the second page in the first view, which is in front.
    fn holding(split: bool) -> (crate::PdfCraftApp, pdfcraft_engine::DocId) {
        let mut app = crate::PdfCraftApp::new();
        app.open_bytes("three.pdf", None, with_template()).unwrap();
        if split {
            app.split_tab(0, false);
            app.settle_panes();
            app.active = Some(0);
        }
        hold(&mut app);
        let id = app.views[0].id;
        (app, id)
    }

    fn hold(app: &mut crate::PdfCraftApp) {
        let id = app.views[0].id;
        let editor =
            crate::edit_text_ui::LineEditor::typing_on(app.session.get(id).unwrap(), 1, 0, TYPED[1]).expect("the second page has a paragraph");
        edit_field(app, 0, "f2", Some(TYPED[0]));
        let view = &mut app.views[0];
        type_on_the_second_page(view, editor);
        hold_more(view);
    }

    /// Where the page of "Page 2" is now, by what it says.
    fn second_page(app: &crate::PdfCraftApp, id: pdfcraft_engine::DocId) -> Option<usize> {
        let doc = app.session.get(id).unwrap();
        (0..doc.info.pages.len()).find(|p| doc.text_blocks(*p).iter().any(|b| b.editor_text.contains("Page 2")))
    }

    fn console(app: &mut crate::PdfCraftApp, script: &str) {
        app.js_console.input = script.into();
        app.run_console();
    }

    /// A one-page file, for pages from a file.
    fn other_file() -> std::sync::Arc<Vec<u8>> {
        crate::PdfCraftApp::new().session.create_blank(123.0, 300.0, 1).unwrap()
    }

    /// What is done to the app.
    type Step = Box<dyn Fn(&mut crate::PdfCraftApp)>;

    /// Every way the order of the pages changes, the second page staying.
    fn page_changes() -> Vec<(&'static str, Step)> {
        use pdfcraft_engine::Edit;
        let edit = |edit: Edit| -> Step { Box::new(move |app| assert!(app.apply_edit(edit.clone()))) };
        let insert = Edit::InsertPagesFrom {
            name: "other.pdf".into(),
            bytes: other_file(),
            pages: None,
            at: 0,
            field_conflicts: pdfcraft_engine::FieldConflicts::Rename,
        };
        vec![
            ("the page before deleted", edit(Edit::DeletePages { pages: vec![0] })),
            ("a page inserted before", edit(Edit::InsertBlankPage { at: 0, width: 200.0, height: 300.0 })),
            ("the page moved to the front", edit(Edit::MovePages { pages: vec![1], to: 0 })),
            ("the page before moved behind it", edit(Edit::MovePages { pages: vec![0], to: 3 })),
            ("the first two pages reversed", edit(Edit::ReversePages { pages: vec![0, 1] })),
            ("the last page duplicated to the front", edit(Edit::DuplicatePages { pages: vec![2], at: Some(0) })),
            ("a file's page inserted before", edit(insert)),
            ("a template spawned before", edit(Edit::SpawnTemplate { name: "T".into(), at: 0, rename: true })),
            ("the template before hidden", edit(Edit::SetTemplateHidden { name: "Before".into(), hidden: true })),
            ("a script's spawn", Box::new(|app| console(app, "this.getTemplate('T').spawn(0, true, false)"))),
            ("a script hides the template before", Box::new(|app| console(app, "this.getTemplate('Before').hidden = true"))),
            (
                "undo of an insertion",
                Box::new(|app| {
                    // Inserted and followed first, so that the step back is what is looked at.
                    assert!(app.apply_edit(Edit::InsertBlankPage { at: 0, width: 200.0, height: 300.0 }));
                    app.settle_panes();
                    assert!(app.apply_edit(Edit::MovePages { pages: vec![2], to: 0 }));
                    app.settle_panes();
                    let id = app.views[0].id;
                    app.session.undo(id).unwrap();
                    app.session.undo(id).unwrap();
                    app.session.redo(id).unwrap();
                    app.document_changed_through(id, app.active);
                }),
            ),
            (
                "an edit by a tool, which tells no view",
                Box::new(|app| {
                    let id = app.views[0].id;
                    app.session.apply(id, Edit::InsertBlankPage { at: 0, width: 200.0, height: 300.0 }).unwrap();
                }),
            ),
        ]
    }

    /// Whatever moves the pages, and in whichever view it is done: everything the first view
    /// holds on the second page is on that page afterwards. In its own view a draft kept its
    /// page's index as long as there was such a page, and was written to another one; the
    /// selections did, and Delete then took another page.
    #[test]
    fn everything_held_goes_with_its_page_whatever_moves_it() {
        for (split, through) in [(false, 0), (true, 0), (true, 1)] {
            for (what, change) in page_changes() {
                let what = format!("{what}, split: {split}, through view {through}");
                let (mut app, id) = holding(split);
                app.active = Some(through);
                change(&mut app);
                app.settle_panes();
                let now = second_page(&app, id);
                assert!(now.is_some_and(|p| p != 1), "{what}: the page is at another index now ({now:?})");
                let view = &app.views[0];
                assert!(view.stranded.is_empty(), "{what}: nothing lost its place: {:?}", view.stranded);
                assert_eq!(pages_typed_on(&app, id), [now; 6], "{what}");
                let (held, selected) = pages_held_on(view);
                assert_eq!(held, [now; 3], "{what}");
                // A selection is made anew by the edit, or goes; it is never on another page.
                if what.contains("script") || what.contains("tool") {
                    let expected = if through == 0 { [now; 5] } else { [None; 5].map(|_: Option<()>| None) };
                    let selected: Vec<_> = if through == 0 { selected } else { vec![selected[2], selected[3], selected[4]] };
                    assert_eq!(selected, expected[..selected.len()], "{what}");
                }
            }
        }
    }

    /// The page typed on is deleted, or hidden by a script, in its own view: nothing typed is
    /// written to the page that takes its index, nothing is dropped unseen, and a drawing begun
    /// ends with a word about it.
    #[test]
    fn what_is_held_on_a_page_that_goes_in_its_own_view_is_set_aside() {
        use pdfcraft_engine::Edit;
        let goes: [(&str, Step); 2] = [
            ("deleted", Box::new(|app| assert!(app.apply_edit(Edit::DeletePages { pages: vec![1] })))),
            ("hidden", Box::new(|app| console(app, "this.getTemplate('Mine').hidden = true"))),
        ];
        for (what, goes) in goes {
            for split in [false, true] {
                let mut app = crate::PdfCraftApp::new();
                let bytes = String::from_utf8(with_template()).unwrap().replace("(Before) 3 0 R", "(Mine) 4 0 R");
                app.open_bytes("three.pdf", None, bytes.into_bytes()).unwrap();
                if split {
                    app.split_tab(0, false);
                    app.settle_panes();
                    app.active = Some(0);
                }
                let id = app.views[0].id;
                hold(&mut app);
                goes(&mut app);
                app.settle_panes();
                assert_eq!(second_page(&app, id), None, "{what}");
                assert_eq!(pages_typed_on(&app, id), [None; 6], "{what}");
                let (held, selected) = pages_held_on(&app.views[0]);
                assert_eq!((held, selected), (vec![None; 3], vec![None; 5]), "{what}");
                let mut aside: Vec<&str> = app.views[0].stranded.iter().map(|s| s.text.as_str()).collect();
                aside.sort_unstable();
                // A hidden page's field is still in the form, and is what its typing goes to.
                assert_eq!(draft(&app, 0), (what == "hidden").then_some(TYPED[0]));
                let mut typed = TYPED[usize::from(what == "hidden")..].to_vec();
                typed.push("typed composer");
                typed.sort_unstable();
                assert_eq!(aside, typed, "{what}");
                assert!(app.views[0].comments.notice.is_some(), "{what}: the drawing's end is said");
                assert!(app.views[0].pending_edit.is_none(), "{what}");
            }
        }
    }

    /// [`three_pages`] with the numbers 3 (the first page) and 8 (the third page's content)
    /// exchanged: the number the second page has once the first is deleted and the file rewritten.
    fn first_page_numbered_8() -> Vec<u8> {
        let text = String::from_utf8(three_pages()).unwrap();
        // A number is followed by its generation; the digit before it, if any, is part of it.
        let exchange = |text: &str, from: &str, to: &str| {
            [" ", "[", "\n"].iter().fold(text.to_owned(), |t, before| t.replace(&format!("{before}{from} 0 "), &format!("{before}{to} 0 ")))
        };
        exchange(&exchange(&exchange(&text, "3", "X"), "8", "3"), "X", "8").into_bytes()
    }

    fn save_full(app: &mut crate::PdfCraftApp, id: pdfcraft_engine::DocId) {
        let bytes = app.session.save_full_bytes(id).unwrap();
        app.session.mark_saved(id, bytes, None).unwrap();
        app.document_changed_through(id, app.active);
    }

    /// An edit is undone across a full save, which numbered every object anew: the numbers of
    /// the pages are other pages' by then. What is held stays on its page, which the document
    /// knows whatever its number is; matched by the numbers it was written to another page. A
    /// field with a name of its own is still that field.
    #[test]
    fn what_is_held_stays_on_its_page_across_a_renumbering() {
        use pdfcraft_engine::Edit;
        for (split, through) in [(false, 0), (true, 0), (true, 1)] {
            let what = format!("split: {split}, through view {through}");
            let mut app = crate::PdfCraftApp::new();
            app.open_bytes("three.pdf", None, first_page_numbered_8()).unwrap();
            let id = app.views[0].id;
            if split {
                app.split_tab(0, false);
                app.settle_panes();
            }
            app.active = Some(through);
            assert!(app.apply_edit(Edit::DeletePages { pages: vec![0] }));
            save_full(&mut app, id);
            assert!(app.apply_edit(Edit::InsertBlankPage { at: 0, width: 200.0, height: 300.0 }));
            app.settle_panes();
            assert_eq!(second_page(&app, id), Some(1));
            let before = app.session.get(id).unwrap().page_objects();
            hold(&mut app);
            // In its own view Undo applies what is typed in the boxes on the page first: that is
            // its own test. Here the steps are the session's.
            if through == 0 {
                app.session.undo(id).unwrap();
                app.session.undo(id).unwrap();
                app.document_changed_through(id, Some(0));
            } else {
                app.undo();
                app.undo();
                app.settle_panes();
            }
            let now = app.session.get(id).unwrap().page_objects();
            let at = now.iter().position(|p| *p == before[1]);
            assert!(at.is_some() && at != second_page(&app, id), "{what}: the number is another page's now ({at:?})");
            // Everything is on the page it was typed on, and nothing is on that other page.
            assert_eq!(pages_typed_on(&app, id), [second_page(&app, id); 6], "{what}");
            assert_eq!(pages_held_on(&app.views[0]).0, [second_page(&app, id); 3], "{what}");
            assert!(app.views[0].stranded.is_empty(), "{what}");
            // The field is the one called `f2`, on its own page.
            assert_eq!((draft(&app, 0), pages_typed_on(&app, id)[0]), (Some(TYPED[0]), second_page(&app, id)), "{what}");
        }
    }

    /// A full save itself keeps the pages and their order: what is held stays on them, in the
    /// view it is saved in and in the other one, also when pages moved in the same step.
    #[test]
    fn what_is_held_stays_on_its_page_across_a_full_save() {
        use pdfcraft_engine::Edit;
        for (split, through) in [(false, 0), (true, 0), (true, 1)] {
            for moved in [false, true] {
                let what = format!("split: {split}, through view {through}, moved: {moved}");
                let (mut app, id) = holding(split);
                app.active = Some(through);
                let before = app.session.get(id).unwrap().page_objects();
                if moved {
                    app.session.apply(id, Edit::MovePages { pages: vec![1], to: 0 }).unwrap();
                }
                save_full(&mut app, id);
                assert_ne!(app.session.get(id).unwrap().page_objects(), before, "{what}: the pages have other numbers");
                let now = second_page(&app, id);
                assert_eq!(now, Some(usize::from(!moved)), "{what}");
                assert_eq!(pages_typed_on(&app, id), [now; 6], "{what}");
                assert_eq!(pages_held_on(&app.views[0]).0, [now; 3], "{what}");
                assert!(app.views[0].stranded.is_empty(), "{what}");
            }
        }
    }

    /// Undo of an inserted page frees its number, and the next page inserted takes it: with
    /// both done before the view looks again, the draft is not on the new page.
    #[test]
    fn a_page_with_the_number_of_one_undone_is_another_page() {
        use pdfcraft_engine::Edit;
        for (split, through) in [(false, 0), (true, 0), (true, 1)] {
            let mut app = crate::PdfCraftApp::new();
            app.open_bytes("three.pdf", None, three_pages()).unwrap();
            let id = app.views[0].id;
            if split {
                app.split_tab(0, false);
                app.settle_panes();
            }
            app.active = Some(through);
            assert!(app.apply_edit(Edit::InsertBlankPage { at: 1, width: 200.0, height: 300.0 }));
            app.settle_panes();
            let number = app.session.get(id).unwrap().page_objects()[1];
            app.views[0].fill_text = Some(type_box(1));
            app.session.undo(id).unwrap();
            app.session.apply(id, Edit::InsertBlankPage { at: 0, width: 200.0, height: 300.0 }).unwrap();
            assert_eq!(app.session.get(id).unwrap().page_objects()[0], number);
            app.settle_panes();
            assert!(app.views[0].fill_text.is_none());
            assert_eq!(app.views[0].stranded.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), [TYPED[3]]);
        }
    }

    /// An edit queued before the pages moved is made on its own page; one that goes by the order
    /// of the pages, or whose page is gone, is not made, and what was typed for it is set aside.
    #[test]
    fn a_queued_edit_goes_with_its_page() {
        use pdfcraft_engine::Edit;
        let typed = || Edit::SetAnnotationContents { page: 1, index: 1, text: "typed edit".into() };
        let queue = |edit: Edit, script: &str| {
            let mut app = crate::PdfCraftApp::new();
            app.open_bytes("three.pdf", None, String::from_utf8(with_template()).unwrap().replace("(Before) 3 0 R", "(Mine) 4 0 R").into_bytes())
                .unwrap();
            app.views[0].pending_edit = Some(edit);
            console(&mut app, script);
            let v = &app.views[0];
            (v.pending_edit.clone(), v.stranded.iter().map(|s| s.text.clone()).collect::<Vec<_>>(), v.comments.notice.is_some())
        };
        let (spawn, hide) = ("this.getTemplate('T').spawn(0, true, false)", "this.getTemplate('Mine').hidden = true");
        assert_eq!(queue(typed(), spawn), (Some(Edit::SetAnnotationContents { page: 2, index: 1, text: "typed edit".into() }), vec![], false));
        assert_eq!(queue(typed(), hide), (None, vec!["typed edit".into()], false));
        assert_eq!(queue(Edit::DeletePages { pages: vec![1] }, spawn), (None, vec![], true), "another page has the index");
        let info = Edit::SetInfo { key: "Title".into(), value: "t".into() };
        assert_eq!(queue(info.clone(), spawn), (Some(info), vec![], false));
    }

    /// Undo closes the note being edited and the pop-ups (they may be another comment's by then):
    /// what was typed in them is set aside, where it was dropped.
    #[test]
    fn undo_sets_aside_what_is_typed_for_a_comment() {
        use pdfcraft_engine::Edit;
        let mut app = crate::PdfCraftApp::new();
        app.open_bytes("three.pdf", None, three_pages()).unwrap();
        assert!(app.apply_edit(Edit::RotatePages { pages: vec![0], degrees: 90 }));
        let comments = &mut app.views[0].comments;
        comments.editing = Some((1, 1, "typed note".into()));
        comments.popup_text = Some((1, 1, "typed pop-up".into()));
        comments.popup_reply = Some((2, 1, "typed reply".into()));
        app.undo();
        let v = &app.views[0];
        assert!(v.comments.editing.is_none() && v.comments.popup_text.is_none() && v.comments.popup_reply.is_none());
        assert_eq!(v.stranded.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), ["typed note", "typed pop-up", "typed reply"]);
        // A note that was only opened has nothing typed in it.
        assert!(app.apply_edit(Edit::RotatePages { pages: vec![0], degrees: 90 }));
        app.views[0].stranded.clear();
        app.views[0].comments.editing = Some((1, 1, "note 2".into()));
        app.undo();
        assert!(app.views[0].comments.editing.is_none() && app.views[0].stranded.is_empty());
    }

    #[test]
    fn drop_target_tears_off_only_past_window_margin_with_multiple_tabs_and_launcher() {
        let mut app = crate::PdfCraftApp::new();
        let bytes = three_pages();
        app.open_bytes("a.pdf", Some("/tmp/a.pdf".into()), bytes.clone()).unwrap();
        let window = Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(1200.0, 800.0));
        app.panes.page_rect = Some(Rect::from_min_max(egui::pos2(0.0, 90.0), egui::pos2(1200.0, 800.0)));
        app.new_window_launcher = Some(std::sync::Arc::new(|_| Ok(())));

        // Single tab: never tears off even far outside the window.
        assert_eq!(app.drop_target(egui::pos2(1300.0, 200.0), Place::Main, window), TabDrop::Strip);

        // Two tabs: inside window keeps Strip and SplitRight; within 24 pt margin stays Strip;
        // past 24 pt outside any of the 4 edges returns NewWindow.
        app.open_bytes("b.pdf", Some("/tmp/b.pdf".into()), bytes).unwrap();
        assert_eq!(app.drop_target(egui::pos2(200.0, 20.0), Place::Main, window), TabDrop::Strip);
        assert_eq!(app.drop_target(egui::pos2(900.0, 300.0), Place::Main, window), TabDrop::SplitRight);
        assert_eq!(app.drop_target(egui::pos2(-20.0, 200.0), Place::Main, window), TabDrop::Strip, "within left deadzone");
        assert_eq!(app.drop_target(egui::pos2(1220.0, 200.0), Place::Main, window), TabDrop::Strip, "within right deadzone");
        assert_eq!(app.drop_target(egui::pos2(400.0, -20.0), Place::Main, window), TabDrop::Strip, "within top deadzone");
        assert_eq!(app.drop_target(egui::pos2(400.0, 820.0), Place::Main, window), TabDrop::Strip, "within bottom deadzone");
        assert_eq!(app.drop_target(egui::pos2(-30.0, 200.0), Place::Main, window), TabDrop::NewWindow, "past left edge");
        assert_eq!(app.drop_target(egui::pos2(1230.0, 200.0), Place::Main, window), TabDrop::NewWindow, "past right edge");
        assert_eq!(app.drop_target(egui::pos2(400.0, -30.0), Place::Main, window), TabDrop::NewWindow, "past top edge");
        assert_eq!(app.drop_target(egui::pos2(400.0, 830.0), Place::Main, window), TabDrop::NewWindow, "past bottom edge");

        // Degenerate window rect or missing launcher never triggers tear-off.
        assert_eq!(app.drop_target(egui::pos2(1300.0, 200.0), Place::Main, Rect::NOTHING), TabDrop::Strip);
        app.new_window_launcher = None;
        assert_eq!(app.drop_target(egui::pos2(1300.0, 200.0), Place::Main, window), TabDrop::Strip);
    }
}
