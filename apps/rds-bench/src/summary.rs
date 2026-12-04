//! One run's numbers: CPU, RemoteFX frames, input delay and GDI/handle counts over its phases.
//!
//! A metric whose counter is not in the file is `None`, never 0, and its counter path goes into
//! `missing`, so a broken recording cannot pass for an app that costs nothing.

use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};

use crate::counters::{CounterPath, Samples, TIME_FORMAT, names, split_path};

/// When the run's phases start and end, in local time like typeperf's rows. The agent writes it
/// as `phases.json`, each time in [`TIME_FORMAT`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Phases {
    #[serde(with = "local_time")]
    pub scroll_start: NaiveDateTime,
    #[serde(with = "local_time")]
    pub scroll_end: NaiveDateTime,
    #[serde(with = "local_time")]
    pub idle_end: NaiveDateTime,
}

impl Phases {
    fn scroll(&self, t: NaiveDateTime) -> bool {
        self.scroll_start <= t && t < self.scroll_end
    }

    fn idle(&self, t: NaiveDateTime) -> bool {
        self.scroll_end <= t && t < self.idle_end
    }

    /// The measured part of the run: scroll and idle, without the warm-up.
    fn measured(&self, t: NaiveDateTime) -> bool {
        self.scroll_start <= t && t < self.idle_end
    }
}

/// `NaiveDateTime` as a string in typeperf's format (the workspace's chrono has no serde).
mod local_time {
    use chrono::NaiveDateTime;
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::counters::TIME_FORMAT;

    pub fn serialize<S: Serializer>(time: &NaiveDateTime, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(&time.format(TIME_FORMAT))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<NaiveDateTime, D::Error> {
        let text = String::deserialize(d)?;
        NaiveDateTime::parse_from_str(&text, TIME_FORMAT)
            .map_err(|e| serde::de::Error::custom(format!("time `{text}` is not like `12/04/2026 14:03:01.123`: {e}")))
    }
}

/// One reading of the app's GDI and USER objects (`GetGuiResources`), a row of `gdi.csv`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GdiSample {
    pub time: NaiveDateTime,
    pub gdi: u32,
    pub user: u32,
}

/// The header of `gdi.csv`; each row is a time in [`TIME_FORMAT`] and the two counts.
pub const GDI_CSV_HEADER: &str = "time,gdi,user";

/// Parses `gdi.csv`. A row that does not read is an error naming its line.
pub fn parse_gdi_csv(text: &str) -> Result<Vec<GdiSample>, String> {
    let mut lines = text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty());
    match lines.next() {
        Some((_, header)) if header.trim() == GDI_CSV_HEADER => {}
        _ => return Err(format!("gdi.csv: the first line should be `{GDI_CSV_HEADER}`")),
    }
    lines
        .map(|(index, line)| {
            let bad = || format!("gdi.csv line {}: expected `time,gdi,user`, got `{line}`", index + 1);
            let mut cells = line.trim().split(',');
            let (Some(time), Some(gdi), Some(user), None) = (cells.next(), cells.next(), cells.next(), cells.next()) else {
                return Err(bad());
            };
            Ok(GdiSample {
                time: NaiveDateTime::parse_from_str(time.trim(), TIME_FORMAT).map_err(|_| bad())?,
                gdi: gdi.trim().parse().map_err(|_| bad())?,
                user: user.trim().parse().map_err(|_| bad())?,
            })
        })
        .collect()
}

/// One run's numbers. CPU is in percent of one core (100 = one core busy).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RunSummary {
    /// The app's processes during the scroll phase, median.
    pub scroll_cpu_core_pct: Option<f64>,
    /// The app's processes during the idle phase, median.
    pub idle_cpu_core_pct: Option<f64>,
    /// Frames the server sent per second during the scroll phase, median.
    pub output_fps: Option<f64>,
    /// Frames the server skipped for lack of its own resources, median over the scroll phase.
    pub skipped_server_fps: Option<f64>,
    /// RemoteFX average encoding time in milliseconds, median over the scroll phase.
    pub encoding_ms: Option<f64>,
    /// The session's dwm during the scroll phase, median.
    pub dwm_cpu_core_pct: Option<f64>,
    /// 95th percentile (nearest rank) of the app's per-process Max Input Delay over the scroll phase.
    pub input_delay_p95_ms: Option<f64>,
    /// GDI objects at the first and last reading of the measured part (scroll and idle).
    pub gdi_first: Option<f64>,
    pub gdi_last: Option<f64>,
    /// Handles of the app's processes at the first and last sample of the measured part.
    pub handles_first: Option<f64>,
    pub handles_last: Option<f64>,
    /// mstsc's CPU during the scroll phase, median; `None` when the client is not on the server.
    pub client_cpu_core_pct: Option<f64>,
    /// Counter paths (and other inputs) the run did not have.
    pub missing: Vec<String>,
    /// Why the run cannot be used (its `error.txt`, such as a window under the cursor that was
    /// not the app's); `None` for a run that finished.
    #[serde(default)]
    pub invalid: Option<String>,
}

