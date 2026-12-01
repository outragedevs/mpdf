//! A document's page actions and timers while it is read (#169): page open/close actions run
//! as the reader moves between pages, `app.setInterval` / `app.setTimeOut` timers fire on the
//! viewer's clock, and what they show or hide (an animation's frames) changes only the view.
//! Everything runs in the document's script realm (#5699), shared with its buttons.

use std::collections::BTreeMap;

use pdfcraft_js::{Outcome, Request};

use crate::js::{JsOutput, Runtime, calculation_scripts, field_object_id, field_state};
use crate::{DocId, Document, EditError, Session};

/// Most timers one call to [`Session::run_timers`] runs: a document asking for more at once
/// falls behind instead of holding up the viewer.
pub const MAX_TIMER_RUNS: usize = 16;

/// Most page actions one call to [`Session::show_page_frame`] runs. A page can carry thousands
/// (one or two for each of its annotations), and each runs on the caller's thread and waits for
/// the script worker: the rest wait, in order, for the next calls.
pub const MAX_PAGE_ACTION_RUNS: usize = 16;

/// How long one call to [`Session::show_page_frame`] goes on starting page actions, when fewer
/// than [`MAX_PAGE_ACTION_RUNS`] have run: about two frames. The action running when the time
/// is up runs to its end (the script worker's own limit bounds it), and at least one runs.
#[cfg(not(target_arch = "wasm32"))]
const PAGE_ACTION_TIME: std::time::Duration = std::time::Duration::from_millis(30);

/// When a share of page actions was started, to stop starting more once it has taken its
/// time ([`PAGE_ACTION_TIME`] for a viewer's frame). The browser has no such clock here: there
/// the count alone bounds it.
struct Share {
    #[cfg(not(target_arch = "wasm32"))]
    started: std::time::Instant,
    /// How long the share goes on starting actions; `None`: the count alone bounds it.
    time: Option<std::time::Duration>,
}

impl Share {
    fn new(timed: bool) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        let time = timed.then_some(PAGE_ACTION_TIME);
        // No clock in the browser: the count alone.
        #[cfg(target_arch = "wasm32")]
        let time = {
            let _ = timed;
            None
        };
        Self::lasting(time)
    }

    fn lasting(time: Option<std::time::Duration>) -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            started: std::time::Instant::now(),
            time,
        }
    }

    fn spent(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        return self.time.is_some_and(|time| self.started.elapsed() >= time);
        #[cfg(target_arch = "wasm32")]
        return self.time.is_some_and(|time| time.is_zero());
    }
}

/// A frame's share of page actions for a viewer that runs them one at a time
/// ([`Session::show_page_step`]): the bounds of [`Session::show_page_frame`], kept across the
/// steps, at most [`MAX_PAGE_ACTION_RUNS`] actions and none started once the share has taken
/// about two frames' time.
pub struct PageShare {
    share: Share,
    runs: usize,
}

impl Default for PageShare {
    fn default() -> Self {
        Self { share: Share::new(true), runs: 0 }
    }
}

impl PageShare {
    /// A share that goes on starting actions for `time` and not the viewer's two frames;
    /// `None` for no time bound, the count alone. For a caller whose frames are not on the
    /// wall clock: a test, which then knows where a frame's bounds cut a page's actions
    /// (`None`: after [`MAX_PAGE_ACTION_RUNS`]; no time at all: after each one).
    pub fn lasting(time: Option<std::time::Duration>) -> Self {
        Self { share: Share::lasting(time), runs: 0 }
    }

    /// Whether another action may be started in this share. The first always may.
    pub fn left(&self) -> bool {
        self.runs < MAX_PAGE_ACTION_RUNS && !(self.runs > 0 && self.share.spent())
    }
}

/// A page action waiting to run: the script, the event it runs for (`Open` or `Close`), the
/// page it is an action of and the field whose widget carries it.
struct PageAction {
    event: &'static str,
    /// The page's object: an action of a page that left the document is not run
    /// ([`follow_page`]).
    page: pdfcraft_cos::ObjRef,
    field: Option<String>,
    /// That field's object ([`field_object_id`]), which the script's `event.target` is: by
    /// name alone it would be the first field of the name, when several share it.
    target_id: Option<u64>,
    script: String,
}

/// How long a page action or timer may run before it is stopped: the script worker's limit,
/// counted from when it was started, on the wall clock or on the caller's (whichever is
/// reached first).
const LIVE_SCRIPT_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// How long something the reader asked for (an edit, undo, a button's script, saving) waits
/// for a page action or timer that is still running, so that it finds the document as that
/// script left it ([`Session::settle_live_script`]).
#[cfg(not(target_arch = "wasm32"))]
const LIVE_SETTLE_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

/// Prompts one look answers for a page action or timer before it counts as still running: a
/// script that asks without end must not hold the look.
#[cfg(not(target_arch = "wasm32"))]
const MAX_PROMPTS_A_LOOK: usize = 64;

/// A page action or timer the script worker is running while the viewer goes on drawing
/// ([`Session::set_live_script_wait`]). The document's other page actions and timers wait for
/// it, in order: its result is applied before the next is started.
#[cfg(not(target_arch = "wasm32"))]
struct LivePending {
    run: LiveRun,
    /// The fields as the script was given them.
    states: std::sync::Arc<Vec<pdfcraft_js::FieldState>>,
    /// The timer it is the run of; `None` for a page action.
    timer: Option<u32>,
    /// The realm it runs in and the document as it read it (its generation): its result is
    /// for these, and is dropped once either is another.
    runtime: Runtime,
    generation: u64,
    /// It ran because the scripts documents run on their own were turned on, not because a
    /// caller asked for it by name: turned off while it runs, nothing it did is applied.
    unasked: bool,
    started: std::time::Instant,
    /// When it was started on the caller's clock (milliseconds).
    started_ms: f64,
    /// Something the reader asked for has waited for it once ([`Session::settle_live_script`]):
    /// nothing waits for it again, or every step of the reader's would wait while it runs.
    waited_for: bool,
}

/// How far a page action or timer on the script worker has come.
#[cfg(not(target_arch = "wasm32"))]
enum LiveRun {
    Running(std::sync::mpsc::Receiver<pdfcraft_js::interaction::InteractiveEvent>),
    /// It came to its end; its result waits for a look at its document.
    Complete(Box<Outcome>),
    /// It was stopped (at its limit, or its worker is gone), and its worker let go.
    Stopped,
}

#[cfg(not(target_arch = "wasm32"))]
impl LivePending {
    /// Look for its end, for at most `wait`, at `now_ms` on the caller's clock. What it asks is
    /// answered as cancelled: a page action or timer has no one to answer it. One that has run
    /// for [`LIVE_SCRIPT_LIMIT`] is stopped as any script is: its worker is let go.
    ///
    /// Nothing it did is applied here: that is for a look at its document ([`Session::live_poll`]).
    fn look(&mut self, now_ms: f64, wait: std::time::Duration) {
        use pdfcraft_js::interaction::InteractiveEvent;
        let LiveRun::Running(receiver) = &self.run else { return };
        let looked = std::time::Instant::now();
        let mut prompts = 0usize;
        // Its result, `None` in it when its worker is gone; `None` while it runs.
        let ended = loop {
            if prompts >= MAX_PROMPTS_A_LOOK {
                break None;
            }
            let left = wait.saturating_sub(looked.elapsed());
            let got = if left.is_zero() {
                receiver.try_recv().map_err(|e| e == std::sync::mpsc::TryRecvError::Disconnected)
            } else {
                receiver.recv_timeout(left).map_err(|e| e == std::sync::mpsc::RecvTimeoutError::Disconnected)
            };
            match got {
                Ok(InteractiveEvent::Complete(o)) => break Some(Some(o)),
                Ok(InteractiveEvent::Prompt(_, reply)) => {
                    prompts += 1;
                    let _ = reply.send(None);
                }
                Err(true) => break Some(None),
                Err(false) => break None,
            }
        };
        let over = self.started.elapsed() >= LIVE_SCRIPT_LIMIT || now_ms - self.started_ms >= LIVE_SCRIPT_LIMIT.as_secs_f64() * 1000.0;
        match ended {
            Some(Some(o)) => self.run = LiveRun::Complete(Box::new(o)),
            None if !over => {}
            // Stopped as a script that is waited for is: its worker is let go, and the realm
            // with it (`live_finish` discards it). A worker that is gone is stopped the same way.
            _ => {
                if let Ok(mut runtime) = self.runtime.lock() {
                    runtime.retire_timed_out_worker();
                }
                self.run = LiveRun::Stopped;
            }
        }
    }

