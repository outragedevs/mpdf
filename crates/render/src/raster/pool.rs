use super::{
    Arc, AssertUnwindSafe, AtomicRenderStats, InterpreterCache, InterpreterSettings, JoinHandle, Mutex, Ordering, PageRenderer, Pdf, Pixels,
    RenderCache, RenderConfig, RenderRequest, RenderStats, RenderedPage, RequestFailureKey, RequestKind, ResultReceiver, SharedInterpreterCache,
    Stopwatch, SyncSender, WorkQueue, catch_unwind, finish, panic_message, parse, render_page, take_warnings, warning_settings,
};
use super::{AtomicBool, Receiver, sync_channel};

/// How long one page may render before the pool gives up on it (the watchdog).
pub const STUCK_AFTER: std::time::Duration = std::time::Duration::from_secs(20);

#[derive(Clone, Copy, PartialEq, Eq)]
enum BusyStage {
    /// Parsing the document, shared or private. Not timed: a huge or damaged file is slow to
    /// open, not stuck, and giving up on it would fail every page of the pool. (Parsing has
    /// its own limits.) Rendering is timed from the moment parsing ends.
    Parsing,
    SharedRender,
    Private,
}

#[derive(Clone)]
pub(super) struct Busy {
    pub(super) request: RenderRequest,
    since: std::time::Instant,
    stage: BusyStage,
    pub(super) cancelled: Arc<AtomicBool>,
    valid: Arc<AtomicBool>,
    config_valid: Arc<AtomicBool>,
    parser_valid: Option<Arc<AtomicBool>>,
}

#[cfg(test)]
#[derive(Clone)]
pub(super) struct BusyPublishGate {
    pub(super) request: RenderRequest,
    pub(super) entered: std::sync::mpsc::Sender<()>,
    pub(super) release: Arc<Mutex<Receiver<()>>>,
}

#[cfg(test)]
#[derive(Clone)]
pub(super) struct RenderGate {
    pub(super) page: usize,
    pub(super) shared_generation: bool,
    pub(super) claimed: Arc<std::sync::atomic::AtomicBool>,
    pub(super) entered: Arc<std::sync::Barrier>,
    pub(super) release: Arc<std::sync::Barrier>,
    pub(super) finished: Arc<std::sync::Barrier>,
}

#[cfg(test)]
#[derive(Clone)]
pub(super) struct ParseGate {
    pub(super) entered: Arc<std::sync::Barrier>,
    pub(super) release: Arc<std::sync::Barrier>,
}

pub(super) struct ConfigState {
    pub(super) config: RenderConfig,
    pub(super) valid: Arc<AtomicBool>,
}

impl Default for ConfigState {
    fn default() -> Self {
        Self { config: RenderConfig::default(), valid: Arc::new(AtomicBool::new(true)) }
    }
}

/// State shared by the pool and its workers.
#[derive(Default)]
pub(super) struct Shared {
    /// Desired requests, active jobs and bounded completed results share one deduplication key.
    pub(super) queue: Arc<WorkQueue>,
    /// Current rendering configuration and validity token invalidated on [`RenderPool::set_config`].
    pub(super) config: Mutex<ConfigState>,
    /// Per worker id: the request it is rendering and since when.
    pub(super) busy: Mutex<Vec<Option<Busy>>>,
    /// Exact requests the watchdog gave up on: answered with an error at once, so a pathological
    /// request cannot trap every worker in turn while other scales, tiles, or generations remain usable.
    pub(super) stuck: Mutex<std::collections::HashSet<RequestFailureKey>>,
    stats: AtomicRenderStats,
    /// Per worker id: set to stop that worker's render at its next content operator once nobody
    /// can receive its answer (the pool was dropped, or the watchdog gave up on the render).
    /// Lock `busy` first when holding both.
    pub(super) stop: Mutex<Vec<Arc<std::sync::atomic::AtomicBool>>>,
    /// Optional one-shot callback invoked when a stopped/retired worker exits, so callers that
    /// declined to poll on a live retired thread still get a single wakeup to park once it finishes.
    on_retired_exit: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Test hook: hold one worker at the render boundary until the test releases it.
    #[cfg(test)]
    pub(super) render_gates: Mutex<Vec<RenderGate>>,
    /// Test hook: hold parser initialization until the test releases it.
    #[cfg(test)]
    pub(super) parse_gate: Mutex<Option<ParseGate>>,
    /// Test hook: make rendering this page take this long (cancellable).
    #[cfg(test)]
    pub(super) slow_page: Mutex<Option<(usize, std::time::Duration)>>,
    /// Test hook: make parser initialization take this long.
    #[cfg(test)]
    pub(super) slow_parse: Mutex<Option<std::time::Duration>>,
    /// Test hook: count parser initializations, including failed parses.
    #[cfg(test)]
    pub(super) parses: std::sync::atomic::AtomicUsize,
    pub(super) parser: PoolParser,
    #[cfg(test)]
    pub(super) panic_page: Mutex<Option<usize>>,
    #[cfg(test)]
    pub(super) render_started: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    pub(super) busy_publish_gate: Mutex<Option<BusyPublishGate>>,
    #[cfg(test)]
    pub(super) parser_stage_entries: Mutex<Vec<RenderRequest>>,
    #[cfg(test)]
    shared_render_delay: Mutex<Option<std::time::Duration>>,
}

pub(super) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(super) fn same_request(a: RenderRequest, b: RenderRequest) -> bool {
    // `preview` is excluded on purpose: it names the same work for cancellation, only the
    // detail level of the result differs.
    a.page == b.page && a.kind == b.kind && a.tile == b.tile && a.scale.to_bits() == b.scale.to_bits() && a.tag == b.tag
}

impl Shared {
    fn cancel_in_flight(&self, obsolete: &[RenderRequest]) {
        let busy = lock(&self.busy);
        for busy in busy.iter().flatten() {
            if obsolete.iter().copied().any(|request| same_request(request, busy.request)) {
                busy.cancelled.store(true, Ordering::Release);
                busy.valid.store(false, Ordering::Release);
            }
        }
    }
}

