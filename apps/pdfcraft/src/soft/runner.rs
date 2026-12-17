//! The window and its event loop while mPDF draws on the processor.
//!
//! eframe owns the window for its GPU renderers and has no place for a third. This does what its
//! integrations do for mPDF's one window, with [`Painter`] where theirs call the GPU. It mirrors
//! these files of our eframe fork (`outragedevs/egui` at rev `c8de35d8`); compare them when egui is
//! updated:
//!
//! - `crates/eframe/src/native/run.rs`: the loop, repaint requests by pass number, a redraw the
//!   system owes, the throttle for a hidden window;
//! - `crates/eframe/src/native/epi_integration.rs`: settings and window geometry in the same
//!   `app.ron`, the close handshake (`ViewportCommand::CancelClose`), the window shown after its
//!   first frame, autosave and the save on exit;
//! - `crates/eframe/src/native/wgpu_integration.rs`: the window hidden until its first frame,
//!   accessibility, clipboard, IME and viewport commands through egui-winit.
//!
//! Carried over by hand from upstream PdfCraft's runner (storytold/pdfcraft#8129). Differences
//! from eframe, on purpose:
//!
//! - **Pacing.** Frames are [`Setup::frame_interval`] apart ([`super::pacing::frame_interval`]), as
//!   there is no display to wait for. Over Remote Desktop that keeps a burst of wheel events from
//!   becoming a queue of frames each to be encoded and sent. The session is read again on
//!   resize, scale change, uncover and focus, and once more 1.5 s later ([`SessionWatch`]); a move
//!   between Remote Desktop and the console changes the pacing with it.
//! - **Unchanged frames.** Each frame asks egui's `DamageTracker` whether its shapes look like the
//!   last frame's; such a frame is neither tessellated nor painted nor presented
//!   ([`needs_paint`]), but its texture changes are still taken in ([`Painter::skip`]).
//! - **Windows' own paint requests.** A `RedrawRequested` the loop didn't ask for (the window was
//!   uncovered, restored, the session reconnected) is answered by copying the area Windows wants
//!   from the pixels presented last ([`Painter::present_kept`]), without running the interface
//!   ([`answer_paint`]). The area is read inside the request, before winit counts the whole
//!   window as drawn.
//! - **Probe before the app.** The window is created hidden and the painter tried on it
//!   ([`Painter::probe`]) before the app is created. A failure up to there closes the window and
//!   hands the untouched app creator back ([`Ended::Fallback`]), so the same event loop can run
//!   eframe's wgpu path: Windows allows one event loop per process.
//! - **Recovery.** A frame that couldn't be painted (also one whose painter panicked) is tried
//!   again after a growing pause ([`retry_after`]), each time with a new presenter
//!   ([`Painter::recreate`]). Only failures that persist ([`FailureRun`]: for [`FAILING_FOR`] with
//!   nothing presented in between) ask the app to get ready for a restart
//!   (`pdfcraft_ui_egui::restart`), and once it is, the loop ends with [`Ended::Restart`]. If the
//!   app refuses (unsaved work it couldn't keep), the window stays and is painted as well as it
//!   can be, and the app is asked again after a growing pause ([`restart_retry_after`]).
//! - **Shown again.** Restored or reconnected, the window gets its kept pixels at once
//!   ([`Painter::present_kept`]), then a frame that draws only what changed while it was hidden.
//! - **Events.** The user-event type is eframe's own [`eframe::UserEvent`], so the event loop can
//!   be handed to `eframe::create_native` afterwards.
//! - **Lost pixels.** GDI drops a pending repaint region when a frame is presented, so every frame
//!   first takes the region Windows wants redrawn ([`Painter::expose`]), and a frame that couldn't
//!   be presented makes the next one paint the whole window ([`Painter::invalidate`]).
//! - **Settings.** Written through a staging file with an unpredictable name
//!   (`pdfcraft_platform::staging`), not in place. The window's size and place are saved only
//!   once it was shown ([`saves_geometry`]).
//!
//! `PDFCRAFT_SOFTWARE_FAULT` makes the painter fail on purpose ([`Fault`]), to try the fallback
//! and the recovery.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::UserEvent;
use egui::{ViewportBuilder, ViewportCommand, ViewportEvent, ViewportId, ViewportInfo};
use egui_winit::accesskit_winit;
use egui_winit::{ActionRequested, WindowGeometry, WindowSettings};
use pdfcraft_ui_egui::{perf, restart, scroll_shift};
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowId};

use super::compose::FrameInput;
use super::damage::ScrollRegion;
use super::fault::Fault;
use super::loop_rules::{
    FAILING_FOR, FailureRun, IdleReleaseWatch, OwedFrame, PaintAnswer, RESTART_POLL, RESTART_WAIT, Recovery, RestartWait, SessionWatch, answer_paint,
    drawn_frame, next_wake, paced_interval, pass_input, resize_repaints_now, restart_retry_after, restart_wait, retry_after, saves_geometry,
    waits_for_retry,
};
use super::pacing::{HIDDEN_INTERVAL, earliest_frame, interval_fps, needs_paint, wake_at};
use super::painter::Painter;
use super::raster::PixelRect;
use super::stats::{PaintStats, Painted};
use super::storage::FileStore;

/// eframe's keys in the settings file.
const WINDOW_KEY: &str = "window";
const MEMORY_KEY: &str = "egui";

/// The longest side of a texture egui may ask for. Matches `TILE_THRESHOLD` (4096) in `ui-egui`,
/// so page tiling is unchanged while keeping egui's font atlas width at 4096 px instead of 16384 px
/// (4× less RAM for both the epaint atlas and the software composer's copy).
const MAX_TEXTURE_SIDE: usize = 4096;

/// Host hook run once the software runner's winit window exists, before the app is created.
pub(crate) type WindowCreatedCallback<'a> = Box<dyn FnOnce(&Arc<Window>) + 'a>;

/// What the window is made from.
pub(crate) struct Setup<'a> {
    pub viewport: ViewportBuilder,
    /// `app.ron`; without one nothing is saved.
    pub settings_file: Option<PathBuf>,
    /// Secondary windows read `app.ron` once on startup and never write back to it.
    pub read_only_settings: bool,
    /// True when `--window-pos-px` (tab tear-off) requested full-size fitting inside the target monitor.
    pub window_pos_physical: bool,
    /// As `NativeOptions::clipboard_shortcuts`, so copy and paste keys behave as on eframe's path.
    pub clipboard_shortcuts: bool,
    /// The least time from one frame to the next.
    pub frame_interval: Duration,
    /// Explicit `PDFCRAFT_MAX_FPS` override (`Some(0)` uncapped, `Some(n)` fixed at `n` fps);
    /// `None` lets `frame_interval` follow remote/local session changes.
    pub max_fps: Option<u32>,
    pub app_creator: eframe::AppCreator<'a>,
    /// Called with the window before the app is created (the taskbar icon and monitor DPI hook).
    pub window_created: WindowCreatedCallback<'a>,
    /// The fault the painter has on purpose, to try the fallback and the recovery.
    pub fault: Fault,
    /// Whether the session was shown remotely when `frame_interval` was chosen: the value later
    /// reads of the session are compared with, so a change in between is noticed.
    pub remote: bool,
}

