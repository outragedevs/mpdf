//! The CPU painter's summary lines in mPDF's diagnostics log (`mpdf.log`), summed up over a run's
//! scroll phase.
//!
//! mPDF writes one line every few seconds while it paints in software:
//!
//! ```text
//! software painter: {frames} frames ({unchanged} unchanged), {each:.1} ms each, p95 {p95:.1} ms,
//!     {drawn:.1} Mpx drawn, {presented:.1} Mpx presented[, input to present p95 {lat:.1} ms][, {shifted:.1} Mpx shifted]
//! ```
//!
//! (one line in the log). Lines without the latency part, or without the shifted part, read as
//! well. Each line is written at the end of the period it sums up, [`LINE_WINDOW`] long (longer
//! when the report came late: then it began at the line before), and
//! counts for the scroll phase only when that whole period lies inside it, as the CPU intervals
//! do: the line ending just after scrolling starts is the warm-up's, and the one ending just
//! after it stops holds idle time. The log's time stamps are UTC (`2026-12-04T18:29:04.182Z`), while a run's
//! phases are in the server's local time like typeperf's rows; [`phases_in_utc`] moves them onto
//! the log's clock by the bias typeperf writes in its header.

use chrono::{NaiveDateTime, TimeDelta};
use serde::{Deserialize, Serialize};

use crate::summary::{Phases, median};

/// Largest `mpdf.log` `summarize` reads: the agent copies at most 64 MiB of it.
pub const MAX_LOG_BYTES: u64 = 64 * 1024 * 1024;

/// The period one summary line sums up: mPDF writes a line every 5 s of painting.
pub const LINE_WINDOW: TimeDelta = TimeDelta::seconds(5);

/// What marks a painter summary line.
const MARKER: &str = "software painter: ";

/// The painter's lines inside the scroll phase, summed up. Per-frame numbers count every frame,
/// unchanged ones included, as the line's own average does.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PainterSummary {
    /// Summary lines whose period lies inside the scroll phase.
    pub lines: u32,
    /// Milliseconds per frame over all those lines' frames.
    pub paint_ms_mean: f64,
    /// Median of the lines' 95th-percentile frame times.
    pub paint_p95_ms_median: f64,
    /// Median of the lines' input-to-present 95th percentiles; `None` when no line has one.
    pub input_p95_ms_median: Option<f64>,
    /// Megapixels drawn per frame.
    pub drawn_mpx_per_frame: f64,
    /// Megapixels handed to the window per frame.
    pub presented_mpx_per_frame: f64,
    /// Megapixels moved instead of drawn per frame; `None` when no line has the part.
    pub shifted_mpx_per_frame: Option<f64>,
}

/// One summary line's numbers.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Line {
    frames: u64,
    each_ms: f64,
    p95_ms: f64,
    drawn_mpx: f64,
    presented_mpx: f64,
    input_p95_ms: Option<f64>,
    shifted_mpx: Option<f64>,
}

/// The painter's summary over the scroll phase of `phases`, which must be on the log's clock
/// (UTC, see [`phases_in_utc`]). `None` when no painter line's period lies inside the scroll
/// phase (the app did not paint in software then: Acrobat, mPDF on the GPU), or when the lines'
/// numbers add up to more than a float holds (a hostile file; summary.json would hold `null`).
pub fn parse(log: &str, phases: &Phases) -> Option<PainterSummary> {
    // A line covers LINE_WINDOW, or more when the report came late (after a pause in
    // painting): then its period began at the painter's line before it. Reports a few
    // milliseconds over the window are the timer's jitter, so only a second late counts.
    let mut previous: Option<NaiveDateTime> = None;
    let lines: Vec<Line> = log
        .lines()
        .filter_map(|text| {
            let (stamp, line) = parse_line(text)?;
            let window = stamp.checked_sub_signed(LINE_WINDOW)?;
            let late = window.checked_sub_signed(TimeDelta::seconds(1))?;
            let from = previous.replace(stamp).filter(|before| *before < late).unwrap_or(window);
            (phases.scroll_start <= from && stamp <= phases.scroll_end).then_some(line)
        })
        .collect();
    if lines.is_empty() {
        return None;
    }
    let frames = lines.iter().map(|l| l.frames as f64).fold(0.0, |a, b| a + b);
    // A line always has a frame (mPDF writes none for a period without), but the file is not
    // trusted: no frames gives 0 per frame, not NaN.
    let per_frame = |total: f64| if frames > 0.0 { total / frames } else { 0.0 };
    let sum = |read: fn(&Line) -> f64| lines.iter().map(read).fold(0.0, |a, b| a + b);
    let present = |read: fn(&Line) -> Option<f64>| lines.iter().filter_map(read).collect::<Vec<_>>();
    let shifted = present(|l| l.shifted_mpx);
    let summary = PainterSummary {
        lines: u32::try_from(lines.len()).unwrap_or(u32::MAX),
        paint_ms_mean: per_frame(sum(|l| l.each_ms * l.frames as f64)),
        paint_p95_ms_median: median(&lines.iter().map(|l| l.p95_ms).collect::<Vec<_>>()).unwrap_or(0.0),
        input_p95_ms_median: median(&present(|l| l.input_p95_ms)),
        drawn_mpx_per_frame: per_frame(sum(|l| l.drawn_mpx)),
        presented_mpx_per_frame: per_frame(sum(|l| l.presented_mpx)),
        shifted_mpx_per_frame: (!shifted.is_empty()).then(|| per_frame(shifted.iter().fold(0.0, |a, b| a + b))),
    };
    let numbers = [
        Some(summary.paint_ms_mean),
        Some(summary.paint_p95_ms_median),
        summary.input_p95_ms_median,
        Some(summary.drawn_mpx_per_frame),
        Some(summary.presented_mpx_per_frame),
        summary.shifted_mpx_per_frame,
    ];
    numbers.iter().flatten().all(|v| v.is_finite()).then_some(summary)
}