fn set_busy_stage(shared: &Shared, id: usize, stage: BusyStage, parser_valid: Option<Arc<AtomicBool>>) -> bool {
    let mut slots = lock(&shared.busy);
    let Some(Some(busy)) = slots.get_mut(id) else { return false };
    busy.parser_valid = parser_valid;
    if busy.stage != stage {
        busy.stage = stage;
        busy.since = std::time::Instant::now();
    }
    true
}

#[derive(Default)]
pub(super) enum ParserState {
    #[default]
    Empty,
    /// Previously `Ready`, released when the pool parked; retries as `Loading` on next work and
    /// transitions to `Private` (not `Failed`) if a racing panic calls `abandon()`.
    Parked,
    Loading {
        /// Set when the pool parks mid-parse so the completed `Pdf` is dropped instead of pinned.
        release_after: bool,
    },
    Ready(Option<(Arc<Pdf>, SharedInterpreterCache)>),
    /// A page failed after initialization: isolate subsequent work per worker.
    Private,
    /// Retired before it became ready (defensive: parsing is not timed, and only a shared
    /// render retires the parser). Retrying it on every worker cannot help.
    Failed,
}

pub(super) struct ParserInner {
    pub(super) state: ParserState,
    generation: u64,
    pub(super) valid: Arc<AtomicBool>,
}

impl Default for ParserInner {
    fn default() -> Self {
        Self { state: ParserState::Empty, generation: 0, valid: Arc::new(AtomicBool::new(true)) }
    }
}

#[derive(Default)]
pub(super) struct PoolParser {
    pub(super) inner: Mutex<ParserInner>,
    ready: std::sync::Condvar,
}

pub(super) enum AcquiredParser {
    /// Shared parser and decoded-image/object cache for the current password generation (may be
    /// `None` when parsing failed).
    Shared(Option<(Arc<Pdf>, SharedInterpreterCache)>, Arc<AtomicBool>),
    /// Shared parser was retired; fall back to a per-worker private parser.
    Private,
    /// Shared parser failed terminally before becoming ready; report parse error without retrying.
    Failed,
    /// Interrupted by cancellation, parking, or a password reset; retry without caching.
    Retry,
}

impl PoolParser {
    pub(super) fn acquire(&self, load: impl FnOnce() -> Option<Pdf>, cancelled: impl Fn() -> bool) -> AcquiredParser {
        let mut inner = lock(&self.inner);
        let (generation, valid) = loop {
            if cancelled() {
                return AcquiredParser::Retry;
            }
            match &inner.state {
                ParserState::Ready(ready) => return AcquiredParser::Shared(ready.clone(), inner.valid.clone()),
                ParserState::Private => return AcquiredParser::Private,
                ParserState::Failed => return AcquiredParser::Failed,
                ParserState::Loading { .. } => {
                    // Drop never joins a parser. A waiting worker must still notice
                    // its pool's disconnected wake channel while another thread is
                    // stuck in initialization and cannot signal this condition.
                    inner = self.ready.wait_timeout(inner, std::time::Duration::from_millis(50)).unwrap_or_else(std::sync::PoisonError::into_inner).0;
                }
                ParserState::Empty | ParserState::Parked => {
                    inner.state = ParserState::Loading { release_after: false };
                    break (inner.generation, inner.valid.clone());
                }
            }
        };
        drop(inner);
        // Parsing cannot hold the lifecycle mutex: watchdog/drop must remain nonblocking.
        // Even a panic in initialization publishes one terminal failure and wakes waiters.
        let ready = catch_unwind(AssertUnwindSafe(load)).ok().flatten().map(|pdf| (Arc::new(pdf), SharedInterpreterCache::new()));
        let mut inner = lock(&self.inner);
        let result = if inner.generation != generation {
            // Password changed while parsing: leave the newer generation's state untouched.
            AcquiredParser::Retry
        } else {
            match &inner.state {
                ParserState::Loading { release_after: false } => {
                    inner.state = ParserState::Ready(ready.clone());
                    AcquiredParser::Shared(ready, valid)
                }
                ParserState::Loading { release_after: true } => {
                    inner.state = ParserState::Empty;
                    AcquiredParser::Retry
                }
                ParserState::Private => AcquiredParser::Private,
                _ => AcquiredParser::Failed, // the watchdog retired initialization while it ran
            }
        };
        self.ready.notify_all();
        result
    }

    #[cfg(test)]
    pub(super) fn abandon(&self) {
        self.retire_if_current(None);
    }

    /// Release a cached shared `Pdf` while the pool is parked so background tabs drop parser
    /// memory; if parsing is currently in flight, mark it to drop once it finishes so a parked
    /// pool never pins the parsed document indefinitely.
    pub(super) fn park_release(&self) {
        let mut inner = lock(&self.inner);
        match &mut inner.state {
            ParserState::Ready(_) => inner.state = ParserState::Parked,
            ParserState::Loading { release_after } => *release_after = true,
            ParserState::Empty | ParserState::Parked | ParserState::Private | ParserState::Failed => {}
        }
    }

    /// Cancel any deferred parser release when the pool wakes before in-flight parsing finishes.
    pub(super) fn unpark(&self) {
        let mut inner = lock(&self.inner);
        if let ParserState::Loading { release_after } = &mut inner.state {
            *release_after = false;
        }
    }

    /// Reset parser state when the password changes so subsequent renders re-decrypt with the new
    /// credentials, invalidating the previous generation's token and issuing a fresh valid token.
    pub(super) fn reset_for_password(&self) {
        let mut inner = lock(&self.inner);
        inner.valid.store(false, Ordering::Release);
        inner.generation = inner.generation.wrapping_add(1);
        inner.valid = Arc::new(AtomicBool::new(true));
        inner.state = ParserState::Empty;
        self.ready.notify_all();
    }

