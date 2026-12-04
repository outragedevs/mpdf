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

/// One metric's spread across the runs.
#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    pub metric: String,
    pub spread: Option<f64>,
    pub ok: bool,
}

/// The metrics the gate checks, with how to read each from a summary.
/// Reads one metric from a run's summary.
type Read = fn(&RunSummary) -> Option<f64>;

const GATED: [(&str, Read); 3] =
    [("scroll_cpu_core_pct", |s| s.scroll_cpu_core_pct), ("output_fps", |s| s.output_fps), ("encoding_ms", |s| s.encoding_ms)];

/// The spread of each gated metric. A metric missing from any run has no spread and fails:
/// a missing number is never taken for an agreeing one.
pub fn repeatable(runs: &[RunSummary]) -> Vec<Verdict> {
    GATED
        .iter()
        .map(|(metric, read)| {
            let values: Option<Vec<f64>> = runs.iter().map(read).collect();
            let spread = values.as_deref().and_then(spread);
            Verdict { metric: (*metric).to_owned(), spread, ok: spread.is_some_and(|s| s < MAX_SPREAD) }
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
        assert_eq!(verdicts[2], Verdict { metric: "encoding_ms".into(), spread: None, ok: false });
    }
}
