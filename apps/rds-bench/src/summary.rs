//! One run's numbers: CPU, RemoteFX frames, input delay and GDI/handle counts over its phases.
//!
//! A metric whose counter is not in the file is `None`, never 0, and its counter path goes into
//! `missing`, so a broken recording cannot pass for an app that costs nothing.

use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};

use crate::counters::{Samples, TIME_FORMAT, names, split_path};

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
fn uncovered(samples: &Samples, rows: &[Option<f64>], phase: (NaiveDateTime, NaiveDateTime), label: &str) -> Option<String> {
    // A negative frame rate, time or CPU is not a reading.
    let valued = samples.times.iter().zip(rows).filter(|(_, v)| v.is_some_and(|v| v.is_finite() && v >= 0.0)).map(|(t, _)| *t);
    uncovered_times(valued, phase, label)
}

/// [`uncovered`] for the times that have a value.
fn uncovered_times(times: impl Iterator<Item = NaiveDateTime>, (start, end): (NaiveDateTime, NaiveDateTime), label: &str) -> Option<String> {
    let seconds = (end - start).num_milliseconds() as f64 / 1000.0;
    let have = times.filter(|t| start <= *t && *t < end).count();
    let need = (seconds * MIN_PHASE_COVERAGE).ceil();
    ((have as f64) < need).then(|| format!("{label} has {have} values in the {seconds:.0} s phase; at least {need:.0} needed"))
}

/// Why the CPU intervals inside a phase are too few: the time they cover, short of
/// [`MIN_PHASE_COVERAGE`] of the phase less one reading interval (the part before the phase's
/// first reading and after its last, which no interval wholly inside it can cover). `None` when
/// they cover enough.
fn uncovered_intervals(intervals: &[(NaiveDateTime, NaiveDateTime)], (start, end): (NaiveDateTime, NaiveDateTime), label: &str) -> Option<String> {
    let seconds = (end - start).num_milliseconds() as f64 / 1000.0;
    // A fold from 0.0: an empty `sum` of floats is -0.0.
    let have = intervals.iter().map(|(from, to)| (*to - *from).num_milliseconds() as f64 / 1000.0).fold(0.0, |a, b| a + b);
    let need = (seconds * MIN_PHASE_COVERAGE - JOB_INTERVAL_S).max(0.0);
    (have < need).then(|| format!("{label} covers {have:.1} s of the {seconds:.0} s phase; at least {need:.1} s needed"))
}

/// The agent reads the job once a second (`job.csv`).
const JOB_INTERVAL_S: f64 = 1.0;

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

/// One reading of the run's job (every process the agent started for it and every process they
/// started), a row of `job.csv`: the CPU time the job's processes have used so far, ended ones
/// included, the processes in it, and their GDI and USER objects (`GetGuiResources`) summed. A
/// value that could not be read is `None` (a blank cell), never 0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobSample {
    pub time: NaiveDateTime,
    /// User and kernel time of the job, in milliseconds since it was created.
    pub cpu_ms: Option<u64>,
    pub gdi: Option<u32>,
    pub user: Option<u32>,
    /// The job's processes at this reading.
    pub pids: Vec<u32>,
}

/// The header of `job.csv`; each row is a time in [`TIME_FORMAT`], the job's CPU milliseconds,
/// the GDI and USER counts (blank when a reading failed) and the pids, separated by spaces.
pub const JOB_CSV_HEADER: &str = "time,cpu_ms,gdi,user,pids";

/// How far before its first and after its last reading in `job.csv` a process counts as the
/// job's in typeperf's rows: the job is read once a second, and typeperf samples on its own
/// second.
const MEMBER_SLACK_MS: i64 = 1_500;

/// Parses `job.csv`. A row that does not read is an error naming its line.
pub fn parse_job_csv(text: &str) -> Result<Vec<JobSample>, String> {
    fn count<T: std::str::FromStr>(cell: &str) -> Result<Option<T>, ()> {
        match cell.trim() {
            "" => Ok(None),
            n => n.parse().map(Some).map_err(|_| ()),
        }
    }
    let mut lines = text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty());
    match lines.next() {
        Some((_, header)) if header.trim() == JOB_CSV_HEADER => {}
        _ => return Err(format!("job.csv: the first line should be `{JOB_CSV_HEADER}`")),
    }
    lines
        .map(|(index, line)| {
            let bad = || format!("job.csv line {}: expected `{JOB_CSV_HEADER}`, got `{line}`", index + 1);
            let mut cells = line.trim().split(',');
            let (Some(time), Some(cpu), Some(gdi), Some(user), Some(pids), None) =
                (cells.next(), cells.next(), cells.next(), cells.next(), cells.next(), cells.next())
            else {
                return Err(bad());
            };
            Ok(JobSample {
                time: NaiveDateTime::parse_from_str(time.trim(), TIME_FORMAT).map_err(|_| bad())?,
                cpu_ms: count(cpu).map_err(|()| bad())?,
                gdi: count(gdi).map_err(|()| bad())?,
                user: count(user).map_err(|()| bad())?,
                pids: pids.split_whitespace().map(str::parse).collect::<Result<_, _>>().map_err(|_| bad())?,
            })
        })
        .collect()
}

