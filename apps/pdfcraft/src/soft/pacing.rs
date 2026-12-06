//! When the CPU painter's loop wakes, when the next frame may start, and whether a frame needs
//! painting at all. Carried over from upstream's runner, where they are private, so that their
//! tests run without a window.

use std::time::{Duration, Instant};

/// A window that isn't shown is asked for no more frames than this.
pub(crate) const HIDDEN_INTERVAL: Duration = Duration::from_millis(100);

/// A redraw the system was asked for and didn't deliver within this is given up on: the app's
/// logic runs without it, and the next request asks again.
pub(crate) const MISSED_REDRAW: Duration = Duration::from_millis(250);

/// Frames a second when `PDFCRAFT_MAX_FPS` is unset in a local session.
pub(crate) const LOCAL_MAX_FPS: u32 = 60;

/// The least time from one frame to the next: nothing waits for a display here. When `max_fps` is
/// set (`PDFCRAFT_MAX_FPS`), `0` disables pacing and any other value (capped at
/// [`pdfcraft_ui_egui::effects::MAX_FPS_LIMIT`]) sets the interval directly. Otherwise, in a Remote
/// Desktop session at most one frame per 33 ms, as a session seldom shows more than thirty a
/// second and every frame beyond what it shows is drawn, encoded and queued for nothing; sixty a
/// second otherwise.
pub(crate) fn frame_interval(remote: bool, max_fps: Option<u32>) -> Duration {
    match max_fps {
        Some(0) => Duration::ZERO,
        Some(fps) => Duration::from_secs(1) / fps.min(pdfcraft_ui_egui::effects::MAX_FPS_LIMIT),
        None if remote => Duration::from_millis(33),
        None => Duration::from_secs(1) / LOCAL_MAX_FPS,
    }
}

/// Whole frames a second corresponding to `interval`, or `0` when uncapped (`Duration::ZERO`).
pub(crate) fn interval_fps(interval: Duration) -> u32 {
    if interval.is_zero() {
        return 0;
    }
    let nanos = interval.as_nanos().max(1);
    u32::try_from(1_000_000_000 / nanos).unwrap_or(u32::MAX).min(pdfcraft_ui_egui::effects::MAX_FPS_LIMIT)
}

/// When the loop wakes next: when the frame egui wants is due (`repaint`), unless the system still
/// owes a `RedrawRequested`. Then only that redraw's deadline counts: a frame due meanwhile can't be
/// asked for, and a wake time already past would spin the loop until the redraw came. The frame is
/// asked for once the redraw arrives or its deadline passes.
pub(crate) fn wake_at(repaint: Option<Instant>, redraw_deadline: Option<Instant>) -> Option<Instant> {
    redraw_deadline.or(repaint)
}

/// The earliest the next frame may start: `interval` after the last one, and while the window is
/// hidden, not before its rest after its last frame is over (`hidden_until`), whether the request
/// was waiting when that frame ended or arrived after it.
pub(crate) fn earliest_frame(last_frame: Instant, interval: Duration, hidden_until: Option<Instant>, hidden: bool) -> Instant {
    // An interval too long to add (never one the runner passes) paces nothing rather than panicking.
    let paced = last_frame.checked_add(interval).unwrap_or(last_frame);
    match hidden_until {
        Some(until) if hidden => paced.max(until),
        _ => paced,
    }
}

/// Whether a frame has to be tessellated and painted. `unchanged` is egui's verdict that the
/// frame's shapes are the same as the last frame's (`epaint::DamageTracker` returning
/// `Damage::None`); the frame is skipped only then, and only when Windows asked for no part of the
/// window again (`exposed`), no screenshot is wanted and the kept pixels are still good
/// (`invalidated` is false).
pub(crate) fn needs_paint(unchanged: bool, exposed: bool, screenshot: bool, invalidated: bool) -> bool {
    !unchanged || exposed || screenshot || invalidated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn while_a_redraw_is_owed_the_loop_sleeps_until_its_deadline() {
        let now = Instant::now();
        let (due, deadline) = (now - Duration::from_millis(5), now + MISSED_REDRAW);
        // A frame already due can't be asked for while the redraw is owed: waking for it would
        // spin the loop until the redraw came.
        assert_eq!(wake_at(Some(due), Some(deadline)), Some(deadline));
        assert_eq!(wake_at(Some(due), None), Some(due));
        assert_eq!(wake_at(None, None), None);
    }

    #[test]
    fn a_hidden_window_rests_between_frames_however_the_request_arrives() {
        let frame = Instant::now();
        let interval = Duration::from_millis(33);
        let rest = frame + HIDDEN_INTERVAL;
        assert!(earliest_frame(frame, interval, Some(rest), true) >= rest, "a request that came after the hidden frame waits too");
        assert_eq!(earliest_frame(frame, interval, Some(rest), false), frame + interval, "shown again, frames are paced as usual");
        assert_eq!(earliest_frame(frame, interval, None, true), frame + interval);
    }

    #[test]
    fn frames_are_paced_at_most_one_per_33_ms_in_a_remote_session() {
        let t = Instant::now();
        assert_eq!(earliest_frame(t, frame_interval(true, None), None, false), t + Duration::from_millis(33));
        assert_eq!(earliest_frame(t, frame_interval(false, None), None, false), t + Duration::from_secs(1) / 60);
    }

    #[test]
    fn max_fps_override_controls_the_frame_interval() {
        let t = Instant::now();
        assert_eq!(frame_interval(true, Some(0)), Duration::ZERO);
        assert_eq!(earliest_frame(t, frame_interval(true, Some(0)), None, false), t);
        assert_eq!(frame_interval(true, Some(20)), Duration::from_millis(50));
        assert_eq!(frame_interval(false, Some(20)), Duration::from_millis(50));
        assert_eq!(frame_interval(true, Some(10_000)), Duration::from_secs(1) / pdfcraft_ui_egui::effects::MAX_FPS_LIMIT);
        assert_eq!(interval_fps(frame_interval(true, None)), 30);
        assert_eq!(interval_fps(frame_interval(false, None)), 60);
        assert_eq!(interval_fps(frame_interval(true, Some(0))), 0);
        assert_eq!(interval_fps(frame_interval(true, Some(20))), 20);
    }

    #[test]
    fn an_unchanged_frame_is_neither_tessellated_nor_painted() {
        assert!(!needs_paint(true, false, false, false));
        assert!(needs_paint(true, true, false, false));
        assert!(needs_paint(true, false, true, false));
        assert!(needs_paint(true, false, false, true));
        assert!(needs_paint(false, false, false, false));
    }
}
