//! Whether repeated runs of the same setup agree closely enough to compare setups by them.

use crate::summary::{RunSummary, median};

/// The step-0 gate: runs are repeatable when each key metric spreads by less than this.
pub const MAX_SPREAD: f64 = 0.10;

/// `(max − min) / median`. `None` below two values, for a median of 0, or for a value that is
/// not a number or negative (no gated metric is: a negative median would make any spread pass).
pub fn spread(values: &[f64]) -> Option<f64> {
    if values.len() < 2 || values.iter().any(|v| !v.is_finite() || *v < 0.0) {
        return None;
    }
    let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let min = values.iter().copied().fold(f64::INFINITY, f64::min);
    let mid = median(values)?;
    if mid == 0.0 {
        return None;
    }
    Some((max - min) / mid)
}

/// The resolution of RemoteFX's Average Encoding Time: whole milliseconds.
pub const ENCODING_STEP_MS: f64 = 1.0;

/// One tick of Windows' CPU accounting in percent of a core over a second (15.625 ms); the scroll
/// phase's median moves by this over its seconds at the least.
pub const CPU_TICK_PCT: f64 = 1.5625;

/// The smallest change the CPU median can show over a scroll phase of `scroll_seconds`, in
/// percent of a core: one tick a second over the phase. `None` for a phase that is not a
/// positive number of seconds.
pub fn cpu_step(scroll_seconds: f64) -> Option<f64> {
    (scroll_seconds.is_finite() && scroll_seconds > 0.0).then(|| CPU_TICK_PCT * 100.0 / scroll_seconds)
}

/// `max − min`. `None` below two values or for a value that is not a number or negative, as
/// [`spread`].
fn range(values: &[f64]) -> Option<f64> {
    if values.len() < 2 || values.iter().any(|v| !v.is_finite() || *v < 0.0) {
        return None;
    }
    let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let min = values.iter().copied().fold(f64::INFINITY, f64::min);
    Some(max - min)
}

/// Whether values agree: a spread below [`MAX_SPREAD`], or, with a counter `step`, values no
/// further apart than one step, which is as close as the counter can tell them (a 3 ms against a
/// 4 ms encoding time is a 25 % spread of one counter step).
fn agrees(values: &[f64], step: Option<f64>) -> bool {
    let by_spread = spread(values).is_some_and(|s| s < MAX_SPREAD);
    let by_step = match (range(values), step) {
        (Some(range), Some(step)) => range <= step,
        _ => false,
    };
    by_spread || by_step
}

/// Whether encoding times agree: by spread, or within one millisecond.
pub fn repeatable_encoding(values: &[f64]) -> bool {
    agrees(values, Some(ENCODING_STEP_MS))
}

/// Whether CPU medians (percent of a core) over a scroll phase of `scroll_seconds` agree: by
/// spread, or within one [`cpu_step`].
pub fn repeatable_cpu(values: &[f64], scroll_seconds: f64) -> bool {
    agrees(values, cpu_step(scroll_seconds))
}

/// One metric's spread across the runs, and the counter step its values may differ by.
#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    pub metric: String,
    pub spread: Option<f64>,
    /// The counter step within which values agree whatever their spread; `None` when the metric
    /// has none or it is unknown (a run without its plan).
    pub step: Option<f64>,
    pub ok: bool,
}

/// Reads one metric from a run's summary.
type Read = fn(&RunSummary) -> Option<f64>;

/// Which counter step a gated metric may differ by.
#[derive(Debug, Clone, Copy)]
enum Step {
    /// None: the spread alone decides.
    Spread,
    /// [`ENCODING_STEP_MS`].
    Encoding,
    /// [`cpu_step`] of the runs' scroll phase.
    Cpu,
}

/// The metrics the gate checks, how to read each from a summary, and its counter step.
const GATED: [(&str, Read, Step); 3] = [
    ("scroll_cpu_core_pct", |s| s.scroll_cpu_core_pct, Step::Cpu),
    ("output_fps", |s| s.output_fps, Step::Spread),
    ("encoding_ms", |s| s.encoding_ms, Step::Encoding),
];