/// Works out a run's numbers from its counters, phases and GDI readings.
pub fn summarize(samples: &Samples, phases: &Phases, process_names: &[String], session_dwm_pid: Option<u32>, gdi: &[GdiSample]) -> RunSummary {
    let mut missing = Vec::new();
    let app = |p: &CounterPath<'_>| p.instance.is_some_and(|i| process_matches(i, process_names));

    let cpu = |filter: &dyn Fn(&CounterPath<'_>) -> bool, label: &str, missing: &mut Vec<String>| {
        per_row_sum(samples, names::PROCESS, names::PROCESSOR_TIME, filter, label, missing)
    };
    let app_label = process_label(process_names);
    let app_cpu = cpu(&app, &app_label, &mut missing);
    let scroll_cpu_core_pct = app_cpu.as_ref().and_then(|rows| median_in(samples, rows, |t| phases.scroll(t)));
    let idle_cpu_core_pct = app_cpu.as_ref().and_then(|rows| median_in(samples, rows, |t| phases.idle(t)));

    let mstsc = |p: &CounterPath<'_>| p.instance.is_some_and(|i| base_name(i).eq_ignore_ascii_case(names::MSTSC));
    let client_cpu_core_pct = cpu(&mstsc, names::MSTSC, &mut missing).and_then(|rows| median_in(samples, &rows, |t| phases.scroll(t)));

    let dwm_cpu_core_pct = match session_dwm_pid {
        None => {
            missing.push("session_dwm_pid (tags.json)".into());
            None
        }
        Some(pid) => match instance_with_pid(samples, pid) {
            None => {
                missing.push(format!("\\{}(*)\\{} = {pid}", names::PROCESS, names::ID_PROCESS));
                None
            }
            Some(instance) => {
                let this = |p: &CounterPath<'_>| p.instance == Some(instance.as_str());
                cpu(&this, &instance, &mut missing).and_then(|rows| median_in(samples, &rows, |t| phases.scroll(t)))
            }
        },
    };

    let (output_fps, skipped_server_fps, encoding_ms) = remotefx(samples, phases, &mut missing);

    let input_delay_p95_ms = {
        let delay_app = |p: &CounterPath<'_>| p.instance.is_some_and(|i| input_delay_matches(i, process_names));
        per_row(samples, names::INPUT_DELAY_PER_PROCESS, names::MAX_INPUT_DELAY, &delay_app, &app_label, &mut missing, f64::max).and_then(|rows| {
            let values: Vec<f64> = in_phase(samples, &rows, |t| phases.scroll(t));
            p95(&values)
        })
    };

    let handles = per_row_sum(samples, names::PROCESS, names::HANDLE_COUNT, &app, &app_label, &mut missing);
    let (handles_first, handles_last) = match handles {
        Some(rows) => {
            let values = in_phase(samples, &rows, |t| phases.measured(t));
            (values.first().copied(), values.last().copied())
        }
        None => (None, None),
    };

    let measured_gdi: Vec<f64> = gdi.iter().filter(|g| phases.measured(g.time)).map(|g| f64::from(g.gdi)).collect();
    if gdi.is_empty() {
        missing.push("GetGuiResources (gdi.csv)".into());
    }

    RunSummary {
        scroll_cpu_core_pct,
        idle_cpu_core_pct,
        output_fps,
        skipped_server_fps,
        encoding_ms,
        dwm_cpu_core_pct,
        input_delay_p95_ms,
        gdi_first: measured_gdi.first().copied(),
        gdi_last: measured_gdi.last().copied(),
        handles_first,
        handles_last,
        client_cpu_core_pct,
        missing,
        invalid: None,
    }
}