/// How the loop ended.
pub(crate) enum Ended<'a> {
    /// The window was closed.
    Closed,
    /// The painter couldn't start on the window, which was closed before the app was created:
    /// `app_creator` was not called, and can be handed to eframe on the same event loop.
    Fallback { reason: String, app_creator: eframe::AppCreator<'a> },
    /// The window could no longer be presented, even with a new presenter. The app kept its
    /// unsaved work for the next start, and closed; `list` names its saved documents to open
    /// (`pdfcraft_ui_egui::restart::files_to_open`).
    Restart { reason: String, list: Option<String>, javascript: Option<bool> },
}

/// Opens the window and runs until it is closed, on `event_loop`, which is left to be run again.
/// An error means the app was created and then stopped without its window working.
pub(crate) fn run<'a>(setup: Setup<'a>, event_loop: &mut EventLoop<UserEvent>) -> Result<Ended<'a>, String> {
    use winit::platform::run_on_demand::EventLoopExtRunOnDemand as _;
    let frame_interval = setup.frame_interval;
    let max_fps = setup.max_fps;
    let mut handler = Handler {
        setup: Some(setup),
        running: None,
        proxy: event_loop.create_proxy(),
        frame_interval,
        max_fps,
        last_frame: Instant::now(),
        next_repaint: None,
        owed: OwedFrame::default(),
        hidden_until: None,
        last_paint_error: None,
        failures: FailureRun::default(),
        retry_at: None,
        refusals: 0,
        restart_not_before: None,
        recreate_logged: None,
        error: None,
        fallback: None,
        restart: None,
    };
    let ran = event_loop.run_app_on_demand(&mut handler);
    // Saved and closed here if the loop stopped without saying so.
    if let Some(running) = handler.running.take() {
        running.save_and_exit();
    }
    if let Some((reason, app_creator)) = handler.fallback.take() {
        return Ok(Ended::Fallback { reason, app_creator });
    }
    if let Some((reason, list, javascript)) = handler.restart.take() {
        return Ok(Ended::Restart { reason, list, javascript });
    }
    let failed = handler.error.take().or_else(|| ran.err().map(|e| format!("the event loop stopped: {e}")));
    if let Some(e) = failed {
        log::error!("the software renderer stopped: {e}");
        return Err(e);
    }
    // The loop ended before the window was ever asked for: nothing of the app exists yet.
    if let Some(setup) = handler.setup.take() {
        return Ok(Ended::Fallback { reason: "the event loop ended before the window was created".to_owned(), app_creator: setup.app_creator });
    }
    Ok(Ended::Closed)
}

/// Whether the session is shown remotely now, by the same definition the painter was chosen and
/// paced by ([`Machine::shown_remotely`](crate::machine::Machine::shown_remotely)).
fn remote_session() -> bool {
    crate::machine::session().shown_remotely()
}

struct Handler<'a> {
    setup: Option<Setup<'a>>,
    running: Option<Running<'a>>,
    proxy: EventLoopProxy<UserEvent>,
    frame_interval: Duration,
    max_fps: Option<u32>,
    /// When the last frame started.
    last_frame: Instant,
    /// When egui next wants a frame.
    next_repaint: Option<Instant>,
    /// The frame the loop asked Windows to deliver as a `RedrawRequested`.
    owed: OwedFrame,
    /// Until when a hidden window rests after its last frame.
    hidden_until: Option<Instant>,
    /// The last painting failure logged, so a failure every frame is one line in the log.
    last_paint_error: Option<String>,
    /// Paints that failed since the last one presented.
    failures: FailureRun,
    /// When a failed paint is tried again; no frame is painted before.
    retry_at: Option<Instant>,
    /// Restart requests the app refused since the last frame presented.
    refusals: u32,
    /// After a refusal, when the app may be asked again; until then the presenter is only made
    /// anew.
    restart_not_before: Option<Instant>,
    /// The refusal count when "presenter made anew" was last logged, so a presenter made anew on
    /// every retry while the app refuses to restart is one line per backoff step.
    recreate_logged: Option<u32>,
    /// Why the app stopped without a working window.
    error: Option<String>,
    /// Why the painter couldn't start, and the app creator it didn't use.
    fallback: Option<(String, eframe::AppCreator<'a>)>,
    /// Why the app is to be started again, the saved documents to open, and the live JS flag.
    restart: Option<(String, Option<String>, Option<bool>)>,
}