/// The runs' scroll phase in seconds, from the plan in their fingerprints. The runs of a group
/// share their plan; one without a fingerprint, or plans that differ, give none.
fn scroll_seconds(runs: &[RunSummary]) -> Option<f64> {
    let mut plans = runs.iter().map(|r| r.fingerprint.as_ref().map(|f| f.plan.scroll_ms));
    let first = plans.next()??;
    if plans.any(|p| p != Some(first)) {
        return None;
    }
    Some(f64::from(first) / 1000.0)
}

/// The spread of each gated metric. A metric missing from any run has no spread and fails:
/// a missing number is never taken for an agreeing one.
pub fn repeatable(runs: &[RunSummary]) -> Vec<Verdict> {
    GATED
        .iter()
        .map(|(metric, read, step)| {
            let values: Option<Vec<f64>> = runs.iter().map(read).collect();
            let spread = values.as_deref().and_then(spread);
            let (ok, step) = match (values.as_deref(), step) {
                (None, _) => (false, None),
                (Some(v), Step::Spread) => (agrees(v, None), None),
                (Some(v), Step::Encoding) => (repeatable_encoding(v), Some(ENCODING_STEP_MS)),
                (Some(v), Step::Cpu) => match scroll_seconds(runs) {
                    Some(seconds) => (repeatable_cpu(v, seconds), cpu_step(seconds)),
                    None => (agrees(v, None), None),
                },
            };
            Verdict { metric: (*metric).to_owned(), spread, step, ok }
        })
        .collect()
}

/// A number `compare` shows beside the gate without judging it.
#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    pub metric: String,
    /// Each run's value, in the order given; `None` where the run lacks it.
    pub values: Vec<Option<f64>>,
    /// The spread, when every run has the value.
    pub spread: Option<f64>,
}

/// The numbers shown but not gated: what a run's encoder and painter cost per frame.
const SHOWN: [(&str, Read); 8] = [
    ("sent_kbps", |s| s.sent_kbps),
    ("cpu_ms_per_output_frame", |s| s.cpu_ms_per_output_frame),
    ("painter.paint_ms_mean", |s| s.painter.as_ref().map(|p| p.paint_ms_mean)),
    ("painter.paint_p95_ms_median", |s| s.painter.as_ref().map(|p| p.paint_p95_ms_median)),
    ("painter.input_p95_ms_median", |s| s.painter.as_ref().and_then(|p| p.input_p95_ms_median)),
    ("painter.drawn_mpx_per_frame", |s| s.painter.as_ref().map(|p| p.drawn_mpx_per_frame)),
    ("painter.presented_mpx_per_frame", |s| s.painter.as_ref().map(|p| p.presented_mpx_per_frame)),
    ("painter.shifted_mpx_per_frame", |s| s.painter.as_ref().and_then(|p| p.shifted_mpx_per_frame)),
];