    /// After a shared render failed or timed out: later work parses privately, per worker
    /// (for the rest of the pool's life: the old one-parser-per-worker memory use). A parser
    /// that never became ready stays failed. When `expected_valid` is `Some`, skips retirement if
    /// a newer password generation has already replaced the parser.
    fn retire_if_current(&self, expected_valid: Option<&Arc<AtomicBool>>) {
        let mut inner = lock(&self.inner);
        if let Some(expected) = expected_valid
            && !Arc::ptr_eq(&inner.valid, expected)
        {
            return;
        }
        inner.valid.store(false, Ordering::Release);
        inner.state = match &inner.state {
            ParserState::Loading { .. } | ParserState::Empty | ParserState::Failed => ParserState::Failed,
            _ => ParserState::Private,
        };
        self.ready.notify_all();
    }
}

/// Parking readiness of a [`RenderPool`] for a hidden background tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParkStatus {
    /// Already parked, running inline, or no active workers left to park.
    Idle,
    /// Active workers exist and are not blocked by a still-running watchdog-retired worker
    /// (including the brief teardown window after a retired worker's exit guard has already fired).
    Parkable,
    /// At least one watchdog-retired worker is still running inside its render loop and has not
    /// reached exit yet; callers should wait for [`RenderPool::notify_when_retired_exit`] instead
    /// of polling periodically.
    BlockedByRetired,
}

pub(super) struct WorkerHandle {
    join: JoinHandle<()>,
    exited: Arc<AtomicBool>,
}

impl WorkerHandle {
    /// Whether the OS thread has actually terminated (used for thread-cap and `park()` accounting).
    fn is_finished(&self) -> bool {
        self.join.is_finished()
    }

    /// Whether the worker is still inside its loop before running [`WorkerExitGuard`].
    fn is_running(&self) -> bool {
        !self.exited.load(Ordering::Acquire) && !self.join.is_finished()
    }

    #[cfg(test)]
    pub(super) fn join(self) -> std::thread::Result<()> {
        self.join.join()
    }
}

#[derive(Default)]
struct ParkState {
    parked: bool,
    /// Set by a non-empty `set_queue()` while parked so `try_recv()` finishes resuming once any
    /// draining parked workers exit, without waking an explicitly parked pool on mere polling.
    wake_requested: bool,
    resume_threads: usize,
    /// Workers withheld during a constrained `unpark()` while draining threads were still running.
    deferred_threads: usize,
    parked_workers: Vec<WorkerHandle>,
}

/// Renders pages on worker threads, most urgent request first.
///
/// **Watchdog:** a render running longer than `stuck_after` (default [`STUCK_AFTER`]) is given
/// up on. A timed-out *shared* render retires that parser and retries still-desired work
/// privately: the page may only have been waiting behind another page's decode. A private
/// timeout is reported as an error for that page and the page is not attempted again. Threads
/// cannot be killed: the stuck worker is told to stop at its next content operator, exits when
/// its render returns, and its late result is dropped; a single long operator, such as decoding
/// a huge image, still runs to its end. At most `threads` replacements are started per pool, so
/// a document full of pathological pages cannot spawn threads without bound. If every worker is
/// retired after that budget is spent, pending and future requests fail explicitly instead of
/// waiting forever.
pub struct RenderPool {
    pub(super) shared: Arc<Shared>,
    /// Lock order when acquiring multiple pool mutexes:
    /// `park_state` -> `shared.config` -> `shared.busy` -> `shared.stop` -> `wake` -> `_workers`
    /// -> `retired_workers` -> `replacements_left`.
    park_state: Mutex<ParkState>,
    wake: Mutex<Vec<SyncSender<()>>>,
    pub(super) results: ResultReceiver,
    pub(super) results_tx: Arc<WorkQueue>,
    bytes: Arc<Vec<u8>>,
    pub(super) _workers: Mutex<Vec<WorkerHandle>>,
    stuck_after: std::time::Duration,
    pub(super) replacements_left: Mutex<usize>,
    pub(super) retired_workers: Mutex<usize>,
    /// Used when threads are unavailable (spawn failure at startup or on unpark): requests are
    /// rendered on the calling thread inside `try_recv`, one per call.
    inline: std::cell::RefCell<Option<PageRenderer>>,
    #[cfg(test)]
    pub(super) fail_spawn: std::sync::atomic::AtomicBool,
}

impl RenderPool {
    pub fn new(bytes: Arc<Vec<u8>>, threads: usize, config: RenderConfig) -> Self {
        Self::with_mode(bytes, threads, config, false)
    }

    fn with_mode(bytes: Arc<Vec<u8>>, threads: usize, config: RenderConfig, inline: bool) -> Self {
        let threads = if inline { 0 } else { threads.max(1) };
        let shared = Arc::new(Shared::default());
        lock(&shared.config).config = config.clone();
        let results_tx = shared.queue.clone();
        let results = ResultReceiver(shared.queue.clone());
        let pool = Self {
            shared,
            park_state: Mutex::default(),
            wake: Mutex::new(Vec::new()),
            results,
            results_tx,
            bytes: bytes.clone(),
            _workers: Mutex::new(Vec::new()),
            stuck_after: STUCK_AFTER,
            replacements_left: Mutex::new(threads),
            retired_workers: Mutex::new(0),
            inline: std::cell::RefCell::new(None),
            #[cfg(test)]
            fail_spawn: std::sync::atomic::AtomicBool::new(false),
        };
        for _ in 0..threads {
            pool.spawn_worker();
        }
        if lock(&pool._workers).is_empty() {
            *pool.inline.borrow_mut() = Some(PageRenderer::new(bytes, config));
        }
        pool
    }

    /// Start one worker thread; returns whether it started.
    fn spawn_worker(&self) -> bool {
        #[cfg(test)]
        if self.fail_spawn.load(Ordering::Acquire) {
            return false;
        }
        let (id, stop) = {
            let mut busy = lock(&self.shared.busy);
            busy.push(None);
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            lock(&self.shared.stop).push(stop.clone());
            (busy.len() - 1, stop)
        };
        let (wtx, wrx) = sync_channel::<()>(1);
        let (shared, out, bytes) = (self.shared.clone(), self.results_tx.clone(), self.bytes.clone());
        let exited = Arc::new(AtomicBool::new(false));
        let worker_exited = exited.clone();
        match std::thread::Builder::new()
            .name(format!("pdfcraft-render-{id}"))
            .spawn(move || worker(id, bytes, shared, wrx, out, stop, worker_exited))
        {
            Ok(join) => {
                lock(&self.wake).push(wtx);
                lock(&self._workers).push(WorkerHandle { join, exited });
                true
            }
            Err(e) => {
                log::error!("could not spawn render worker {id}: {e}");
                false
            }
        }
    }

