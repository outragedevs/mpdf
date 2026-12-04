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

/// Least share of a phase's seconds that must have a counter sample: typeperf samples once a
/// second, and a run copied before typeperf finished, or a cut-off file, falls short.
pub const MIN_PHASE_COVERAGE: f64 = 0.8;

/// Why `rows` (one counter, a value per sample) do not cover the phase from `start` to `end`, if
/// they don't: a median of a few values would pass the repeatability gate without measuring the
/// run. Only rows with a value count.
fn uncovered(samples: &Samples, rows: &[Option<f64>], (start, end): (NaiveDateTime, NaiveDateTime), label: &str) -> Option<String> {
    let seconds = (end - start).num_milliseconds() as f64 / 1000.0;
    let have = samples.times.iter().zip(rows).filter(|(t, v)| start <= **t && **t < end && v.is_some_and(f64::is_finite)).count();
    let need = (seconds * MIN_PHASE_COVERAGE).ceil();
    ((have as f64) < need).then(|| format!("{label} has {have} values in the {seconds:.0} s phase; at least {need:.0} needed"))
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

/// One reading of the app's GDI and USER objects (`GetGuiResources`), a row of `gdi.csv`; a
/// count that could not be read is `None` (a blank cell), never 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GdiSample {
    pub time: NaiveDateTime,
    pub gdi: Option<u32>,
    pub user: Option<u32>,
}

/// The header of `gdi.csv`; each row is a time in [`TIME_FORMAT`] and the two counts, blank
/// when a reading failed.
pub const GDI_CSV_HEADER: &str = "time,gdi,user";

/// Parses `gdi.csv`. A row that does not read is an error naming its line.
pub fn parse_gdi_csv(text: &str) -> Result<Vec<GdiSample>, String> {
    let count = |cell: &str| match cell.trim() {
        "" => Ok(None),
        n => n.parse().map(Some).map_err(|_| ()),
    };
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
                gdi: count(gdi).map_err(|()| bad())?,
                user: count(user).map_err(|()| bad())?,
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

/// What the agent recorded about the measured session, which ties counters to it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Session {
    /// The session's own dwm.exe.
    pub dwm_pid: Option<u32>,
    /// The session's window station name (`RDP-Tcp#1`); its RemoteFX counters are the instance
    /// of the same name with a space for the `#` (`RDP-Tcp 1`).
    pub name: Option<String>,
    /// The app's processes in the session (`pids.json`). Without them the app's counters are
    /// picked by process name, which also counts the same app in another session.
    pub app_pids: Option<Vec<u32>>,
}

impl Session {
    /// The RemoteFX Graphics instance of this session.
    fn remotefx_instance(&self) -> Option<String> {
        self.name.as_ref().map(|n| n.replace('#', " "))
    }
}

