//! What the CPU painter's runner does about Windows' paint requests, a frame that couldn't be
//! presented, and saving the window, decided apart from the window so the tests run anywhere.

use std::time::{Duration, Instant};

use super::pacing::{MISSED_REDRAW, frame_interval};
use super::raster::PixelRect;

/// The first wait before a failed paint is tried again; each further failure doubles it.
const FIRST_RETRY: Duration = Duration::from_millis(50);

/// The longest wait between two tries: a presenter that keeps failing is tried once a second.
const LAST_RETRY: Duration = Duration::from_secs(1);

/// How long the app gets to answer a restart request (keep its unsaved work and let its recovery
/// folder go). Unanswered by then, the request is taken back and the window stays, as after a
/// refusal: without the answer nothing says the latest changes were kept.
pub(crate) const RESTART_WAIT: Duration = Duration::from_secs(2);

/// The pause between two of the app's logic passes while it is waited for.
pub(crate) const RESTART_POLL: Duration = Duration::from_millis(10);

/// How a paint request is answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PaintAnswer {
    /// A frame: the app's interface pass, then drawn and presented.
    Frame,
    /// This part of the window copied again from the pixels presented last, without a pass.
    Kept(PixelRect),
    /// Nothing to show: the window has no pixels.
    Nothing,
}

/// Whether a `Resized` event needs an immediate synchronous frame before the handler returns:
/// only when the window has pixels and the kept picture no longer matches it (`needs_whole`).
/// Restoring a minimized window at its previous size keeps its pixels valid, so the uncover or
/// redraw path can present them once without a synchronous full repaint beforehand.
pub(crate) fn resize_repaints_now(width: u32, height: u32, needs_whole: bool) -> bool {
    width > 0 && height > 0 && needs_whole
}

/// How a `RedrawRequested` is answered. `requested_by_us` when the runner asked for it to show a
/// frame; `needs_whole` when the next frame must be drawn whole (the kept pixels are not the
/// window's picture); `update` is the part of `window` Windows wants drawn again, `None` when it
/// isn't known (winit handed the paint on later, or Windows reports no area). Windows' own requests
/// (uncovered, restored, reconnected) are answered from the kept pixels: nothing in the window
/// changed, so the interface is not run again. An unknown area is the whole window, since winit
/// counts the whole window as drawn once the request was handled.
pub(crate) fn answer_paint(requested_by_us: bool, needs_whole: bool, update: Option<PixelRect>, window: PixelRect) -> PaintAnswer {
    if requested_by_us || needs_whole {
        return PaintAnswer::Frame;
    }
    let area = update.unwrap_or(window).intersect(window);
    if area.is_empty() { PaintAnswer::Nothing } else { PaintAnswer::Kept(area) }
}

/// How many times in a row a redraw that never arrives is asked for again before the loop stops
/// asking until the window hears from the system again: two seconds' worth. A window Windows has
/// stopped drawing (a disconnected session) gets no redraw however often it asks, and asking
/// would only run the app's logic four times a second for nothing.
pub(crate) const MAX_ASKS_AGAIN: u32 = 8;

/// A frame the loop asked Windows for (`request_redraw`), which arrives as a `RedrawRequested`.
#[derive(Debug, Default)]
pub(crate) struct OwedFrame {
    /// Until when the loop waits for it before running the app's logic without it.
    deadline: Option<Instant>,
    /// A frame is due: egui asked for one and no interface pass has run since.
    due: bool,
    /// Times the redraw was asked for again ([`Self::ask_again_at`]) since a redraw arrived, a
    /// frame was drawn or the window had an event.
    asked_again: u32,
}

impl OwedFrame {
    /// A frame was asked for at `now`.
    pub(crate) fn ask(&mut self, now: Instant) {
        // A deadline too far to add is waited for without one, as a frame never due.
        self.deadline = now.checked_add(MISSED_REDRAW);
        self.due = true;
    }

    /// When the loop stops waiting for the redraw; `None` when none is awaited.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Whether the wait ran out at `now`. The loop then runs the app's logic and may ask again;
    /// the frame stays due, so a redraw that arrives late still draws it.
    pub(crate) fn expired(&mut self, now: Instant) -> bool {
        if self.deadline.is_some_and(|deadline| deadline <= now) {
            self.deadline = None;
            true
        } else {
            false
        }
    }