impl Handler<'_> {
    fn schedule(&mut self, when: Instant) {
        self.next_repaint = Some(self.next_repaint.map_or(when, |sooner| sooner.min(when)));
    }

    /// Saves, closes the window and ends the loop.
    fn shut_down(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(running) = self.running.take() {
            running.save_and_exit();
        }
        event_loop.exit();
    }

    /// Runs one frame now.
    fn frame(&mut self, event_loop: &ActiveEventLoop, logic_only: bool) {
        let Some(running) = self.running.as_mut() else { return };
        self.last_frame = Instant::now();
        if let Some(stats) = &mut running.stats {
            stats.paced(self.frame_interval);
        }
        match running.frame(event_loop, logic_only) {
            Ok(pass) => {
                if pass.drawn {
                    self.owed.drawn();
                }
                if pass.presented {
                    self.presented();
                }
                if pass.close {
                    self.shut_down(event_loop);
                }
            }
            Err(e) => self.paint_failed(event_loop, e),
        }
    }

    /// Something reached the window: the recovery starts afresh.
    fn presented(&mut self) {
        self.failures.presented();
        self.retry_at = None;
        self.refusals = 0;
        self.restart_not_before = None;
        self.recreate_logged = None;
    }

    /// A frame or a kept area couldn't be presented. The window keeps its last picture and the
    /// documents stay open; the paint is tried again after a pause, with a new presenter, and a
    /// restart is asked for only once presents have kept failing for [`FAILING_FOR`].
    fn paint_failed(&mut self, event_loop: &ActiveEventLoop, e: String) {
        if self.last_paint_error.as_deref() != Some(e.as_str()) {
            log::error!("the window was not redrawn: {e}");
            self.last_paint_error = Some(e.clone());
        }
        let now = Instant::now();
        let recovery = self.failures.failed(now);
        let retry = now + retry_after(self.failures.count());
        self.retry_at = Some(retry);
        self.schedule(retry);
        let Some(running) = self.running.as_mut() else { return };
        let recovery = match recovery {
            // The app refused a restart a moment ago: keep painting with a new presenter instead.
            Recovery::Restart if waits_for_retry(self.restart_not_before, Instant::now()) => Recovery::Recreate,
            recovery => recovery,
        };
        match recovery {
            Recovery::Recreate => {
                let (painter, window) = (&mut running.painter, &running.window);
                match guarded(|| painter.recreate(window)).and_then(|made| made) {
                    Ok(()) => {
                        if self.recreate_logged != Some(self.refusals) {
                            log::warn!("the window's presenter was made anew");
                            self.recreate_logged = Some(self.refusals);
                        }
                    }
                    Err(again) => self.ask_restart(event_loop, format!("{e}; a new presenter couldn't be made: {again}")),
                }
            }
            Recovery::Restart => {
                self.ask_restart(event_loop, format!("{e}; presents kept failing for at least {FAILING_FOR:?}, with a new presenter too"))
            }
        }
    }

    /// Asks the app to get ready for a restart, and runs its logic until it is, for at most
    /// [`RESTART_WAIT`]. Ready, the loop ends with [`Ended::Restart`]. If the app refuses, or
    /// doesn't answer in time (the request is then taken back, so it never answers later), it goes
    /// on running and the window is painted as well as it can be: the paint already scheduled
    /// tries again, with a new presenter, and the app is asked again only after
    /// [`restart_retry_after`]. Only the app's answer says every unsaved change was kept.
    fn ask_restart(&mut self, event_loop: &ActiveEventLoop, reason: String) {
        if waits_for_retry(self.restart_not_before, Instant::now()) {
            return;
        }
        let Some(running) = self.running.as_mut() else { return };
        log::error!("the window can't be presented: {reason}; asking the app to get ready for a restart");
        restart::request(&running.ctx, &reason);
        let deadline = Instant::now() + RESTART_WAIT;
        loop {
            let close = matches!(running.frame(event_loop, true), Ok(Pass { close: true, .. }));
            let refused = restart::refused(&running.ctx);
            match restart_wait(restart::ready(&running.ctx), refused.is_some(), close, Instant::now() >= deadline) {
                RestartWait::Restart => {
                    self.restart = Some((reason, restart::files_to_open(&running.ctx), restart::javascript(&running.ctx)));
                    self.shut_down(event_loop);
                    return;
                }
                RestartWait::KeepRunning => {
                    let why = refused.unwrap_or_else(|| {
                        restart::withdraw(&running.ctx);
                        format!("no answer within {RESTART_WAIT:?}")
                    });
                    self.refusals = self.refusals.saturating_add(1);
                    let wait = restart_retry_after(self.refusals);
                    self.restart_not_before = Some(Instant::now() + wait);
                    log::error!(
                        "the app refused to restart ({why}), attempt {}; the window stays and is painted as it can be, the app is asked again in {wait:?} at the earliest",
                        self.refusals
                    );
                    return;
                }
                RestartWait::Closed => {
                    // The app closed meanwhile without answering (the user quit): nothing to restart.
                    self.shut_down(event_loop);
                    return;
                }
                RestartWait::Wait => std::thread::sleep(RESTART_POLL),
            }
        }
    }

    /// Frames are paced for the session as last read: one that turned remote is paced as a
    /// remote one from now on, and the other way round, unless `PDFCRAFT_MAX_FPS` fixed the rate.
    fn follow_session(&mut self) {
        let changed = self.running.as_mut().and_then(|running| running.session_changed.take());
        if changed.is_some() {
            let updated = paced_interval(self.frame_interval, changed, self.max_fps);
            if updated != self.frame_interval {
                self.frame_interval = updated;
                if let Some(running) = self.running.as_ref() {
                    pdfcraft_ui_egui::effects::set_frame_cap(&running.ctx, interval_fps(updated));
                }
                log::debug!("frames are now at least {:?} apart", self.frame_interval);
            }
        }
    }

    fn earliest(&self, hidden: bool) -> Instant {
        let paced = earliest_frame(self.last_frame, self.frame_interval, self.hidden_until, hidden);
        // After a failed paint, nothing is painted before its retry is due.
        self.retry_at.map_or(paced, |retry| paced.max(retry))
    }

    /// Asks for the frame egui wants once it is due, and sleeps until the next thing to do.
    fn pace(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        if self.owed.expired(now) {
            // The system didn't deliver the redraw (the window was hidden meanwhile, or its
            // messages are queued behind others): keep the app's own work going. The frame stays
            // due, so the redraw still draws it if it comes late, and is asked for again below.
            self.frame(event_loop, true);
            if let Some(when) = self.owed.ask_again_at(now) {
                self.schedule(when);
            }
        }
        let idle_due = if let Some(running) = self.running.as_mut() {
            if running.session.due(now) {
                running.read_session();
            }
            running.idle_release.update(running.window_hidden(), now);
            running.idle_release.due(now)
        } else {
            false
        };
        if idle_due {
            if let Some(running) = self.running.as_ref() {
                pdfcraft_ui_egui::effects::request_idle_release(&running.ctx);
            }
            self.frame(event_loop, true);
            if let Some(running) = self.running.as_mut() {
                let retry = pdfcraft_ui_egui::effects::take_idle_release_retry(&running.ctx);
                if running.window_hidden() {
                    running.flush_hidden_textures();
                    running.painter.release_buffer();
                    running.idle_release.note_release(retry, now);
                } else {
                    running.idle_release.update(false, now);
                }
            }
        }
        self.follow_session();
        let window = self.running.as_ref().map(|running| Arc::clone(&running.window));
        let is_hidden = window.as_deref().is_some_and(hidden);
        if let (Some(when), Some(window)) = (self.next_repaint, &window)
            && when.max(self.earliest(is_hidden)) <= now
            && self.owed.deadline().is_none()
        {
            self.next_repaint = None;
            if is_hidden {
                // Windows sends a hidden window no `RedrawRequested`, so the frame runs from here:
                // commands such as "show the window" are carried out, nothing is painted.
                self.frame(event_loop, false);
                self.hidden_until = Some(Instant::now() + HIDDEN_INTERVAL);
            } else {
                window.request_redraw();
                self.owed.ask(now);
            }
        }
        let wake = wake_at(self.next_repaint.map(|when| when.max(self.earliest(is_hidden))), self.owed.deadline());
        // The later read of the session and idle resource release, the only wake-ups while nothing
        // else is due.
        let recheck = self.running.as_ref().and_then(|running| running.session.recheck_at());
        let idle = self.running.as_ref().and_then(|running| running.idle_release.wake_at());
        let wake = next_wake(next_wake(wake, recheck), idle);
        event_loop.set_control_flow(wake.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }

    /// The window was shown again (restored, the session reconnected): the kept pixels are copied
    /// to all of it at once, unless they aren't the window's picture; the frame already asked for
    /// then draws it whole.
    fn uncovered(&mut self, event_loop: &ActiveEventLoop) {
        let Some(running) = self.running.as_mut() else { return };
        let window = running.pixels();
        if waits_for_retry(self.retry_at, Instant::now()) {
            if !window.is_empty()
                && let Err(e) = running.expose(window)
            {
                self.paint_failed(event_loop, e);
            }
            return;
        }
        if let PaintAnswer::Kept(area) = answer_paint(false, running.painter.needs_whole(&running.window), None, window) {
            self.present_kept(event_loop, area);
        }
    }

    /// Copies `area` again from the kept pixels. A failure is not tried again here: only the retry
    /// after a pause paints again.
    fn present_kept(&mut self, event_loop: &ActiveEventLoop, area: PixelRect) {
        let Some(running) = self.running.as_mut() else { return };
        match running.present_kept(area) {
            Ok(true) => {
                log::debug!("presented kept pixels {area:?}");
                self.presented();
            }
            Ok(false) => {}
            Err(e) => self.paint_failed(event_loop, e),
        }
    }

    /// A `RedrawRequested`: a frame the loop asked for, or Windows asking for part of the window
    /// again. That part is read here: winit counts the whole window as drawn once this returns.
    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        // Ours also when it comes after the loop stopped waiting for it: the frame is still due.
        let requested_by_us = self.owed.arrived();
        let Some(running) = self.running.as_mut() else { return };
        let update = running.update_area();
        let window = running.pixels();
        if waits_for_retry(self.retry_at, Instant::now()) {
            // A failed paint is tried again soon; it presents this area too. Painting now would
            // run failing frames as fast as Windows asks.
            let area = update.unwrap_or(window).intersect(window);
            if !area.is_empty()
                && let Err(e) = running.expose(area)
            {
                self.paint_failed(event_loop, e);
            }
            return;
        }
        match answer_paint(requested_by_us, running.painter.needs_whole(&running.window), update, window) {
            PaintAnswer::Frame => self.frame(event_loop, false),
            PaintAnswer::Kept(area) => self.present_kept(event_loop, area),
            PaintAnswer::Nothing => {}
        }
    }
}