/// Each shown number across the runs.
pub fn informational(runs: &[RunSummary]) -> Vec<Info> {
    SHOWN
        .iter()
        .map(|(metric, read)| {
            let values: Vec<Option<f64>> = runs.iter().map(read).collect();
            let all: Option<Vec<f64>> = values.iter().copied().collect();
            Info { metric: (*metric).to_owned(), spread: all.as_deref().and_then(spread), values }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs_with_cpu(cpu: &[f64]) -> Vec<RunSummary> {
        cpu.iter()
            .map(|c| RunSummary { scroll_cpu_core_pct: Some(*c), output_fps: Some(30.0), encoding_ms: Some(5.0), ..RunSummary::default() })
            .collect()
    }

    #[test]
    fn spread_is_range_over_median_and_ten_percent_is_not_repeatable() {
        assert_eq!(spread(&[90.0, 100.0, 110.0]), Some(0.2));
        assert_eq!(spread(&[1.0]), None);
        assert!(!repeatable(&runs_with_cpu(&[90.0, 100.0, 110.0]))[0].ok);
        assert!(repeatable(&runs_with_cpu(&[98.0, 100.0, 102.0]))[0].ok);
    }

    #[test]
    fn exactly_ten_percent_a_zero_median_or_a_missing_run_fails() {
        assert!(!repeatable(&runs_with_cpu(&[95.0, 100.0, 105.0]))[0].ok);
        assert_eq!(spread(&[0.0, 0.0, 1.0]), None);
        assert_eq!(spread(&[1.0, f64::NAN]), None);
        assert_eq!(spread(&[-10.0, -1.0, -5.0]), None);
        let mut runs = runs_with_cpu(&[100.0, 100.0]);
        runs[1].encoding_ms = None;
        let verdicts = repeatable(&runs);
        assert_eq!(verdicts.iter().map(|v| v.metric.as_str()).collect::<Vec<_>>(), ["scroll_cpu_core_pct", "output_fps", "encoding_ms"]);
        assert!(verdicts[0].ok && verdicts[1].ok);
        assert_eq!(verdicts[2].spread, None);
        assert!(!verdicts[2].ok);
    }

    #[test]
    fn a_difference_of_one_counter_step_is_repeatable() {
        assert!(repeatable_encoding(&[3.0, 4.0, 4.0]));
        assert!(!repeatable_encoding(&[3.0, 5.0, 4.0]));
        assert!(repeatable_cpu(&[16.8, 18.3, 18.4], 20.0)); // spread below one 1.6 % tick a second over 20 s
        // Over 20 s one tick is 7.8125 % of a core; 9 points apart at a median near 20 is neither.
        assert!(!repeatable_cpu(&[16.0, 20.0, 25.0], 20.0));
        // A missing or bad value, or an unknown scroll time, never passes by the step.
        assert!(!repeatable_encoding(&[3.0]));
        assert!(!repeatable_encoding(&[3.0, f64::NAN]));
        assert!(!repeatable_cpu(&[0.0, 1.0], 0.0));
        assert!(!repeatable_cpu(&[0.0, 9.0], f64::NAN));
        // Zero CPU in every run agrees, by the step.
        assert!(repeatable_cpu(&[0.0, 0.0, 0.0], 20.0));
    }

    #[test]
    fn the_gate_uses_the_counter_step_of_each_metric() {
        // A 33 % spread, but 6 points apart: within one CPU step over 20 s.
        let mut runs = runs_with_cpu(&[16.0, 18.3, 22.0]);
        for (r, enc) in runs.iter_mut().zip([3.0, 4.0, 4.0]) {
            r.encoding_ms = Some(enc);
        }
        // Without the run's plan the scroll time is unknown: the CPU falls back to the spread.
        assert!(!repeatable(&runs)[0].ok);
        for r in &mut runs {
            r.fingerprint = Some(fingerprint(20_000));
        }
        let verdicts = repeatable(&runs);
        assert!(verdicts.iter().all(|v| v.ok), "{verdicts:?}");
        assert_eq!(verdicts[2].step, Some(1.0));
        assert_eq!(verdicts[0].step, Some(7.8125));
    }

    #[test]
    fn the_new_numbers_are_listed_with_their_spread() {
        let mut runs = runs_with_cpu(&[10.0, 10.0]);
        runs[0].sent_kbps = Some(100.0);
        runs[1].sent_kbps = Some(110.0);
        runs[0].painter = Some(crate::painter_log::PainterSummary { paint_ms_mean: 1.0, ..Default::default() });
        let info = informational(&runs);
        let sent = info.iter().find(|i| i.metric == "sent_kbps").unwrap();
        assert_eq!(sent.values, [Some(100.0), Some(110.0)]);
        assert!((sent.spread.unwrap() - 10.0 / 105.0).abs() < 1e-9);
        let paint = info.iter().find(|i| i.metric == "painter.paint_ms_mean").unwrap();
        assert_eq!((paint.values.as_slice(), paint.spread), ([Some(1.0), None].as_slice(), None));
        assert!(info.iter().any(|i| i.metric == "cpu_ms_per_output_frame"));
        assert!(info.iter().any(|i| i.metric == "painter.shifted_mpx_per_frame"));
    }

    const FINGERPRINT: &str = r#"{"app":"mpdf","exe":"C:/mpdf.exe","exe_sha256":"00","args":[],"env":{},"pdf":"C:/bench.pdf","pdf_sha256":"00",
        "plan":{"warmup_ms":5000,"scroll_ms":20000,"notches_per_second":20,"idle_ms":10000},"client":"mstsc","os_build":null,"host":"h","session":null,"screen":[1920,1080]}"#;

    fn fingerprint(scroll_ms: u32) -> crate::identity::Fingerprint {
        let mut f: crate::identity::Fingerprint = serde_json::from_str(FINGERPRINT).unwrap();
        f.plan.scroll_ms = scroll_ms;
        f
    }
}