/// The app's processes: each pid of the job with the first and last reading that listed it.
/// typeperf rows count for a pid only around that span, so a pid Windows gives to another
/// process after the app's ended is not counted for the app.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Members(Vec<(u32, NaiveDateTime, NaiveDateTime)>);

impl Members {
    pub fn from_samples(samples: &[JobSample]) -> Self {
        let mut spans: Vec<(u32, NaiveDateTime, NaiveDateTime)> = Vec::new();
        for sample in samples {
            for pid in &sample.pids {
                match spans.iter_mut().find(|(p, ..)| p == pid) {
                    Some((_, first, last)) => {
                        *first = (*first).min(sample.time);
                        *last = (*last).max(sample.time);
                    }
                    None => spans.push((*pid, sample.time, sample.time)),
                }
            }
        }
        Self(spans)
    }

    /// Whether `pid` was the app's at the time of a typeperf row.
    fn contains(&self, pid: u32, at: NaiveDateTime) -> bool {
        let slack = chrono::TimeDelta::milliseconds(MEMBER_SLACK_MS);
        // A time near the end of chrono's range has no room for the slack: the span then ends there.
        self.0.iter().any(|(p, first, last)| {
            *p == pid && first.checked_sub_signed(slack).unwrap_or(*first) <= at && at <= last.checked_add_signed(slack).unwrap_or(*last)
        })
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The pids the job listed both at or before and at or after `at`, so running then.
    fn alive(&self, at: NaiveDateTime) -> Vec<u32> {
        self.0.iter().filter(|(_, first, last)| *first <= at && at <= *last).map(|(pid, ..)| *pid).collect()
    }
}

/// The job's CPU in percent of one core over each interval between two readings, with the
/// interval's start and end. A reading without CPU time, or an interval that does not move
/// forward, gives none.
fn job_cpu(samples: &[JobSample]) -> Vec<(NaiveDateTime, NaiveDateTime, f64)> {
    samples
        .windows(2)
        .filter_map(|pair| {
            let [a, b] = pair else { return None };
            let (from, to) = (a.cpu_ms?, b.cpu_ms?);
            let wall = (b.time - a.time).num_milliseconds();
            (wall > 0 && to >= from).then(|| (a.time, b.time, (to - from) as f64 / wall as f64 * 100.0))
        })
        .collect()
}

/// One run's numbers. CPU is in percent of one core (100 = one core busy).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RunSummary {
    /// The run (`run.json`): its id and the setup it measured; `None` for a run recorded before
    /// the agent wrote it.
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub fingerprint: Option<crate::identity::Fingerprint>,
    /// The app's job during the scroll phase, median of its per-second CPU.
    pub scroll_cpu_core_pct: Option<f64>,
    /// The app's job during the idle phase, median.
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
    /// GDI objects of the job's processes at the first and last reading of the measured part
    /// (scroll and idle).
    pub gdi_first: Option<f64>,
    pub gdi_last: Option<f64>,
    /// Handles of the app's processes at the first and last sample of the measured part.
    pub handles_first: Option<f64>,
    pub handles_last: Option<f64>,
    /// mstsc's CPU during the scroll phase, median; `None` when the client is not on the server.
    pub client_cpu_core_pct: Option<f64>,
    /// What the server sent the session per second during the scroll phase, in kilobits a
    /// second: the median of RemoteFX Network's Total Sent Rate, which Windows reports in bits a
    /// second (on the test server it reads 8.0 times the growth of Total Sent Bytes a second).
    #[serde(default)]
    pub sent_kbps: Option<f64>,
    /// The app's CPU milliseconds per frame the server sent while scrolling:
    /// `scroll_cpu_core_pct × 10 / output_fps`; `None` without either, or with no frames.
    #[serde(default)]
    pub cpu_ms_per_output_frame: Option<f64>,
    /// The CPU painter's summary lines in `mpdf.log` over the scroll phase; `None` for an app
    /// that did not paint in software then.
    #[serde(default)]
    pub painter: Option<crate::painter_log::PainterSummary>,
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
}

impl Session {
    /// The RemoteFX Graphics instance of this session.
    fn remotefx_instance(&self) -> Option<String> {
        self.name.as_ref().map(|n| n.replace('#', " "))
    }
}

