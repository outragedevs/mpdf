//! How much the CPU painter draws and presents, summed up in the log every few seconds.

use std::time::{Duration, Instant};

/// How often the summary is written while frames are painted.
const SUMMARY_EVERY: Duration = Duration::from_secs(5);

/// Frame times kept per summary for the percentile. Frames past this still count in the average;
/// the cap keeps a window that paints without pause from growing the list without end.
const MAX_SAMPLES: usize = 4096;

/// What one frame did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Painted {
    /// Pixels drawn; 0 when the frame looked like the last one.
    pub pixels: u64,
    /// Pixels handed to the window: the one rectangle the frame presented.
    pub presented: u64,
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
}

impl PaintStats {
    /// The window's first frame: the first summary period starts here.
    pub(crate) fn start(&mut self, at: Instant) {
        self.since = Some(at);
    }

    /// One frame that took `took`; `unchanged` when it looked like the last one and was not painted.
    pub(crate) fn add(&mut self, painted: &Painted, took: Duration, unchanged: bool) {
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
    }

    /// The line for the log once a summary period is over and frames were painted in it; the
    /// counts then start again from `now`.
    pub(crate) fn summary(&mut self, now: Instant) -> Option<String> {
        let since = self.since?;
        if now.saturating_duration_since(since) < SUMMARY_EVERY {
            return None;
        }
        let taken = std::mem::take(self);
        self.since = Some(now);
        if taken.frames == 0 {
            return None;
        }
        let PaintStats { frames, unchanged, total, mut samples, drawn, presented, .. } = taken;
        let each = total.as_secs_f64() * 1000.0 / frames as f64;
        let p95 = p95(&mut samples).unwrap_or(0.0);
        let (drawn, presented) = (drawn as f64 / 1e6, presented as f64 / 1e6);
        Some(format!(
            "software painter: {frames} frames ({unchanged} unchanged), {each:.1} ms each, p95 {p95:.1} ms, {drawn:.1} Mpx drawn, {presented:.1} Mpx presented"
        ))
    }
}

/// The nearest-rank 95th percentile (rank ⌈0.95·n⌉) of `samples`, which it sorts; `None` when
/// there are none. The same measure as the pass-time summary the interface writes to the log.
fn p95(samples: &mut [f32]) -> Option<f32> {
    samples.sort_by(f32::total_cmp);
    let rank = samples.len().saturating_mul(95).div_ceil(100);
    samples.get(rank.checked_sub(1)?).copied()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{PaintStats, Painted, p95};

    #[test]
    fn the_painter_summary_counts_frames_pixels_and_p95() {
        let mut s = PaintStats::default();
        let t0 = Instant::now();
        s.start(t0);
        for _ in 0..19 {
            s.add(&Painted { pixels: 1_000_000, presented: 2_000_000 }, Duration::from_millis(2), false);
        }
        s.add(&Painted::default(), Duration::from_micros(10), true);
        let line = s.summary(t0 + Duration::from_secs(5)).unwrap();
        assert!(line.contains("20 frames (1 unchanged)"), "{line}");
        assert!(line.contains("p95 2.0 ms"), "{line}");
        assert!(line.contains("19.0 Mpx drawn, 38.0 Mpx presented"), "{line}");
    }

    #[test]
    fn a_summary_waits_for_its_period_and_then_starts_again() {
        let mut s = PaintStats::default();
        let t0 = Instant::now();
        s.add(&Painted::default(), Duration::from_millis(1), false);
        assert_eq!(s.summary(t0 + Duration::from_secs(60)), None, "nothing before the first frame starts a period");
        s.start(t0);
        assert_eq!(s.summary(t0 + Duration::from_secs(4)), None, "the period isn't over");
        let t5 = t0 + Duration::from_secs(5);
        assert!(s.summary(t5).unwrap().starts_with("software painter: 1 frames (0 unchanged)"));
        assert_eq!(s.summary(t5 + Duration::from_secs(5)), None, "a period without frames writes nothing");
        assert_eq!(p95(&mut []), None);
    }
}