/// A log line's UTC time stamp and painter numbers; `None` for any other line, or a painter line
/// whose numbers do not read.
fn parse_line(text: &str) -> Option<(NaiveDateTime, Line)> {
    let (_, rest) = text.split_once(MARKER)?;
    let stamp = text.split_whitespace().next()?;
    let stamp = NaiveDateTime::parse_from_str(stamp, "%Y-%m-%dT%H:%M:%S%.fZ").ok()?;
    let mut parts = rest.trim().split(", ");
    let (frames, unchanged) = parts.next()?.split_once(" frames (")?;
    let frames: u64 = frames.trim().parse().ok()?;
    let _: u64 = unchanged.strip_suffix(" unchanged)")?.trim().parse().ok()?;
    let each_ms = number(parts.next()?.strip_suffix(" ms each")?)?;
    let p95_ms = number(parts.next()?.strip_prefix("p95 ")?.strip_suffix(" ms")?)?;
    let drawn_mpx = number(parts.next()?.strip_suffix(" Mpx drawn")?)?;
    let presented_mpx = number(parts.next()?.strip_suffix(" Mpx presented")?)?;
    let mut line = Line { frames, each_ms, p95_ms, drawn_mpx, presented_mpx, input_p95_ms: None, shifted_mpx: None };
    for part in parts {
        if let Some(lat) = part.strip_prefix("input to present p95 ").and_then(|p| p.strip_suffix(" ms")) {
            line.input_p95_ms = Some(number(lat)?);
        } else if let Some(shifted) = part.strip_suffix(" Mpx shifted") {
            line.shifted_mpx = Some(number(shifted)?);
        }
        // A part a later mPDF adds is left out; the known ones still count.
    }
    Some((stamp, line))
}

/// A finite, non-negative number: no time or pixel count is negative.
fn number(text: &str) -> Option<f64> {
    text.trim().parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)
}

/// The bias in typeperf's first header cell, `"(PDH-CSV 4.0) (W. Europe Standard Time)(-60)"`:
/// minutes to add to local time for UTC. `None` when the header has none, or one beyond a day.
pub fn typeperf_bias(header: &str) -> Option<TimeDelta> {
    let first = header.split(',').next()?.trim().trim_matches('"');
    let (_, tail) = first.rsplit_once('(')?;
    let minutes: i64 = tail.strip_suffix(')')?.trim().parse().ok()?;
    // A range check, not `abs()`, which overflows for the smallest i64.
    (-24 * 60..=24 * 60).contains(&minutes).then(|| TimeDelta::minutes(minutes))
}