    /// What the console is told when nothing of it is applied, because `why`.
    fn skipped(&self, why: &str) -> String {
        let what = if self.timer.is_some() { "timer" } else { "page action" };
        format!("A {what} was skipped: {why} while it ran, so nothing it did was applied")
    }
}

/// What a look found of the page action or timer a viewer does not wait for.
#[derive(Clone, Copy, PartialEq)]
enum Look {
    /// None was running.
    Idle,
    /// It is still running.
    Running,
    /// It came to its end, in this look or before something the reader asked for.
    Ended,
}

/// Count a script that came to its end in `run`: a page action, or a timer's run.
fn count(run: &mut ScriptRun, page_action: bool) {
    if page_action {
        run.actions = run.actions.saturating_add(1);
    } else {
        run.ran = run.ran.saturating_add(1);
    }
}

/// What became of a page action or timer that was started.
enum Step {
    /// It came to an end and what it did is applied; whether it ran away (it was stopped at
    /// the limit and its realm is discarded).
    Done { ran_away: bool },
    /// The script worker is still running it.
    Pending,
}

/// A timer of a document's scripts, on the caller's clock.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Due {
    id: u32,
    period_ms: u32,
    repeat: bool,
    /// When it falls due, in milliseconds.
    at: f64,
}

/// How a document's page actions and timers show it while it is read. Nothing here is part of
/// the document: saving, printing and exporting never see it.
#[derive(Default)]
pub(crate) struct LiveView {
    /// The page the document was last read at: its open actions ran, or wait in `queue`. Its
    /// place in the page order, which [`follow_page`] keeps true to `page_object` as pages are
    /// inserted, deleted and moved.
    page: Option<usize>,
    /// That page's object, which is what "the same page" means: after an edit to the page tree
    /// another page can stand at the same index, and this one at another.
    page_object: Option<pdfcraft_cos::ObjRef>,
    /// The working file ([`Document::edit_generation`]) `page` was last matched to
    /// `page_object` in: the page tree is walked again only once it has changed.
    page_followed: u64,
    /// The page actions of the change to `page` that have not run yet, in the order they run
    /// (the close actions of the page before, then `page`'s open actions). While any wait, no
    /// further page change is taken and no timer runs, so this holds one change's actions at
    /// most ([`pdfcraft_forms::MAX_PAGE_SCRIPT_BYTES`] of script text) and nothing overtakes them.
    queue: std::collections::VecDeque<PageAction>,
    /// The caller last looked at a page whose change has not been taken yet: the actions of the
    /// change before still waited when it looked, or the script worker was busy. Until a look
    /// takes it, no timer runs: the page's close actions and the shown page's open actions come
    /// first, and a timer would run as if the reader were still at the page they left.
    change_waits: bool,
    /// The document has scripts that run on their own, and they were kept from running
    /// ([`Session::runs_unasked`]): what the viewer tells the reader.
    kept_off: bool,
    timers: Vec<Due>,
    /// How many timer reports were kept ([`LiveView::schedule`]): a script's own report gives
    /// way to one a field script of its edits made after it.
    reports: u64,
    /// The realm the timers were set in: a fresh realm (an edit's reset, Revert, a full
    /// save) starts without them.
    timers_of: Option<std::sync::Weak<std::sync::Mutex<pdfcraft_js::session::ScriptSession>>>,
    /// `display` page actions and timers gave fields, over the document's own flags. By the
    /// field's object ([`field_object_id`]), not its name: a document can hold several field
    /// objects under one name, and what a script did to one of them must not show on the others.
    shown: BTreeMap<u64, i32>,
    /// Icons page actions and timers gave push buttons (`buttonSetIcon`), by the button's
    /// object as above: the icon's form object (`None`: no icon), over the button's own.
    icons: BTreeMap<u64, Option<u64>>,
    /// The caller's clock when it last looked, in milliseconds: a timer a button or the
    /// console sets counts from here.
    clock: f64,
    /// Whether the caller has said what time it is yet ([`LiveView::look`]).
    clocked: bool,
    /// The page action or timer the script worker is running now, for a viewer that does not
    /// wait for it.
    #[cfg(not(target_arch = "wasm32"))]
    pending: Option<LivePending>,
    /// What a page action or timer did that was brought to its end outside a look at the
    /// document ([`Session::settle_live_script`]): handed to the caller at its next look.
    settled: Option<ScriptRun>,
}

impl LiveView {
    /// The caller looks at `now_ms` on its clock. The scripts a document runs as it opens run
    /// before any caller has looked, so the timers they set count from zero, which is no time
    /// on a viewer's clock (it has been running since the app started): the first look moves
    /// them onto it. Without this an opening time-out would fall due at that first look,
    /// however long its delay, in any app that has been open longer than the delay.
    fn look(&mut self, now_ms: f64) {
        if !self.clocked && now_ms.is_finite() {
            self.clocked = true;
            for timer in &mut self.timers {
                timer.at += now_ms - self.clock;
            }
        }
        self.clock = now_ms;
    }

    /// The timers, unless the realm that set them was replaced since.
    fn timers(&mut self, runtime: &Runtime) -> &mut Vec<Due> {
        if self.timers_of.as_ref().and_then(std::sync::Weak::upgrade).is_none_or(|r| !std::sync::Arc::ptr_eq(&r, runtime)) {
            self.timers.clear();
            self.timers_of = None;
        }
        &mut self.timers
    }

    /// Keep the timers realm `runtime` reported after a run: new ones count from the clock,
    /// cleared ones go.
    pub(crate) fn schedule(&mut self, runtime: &Runtime, reported: &[pdfcraft_js::Timer]) {
        self.reports = self.reports.wrapping_add(1);
        let clock = self.clock;
        let timers = self.timers(runtime);
        timers.retain(|d| reported.iter().any(|t| t.id == d.id));
        for t in reported {
            if !timers.iter().any(|d| d.id == t.id) {
                timers.push(Due { id: t.id, period_ms: t.period_ms, repeat: t.repeat, at: clock + f64::from(t.period_ms) });
            }
        }
        self.timers_of = (!self.timers.is_empty()).then(|| std::sync::Arc::downgrade(runtime));
    }
}

/// Whether graphs `a` and `b` name their objects by the same numbers: both read from one file,
/// or one from a file that continues the other's with incremental saves (which keep the earlier
/// bytes, and with them every object's number). A full rewrite numbers the objects anew.
pub(crate) fn same_numbering(a: &pdfcraft_cos::Document, b: &pdfcraft_cos::Document) -> bool {
    let (a, b) = (a.bytes(), b.bytes());
    std::sync::Arc::ptr_eq(a, b) || a.starts_with(b) || b.starts_with(a)
}

/// What the console is told when a renumbering took the scripts' view changes away.
pub(crate) const VIEW_RESET_NOTE: &str = "The document's objects were renumbered (a full save, or undo or redo across one): what its page actions and timers showed, hid or gave another icon is shown as the document has it again";

/// The working graph of `doc` now names its objects by other numbers than the one page actions
/// and timers ran against (a full save rewrote the file, or undo, redo or Revert brought back a
/// graph from the other side of such a save). What they showed is kept by object number
/// ([`LiveView::shown`], [`LiveView::icons`]), and a number may now belong to another field or
/// to no icon at all, so it is forgotten, which the console says: the fields show as the document
/// has them. No map from the old numbers to the new ones exists to carry it over (a save is
/// handed the written bytes only). Call it before the view is rebuilt from the new graph.
pub(crate) fn objects_renumbered(doc: &mut Document) {
    if doc.live.shown.is_empty() && doc.live.icons.is_empty() {
        return;
    }
    doc.live.shown.clear();
    doc.live.icons.clear();
    doc.js_output.say([VIEW_RESET_NOTE.to_string()]);
}

/// The script realm of `doc` starts afresh for good (a full save or undo across one, Revert):
/// the variables and timers the page's open actions set went with the old one, so the page
/// counts as not read yet and its open actions run again at the next look, as they do when the
/// file is opened. Without this an animation stops dead at a save. Not for a realm discarded
/// because a script ran away: that script would be started again, and again.
pub(crate) fn realm_restarted(doc: &mut Document) {
    doc.live.page = None;
    doc.live.page_object = None;
    doc.live.queue.clear();
}