/// The pixels of an update area Windows reports.
fn update_area(rect: winsafe::RECT) -> PixelRect {
    PixelRect::new(rect.left, rect.top, rect.right, rect.bottom)
}

/// Runs a painter call with a panic caught: a panic in the painter is not the app's, and is
/// recovered from like a present that failed, so the window and the documents stay.
fn guarded<R>(call: impl FnOnce() -> R) -> Result<R, String> {
    catch_unwind(AssertUnwindSafe(call)).map_err(|panic| format!("the painter panicked: {}", panic_text(&*panic)))
}

/// The text of a caught panic, for the log.
fn panic_text(panic: &(dyn std::any::Any + Send)) -> &str {
    panic.downcast_ref::<&str>().copied().or_else(|| panic.downcast_ref::<String>().map(String::as_str)).unwrap_or("no message")
}

/// The window's own handle, to ask Windows what it wants redrawn. It is found among this thread's
/// windows by value, as winsafe makes a handle from a raw one only in `unsafe` code. `None` only if
/// it isn't there, and then every frame presents just what changed, as before.
fn own_handle(window: &Window) -> Option<winsafe::HWND> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else { return None };
    let wanted = handle.hwnd.get().cast_unsigned();
    let mut found = None;
    // The search stops at the window, which Windows reports as an error: the result says nothing.
    let _ = winsafe::EnumThreadWindows(winsafe::GetCurrentThreadId(), |hwnd| {
        if hwnd.ptr().addr() == wanted {
            found = Some(hwnd);
            false
        } else {
            true
        }
    });
    found
}

/// Whether the window is hidden or minimized, and so gets no redraws from Windows.
fn hidden(window: &Window) -> bool {
    window.is_visible() == Some(false) || window.is_minimized() == Some(true)
}

impl ApplicationHandler<UserEvent> for Handler<'_> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let Some(setup) = self.setup.take() else { return };
        match Running::start(setup, event_loop, &self.proxy) {
            Ok(mut running) => {
                // Compared with the read the pacing was chosen by: a change since is logged and
                // paced at once.
                running.read_session();
                self.running = Some(running);
                self.follow_session();
                self.frame(event_loop, false);
                self.pace(event_loop);
            }
            Err(Failed::BeforeApp { reason, app_creator }) => {
                self.fallback = Some((reason, app_creator));
                event_loop.exit();
            }
            Err(Failed::AfterApp(e)) => {
                self.error = Some(e);
                event_loop.exit();
            }
        }
    }

    fn new_events(&mut self, _event_loop: &ActiveEventLoop, _cause: StartCause) {}

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.pace(event_loop);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        let Some(running) = self.running.as_mut() else { return };
        // What the event asks for: a frame at a time, or one at once.
        let (repaint_at, at_once) = match event {
            // Every viewport is drawn inside the one window, so any request is the window's.
            UserEvent::RequestRepaint { when, cumulative_pass_nr, .. } => {
                // A request from before the last frame was answered by that frame.
                let current = running.ctx.cumulative_pass_nr_for(ViewportId::ROOT);
                ((current == cumulative_pass_nr || current == cumulative_pass_nr.saturating_add(1)).then_some(when), false)
            }
            UserEvent::AccessKitActionRequest(event) => match event.window_event {
                accesskit_winit::WindowEvent::InitialTreeRequested => {
                    // The screen reader shows a placeholder until the first tree arrives.
                    running.ctx.enable_accesskit();
                    (None, true)
                }
                accesskit_winit::WindowEvent::ActionRequested(request) => {
                    running.state.on_accesskit_action_request(request);
                    (Some(Instant::now()), false)
                }
                accesskit_winit::WindowEvent::AccessibilityDeactivated => {
                    running.ctx.disable_accesskit();
                    (None, false)
                }
            },
        };
        if let Some(when) = repaint_at {
            self.schedule(when);
        }
        if at_once {
            self.frame(event_loop, false);
        }
        self.pace(event_loop);
    }

    fn device_event(&mut self, _event_loop: &ActiveEventLoop, _device: DeviceId, event: DeviceEvent) {
        if let (DeviceEvent::MouseMotion { delta }, Some(running)) = (event, self.running.as_mut())
            && running.state.on_mouse_motion(delta)
        {
            self.schedule(Instant::now());
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, window: WindowId, event: WindowEvent) {
        let Some(running) = self.running.as_mut() else { return };
        if running.window.id() != window {
            return;
        }
        if matches!(event, WindowEvent::RedrawRequested) {
            self.redraw(event_loop);
            self.pace(event_loop);
            return;
        }
        // The window hears from the system again: a frame whose redraw was given up on is asked
        // for once more.
        if let Some(when) = self.owed.heard(Instant::now()) {
            self.schedule(when);
        }
        let Some(running) = self.running.as_mut() else { return };
        let reaction = running.on_window_event(&event);
        if std::mem::take(&mut running.uncovered) {
            self.uncovered(event_loop);
        }
        match reaction {
            Reaction::Close => self.shut_down(event_loop),
            // Windows wants the resized window drawn before the handler returns, or it shows the
            // old picture stretched; not while a failed paint waits for its retry.
            Reaction::RepaintNow if !waits_for_retry(self.retry_at, Instant::now()) => {
                self.frame(event_loop, false);
                self.pace(event_loop);
            }
            Reaction::RepaintNow | Reaction::Repaint => {
                self.schedule(Instant::now());
                self.pace(event_loop);
            }
            Reaction::Nothing => {}
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(running) = self.running.take() {
            running.save_and_exit();
        }
    }
}

/// What a window event asks of the loop.
enum Reaction {
    Nothing,
    Repaint,
    RepaintNow,
    Close,
}

/// What a pass did.
#[derive(Clone, Copy, Default)]
struct Pass {
    /// The window is to close.
    close: bool,
    /// Something was presented.
    presented: bool,
    /// The interface pass ran and its frame was painted or skipped as unchanged.
    drawn: bool,
}

/// Why the window couldn't be run.
enum Failed<'a> {
    /// Before the app was created: another renderer can start it with `app_creator`.
    BeforeApp { reason: String, app_creator: eframe::AppCreator<'a> },
    /// The app was created (or failed to be).
    AfterApp(String),
}

struct Running<'a> {
    ctx: egui::Context,
    window: Arc<Window>,
    /// The window's Win32 handle, if it could be found.
    hwnd: Option<winsafe::HWND>,
    state: egui_winit::State,
    painter: Painter,
    app: Box<dyn eframe::App + 'a>,
    /// The `Frame` the app's methods are handed; mPDF reads nothing from it.
    frame: eframe::Frame,
    store: Option<FileStore>,
    read_only_settings: bool,
    info: ViewportInfo,
    /// The window as egui last described it, to tell what a new description changes.
    builder: ViewportBuilder,
    actions: Vec<ActionRequested>,
    /// Texture changes of passes that weren't painted yet.
    textures: egui::TexturesDelta,
    /// Input and output of passes that only ran the app's logic, for the next full one.
    pending_input: egui::RawInput,
    pending_output: egui::FullOutput,
    beginning: Instant,
    last_save: Instant,
    /// The window settings it was restored with, for what is applied when it is first shown.
    restored: Option<WindowSettings>,
    /// The window's geometry while not maximized, as last saved.
    normal_geometry: Option<WindowGeometry>,
    /// What the painter drew, summed up in the diagnostics log; `None` while diagnostics are off.
    stats: Option<PaintStats>,
    /// Whether the session is shown remotely, read again after events that may change it.
    session: SessionWatch,
    /// Releases the framebuffer, swizzled rasters and render pools after the window stays
    /// minimized or occluded for `IDLE_RELEASE_AFTER`.
    idle_release: IdleReleaseWatch,
    /// The session turned remote or local since the loop last looked: the new value, for the
    /// frame pacing.
    session_changed: Option<bool>,
    /// The window was shown again since the loop last answered that.
    uncovered: bool,
    /// A frame was painted and the window shown.
    shown: bool,
    /// Closing was asked for and the app didn't cancel it.
    close: bool,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        // The window is going: texture changes no frame painted have nowhere to go. egui checks
        // that they aren't dropped by oversight, so they are let go of here by name.
        self.textures.clear();
        self.pending_output.textures_delta.clear();
    }
}