/// `phases` (local time) on the log's clock (UTC), by typeperf's bias in `header`; `None` when
/// the header has no bias.
pub fn phases_in_utc(phases: &Phases, header: &str) -> Option<Phases> {
    let bias = typeperf_bias(header)?;
    let utc = |t: NaiveDateTime| t.checked_add_signed(bias);
    Some(Phases { scroll_start: utc(phases.scroll_start)?, scroll_end: utc(phases.scroll_end)?, idle_end: utc(phases.idle_end)? })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.fZ").unwrap()
    }

    /// Scroll 10:00:05 to 10:00:25 UTC, idle to 10:00:35.
    fn phases_fixture() -> Phases {
        Phases {
            scroll_start: utc("2026-12-04T10:00:05.000Z"),
            scroll_end: utc("2026-12-04T10:00:25.000Z"),
            idle_end: utc("2026-12-04T10:00:35.000Z"),
        }
    }

    #[test]
    fn painter_lines_inside_the_scroll_phase_are_summarised() {
        let log = include_str!("../tests/data/painter-latency.log"); // two lines before, three inside, one after
        let s = parse(log, &phases_fixture()).unwrap();
        assert_eq!(s.lines, 3);
        assert!((s.paint_p95_ms_median - 2.1).abs() < 1e-9);
        assert_eq!(s.input_p95_ms_median, Some(38.0));
        assert!((s.drawn_mpx_per_frame - 0.25).abs() < 1e-9);
        assert!((s.presented_mpx_per_frame - 0.3).abs() < 1e-9);
        // (150 × 1.2 + 150 × 1.1 + 100 × 1.0) / 400 frames.
        assert!((s.paint_ms_mean - 1.1125).abs() < 1e-9);
        assert_eq!(s.shifted_mpx_per_frame, None);
    }

    #[test]
    fn lines_without_latency_still_parse() {
        // A real run's lines, as stamped (UTC), and its scroll phase moved onto that clock.
        let phases = Phases {
            scroll_start: utc("2026-12-04T18:29:04.145Z"),
            scroll_end: utc("2026-12-04T18:29:24.145Z"),
            idle_end: utc("2026-12-04T18:29:34.145Z"),
        };
        let s = parse(include_str!("../tests/data/painter-no-latency.log"), &phases).unwrap();
        assert_eq!(s.input_p95_ms_median, None);
        // The warm-up line (stamped 37 ms after scrolling starts, p95 20.1 ms) and the line that
        // ends 71 ms after it stops are out: the 09, 14 and 19 s lines, p95 2.3, 2.0 and 2.1 ms.
        assert_eq!(s.lines, 3);
        assert!((s.paint_p95_ms_median - 2.1).abs() < 1e-9);
        assert!((s.paint_ms_mean - (1.3 + 1.2 + 1.2) / 3.0).abs() < 1e-9);
    }

    #[test]
    fn a_line_counts_only_when_its_whole_period_is_in_the_phase() {
        let line = |stamp: &str| {
            format!(
                "{stamp} DEBUG [main] diagnostics: software painter: 10 frames (0 unchanged), 1.0 ms each, p95 2.0 ms, 1.0 Mpx drawn, 1.0 Mpx presented\n"
            )
        };
        // Periods 05..10 and 20..25 lie inside 05..25, at both edges.
        let edges = line("2026-12-04T10:00:10.000Z") + &line("2026-12-04T10:00:25.000Z");
        assert_eq!(parse(&edges, &phases_fixture()).unwrap().lines, 2);
        // 04.999..09.999 starts before the phase; 20.001..25.001 ends after it.
        let outside = line("2026-12-04T10:00:09.999Z") + &line("2026-12-04T10:00:25.001Z");
        assert_eq!(parse(&outside, &phases_fixture()), None);
        // A report that came late after a pause covers the time since the line before: 03..12
        // holds warm-up time, though its last five seconds lie inside.
        let late = line("2026-12-04T10:00:03.000Z") + &line("2026-12-04T10:00:12.000Z");
        assert_eq!(parse(&late, &phases_fixture()), None);
    }

    #[test]
    fn sums_beyond_a_float_give_nothing() {
        let huge = format!(
            "2026-12-04T10:00:10.000Z software painter: 10 frames (0 unchanged), 1.0 ms each, p95 2.0 ms, {0} Mpx drawn, 1.0 Mpx presented\n\
             2026-12-04T10:00:15.000Z software painter: 10 frames (0 unchanged), 1.0 ms each, p95 2.0 ms, {0} Mpx drawn, 1.0 Mpx presented\n",
            "9".repeat(308)
        );
        assert_eq!(parse(&huge, &phases_fixture()), None);
    }

    #[test]
    fn the_shifted_part_counts_even_at_zero() {
        let log = "2026-12-04T10:00:10.000Z DEBUG [main] diagnostics: software painter: 100 frames (0 unchanged), 1.0 ms each, p95 2.0 ms, 10.0 Mpx drawn, 20.0 Mpx presented, input to present p95 30.0 ms, 50.0 Mpx shifted\r\n\
                   2026-12-04T10:00:15.000Z DEBUG [main] diagnostics: software painter: 100 frames (0 unchanged), 1.0 ms each, p95 2.0 ms, 10.0 Mpx drawn, 20.0 Mpx presented, input to present p95 30.0 ms, 0.0 Mpx shifted\r\n";
        let s = parse(log, &phases_fixture()).unwrap();
        assert_eq!(s.shifted_mpx_per_frame, Some(0.25));
        assert_eq!(s.input_p95_ms_median, Some(30.0));
    }

    #[test]
    fn no_painter_line_in_the_phase_or_a_bad_line_gives_nothing() {
        assert_eq!(parse("", &phases_fixture()), None);
        let outside = "2026-12-04T10:00:30.000Z DEBUG [main] diagnostics: software painter: 2 frames (2 unchanged), 0.0 ms each, p95 0.1 ms, 0.0 Mpx drawn, 0.0 Mpx presented";
        assert_eq!(parse(outside, &phases_fixture()), None);
        for bad in [
            "2026-12-04T10:00:10.000Z software painter: x frames (0 unchanged), 1.0 ms each, p95 2.0 ms, 1.0 Mpx drawn, 1.0 Mpx presented",
            "2026-12-04T10:00:10.000Z software painter: 10 frames (0 unchanged), -1.0 ms each, p95 2.0 ms, 1.0 Mpx drawn, 1.0 Mpx presented",
            "2026-12-04T10:00:10.000Z software painter: 10 frames (0 unchanged), NaN ms each, p95 2.0 ms, 1.0 Mpx drawn, 1.0 Mpx presented",
            "2026-12-04T10:00:10.000Z software painter: 10 frames (0 unchanged), 1.0 ms each, p95 2.0 ms",
            "12/04/2026 10:00:10 software painter: 10 frames (0 unchanged), 1.0 ms each, p95 2.0 ms, 1.0 Mpx drawn, 1.0 Mpx presented",
            "2026-12-04T10:00:10.000Z software painter: 10 frames (0 unchanged), 1.0 ms each, p95 2.0 ms, 1.0 Mpx drawn, 1.0 Mpx presented, input to present p95 x ms",
        ] {
            assert_eq!(parse(bad, &phases_fixture()), None, "{bad}");
        }
        // A line with no frames gives 0 per frame, not NaN.
        let empty = "2026-12-04T10:00:10.000Z software painter: 0 frames (0 unchanged), 0.0 ms each, p95 0.0 ms, 1.0 Mpx drawn, 1.0 Mpx presented";
        assert_eq!(parse(empty, &phases_fixture()).unwrap().drawn_mpx_per_frame, 0.0);
    }

    #[test]
    fn local_phases_move_to_utc_by_typeperfs_bias() {
        assert_eq!(
            typeperf_bias("\"(PDH-CSV 4.0) (W. Europe Standard Time)(-60)\",\"\\\\H\\Process(x)\\ID Process\""),
            Some(TimeDelta::minutes(-60))
        );
        assert_eq!(typeperf_bias("\"(PDH-CSV 4.0) (UTC)(0)\""), Some(TimeDelta::zero()));
        assert_eq!(typeperf_bias("\"(PDH-CSV 4.0) (Pacific Standard Time)(480)\""), Some(TimeDelta::hours(8)));
        assert_eq!(typeperf_bias("\"(PDH-CSV 4.0)\""), None);
        assert_eq!(typeperf_bias("\"(PDH-CSV 4.0) (X)(99999)\""), None);
        // The smallest i64 has no absolute value: refused, not an overflow.
        assert_eq!(typeperf_bias("\"(PDH-CSV 4.0) (X)(-9223372036854775808)\""), None);
        assert_eq!(typeperf_bias(""), None);
        // A real run: phases at 19:29 local, painter lines at 18:29Z.
        let local = Phases {
            scroll_start: utc("2026-12-04T19:29:04.145Z"),
            scroll_end: utc("2026-12-04T19:29:24.145Z"),
            idle_end: utc("2026-12-04T19:29:34.145Z"),
        };
        let moved = phases_in_utc(&local, "\"(PDH-CSV 4.0) (W. Europe Standard Time)(-60)\"").unwrap();
        assert_eq!(moved.scroll_start, utc("2026-12-04T18:29:04.145Z"));
        assert_eq!(moved.idle_end, utc("2026-12-04T18:29:34.145Z"));
        assert_eq!(phases_in_utc(&local, "no header"), None);
    }
}