/// The page tree of `doc` may have changed since its scripts' page was recorded (pages
/// inserted, deleted or moved, undo, redo): find that page again by its object. Its index is
/// brought up to date, so a look at the index it now has is no page change and a look at its
/// old index is one. A page that left the document is forgotten (the page then shown opens,
/// and nothing is closed: the page that would close is gone), and the waiting actions of pages
/// that left are dropped, as their fields went with them. One walk of the page tree for each
/// change to the working file, and none while no page is followed.
///
/// Without a viewer the page scripts read ([`Document::js_page`]) is the page read last, until
/// a script goes elsewhere: it is brought up to date with it.
pub(crate) fn follow_page(doc: &mut Document) {
    if doc.live.page_followed == doc.generation {
        return;
    }
    doc.live.page_followed = doc.generation;
    if doc.live.page_object.is_none() && doc.live.queue.is_empty() {
        return;
    }
    let Some(editor) = doc.editor.as_ref() else { return };
    let pages = pdfcraft_forms::page_objects(&editor.cos);
    let present: std::collections::HashSet<pdfcraft_cos::ObjRef> = pages.iter().copied().collect();
    doc.live.queue.retain(|action| present.contains(&action.page));
    if let Some(object) = doc.live.page_object {
        let before = doc.live.page;
        doc.live.page = pages.iter().position(|p| *p == object);
        if !doc.js_view_told
            && before == Some(doc.js_page)
            && let Some(now) = doc.live.page
        {
            doc.js_page = now;
        }
        if doc.live.page.is_none() {
            doc.live.page_object = None;
        }
    }
}

/// Give a script run about to start what it reads of the viewer: the zoom, the layers, and
/// the page being read ([`Document::js_page`]). The one place a script gets them, for every
/// way a script runs (the console, a button's or field's script, an edit's calculations, a
/// page action, a timer), so that none of them reads a page of its own. Each used to copy the
/// fields itself, and page actions and timers read another page than the rest whenever no
/// viewer had told one: `js_page` selected page 2 and the next `js_run` still read
/// `this.pageNum` 0.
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

impl Session {
    /// Document `id` is read at page `page` (0-based) by a caller that is no viewer: a tool
    /// that read the document there ([`Session::show_page`]), ran a link on that page, or ran
    /// a script that went there. The next script reads it as `this.pageNum`, whichever way it
    /// runs. A viewer tells the page its pane shows before every script
    /// ([`Session::set_javascript_view`]), and that page stands: nothing is recorded here.
    pub(crate) fn read_at(&mut self, id: DocId, page: usize) {
        if let Some(doc) = self.docs.iter_mut().find(|d| d.id == id)
            && !doc.js_view_told
        {
            doc.js_page = page;
        }
    }
}

/// `doc` is back at its saved file (Revert), which is read as on opening it: nothing page
/// actions and timers showed is kept.
pub(crate) fn reverted(doc: &mut Document) {
    doc.live.shown.clear();
    doc.live.icons.clear();
    realm_restarted(doc);
}

/// What running a document's page actions or timers did, for the viewer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScriptRun {
    /// Alerts, console output, requests and errors, as from any script.
    pub output: JsOutput,
    /// Pages showing a field the scripts showed, hid or gave another icon: draw them again.
    pub pages: Vec<usize>,
    /// The scripts changed the document (a field's value, or a reset): read it again.
    pub edited: bool,
    /// How many timers ran.
    pub ran: usize,
    /// Layers were turned on or off (`ocg.state`): draw every page again.
    pub layers: bool,
    /// How many page actions ran.
    pub actions: usize,
    /// Page actions of the last page change still waiting to run: call again (the viewer at
    /// its next frame). Timers and a further page change wait for them.
    pub waiting: usize,
    /// Another script of the document is still running (a button's, waiting for its end or for
    /// an answer), so a page change, waiting page actions or due timers were kept for later
    /// instead of being handed to a worker that would refuse them: call again once it is done.
    pub held: bool,
    /// The change to the page being shown has not been taken yet, because the actions of the
    /// change before were still waiting when the page was looked at: look again (the viewer at
    /// its next frame). Timers wait for it, as they wait for the actions it queues.
    pub page_waits: bool,
}

impl ScriptRun {
    pub fn is_empty(&self) -> bool {
        self.output.is_empty() && self.pages.is_empty() && !self.edited && !self.layers
    }

    /// Put what `earlier` did before what this did.
    fn after(&mut self, mut earlier: ScriptRun) {
        std::mem::swap(self, &mut earlier);
        let later = earlier;
        self.output.alerts.extend(later.output.alerts);
        self.output.say(later.output.console);
        self.output.requests.extend(later.output.requests);
        self.output.errors.extend(later.output.errors);
        self.output.doc_errors.extend(later.output.doc_errors);
        for page in later.pages {
            if !self.pages.contains(&page) {
                self.pages.push(page);
            }
        }
        self.edited |= later.edited;
        self.layers |= later.layers;
        self.ran = self.ran.saturating_add(later.ran);
        self.actions = self.actions.saturating_add(later.actions);
        self.waiting = later.waiting;
        self.held = later.held;
        self.page_waits = later.page_waits;
    }
}

/// The document's layers as scripts see them (`getOCGs`), in the viewer's order.
pub(crate) fn js_layers(info: &pdfcraft_render::DocInfo) -> Vec<pdfcraft_js::Layer> {
    info.layers.iter().map(|l| pdfcraft_js::Layer { name: l.name.clone(), on: l.visible, initial: l.initial }).collect()
}

/// A field as scripts see it: as the document has it, but shown as page actions and timers
/// left it (its `display` and push button icon), so a button stepping an animation steps from
/// the frame on screen.
pub(crate) fn live_state(
    doc: &Document,
    cos: &pdfcraft_cos::Document,
    f: &pdfcraft_forms::Field,
    info: &pdfcraft_js::DocInfo,
) -> pdfcraft_js::FieldState {
    let mut s = field_state(cos, f, info);
    let field = field_object_id(f.obj);
    if let Some(d) = doc.live.shown.get(&field) {
        s.display = *d;
    }
    if let Some(icon) = doc.live.icons.get(&field) {
        s.icon = *icon;
    }
    s
}

/// Whether a field with this `display` shows on screen.
fn on_screen(display: i32) -> bool {
    display == pdfcraft_js::DISPLAY_VISIBLE || display == pdfcraft_js::DISPLAY_NO_PRINT
}

/// A widget's object as the renderer names it, when its number fits.
fn object(w: &pdfcraft_forms::Widget) -> Option<(i32, i32)> {
    Some((i32::try_from(w.obj.num).ok()?, i32::from(w.obj.generation)))
}

/// The viewer's render configuration: the document's, with installed fonts, and the fields as
/// page actions and timers show them. Exports and printing use `doc.config`, without them.
pub(crate) fn screen_config(doc: &Document) -> pdfcraft_render::RenderConfig {
    with_live_view(doc, crate::display_config(&doc.config))
}

impl Document {
    /// What the viewer's own renderer reads this document's pages with: [`Document::display`]
    /// goes with it. For text that is put beside what the viewer read itself (a copy that covers
    /// pages the view has not read yet), so both come from the page as it is shown: the layers
    /// as they are turned now, comments hidden or not, fields as scripts show them. Guard: it
    /// allows installed fonts, so it is never for a raster that is saved, printed or handed to a
    /// tool; those use the document's own configuration.
    pub fn viewer_config(&self) -> pdfcraft_render::RenderConfig {
        screen_config(self)
    }
}

/// `config` with the fields as page actions and timers show them.
pub(crate) fn with_live_view(doc: &Document, config: pdfcraft_render::RenderConfig) -> pdfcraft_render::RenderConfig {
    let live = &doc.live;
    let annotations: Vec<(i32, i32, bool)> = doc
        .form
        .iter()
        .filter_map(|f| live.shown.get(&field_object_id(f.obj)).map(|d| (f, on_screen(*d))))
        .flat_map(|(f, on)| f.widgets.iter().filter_map(move |w| object(w).map(|(n, g)| (n, g, on))))
        .collect();
    let appearances: Vec<(i32, i32, i32, i32)> = doc
        .form
        .iter()
        .filter_map(|f| {
            let id = live.icons.get(&field_object_id(f.obj))?;
            // No icon: drawn with an object that isn't a form, so nothing (an empty button).
            let (num, generation) = id.map_or((0, 0), |id| ((id >> 16) as i32, (id & 0xffff) as i32));
            Some(f.widgets.iter().filter_map(move |w| object(w).map(|(n, g)| (n, g, num, generation))))
        })
        .flatten()
        .collect();
    pdfcraft_render::RenderConfig { annotations: std::sync::Arc::new(annotations), appearances: std::sync::Arc::new(appearances), ..config }
}

/// Draw the viewer with how fields show now.
fn use_live_view(doc: &mut Document) {
    doc.renderer = pdfcraft_render::RenderPool::new(doc.display.clone(), crate::render_threads(), screen_config(doc));
}