    /// After a wait that ran out ([`Self::expired`]) and the logic pass run in its place: when
    /// to ask for the redraw again, `now`, while the frame is still due. The request was taken
    /// from the schedule when it was made, so without this a redraw the system never delivers
    /// would leave the frame owed and never asked for again.
    /// After [`MAX_ASKS_AGAIN`] such asks in a row it stops, until [`Self::heard`].
    pub(crate) fn ask_again_at(&mut self, now: Instant) -> Option<Instant> {
        if !self.due || self.deadline.is_some() || self.asked_again >= MAX_ASKS_AGAIN {
            return None;
        }
        self.asked_again = self.asked_again.saturating_add(1);
        Some(now)
    }

    /// The window had an event from the system at `now` (it may be drawn again): asking again
    /// starts afresh, and a frame still due whose asking had stopped is asked for at `now`.
    pub(crate) fn heard(&mut self, now: Instant) -> Option<Instant> {
        let stopped = self.asked_again >= MAX_ASKS_AGAIN;
        self.asked_again = 0;
        (stopped && self.due && self.deadline.is_none()).then_some(now)
    }

    /// A `RedrawRequested` arrived: whether it is to draw a frame the loop wanted.
    pub(crate) fn arrived(&mut self) -> bool {
        self.deadline = None;
        self.asked_again = 0;
        core::mem::replace(&mut self.due, false)
    }

    /// An interface pass ran: no frame is due any more.
    pub(crate) fn drawn(&mut self) {
        self.due = false;
        self.asked_again = 0;
    }
}

/// How long after the `failures`-th paint that failed in a row it is tried again: 50 ms, doubling,
/// at most a second, so a presenter that keeps failing never keeps the loop busy.
pub(crate) fn retry_after(failures: u32) -> Duration {
    // 50 ms doubled five times is past the last wait already; capping the doublings keeps the
    // product far from overflowing.
    let doublings = failures.saturating_sub(1).min(5);
    FIRST_RETRY.saturating_mul(1 << doublings).min(LAST_RETRY)
}

/// The first wait after the app refused a restart before it is asked again; each further refusal
/// doubles it.
const FIRST_RESTART_RETRY: Duration = Duration::from_secs(2);

/// The longest wait between two restart requests the app keeps refusing.
const LAST_RESTART_RETRY: Duration = Duration::from_secs(60);

/// How long after the `refusals`-th refused restart in a row the app is asked again: 2 s,
/// doubling, at most a minute. Each request writes the unsaved documents' snapshots, so a broken
/// presenter with work the app can't keep doesn't make it write them over and over.
pub(crate) fn restart_retry_after(refusals: u32) -> Duration {
    // 2 s doubled five times is past the last wait already.
    let doublings = refusals.saturating_sub(1).min(5);
    FIRST_RESTART_RETRY.saturating_mul(1 << doublings).min(LAST_RESTART_RETRY)
}

/// Where waiting for the app's answer to a restart request stands after one of its passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RestartWait {
    /// The app kept its unsaved work and closed: start it again.
    Restart,
    /// The app refused, or didn't answer in time: it goes on running with its documents, and is
    /// asked again later.
    KeepRunning,
    /// The app closed without answering (the user quit): nothing to restart.
    Closed,
    /// No answer yet: run another pass.
    Wait,
}

/// Where the wait stands: `ready` or `refused` when the app answered so, `closed` when its window
/// closed, `timed_out` once [`RESTART_WAIT`] has passed. A restart needs the app's answer, which
/// says every unsaved change was kept; running out of time never restarts.
pub(crate) fn restart_wait(ready: bool, refused: bool, closed: bool, timed_out: bool) -> RestartWait {
    if ready {
        RestartWait::Restart
    } else if refused || (timed_out && !closed) {
        RestartWait::KeepRunning
    } else if closed {
        RestartWait::Closed
    } else {
        RestartWait::Wait
    }
}

/// What a drawn frame comes to: whether it was presented (`painted`, or why it wasn't), with
/// `close` when the app accepted closing the window in the same pass. A window that is closing
/// needs no picture: a failed paint then is not an error, so it doesn't start the recovery (a new
/// presenter, a restart on wgpu) in place of the close the user asked for.
pub(crate) fn drawn_frame(painted: Result<bool, String>, close: bool) -> Result<bool, String> {
    match painted {
        Err(_) if close => Ok(false),
        painted => painted,
    }
}