    /// A pool without worker threads: renders inside `try_recv` (the web path; also used in tests).
    pub fn new_inline(bytes: Arc<Vec<u8>>, config: RenderConfig) -> Self {
        Self::with_mode(bytes, 0, config, true)
    }

    /// `true` when rendering happens on the caller's thread (no worker threads available).
    pub fn is_inline(&self) -> bool {
        self.inline.borrow().is_some()
    }

    /// Snapshot the work counters collected by this pool.
    pub fn stats(&self) -> RenderStats {
        if let Some(renderer) = self.inline.borrow().as_ref() { renderer.stats() } else { self.shared.stats.snapshot() }
    }

    /// Change the watchdog limit (tests and benchmarks).
    pub fn set_stuck_after(&mut self, limit: std::time::Duration) {
        self.stuck_after = limit;
    }

    /// Replace desired work (most urgent first), retaining matching in-flight/completed jobs.
    /// Obsolete results are released before they reach the caller, and active obsolete renders
    /// are asked to stop at their next cancellation point.
    ///
    /// The contract: a result is delivered only while its request is in the latest queue.
    /// A caller still waiting for a page (or text, or a thumbnail) must keep listing it in
    /// every call, or the finished result is dropped to save memory.
    pub fn set_queue(&self, requests: Vec<RenderRequest>) {
        let has_work = !requests.is_empty();
        let obsolete = self.shared.queue.replace(requests);
        self.shared.cancel_in_flight(&obsolete);
        if has_work {
            lock(&self.park_state).wake_requested = true;
            self.ensure_workers();
        } else {
            lock(&self.park_state).wake_requested = false;
        }
        self.wake_workers();
    }

    /// Update rendering settings (layers, hidden comments, reading colours, etc.) in place,
    /// keeping existing worker threads, the parsed `Pdf` and per-worker image/font caches alive.
    /// In-flight and buffered results rendered under the old configuration are invalidated and
    /// still-desired requests are automatically retried under the new settings.
    ///
    /// Does not spawn new workers past the pool's watchdog replacement budget; callers that want
    /// a configuration change to recover an exhausted pool should check [`Self::is_exhausted`] and
    /// construct a fresh pool.
    pub fn set_config(&self, config: RenderConfig) {
        {
            let mut state = lock(&self.shared.config);
            if state.config == config {
                return;
            }
            let pw_changed = state.config.password != config.password;
            state.valid.store(false, Ordering::Release);
            // Reset the shared parser and clear the previous configuration's stuck blacklist
            // before publishing the new config/token so no worker can pair the new token with a
            // stale `Ready(None)` parse or a stale blacklist entry.
            if pw_changed {
                self.shared.parser.reset_for_password();
            }
            lock(&self.shared.stuck).clear();
            state.config = config.clone();
            state.valid = Arc::new(AtomicBool::new(true));
        }
        {
            let busy = lock(&self.shared.busy);
            for b in busy.iter().flatten() {
                b.cancelled.store(true, Ordering::Release);
                b.valid.store(false, Ordering::Release);
            }
        }
        self.shared.queue.invalidate_results();
        if let Some(r) = self.inline.borrow_mut().as_mut() {
            r.set_config(config);
        }
        self.wake_workers();
    }

    /// Whether every worker thread has been retired by the watchdog with no remaining replacement
    /// capacity (so further requests would fail until a fresh pool is created).
    pub fn is_exhausted(&self) -> bool {
        if self.is_inline() {
            return false;
        }
        let ps = lock(&self.park_state);
        if ps.parked || ps.deferred_threads > 0 {
            return false;
        }
        let workers = lock(&self._workers).len();
        workers > 0 && *lock(&self.retired_workers) >= workers
    }

    /// Whether this pool's workers are currently parked to save OS threads and parser/image caches.
    pub fn is_parked(&self) -> bool {
        lock(&self.park_state).parked
    }

    /// Shut down idle worker threads and release the shared `Pdf` and per-worker caches while a
    /// tab is hidden in the background. Returns `true` when the pool is parked. Refuses to park
    /// while any worker is still busy or a watchdog-retired worker is still running so watchdog
    /// recovery and thread bounds remain intact. The next non-empty [`Self::set_queue`]
    /// transparently restarts the same number of workers (falling back to inline rendering if the
    /// OS refuses to spawn any thread).
    pub fn park(&self) -> bool {
        if self.is_inline() {
            return false;
        }
        let mut ps = lock(&self.park_state);
        ps.parked_workers.retain(|h| !h.is_finished());
        if ps.parked {
            return true;
        }
        {
            let busy = lock(&self.shared.busy);
            let stop = lock(&self.shared.stop);
            let mut wake = lock(&self.wake);
            let mut workers = lock(&self._workers);
            let mut retired = lock(&self.retired_workers);
            let active = workers.len().saturating_sub(*retired);
            if active == 0 && ps.deferred_threads == 0 {
                return false;
            }
            if busy.iter().any(Option::is_some) || !self.shared.queue.is_idle() {
                return false;
            }
            // If a watchdog-retired worker is still running, keep the pool managed by the
            // watchdog rather than mixing an uninterruptible thread into `parked_workers`.
            let live = workers.iter().filter(|h| !h.is_finished()).count();
            if live > active {
                return false;
            }
            for s in stop.iter() {
                s.store(true, Ordering::Release);
            }
            wake.clear();
            ps.parked_workers.extend(workers.drain(..).filter(|h| !h.is_finished()));
            *retired = 0;
            ps.resume_threads = active.saturating_add(ps.deferred_threads);
            ps.deferred_threads = 0;
            ps.wake_requested = false;
            ps.parked = true;
        }
        self.shared.parser.park_release();
        true
    }