/// Turn layers on or off as a script set them (`ocg.state`), as the Layers panel does: how the
/// document is shown, not the document. Returns whether any changed.
pub(crate) fn set_layers(doc: &mut Document, layers: &[(usize, bool)]) -> bool {
    let mut changed = false;
    for &(i, on) in layers {
        if let Some(l) = doc.info.layers.get_mut(i)
            && l.visible != on
        {
            l.visible = on;
            changed = true;
        }
    }
    if changed {
        crate::layers::use_layer_choices(doc);
    }
    changed
}

/// Push buttons given another icon, by their object ([`field_object_id`]): the icon's form
/// object (`None`: no icon).
type IconChanges = Vec<(u64, Option<u64>)>;

/// The `display` and icon changes in `o`, against the fields as they were (`states`), taken out
/// of it: shown in the view instead of written into the document. Each is kept under the object
/// of the field it was made to (the one the script reached, when several share a name).
fn take_view_changes(states: &[pdfcraft_js::FieldState], o: &mut Outcome) -> (Vec<(u64, i32)>, IconChanges) {
    let mut shown = Vec::new();
    let mut icons = Vec::new();
    for a in &mut o.changed {
        let b = match a.object_id {
            Some(id) => states.iter().find(|s| s.object_id == Some(id)),
            None => states.iter().find(|s| s.name == a.name),
        };
        let Some(b) = b else { continue };
        // Every field read from the document has its object (`field_state`); a state without
        // one names no widget to show differently.
        if a.display != b.display {
            shown.extend(b.object_id.map(|field| (field, a.display)));
            a.display = b.display;
        }
        if a.icon_written && a.icon != b.icon {
            icons.extend(b.object_id.map(|field| (field, a.icon)));
        }
        a.icon = b.icon;
        a.icon_written = false;
    }
    (shown, icons)
}

/// Keep from the viewer what scripts showed and asked it for that nobody has taken yet, now that
/// `off` (the scripts documents run on their own, or JavaScript) was turned off: each message becomes a console
/// line and the requests are dropped with one line saying so. Errors and console output stay.
///
/// What waits is from scripts that ran unasked: a viewer takes what a script the reader asked
/// for said in the same step, and only a document nobody looks at keeps output waiting.
fn hold_waiting_effects(out: &mut crate::js::JsOutput, off: &str) {
    let alerts = std::mem::take(&mut out.alerts);
    let requests = std::mem::take(&mut out.requests);
    out.say(alerts.into_iter().map(|a| format!("A message of the document's scripts, not shown now that {off}: {}", a.text)));
    if !requests.is_empty() {
        out.say([format!("The document's scripts asked the viewer for {} thing(s) that were not done yet; ignored now that {off}", requests.len())]);
    }
}

/// What was turned off: the scripts documents run on their own, or JavaScript.
#[derive(Clone, Copy)]
pub(crate) enum TurnedOff {
    Automatic,
    JavaScript,
}

