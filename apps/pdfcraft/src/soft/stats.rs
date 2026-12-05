//! How much the CPU painter draws and presents, summed up in the log every few seconds.

use std::time::{Duration, Instant};

use pdfcraft_ui_egui::perf::p95;

/// How often the summary is written while frames are painted.
const SUMMARY_EVERY: Duration = Duration::from_secs(5);

/// Frame times (and input latencies) kept per summary for the percentile. Frames past this still
/// count in the average; the cap keeps a window that paints without pause from growing the lists
/// without end.
const MAX_SAMPLES: usize = 4096;

/// How soon after a frame that showed nothing the next frame must start to still be the answer
/// to the input that frame took in: the one frame egui asks for at once after a pass with input,
/// in which an input's effect may show a pass later. Later than that the window went quiet and
/// the input changed nothing. Frames paced farther apart get twice their interval instead
/// ([`PaintStats::paced`]). The input gets that one follow-up and no more ([`PaintStats::add`]).
const FOLLOW_UP: Duration = Duration::from_millis(100);

/// An input not yet answered by a present.
#[derive(Debug, Clone, Copy)]
struct Waiting {
    /// When the input arrived.
    at: Instant,
    /// When the frame that took the input in ended, if it showed nothing.
    quiet: Option<Instant>,
}

/// What one frame did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Painted {
    /// Pixels drawn; 0 when the frame looked like the last one.
    pub pixels: u64,
    /// Pixels handed to the window: the one rectangle the frame presented.
    pub presented: u64,
    /// Pixels moved within the kept picture instead of being drawn again.
    pub shifted: u64,
    /// Pixels the window moved on screen itself instead of being handed them; a frame that only
    /// moved pixels was presented all the same.
    pub moved: u64,
}

impl Painted {
    /// Whether anything reached the window.
    pub(crate) fn reached_window(&self) -> bool {
        self.presented > 0 || self.moved > 0
    }
}

/// Frames, their times and their pixels since the last summary.
#[derive(Debug, Default)]
pub(crate) struct PaintStats {
    /// When the current summary period began; nothing is summed up before the first frame.
    since: Option<Instant>,
    frames: u64,
    unchanged: u64,
    total: Duration,
    /// Frame times in milliseconds, at most [`MAX_SAMPLES`].
    samples: Vec<f32>,
    drawn: u64,
    presented: u64,
    shifted: u64,
    moved: u64,
    /// The earliest input not yet answered by a present. It outlives a summary period: an input
    /// that waits across one is measured when it is answered.
    waiting: Option<Waiting>,
    /// Times from an input to the present that showed it, in milliseconds, at most [`MAX_SAMPLES`].
    latencies: Vec<f32>,
    /// The frames' pacing interval, for [`FOLLOW_UP`].
    interval: Duration,
}

impl PaintStats {
    /// The window's first frame: the first summary period starts here.
    pub(crate) fn start(&mut self, at: Instant) {
        self.since = Some(at);
    }

    /// Frames are paced at least `interval` apart.
    pub(crate) fn paced(&mut self, interval: Duration) {
        self.interval = interval;
    }

    /// Input arrived at `at`. Only the first input since the last present counts: later ones wait
    /// with it, and the present that answers it answers them all. An input a frame already
    /// answered with nothing to show is replaced: it is not what this present answers.
    pub(crate) fn input(&mut self, at: Instant) {
        if self.waiting.is_none_or(|waiting| waiting.quiet.is_some()) {
            self.waiting = Some(Waiting { at, quiet: None });
        }
    }

    /// One frame that started at `started` and took `took`; `unchanged` when it looked like the
    /// last one and was not painted. `presented_at` is when its pixels reached the window, `None`
    /// when it presented nothing. A present answers the input waiting for one, and gives one
    /// latency sample, if it is the frame that took the input in or the one follow-up egui asks
    /// for at once after it ([`FOLLOW_UP`]). When both showed nothing, or the follow-up came late,
    /// the input changed nothing on screen, and the present that came, maybe seconds later for
    /// some other reason, is not its answer.
    pub(crate) fn add(&mut self, painted: &Painted, started: Instant, took: Duration, unchanged: bool, presented_at: Option<Instant>) {
        self.frames = self.frames.saturating_add(1);
        if unchanged {
            self.unchanged = self.unchanged.saturating_add(1);
        }
        self.total = self.total.saturating_add(took);
        if self.samples.len() < MAX_SAMPLES {
            self.samples.push(took.as_secs_f32() * 1000.0);
        }
        self.drawn = self.drawn.saturating_add(painted.pixels);
        self.presented = self.presented.saturating_add(painted.presented);
        self.shifted = self.shifted.saturating_add(painted.shifted);
        self.moved = self.moved.saturating_add(painted.moved);
        if let Some(Waiting { quiet: Some(quiet), .. }) = self.waiting
            && started.saturating_duration_since(quiet) > FOLLOW_UP.max(self.interval.saturating_mul(2))
        {
            self.waiting = None;
        }
        match presented_at {
            Some(presented_at) => {
                if let Some(input) = self.waiting.take()
                    && self.latencies.len() < MAX_SAMPLES
                {
                    self.latencies.push(presented_at.saturating_duration_since(input.at).as_secs_f32() * 1000.0);
                }
            }
            None => match &mut self.waiting {
                // The follow-up showed nothing either: the input changed nothing on screen. The
                // frames after it are someone else's (the pointer moving on asks for one after
                // every pass), and a present they lead to, a hover seconds later, is not its answer.
                Some(Waiting { quiet: Some(_), .. }) => self.waiting = None,
                Some(waiting) => waiting.quiet = Some(started + took),
                None => {}
            },
        }
    }