/// The three RemoteFX metrics, from the one session instance that sent the most frames while
/// scrolling (other sessions on the server would otherwise mix in).
fn remotefx(samples: &Samples, phases: &Phases, missing: &mut Vec<String>) -> (Option<f64>, Option<f64>, Option<f64>) {
    let column = |instance: &str, counter: &str| {
        samples.columns.iter().find(|c| {
            split_path(&c.path).is_some_and(|p| p.object == names::REMOTEFX_GRAPHICS && p.instance == Some(instance) && p.counter == counter)
        })
    };
    let scroll_median = |values: &[Option<f64>]| median_in(samples, values, |t| phases.scroll(t));
    let mut best: Option<(&str, f64)> = None;
    for c in &samples.columns {
        let Some(p) = split_path(&c.path) else { continue };
        if p.object != names::REMOTEFX_GRAPHICS || p.counter != names::OUTPUT_FPS {
            continue;
        }
        let (Some(instance), Some(fps)) = (p.instance, scroll_median(&c.values)) else { continue };
        if best.is_none_or(|(_, b)| fps > b) {
            best = Some((instance, fps));
        }
    }
    let path = |counter: &str| format!("\\{}(*)\\{counter}", names::REMOTEFX_GRAPHICS);
    let Some((instance, fps)) = best else {
        let any = |counter: &str| {
            samples.columns.iter().any(|c| split_path(&c.path).is_some_and(|p| p.object == names::REMOTEFX_GRAPHICS && p.counter == counter))
        };
        for counter in [names::OUTPUT_FPS, names::SKIPPED_SERVER_FPS, names::ENCODING_TIME] {
            if !any(counter) {
                missing.push(path(counter));
            }
        }
        return (None, None, None);
    };
    let mut other = |counter: &str| match column(instance, counter) {
        Some(c) => scroll_median(&c.values),
        None => {
            missing.push(format!("\\{}({instance})\\{counter}", names::REMOTEFX_GRAPHICS));
            None
        }
    };
    (Some(fps), other(names::SKIPPED_SERVER_FPS), other(names::ENCODING_TIME))
}

/// A Process instance name without its `#N` suffix.
fn base_name(instance: &str) -> &str {
    instance.split_once('#').map_or(instance, |(base, _)| base)
}

fn process_matches(instance: &str, process_names: &[String]) -> bool {
    process_names.iter().any(|n| base_name(instance).eq_ignore_ascii_case(n))
}

/// User Input Delay per Process instances look like `1:4242 <mpdf.exe>`.
fn input_delay_matches(instance: &str, process_names: &[String]) -> bool {
    let image = instance.rsplit_once('<').and_then(|(_, rest)| rest.strip_suffix('>')).unwrap_or(instance);
    let image = image.len().checked_sub(4).and_then(|cut| {
        let (stem, ext) = (image.get(..cut)?, image.get(cut..)?);
        ext.eq_ignore_ascii_case(".exe").then_some(stem)
    });
    image.is_some_and(|stem| process_names.iter().any(|n| stem.eq_ignore_ascii_case(n)))
}

fn process_label(process_names: &[String]) -> String {
    if process_names.is_empty() { "<no process names in job.json>".into() } else { process_names.join("|") }
}

/// The Process instance whose `ID Process` is `pid` in any row.
fn instance_with_pid(samples: &Samples, pid: u32) -> Option<String> {
    samples.columns.iter().find_map(|c| {
        let p = split_path(&c.path)?;
        let hit = p.object == names::PROCESS && p.counter == names::ID_PROCESS && c.values.iter().flatten().any(|v| *v == f64::from(pid));
        hit.then(|| p.instance.map(str::to_owned)).flatten()
    })
}