/// The input for a pass: `pending`, what earlier logic-only passes couldn't hand to egui, then
/// `fresh`, what arrived since. Only `fresh` goes through `hook` (the app's `raw_input_hook`):
/// `pending` went through it in the pass that kept it, and the hook changes events (it scales
/// Ctrl+wheel zooming), so running it twice would apply that twice.
pub(crate) fn pass_input(mut pending: egui::RawInput, mut fresh: egui::RawInput, hook: impl FnOnce(&mut egui::RawInput)) -> egui::RawInput {
    hook(&mut fresh);
    pending.append(fresh);
    pending
}

/// What a failed present leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Recovery {
    /// A new presenter on the same window; the next frame is drawn and presented whole.
    Recreate,
    /// The app is asked to get ready for a restart on the GPU path, keeping its unsaved work.
    Restart,
}

/// How long presents have to keep failing, with no present reaching the window in between, before
/// a restart is asked for. Windows refuses a copy for a moment as the session locks, disconnects or
/// shows its secure desktop (the UAC prompt, Ctrl+Alt+Del); a new presenter and the retries ride
/// that out, and only a presenter that stays broken is worth a new process.
pub(crate) const FAILING_FOR: Duration = Duration::from_secs(3);

/// The presents that failed since the last one that reached the window.
#[derive(Debug, Default)]
pub(crate) struct FailureRun {
    /// When the first of them failed.
    since: Option<Instant>,
    /// How many failed.
    count: u32,
}

impl FailureRun {
    /// A present failed at `now`: what it leads to. The presenter is made anew while the failures
    /// are recent; once at least two have failed and the first was [`FAILING_FOR`] ago, a restart
    /// is asked for.
    pub(crate) fn failed(&mut self, now: Instant) -> Recovery {
        let since = *self.since.get_or_insert(now);
        self.count = self.count.saturating_add(1);
        // A start too far back to measure from is no reason to restart.
        if self.count >= 2 && now.checked_duration_since(since).is_some_and(|failing| failing >= FAILING_FOR) {
            Recovery::Restart
        } else {
            Recovery::Recreate
        }
    }

    /// A present reached the window: the failures before it are forgotten.
    pub(crate) fn presented(&mut self) {
        *self = Self::default();
    }

    /// How many presents failed since the last one that reached the window.
    pub(crate) fn count(&self) -> u32 {
        self.count
    }
}

/// A present's outcome once the copies it queued were carried out (`flush`, GDI's `GdiFlush`).
/// GDI may batch a copy and report success before running it; the flush runs it, so the next frame
/// doesn't write the pixels it still reads, and says whether it failed. The flush runs whether or
/// not the present succeeded; the present's own error is reported first.
pub(crate) fn flushed(presented: Result<(), String>, flush: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    let flushed = flush();
    presented.and(flushed)
}

/// Whether the window's size and place are saved: only once it was shown. A window that never
/// was is still at the size it was created with, which says nothing about where the user wants it.
pub(crate) fn saves_geometry(shown: bool) -> bool {
    shown
}

/// Whether paints wait for the retry of a failed one, due at `retry_at`: until then, Windows' own
/// requests only add their area to what the retry presents, so they never run failing frames one
/// after another.
pub(crate) fn waits_for_retry(retry_at: Option<Instant>, now: Instant) -> bool {
    retry_at.is_some_and(|at| at > now)
}

/// The log line when the session turned remote or local since it was last read; `None` when it
/// didn't change, or isn't known.
pub(crate) fn session_change(was_remote: Option<bool>, remote: Option<bool>) -> Option<&'static str> {
    match (was_remote?, remote?) {
        (false, true) => Some("session became remote"),
        (true, false) => Some("session became local"),
        _ => None,
    }
}

/// How long after an event that may mean a session change the session is read once more. Windows
/// can report a move to another session (to the console, back to Remote Desktop) after the
/// window's last event about it: a move to the console resized the window 0.19 s before the
/// session counted as the console's.
pub(crate) const SESSION_RECHECK: Duration = Duration::from_millis(1500);

/// Whether the session is shown remotely, read again after the events that may mean it changed.
#[derive(Debug)]
pub(crate) struct SessionWatch {
    /// The value last read.
    remote: Option<bool>,
    /// When to read it once more after the last such event.
    recheck_at: Option<Instant>,
}

impl SessionWatch {
    /// Watches a session read as `remote` at start.
    pub(crate) fn new(remote: Option<bool>) -> Self {
        Self { remote, recheck_at: None }
    }