    /// Single atomic parking-readiness check for a hidden background tab.
    pub fn park_status(&self) -> ParkStatus {
        if self.is_inline() {
            return ParkStatus::Idle;
        }
        let ps = lock(&self.park_state);
        if ps.parked {
            return ParkStatus::Idle;
        }
        let workers = lock(&self._workers);
        let retired = *lock(&self.retired_workers);
        let active = workers.len().saturating_sub(retired);
        if active == 0 && ps.deferred_threads == 0 {
            return ParkStatus::Idle;
        }
        let running = workers.iter().filter(|h| h.is_running()).count();
        if running > active { ParkStatus::BlockedByRetired } else { ParkStatus::Parkable }
    }

    /// Register a one-shot callback invoked when a stopped/retired worker exits, so an idle UI
    /// window gets a single wakeup to retry [`Self::park`] without periodic polling. If no retired
    /// worker is still running by the time the callback is installed, invokes it immediately.
    pub fn notify_when_retired_exit(&self, f: impl FnOnce() + Send + 'static) {
        {
            let mut slot = lock(&self.shared.on_retired_exit);
            if slot.is_some() {
                return;
            }
            *slot = Some(Box::new(f));
        }
        if self.park_status() != ParkStatus::BlockedByRetired {
            let cb = lock(&self.shared.on_retired_exit).take();
            if let Some(cb) = cb {
                cb();
            }
        }
    }

    fn ensure_workers(&self) -> bool {
        if self.is_inline() {
            return false;
        }
        let mut ps = lock(&self.park_state);
        if !ps.parked && ps.deferred_threads == 0 {
            return false;
        }
        if ps.parked && !ps.wake_requested {
            return false;
        }
        ps.parked_workers.retain(|h| !h.is_finished());
        let draining = ps.parked_workers.len();
        if ps.parked {
            // Only recycle `busy`/`stop` slots once every previously parked worker has exited so
            // an exiting worker can never touch a newly spawned worker's slot.
            if draining == 0 {
                let mut busy = lock(&self.shared.busy);
                let mut stop = lock(&self.shared.stop);
                busy.clear();
                stop.clear();
            }
            let target = ps.resume_threads.max(1);
            // Never exceed the pool's active worker count while draining threads are still
            // running, and never deduct temporary overlap from the watchdog's replacement cap.
            let to_spawn = target.saturating_sub(draining);
            if to_spawn == 0 {
                return false;
            }
            ps.parked = false;
            ps.wake_requested = false;
            self.shared.parser.unpark();
            let mut spawned = 0usize;
            for _ in 0..to_spawn {
                if self.spawn_worker() {
                    spawned += 1;
                }
            }
            if spawned == 0 {
                // Match initial pool construction: if the OS refuses every worker thread, fall
                // back to inline rendering instead of leaving pending requests unanswered.
                let cfg = lock(&self.shared.config).config.clone();
                *self.inline.borrow_mut() = Some(PageRenderer::new(self.bytes.clone(), cfg));
                ps.deferred_threads = 0;
                return false;
            }
            // Only defer workers withheld for still-draining threads; do not spin-retry OS spawn
            // failures on every subsequent `try_recv`.
            ps.deferred_threads = target.saturating_sub(to_spawn);
            return true;
        }
        // Pool already resumed partially while draining threads were finishing; restore deferred
        // workers once as draining threads exit.
        let active = lock(&self._workers).len().saturating_sub(*lock(&self.retired_workers));
        let target = active.saturating_add(ps.deferred_threads);
        let live = active.saturating_add(draining);
        let to_spawn = target.saturating_sub(live).min(ps.deferred_threads);
        if to_spawn == 0 {
            return false;
        }
        let mut spawned = 0usize;
        for _ in 0..to_spawn {
            if self.spawn_worker() {
                spawned += 1;
            }
        }
        ps.deferred_threads = ps.deferred_threads.saturating_sub(to_spawn);
        spawned > 0
    }

    fn wake_workers(&self) {
        for w in lock(&self.wake).iter() {
            // One pending wakeup is sufficient; UI polling must not grow wake channels.
            let _ = w.try_send(());
        }
    }

    pub fn try_recv(&self) -> Option<RenderedPage> {
        if self.ensure_workers() {
            self.wake_workers();
        }
        if let Some(r) = self.inline.borrow_mut().as_mut() {
            if let Ok(page) = self.results.try_recv() {
                return Some(page);
            }
            let req = self.shared.queue.pop()?;
            let page = r.render(req);
            self.shared.queue.finish_inline(req);
            return Some(page);
        }
        if self.is_parked() {
            return self.results.try_recv().ok();
        }
        self.watchdog();
        let page = self.results.try_recv().ok();
        // Consuming a result releases byte/count capacity. An invalid parser generation
        // can also requeue work without returning a page, so wake in both cases.
        self.wake_workers();
        page.or_else(|| {
            let ps = lock(&self.park_state);
            if ps.parked {
                return None;
            }
            let workers = lock(&self._workers).len();
            if workers == 0 || *lock(&self.retired_workers) < workers {
                return None;
            }
            drop(ps);
            // Count successful handles, not reserved busy slots: thread spawning
            // can fail. No worker remains able to service these pending requests.
            let request = self.shared.queue.pop()?;
            self.shared.queue.finish_inline(request);
            Some(RenderedPage {
                request,
                width: 0,
                height: 0,
                rgba: Pixels::default(),
                error: Some("all render workers exceeded their time limits; close and reopen the document to try again".into()),
                text: None,
                warnings: Vec::new(),
                millis: 0,
            })
        })
    }