/// The scripts `doc` runs on its own, or JavaScript, were turned off: whatever of its page actions
/// and timers has not reached the viewer stops here, wherever it had got to. The actions queued
/// are dropped, the one on the script worker is ended with nothing of it applied, and what
/// scripts showed and asked the viewer for goes to the console, both what one brought to its
/// end outside a look did ([`LiveView::settled`]) and what waits to be taken
/// ([`hold_waiting_effects`]). What they changed in the document was applied before, and stays.
///
/// Guard: here, when the switch is turned, and not by asking the setting when the script is
/// done. A setting turned off and on again in between would say that it is on, and the action
/// that was turned off would be applied after all.
pub(crate) fn turned_off(doc: &mut Document, what: TurnedOff) {
    let off = match what {
        TurnedOff::Automatic => "automatic scripts are off",
        TurnedOff::JavaScript => "JavaScript is off",
    };
    doc.live.queue.clear();
    hold_waiting_effects(&mut doc.js_output, off);
    if let Some(settled) = &mut doc.live.settled {
        hold_waiting_effects(&mut settled.output, off);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(pending) = doc.live.pending.take_if(|pending| pending.unasked || matches!(what, TurnedOff::JavaScript)) {
        // The realm it ran in holds what it did there.
        if std::sync::Arc::ptr_eq(&doc.js_runtime, &pending.runtime) {
            crate::js::replace_runtime(&mut doc.js_runtime);
        }
        let mut run = ScriptRun::default();
        run.output.errors.push(pending.skipped(match what {
            TurnedOff::Automatic => "the scripts documents run on their own were turned off",
            TurnedOff::JavaScript => "JavaScript was turned off",
        }));
        count(&mut run, pending.timer.is_none());
        settle(doc, run);
    }
}

/// Keep what a page action or timer of `doc` did outside a look at the document for the next.
#[cfg(not(target_arch = "wasm32"))]
fn settle(doc: &mut Document, mut run: ScriptRun) {
    if let Some(earlier) = doc.live.settled.take() {
        run.after(earlier);
    }
    if !run.is_empty() {
        doc.live.settled = Some(run);
    }
}

impl Document {
    /// Whether this document has scripts that run on their own (as it opens, before it is
    /// saved or printed, as its pages are turned, on timers, as the pointer passes over a
    /// widget) which were kept from running,
    /// because such scripts are off ([`Session::set_automatic_scripts`]).
    pub fn automatic_scripts_kept_off(&self) -> bool {
        self.live.kept_off
    }
}

impl Session {
    /// Whether the scripts a document runs on its own run: as it opens (`/OpenAction` and its
    /// document-level scripts), before and after it is saved or printed (the catalog's `/AA`),
    /// as its pages are turned (page and annotation open and close actions), on timers, and as
    /// the pointer passes over a widget (its Mouse Enter and Mouse Exit actions).
    /// Off by default. Scripts the reader asks for are not among them: a button's, a link's,
    /// a field's as it is clicked, focused or filled in, the console's.
    pub fn automatic_scripts(&self) -> bool {
        self.automatic_scripts
    }

    /// Turn the scripts documents run on their own on or off ([`Session::automatic_scripts`]).
    /// Turned on, the page each open document is at counts as not read yet, so its open
    /// actions run at the next look; what a document runs as it opens runs when it is opened
    /// next.
    ///
    /// Turned off, it holds for everything not shown yet: the actions still queued are dropped,
    /// the one still running is ended, and what scripts showed or asked the viewer for that
    /// still waits to be taken (a document in a background tab keeps what it ran as it opened
    /// until its tab is looked at) goes to the console instead ([`turned_off`]). Turned on again
    /// at once, none of that comes back: the page's open actions run afresh.
    ///
    /// Set to what it is, it changes nothing.
    pub fn set_automatic_scripts(&mut self, on: bool) {
        // Guard: a caller that states the setting again (a tool call naming it, the saved
        // preferences read once more) turned nothing. Without this the page of every open
        // document counted as not read, so its open actions ran a second time at the next
        // look, and actions still waiting to run were dropped.
        if self.automatic_scripts == on {
            return;
        }
        self.automatic_scripts = on;
        if !on {
            self.automatic_scripts_offs = self.automatic_scripts_offs.wrapping_add(1);
        }
        for doc in &mut self.docs {
            if !on {
                turned_off(doc, TurnedOff::Automatic);
            }
            if on {
                doc.live.queue.clear();
                doc.live.page = None;
                doc.live.page_object = None;
                doc.live.kept_off = false;
            }
        }
    }

    /// [`Session::set_automatic_scripts`] on a session being built.
    pub fn with_automatic_scripts(mut self, on: bool) -> Self {
        self.automatic_scripts = on;
        self
    }

    /// Run `f` with the scripts documents run on their own allowed, whatever the setting: for a
    /// caller that asks for them by name (a tool that runs a page's actions or moves the script
    /// clock on), never for a viewer, which shows documents and must leave the choice to
    /// [`Session::set_automatic_scripts`].
    ///
    /// The setting itself stays as it is. Only the scripts asked for pass the gate; when one of
    /// them is the first script of the document and so starts its realm, the document-level
    /// scripts that run with it were not asked for, and what they show is settled by the
    /// setting ([`crate::js::settle_initializer`]).
    pub fn asking_for_automatic_scripts<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let was = std::mem::replace(&mut self.scripts_asked_for, true);
        let out = f(self);
        self.scripts_asked_for = was;
        out
    }

    /// Whether a script a document runs on its own passes now: they are turned on, or a caller
    /// is asking for them by name.
    fn automatic_scripts_pass(&self) -> bool {
        self.automatic_scripts || self.scripts_asked_for
    }

    /// The one gate of the scripts a document runs on its own: whether they run now. Every
    /// entry to them asks here (opening, the catalog's actions around saving and printing, a
    /// page change, the timers, the pointer passing over a widget), saying whether the document
    /// has `any` such script to run.
    ///
    /// It keeps a file from running code merely because it was opened or looked at: in this
    /// fork a document's scripts run when the reader does something that asks for them, unless
    /// [`Session::set_automatic_scripts`] turned the others on. A document that had some to
    /// run is marked ([`Document::automatic_scripts_kept_off`]), so the viewer can say so.
    pub(crate) fn runs_unasked(&mut self, id: DocId, any: bool) -> bool {
        if self.js_off {
            return false;
        }
        if self.automatic_scripts_pass() {
            return true;
        }
        if any && let Some(doc) = self.docs.iter_mut().find(|d| d.id == id) {
            doc.live.kept_off = true;
        }
        false
    }

    /// Keep the timers the realm of document `id` reported after a run of one of its scripts.
    pub(crate) fn keep_timers(&mut self, id: DocId, reported: &[pdfcraft_js::Timer]) {
        let Some(doc) = self.docs.iter_mut().find(|d| d.id == id) else { return };
        let runtime = doc.js_runtime.clone();
        doc.live.schedule(&runtime, reported);
    }

    /// How many timer reports document `id` has kept ([`Session::keep_timers`]): two readings
    /// that differ had a report between them.
    pub(crate) fn timer_reports(&self, id: DocId) -> u64 {
        self.get(id).map_or(0, |d| d.live.reports)
    }

    /// After any script of document `id` ran (a button, the console, a page action, a timer):
    /// turn layers as it asked, and let what was written into
    /// the document win over how page actions and timers showed that field: a `display` over
    /// whether they showed it (`displays`: the objects of the fields it was written to), an
    /// icon over the icon they gave it (`icons`). Each on its own: a field they hid stays
    /// hidden when only its icon is written.
    pub(crate) fn after_script(&mut self, id: DocId, o: &Outcome, displays: &[u64], icons: &[u64]) {
        let Some(doc) = self.docs.iter_mut().find(|d| d.id == id) else { return };
        let before = (doc.live.shown.len(), doc.live.icons.len());
        doc.live.shown.retain(|field, _| !displays.contains(field));
        doc.live.icons.retain(|field, _| !icons.contains(field));
        if (doc.live.shown.len(), doc.live.icons.len()) != before {
            use_live_view(doc);
        }
        set_layers(doc, &o.layers);
    }

    /// Run `script` (or timer `timer`) of document `id` in its realm, as a page action or timer
    /// runs: with the fields as the view shows them. Returns the fields as the script saw them.
    fn run_live(
        &mut self,
        id: DocId,
        script: &str,
        event: pdfcraft_js::Event,
        timer: Option<u32>,
    ) -> Result<(std::sync::Arc<Vec<pdfcraft_js::FieldState>>, Outcome), EditError> {
        let (states, job) = self.live_job(id, script, event, timer)?;
        let doc = self.get(id).ok_or(EditError::NoDocument)?;
        let o = doc.js_runtime.lock().map_err(|_| EditError::Invalid("document script runtime is unavailable".into()))?.run(job, &[]);
        Ok((states, o))
    }

    /// The job that runs a page action or timer of document `id`, and the fields it is given.
    fn live_job(
        &self,
        id: DocId,
        script: &str,
        event: pdfcraft_js::Event,
        timer: Option<u32>,
    ) -> Result<(std::sync::Arc<Vec<pdfcraft_js::FieldState>>, pdfcraft_js::session::Job), EditError> {
        let doc = self.get(id).ok_or(EditError::NoDocument)?;
        let cos = doc.editor.as_ref().map(|e| e.cos.clone()).ok_or_else(|| EditError::ReadOnly(doc.read_only_reason.clone().unwrap_or_default()))?;
        let mut runner = crate::js::JsRunner::new(&cos, &doc.name, self.field_highlight);
        // `this.pageNum` is the page the pane shows now, which a viewer tells before every
        // action: an action that waited reads where an earlier one went, not the page whose
        // change queued it (`live.page`, which only orders the changes). A caller without a
        // viewer (a tool) tells no page, and reads the one it asked to have read, or the one
        // a script went to since ([`Session::read_at`]).
        tell_view(doc, &mut runner.doc);
        let fields = pdfcraft_forms::fields(&cos);
        let states: Vec<_> = fields.iter().map(|f| live_state(doc, &cos, f, &runner.doc)).collect();
        let states = std::sync::Arc::new(states);
        let job = pdfcraft_js::session::Job {
            script: script.into(),
            event,
            doc: runner.doc,
            fields: states.clone(),
            doc_scripts: runner.doc_scripts,
            calculations: calculation_scripts(&cos, &fields),
            timer,
            unasked_layers: self.automatic_scripts,
        };
        Ok((states, job))
    }

    /// Run one page action or timer of document `id` and apply what it did. Fields it showed,
    /// hid or gave another icon change only how the document is shown; a value it changed, or
    /// a reset, changes the document (one undoable step). A timer runs unasked and again and
    /// again, so what it asks of the viewer (alerts, printing, navigation, links) goes to the
    /// console instead.
    ///
    /// For a caller that waits for its scripts ([`Session::set_live_script_wait`] not set: a
    /// tool, a test, the browser) the script has come to its end when this returns. A viewer's
    /// is started on the script worker and waited for no longer than the viewer said: past
    /// that it is [`Step::Pending`], and [`Session::live_poll`] applies what it did once it
    /// is done.
    fn live_step(&mut self, id: DocId, script: &str, event: pdfcraft_js::Event, timer: Option<u32>, now_ms: f64, run: &mut ScriptRun) -> Step {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(wait) = self.live_wait {
            let started = self.live_job(id, script, event, timer).and_then(|(states, job)| {
                let doc = self.get(id).ok_or(EditError::NoDocument)?;
                let mut runtime = doc.js_runtime.lock().map_err(|_| EditError::Invalid("document script runtime is unavailable".into()))?;
                let receiver = runtime.start(job).map_err(EditError::Invalid)?;
                Ok(LivePending {
                    run: LiveRun::Running(receiver),
                    states,
                    timer,
                    runtime: doc.js_runtime.clone(),
                    generation: doc.generation,
                    unasked: !self.scripts_asked_for,
                    started: std::time::Instant::now(),
                    started_ms: now_ms,
                    waited_for: false,
                })
            });
            let pending = match started {
                Ok(pending) => pending,
                Err(e) => {
                    run.output.errors.push(e.to_string());
                    return Step::Done { ran_away: false };
                }
            };
            let Some(doc) = self.docs.iter_mut().find(|d| d.id == id) else { return Step::Done { ran_away: false } };
            doc.live.pending = Some(pending);
            // No wait at all: the script is not looked for before the caller's next look, so
            // that a caller who asks for that (a test) knows what it finds after this one.
            if wait.is_zero() {
                return Step::Pending;
            }
            return self.live_poll(id, now_ms, wait, run).unwrap_or(Step::Done { ran_away: false });
        }
        let _ = now_ms;
        let (states, o) = match self.run_live(id, script, event, timer) {
            Ok(r) => r,
            Err(e) => {
                run.output.errors.push(e.to_string());
                return Step::Done { ran_away: false };
            }
        };
        Step::Done { ran_away: self.live_finish(id, &states, o, timer, run) }
    }

    /// Whether document `id` has a page action or timer running that its viewer does not wait
    /// for ([`Session::set_live_script_wait`]).
    pub fn live_script_pending(&self, id: DocId) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        return self.get(id).is_some_and(|doc| doc.live.pending.is_some());
        #[cfg(target_arch = "wasm32")]
        {
            let _ = id;
            false
        }
    }

    /// Whether a page action of document `id` is not done with yet: one waits to run, one is on
    /// the script worker, or what one did waits for the viewer's next look (it was brought to
    /// its end by something the reader asked for, [`Session::settle_live_script`]). All of them
    /// are of one page change, and belong to the pane it was taken in.
    ///
    /// Actions of pages that left the document count no more: the next look drops them, and
    /// takes the change to the page it looks at in the same breath.
    pub fn page_actions_unfinished(&mut self, id: DocId) -> bool {
        let Some(doc) = self.docs.iter_mut().find(|d| d.id == id) else { return false };
        follow_page(doc);
        self.page_actions_waiting(id) > 0 || self.page_action_running(id) || self.page_action_settled(id)
    }

    /// Whether what a page action of document `id` did waits for the look at its page.
    fn page_action_settled(&self, id: DocId) -> bool {
        self.get(id).is_some_and(|doc| doc.live.settled.as_ref().is_some_and(|run| run.actions > 0))
    }

    /// Look after the page actions and timers of every document that the viewer does not wait
    /// for, at `now_ms` on its clock: what they ask is answered as cancelled, and one that has
    /// run for its limit is stopped. Nothing is applied, which is for the look at the document,
    /// so a viewer calls this in every frame, also for documents in tabs behind the one in front
    /// and under a dialog. Whether any is still running: it is looked after again soon.
    ///
    /// Without this a page action that asked something waited for its tab to come to the
    /// front, holding its worker, and was then stopped for having taken too long.
    pub fn tend_live_scripts(&mut self, now_ms: f64) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut running = false;
            for pending in self.docs.iter_mut().filter_map(|doc| doc.live.pending.as_mut()) {
                pending.look(now_ms, std::time::Duration::ZERO);
                running |= matches!(pending.run, LiveRun::Running(_));
            }
            running
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = now_ms;
            false
        }
    }

    /// Whether the script document `id`'s viewer does not wait for is a page action: it belongs
    /// to the look at the page it was started in ([`Session::show_page_step`]), which is the
    /// one that applies what it did. A look at the timers leaves it alone.
    pub fn page_action_running(&self, id: DocId) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        return self.get(id).is_some_and(|doc| doc.live.pending.as_ref().is_some_and(|pending| pending.timer.is_none()));
        #[cfg(target_arch = "wasm32")]
        {
            let _ = id;
            false
        }
    }

    /// Look for the end of the page action or timer document `id`'s script worker is running,
    /// for at most `wait`, at `now_ms` on the caller's clock; `None` when none is running.
    ///
    /// Its result is applied when it has come to an end in the realm and the working file it
    /// was started with. If the document was edited since (an edit, undo, a save) or the realm
    /// was replaced, nothing of it is applied and that is said: what it did was for a document
    /// that is no longer this one. One that has run for [`LIVE_SCRIPT_LIMIT`] is stopped as any
    /// script is, and reported. (Turning JavaScript or the scripts documents run on their own off
    /// ends it there and then, [`turned_off`].)
    #[cfg(not(target_arch = "wasm32"))]
    fn live_poll(&mut self, id: DocId, now_ms: f64, wait: std::time::Duration, run: &mut ScriptRun) -> Option<Step> {
        let doc = self.docs.iter_mut().find(|d| d.id == id)?;
        let mut pending = doc.live.pending.take()?;
        let same_realm = std::sync::Arc::ptr_eq(&doc.js_runtime, &pending.runtime);
        if doc.generation != pending.generation || !same_realm {
            // The realm it ran in holds what it did there: it is not the document's any more.
            if same_realm {
                crate::js::replace_runtime(&mut doc.js_runtime);
            }
            run.output.errors.push(pending.skipped("the document changed"));
            return Some(Step::Done { ran_away: false });
        }
        pending.look(now_ms, wait);
        let o = match pending.run {
            LiveRun::Running(_) => {
                doc.live.pending = Some(pending);
                return Some(Step::Pending);
            }
            LiveRun::Complete(o) => {
                if let Ok(mut runtime) = pending.runtime.lock() {
                    runtime.acknowledge_completion();
                }
                *o
            }
            LiveRun::Stopped => {
                Outcome { execution_refused: true, error: Some("script worker did not complete within its limit".into()), ..Default::default() }
            }
        };
        Some(Step::Done { ran_away: self.live_finish(id, &pending.states, o, pending.timer, run) })
    }

    /// Before something the reader asked for acts on document `id` (an edit, undo, a button's
    /// or the console's script, the scripts around saving and printing): the page action or
    /// timer its script worker is running is waited for, for [`LIVE_SETTLE_WAIT`] at most, and
    /// what it did is applied, so that the reader's step comes after it and never in the
    /// middle of it. What it showed is kept for the viewer's next look.
    ///
    /// One that is not done by then is left running, and is not waited for a second time. The
    /// reader's step goes ahead on the document as it is: a script finds the worker busy and
    /// says so, and an edit makes the working file another, so the result of the script still
    /// running is dropped when it comes ([`Session::live_poll`]). Nothing of it is ever applied
    /// in part.
    pub(crate) fn settle_live_script(&mut self, id: DocId) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let no_wait = self.live_wait.is_some_and(|wait| wait.is_zero());
            let Some(doc) = self.docs.iter_mut().find(|d| d.id == id) else { return };
            let Some(pending) = &mut doc.live.pending else { return };
            // A caller that waits for no script waits for none here.
            let wait = if no_wait || std::mem::replace(&mut pending.waited_for, true) { std::time::Duration::ZERO } else { LIVE_SETTLE_WAIT };
            let now_ms = doc.live.clock;
            let page_action = pending.timer.is_none();
            let mut run = ScriptRun::default();
            if let Some(Step::Done { ran_away }) = self.live_poll(id, now_ms, wait, &mut run) {
                count(&mut run, page_action);
                self.live_step_done(id, ran_away, &mut run);
            }
            if let Some(doc) = self.docs.iter_mut().find(|d| d.id == id) {
                settle(doc, run);
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = id;
    }

    /// Whether the viewer waits for document scripts that run on their own, and how long.
    ///
    /// `None` (as a session starts): a page action or timer has come to its end when the call
    /// that ran it returns, which is what a tool, the command line and a test need. `Some`: a
    /// viewer, which draws on the thread that calls. The script runs on the document's script
    /// worker and the call waits for it no longer than this; one that takes longer goes on
    /// while the viewer draws ([`ScriptRun::held`]), and the next look applies what it did.
    /// The document's other page actions and timers wait for it, in order. With no time at
    /// all a script is never found done by the call that started it. In the browser, which has
    /// one thread, this changes nothing.
    pub fn set_live_script_wait(&mut self, wait: Option<std::time::Duration>) {
        self.live_wait = wait;
    }

    /// At a look at document `id`: what a script settled since the last look did, and the end
    /// of the one its script worker is running, if it has come.
    ///
    /// A script that ended is counted in `run` like one the look ran itself, and the look
    /// starts nothing after it: the caller does what it asked for first (a viewer its zoom or
    /// page), so that the next script reads the viewer as this one left it.
    fn live_look(&mut self, id: DocId, now_ms: f64, run: &mut ScriptRun) -> Look {
        let mut look = Look::Idle;
        if let Some(settled) = self.docs.iter_mut().find(|d| d.id == id).and_then(|doc| doc.live.settled.take()) {
            run.after(settled);
            look = Look::Ended;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let page_action = self.page_action_running(id);
            match self.live_poll(id, now_ms, std::time::Duration::ZERO, run) {
                Some(Step::Pending) => return Look::Running,
                Some(Step::Done { ran_away }) => {
                    count(run, page_action);
                    self.live_step_done(id, ran_away, run);
                    look = Look::Ended;
                }
                None => {}
            }
        }
        let _ = now_ms;
        look
    }

    /// A page action or timer of document `id` came to its end: the page actions behind one
    /// that ran away are given up.
    fn live_step_done(&mut self, id: DocId, ran_away: bool, run: &mut ScriptRun) {
        // An action that did not come to an end cost the script worker's whole limit. A page
        // can queue thousands: the rest are given up, and that is said.
        if ran_away
            && let Some(doc) = self.docs.iter_mut().find(|d| d.id == id)
            && !doc.live.queue.is_empty()
        {
            let left = std::mem::take(&mut doc.live.queue).len();
            run.output.errors.push(format!("{left} more page actions were not run: one before them did not come to an end"));
        }
    }

    /// Apply what a page action or timer of document `id` did (`o`, run with the fields
    /// `states`). Returns whether it ran away.
    fn live_finish(
        &mut self,
        id: DocId,
        states: &std::sync::Arc<Vec<pdfcraft_js::FieldState>>,
        mut o: Outcome,
        timer: Option<u32>,
        run: &mut ScriptRun,
    ) -> bool {
        let states = states.clone();
        let discard = o.execution_refused && !o.realm_untouched;
        let (shown, icons) = take_view_changes(&states, &mut o);
        if timer.is_some() {
            for a in std::mem::take(&mut o.alerts) {
                o.console.push(format!("A timer's alert: {}", a.text));
            }
            for r in std::mem::take(&mut o.requests) {
                if !matches!(r, Request::Reset(_)) {
                    o.console.push(format!("A timer asked for {r:?}; timers may only change fields"));
                } else {
                    o.requests.push(r);
                }
            }
        }
        let refused = o.execution_refused;
        let generation = self.get(id).map(Document::edit_generation);
        let layers = |s: &Session| s.get(id).map(|d| d.info.layers.iter().map(|l| l.visible).collect::<Vec<_>>());
        let layers_before = layers(self);
        // Page actions and timers run while the document is read: they add or show no template
        // pages (#1429), which would change the document as the reader moves through it.
        match self.apply_script_outcome(id, &states, o, false, crate::js::PageEdits::Unasked) {
            Ok(o) => {
                run.output.absorb(&o);
                // Only now: a script whose edits are refused shows nothing it did either.
                if !refused {
                    self.show_view_changes(id, shown, icons, run);
                }
            }
            Err(e) => run.output.errors.push(e.to_string()),
        }
        run.edited |= self.get(id).map(Document::edit_generation) != generation;
        run.layers |= layers(self) != layers_before;
        if discard {
            self.invalidate_javascript(id);
        }
        discard
    }

    /// Show the fields a page action or timer of document `id` showed or hid (`shown`) or gave
    /// another icon (`icons`), and add the pages they are on to `run`.
    fn show_view_changes(&mut self, id: DocId, shown: Vec<(u64, i32)>, icons: IconChanges, run: &mut ScriptRun) {
        if shown.is_empty() && icons.is_empty() {
            return;
        }
        let Some(doc) = self.docs.iter_mut().find(|d| d.id == id) else { return };
        for field in shown.iter().map(|(f, _)| f).chain(icons.iter().map(|(f, _)| f)) {
            for p in doc.form.iter().filter(|f| field_object_id(f.obj) == *field).flat_map(|f| f.widgets.iter().filter_map(|w| w.page)) {
                if !run.pages.contains(&p) {
                    run.pages.push(p);
                }
            }
        }
        doc.live.shown.extend(shown);
        doc.live.icons.extend(icons);
        use_live_view(doc);
    }

    /// Document `id` is read at page `page` (0-based), at `now_ms` on the caller's clock (on
    /// which its timers fall due). When the page changed, the close actions of the page it was
    /// at run, then `page`'s open actions (the page's own `/AA /O`, then each annotation's
    /// page-open and page-visible actions, such as an animation's widget), all of them before
    /// this returns. Cheap when nothing changed. With JavaScript off nothing runs.
    ///
    /// For callers that draw no frames (tools, tests). A viewer runs a frame's share, one
    /// action at a time ([`Session::show_page_step`]). Either way a page change is
    /// only taken, and an action only started, when the document's script worker can take it:
    /// [`ScriptRun::held`] says that something waits for a script still running.
    pub fn show_page(&mut self, id: DocId, page: usize, now_ms: f64) -> ScriptRun {
        self.show_page_within(id, page, now_ms, usize::MAX, false)
    }

    /// [`Session::show_page`] for a viewer, each frame: at most [`MAX_PAGE_ACTION_RUNS`] page
    /// actions run, and none is started once the call has taken about two frames' time. The
    /// rest wait in order ([`ScriptRun::waiting`]) and run at the next calls, before any timer
    /// and before a further page change is taken (the reader may have moved on meanwhile: the
    /// page they are at then is the next change, as if they had gone there straight away).
    pub fn show_page_frame(&mut self, id: DocId, page: usize, now_ms: f64) -> ScriptRun {
        self.show_page_within(id, page, now_ms, MAX_PAGE_ACTION_RUNS, true)
    }

    /// [`Session::show_page_frame`] one action at a time: the page change is taken as there, and
    /// the next waiting action runs if `share` has room for it ([`PageShare::left`]). A viewer
    /// does what the action asked of it (a zoom, a page, the field highlight) and tells the
    /// result ([`Session::set_javascript_view`]) before the next step, so each action reads the
    /// viewer as the one before left it. Run in one call, a frame's actions all read what
    /// the viewer was before the first, and what a page did depended on where the frame's
    /// bounds happened to cut its actions.
    pub fn show_page_step(&mut self, id: DocId, page: usize, now_ms: f64, share: &mut PageShare) -> ScriptRun {
        let run = self.show_page_within(id, page, now_ms, usize::from(share.left()), false);
        share.runs = share.runs.saturating_add(run.actions);
        run
    }

    /// Whether document `id`'s script worker would refuse a job now: another script is running
    /// or its result has not been taken yet.
    fn script_worker_busy(&self, id: DocId) -> bool {
        self.get(id).is_some_and(|doc| doc.js_runtime.lock().is_ok_and(|runtime| !runtime.can_start()))
    }

    /// The page change of document `id` to `page`, if it is one and can be taken now: the page
    /// is recorded and its actions are queued. Not while actions of the change before wait,
    /// and not while the script worker is busy, which would refuse them all after the page was
    /// recorded as read (`run.held`).
    fn take_page_change(&mut self, id: DocId, page: usize, run: &mut ScriptRun) {
        let Some(doc) = self.get(id) else { return };
        if !doc.live.queue.is_empty() || doc.live.page == Some(page) {
            return;
        }
        let cos = doc.editor.as_ref().map(|e| e.cos.clone());
        if cos.is_some() && self.script_worker_busy(id) {
            run.held = true;
            return;
        }
        let Some(doc) = self.docs.iter_mut().find(|d| d.id == id) else { return };
        // `before` is where the page read last stands now ([`follow_page`]), not where it
        // stood when it was read.
        let before = doc.live.page.replace(page).zip(doc.live.page_object.take());
        let Some(cos) = cos else { return };
        let opened = pdfcraft_forms::page_objects(&cos).get(page).copied();
        doc.live.page_object = opened;
        use pdfcraft_forms::PageEvent;
        // One budget for the whole change: the scripts are bounded together.
        let mut budget = pdfcraft_forms::PageScriptBudget::default();
        let mut queue = std::collections::VecDeque::new();
        let action = |event: &'static str, page: pdfcraft_cos::ObjRef| {
            move |s: pdfcraft_forms::PageScript| PageAction {
                event,
                page,
                field: s.field,
                target_id: s.field_object.map(field_object_id),
                script: s.script,
            }
        };
        if let Some((p, object)) = before {
            queue.extend(pdfcraft_forms::page_scripts_within(&cos, p, PageEvent::Close, &mut budget).into_iter().map(action("Close", object)));
        }
        if let Some(object) = opened {
            queue.extend(pdfcraft_forms::page_scripts_within(&cos, page, PageEvent::Open, &mut budget).into_iter().map(action("Open", object)));
        }
        doc.live.queue = queue;
        // What was not read is said, not dropped silently.
        if budget.left_out > 0 {
            run.output.errors.push(format!(
                "{} page actions were not run: the page's scripts are over {} bytes together",
                budget.left_out,
                pdfcraft_forms::MAX_PAGE_SCRIPT_BYTES
            ));
        }
        if budget.annotations_unread > 0 {
            run.output.errors.push(format!(
                "The actions of {} annotations were not read: only a page's first {} annotations are searched for page actions",
                budget.annotations_unread,
                pdfcraft_forms::MAX_PAGE_ANNOTATIONS
            ));
        }
    }

    /// [`Session::show_page`], running at most `max` page actions, and with `timed` none once
    /// the call has taken [`PAGE_ACTION_TIME`].
    fn show_page_within(&mut self, id: DocId, page: usize, now_ms: f64, max: usize, timed: bool) -> ScriptRun {
        let mut run = ScriptRun::default();
        let js_off = self.js_off;
        let Some(doc) = self.docs.iter_mut().find(|d| d.id == id) else { return run };
        doc.live.look(now_ms);
        follow_page(doc);
        // Read here, whether or not that is a page change: a script may have gone elsewhere
        // since. A viewer tells its page itself.
        if !doc.js_view_told {
            doc.js_page = page;
        }
        doc.live.change_waits = false;
        if js_off || doc.xfa_template.is_some() {
            // Nothing runs: actions still waiting are not kept for when JavaScript is on again.
            doc.live.queue.clear();
            self.live_look(id, now_ms, &mut run);
            return run;
        }
        // What the script still running did, if it is done: before anything else is started,
        // and with nothing started behind it in this look.
        let look = self.live_look(id, now_ms, &mut run);
        if look != Look::Idle {
            run.held = look == Look::Running;
            if let Some(doc) = self.docs.iter_mut().find(|d| d.id == id) {
                run.waiting = doc.live.queue.len();
                doc.live.change_waits = doc.live.page != Some(page);
                run.page_waits = doc.live.change_waits && !run.held;
            }
            return run;
        }
        if !self.automatic_scripts_pass() {
            // The page is still recorded, so that whether it has actions is read once for each
            // page change, not at every frame.
            let Some(doc) = self.docs.iter_mut().find(|d| d.id == id) else { return run };
            let before = doc.live.page.replace(page);
            if before != Some(page) {
                doc.live.page_object = doc.editor.as_ref().and_then(|e| pdfcraft_forms::page_objects(&e.cos).get(page).copied());
            }
            let any = before != Some(page)
                && doc.editor.as_ref().is_some_and(|e| {
                    use pdfcraft_forms::PageEvent;
                    let mut budget = pdfcraft_forms::PageScriptBudget::default();
                    !pdfcraft_forms::page_scripts_within(&e.cos, page, PageEvent::Open, &mut budget).is_empty()
                        || before.is_some_and(|p| !pdfcraft_forms::page_scripts_within(&e.cos, p, PageEvent::Close, &mut budget).is_empty())
                        || budget.exceeded()
                });
            self.runs_unasked(id, any);
            return run;
        }
        self.take_page_change(id, page, &mut run);
        let share = Share::new(timed);
        while run.actions < max {
            let Some(doc) = self.docs.iter_mut().find(|d| d.id == id) else { break };
            if doc.live.queue.is_empty() || (run.actions > 0 && share.spent()) {
                break;
            }
            // Asked before the action leaves the queue: a busy worker refuses the job, and the
            // action would be lost.
            if self.script_worker_busy(id) {
                run.held = true;
                break;
            }
            let Some(doc) = self.docs.iter_mut().find(|d| d.id == id) else { break };
            let Some(action) = doc.live.queue.pop_front() else { break };
            // The field went since the action was queued (deleted, with the widget that
            // carried the action): there is nothing left to run it for.
            if action.target_id.is_some_and(|field| !doc.form.iter().any(|f| field_object_id(f.obj) == field)) {
                continue;
            }
            let event = pdfcraft_js::Event {
                kind: "Page".into(),
                target: action.field,
                target_id: action.target_id,
                ..pdfcraft_js::Event::doc(action.event)
            };
            match self.live_step(id, &action.script, event, None, now_ms, &mut run) {
                Step::Done { ran_away } => {
                    run.actions += 1;
                    self.live_step_done(id, ran_away, &mut run);
                }
                // The rest wait for it: nothing overtakes a page action. It is counted by
                // the look that finds it done.
                Step::Pending => {
                    run.held = true;
                    break;
                }
            }
        }
        if let Some(doc) = self.docs.iter_mut().find(|d| d.id == id) {
            run.waiting = doc.live.queue.len();
            // The reader moved on while the actions of the change before waited: the page they
            // are at is the next change, taken at the next look, and the timers wait for it.
            doc.live.change_waits = doc.live.page != Some(page);
            run.page_waits = doc.live.change_waits && !run.held;
        }
        run
    }

    /// When document `id`'s next timer falls due, on the clock [`Session::show_page`] and
    /// [`Session::run_timers`] are given; `None` without timers (or with JavaScript off).
    pub fn next_timer(&mut self, id: DocId) -> Option<f64> {
        if self.js_off {
            return None;
        }
        let doc = self.docs.iter_mut().find(|d| d.id == id)?;
        let runtime = doc.js_runtime.clone();
        let next = doc.live.timers(&runtime).iter().map(|d| d.at).min_by(f64::total_cmp);
        // A timer a button's script set is one the document runs on its own from then on.
        if !self.runs_unasked(id, next.is_some()) {
            return None;
        }
        next
    }

    /// Run document `id`'s timers that are due at `now_ms`, earliest first, at most
    /// [`MAX_TIMER_RUNS`] of them. An interval that fell behind runs once and then counts its
    /// period from now, rather than catching up run by run. No timer runs while page actions
    /// wait ([`ScriptRun::waiting`]), while the change to the page last looked at has not been
    /// taken ([`ScriptRun::page_waits`]) or while another script of the document is still
    /// running ([`ScriptRun::held`]): those that are due stay due.
    pub fn run_timers(&mut self, id: DocId, now_ms: f64) -> ScriptRun {
        self.run_timers_at_most(id, now_ms, MAX_TIMER_RUNS)
    }

    /// [`Session::run_timers`], running at most `max` timers (and never more than
    /// [`MAX_TIMER_RUNS`]). With `max` 0 it only moves the clock on to `now_ms`: the timers still
    /// due run at the next call.
    pub fn run_timers_at_most(&mut self, id: DocId, now_ms: f64, max: usize) -> ScriptRun {
        let mut run = ScriptRun::default();
        let mut timers = false;
        if let Some(doc) = self.docs.iter_mut().find(|d| d.id == id) {
            doc.live.look(now_ms);
            let runtime = doc.js_runtime.clone();
            timers = !doc.live.timers(&runtime).is_empty();
        }
        // What the script still running did, if it is done: before anything else is started.
        // A page action's end is for the look at its page, and so is what one did that was
        // brought to its end outside a look: it belongs to the pane that page is shown in.
        if self.page_action_running(id) || self.page_action_settled(id) {
            run.held = true;
            return run;
        }
        let look = self.live_look(id, now_ms, &mut run);
        if look != Look::Idle {
            run.held = look == Look::Running;
            return run;
        }
        if max > 0 && !self.runs_unasked(id, timers) {
            return run;
        }
        for _ in 0..max.min(MAX_TIMER_RUNS) {
            if self.js_off {
                break;
            }
            // Page actions still waiting run first, as they would have without the wait.
            let waiting = self.get(id).map_or(0, |d| d.live.queue.len());
            if waiting > 0 {
                run.waiting = waiting;
                break;
            }
            // Asked before a due timer is taken off the list (a time-out) or moved on (an
            // interval): a busy worker refuses the job, and that run would be lost.
            if self.script_worker_busy(id) {
                run.held = self.next_timer(id).is_some_and(|at| at <= now_ms);
                break;
            }
            let Some(doc) = self.docs.iter_mut().find(|d| d.id == id) else { break };
            // The page shown is not the page last read: its change (the close actions of the
            // page left, the open actions of this one) runs before any timer does.
            if doc.live.change_waits {
                run.page_waits = true;
                break;
            }
            doc.live.look(now_ms);
            let runtime = doc.js_runtime.clone();
            let timers = doc.live.timers(&runtime);
            let Some(i) = timers.iter().enumerate().filter(|(_, d)| d.at <= now_ms).min_by(|a, b| a.1.at.total_cmp(&b.1.at)).map(|(i, _)| i) else {
                break;
            };
            let due = timers[i];
            if due.repeat {
                let next = due.at + f64::from(due.period_ms);
                timers[i].at = if next <= now_ms { now_ms + f64::from(due.period_ms) } else { next };
            } else {
                timers.remove(i);
            }
            let event = pdfcraft_js::Event { kind: "App".into(), ..pdfcraft_js::Event::doc("Timer") };
            match self.live_step(id, "", event, Some(due.id), now_ms, &mut run) {
                Step::Done { .. } => run.ran += 1,
                // Counted by the look that finds it done; the timers behind it wait.
                Step::Pending => {
                    run.held = true;
                    break;
                }
            }
        }
        run
    }

    /// How many page actions of document `id`'s last page change still wait to run.
    pub fn page_actions_waiting(&self, id: DocId) -> usize {
        self.get(id).map_or(0, |d| d.live.queue.len())
    }

    /// The clock of document `id`'s live scripts: the time it was last given (milliseconds).
    pub fn script_clock(&self, id: DocId) -> Option<f64> {
        Some(self.get(id)?.live.clock)
    }
}

