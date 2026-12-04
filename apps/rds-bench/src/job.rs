//! One measurement run, as a file the Windows agent picks up from its queue folder.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::schedule::Plan;

/// What the agent does with the app once it is open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum JobKind {
    /// Turn the wheel over the page by the plan and record the counters. With `control_cli`
    /// (mPDF's CLI), mPDF is started with a control file and asked for its state before the
    /// first notch and after the run: a run whose page and zoom did not move, or during which
    /// a dialog or prompt held the window, is invalid.
    Scroll {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        control_cli: Option<PathBuf>,
    },
    /// Take a screenshot through mPDF's control channel with this CLI.
    Screenshot { control_cli: PathBuf },
    /// Keep mPDF open for `cycles` cycles of `cycle_minutes` each, while the session is
    /// disconnected and reconnected from outside (`soak.rs`): each cycle turns the wheel, goes
    /// back to the first page and takes its pictures, and the app's resources are written every
    /// minute. The job's plan is not used.
    Soak { control_cli: PathBuf, cycles: u32, cycle_minutes: u32 },
}

/// One run: which app to start with which PDF, from which client, and what to measure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    /// Unique within the queue; names the job file and the results folder.
    pub id: String,
    /// Short label for the app under test, such as `mpdf`.
    pub app: String,
    pub exe: PathBuf,
    /// Arguments before the PDF path.
    pub args: Vec<String>,
    /// Environment variables set for the app.
    pub env: BTreeMap<String, String>,
    pub pdf: PathBuf,
    /// The Remote Desktop client the session runs in, as a label.
    pub client: String,
    pub plan: Plan,
    pub kind: JobKind,
    /// Whether the agent may end the app by force when it does not close when asked (it may be
    /// asking to save). Only for throwaway documents; without it the app is left open and the
    /// run fails.
    #[serde(default)]
    pub force_close: bool,
    /// What the app's window title shows once the document is open; without it, the PDF's file
    /// name. A PDF that asks to show its document title gets that title in mPDF's window.
    #[serde(default)]
    pub title: Option<String>,
    /// Keys held down around each wheel notch: `ctrl` turns a scroll run into a zoom run. No
    /// other key is accepted ([`MODIFIERS`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modifiers: Vec<String>,
    /// How many logical processors the app's job object may use, from processor 0 (1 to
    /// [`MAX_AFFINITY`]); without it, all of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affinity: Option<u32>,
}

/// The keys a job may hold down around its notches.
pub const MODIFIERS: &[&str] = &["ctrl"];
/// Most logical processors an affinity may name: one bit each in the job object's 64-bit mask.
pub const MAX_AFFINITY: u32 = 64;

/// Longest soak a job may ask for: the spec's 8 to 24 hours.
pub const MAX_SOAK_MINUTES: u32 = 24 * 60;

/// Checks a soak's cycles: at least two, so later cycles have a first one to match, each at
/// least a minute (a cycle's scrolling and pictures take about half of one), and no more than
/// [`MAX_SOAK_MINUTES`] in all. `enqueue` and the agent both refuse what fails.
pub fn check_soak(cycles: u32, cycle_minutes: u32) -> Result<(), String> {
    if cycles < 2 {
        return Err(format!("a soak takes at least 2 cycles, got {cycles}"));
    }
    if cycle_minutes == 0 {
        return Err("a soak cycle takes at least 1 minute".into());
    }
    match cycles.checked_mul(cycle_minutes) {
        Some(total) if total <= MAX_SOAK_MINUTES => Ok(()),
        _ => Err(format!("{cycles} cycles of {cycle_minutes} minutes run longer than {MAX_SOAK_MINUTES} minutes")),
    }
}

/// Checks a job's `modifiers` and `affinity`; `enqueue` and the agent both refuse what fails.
/// Only a scroll job holds keys: the others never send them, so their fingerprint would claim a
/// zoom run that did not happen.
pub fn check_options(kind: &JobKind, modifiers: &[String], affinity: Option<u32>) -> Result<(), String> {
    if let Some(bad) = modifiers.iter().find(|m| !MODIFIERS.contains(&m.as_str())) {
        return Err(format!("the modifier `{bad}` is not one a job may hold; only {}", MODIFIERS.join(", ")));
    }
    if !modifiers.is_empty() && !matches!(kind, JobKind::Scroll { .. }) {
        return Err("only a scroll job may hold keys (`--modifiers`)".into());
    }
    match affinity {
        Some(n) if !(1..=MAX_AFFINITY).contains(&n) => Err(format!("the affinity names {n} processors; it takes 1 to {MAX_AFFINITY}")),
        _ => Ok(()),
    }
}