/// Works out a run's numbers from its counters, phases and GDI readings.
pub fn summarize(samples: &Samples, phases: &Phases, process_names: &[String], session: &Session, gdi: &[GdiSample]) -> RunSummary {
    let mut missing = Vec::new();
    if session.app_pids.is_none() {
        missing.push("app_pids (pids.json): the app's counters are picked by process name".into());
    }
    let app_label = process_label(process_names);
    // A Process counter of the app, row by row: by the recorded pids (each row's `ID Process`
    // decides, since Windows renumbers `name#N` instances when processes come and go), else by
    // process name.
    let app_rows = |counter: &str, missing: &mut Vec<String>| match &session.app_pids {
        Some(pids) => per_row_by_pid(samples, counter, pids, &app_label, missing),
        None => {
            let by_name = |p: &CounterPath<'_>| p.instance.is_some_and(|i| process_matches(i, process_names));
            per_row_sum(samples, names::PROCESS, counter, &by_name, &app_label, missing)
        }
    };
    let app_cpu = app_rows(names::PROCESSOR_TIME, &mut missing);
    // The metrics the summary is judged by must have values through their phase.
    let mut short = Vec::new();
    if app_cpu.is_none() {
        short.push(format!("{app_label} CPU has no values"));
    }
    if let Some(rows) = &app_cpu {
        let label = format!("{app_label} CPU");
        short.extend(uncovered(samples, rows, (phases.scroll_start, phases.scroll_end), &format!("{label} while scrolling")));
        short.extend(uncovered(samples, rows, (phases.scroll_end, phases.idle_end), &format!("{label} while idle")));
    }
    let scroll_cpu_core_pct = app_cpu.as_ref().and_then(|rows| median_in(samples, rows, |t| phases.scroll(t)));
    let idle_cpu_core_pct = app_cpu.as_ref().and_then(|rows| median_in(samples, rows, |t| phases.idle(t)));

    let mstsc = |p: &CounterPath<'_>| p.instance.is_some_and(|i| base_name(i).eq_ignore_ascii_case(names::MSTSC));
    let client_cpu_core_pct = per_row_sum(samples, names::PROCESS, names::PROCESSOR_TIME, &mstsc, names::MSTSC, &mut missing)
        .and_then(|rows| median_in(samples, &rows, |t| phases.scroll(t)));

    let dwm_cpu_core_pct = match session.dwm_pid {
        None => {
            missing.push("session_dwm_pid (tags.json)".into());
            None
        }
        Some(pid) => per_row_by_pid(samples, names::PROCESSOR_TIME, &[pid], &format!("dwm, pid {pid}"), &mut missing)
            .and_then(|rows| median_in(samples, &rows, |t| phases.scroll(t))),
    };

    let (output_fps, skipped_server_fps, encoding_ms) = match session.remotefx_instance() {
        Some(instance) => remotefx(samples, phases, &instance, &mut missing, &mut short),
        None => {
            missing.push("session name (tags.json): the session's RemoteFX instance is unknown".into());
            short.push("the session's frame rate and encoding time are unknown (no session name)".into());
            (None, None, None)
        }
    };

    let input_delay_p95_ms = {
        let delay_app = |p: &CounterPath<'_>| {
            p.instance.is_some_and(|i| match &session.app_pids {
                Some(pids) => input_delay_pid(i).is_some_and(|pid| pids.contains(&pid)),
                None => input_delay_matches(i, process_names),
            })
        };
        per_row(samples, names::INPUT_DELAY_PER_PROCESS, names::MAX_INPUT_DELAY, &delay_app, &app_label, &mut missing, f64::max).and_then(|rows| {
            let values: Vec<f64> = in_phase(samples, &rows, |t| phases.scroll(t));
            p95(&values)
        })
    };

    let handles = app_rows(names::HANDLE_COUNT, &mut missing);
    let (handles_first, handles_last) = match handles {
        Some(rows) => {
            let values = in_phase(samples, &rows, |t| phases.measured(t));
            (values.first().copied(), values.last().copied())
        }
        None => (None, None),
    };

    let measured_gdi: Vec<f64> = gdi.iter().filter(|g| phases.measured(g.time)).filter_map(|g| g.gdi.map(f64::from)).collect();
    if measured_gdi.is_empty() {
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
        invalid: (!short.is_empty()).then(|| short.join("; ")),
    }
}