    /// The line for the log once a summary period is over and frames were painted in it; the
    /// counts then start again from `now`. The input latency is written when an input was
    /// answered in the period.
    pub(crate) fn summary(&mut self, now: Instant) -> Option<String> {
        let since = self.since?;
        if now.saturating_duration_since(since) < SUMMARY_EVERY {
            return None;
        }
        let taken = std::mem::take(self);
        self.since = Some(now);
        self.waiting = taken.waiting;
        self.interval = taken.interval;
        if taken.frames == 0 {
            return None;
        }
        let PaintStats { frames, unchanged, total, mut samples, drawn, presented, shifted, moved, mut latencies, .. } = taken;
        // Frame counts are far below 2^52, so the conversion is exact.
        let each = total.as_secs_f64() * 1000.0 / frames as f64;
        let p95_ms = p95(&mut samples).unwrap_or(0.0);
        let (drawn, presented, shifted) = (drawn as f64 / 1e6, presented as f64 / 1e6, shifted as f64 / 1e6);
        let mut line = format!(
            "software painter: {frames} frames ({unchanged} unchanged), {each:.1} ms each, p95 {p95_ms:.1} ms, {drawn:.1} Mpx drawn, {presented:.1} Mpx presented"
        );
        if let Some(latency) = p95(&mut latencies) {
            line.push_str(&format!(", input to present p95 {latency:.1} ms"));
        }
        line.push_str(&format!(", {shifted:.1} Mpx shifted"));
        if moved > 0 {
            // Frame counts and pixels are far below 2^52, so the conversion is exact.
            line.push_str(&format!(", {:.1} Mpx moved on screen", moved as f64 / 1e6));
        }
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{PaintStats, Painted};

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// A frame that drew and presented something.
    fn presented() -> Painted {
        Painted { pixels: 1_000, presented: 1_000, shifted: 0, moved: 0 }
    }

    #[test]
    fn the_painter_summary_counts_frames_pixels_and_p95() {
        let mut s = PaintStats::default();
        let t0 = Instant::now();
        s.start(t0);
        for _ in 0..19 {
            s.add(&Painted { pixels: 1_000_000, presented: 2_000_000, shifted: 500_000, moved: 0 }, t0, ms(2), false, Some(t0));
        }
        s.add(&Painted::default(), t0, Duration::from_micros(10), true, None);
        let line = s.summary(t0 + Duration::from_secs(5)).unwrap();
        assert!(line.contains("20 frames (1 unchanged)"), "{line}");
        assert!(line.contains("p95 2.0 ms"), "{line}");
        assert!(line.ends_with("19.0 Mpx drawn, 38.0 Mpx presented, 9.5 Mpx shifted"), "no input, no latency part: {line}");
    }

    #[test]
    fn a_summary_waits_for_its_period_and_then_starts_again() {
        let mut s = PaintStats::default();
        let t0 = Instant::now();
        s.add(&Painted::default(), t0, ms(1), false, None);
        assert_eq!(s.summary(t0 + Duration::from_secs(60)), None, "nothing before the first frame starts a period");
        s.start(t0);
        assert_eq!(s.summary(t0 + Duration::from_secs(4)), None, "the period isn't over");
        let t5 = t0 + Duration::from_secs(5);
        let line = s.summary(t5).unwrap();
        assert!(line.starts_with("software painter: 1 frames (0 unchanged)"), "{line}");
        assert!(line.ends_with(", 0.0 Mpx shifted"), "the shifted part is written also when nothing moved: {line}");
        assert_eq!(s.summary(t5 + Duration::from_secs(5)), None, "a period without frames writes nothing");
    }

    #[test]
    fn input_to_present_is_measured_from_the_first_input_not_yet_presented() {
        let mut s = PaintStats::default();
        let t0 = Instant::now();
        s.start(t0);
        s.input(t0);
        s.input(t0 + ms(10)); // the second input waits with the first
        s.add(&Painted::default(), t0 + ms(12), ms(1), true, None); // nothing presented: still waiting
        s.add(&presented(), t0 + ms(30), ms(2), false, Some(t0 + ms(40))); // the frame asked for at once
        let line = s.summary(t0 + Duration::from_secs(5)).unwrap();
        assert!(line.ends_with("input to present p95 40.0 ms, 0.0 Mpx shifted"), "{line}");
    }

    #[test]
    fn an_input_waiting_across_a_summary_is_measured_when_it_is_presented() {
        let mut s = PaintStats::default();
        let t0 = Instant::now();
        s.start(t0);
        s.add(&Painted::default(), t0, ms(1), true, None);
        s.input(t0 + ms(4_990));
        let t5 = t0 + Duration::from_secs(5);
        assert!(!s.summary(t5).unwrap().contains("input to present"), "not answered yet");
        s.add(&presented(), t5 + ms(10), ms(2), false, Some(t5 + ms(20)));
        let line = s.summary(t5 + Duration::from_secs(5)).unwrap();
        assert!(line.ends_with("input to present p95 30.0 ms, 0.0 Mpx shifted"), "{line}");
    }

    #[test]
    fn frames_paced_far_apart_still_answer_the_input_of_the_frame_before() {
        let mut s = PaintStats::default();
        s.paced(Duration::from_millis(200)); // 5 frames a second
        let t0 = Instant::now();
        s.start(t0);
        s.input(t0);
        s.add(&Painted::default(), t0 + ms(5), ms(1), true, None);
        s.add(&presented(), t0 + ms(206), ms(2), false, Some(t0 + ms(210))); // the next paced frame
        let line = s.summary(t0 + Duration::from_secs(5)).unwrap();
        assert!(line.ends_with("input to present p95 210.0 ms, 0.0 Mpx shifted"), "{line}");
    }

    #[test]
    fn a_frame_the_window_only_moved_reached_it() {
        let moved = Painted { pixels: 0, presented: 0, shifted: 4_000, moved: 2_000_000 };
        assert!(moved.reached_window() && presented().reached_window() && !Painted::default().reached_window());
        let mut s = PaintStats::default();
        let t0 = Instant::now();
        s.start(t0);
        s.add(&moved, t0, ms(1), false, Some(t0));
        let line = s.summary(t0 + Duration::from_secs(5)).unwrap();
        assert!(line.ends_with("0.0 Mpx shifted, 2.0 Mpx moved on screen"), "{line}");
    }

    #[test]
    fn frames_the_pointer_keeps_asking_for_do_not_carry_an_input_to_a_later_present() {
        let mut s = PaintStats::default();
        s.paced(ms(33));
        let t0 = Instant::now();
        s.start(t0);
        s.input(t0); // a click that changes nothing on screen
        // Its pass and egui's one follow-up show nothing; the pointer keeps moving, and each of its
        // frames, close behind the last, shows nothing either.
        let mut at = t0 + ms(2);
        while at < t0 + ms(2_300) {
            s.add(&Painted::default(), at, ms(1), true, None);
            at += ms(34);
        }
        // The pointer comes to rest on a button, whose hover is presented.
        s.add(&presented(), at, ms(2), false, Some(at + ms(3)));
        let line = s.summary(t0 + Duration::from_secs(5)).unwrap();
        assert!(!line.contains("input to present"), "the hover is not the click's answer: {line}");
    }

    #[test]
    fn an_input_that_changed_nothing_is_not_answered_by_a_present_seconds_later() {
        let mut s = PaintStats::default();
        let t0 = Instant::now();
        s.start(t0);
        s.input(t0);
        s.add(&Painted::default(), t0 + ms(5), ms(1), true, None); // the input showed nothing
        // The window is quiet; 4 s later something else (a page arriving) is presented.
        s.add(&presented(), t0 + ms(4_000), ms(2), false, Some(t0 + ms(4_010)));
        let line = s.summary(t0 + Duration::from_secs(5)).unwrap();
        assert!(!line.contains("input to present"), "no sample of 4 s: {line}");

        // A later input, after one that showed nothing, is measured from itself.
        let t5 = t0 + Duration::from_secs(5);
        s.input(t5);
        s.add(&Painted::default(), t5 + ms(5), ms(1), true, None);
        s.input(t5 + ms(2_000));
        s.add(&presented(), t5 + ms(2_005), ms(2), false, Some(t5 + ms(2_015)));
        let line = s.summary(t5 + Duration::from_secs(5)).unwrap();
        assert!(line.ends_with("input to present p95 15.0 ms, 0.0 Mpx shifted"), "{line}");
    }
}