    /// Give up on renders that exceeded `stuck_after` (see the type docs).
    pub(super) fn watchdog(&self) {
        let ps = lock(&self.park_state);
        if ps.parked {
            return;
        }
        let mut gave_up = Vec::new();
        {
            let mut busy = lock(&self.shared.busy);
            // Lock order: `busy`, then `stop`.
            let stop = lock(&self.shared.stop);
            for (id, slot) in busy.iter_mut().enumerate() {
                if let Some(busy) = slot.clone()
                    && busy.stage != BusyStage::Parsing
                    && busy.since.elapsed() > self.stuck_after
                {
                    *slot = None; // the worker sees this and exits when it returns
                    // Told to stop at its next operator; its replacement retries the page.
                    busy.cancelled.store(true, Ordering::Release);
                    busy.valid.store(false, Ordering::Release);
                    if let Some(s) = stop.get(id) {
                        s.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    gave_up.push(busy);
                }
            }
        }
        {
            let mut retired = lock(&self.retired_workers);
            *retired = retired.saturating_add(gave_up.len());
        }
        for busy in gave_up {
            let req = busy.request;
            let config_current = busy.config_valid.load(Ordering::Acquire);
            if config_current {
                self.shared.parser.retire_if_current(busy.parser_valid.as_ref());
                if busy.stage == BusyStage::SharedRender {
                    // The shared cold-decode gate can make a healthy page wait
                    // behind another page. Only its private retry can attribute
                    // the timeout to this page; do not blacklist it here.
                    self.shared.queue.retry(req);
                } else {
                    let inserted = {
                        let mut stuck = lock(&self.shared.stuck);
                        if busy.config_valid.load(Ordering::Acquire) {
                            stuck.insert(req.into());
                            true
                        } else {
                            false
                        }
                    };
                    if inserted {
                        let what = if req.kind == RequestKind::Text { "text extraction for page" } else { "page" };
                        let error = format!(
                            "{what} {} took longer than {:.0} s and was skipped; the page may be damaged or extremely complex",
                            req.page + 1,
                            self.stuck_after.as_secs_f32().max(1.0)
                        );
                        self.shared.queue.abandon(
                            RenderedPage {
                                request: req,
                                width: 0,
                                height: 0,
                                rgba: Pixels::default(),
                                error: Some(error),
                                text: None,
                                warnings: Vec::new(),
                                millis: 0,
                            },
                            vec![busy.config_valid],
                        );
                    } else {
                        self.shared.queue.retry(req);
                    }
                }
            } else {
                // This render belonged to an older configuration: retire its stuck worker thread,
                // retire the shared parser only if still on the same generation, and retry `req`
                // under the new configuration without blacklisting or reporting a stale error.
                if let Some(pv) = &busy.parser_valid {
                    self.shared.parser.retire_if_current(Some(pv));
                }
                self.shared.queue.retry(req);
            }
            let mut left = lock(&self.replacements_left);
            if *left > 0 && self.spawn_worker() {
                *left -= 1;
            }
        }
    }
}

/// A pool's threads after [`RenderPool::retire`]. Idle ones exit at once; one still rendering is
/// told to stop at its next drawing operator and exits when its render returns, which a single
/// long operator (such as decoding a huge image) can delay.
pub struct Retiring(pub(crate) Vec<JoinHandle<()>>);

impl Retiring {
    /// The threads that haven't exited yet.
    pub fn running(&mut self) -> usize {
        self.0.retain(|h| !h.is_finished());
        self.0.len()
    }

    /// Whether every thread has exited.
    pub fn exited(&self) -> bool {
        self.0.iter().all(JoinHandle::is_finished)
    }
}

impl RenderPool {
    /// No replacement threads: when the watchdog gives up on a render, the request (and any
    /// later one) is answered with an error instead of starting another thread. For a caller that
    /// bounds how many render threads exist at once: the stuck thread keeps running until its
    /// operator returns, and a replacement would run beside it.
    pub fn without_replacements(self) -> Self {
        *lock(&self.replacements_left) = 0;
        self
    }

    /// This pool's threads that haven't exited (workers, replacements and draining parked
    /// workers; 0 when rendering inline or fully parked).
    pub fn threads(&self) -> usize {
        let mut ps = lock(&self.park_state);
        ps.parked_workers.retain(|h| !h.is_finished());
        let parked = ps.parked_workers.len();
        let active = lock(&self._workers).iter().filter(|h| !h.is_finished()).count();
        active.saturating_add(parked)
    }

    /// Drop the pool but keep its threads' handles, for a caller that bounds how many render
    /// threads run at once: a render the watchdog gave up on can outlive its pool.
    pub fn retire(self) -> Retiring {
        let mut handles = std::mem::take(&mut lock(&self.park_state).parked_workers);
        handles.extend(std::mem::take(&mut *lock(&self._workers)));
        drop(self);
        Retiring(handles.into_iter().map(|h| h.join).collect())
    }
}

impl Drop for RenderPool {
    fn drop(&mut self) {
        for busy in lock(&self.shared.busy).iter().flatten() {
            busy.cancelled.store(true, Ordering::Release);
            busy.valid.store(false, Ordering::Release);
        }
        for s in lock(&self.shared.stop).iter() {
            s.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// A worker's interpreter settings: the document's, stopping once the request is cancelled.
pub(super) fn worker_settings(config: &RenderConfig, stop: &Arc<std::sync::atomic::AtomicBool>) -> InterpreterSettings {
    InterpreterSettings { cancelled: Some(stop.clone()), ..config.settings() }
}

struct WorkerEpoch<'a> {
    pdf: Option<Arc<Pdf>>,
    cache: RenderCache<'a>,
    text_cache: InterpreterCache<'a>,
    parser_valid: Option<Arc<AtomicBool>>,
    password: Option<Arc<str>>,
}

/// Load or acquire the parsed `Pdf` and fresh caches for one worker epoch. Returns `None` when
/// interrupted by cancellation, parking, or a password reset so the caller retries without caching.
#[allow(clippy::too_many_arguments)]
fn acquire_worker_pdf<'a>(
    id: usize,
    bytes: &Arc<Vec<u8>>,
    password: Option<Arc<str>>,
    shared: &Shared,
    wake: &Receiver<()>,
    request_cancelled: &AtomicBool,
    config_valid: &AtomicBool,
    stop: &AtomicBool,
) -> Option<WorkerEpoch<'a>> {
    let load = || {
        #[cfg(test)]
        {
            shared.parses.fetch_add(1, Ordering::Relaxed);
            let gate = lock(&shared.parse_gate).clone();
            if let Some(gate) = gate {
                gate.entered.wait();
                gate.release.wait();
            }
            let delay = *lock(&shared.slow_parse);
            if let Some(delay) = delay {
                std::thread::sleep(delay);
            }
        }
        shared.stats.parser_builds.fetch_add(1, Ordering::Relaxed);
        parse(bytes, password.as_deref())
    };
    match shared.parser.acquire(load, || {
        request_cancelled.load(Ordering::Acquire)
            || !config_valid.load(Ordering::Acquire)
            || stop.load(Ordering::Acquire)
            || matches!(wake.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected))
    }) {
        AcquiredParser::Shared(ready, parser_valid) => {
            let (pdf, cache, text_cache) = match ready {
                Some((pdf, shared_cache)) => (Some(pdf), RenderCache::with_shared(&shared_cache), InterpreterCache::with_shared(&shared_cache)),
                None => (None, RenderCache::new(), InterpreterCache::new()),
            };
            Some(WorkerEpoch { pdf, cache, text_cache, parser_valid: Some(parser_valid), password })
        }
        AcquiredParser::Failed => {
            Some(WorkerEpoch { pdf: None, cache: RenderCache::new(), text_cache: InterpreterCache::new(), parser_valid: None, password })
        }
        AcquiredParser::Retry => None,
        AcquiredParser::Private => {
            let pdf = if !request_cancelled.load(Ordering::Acquire)
                && config_valid.load(Ordering::Acquire)
                && !stop.load(Ordering::Acquire)
                && set_busy_stage(shared, id, BusyStage::Parsing, None)
            {
                load().map(Arc::new)
            } else {
                None
            };
            Some(WorkerEpoch { pdf, cache: RenderCache::new(), text_cache: InterpreterCache::new(), parser_valid: None, password })
        }
    }
}