/// Works out a run's numbers from its counters, phases and job readings (`job.csv`). The app is
/// the run's job: its CPU comes from the job's own accounting, its GDI and USER objects from the
/// readings, and its Process counters are the rows of the job's pids. `label` names the app in
/// messages; `client` is the job's client label.
pub fn summarize(samples: &Samples, phases: &Phases, label: &str, client: &str, session: &Session, job: &[JobSample]) -> RunSummary {
    let mut missing = Vec::new();
    let mut short = Vec::new();
    let members = Members::from_samples(job);
    if job.is_empty() {
        missing.push("the app's job (job.csv)".into());
    }
    // A row is the app's sum only when every process the job listed on both sides of it has a
    // value there: typeperf finds the instances once, when it starts, so a helper started later
    // has no column and a sum without it would look complete.
    let app_rows = |counter: &str, missing: &mut Vec<String>| {
        per_row_by_pid(samples, counter, &|pid, at| members.contains(pid, at), &|at| members.alive(at), label, missing)
    };

    // The job counts every process in it, those that ended included, from its own accounting.
    let cpu = job_cpu(job);
    let cpu_label = format!("{label} CPU (job.csv)");
    // An interval counts for a phase only when it lies wholly inside it: one that starts in the
    // warm-up or ends in the idle phase would add their CPU to the scroll phase's.
    let within = |(start, end): (NaiveDateTime, NaiveDateTime)| {
        cpu.iter().filter(move |(from, to, _)| start <= *from && *to <= end).copied().collect::<Vec<_>>()
    };
    let (scroll, idle) = ((phases.scroll_start, phases.scroll_end), (phases.scroll_end, phases.idle_end));
    let (scroll_cpu, idle_cpu) = (within(scroll), within(idle));
    let spans = |v: &[(NaiveDateTime, NaiveDateTime, f64)]| v.iter().map(|(from, to, _)| (*from, *to)).collect::<Vec<_>>();
    short.extend(uncovered_intervals(&spans(&scroll_cpu), scroll, &format!("{cpu_label} while scrolling")));
    short.extend(uncovered_intervals(&spans(&idle_cpu), idle, &format!("{cpu_label} while idle")));
    let values = |v: &[(NaiveDateTime, NaiveDateTime, f64)]| v.iter().map(|(.., v)| *v).collect::<Vec<_>>();
    let scroll_cpu_core_pct = median(&values(&scroll_cpu));
    let idle_cpu_core_pct = median(&values(&idle_cpu));

    let client_cpu_core_pct = local_client_cpu(samples, phases, client, &mut missing);

    let dwm_cpu_core_pct = match session.dwm_pid {
        None => {
            missing.push("session_dwm_pid (tags.json)".into());
            None
        }
        // Matched row by row: a reconnect can renumber `dwm#N`, so no one column is the session's.
        Some(pid) => {
            let rows: Vec<Option<f64>> = (0..samples.times.len())
                .map(|row| process_value(samples, instance_with_pid(samples, row, pid)?, names::PROCESSOR_TIME, row))
                .collect();
            if rows.iter().all(Option::is_none) {
                missing.push(format!("\\{}(dwm, pid {pid})\\{}", names::PROCESS, names::PROCESSOR_TIME));
                None
            } else {
                median_in(samples, &rows, |t| phases.scroll(t))
            }
        }
    };

    let (output_fps, skipped_server_fps, encoding_ms) = match session.remotefx_instance() {
        Some(instance) => remotefx(samples, phases, &instance, &mut missing, &mut short),
        None => {
            missing.push("session name (tags.json): the session's RemoteFX instance is unknown".into());
            short.push("the session's frame rate and encoding time are unknown (no session name)".into());
            (None, None, None)
        }
    };

    // The slowest of the app's processes in each row, as that is what a person waits for; a
    // column counts in a row only while its pid is the job's.
    let input_delay_p95_ms = {
        let columns: Vec<(u32, &[Option<f64>])> = samples
            .columns
            .iter()
            .filter_map(|c| {
                let p = split_path(&c.path)?;
                if p.object != names::INPUT_DELAY_PER_PROCESS || p.counter != names::MAX_INPUT_DELAY {
                    return None;
                }
                Some((input_delay_pid(p.instance?)?, c.values.as_slice()))
            })
            .collect();
        if columns.is_empty() {
            missing.push(format!("\\{}({label})\\{}", names::INPUT_DELAY_PER_PROCESS, names::MAX_INPUT_DELAY));
            None
        } else {
            let rows: Vec<f64> = samples
                .times
                .iter()
                .enumerate()
                .filter(|(_, t)| phases.scroll(**t))
                .filter_map(|(row, t)| {
                    columns.iter().filter(|(pid, _)| members.contains(*pid, *t)).filter_map(|(_, v)| v.get(row).copied().flatten()).reduce(f64::max)
                })
                .collect();
            // Columns of other processes alone are no reading of the app's.
            if rows.is_empty() {
                missing.push(format!(
                    "\\{}({label})\\{}: no value of the app's processes while scrolling",
                    names::INPUT_DELAY_PER_PROCESS,
                    names::MAX_INPUT_DELAY
                ));
            }
            p95(&rows)
        }
    };

    let handles = if members.is_empty() { None } else { app_rows(names::HANDLE_COUNT, &mut missing) };
    let (handles_first, handles_last) = match handles {
        Some(rows) => {
            let values = in_phase(samples, &rows, |t| phases.measured(t));
            (values.first().copied(), values.last().copied())
        }
        None => (None, None),
    };

    let measured_gdi: Vec<f64> = job.iter().filter(|g| phases.measured(g.time)).filter_map(|g| g.gdi.map(f64::from)).collect();
    if measured_gdi.is_empty() {
        missing.push("gdi: GetGuiResources (job.csv) has no reading in the measured phase".into());
    }

    let sent_kbps = match session.remotefx_instance() {
        Some(instance) => sent_rate(samples, phases, &instance, &mut missing),
        // The session name's absence is already in `missing`.
        None => None,
    };
    // Percent of a core is ten milliseconds a second.
    let cpu_ms_per_output_frame = match (scroll_cpu_core_pct, output_fps) {
        (Some(cpu), Some(fps)) if fps > 0.0 => Some(cpu * 10.0 / fps),
        _ => None,
    };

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
        sent_kbps,
        cpu_ms_per_output_frame,
        missing,
        invalid: (!short.is_empty()).then(|| short.join("; ")),
        ..RunSummary::default()
    }
}