/// The size, in points, of the largest monitor: a window restored larger than that doesn't appear.
fn largest_monitor(zoom: f32, event_loop: &ActiveEventLoop) -> egui::Vec2 {
    let mut largest = egui::Vec2::ZERO;
    for monitor in event_loop.available_monitors() {
        let size = monitor.size().to_logical::<f32>(f64::from(zoom) * monitor.scale_factor());
        largest = largest.max(egui::vec2(size.width, size.height));
    }
    if largest == egui::Vec2::ZERO { egui::Vec2::splat(16000.0) } else { largest }
}

/// Creates the window, hidden, and tries the painter on it. Dropping what this returns closes the
/// window again.
fn open_window(ctx: &egui::Context, event_loop: &ActiveEventLoop, builder: &ViewportBuilder, fault: Fault) -> Result<(Arc<Window>, Painter), String> {
    let window = Arc::new(egui_winit::create_window(ctx, event_loop, builder).map_err(|e| format!("the window couldn't be created: {e}"))?);
    let mut painter = Painter::new(&window)?.with_fault(fault);
    painter.probe(&window)?;
    Ok((window, painter))
}

impl<'a> Running<'a> {
    fn start(setup: Setup<'a>, event_loop: &ActiveEventLoop, proxy: &EventLoopProxy<UserEvent>) -> Result<Self, Failed<'a>> {
        let Setup {
            viewport,
            settings_file,
            read_only_settings,
            window_pos_physical,
            clipboard_shortcuts,
            frame_interval: _,
            max_fps: _,
            app_creator,
            window_created,
            fault,
            remote,
        } = setup;
        let store = settings_file.map(|path| if read_only_settings { FileStore::open_read_only(path) } else { FileStore::open(path) });
        let stored = store.as_ref().map(|store| store as &dyn eframe::Storage);

        let ctx = egui::Context::default();
        // mPDF has one window; anything asking for another gets it inside this one.
        ctx.set_embed_viewports(true);
        // As eframe: a pass may ask to be run again (`Context::request_discard`).
        ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::MIN.saturating_add(1));
        if let Some(memory) = stored.and_then(|s| eframe::get_value::<egui::Memory>(s, MEMORY_KEY)) {
            ctx.memory_mut(|m| *m = memory);
        }

        let zoom = ctx.zoom_factor();
        let explicit_pos = viewport.position;
        let mut restored: Option<WindowSettings> = if explicit_pos.is_some() { None } else { stored.and_then(|s| eframe::get_value(s, WINDOW_KEY)) };
        let largest = largest_monitor(zoom, event_loop);
        let mut builder = viewport;
        let mut explicit_phys_pos: Option<(i32, i32)> = None;
        let mut explicit_monitors = Vec::new();
        if let Some(settings) = &mut restored {
            settings.clamp_size_to_sane_values(largest);
            settings.clamp_position_to_monitors(zoom, event_loop);
            builder = settings.initialize_viewport_builder(zoom, builder);
        } else {
            if let Some(size) = builder.inner_size {
                builder = builder.with_inner_size(size.min(largest));
            }
            if let Some(pos) = explicit_pos {
                explicit_monitors = event_loop
                    .available_monitors()
                    .map(|m| {
                        let origin = m.position();
                        let size = m.size();
                        crate::startup::MonitorInfo {
                            origin_px: (origin.x, origin.y),
                            size_px: (size.width, size.height),
                            scale: f64::from(zoom) * m.scale_factor(),
                        }
                    })
                    .collect();
                let (logical, phys) = crate::startup::place_on_monitors(pos, (0, 0), &explicit_monitors);
                builder = builder.with_position(logical);
                explicit_phys_pos = phys;
            }
        }
        // Hidden until the first frame is painted, so the window never shows up blank, and so a
        // painter that can't start closes it unseen.
        let builder = builder.with_visible(false);
        let (window, painter) = match open_window(&ctx, event_loop, &builder, fault) {
            Ok(opened) => opened,
            Err(reason) => return Err(Failed::BeforeApp { reason, app_creator }),
        };
        if let Some(pos) = explicit_pos.filter(|_| restored.is_none()) {
            let clamped = if window_pos_physical {
                let outer = window.outer_size();
                let inner = window.inner_size();
                let (resized, fitted_outer) =
                    crate::startup::fit_window_to_monitor(pos, (outer.width, outer.height), (inner.width, inner.height), &explicit_monitors);
                if let Some((w, h)) = resized {
                    let _ = window.request_inner_size(winit::dpi::PhysicalSize::new(w, h));
                }
                crate::startup::place_on_monitors(pos, fitted_outer, &explicit_monitors).1
            } else {
                explicit_phys_pos
            };
            if let Some((px, py)) = clamped.or(explicit_phys_pos) {
                // Apply exact physical coordinates while the window is still hidden so mixed-DPI
                // monitors land cleanly where requested.
                window.set_outer_position(winit::dpi::PhysicalPosition::new(px, py));
            }
        } else if let Some(settings) = &restored {
            settings.initialize_window(&window);
        }

        let mut info = ViewportInfo::default();
        egui_winit::update_viewport_info(&mut info, &ctx, &window, true);
        // The app is told the scale while it is created, before any pass.
        let pixels_per_point = egui_winit::pixels_per_point(&ctx, &window);
        ctx.input_mut(|i| {
            i.raw.viewports.insert(ViewportId::ROOT, info.clone());
            i.pixels_per_point = pixels_per_point;
        });

        // `Context::request_repaint` may come from any thread; the proxy wakes the loop.
        let waker = Mutex::new(proxy.clone());
        ctx.set_request_repaint_callback(move |request| {
            // A delay too long to add is a frame never due.
            let Some(when) = Instant::now().checked_add(request.delay) else { return };
            if let Ok(waker) = waker.lock() {
                // An error means the loop is gone, and so is the window.
                let _ = waker.send_event(UserEvent::RequestRepaint {
                    viewport_id: request.viewport_id,
                    when,
                    cumulative_pass_nr: request.current_cumulative_pass_nr,
                });
            }
        });

        let mut state = egui_winit::State::new(
            ctx.clone(),
            ViewportId::ROOT,
            event_loop,
            Some(window.scale_factor() as f32),
            event_loop.system_theme(),
            Some(MAX_TEXTURE_SIDE),
        );
        state.set_clipboard_shortcuts(clipboard_shortcuts);
        state.init_accesskit(event_loop, &window, proxy.clone());

        window_created(&window);
        let app = {
            // eframe makes this context only inside its own integrations. The constructor it
            // keeps for tests gives one with no GPU state, which is the truth here; the settings
            // are added to it.
            let mut creation = eframe::CreationContext::_new_kittest(ctx.clone());
            creation.storage = stored;
            app_creator(&creation).map_err(|e| Failed::AfterApp(format!("the app couldn't be created: {e}")))?
        };

        let normal_geometry = restored
            .map(|settings| settings.normal_geometry())
            .or_else(|| (!window.is_maximized() && window.fullscreen().is_none()).then(|| WindowGeometry::from_window(zoom, &window)));
        let now = Instant::now();
        let hwnd = own_handle(&window);
        if hwnd.is_none() {
            log::debug!("the window's handle wasn't found: parts Windows asks to redraw wait for the next change");
        }
        let stats = log::log_enabled!(target: perf::TARGET, log::Level::Debug).then(PaintStats::default);
        Ok(Self {
            ctx,
            hwnd,
            window,
            state,
            painter,
            app,
            frame: eframe::Frame::_new_kittest(),
            store,
            read_only_settings,
            info,
            builder,
            actions: Vec::new(),
            textures: egui::TexturesDelta::default(),
            pending_input: egui::RawInput::default(),
            pending_output: egui::FullOutput::default(),
            beginning: now,
            last_save: now,
            restored,
            normal_geometry,
            stats,
            session: SessionWatch::new(Some(remote)),
            idle_release: IdleReleaseWatch::default(),
            session_changed: None,
            uncovered: false,
            shown: false,
            close: false,
        })
    }