    /// An event that may mean the session changed came at `now`: besides reading it now, read it
    /// once more [`SESSION_RECHECK`] later. A later event moves that read later still.
    pub(crate) fn trigger(&mut self, now: Instant) {
        // A delay too long to add is a read never due.
        self.recheck_at = now.checked_add(SESSION_RECHECK);
    }

    /// When the loop has to wake for the next read; `None` while none is pending.
    pub(crate) fn recheck_at(&self) -> Option<Instant> {
        self.recheck_at
    }

    /// Whether the pending read is due at `now`; it is then taken.
    pub(crate) fn due(&mut self, now: Instant) -> bool {
        if self.recheck_at.is_some_and(|at| at <= now) {
            self.recheck_at = None;
            true
        } else {
            false
        }
    }

    /// The session was read as `remote`: the log line if that changed it, which is then the
    /// value compared with.
    pub(crate) fn read(&mut self, remote: Option<bool>) -> Option<&'static str> {
        let line = session_change(self.remote, remote);
        if remote.is_some() {
            self.remote = remote;
        }
        line
    }

    /// The value last read.
    #[cfg(test)]
    pub(crate) fn remote(&self) -> Option<bool> {
        self.remote
    }
}

/// How long a window must stay minimized (or hidden) before its framebuffer, page rasters and
/// render worker pools are released. Set to 5 minutes so brief minimizations and Alt-Tab switches
/// on RDS stay instant without re-rendering large scans, while long-idle windows still drop RAM.
pub(crate) const IDLE_RELEASE_AFTER: Duration = Duration::from_secs(300);

/// Tracks how long the window has been hidden (minimized or occluded) and when to release its
/// framebuffer, cached rasters and worker pools with a single one-shot wake-up (no polling).
#[derive(Debug, Default)]
pub(crate) struct IdleReleaseWatch {
    hidden_since: Option<Instant>,
    retry_at: Option<Instant>,
    released: bool,
}

impl IdleReleaseWatch {
    /// Update visibility at `now`. Leaving hidden clears every timer and marks the window active.
    pub(crate) fn update(&mut self, hidden: bool, now: Instant) {
        if hidden {
            self.hidden_since.get_or_insert(now);
        } else {
            self.hidden_since = None;
            self.retry_at = None;
            self.released = false;
        }
    }

    /// When the loop should wake to release idle resources, or `None` when visible or already done.
    pub(crate) fn wake_at(&self) -> Option<Instant> {
        if self.released {
            return None;
        }
        self.retry_at.or_else(|| self.hidden_since.map(|since| since + IDLE_RELEASE_AFTER))
    }

    /// Whether idle resource release is due at `now`.
    pub(crate) fn due(&self, now: Instant) -> bool {
        self.wake_at().is_some_and(|at| at <= now)
    }

    /// Record the outcome of a release attempt: `Some(delay)` schedules one retry (e.g. a render
    /// worker was mid-page), `None` marks the window fully released until it becomes visible again.
    pub(crate) fn note_release(&mut self, retry_after: Option<Duration>, now: Instant) {
        if let Some(delay) = retry_after {
            self.retry_at = Some(now + delay);
            self.released = false;
        } else {
            self.retry_at = None;
            self.released = true;
        }
    }
}

/// When the loop wakes next: the earlier of the frame or redraw it waits for (`frame`, from
/// [`super::pacing::wake_at`]) and the later read of the session (`recheck`). `None` when neither is
/// pending: the loop then waits for an event, so an idle window wakes nothing.
pub(crate) fn next_wake(frame: Option<Instant>, recheck: Option<Instant>) -> Option<Instant> {
    match (frame, recheck) {
        (Some(frame), Some(recheck)) => Some(frame.min(recheck)),
        (frame, recheck) => frame.or(recheck),
    }
}