/// The CPU of the client while scrolling, for a client on the server (a label starting with
/// `mstsc`): the one `mstsc` process that ran then. With none, or more than one (someone else's
/// client), whose it is is unknown and it is `None`; a client on another machine is not measured.
fn local_client_cpu(samples: &Samples, phases: &Phases, client: &str, missing: &mut Vec<String>) -> Option<f64> {
    if !client.to_ascii_lowercase().starts_with(names::MSTSC) {
        return None;
    }
    let mut pids: Vec<u32> = samples
        .columns
        .iter()
        .filter(|c| {
            split_path(&c.path).is_some_and(|p| {
                p.object == names::PROCESS
                    && p.counter == names::ID_PROCESS
                    && p.instance.is_some_and(|i| base_name(i).eq_ignore_ascii_case(names::MSTSC))
            })
        })
        .flat_map(|c| samples.times.iter().zip(&c.values).filter(|(t, _)| phases.scroll(**t)).filter_map(|(_, v)| *v))
        .filter(|id| id.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(id))
        .map(|id| id as u32)
        .collect();
    pids.sort_unstable();
    pids.dedup();
    let [pid] = pids[..] else {
        missing.push(format!("{client} CPU: {} mstsc processes ran on the server while scrolling, so the client's own is unknown", pids.len()));
        return None;
    };
    per_row_by_pid(samples, names::PROCESSOR_TIME, &|p, _| p == pid, &|_| Vec::new(), names::MSTSC, missing)
        .and_then(|rows| median_in(samples, &rows, |t| phases.scroll(t)))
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

/// The session's RemoteFX Network Total Sent Rate, median over the scroll phase. Windows spells
/// the instance `RDP-tcp 1` there, so it matches without regard to case. Not judged for coverage:
/// runs recorded before it was read are still compared by their other numbers.
fn sent_rate(samples: &Samples, phases: &Phases, instance: &str, missing: &mut Vec<String>) -> Option<f64> {
    let column = samples.columns.iter().find(|c| {
        split_path(&c.path).is_some_and(|p| {
            p.object == names::REMOTEFX_NETWORK && p.instance.is_some_and(|i| i.eq_ignore_ascii_case(instance)) && p.counter == names::TOTAL_SENT_RATE
        })
    });
    let Some(column) = column else {
        missing.push(format!("\\{}({instance})\\{}", names::REMOTEFX_NETWORK, names::TOTAL_SENT_RATE));
        return None;
    };
    median_in(samples, &column.values, |t| phases.scroll(t)).map(|bits| bits / 1000.0)
}

/// A Process instance name without its `#N` suffix.
fn base_name(instance: &str) -> &str {
    instance.split_once('#').map_or(instance, |(base, _)| base)
}

/// The pid in a User Input Delay per Process instance like `1:4242 <mpdf.exe>`.
fn input_delay_pid(instance: &str) -> Option<u32> {
    let (_, rest) = instance.split_once(':')?;
    rest.split_whitespace().next()?.parse().ok()
}

/// The Process instance whose `ID Process` is `pid` in row `row`, if one is. typeperf keeps a
/// column per instance name, and Windows renumbers `name#N` as processes of the same name come
/// and go, so the same process can be in different columns in different rows.
fn instance_with_pid(samples: &Samples, row: usize, pid: u32) -> Option<&str> {
    let wanted = f64::from(pid);
    samples.columns.iter().find_map(|c| {
        let p = split_path(&c.path)?;
        (p.object == names::PROCESS && p.counter == names::ID_PROCESS && c.values.get(row).copied().flatten() == Some(wanted)).then_some(p.instance?)
    })
}

/// The value of `\\Process(instance)\\counter` in row `row`, if it has one.
fn process_value(samples: &Samples, instance: &str, counter: &str, row: usize) -> Option<f64> {
    samples
        .columns
        .iter()
        .find(|c| split_path(&c.path).is_some_and(|p| p.object == names::PROCESS && p.instance == Some(instance) && p.counter == counter))?
        .values
        .get(row)
        .copied()
        .flatten()
}

/// The sum of `\\Process(*)\\counter` over the instances whose `ID Process` in the same row
/// passes `ours` at that row's time; a row with none stays `None`. With no such instance in any row, notes the
/// counter as missing and returns `None`.
fn per_row_by_pid(
    samples: &Samples,
    counter: &str,
    ours: &dyn Fn(u32, NaiveDateTime) -> bool,
    required: &dyn Fn(NaiveDateTime) -> Vec<u32>,
    label: &str,
    missing: &mut Vec<String>,
) -> Option<Vec<Option<f64>>> {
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
    // `ID Process` is a whole number below 2^32 when it is a pid at all.
    let pid = |id: Option<f64>| id.filter(|id| id.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(id)).map(|id| id as u32);
    let rows: Vec<Option<f64>> = (0..samples.times.len())
        .map(|row| {
            let at = samples.times.get(row).copied()?;
            let read: Vec<(u32, f64)> = pairs
                .iter()
                .filter_map(|(values, ids)| Some((pid(ids.get(row).copied().flatten())?, values.get(row).copied().flatten()?)))
                .filter(|(pid, _)| ours(*pid, at))
                .collect();
            // A process that must be in the sum and has no value here makes the row partial.
            if required(at).iter().any(|wanted| !read.iter().any(|(pid, _)| pid == wanted)) {
                return None;
            }
            read.iter().map(|(_, v)| *v).reduce(|a, b| a + b)
        })
        .collect();
    if rows.iter().all(Option::is_none) {
        missing.push(format!("\\{}({label})\\{counter}", names::PROCESS));
        return None;
    }
    Some(rows)
}

/// The values of the rows whose time passes `keep`, in order.
/// The readings of the rows whose time passes `keep`. A negative or non-finite value is not a
/// reading (no measured metric is negative), the same rule the coverage check applies.
fn in_phase(samples: &Samples, rows: &[Option<f64>], keep: impl Fn(NaiveDateTime) -> bool) -> Vec<f64> {
    samples.times.iter().zip(rows).filter(|(t, _)| keep(**t)).filter_map(|(_, v)| *v).filter(|v| v.is_finite() && *v >= 0.0).collect()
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

    fn scrolling(value: f64) -> impl Fn(u32) -> Option<f64> {
        move |s| Some(if (2..6).contains(&s) { value } else { 0.0 })
    }

    /// Job readings at seconds 0..10: `pct(s)` is the job's CPU in the second before `s`, every
    /// reading lists `pids(s)` and has 100 + s GDI objects.
    fn job(pct: impl Fn(u32) -> u64, pids: impl Fn(u32) -> Vec<u32>) -> Vec<JobSample> {
        let mut cpu = 0;
        (0..10)
            .map(|s| {
                cpu += pct(s) * 10;
                JobSample { time: at(s), cpu_ms: Some(cpu), gdi: Some(100 + s), user: Some(5), pids: pids(s) }
            })
            .collect()
    }

    fn mpdf(_: u32) -> Vec<u32> {
        vec![4242]
    }

    #[test]
    fn each_judged_metric_must_cover_its_phase() {
        // As `qwinsta` writes it; the counter instance is `RDP-Tcp 0`.
        let session = Session { name: Some("rdp-tcp#0".into()), ..Session::default() };
        let fps = "\\RemoteFX Graphics(RDP-Tcp 0)\\Output Frames/Second";
        let enc = "\\RemoteFX Graphics(RDP-Tcp 0)\\Average Encoding Time";
        let counters = samples(&[(fps, &|_| Some(30.0)), (enc, &|_| Some(4.0))]);
        let full = summarize(&counters, &phases(), "mpdf", "mstsc", &session, &job(|_| 10, mpdf));
        assert_eq!(full.invalid, None);
        assert_eq!((full.output_fps, full.scroll_cpu_core_pct), (Some(30.0), Some(10.0)));
        // Every row is there, but the frame rate has a value in one of the four scroll seconds.
        let sparse = summarize(
            &samples(&[(fps, &|s| (s == 2).then_some(30.0)), (enc, &|_| Some(4.0))]),
            &phases(),
            "mpdf",
            "mstsc",
            &session,
            &job(|_| 10, mpdf),
        );
        assert!(sparse.invalid.unwrap().contains("Output Frames/Second while scrolling has 1 values"));
        // The job's readings stop after the scroll.
        let mut readings = job(|_| 10, mpdf);
        readings.retain(|r| r.time <= at(6));
        let gone = summarize(&counters, &phases(), "mpdf", "mstsc", &session, &readings);
        assert!(gone.invalid.unwrap().contains("mpdf CPU (job.csv) while idle"));
        // No readings at all: no CPU, and the run is not used.
        let none = summarize(&counters, &phases(), "mpdf", "mstsc", &session, &[]);
        assert_eq!(none.scroll_cpu_core_pct, None);
        let why = none.invalid.unwrap();
        assert!(why.contains("while scrolling covers 0.0 s"), "{why}");
        assert!(none.missing.iter().any(|m| m.contains("job.csv")), "{:?}", none.missing);
    }

    #[test]
    fn a_missing_counter_is_reported_missing_not_zero() {
        let session = Session { name: Some("RDP-Tcp#0".into()), ..Session::default() };
        let mut readings = job(|_| 10, mpdf);
        for r in &mut readings {
            r.gdi = None;
        }
        let s = summarize(&samples(&[]), &phases(), "mpdf", "mstsc", &session, &readings);
        assert_eq!(s.input_delay_p95_ms, None);
        assert!(s.missing.iter().any(|m| m.contains("User Input Delay per Process")));
        assert_eq!(s.output_fps, None);
        assert_eq!(s.gdi_first, None);
        assert!(s.missing.iter().any(|m| m.contains("GetGuiResources")));
        assert!(s.missing.iter().any(|m| m.contains("Output Frames/Second")));
        assert_eq!(s.scroll_cpu_core_pct, Some(10.0));
    }

    #[test]
    fn cpu_is_the_jobs_own_accounting_over_each_phase() {
        // 80 % while scrolling (readings 3..=6 end the scroll seconds), nothing while idle, and
        // a busy warm-up second (ending at 2, where scrolling starts) that is not the scroll
        // phase's; the job counts a helper that ended, so typeperf's Process rows play no part.
        let readings = job(
            |s| {
                if (3..=6).contains(&s) {
                    80
                } else if s == 2 {
                    900
                } else {
                    0
                }
            },
            mpdf,
        );
        let s = summarize(
            &samples(&[("\\Process(mpdf)\\% Processor Time", &|_| Some(999.0))]),
            &phases(),
            "mpdf",
            "mstsc",
            &Session::default(),
            &readings,
        );
        // Scroll intervals 2-3 .. 5-6 are 80; idle 6-7 .. 8-9 are 0; 1-2 belongs to neither.
        assert_eq!(s.scroll_cpu_core_pct, Some(80.0));
        assert_eq!(s.idle_cpu_core_pct, Some(0.0));
        // A reading without CPU time leaves its two intervals out.
        let mut gap = job(|_| 10, mpdf);
        gap[4].cpu_ms = None;
        assert_eq!(job_cpu(&gap).len(), 7);
    }

    #[test]
    fn dwm_remotefx_input_delay_handles_and_gdi_come_from_their_own_counters() {
        let s = summarize(
            &samples(&[
                ("\\Process(dwm)\\ID Process", &|_| Some(700.0)),
                ("\\Process(dwm#1)\\ID Process", &|_| Some(900.0)),
                ("\\Process(dwm)\\% Processor Time", &|_| Some(1.0)),
                ("\\Process(dwm#1)\\% Processor Time", &scrolling(12.0)),
                ("\\Process(mstsc)\\% Processor Time", &scrolling(4.0)),
                ("\\Process(mstsc)\\ID Process", &|_| Some(300.0)),
                // Someone else's client on the server, gone before the scroll phase.
                ("\\Process(mstsc#1)\\% Processor Time", &|_| Some(50.0)),
                ("\\Process(mstsc#1)\\ID Process", &|s| (s < 2).then_some(301.0)),
                ("\\Process(mpdf)\\ID Process", &|_| Some(4242.0)),
                ("\\Process(mpdf)\\Handle Count", &|s| Some(f64::from(300 + s))),
                // Another session, busier than the measured one: it never counts.
                ("\\RemoteFX Graphics(RDP-Tcp 0)\\Output Frames/Second", &scrolling(40.0)),
                ("\\RemoteFX Graphics(RDP-Tcp 1)\\Output Frames/Second", &scrolling(28.0)),
                ("\\RemoteFX Graphics(RDP-Tcp 1)\\Frames Skipped/Second - Insufficient Server Resources", &scrolling(3.0)),
                ("\\RemoteFX Graphics(RDP-Tcp 1)\\Average Encoding Time", &scrolling(6.5)),
                ("\\RemoteFX Network(RDP-tcp 1)\\Total Sent Rate", &scrolling(500_000.0)),
                ("\\User Input Delay per Process(2:4242 <mpdf.exe>)\\Max Input Delay", &|s| Some(f64::from(s * 10))),
                ("\\User Input Delay per Process(2:4243 <explorer.exe>)\\Max Input Delay", &|_| Some(999.0)),
            ]),
            &phases(),
            "mpdf",
            "mstsc",
            &Session { dwm_pid: Some(900), name: Some("RDP-Tcp#1".into()) },
            &job(|_| 10, mpdf),
        );
        assert_eq!(s.dwm_cpu_core_pct, Some(12.0));
        assert_eq!(s.client_cpu_core_pct, Some(4.0));
        assert_eq!((s.output_fps, s.skipped_server_fps, s.encoding_ms), (Some(28.0), Some(3.0), Some(6.5)));
        assert_eq!(s.sent_kbps, Some(500.0));
        // Scroll rows are seconds 2..6: 20, 30, 40, 50 -> nearest-rank p95 is 50.
        assert_eq!(s.input_delay_p95_ms, Some(50.0));
        assert_eq!((s.handles_first, s.handles_last), (Some(302.0), Some(308.0)));
        assert_eq!((s.gdi_first, s.gdi_last), (Some(102.0), Some(108.0)));
        assert!(!s.missing.iter().any(|m| m.contains("RemoteFX") || m.contains("Input Delay")), "{:?}", s.missing);
    }

    #[test]
    fn the_session_dwm_is_found_row_by_row_when_a_reconnect_renumbers_it() {
        // After a reconnect in second 4, the other session's dwm (pid 700) takes the name `dwm`
        // and the measured session's (pid 900) becomes `dwm#1`: names swap, pids do not.
        let ours = |s: u32| if s < 4 { 700.0 } else { 900.0 };
        let theirs = |s: u32| if s < 4 { 900.0 } else { 700.0 };
        let samples = samples(&[
            ("\\Process(dwm)\\ID Process", &|s| Some(ours(s))),
            ("\\Process(dwm#1)\\ID Process", &|s| Some(theirs(s))),
            ("\\Process(dwm)\\% Processor Time", &|s| Some(if ours(s) == 900.0 { 12.0 } else { 80.0 })),
            ("\\Process(dwm#1)\\% Processor Time", &|s| Some(if theirs(s) == 900.0 { 12.0 } else { 80.0 })),
        ]);
        assert_eq!(instance_with_pid(&samples, 0, 900), Some("dwm#1"));
        assert_eq!(instance_with_pid(&samples, 5, 900), Some("dwm"));
        assert_eq!(instance_with_pid(&samples, 5, 901), None);
        assert_eq!(instance_with_pid(&samples, 99, 900), None);
        let s = summarize(&samples, &phases(), "mpdf", "mstsc", &Session { dwm_pid: Some(900), name: None }, &job(|_| 10, mpdf));
        assert_eq!(s.dwm_cpu_core_pct, Some(12.0));
    }

    #[test]
    fn the_client_cpu_is_the_one_local_mstsc_or_unknown() {
        let two = samples(&[
            ("\\Process(mstsc)\\% Processor Time", &scrolling(4.0)),
            ("\\Process(mstsc)\\ID Process", &|_| Some(300.0)),
            ("\\Process(mstsc#1)\\% Processor Time", &scrolling(50.0)),
            ("\\Process(mstsc#1)\\ID Process", &|_| Some(301.0)),
        ]);
        let s = summarize(&two, &phases(), "mpdf", "mstsc", &Session::default(), &job(|_| 10, mpdf));
        assert_eq!(s.client_cpu_core_pct, None, "two clients: whose is unknown");
        assert!(s.missing.iter().any(|m| m.contains("2 mstsc processes")), "{:?}", s.missing);
        // A client on another machine is not on the server: someone's mstsc is not it.
        let s = summarize(&two, &phases(), "mpdf", "freerdp", &Session::default(), &job(|_| 10, mpdf));
        assert_eq!(s.client_cpu_core_pct, None);
        assert!(!s.missing.iter().any(|m| m.contains("mstsc processes")));
    }

    #[test]
    fn a_pid_counts_only_while_it_is_in_the_job() {
        // The helper (pid 4250) is in the job until second 3; from second 5 on its pid belongs to
        // another process, and the same app in another session (5555) never counts.
        let readings = job(|_| 10, |s| if s <= 3 { vec![4242, 4250] } else { vec![4242] });
        let s = summarize(
            &samples(&[
                ("\\Process(mpdf)\\ID Process", &|_| Some(4242.0)),
                ("\\Process(mpdf#1)\\ID Process", &|_| Some(5555.0)),
                ("\\Process(helper)\\ID Process", &|_| Some(4250.0)),
                ("\\Process(mpdf)\\Handle Count", &|_| Some(300.0)),
                ("\\Process(mpdf#1)\\Handle Count", &|_| Some(9000.0)),
                ("\\Process(helper)\\Handle Count", &|_| Some(50.0)),
                ("\\User Input Delay per Process(2:4242 <mpdf.exe>)\\Max Input Delay", &|_| Some(30.0)),
                ("\\User Input Delay per Process(3:5555 <mpdf.exe>)\\Max Input Delay", &|_| Some(900.0)),
                ("\\User Input Delay per Process(2:4250 <helper.exe>)\\Max Input Delay", &|s| (s >= 5).then_some(800.0)),
            ]),
            &phases(),
            "mpdf",
            "mstsc",
            &Session { name: Some("RDP-Tcp#1".into()), ..Session::default() },
            &readings,
        );
        // Measured rows 2..9: the helper counts at 2, 3 and (within the slack) 4, not at 8.
        assert_eq!((s.handles_first, s.handles_last), (Some(350.0), Some(300.0)));
        assert_eq!(s.input_delay_p95_ms, Some(30.0));
        // Without a session name the RemoteFX metrics are not guessed from another session.
        let unnamed = summarize(&samples(&[]), &phases(), "mpdf", "mstsc", &Session::default(), &readings);
        assert_eq!(unnamed.output_fps, None);
        assert!(unnamed.missing.iter().any(|m| m.contains("session name")), "{:?}", unnamed.missing);
    }

    #[test]
    fn input_delay_of_other_processes_only_is_reported_missing() {
        let s = summarize(
            &samples(&[("\\User Input Delay per Process(2:5555 <explorer.exe>)\\Max Input Delay", &|_| Some(40.0))]),
            &phases(),
            "mpdf",
            "mstsc",
            &Session::default(),
            &job(|_| 10, mpdf),
        );
        assert_eq!(s.input_delay_p95_ms, None);
        assert!(s.missing.iter().any(|m| m.contains("no value of the app's processes")), "{:?}", s.missing);
    }

    #[test]
    fn a_handle_sum_without_a_running_helper_is_not_reported() {
        // The helper (4250) joins the job at second 6, after typeperf found its instances, so
        // it has no column: from then on the sum would leave it out.
        let readings = job(|_| 10, |s| if s >= 6 { vec![4242, 4250] } else { vec![4242] });
        let s = summarize(
            &samples(&[("\\Process(mpdf)\\ID Process", &|_| Some(4242.0)), ("\\Process(mpdf)\\Handle Count", &|s| Some(f64::from(300 + s)))]),
            &phases(),
            "mpdf",
            "mstsc",
            &Session::default(),
            &readings,
        );
        // Measured rows 2..9: rows 6..9 are partial, so the last is row 5.
        assert_eq!((s.handles_first, s.handles_last), (Some(302.0), Some(305.0)));
    }

    #[test]
    fn a_reading_at_the_end_of_the_time_range_does_not_overflow() {
        let samples = [JobSample { time: NaiveDateTime::MAX, cpu_ms: Some(1), gdi: None, user: None, pids: vec![7] }];
        let members = Members::from_samples(&samples);
        assert!(members.contains(7, NaiveDateTime::MAX));
        let first = [JobSample { time: NaiveDateTime::MIN, ..samples[0].clone() }];
        assert!(Members::from_samples(&first).contains(7, NaiveDateTime::MIN));
    }

    #[test]
    fn phases_and_job_files_read_and_reject_bad_input() {
        let phases_json = r#"{"scroll_start":"12/04/2026 14:00:02.000","scroll_end":"12/04/2026 14:00:06.000","idle_end":"12/04/2026 14:00:09.000"}"#;
        let p: Phases = serde_json::from_str(phases_json).unwrap();
        assert_eq!(p, phases());
        assert_eq!(serde_json::to_string(&p).unwrap(), phases_json);
        assert!(serde_json::from_str::<Phases>(r#"{"scroll_start":"now","scroll_end":"","idle_end":""}"#).is_err());

        let read = parse_job_csv("time,cpu_ms,gdi,user,pids\r\n12/04/2026 14:00:02.000,1500,120,40,4242 4250\r\n").unwrap();
        assert_eq!(read, [JobSample { time: at(2), cpu_ms: Some(1500), gdi: Some(120), user: Some(40), pids: vec![4242, 4250] }]);
        // A failed reading is blank, not zero.
        let failed = parse_job_csv("time,cpu_ms,gdi,user,pids\n12/04/2026 14:00:02.000,,,,\n").unwrap();
        assert_eq!(failed, [JobSample { time: at(2), cpu_ms: None, gdi: None, user: None, pids: vec![] }]);
        assert!(parse_job_csv("").is_err());
        assert!(parse_job_csv("time,cpu_ms,gdi,user,pids\n12/04/2026 14:00:02.000,1,-1,40,1").unwrap_err().contains("line 2"));
        assert!(parse_job_csv("time,cpu_ms,gdi,user,pids\n12/04/2026 14:00:02.000,1,1,40,x").unwrap_err().contains("line 2"));
    }

    #[test]
    fn sent_rate_and_cpu_per_frame_come_from_the_sessions_counters() {
        let s = summarize(
            &samples(&[
                ("\\RemoteFX Graphics(RDP-Tcp 1)\\Output Frames/Second", &scrolling(25.0)),
                // Windows writes the network instance as `RDP-tcp 1`; another session never counts.
                ("\\RemoteFX Network(RDP-tcp 1)\\Total Sent Rate", &scrolling(6_000_000.0)),
                ("\\RemoteFX Network(RDP-tcp 0)\\Total Sent Rate", &scrolling(99999.0)),
            ]),
            &phases(),
            "mpdf",
            "mstsc",
            &Session { name: Some("RDP-Tcp#1".into()), ..Session::default() },
            &job(|_| 50, mpdf),
        );
        // Bits a second in the counter, kilobits in the summary.
        assert_eq!(s.sent_kbps, Some(6000.0));
        // 50 % of a core is 500 ms a second, over 25 frames a second.
        assert_eq!(s.cpu_ms_per_output_frame, Some(20.0));
        assert!(!s.missing.iter().any(|m| m.contains("Total Sent Rate")), "{:?}", s.missing);
        // Without the counter, or without frames, the numbers are unknown, not 0.
        let none = summarize(
            &samples(&[("\\RemoteFX Graphics(RDP-Tcp 1)\\Output Frames/Second", &|_| Some(0.0))]),
            &phases(),
            "mpdf",
            "mstsc",
            &Session { name: Some("RDP-Tcp#1".into()), ..Session::default() },
            &job(|_| 50, mpdf),
        );
        assert_eq!((none.sent_kbps, none.cpu_ms_per_output_frame), (None, None));
        assert!(none.missing.iter().any(|m| m.contains("RemoteFX Network(RDP-Tcp 1)\\Total Sent Rate")), "{:?}", none.missing);
    }

    #[test]
    fn a_run_without_measured_gdi_rows_reports_gdi_missing() {
        // job.csv with only warm-up rows (before the scroll phase at second 2).
        let mut readings = job(|_| 10, mpdf);
        readings.retain(|r| r.time < at(2));
        let s = summarize(&samples(&[]), &phases(), "mpdf", "mstsc", &Session::default(), &readings);
        assert_eq!((s.gdi_first, s.gdi_last), (None, None));
        assert!(s.missing.iter().any(|m| m.starts_with("gdi")), "{:?}", s.missing);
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