fn per_row_sum(
    samples: &Samples,
    object: &str,
    counter: &str,
    filter: &dyn Fn(&CounterPath<'_>) -> bool,
    label: &str,
    missing: &mut Vec<String>,
) -> Option<Vec<Option<f64>>> {
    per_row(samples, object, counter, filter, label, missing, |a, b| a + b)
}

/// Combines the matching columns row by row; a row where none has a value stays `None`. With no
/// matching column at all, notes `\object(label)\counter` as missing and returns `None`.
fn per_row(
    samples: &Samples,
    object: &str,
    counter: &str,
    filter: &dyn Fn(&CounterPath<'_>) -> bool,
    label: &str,
    missing: &mut Vec<String>,
    combine: fn(f64, f64) -> f64,
) -> Option<Vec<Option<f64>>> {
    let matching: Vec<&[Option<f64>]> = samples
        .columns
        .iter()
        .filter(|c| split_path(&c.path).is_some_and(|p| p.object == object && p.counter == counter && filter(&p)))
        .map(|c| c.values.as_slice())
        .collect();
    if matching.is_empty() {
        missing.push(format!("\\{object}({label})\\{counter}"));
        return None;
    }
    let rows = (0..samples.times.len()).map(|row| matching.iter().filter_map(|values| values.get(row).copied().flatten()).reduce(combine)).collect();
    Some(rows)
}

/// The values of the rows whose time passes `keep`, in order.
fn in_phase(samples: &Samples, rows: &[Option<f64>], keep: impl Fn(NaiveDateTime) -> bool) -> Vec<f64> {
    samples.times.iter().zip(rows).filter(|(t, _)| keep(**t)).filter_map(|(_, v)| *v).collect()
}

fn median_in(samples: &Samples, rows: &[Option<f64>], keep: impl Fn(NaiveDateTime) -> bool) -> Option<f64> {
    median(&in_phase(samples, rows, keep))
}

/// The median; the mean of the middle two for an even count. `None` for no values.
pub fn median(values: &[f64]) -> Option<f64> {
    let mut sorted: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    sorted.sort_by(f64::total_cmp);
    let mid = sorted.len() / 2;
    match sorted.len() {
        0 => None,
        n if n % 2 == 1 => sorted.get(mid).copied(),
        _ => Some((sorted.get(mid.checked_sub(1)?)? + sorted.get(mid)?) / 2.0),
    }
}

/// The 95th percentile, nearest rank. `None` for no values.
fn p95(values: &[f64]) -> Option<f64> {
    let mut sorted: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    sorted.sort_by(f64::total_cmp);
    // Rank ceil(0.95 n), 1-based; integer arithmetic avoids float rounding.
    let rank = (sorted.len() * 95).div_ceil(100);
    sorted.get(rank.checked_sub(1)?).copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::counters::Column;

    fn at(second: u32) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(&format!("12/04/2026 14:00:{second:02}.000"), TIME_FORMAT).unwrap()
    }

    /// Scroll is seconds 2..6, idle 6..9.
    fn phases() -> Phases {
        Phases { scroll_start: at(2), scroll_end: at(6), idle_end: at(9) }
    }

    /// A counter path and its value at each second.
    type Series<'a> = (&'a str, &'a dyn Fn(u32) -> Option<f64>);

    fn samples(columns: &[Series<'_>]) -> Samples {
        let seconds: Vec<u32> = (0..10).collect();
        Samples {
            times: seconds.iter().map(|s| at(*s)).collect(),
            columns: columns.iter().map(|(path, f)| Column { path: (*path).to_owned(), values: seconds.iter().map(|s| f(*s)).collect() }).collect(),
        }
    }

    fn samples_without_input_delay() -> Samples {
        samples(&[("\\Process(mpdf)\\% Processor Time", &|_| Some(10.0))])
    }

    fn scrolling(value: f64) -> impl Fn(u32) -> Option<f64> {
        move |s| Some(if (2..6).contains(&s) { value } else { 0.0 })
    }

    #[test]
    fn a_missing_counter_is_reported_missing_not_zero() {
        let s = summarize(&samples_without_input_delay(), &phases(), &["mpdf".into()], None, &[]);
        assert_eq!(s.input_delay_p95_ms, None);
        assert!(s.missing.iter().any(|m| m.contains("User Input Delay per Process")));
        assert_eq!(s.output_fps, None);
        assert_eq!(s.gdi_first, None);
        assert!(s.missing.iter().any(|m| m.contains("Output Frames/Second")));
        assert_eq!(s.scroll_cpu_core_pct, Some(10.0));
    }

    #[test]
    fn scroll_cpu_sums_instances_of_the_named_processes_over_the_scroll_phase() {
        let s = summarize(
            &samples(&[
                ("\\Process(mpdf)\\% Processor Time", &scrolling(80.0)),
                ("\\Process(mpdf#1)\\% Processor Time", &scrolling(15.0)),
                ("\\Process(AcroRd32)\\% Processor Time", &|_| Some(50.0)),
                ("\\Process(mpdfx)\\% Processor Time", &|_| Some(50.0)),
            ]),
            &phases(),
            &["mpdf".into()],
            None,
            &[],
        );
        assert_eq!(s.scroll_cpu_core_pct, Some(95.0));
        assert_eq!(s.idle_cpu_core_pct, Some(0.0));
    }

    #[test]
    fn dwm_remotefx_input_delay_handles_and_gdi_come_from_their_own_counters() {
        let gdi: Vec<GdiSample> = (0..10).map(|s| GdiSample { time: at(s), gdi: 100 + s, user: 5 }).collect();
        let s = summarize(
            &samples(&[
                ("\\Process(dwm)\\ID Process", &|_| Some(700.0)),
                ("\\Process(dwm#1)\\ID Process", &|_| Some(900.0)),
                ("\\Process(dwm)\\% Processor Time", &|_| Some(1.0)),
                ("\\Process(dwm#1)\\% Processor Time", &scrolling(12.0)),
                ("\\Process(mstsc)\\% Processor Time", &scrolling(4.0)),
                ("\\Process(mpdf)\\Handle Count", &|s| Some(f64::from(300 + s))),
                ("\\RemoteFX Graphics(RDP-Tcp 0)\\Output Frames/Second", &scrolling(2.0)),
                ("\\RemoteFX Graphics(RDP-Tcp 1)\\Output Frames/Second", &scrolling(28.0)),
                ("\\RemoteFX Graphics(RDP-Tcp 1)\\Frames Skipped/Second - Insufficient Server Resources", &scrolling(3.0)),
                ("\\RemoteFX Graphics(RDP-Tcp 1)\\Average Encoding Time", &scrolling(6.5)),
                ("\\User Input Delay per Process(2:4242 <mpdf.exe>)\\Max Input Delay", &|s| Some(f64::from(s * 10))),
                ("\\User Input Delay per Process(2:4243 <explorer.exe>)\\Max Input Delay", &|_| Some(999.0)),
            ]),
            &phases(),
            &["mpdf".into()],
            Some(900),
            &gdi,
        );
        assert_eq!(s.dwm_cpu_core_pct, Some(12.0));
        assert_eq!(s.client_cpu_core_pct, Some(4.0));
        assert_eq!((s.output_fps, s.skipped_server_fps, s.encoding_ms), (Some(28.0), Some(3.0), Some(6.5)));
        // Scroll rows are seconds 2..6: 20, 30, 40, 50 -> nearest-rank p95 is 50.
        assert_eq!(s.input_delay_p95_ms, Some(50.0));
        assert_eq!((s.handles_first, s.handles_last), (Some(302.0), Some(308.0)));
        assert_eq!((s.gdi_first, s.gdi_last), (Some(102.0), Some(108.0)));
        assert!(s.missing.iter().any(|m| m.contains("% Processor Time")), "mpdf has no CPU column: {:?}", s.missing);
        assert!(!s.missing.iter().any(|m| m.contains("RemoteFX") || m.contains("Input Delay")), "{:?}", s.missing);
    }

    #[test]
    fn phases_and_gdi_files_read_and_reject_bad_input() {
        let phases_json = r#"{"scroll_start":"12/04/2026 14:00:02.000","scroll_end":"12/04/2026 14:00:06.000","idle_end":"12/04/2026 14:00:09.000"}"#;
        let p: Phases = serde_json::from_str(phases_json).unwrap();
        assert_eq!(p, phases());
        assert_eq!(serde_json::to_string(&p).unwrap(), phases_json);
        assert!(serde_json::from_str::<Phases>(r#"{"scroll_start":"now","scroll_end":"","idle_end":""}"#).is_err());

        let gdi = parse_gdi_csv("time,gdi,user\r\n12/04/2026 14:00:02.000,120,40\r\n").unwrap();
        assert_eq!(gdi, [GdiSample { time: at(2), gdi: 120, user: 40 }]);
        assert!(parse_gdi_csv("").is_err());
        assert!(parse_gdi_csv("time,gdi,user\n12/04/2026 14:00:02.000,-1,40").unwrap_err().contains("line 2"));
    }

    #[test]
    fn median_and_p95_handle_small_and_empty_inputs() {
        assert_eq!(median(&[]), None);
        assert_eq!(median(&[3.0, 1.0]), Some(2.0));
        assert_eq!(median(&[3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(p95(&[]), None);
        assert_eq!(p95(&[7.0]), Some(7.0));
        assert_eq!(p95(&(1..=100).map(f64::from).collect::<Vec<_>>()), Some(95.0));
    }
}