    /// Whether the shown window is currently minimized or hidden (size 0), and no screenshot/paint
    /// is pending on it. Reads live window state rather than cached `ViewportInfo::minimized` so a
    /// restore right at the idle deadline is noticed immediately. Note: winit on Windows does not
    /// currently emit `WindowEvent::Occluded`, so minimize drives idle release on Windows.
    fn window_hidden(&self) -> bool {
        if !self.shown || self.actions.iter().any(ActionRequested::wants_paint) {
            return false;
        }
        let size = self.window.inner_size();
        hidden(&self.window) || self.info.occluded == Some(true) || size.width == 0 || size.height == 0
    }

    /// Apply any pending egui texture changes (in particular texture frees from suspended views)
    /// into `Composer` so swizzled copies drop immediately while the window stays hidden.
    fn flush_hidden_textures(&mut self) {
        let delta = self.ctx.tex_manager().write().take_delta();
        self.textures.append(delta);
        if self.textures.is_empty() {
            return;
        }
        let (painter, textures) = (&mut self.painter, &mut self.textures);
        if let Err(e) = guarded(|| painter.skip(textures)) {
            self.painter.invalidate();
            log::warn!("idle texture cleanup failed: {e}");
        }
    }

    /// The window's pixels, from its top left corner; empty while it has none (minimized).
    fn pixels(&self) -> PixelRect {
        let size = self.window.inner_size();
        let side = |v: u32| i32::try_from(v).unwrap_or(i32::MAX);
        PixelRect::new(0, 0, side(size.width), side(size.height))
    }

    /// The part of the window Windows wants drawn again; `None` when it wants nothing or can't
    /// say.
    fn update_area(&self) -> Option<PixelRect> {
        self.hwnd.as_ref().and_then(|hwnd| hwnd.GetUpdateRect(false)).map(update_area)
    }

    /// Copies `area` again from the kept pixels. Returns `Ok(true)` when pixels reached the
    /// window (`softbuffer`'s Win32 backend validates each copied rectangle itself). A panic in
    /// the painter is an error here.
    fn present_kept(&mut self, area: PixelRect) -> Result<bool, String> {
        let painter = &mut self.painter;
        guarded(|| painter.present_kept(area)).and_then(|copied| copied)
    }

    /// Adds `area` to what the next frame presents. A panic in the painter is an error here.
    fn expose(&mut self, area: PixelRect) -> Result<(), String> {
        let painter = &mut self.painter;
        guarded(|| painter.expose(area))
    }

    /// An event that may mean the session changed: it is read now and once more a moment later,
    /// as Windows may report the change after the window's last event about it.
    fn session_event(&mut self) {
        self.session.trigger(Instant::now());
        self.read_session();
    }

    /// Reads the session. A change is logged once and handed to the loop, whose frame pacing
    /// follows it; the picture is not invalidated: the kept pixels still hold.
    fn read_session(&mut self) {
        let remote = Some(remote_session());
        if let Some(line) = self.session.read(remote) {
            log::info!("{line}");
            self.session_changed = remote;
        }
    }