/// The least time between frames: as it was (`current`) when an explicit `max_fps` override is
/// set or the session did not change (`changed` is `None`), and otherwise the interval for the
/// session as read.
pub(crate) fn paced_interval(current: Duration, changed: Option<bool>, max_fps: Option<u32>) -> Duration {
    if max_fps.is_some() {
        return current;
    }
    changed.map_or(current, |remote| frame_interval(remote, None))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn input_kept_from_a_logic_pass_goes_through_the_hook_once() {
        let wheel = |y: f32| egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: egui::vec2(0.0, y),
            modifiers: egui::Modifiers::COMMAND,
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
        };
        // A hook that doubles each wheel step, as a scroll speed setting would.
        let double = |raw: &mut egui::RawInput| {
            for event in &mut raw.events {
                if let egui::Event::MouseWheel { delta, .. } = event {
                    *delta *= 2.0;
                }
            }
        };
        // The first logic-only pass: its input went through the hook and is kept.
        let mut kept = egui::RawInput { events: vec![wheel(1.0)], ..Default::default() };
        double(&mut kept);
        let fresh = egui::RawInput { events: vec![wheel(1.0)], time: Some(2.0), ..Default::default() };
        let input = pass_input(kept, fresh, double);
        let steps: Vec<f32> =
            input.events.iter().filter_map(|e| if let egui::Event::MouseWheel { delta, .. } = e { Some(delta.y) } else { None }).collect();
        assert_eq!(steps, [2.0, 2.0], "each step doubled once, the kept one too");
        assert_eq!(input.time, Some(2.0), "the latest time");
    }

    #[test]
    fn a_failed_paint_never_stands_in_the_way_of_a_close() {
        assert_eq!(drawn_frame(Err("lost".into()), true), Ok(false), "the window closes, nothing to recover");
        assert_eq!(drawn_frame(Err("lost".into()), false), Err("lost".into()), "open, the recovery starts");
        assert_eq!(drawn_frame(Ok(true), true), Ok(true));
        assert_eq!(drawn_frame(Ok(false), false), Ok(false));
    }

    #[test]
    fn a_restart_needs_the_apps_answer() {
        assert_eq!(restart_wait(true, false, false, false), RestartWait::Restart);
        assert_eq!(restart_wait(true, false, true, true), RestartWait::Restart, "ready, then closed");
        assert_eq!(restart_wait(false, true, false, false), RestartWait::KeepRunning);
        assert_eq!(restart_wait(false, false, false, true), RestartWait::KeepRunning, "no answer in time keeps the window");
        assert_eq!(restart_wait(false, false, true, false), RestartWait::Closed);
        assert_eq!(restart_wait(false, false, true, true), RestartWait::Closed, "the user quit meanwhile");
        assert_eq!(restart_wait(false, false, false, false), RestartWait::Wait);
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_system_paint_is_answered_without_an_interface_pass() {
        let window = PixelRect::new(0, 0, 800, 600);
        let r = PixelRect::new(0, 0, 50, 40);
        assert_eq!(answer_paint(false, false, Some(r), window), PaintAnswer::Kept(r));
        assert_eq!(answer_paint(true, false, Some(r), window), PaintAnswer::Frame);
        assert_eq!(answer_paint(false, true, Some(r), window), PaintAnswer::Frame);
        // Winit counts the whole window as drawn after the request: an unknown area is all of it.
        assert_eq!(answer_paint(false, false, None, window), PaintAnswer::Kept(window));
    }

    #[test]
    fn only_a_real_resize_repaints_synchronously() {
        assert!(resize_repaints_now(1920, 1080, true), "new size needs an immediate frame");
        assert!(!resize_repaints_now(1920, 1080, false), "restore at the same size reuses kept pixels");
        assert!(!resize_repaints_now(0, 0, true), "minimized window has no pixels");
        assert!(!resize_repaints_now(1920, 0, true), "degenerate size has no pixels");
    }

    #[test]
    fn a_system_paint_presents_only_pixels_the_window_has() {
        let window = PixelRect::new(0, 0, 800, 600);
        assert_eq!(
            answer_paint(false, false, Some(PixelRect::new(700, 500, 900, 700)), window),
            PaintAnswer::Kept(PixelRect::new(700, 500, 800, 600))
        );
        assert_eq!(answer_paint(false, false, Some(PixelRect::new(10, 10, 10, 20)), window), PaintAnswer::Nothing, "an empty area");
        assert_eq!(answer_paint(false, false, None, PixelRect::default()), PaintAnswer::Nothing, "a minimized window has no pixels");
    }

    #[test]
    fn a_failed_paint_is_retried_sooner_then_later() {
        assert_eq!(retry_after(1), ms(50));
        assert_eq!(retry_after(2), ms(100));
        assert_eq!(retry_after(5), ms(800));
        assert_eq!(retry_after(6), ms(1000));
        assert_eq!(retry_after(30), ms(1000));
        assert_eq!(retry_after(u32::MAX), ms(1000));
        assert_eq!(retry_after(0), ms(50), "no failure counted yet is the first wait");
    }

    #[test]
    fn a_short_burst_of_failed_presents_never_restarts() {
        let t0 = Instant::now();
        let mut run = FailureRun::default();
        // Failures 50 ms, then 100 ms, 200 ms ... apart, as the retries come: all within 3 s.
        let mut at = t0;
        for n in 1..=6u32 {
            assert_eq!(run.failed(at), Recovery::Recreate, "failure {n} at {:?}", at - t0);
            at += retry_after(n);
        }
        assert_eq!(run.count(), 6);
        // The copy works again (the lock screen is gone): everything before is forgotten.
        run.presented();
        assert_eq!(run.count(), 0);
        let later = t0 + Duration::from_secs(10);
        assert_eq!(run.failed(later), Recovery::Recreate, "a new run starts with a new presenter");
        assert_eq!(run.failed(later + FAILING_FOR - ms(1)), Recovery::Recreate, "counted from the new run's first failure");
    }

    #[test]
    fn presents_failing_for_three_seconds_ask_for_a_restart() {
        let t0 = Instant::now();
        let mut run = FailureRun::default();
        assert_eq!(run.failed(t0), Recovery::Recreate);
        assert_eq!(run.failed(t0 + ms(2999)), Recovery::Recreate);
        assert_eq!(run.failed(t0 + FAILING_FOR), Recovery::Restart);
        assert_eq!(run.failed(t0 + FAILING_FOR + ms(1000)), Recovery::Restart, "still failing");
        // One failure alone never restarts, however late it comes.
        let mut single = FailureRun::default();
        assert_eq!(single.failed(t0 + Duration::from_secs(60)), Recovery::Recreate);
    }

    #[test]
    fn a_refused_restart_is_asked_for_again_later_and_later() {
        assert_eq!(restart_retry_after(1), Duration::from_secs(2));
        assert_eq!(restart_retry_after(2), Duration::from_secs(4));
        assert_eq!(restart_retry_after(3), Duration::from_secs(8));
        assert_eq!(restart_retry_after(5), Duration::from_secs(32));
        assert_eq!(restart_retry_after(6), Duration::from_secs(60));
        assert_eq!(restart_retry_after(u32::MAX), Duration::from_secs(60));
        assert_eq!(restart_retry_after(0), Duration::from_secs(2));
    }

    #[test]
    fn a_redraw_arriving_after_its_deadline_still_draws_the_frame() {
        let now = Instant::now();
        let mut owed = OwedFrame::default();
        assert!(!owed.arrived(), "a paint nobody asked for");
        owed.ask(now);
        assert_eq!(owed.deadline(), Some(now + MISSED_REDRAW));
        assert!(!owed.expired(now), "still waited for");
        assert!(owed.expired(now + MISSED_REDRAW));
        assert_eq!(owed.deadline(), None, "the loop may ask again");
        assert!(!owed.expired(now + MISSED_REDRAW), "expires once");
        assert!(owed.arrived(), "late, it still draws the frame egui wanted");
        assert!(!owed.arrived(), "once");
    }

    #[test]
    fn a_frame_drawn_another_way_is_no_longer_due() {
        let now = Instant::now();
        let mut owed = OwedFrame::default();
        owed.ask(now);
        assert!(owed.expired(now + MISSED_REDRAW));
        owed.drawn();
        assert!(!owed.arrived(), "a late redraw after the frame was drawn is Windows' own");
        owed.ask(now);
        assert!(owed.arrived(), "in time");
    }

    /// A redraw the system never delivers is asked for again, each time the wait runs out, until
    /// one arrives or the frame is drawn another way.
    #[test]
    fn a_redraw_that_never_arrives_is_asked_for_again() {
        let now = Instant::now();
        let mut owed = OwedFrame::default();
        assert_eq!(owed.ask_again_at(now), None, "nothing owed");
        owed.ask(now);
        assert_eq!(owed.ask_again_at(now), None, "still waited for");
        let later = now + MISSED_REDRAW;
        assert!(owed.expired(later));
        assert_eq!(owed.ask_again_at(later), Some(later), "the frame is still due");
        owed.ask(later);
        assert!(owed.expired(later + MISSED_REDRAW));
        owed.drawn();
        assert_eq!(owed.ask_again_at(later + MISSED_REDRAW), None, "drawn another way");
    }

    /// A redraw that never comes (a disconnected session) is asked for again only for a while;
    /// the next event from the system asks once more and starts the count afresh.
    #[test]
    fn asking_again_for_a_redraw_that_never_arrives_stops_until_the_window_hears_something() {
        let mut now = Instant::now();
        let mut owed = OwedFrame::default();
        owed.ask(now);
        let mut asks = 0;
        for _ in 0..100 {
            now += MISSED_REDRAW;
            assert!(owed.expired(now));
            match owed.ask_again_at(now) {
                Some(when) => {
                    asks += 1;
                    owed.ask(when);
                }
                None => break,
            }
        }
        assert_eq!(asks, MAX_ASKS_AGAIN, "asked again a bounded number of times");
        assert_eq!(owed.deadline(), None, "nothing awaited: the loop sleeps until an event");
        assert_eq!(owed.ask_again_at(now), None, "and stays stopped");
        // The session reconnects: the window hears from the system, and the frame is asked again.
        assert_eq!(owed.heard(now), Some(now));
        assert_eq!(owed.heard(now), None, "asked once for that event");
        owed.ask(now);
        assert!(owed.expired(now + MISSED_REDRAW));
        assert_eq!(owed.ask_again_at(now + MISSED_REDRAW), Some(now + MISSED_REDRAW), "the count starts afresh");
        // An event while asking goes on as usual asks nothing extra.
        let mut fresh = OwedFrame::default();
        fresh.ask(now);
        assert_eq!(fresh.heard(now), None, "still waited for");
    }

    #[test]
    fn a_present_counts_only_once_its_queued_copies_ran() {
        assert_eq!(flushed(Ok(()), || Ok(())), Ok(()));
        assert_eq!(flushed(Ok(()), || Err("batched copy failed".into())), Err("batched copy failed".into()), "a queued copy that failed");
        let mut ran = false;
        assert_eq!(
            flushed(Err("lost".into()), || {
                ran = true;
                Err("also".into())
            }),
            Err("lost".into()),
            "the present's own error first"
        );
        assert!(ran, "flushed after a failed present too, before the pixels are written again");
    }

    #[test]
    fn a_window_never_shown_keeps_the_saved_geometry() {
        assert!(!saves_geometry(false));
        assert!(saves_geometry(true));
    }

    #[test]
    fn paints_wait_for_a_pending_retry_and_not_after_it() {
        let now = Instant::now();
        assert!(waits_for_retry(Some(now + ms(50)), now));
        assert!(!waits_for_retry(Some(now), now), "due now");
        if let Some(before) = now.checked_sub(ms(5)) {
            assert!(!waits_for_retry(Some(before), now));
        }
        assert!(!waits_for_retry(None, now));
    }

    #[test]
    fn a_session_change_is_logged_once() {
        assert_eq!(session_change(Some(false), Some(true)), Some("session became remote"));
        assert_eq!(session_change(Some(true), Some(false)), Some("session became local"));
        assert_eq!(session_change(Some(true), Some(true)), None);
        assert_eq!(session_change(None, Some(true)), None, "nothing to compare with");
        assert_eq!(session_change(Some(true), None), None);
    }

    #[test]
    fn a_session_change_after_the_last_event_is_found_by_the_later_read() {
        let t0 = Instant::now();
        let mut watch = SessionWatch::new(Some(true));
        // A resize as the session moves to the console: read at once, still remote.
        watch.trigger(t0);
        assert_eq!(watch.read(Some(true)), None);
        assert_eq!(watch.recheck_at(), Some(t0 + SESSION_RECHECK), "the loop wakes for the later read");
        // Windows counts the session as the console's only now; no event says so.
        assert!(!watch.due(t0 + Duration::from_millis(190)));
        assert!(watch.due(t0 + SESSION_RECHECK));
        assert_eq!(watch.read(Some(false)), Some("session became local"));
        assert_eq!(watch.remote(), Some(false));
        assert!(!watch.due(t0 + SESSION_RECHECK * 2), "one later read per event, no polling");
        assert_eq!(watch.recheck_at(), None);
        assert_eq!(watch.read(Some(false)), None, "logged once");
        // Back to Remote Desktop: compared with the value read last, not the one from the start.
        watch.trigger(t0 + SESSION_RECHECK * 3);
        assert_eq!(watch.read(Some(true)), Some("session became remote"));
    }

    #[test]
    fn a_later_event_moves_the_later_read() {
        let t0 = Instant::now();
        let mut watch = SessionWatch::new(None);
        watch.trigger(t0);
        watch.trigger(t0 + Duration::from_secs(1));
        assert!(!watch.due(t0 + SESSION_RECHECK));
        assert!(watch.due(t0 + Duration::from_secs(1) + SESSION_RECHECK));
        assert_eq!(watch.read(None), None);
        assert_eq!(watch.remote(), None, "an unknown read changes nothing");
    }

    #[test]
    fn an_idle_window_waits_for_an_event_and_wakes_only_for_what_is_pending() {
        let t = Instant::now();
        let (sooner, later) = (t + ms(10), t + SESSION_RECHECK);
        assert_eq!(next_wake(None, None), None, "idle: no wake-up at all");
        assert_eq!(next_wake(Some(sooner), None), Some(sooner));
        assert_eq!(next_wake(None, Some(later)), Some(later), "the later session read alone");
        assert_eq!(next_wake(Some(sooner), Some(later)), Some(sooner));
        assert_eq!(next_wake(Some(later), Some(sooner)), Some(sooner));
    }

    #[test]
    fn frames_are_paced_for_the_session_as_read() {
        let start = super::super::pacing::frame_interval(true, None);
        assert_eq!(paced_interval(start, None, None), start, "no change, no new pace");
        assert_eq!(paced_interval(start, Some(false), None), super::super::pacing::frame_interval(false, None));
        assert_eq!(paced_interval(Duration::from_millis(7), Some(true), None), super::super::pacing::frame_interval(true, None));
        let explicit = super::super::pacing::frame_interval(true, Some(20));
        assert_eq!(paced_interval(explicit, Some(false), Some(20)), explicit, "explicit PDFCRAFT_MAX_FPS stays across session changes");
        assert_eq!(paced_interval(Duration::ZERO, Some(true), Some(0)), Duration::ZERO, "PDFCRAFT_MAX_FPS=0 stays uncapped");
    }

    #[test]
    fn idle_release_watch_fires_once_after_grace_period_and_resets_when_shown() {
        let t0 = Instant::now();
        let mut watch = IdleReleaseWatch::default();
        assert_eq!(watch.wake_at(), None);
        assert!(!watch.due(t0));

        // Hidden starts the grace-period timer.
        watch.update(true, t0);
        assert_eq!(watch.wake_at(), Some(t0 + IDLE_RELEASE_AFTER));
        assert!(!watch.due(t0 + IDLE_RELEASE_AFTER - Duration::from_secs(1)));

        // Repeated hidden updates keep the original timestamp.
        watch.update(true, t0 + Duration::from_secs(10));
        assert_eq!(watch.wake_at(), Some(t0 + IDLE_RELEASE_AFTER));

        // Quick Alt-Tab back before grace period cancels release completely.
        watch.update(false, t0 + Duration::from_secs(15));
        assert_eq!(watch.wake_at(), None);
        assert!(!watch.due(t0 + IDLE_RELEASE_AFTER));

        // Hidden again and stays hidden past grace period: fires once, retries if busy, then stops.
        let t1 = t0 + Duration::from_secs(20);
        watch.update(true, t1);
        assert!(watch.due(t1 + IDLE_RELEASE_AFTER));
        watch.note_release(Some(Duration::from_secs(1)), t1 + IDLE_RELEASE_AFTER);
        assert!(!watch.due(t1 + IDLE_RELEASE_AFTER + Duration::from_millis(500)));
        assert!(watch.due(t1 + IDLE_RELEASE_AFTER + Duration::from_secs(1)));
        watch.note_release(None, t1 + IDLE_RELEASE_AFTER + Duration::from_secs(1));
        assert_eq!(watch.wake_at(), None, "once released, zero wakeups while idle");
        assert!(!watch.due(t1 + IDLE_RELEASE_AFTER + Duration::from_secs(60)));

        // Restoring the window resets the watch so the next minimize triggers again.
        let t2 = t1 + IDLE_RELEASE_AFTER + Duration::from_secs(60);
        watch.update(false, t2);
        watch.update(true, t2 + Duration::from_secs(5));
        assert_eq!(watch.wake_at(), Some(t2 + Duration::from_secs(5) + IDLE_RELEASE_AFTER));
    }
}