impl Job {
    /// The job's file name in the queue folder.
    pub fn file_name(&self) -> String {
        format!("{}.json", self.id)
    }
}

/// Whether `id` can name a job file and a run folder: letters, digits, `-`, `_` and `.`, not
/// starting with `.`.
pub fn valid_id(id: &str) -> bool {
    // `<id>.partial` names a run folder while its run is under way.
    !id.is_empty()
        && !id.starts_with('.')
        && !id.ends_with(".partial")
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Longest run a job may plan (warm-up, scroll and idle); the default plan takes 35 s.
#[cfg(any(windows, test))]
pub const MAX_RUN_MS: u64 = 30 * 60 * 1000;
/// Most wheel notches a second a job may plan; the default is 20. Bounds the notch list the
/// driver builds and the input it sends.
#[cfg(any(windows, test))]
pub const MAX_NOTCHES_PER_SECOND: u32 = 200;

/// Reads a job file's text and checks what the agent relies on: an id that can name a folder
/// and a plan of bounded length and rate. Job files are not trusted.
#[cfg(any(windows, test))]
pub fn parse_job(text: &str) -> Result<Job, String> {
    let job: Job = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if !valid_id(&job.id) {
        return Err(format!("the id `{}` may hold only letters, digits, `-`, `_` and `.`", job.id));
    }
    check_options(&job.kind, &job.modifiers, job.affinity)?;
    if let JobKind::Soak { cycles, cycle_minutes, .. } = job.kind {
        check_soak(cycles, cycle_minutes)?;
    }
    let plan = &job.plan;
    let total = u64::from(plan.warmup_ms) + u64::from(plan.scroll_ms) + u64::from(plan.idle_ms);
    if total > MAX_RUN_MS {
        return Err(format!("the plan runs {total} ms; at most {MAX_RUN_MS} ms"));
    }
    if plan.notches_per_second > MAX_NOTCHES_PER_SECOND {
        return Err(format!("the plan sends {} notches a second; at most {MAX_NOTCHES_PER_SECOND}", plan.notches_per_second));
    }
    // A zoom run whose notches make whole turns ends at the zoom it started at, which the
    // progress check takes for no change.
    let notches = crate::schedule::wheel_offsets(plan).len();
    if job.modifiers.iter().any(|m| m == "ctrl") && notches > 0 && notches.is_multiple_of(2 * crate::tags::ZOOM_TURN) {
        return Err(format!(
            "the plan sends {notches} notches, whole turns of {} in and {0} out, so the zoom would end where it started; send another number",
            crate::tags::ZOOM_TURN
        ));
    }
    // A scroll job with no notch would record idle and call it scrolling.
    if matches!(job.kind, JobKind::Scroll { .. }) && crate::schedule::wheel_offsets(plan).is_empty() {
        return Err(format!(
            "the plan sends no wheel notch ({} a second for {} ms); a scroll job needs at least one",
            plan.notches_per_second, plan.scroll_ms
        ));
    }
    Ok(job)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Job {
        Job {
            id: "mpdf-1".into(),
            app: "mpdf".into(),
            exe: PathBuf::from(r"C:\bench\mpdf.exe"),
            args: vec!["--zoom".into(), "100".into()],
            env: BTreeMap::from([("PDFCRAFT_LOG".into(), "info".into())]),
            pdf: PathBuf::from(r"C:\bench\bench.pdf"),
            client: "mstsc".into(),
            plan: Plan::default(),
            kind: JobKind::Screenshot { control_cli: PathBuf::from(r"C:\bench\mpdf-cli.exe") },
            force_close: false,
            title: None,
            modifiers: Vec::new(),
            affinity: None,
        }
    }

    #[test]
    fn a_job_round_trips_through_its_file() {
        let screenshot = sample();
        let scroll = Job { kind: JobKind::Scroll { control_cli: None }, ..sample() };
        let zoom = Job {
            kind: JobKind::Scroll { control_cli: Some(PathBuf::from(r"C:\bench\mpdf-cli.exe")) },
            modifiers: vec!["ctrl".into()],
            affinity: Some(1),
            ..sample()
        };
        let soak = Job { kind: JobKind::Soak { control_cli: PathBuf::from(r"C:\bench\mpdf-cli.exe"), cycles: 24, cycle_minutes: 20 }, ..sample() };
        for job in [screenshot, scroll, zoom, soak] {
            let text = serde_json::to_string_pretty(&job).unwrap();
            let back: Job = serde_json::from_str(&text).unwrap();
            assert_eq!(back, job);
            assert_eq!(job.file_name(), "mpdf-1.json");
        }
    }

    #[test]
    fn job_files_with_a_bad_id_or_an_unbounded_plan_are_refused() {
        let text = |job: &Job| serde_json::to_string(job).unwrap();
        assert_eq!(parse_job(&text(&sample())).unwrap(), sample());
        let bad_id = Job { id: "../x".into(), ..sample() };
        assert!(parse_job(&text(&bad_id)).unwrap_err().contains("id"));
        // `<id>.partial` is the folder of a run under way.
        assert!(parse_job(&text(&Job { id: "x.partial".into(), ..sample() })).is_err());
        let fast = Job { plan: Plan { notches_per_second: u32::MAX, ..Plan::default() }, ..sample() };
        assert!(parse_job(&text(&fast)).unwrap_err().contains("notches a second"));
        let silent = Job { kind: JobKind::Scroll { control_cli: None }, plan: Plan { notches_per_second: 0, ..Plan::default() }, ..sample() };
        assert!(parse_job(&serde_json::to_string(&silent).unwrap()).unwrap_err().contains("no wheel notch"));
        let short = Job { kind: JobKind::Scroll { control_cli: None }, plan: Plan { scroll_ms: 10, ..Plan::default() }, ..sample() };
        assert!(parse_job(&serde_json::to_string(&short).unwrap()).is_err());
        let at_cap = Job { plan: Plan { notches_per_second: MAX_NOTCHES_PER_SECOND, ..Plan::default() }, ..sample() };
        assert!(parse_job(&text(&at_cap)).is_ok());
        // Job files are not trusted: the options enqueue checks are checked again here.
        assert!(parse_job(&text(&Job { modifiers: vec!["alt".into()], ..sample() })).unwrap_err().contains("ctrl"));
        assert!(parse_job(&text(&Job { affinity: Some(0), ..sample() })).unwrap_err().contains("1 to 64"));
        assert!(parse_job(&text(&Job { affinity: Some(65), ..sample() })).unwrap_err().contains("1 to 64"));
        assert!(
            parse_job(&text(&Job { modifiers: vec!["ctrl".into()], affinity: Some(1), kind: JobKind::Scroll { control_cli: None }, ..sample() }))
                .is_ok()
        );
        // A zoom plan of whole turns (30 a second for 1 s) would end at its first zoom.
        let mut turns = Job { modifiers: vec!["ctrl".into()], kind: JobKind::Scroll { control_cli: None }, ..sample() };
        turns.plan.notches_per_second = 30;
        turns.plan.scroll_ms = 1000;
        assert!(parse_job(&text(&turns)).unwrap_err().contains("where it started"));
        // A soak or screenshot job never sends the keys: refused.
        let soak = JobKind::Soak { control_cli: "cli".into(), cycles: 2, cycle_minutes: 4 };
        assert!(parse_job(&text(&Job { modifiers: vec!["ctrl".into()], kind: soak, ..sample() })).unwrap_err().contains("scroll"));
        // A job without these options is written as before them, and such a file still reads.
        let old = text(&sample());
        assert!(!old.contains("modifiers") && !old.contains("affinity"), "{old}");
        let scroll = Job { kind: JobKind::Scroll { control_cli: None }, ..sample() };
        assert!(text(&scroll).contains(r#""kind":{"type":"scroll"}"#), "{}", text(&scroll));
        assert_eq!(parse_job(&text(&scroll)).unwrap(), scroll);
        // A soak needs a first cycle and another to match it, and at most a day.
        let soak = |cycles, cycle_minutes| Job { kind: JobKind::Soak { control_cli: PathBuf::from("cli"), cycles, cycle_minutes }, ..sample() };
        assert!(parse_job(&text(&soak(24, 20))).is_ok());
        assert!(parse_job(&text(&soak(72, 20))).is_ok());
        assert!(parse_job(&text(&soak(1, 20))).unwrap_err().contains("at least 2 cycles"));
        assert!(parse_job(&text(&soak(24, 0))).unwrap_err().contains("1 minute"));
        assert!(parse_job(&text(&soak(73, 20))).unwrap_err().contains("longer than"));
        assert!(parse_job(&text(&soak(u32::MAX, u32::MAX))).unwrap_err().contains("longer than"));
        let long = Job { plan: Plan { idle_ms: u32::MAX, ..Plan::default() }, ..sample() };
        assert!(parse_job(&text(&long)).unwrap_err().contains("at most"));
        assert!(parse_job("{").is_err());
    }
}