    fn on_window_event(&mut self, event: &WindowEvent) -> Reaction {
        let mut now = false;
        match event {
            WindowEvent::Resized(_) => {
                self.session_event();
                // The size in the event can be stale; the painter reads the window's own, and
                // draws whole when it differs from the last frame's. A minimized window reports no
                // size and is not drawn; restored at its old size, its kept pixels still hold so
                // it does not need an immediate synchronous repaint before the uncover/redraw.
                let size = self.window.inner_size();
                now = resize_repaints_now(size.width, size.height, self.painter.needs_whole(&self.window));
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                self.session_event();
                self.painter.invalidate();
            }
            WindowEvent::Occluded(occluded) => {
                self.info.occluded = Some(*occluded);
                // Shown again (restored, or the session reconnected): the kept picture is copied
                // to the whole window at once, so nothing is black or stale, and a frame follows
                // that draws only what changed meanwhile. Usually Windows' update area says the
                // same; while winit is busy it hands the paint on without one, and this is what
                // still gets the window shown.
                if !*occluded {
                    self.session_event();
                    self.uncovered = true;
                    self.ctx.request_repaint_of(ViewportId::ROOT);
                }
            }
            // The window got the keyboard back. Windows isn't known to send this on a move between
            // sessions; it is one more chance to notice a change the events above missed, and is
            // deliberate: a few system calls and one wake-up 1.5 s later per focus, never polling.
            WindowEvent::Focused(true) => self.session_event(),
            WindowEvent::CloseRequested => {
                if self.close {
                    return Reaction::Close;
                }
                // The app hears of it in the next pass and may cancel (unsaved changes).
                self.info.events.push(ViewportEvent::Close);
                self.ctx.request_repaint_of(ViewportId::ROOT);
            }
            // Input the user waits to see answered: the time to the present that shows it.
            WindowEvent::MouseWheel { .. } | WindowEvent::KeyboardInput { .. } | WindowEvent::MouseInput { .. } => {
                if let Some(stats) = &mut self.stats {
                    stats.input(Instant::now());
                }
            }
            _ => {}
        }
        let response = self.state.on_window_event(&self.window, event);
        self.idle_release.update(self.window_hidden(), Instant::now());
        if self.close {
            Reaction::Close
        } else if response.repaint {
            if now { Reaction::RepaintNow } else { Reaction::Repaint }
        } else {
            Reaction::Nothing
        }
    }

    /// The input for a pass: what egui-winit collected, after what earlier logic-only passes
    /// couldn't hand to egui ([`pass_input`]).
    fn take_input(&mut self) -> egui::RawInput {
        let mut fresh = self.state.take_egui_input(&self.window);
        fresh.viewports = std::iter::once((ViewportId::ROOT, self.info.clone())).collect();
        fresh.time = Some(self.beginning.elapsed().as_secs_f64());
        // The app's diagnostics and input hook, as on eframe's path, on the new input alone: the
        // kept input went through the hook in the pass that kept it. Frame pacing itself is owned
        // by this loop so `raw_input_hook` never sleeps on the UI thread.
        let (app, ctx) = (&mut self.app, &self.ctx);
        pass_input(std::mem::take(&mut self.pending_input), fresh, |input| app.raw_input_hook(ctx, input))
    }

    /// Runs one pass and paints it. `logic_only` runs the app's logic without its interface.
    /// An error when it couldn't be painted.
    fn frame(&mut self, event_loop: &ActiveEventLoop, logic_only: bool) -> Result<Pass, String> {
        egui_winit::update_viewport_info(&mut self.info, &self.ctx, &self.window, false);
        // A hidden window is not painted, unless someone wants its pixels (a screenshot).
        let visible = self.info.visible().unwrap_or(true) || self.actions.iter().any(ActionRequested::wants_paint);
        let input = self.take_input();
        let close_requested = input.viewport().close_requested();
        if logic_only || !visible {
            // No egui pass: the interface's state is left as it is for when it shows again.
            let (app, frame) = (&mut self.app, &mut self.frame);
            let output = self.ctx.run_logic(&input, |ctx| app.logic(ctx, frame));
            self.pending_input = input;
            let mut commands = output.viewport_commands;
            let commands = commands.remove(&ViewportId::ROOT).unwrap_or_default();
            self.note_close(close_requested, &commands);
            self.info.events.clear();
            self.state.handle_platform_output_with_event_loop(&self.window, event_loop, output.platform_output);
            self.run_commands(commands);
            if !visible {
                self.flush_hidden_textures();
            }
            self.rest_if_hidden();
            return Ok(Pass { close: self.close, presented: false, drawn: false });
        }

        let (app, frame) = (&mut self.app, &mut self.frame);
        let output = self.ctx.run_ui(input, |ui| {
            app.logic(ui.ctx(), frame);
            app.ui(ui, frame);
        });
        self.pending_output.append(output);
        let egui::FullOutput { platform_output, textures_delta, shapes, pixels_per_point, mut viewport_output } =
            std::mem::take(&mut self.pending_output);
        self.textures.append(textures_delta);
        let (described, mut commands) = match viewport_output.remove(&ViewportId::ROOT) {
            Some(output) => (Some(output.builder), output.commands),
            None => (None, Vec::new()),
        };
        self.note_close(close_requested, &commands);
        self.info.events.clear();

        // IME permission first, as eframe: turning it off must come before this pass's text
        // around the caret is published.
        let (ime, rest): (Vec<_>, Vec<_>) = commands.drain(..).partition(|command| matches!(command, ViewportCommand::IMEAllowed(_)));
        self.run_commands(ime);
        self.state.handle_platform_output_with_event_loop(&self.window, event_loop, platform_output);

        let painted = self.paint(shapes, pixels_per_point);

        // What egui now says the window is (its title, mostly), then what the app asked of it.
        let mut commands = described.map_or_else(Vec::new, |described| self.builder.patch(described).0);
        commands.extend(rest);
        self.run_commands(commands);

        if self.last_save.elapsed() > self.app.auto_save_interval() {
            self.save();
        }
        self.rest_if_hidden();
        if let (Err(e), true) = (&painted, self.close) {
            log::info!("the window closes; its last frame was not presented: {e}");
        }
        drawn_frame(painted, self.close).map(|presented| Pass { close: self.close, presented, drawn: true })
    }

    /// Closing was asked for in this pass: it goes ahead unless the app cancelled it.
    fn note_close(&mut self, requested: bool, commands: &[ViewportCommand]) {
        if requested && !commands.contains(&ViewportCommand::CancelClose) {
            self.close = true;
        }
    }

    fn run_commands(&mut self, commands: Vec<ViewportCommand>) {
        if !commands.is_empty() {
            egui_winit::process_viewport_commands(&self.ctx, &mut self.info, commands, &self.window, &mut self.state, &mut self.actions);
        }
    }