/// The three RemoteFX metrics of the measured session's instance; one the file lacks is `None`
/// and named in `missing`. Other sessions on the server never count.
fn remotefx(
    samples: &Samples,
    phases: &Phases,
    instance: &str,
    missing: &mut Vec<String>,
    short: &mut Vec<String>,
) -> (Option<f64>, Option<f64>, Option<f64>) {
    let mut metric = |counter: &str| {
        let column = samples.columns.iter().find(|c| {
            // `qwinsta` writes `rdp-tcp#1`, the counter `RDP-Tcp 1`.
            split_path(&c.path).is_some_and(|p| {
                p.object == names::REMOTEFX_GRAPHICS && p.instance.is_some_and(|i| i.eq_ignore_ascii_case(instance)) && p.counter == counter
            })
        });
        match column {
            Some(c) => {
                if counter != names::SKIPPED_SERVER_FPS {
                    short.extend(uncovered(samples, &c.values, (phases.scroll_start, phases.scroll_end), &format!("{counter} while scrolling")));
                }
                median_in(samples, &c.values, |t| phases.scroll(t))
            }
            None => {
                if counter != names::SKIPPED_SERVER_FPS {
                    short.push(format!("{counter} has no values"));
                }
                missing.push(format!("\\{}({instance})\\{counter}", names::REMOTEFX_GRAPHICS));
                None
            }
        }
    };
    (metric(names::OUTPUT_FPS), metric(names::SKIPPED_SERVER_FPS), metric(names::ENCODING_TIME))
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

/// The pid in a User Input Delay per Process instance like `1:4242 <mpdf.exe>`.
fn input_delay_pid(instance: &str) -> Option<u32> {
    let (_, rest) = instance.split_once(':')?;
    rest.split_whitespace().next()?.parse().ok()
}

fn process_label(process_names: &[String]) -> String {
    if process_names.is_empty() { "<no process names in job.json>".into() } else { process_names.join("|") }
}

/// The sum of `\\Process(*)\\counter` over the instances whose `ID Process` in the same row is
/// one of `pids`; a row with none stays `None`. With no such instance in any row, notes the
/// counter as missing and returns `None`.
fn per_row_by_pid(samples: &Samples, counter: &str, pids: &[u32], label: &str, missing: &mut Vec<String>) -> Option<Vec<Option<f64>>> {
    let column = |instance: &str, wanted: &str| {
        samples
            .columns
            .iter()
            .find(|c| split_path(&c.path).is_some_and(|p| p.object == names::PROCESS && p.instance == Some(instance) && p.counter == wanted))
    };
    // Each instance's values with its `ID Process` values.
    type Pair<'a> = (&'a [Option<f64>], &'a [Option<f64>]);
    let pairs: Vec<Pair<'_>> = samples
        .columns
        .iter()
        .filter_map(|c| {
            let p = split_path(&c.path)?;
            if p.object != names::PROCESS || p.counter != counter {
                return None;
            }
            let ids = column(p.instance?, names::ID_PROCESS)?;
            Some((c.values.as_slice(), ids.values.as_slice()))
        })
        .collect();
    let ours = |id: Option<f64>| id.is_some_and(|id| pids.iter().any(|pid| id == f64::from(*pid)));
    let rows: Vec<Option<f64>> = (0..samples.times.len())
        .map(|row| {
            pairs
                .iter()
                .filter(|(_, ids)| ours(ids.get(row).copied().flatten()))
                .filter_map(|(values, _)| values.get(row).copied().flatten())
                .reduce(|a, b| a + b)
        })
        .collect();
    if rows.iter().all(Option::is_none) {
        missing.push(format!("\\{}({label})\\{counter}", names::PROCESS));
        return None;
    }
    Some(rows)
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
    fn each_judged_metric_must_cover_its_phase() {
        // As `qwinsta` writes it; the counter instance is `RDP-Tcp 0`.
        let session = Session { name: Some("rdp-tcp#0".into()), ..Session::default() };
        let fps = "\\RemoteFX Graphics(RDP-Tcp 0)\\Output Frames/Second";
        let enc = "\\RemoteFX Graphics(RDP-Tcp 0)\\Average Encoding Time";
        let full = summarize(
            &samples(&[("\\Process(mpdf)\\% Processor Time", &|_| Some(10.0)), (fps, &|_| Some(30.0)), (enc, &|_| Some(4.0))]),
            &phases(),
            &["mpdf".into()],
            &session,
            &[],
        );
        assert_eq!(full.invalid, None);
        assert_eq!(full.output_fps, Some(30.0));
        // Every row is there, but the frame rate has a value in one of the four scroll seconds.
        let sparse = summarize(
            &samples(&[("\\Process(mpdf)\\% Processor Time", &|_| Some(10.0)), (fps, &|s| (s == 2).then_some(30.0)), (enc, &|_| Some(4.0))]),
            &phases(),
            &["mpdf".into()],
            &session,
            &[],
        );
        assert!(sparse.invalid.unwrap().contains("Output Frames/Second while scrolling has 1 values"));
        // The app's CPU stops after the scroll (the app is gone while idle).
        let gone = summarize(
            &samples(&[("\\Process(mpdf)\\% Processor Time", &|s| (s < 6).then_some(10.0)), (fps, &|_| Some(30.0)), (enc, &|_| Some(4.0))]),
            &phases(),
            &["mpdf".into()],
            &session,
            &[],
        );
        assert!(gone.invalid.unwrap().contains("while idle"));
    }

    #[test]
    fn a_missing_counter_is_reported_missing_not_zero() {
        let session = Session { name: Some("RDP-Tcp#0".into()), ..Session::default() };
        let s = summarize(&samples_without_input_delay(), &phases(), &["mpdf".into()], &session, &[]);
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
            &Session::default(),
            &[],
        );
        assert_eq!(s.scroll_cpu_core_pct, Some(95.0));
        assert!(s.missing.iter().any(|m| m.contains("pids.json")), "{:?}", s.missing);
        assert_eq!(s.idle_cpu_core_pct, Some(0.0));
    }

    #[test]
    fn dwm_remotefx_input_delay_handles_and_gdi_come_from_their_own_counters() {
        let gdi: Vec<GdiSample> = (0..10).map(|s| GdiSample { time: at(s), gdi: Some(100 + s), user: Some(5) }).collect();
        let s = summarize(
            &samples(&[
                ("\\Process(dwm)\\ID Process", &|_| Some(700.0)),
                ("\\Process(dwm#1)\\ID Process", &|_| Some(900.0)),
                ("\\Process(dwm)\\% Processor Time", &|_| Some(1.0)),
                ("\\Process(dwm#1)\\% Processor Time", &scrolling(12.0)),
                ("\\Process(mstsc)\\% Processor Time", &scrolling(4.0)),
                ("\\Process(mpdf)\\Handle Count", &|s| Some(f64::from(300 + s))),
                // Another session, busier than the measured one: it never counts.
                ("\\RemoteFX Graphics(RDP-Tcp 0)\\Output Frames/Second", &scrolling(40.0)),
                ("\\RemoteFX Graphics(RDP-Tcp 1)\\Output Frames/Second", &scrolling(28.0)),
                ("\\RemoteFX Graphics(RDP-Tcp 1)\\Frames Skipped/Second - Insufficient Server Resources", &scrolling(3.0)),
                ("\\RemoteFX Graphics(RDP-Tcp 1)\\Average Encoding Time", &scrolling(6.5)),
                ("\\User Input Delay per Process(2:4242 <mpdf.exe>)\\Max Input Delay", &|s| Some(f64::from(s * 10))),
                ("\\User Input Delay per Process(2:4243 <explorer.exe>)\\Max Input Delay", &|_| Some(999.0)),
            ]),
            &phases(),
            &["mpdf".into()],
            &Session { dwm_pid: Some(900), name: Some("RDP-Tcp#1".into()), app_pids: None },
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
    fn recorded_pids_pick_the_app_and_leave_the_same_app_in_another_session_out() {
        let session = Session { app_pids: Some(vec![4242, 4250]), name: Some("RDP-Tcp#1".into()), ..Session::default() };
        let s = summarize(
            &samples(&[
                ("\\Process(mpdf)\\ID Process", &|_| Some(4242.0)),
                ("\\Process(mpdf#1)\\ID Process", &|_| Some(5555.0)),
                // Windows hands the instance name to another process at second 4.
                ("\\Process(helper)\\ID Process", &|s| Some(if s < 4 { 4250.0 } else { 7777.0 })),
                ("\\Process(mpdf)\\% Processor Time", &scrolling(80.0)),
                ("\\Process(mpdf#1)\\% Processor Time", &scrolling(300.0)),
                ("\\Process(helper)\\% Processor Time", &scrolling(5.0)),
                ("\\User Input Delay per Process(2:4242 <mpdf.exe>)\\Max Input Delay", &|_| Some(30.0)),
                ("\\User Input Delay per Process(3:5555 <mpdf.exe>)\\Max Input Delay", &|_| Some(900.0)),
            ]),
            &phases(),
            &["mpdf".into()],
            &session,
            &[],
        );
        // Scroll rows 2..6: 85, 85, then 80, 80 once the helper's name belongs to another process.
        assert_eq!(s.scroll_cpu_core_pct, Some(82.5));
        assert_eq!(s.input_delay_p95_ms, Some(30.0));
        assert!(!s.missing.iter().any(|m| m.contains("pids.json")), "{:?}", s.missing);
        // Without a session name the RemoteFX metrics are not guessed from another session.
        let unnamed = summarize(&samples(&[]), &phases(), &["mpdf".into()], &Session::default(), &[]);
        assert_eq!(unnamed.output_fps, None);
        assert!(unnamed.missing.iter().any(|m| m.contains("session name")), "{:?}", unnamed.missing);
    }

    #[test]
    fn phases_and_gdi_files_read_and_reject_bad_input() {
        let phases_json = r#"{"scroll_start":"12/04/2026 14:00:02.000","scroll_end":"12/04/2026 14:00:06.000","idle_end":"12/04/2026 14:00:09.000"}"#;
        let p: Phases = serde_json::from_str(phases_json).unwrap();
        assert_eq!(p, phases());
        assert_eq!(serde_json::to_string(&p).unwrap(), phases_json);
        assert!(serde_json::from_str::<Phases>(r#"{"scroll_start":"now","scroll_end":"","idle_end":""}"#).is_err());

        let gdi = parse_gdi_csv("time,gdi,user\r\n12/04/2026 14:00:02.000,120,40\r\n").unwrap();
        assert_eq!(gdi, [GdiSample { time: at(2), gdi: Some(120), user: Some(40) }]);
        // A failed reading is blank, not zero.
        let failed = parse_gdi_csv("time,gdi,user\n12/04/2026 14:00:02.000,,\n").unwrap();
        assert_eq!(failed, [GdiSample { time: at(2), gdi: None, user: None }]);
        let session = Session::default();
        let s = summarize(&samples_without_input_delay(), &phases(), &["mpdf".into()], &session, &failed);
        assert_eq!(s.gdi_first, None);
        assert!(s.missing.iter().any(|m| m.contains("gdi.csv")));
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