/// Clear `shared.busy[id]` after a render attempt, retiring the shared parser first on panic so
/// `park()` can never race a fresh `Loading` generation against retirement. Returns `true` if the
/// watchdog had already cleared the slot (the worker should exit).
fn finish_worker_busy(shared: &Shared, id: usize, panicked: bool, config_valid: &AtomicBool, parser_valid: Option<&Arc<AtomicBool>>) -> bool {
    let mut slots = lock(&shared.busy);
    if panicked && slots.get(id).is_some_and(Option::is_some) {
        if let Some(pv) = parser_valid {
            shared.parser.retire_if_current(Some(pv));
        } else if config_valid.load(Ordering::Acquire) {
            shared.parser.retire_if_current(None);
        }
    }
    slots.get_mut(id).is_none_or(|slot| slot.take().is_none())
}

struct WorkerExitGuard {
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    exited: Arc<AtomicBool>,
}

impl Drop for WorkerExitGuard {
    fn drop(&mut self) {
        self.exited.store(true, Ordering::Release);
        if self.stop.load(Ordering::Acquire) {
            let cb = lock(&self.shared.on_retired_exit).take();
            if let Some(cb) = cb {
                cb();
            }
        }
    }
}

pub(super) fn worker(
    id: usize,
    bytes: Arc<Vec<u8>>,
    shared: Arc<Shared>,
    wake: Receiver<()>,
    out: Arc<WorkQueue>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    exited: Arc<AtomicBool>,
) {
    let _exit_guard = WorkerExitGuard { shared: shared.clone(), stop: stop.clone(), exited };
    let warnings = Arc::new(Mutex::new(Vec::new()));
    // A local cell keeps Pdf borrows used by RenderCache stable. Drop both on an
    // epoch change/panic before publishing an error or taking another request.
    loop {
        let reset_result = {
            let parsed: std::cell::OnceCell<WorkerEpoch<'_>> = std::cell::OnceCell::new();
            loop {
                if parsed.get().is_some_and(|e| e.parser_valid.as_ref().is_some_and(|v| !v.load(Ordering::Acquire))) {
                    break None;
                }
                let next = shared.queue.pop();
                let Some(req) = next else {
                    if wake.recv().is_err() {
                        return; // pool dropped
                    }
                    continue;
                };
                if shared.queue.cancel_obsolete(req) {
                    continue;
                }
                let (config, config_valid) = {
                    let state = lock(&shared.config);
                    (state.config.clone(), state.valid.clone())
                };
                if parsed.get().is_some_and(|e| e.password != config.password) {
                    shared.queue.retry(req);
                    break None;
                }
                #[cfg(test)]
                if let Some(gate) = lock(&shared.busy_publish_gate).clone().filter(|gate| same_request(gate.request, req)) {
                    let _ = gate.entered.send(());
                    let _ = lock(&gate.release).recv();
                }
                let request_cancelled = Arc::new(AtomicBool::new(false));
                let request_valid = Arc::new(AtomicBool::new(true));
                if lock(&shared.stuck).contains(&req.into()) {
                    let error = format!("page {} was skipped earlier because rendering failed or took too long", req.page + 1);
                    let page = RenderedPage {
                        request: req,
                        width: 0,
                        height: 0,
                        rgba: Pixels::default(),
                        error: Some(error),
                        text: None,
                        warnings: Vec::new(),
                        millis: 0,
                    };
                    if out.send_valid_with_tokens(page, vec![config_valid]).is_err() {
                        return;
                    }
                    continue;
                }
                let start = Stopwatch::start();
                shared.stats.record_request(req);
                let (stage, initial_parser_valid) = parsed.get().map_or((BusyStage::Parsing, None), |e| {
                    if e.pdf.is_some() && e.parser_valid.is_some() {
                        (BusyStage::SharedRender, e.parser_valid.clone())
                    } else {
                        (BusyStage::Private, None)
                    }
                });
                {
                    let mut busy = lock(&shared.busy);
                    if stop.load(Ordering::Acquire) {
                        drop(busy);
                        shared.queue.retry(req);
                        return;
                    }
                    if !config_valid.load(Ordering::Acquire) {
                        drop(busy);
                        shared.queue.retry(req);
                        continue;
                    }
                    if let Some(slot) = busy.get_mut(id) {
                        *slot = Some(Busy {
                            request: req,
                            since: std::time::Instant::now(),
                            stage,
                            cancelled: request_cancelled.clone(),
                            valid: request_valid.clone(),
                            config_valid: config_valid.clone(),
                            parser_valid: initial_parser_valid,
                        });
                    }
                }
                if shared.queue.cancel_obsolete(req) {
                    if lock(&shared.busy).get_mut(id).is_none_or(|slot| slot.take().is_none()) {
                        return;
                    }
                    continue;
                }
                #[cfg(test)]
                lock(&shared.parser_stage_entries).push(req);
                // A request cancelled while it waited for the parser must not leave its abort
                // behind as this worker's parse: every later request would then fail as unparsable.
                let aborted = || request_cancelled.load(Ordering::Acquire) || !config_valid.load(Ordering::Acquire) || stop.load(Ordering::Acquire);
                if parsed.get().is_none() {
                    let init = acquire_worker_pdf(id, &bytes, config.password.clone(), &shared, &wake, &request_cancelled, &config_valid, &stop);
                    let Some(init) = init.filter(|e| !aborted() && e.parser_valid.as_ref().is_none_or(|v| v.load(Ordering::Acquire))) else {
                        if lock(&shared.busy).get_mut(id).is_none_or(|slot| slot.take().is_none()) {
                            return;
                        }
                        // Release the active key, retrying if demand returned during parsing.
                        shared.queue.retry(req);
                        continue;
                    };
                    let _ = parsed.set(init);
                }
                // Set just above when it was empty.
                let Some(WorkerEpoch { pdf, cache, text_cache, parser_valid, .. }) = parsed.get() else {
                    if lock(&shared.busy).get_mut(id).is_none_or(|slot| slot.take().is_none()) {
                        return;
                    }
                    continue;
                };
                let shared_generation = pdf.is_some() && parser_valid.is_some();
                // Acquisition may have waited or parsed privately after shared
                // fallback. Retire before any render work if the watchdog gave
                // this request to a replacement while initialization ran.
                let stage = if shared_generation { BusyStage::SharedRender } else { BusyStage::Private };
                let busy_parser_valid = shared_generation.then(|| parser_valid.clone()).flatten();
                if !set_busy_stage(&shared, id, stage, busy_parser_valid) {
                    return;
                }
                if shared.queue.cancel_obsolete(req) {
                    if lock(&shared.busy).get_mut(id).is_none_or(|slot| slot.take().is_none()) {
                        return;
                    }
                    continue;
                }
                if let Some(pv) = parser_valid
                    && !pv.load(Ordering::Acquire)
                {
                    if lock(&shared.busy).get_mut(id).is_none_or(|slot| slot.take().is_none()) {
                        return;
                    }
                    break Some((
                        finish(req, start, Err(("the shared parser was retired".into(), false)), Vec::new()),
                        vec![request_valid, config_valid, pv.clone()],
                    ));
                }
                #[cfg(test)]
                {
                    shared.render_started.fetch_add(1, Ordering::Relaxed);
                    let shared_delay = *lock(&shared.shared_render_delay);
                    if shared_generation && let Some(delay) = shared_delay {
                        std::thread::sleep(delay);
                    }
                    // Copy out first: a guard held in the `if let` would block the other workers.
                    let slow = *lock(&shared.slow_page);
                    if let Some((page, delay)) = slow
                        && page == req.page
                    {
                        let deadline = std::time::Instant::now() + delay;
                        while std::time::Instant::now() < deadline && !request_cancelled.load(Ordering::Acquire) {
                            std::thread::sleep(std::time::Duration::from_millis(1));
                        }
                    }
                }
                #[cfg(test)]
                let render_gate = lock(&shared.render_gates)
                    .iter()
                    .find(|gate| {
                        gate.page == req.page
                            && gate.shared_generation == shared_generation
                            && gate.claimed.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok()
                    })
                    .cloned();
                #[cfg(test)]
                if let Some(gate) = &render_gate {
                    gate.entered.wait();
                    gate.release.wait();
                }
                let settings = warning_settings(&worker_settings(&config, &request_cancelled), warnings.clone());
                lock(&warnings).clear();
                let r = catch_unwind(AssertUnwindSafe(|| {
                    #[cfg(test)]
                    if *lock(&shared.panic_page) == Some(req.page) {
                        panic!("injected page panic");
                    }
                    match pdf {
                        Some(pdf) => render_page(pdf, cache, text_cache, &settings, &config, req),
                        None => Err(("the document could not be parsed".into(), false)),
                    }
                }))
                .unwrap_or_else(|panic| Err((format!("renderer crashed on page {}: {}", req.page + 1, panic_message(&panic)), true)));
                let request_warnings = take_warnings(&warnings);
                let panicked = matches!(r, Err((_, true)));
                // If the watchdog cleared our slot meanwhile, it already answered for this request
                // and started a replacement: drop the late result and retire.
                let abandoned = finish_worker_busy(&shared, id, panicked, &config_valid, parser_valid.as_ref());
                if abandoned {
                    #[cfg(test)]
                    if let Some(gate) = render_gate {
                        gate.finished.wait();
                    }
                    return;
                }
                if panicked {
                    {
                        let mut stuck = lock(&shared.stuck);
                        if config_valid.load(Ordering::Acquire) {
                            stuck.insert(req.into());
                        }
                    }
                    break Some((finish(req, start, r, request_warnings), vec![request_valid, config_valid]));
                }
                let mut valid = vec![request_valid, config_valid];
                if let Some(pv) = parser_valid {
                    valid.push(pv.clone());
                    if !pv.load(Ordering::Acquire) {
                        break Some((finish(req, start, r, request_warnings), valid));
                    }
                }
                if out.send_valid_with_tokens(finish(req, start, r, request_warnings), valid).is_err() {
                    return;
                }
            }
        }; // drop the parser and its borrowing cache before delivering reset_result
        if let Some((page, valid)) = reset_result
            && out.send_valid_with_tokens(page, valid).is_err()
        {
            return;
        }
    }
}