    /// Paints the pass's shapes, unless they look like the last frame's and nothing else asks
    /// for pixels. `Ok(true)` when something was presented.
    fn paint(&mut self, mut shapes: Vec<egui::epaint::ClippedShape>, pixels_per_point: f32) -> Result<bool, String> {
        let started = Instant::now();
        // Where the pages scrolled this pass, taken every pass so none is left for a later one.
        let size = self.window.inner_size();
        let window = (usize::try_from(size.width).unwrap_or(0), usize::try_from(size.height).unwrap_or(0));
        let scroll = scroll_shift::take(&self.ctx).and_then(|shift| ScrollRegion::from_published(shift, pixels_per_point, window));
        let floating: Vec<PixelRect> =
            scroll_shift::take_floating(&self.ctx).into_iter().map(|rect| PixelRect::from_points(rect, pixels_per_point)).collect();
        // What Windows wants redrawn (uncovered, restored): presenting this frame covers it, and
        // `softbuffer`'s Win32 backend validates each copied rectangle after `BitBlt`.
        if let Some(rect) = self.update_area() {
            self.expose(rect)?;
        }
        let mut screenshots = Vec::new();
        self.actions.retain(|action| match action {
            ActionRequested::Screenshot(callback) => {
                screenshots.push(callback.clone());
                false
            }
            _ => true,
        });
        let tessellation = self.ctx.tessellation_options(|options| *options);
        let feathering = if tessellation.feathering { tessellation.feathering_size_in_pixels } else { 0.0 };
        let (painter, textures) = (&mut self.painter, &self.textures);
        let unchanged = match guarded(|| painter.unchanged(&mut shapes, pixels_per_point, textures, feathering)) {
            Ok(unchanged) => unchanged,
            Err(e) => {
                self.painter.invalidate();
                self.actions.extend(screenshots.into_iter().map(ActionRequested::Screenshot));
                return Err(e);
            }
        };
        let painting = needs_paint(unchanged, self.painter.has_exposed(), !screenshots.is_empty(), self.painter.needs_whole(&self.window));
        let (painted, presented_at) = if painting {
            let primitives = self.ctx.tessellate(shapes, pixels_per_point);
            let [r, g, b, _] = self.app.clear_color(&self.ctx.global_style().visuals);
            let channel = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            let clear = egui::Color32::from_rgb(channel(r), channel(g), channel(b));
            let input = FrameInput { primitives: &primitives, scale: pixels_per_point, clear, scroll, floating: &floating };
            let (window, painter, textures) = (&self.window, &mut self.painter, &mut self.textures);
            let screenshot = !screenshots.is_empty();
            // A panic in the painter is not the app's: it is caught here and recovered from like
            // a present that failed, so the window and the documents stay.
            let result = guarded(|| painter.paint(window, &input, textures, screenshot)).and_then(|painted| painted);
            match result {
                Ok((painted, image)) => {
                    let presented_at = painted.reached_window().then(Instant::now);
                    log::trace!("painted {} pixels of {} meshes in {:?}", painted.pixels, primitives.len(), started.elapsed());
                    if let Some(image) = image.map(Arc::new) {
                        for callback in screenshots.drain(..) {
                            callback.complete(Arc::clone(&image));
                        }
                    }
                    (painted, presented_at)
                }
                Err(e) => {
                    // The painter counted this frame as on screen before presenting it: the next
                    // frame paints and presents the whole window, whatever changed.
                    self.painter.invalidate();
                    self.actions.extend(screenshots.into_iter().map(ActionRequested::Screenshot));
                    return Err(e);
                }
            }
        } else {
            let (painter, textures) = (&mut self.painter, &mut self.textures);
            if let Err(e) = guarded(|| painter.skip(textures)) {
                self.painter.invalidate();
                return Err(e);
            }
            (Painted::default(), None)
        };
        for action in self.actions.drain(..) {
            match action {
                // Screenshots were taken above, and painting is all `PaintWhileHidden` asks for.
                ActionRequested::Screenshot(_) | ActionRequested::PaintWhileHidden => {}
                ActionRequested::Cut => self.state.request_cut(&self.window),
                ActionRequested::Copy => self.state.request_copy(&self.window),
                ActionRequested::Paste => self.state.request_paste(&self.window),
            }
        }
        // A minimized window has no pixels to take: the screenshots wait for the next frame that
        // has them (restoring the window asks for one), as their callbacks are not sent again.
        self.actions.extend(screenshots.into_iter().map(ActionRequested::Screenshot));
        if !std::mem::replace(&mut self.shown, true) {
            if let Some(settings) = &self.restored {
                settings.before_first_show(&self.window);
            }
            self.window.set_visible(true);
            if let Some(settings) = &self.restored {
                settings.after_first_show(&self.window);
            }
            if let Some(stats) = &mut self.stats {
                stats.start(started);
            }
        }
        if let Some(stats) = &mut self.stats {
            stats.add(&painted, started, started.elapsed(), !painting, presented_at);
            if let Some(line) = stats.summary(Instant::now()) {
                log::debug!(target: perf::TARGET, "{line}");
            }
        }
        Ok(presented_at.is_some())
    }

    /// A minimized or hidden window that keeps asking for frames would use a whole processor.
    fn rest_if_hidden(&self) {
        if hidden(&self.window) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn save(&mut self) {
        self.last_save = Instant::now();
        if self.read_only_settings {
            // If this secondary window promoted itself to settings owner after the primary closed,
            // `app.save` persists through `app.settings_writer`; otherwise it is a no-op.
            if let Some(store) = self.store.as_mut() {
                self.app.save(store);
            }
            return;
        }
        let Some(store) = self.store.as_mut() else { return };
        // A window never shown is at the size it was created with: the saved one stays.
        if saves_geometry(self.shown) {
            let settings = WindowSettings::from_window(self.ctx.zoom_factor(), &self.window, self.normal_geometry);
            self.normal_geometry = Some(settings.normal_geometry());
            eframe::set_value(store, WINDOW_KEY, &settings);
        }
        if self.app.persist_egui_memory() {
            self.ctx.memory(|memory| eframe::set_value(store, MEMORY_KEY, memory));
        }
        self.app.save(store);
        eframe::Storage::flush(store);
    }

    fn save_and_exit(mut self) {
        self.ctx.on_exit();
        self.save();
        self.app.on_exit(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_update_area_windows_reports_is_the_same_pixels() {
        let rect = winsafe::RECT { left: 5, top: 7, right: 640, bottom: 480 };
        assert_eq!(update_area(rect), PixelRect::new(5, 7, 640, 480));
    }

    #[test]
    fn a_caught_panic_names_its_message() {
        let caught = catch_unwind(|| std::panic::panic_any("painter lost")).err();
        assert_eq!(caught.as_deref().map(panic_text), Some("painter lost"));
        let caught = catch_unwind(|| std::panic::panic_any(String::from("formatted"))).err();
        assert_eq!(caught.as_deref().map(panic_text), Some("formatted"));
        let caught = catch_unwind(|| std::panic::panic_any(7_u8)).err();
        assert_eq!(caught.as_deref().map(panic_text), Some("no message"));
    }
}