impl Document {
    /// Whether the document's page actions and timers show `field` on screen (`Some`), over
    /// its widgets' own Hidden and NoView flags; `None` when they left it as the document has it.
    /// For the viewer's hit test: a frame they showed takes presses, and one they hid doesn't.
    /// The field object itself is asked about: another field of the same name has its own answer.
    pub fn shown_by_scripts(&self, field: &pdfcraft_forms::Field) -> Option<bool> {
        self.live.shown.get(&field_object_id(field.obj)).map(|d| on_screen(*d))
    }

    /// Whether `widget` of `field` shows on screen while the document is read: as its page
    /// actions and timers show the field ([`Self::shown_by_scripts`]), else by the widget's own
    /// Hidden and NoView flags. The viewer's one answer, for everything it does with a field on
    /// the page: the hit test, Tab and the arrow keys, focus, and what it draws over the widget
    /// (the page's raster shows the same, [`with_live_view`]). Asking the stored flag in one of
    /// them lets Tab reach, and the keyboard edit, a field its scripts took off the page.
    pub fn widget_shown(&self, field: &pdfcraft_forms::Field, widget: &pdfcraft_forms::Widget) -> bool {
        self.shown_by_scripts(field).unwrap_or(!widget.hidden)
    }
}

#[cfg(test)]
#[path = "live_scripts_tests.rs"]
mod tests;
