//! rds-bench — measures mPDF and other PDF readers in Remote Desktop sessions.
//!
//! The Linux or Mac side makes the test PDF and queues jobs; the agent on the Windows server
//! runs them (wheel input, performance counters, screenshots) and the results are summarised
//! and compared afterwards. Nothing here opens a network connection: jobs and results move as
//! files in a shared folder.
//!
//! Usage: `rds-bench --help`, which prints `USAGE` below.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

/// `println!` that never panics: output that cannot be written (a pipe whose reader has gone)
/// is dropped, and the work goes on. The agent prints as it runs a job, and must finish and
/// archive it whatever happened to its console.
macro_rules! out {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout().lock(), $($arg)*);
    }};
}

/// [`out!`] for standard error.
macro_rules! err {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr().lock(), $($arg)*);
    }};
}

#[cfg(windows)]
mod agent;
mod compare;
mod counters;
#[cfg(windows)]
mod driver;
mod gfx_log;
mod identity;
mod job;
mod painter_log;
mod pdf;
mod png_diff;
mod schedule;
mod soak;
mod summary;
// Parsers and checks of the Windows agent; built elsewhere only for their tests.
#[cfg(any(windows, test))]
mod tags;

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use job::{Job, JobKind};
use schedule::Plan;

const USAGE: &str = "\
rds-bench make-pdf  --pages N --out FILE         write the synthetic test PDF (1 to 10000 pages)
rds-bench enqueue   --queue DIR --app NAME --exe PATH --pdf PATH --client NAME
                    [--id ID] [--env K=V]... [--arg A]... [--title TEXT]
                    [--kind scroll|screenshot|soak] [--control-cli PATH] [--close polite|force]
                    [--modifiers ctrl] [--affinity N] [--cycles N --cycle-minutes M]
                                                  write a job file into the agent's queue folder
                                                  (a soak needs --control-cli, --cycles and --cycle-minutes)
rds-bench summarize RUN_DIR                      write RUN_DIR/summary.json from the run's files and print it
rds-bench soak-summary RUN_DIR [--warmup-minutes N]
                                                  verdict of a soak run (warm-up 60 minutes unless given);
                                                  exits 1 unless flat
rds-bench compare   RUN_DIR RUN_DIR...           spread of the key metrics; exits 1 unless repeatable
rds-bench png-diff  A.png B.png                  largest channel difference and differing pixels
rds-bench gfx-log   FILE                         count the graphics messages in a FreeRDP debug log
rds-bench agent     --queue DIR --runs DIR        run queued jobs inside the Remote Desktop session (Windows only)
rds-bench launch    EXE [ARG]...                  the agent's starter: waits for `go` on its input, starts EXE, prints its pid
";

/// The performance counters the agent records, one path per line.
#[cfg(any(windows, test))]
pub const COUNTERS: &str = include_str!("../counters.txt");

/// Largest test PDF `make-pdf` writes: the file grows by about 4 KB a page.
const MAX_PAGES: u32 = 10_000;

/// A usage or I/O failure, printed as one line, with the exit code to end with.
#[derive(Debug)]
struct Failure {
    code: u8,
    message: String,
}

fn usage(message: impl Into<String>) -> Failure {
    Failure { code: 2, message: message.into() }
}

fn io_failure(what: &str, path: &Path, err: &std::io::Error) -> Failure {
    Failure { code: 1, message: format!("{what} {}: {err}", path.display()) }
}

fn main() -> ExitCode {
    let mut args = Vec::new();
    for arg in std::env::args_os().skip(1) {
        match arg.into_string() {
            Ok(a) => args.push(a),
            Err(bad) => {
                err!("rds-bench: `{}` is not valid UTF-8", bad.to_string_lossy());
                return ExitCode::from(2);
            }
        }
    }
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(f) => {
            // A message that already names the tool is printed as it is.
            let prefix = if f.message.starts_with("rds-bench ") { "" } else { "rds-bench: " };
            let _ = writeln!(std::io::stderr().lock(), "{prefix}{}", f.message);
            ExitCode::from(f.code)
        }
    }
}

fn run(args: &[String]) -> Result<(), Failure> {
    let (command, rest) = match args.split_first() {
        Some((c, rest)) => (c.as_str(), rest),
        None => return Err(usage(format!("a command is required\n{USAGE}"))),
    };
    match command {
        "--help" | "-h" | "help" => {
            {
                use std::io::Write as _;
                let _ = write!(std::io::stdout().lock(), "{USAGE}");
            }
            Ok(())
        }
        "make-pdf" => make_pdf(&Options::parse(rest)?),
        "enqueue" => enqueue(&Options::parse(rest)?),
        "agent" => agent(rest),
        "summarize" => summarize(rest),
        "soak-summary" => soak_summary(rest),
        "compare" => compare_runs(rest),
        "png-diff" => png_diff(rest),
        "gfx-log" => gfx_log(rest),
        "launch" => launch(rest),
        other => Err(usage(format!("unknown command `{other}`\n{USAGE}"))),
    }
}

#[cfg(windows)]
fn agent(args: &[String]) -> Result<(), Failure> {
    let options = Options::parse(args)?;
    options.only(&["queue", "runs"])?;
    let queue = PathBuf::from(options.required("queue")?);
    let runs = PathBuf::from(options.required("runs")?);
    agent::run(&queue, &runs).map_err(|message| Failure { code: 1, message })
}

#[cfg(not(windows))]
fn agent(_args: &[String]) -> Result<(), Failure> {
    Err(usage("rds-bench agent runs on Windows only"))
}

/// `--key value` pairs; a key given more than once keeps every value in order.
struct Options {
    values: BTreeMap<String, Vec<String>>,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self, Failure> {
        let mut values: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            let Some(key) = arg.strip_prefix("--") else {
                return Err(usage(format!("expected an option like `--pages`, got `{arg}`")));
            };
            let Some(value) = it.next() else {
                return Err(usage(format!("`--{key}` needs a value")));
            };
            values.entry(key.to_owned()).or_default().push(value.clone());
        }
        Ok(Self { values })
    }

    fn all(&self, key: &str) -> &[String] {
        self.values.get(key).map_or(&[], Vec::as_slice)
    }

    fn one(&self, key: &str) -> Result<Option<&str>, Failure> {
        match self.all(key) {
            [] => Ok(None),
            [value] => Ok(Some(value)),
            _ => Err(usage(format!("`--{key}` is given more than once"))),
        }
    }

    fn required(&self, key: &str) -> Result<&str, Failure> {
        self.one(key)?.ok_or_else(|| usage(format!("`--{key}` is required")))
    }

    /// Fails on a key no command reads, so a typo is not silently ignored.
    fn only(&self, allowed: &[&str]) -> Result<(), Failure> {
        match self.values.keys().find(|k| !allowed.contains(&k.as_str())) {
            Some(key) => Err(usage(format!("unknown option `--{key}`; allowed: --{}", allowed.join(", --")))),
            None => Ok(()),
        }
    }
}

fn make_pdf(options: &Options) -> Result<(), Failure> {
    options.only(&["pages", "out"])?;
    let pages_text = options.required("pages")?;
    let pages = match pages_text.parse::<u32>() {
        Ok(n) if (1..=MAX_PAGES).contains(&n) => n,
        _ => return Err(usage(format!("`--pages` must be a whole number from 1 to {MAX_PAGES}, got `{pages_text}`"))),
    };
    let out = PathBuf::from(options.required("out")?);
    write_atomically(&out, &pdf::bench_pdf(pages))
}

fn enqueue(options: &Options) -> Result<(), Failure> {
    options.only(&[
        "queue",
        "app",
        "exe",
        "pdf",
        "client",
        "id",
        "env",
        "arg",
        "kind",
        "control-cli",
        "close",
        "title",
        "modifiers",
        "affinity",
        "cycles",
        "cycle-minutes",
    ])?;
    let job = job_from(options)?;
    let queue = PathBuf::from(options.required("queue")?);
    let text = serde_json::to_string_pretty(&job).map_err(|e| Failure { code: 1, message: format!("job: {e}") })?;
    let path = queue.join(job.file_name());
    // An id the agent has taken already (running or done) would be refused there; say so here.
    for taken in [queue.join("running").join(job.file_name()), queue.join("done").join(job.file_name())] {
        if taken.exists() {
            return Err(usage(format!("{} exists: the id `{}` was used already; give the job a new `--id`", taken.display(), job.id)));
        }
    }
    write_new(&path, text.as_bytes())?;
    out!("{}", path.display());
    Ok(())
}

fn job_from(options: &Options) -> Result<Job, Failure> {
    let app = options.required("app")?.to_owned();
    let id = match options.one("id")? {
        Some(id) => id.to_owned(),
        None => format!("{app}-{}", chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).format("%Y%m%dT%H%M%S%3fZ")),
    };
    if !job::valid_id(&id) {
        return Err(usage(format!("`--id` may hold only letters, digits, `-`, `_` and `.`, got `{id}`")));
    }
    let mut env = BTreeMap::new();
    for pair in options.all("env") {
        let Some((key, value)) = pair.split_once('=').filter(|(k, _)| !k.is_empty()) else {
            return Err(usage(format!("`--env` takes KEY=VALUE, got `{pair}`")));
        };
        env.insert(key.to_owned(), value.to_owned());
    }
    let modifiers = options.all("modifiers").to_vec();
    let affinity = match options.one("affinity")? {
        None => None,
        Some(text) => Some(
            text.parse::<u32>().map_err(|_| usage(format!("`--affinity` takes a number of processors, 1 to {}, got `{text}`", job::MAX_AFFINITY)))?,
        ),
    };
    let kind = kind_from(options)?;
    job::check_options(&kind, &modifiers, affinity).map_err(usage)?;
    Ok(Job {
        id,
        app,
        exe: PathBuf::from(options.required("exe")?),
        args: options.all("arg").to_vec(),
        env,
        pdf: PathBuf::from(options.required("pdf")?),
        client: options.required("client")?.to_owned(),
        plan: Plan::default(),
        kind,
        force_close: match options.one("close")? {
            None | Some("polite") => false,
            Some("force") => true,
            Some(other) => return Err(usage(format!("`--close` takes `polite` or `force`, got `{other}`"))),
        },
        title: options.one("title")?.map(str::to_owned),
        modifiers,
        affinity,
    })
}

fn kind_from(options: &Options) -> Result<JobKind, Failure> {
    let kind = options.one("kind")?.unwrap_or("scroll");
    // Only a soak has cycles; given to another kind they would be silently ignored.
    if kind != "soak"
        && let Some(key) = ["cycles", "cycle-minutes"].into_iter().find(|k| !options.all(k).is_empty())
    {
        return Err(usage(format!("`--{key}` is for `--kind soak` only")));
    }
    match (kind, options.one("control-cli")?) {
        ("scroll", cli) => Ok(JobKind::Scroll { control_cli: cli.map(PathBuf::from) }),
        ("screenshot", Some(cli)) => Ok(JobKind::Screenshot { control_cli: PathBuf::from(cli) }),
        ("screenshot", None) => Err(usage("`--kind screenshot` needs `--control-cli PATH` (mpdf-cli)")),
        ("soak", Some(cli)) => {
            let number = |key: &str| -> Result<u32, Failure> {
                let text = options.required(key)?;
                text.parse().map_err(|_| usage(format!("`--{key}` takes a whole number, got `{text}`")))
            };
            let (cycles, cycle_minutes) = (number("cycles")?, number("cycle-minutes")?);
            job::check_soak(cycles, cycle_minutes).map_err(usage)?;
            Ok(JobKind::Soak { control_cli: PathBuf::from(cli), cycles, cycle_minutes })
        }
        ("soak", None) => Err(usage("`--kind soak` needs `--control-cli PATH` (mpdf-cli)")),
        (other, _) => Err(usage(format!("`--kind` is `scroll`, `screenshot` or `soak`, got `{other}`"))),
    }
}

/// Positional arguments only: a stray `--option` is a usage error, not a path.
fn positional<'a>(command: &str, args: &'a [String], wanted: &str, count: std::ops::RangeInclusive<usize>) -> Result<&'a [String], Failure> {
    if let Some(option) = args.iter().find(|a| a.starts_with("--")) {
        return Err(usage(format!("`{command}` takes no options, got `{option}`; usage: rds-bench {command} {wanted}")));
    }
    if !count.contains(&args.len()) {
        return Err(usage(format!("usage: rds-bench {command} {wanted}")));
    }
    Ok(args)
}

/// Reads a file of at most `limit` bytes; files from the server are not trusted to be small.
fn read_bytes(path: &Path, limit: u64) -> Result<Vec<u8>, Failure> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).map_err(|e| io_failure("cannot read", path, &e))?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes).map_err(|e| io_failure("cannot read", path, &e))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > limit {
        return Err(Failure { code: 1, message: format!("{} is larger than {} MiB", path.display(), limit / (1024 * 1024)) });
    }
    Ok(bytes)
}

fn read_text(path: &Path, limit: u64) -> Result<String, Failure> {
    String::from_utf8(read_bytes(path, limit)?).map_err(|_| Failure { code: 1, message: format!("{} is not UTF-8 text", path.display()) })
}

/// Small JSON files of a run (`job.json`, `phases.json`, `tags.json`, `summary.json`).
const MAX_JSON_BYTES: u64 = 4 * 1024 * 1024;

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, Failure> {
    let text = read_text(path, MAX_JSON_BYTES)?;
    serde_json::from_str(&text).map_err(|e| Failure { code: 1, message: format!("{}: {e}", path.display()) })
}

/// What `summarize` reads from `tags.json`; the agent writes more, which is ignored here.
#[derive(serde::Deserialize)]
struct Tags {
    session_dwm_pid: Option<u32>,
    #[serde(default)]
    session_name: Option<String>,
}

fn summarize(args: &[String]) -> Result<(), Failure> {
    let [dir] = positional("summarize", args, "RUN_DIR", 1..=1)? else {
        return Err(usage("usage: rds-bench summarize RUN_DIR"));
    };
    let dir = Path::new(dir);
    // The agent names a run folder `<id>.partial` until the run has ended; its files may still
    // be followed by an error.
    let real = std::fs::canonicalize(dir).map_err(|e| io_failure("cannot open", dir, &e))?;
    if real.file_name().is_some_and(|n| n.to_string_lossy().ends_with(".partial")) {
        return Err(Failure {
            code: 1,
            message: format!(
                "{} is a run still under way (or one whose error could not be written); summarise it once it has its own name",
                dir.display()
            ),
        });
    }
    // The agent leaves error.txt when a run failed or was stopped; its numbers are not used, and
    // the run is summarised as invalid with that reason whatever else it left.
    let error_path = dir.join("error.txt");
    if error_path.exists() {
        return summarize_failed_run(dir, read_text(&error_path, MAX_JSON_BYTES)?.trim().to_owned());
    }
    measured_summary(dir, None)
}

/// The warm-up `soak-summary` leaves out unless told otherwise.
const DEFAULT_WARMUP_MINUTES: u32 = 60;

/// Prints the verdict of a soak run ([`soak::SoakVerdict`]) from its `soak.csv` and pictures.
/// Fails (exit 1) when the soak is not flat or the run failed (`error.txt`), after printing it.
fn soak_summary(args: &[String]) -> Result<(), Failure> {
    let wanted = "RUN_DIR [--warmup-minutes N]";
    let (dir, options) = match args.split_first() {
        Some((dir, rest)) if !dir.starts_with("--") => (dir, Options::parse(rest)?),
        _ => return Err(usage(format!("usage: rds-bench soak-summary {wanted}"))),
    };
    options.only(&["warmup-minutes"])?;
    let warmup = match options.one("warmup-minutes")? {
        None => DEFAULT_WARMUP_MINUTES,
        Some(text) => text.parse().map_err(|_| usage(format!("`--warmup-minutes` takes a whole number, got `{text}`")))?,
    };
    let dir = Path::new(dir);
    let real = std::fs::canonicalize(dir).map_err(|e| io_failure("cannot open", dir, &e))?;
    if real.file_name().is_some_and(|n| n.to_string_lossy().ends_with(".partial")) {
        return Err(Failure { code: 1, message: format!("{} is a soak still under way; judge it once it has its own name", dir.display()) });
    }
    let job: Job = read_json(&dir.join("job.json"))?;
    let JobKind::Soak { cycles, cycle_minutes, .. } = job.kind else {
        return Err(Failure { code: 1, message: format!("{} is not a soak run", dir.display()) });
    };
    // The run folder is not trusted: its cycle count sizes the picture comparison.
    job::check_soak(cycles, cycle_minutes).map_err(|why| Failure { code: 1, message: format!("{}: {why}", dir.join("job.json").display()) })?;
    // A soak that failed says why, also when it failed before it wrote its rows.
    let error_path = dir.join("error.txt");
    if error_path.exists() {
        let why = read_text(&error_path, MAX_JSON_BYTES)?;
        return Err(Failure { code: 1, message: format!("the soak failed: {}", why.trim()) });
    }
    let csv_path = dir.join("soak.csv");
    let rows = soak::parse_soak_csv(&read_text(&csv_path, counters::MAX_CSV_BYTES)?)
        .map_err(|e| Failure { code: 1, message: format!("{}: {e}", csv_path.display()) })?;
    let (diffs, mut notes) = soak::picture_diffs(dir, cycles);
    let cycles_path = dir.join("cycles.csv");
    let checked = soak::check_cycles(&read_text(&cycles_path, counters::MAX_CSV_BYTES)?, cycles);
    notes.extend(checked.reasons.iter().cloned());
    if checked.reconnects == 0 {
        notes.push("no cycle after the first followed a disconnect, so no picture after a reconnect was checked".into());
    }
    for note in &notes {
        err!("rds-bench: {note}");
    }
    let verdict = soak::verdict(&rows, warmup, &diffs, &checked, cycles.saturating_mul(cycle_minutes));
    let text = serde_json::to_string_pretty(&verdict).map_err(|e| Failure { code: 1, message: format!("verdict: {e}") })?;
    out!("{text}");
    if !verdict.flat {
        return Err(Failure { code: 1, message: "the soak is not flat".into() });
    }
    Ok(())
}

/// The summary of the files a run recorded, marked `invalid` with the reason, if one is given.
fn measured_summary(dir: &Path, invalid: Option<String>) -> Result<(), Failure> {
    let counters_path = dir.join("counters.csv");
    let job: Job = read_json(&dir.join("job.json"))?;
    let phases: summary::Phases = read_json(&dir.join("phases.json"))?;
    let csv = read_text(&counters_path, counters::MAX_CSV_BYTES)?;
    let samples = counters::parse_typeperf(&csv).map_err(|e| Failure { code: 1, message: format!("{}: {e}", counters_path.display()) })?;
    let foreign_names = counters::english_counters(csv.lines().next().unwrap_or_default()).err();
    // tags.json, job.csv and run.json may be absent; the summary then names them in `missing`.
    let tags_path = dir.join("tags.json");
    let (dwm_pid, name) = if tags_path.exists() {
        let tags = read_json::<Tags>(&tags_path)?;
        (tags.session_dwm_pid, tags.session_name)
    } else {
        (None, None)
    };
    let session = summary::Session { dwm_pid, name };
    let job_path = dir.join("job.csv");
    let readings = if job_path.exists() {
        summary::parse_job_csv(&read_text(&job_path, counters::MAX_CSV_BYTES)?)
            .map_err(|e| Failure { code: 1, message: format!("{}: {e}", job_path.display()) })?
    } else {
        Vec::new()
    };
    let mut result = summary::summarize(&samples, &phases, &job.app, &job.client, &session, &readings);
    result.painter = painter_summary(dir, &phases, csv.lines().next().unwrap_or_default(), &mut result.missing)?;
    result.missing.extend(foreign_names);
    result.invalid = invalid.or(result.invalid);
    with_identity(dir, &mut result)?;
    write_summary(dir, &result)
}

/// The CPU painter's summary from the run's `mpdf.log`, read on the log's clock (UTC) by the bias
/// in typeperf's `header`. A run without the log (Acrobat, a log mPDF did not write) has none
/// and is not short of anything; a log whose lines cannot be placed in time names why in
/// `missing`. The log may end in a cut-off character (the agent copies a bounded part of it).
fn painter_summary(
    dir: &Path,
    phases: &summary::Phases,
    header: &str,
    missing: &mut Vec<String>,
) -> Result<Option<painter_log::PainterSummary>, Failure> {
    let path = dir.join("mpdf.log");
    if !path.exists() {
        return Ok(None);
    }
    // A log too large or unreadable costs the painter numbers, not the run's other numbers.
    let log = match read_bytes(&path, painter_log::MAX_LOG_BYTES) {
        Ok(log) => log,
        Err(e) => {
            missing.push(format!("the painter lines: {}", e.message));
            return Ok(None);
        }
    };
    let Some(utc) = painter_log::phases_in_utc(phases, header) else {
        missing.push("the time zone bias in counters.csv's header, so mpdf.log's painter lines cannot be placed in the phases".into());
        return Ok(None);
    };
    Ok(painter_log::parse(&String::from_utf8_lossy(&log), &utc))
}

/// For a run with an `error.txt`, the summary of what it recorded; when that cannot be read (a
/// cut-off counters.csv), still a summary marked invalid with the agent's reason.
fn summarize_failed_run(dir: &Path, why: String) -> Result<(), Failure> {
    match measured_summary(dir, Some(why.clone())) {
        Ok(()) => Ok(()),
        Err(e) => {
            let mut result =
                summary::RunSummary { invalid: Some(why), missing: vec![format!("the recorded files: {}", e.message)], ..Default::default() };
            // A run that failed early may lack even run.json; it is invalid either way.
            if let Err(e) = with_identity(dir, &mut result) {
                result.missing.push(e.message);
            }
            write_summary(dir, &result)
        }
    }
}

/// Copies the run's id and fingerprint from `run.json` into its summary, or names the file in
/// `missing` when the run has none.
fn with_identity(dir: &Path, result: &mut summary::RunSummary) -> Result<(), Failure> {
    let path = dir.join(identity::RUN_FILE);
    if !path.exists() {
        result.missing.push(format!("{} (the run's id and setup)", identity::RUN_FILE));
        return Ok(());
    }
    // A run.json written by an older agent lacks fields added since (the PDF's path, the
    // machine): its numbers are still summarised, with its id, but without a fingerprint, so
    // `compare`, which reads run.json itself, refuses it rather than group it by a guess.
    let text = read_text(&path, MAX_JSON_BYTES)?;
    match serde_json::from_str::<identity::RunIdentity>(&text) {
        Ok(run) => {
            result.run_id = Some(run.run_id);
            result.fingerprint = Some(run.fingerprint);
        }
        Err(e) => {
            #[derive(serde::Deserialize)]
            struct OlderRun {
                run_id: String,
            }
            let older: OlderRun = serde_json::from_str(&text).map_err(|_| Failure { code: 1, message: format!("{}: {e}", path.display()) })?;
            result.run_id = Some(older.run_id);
            result.missing.push(format!("the setup in {} (written by an older agent: {e}), so the run is not compared", identity::RUN_FILE));
        }
    }
    Ok(())
}

fn write_summary(dir: &Path, result: &summary::RunSummary) -> Result<(), Failure> {
    let text = serde_json::to_string_pretty(result).map_err(|e| Failure { code: 1, message: format!("summary: {e}") })?;
    write_atomically(&dir.join("summary.json"), text.as_bytes())?;
    out!("{text}");
    Ok(())
}

fn compare_runs(args: &[String]) -> Result<(), Failure> {
    let dirs = positional("compare", args, "RUN_DIR RUN_DIR...", 2..=usize::MAX)?;
    // The same run given twice would pass the gate with no spread at all.
    let mut seen = Vec::new();
    for d in dirs {
        let real = std::fs::canonicalize(d).map_err(|e| io_failure("cannot open", Path::new(d), &e))?;
        if seen.contains(&real) {
            return Err(usage(format!("`{d}` is given more than once; compare different runs")));
        }
        seen.push(real);
    }
    let runs = dirs.iter().map(|d| read_json::<summary::RunSummary>(&Path::new(d).join("summary.json"))).collect::<Result<Vec<_>, _>>()?;
    // Read from run.json, not the summary, which may be older than the folder's files. A run
    // without one cannot show that it measured the same setup as the others.
    let identities = dirs
        .iter()
        .map(|d| {
            let path = Path::new(d).join(identity::RUN_FILE);
            if !path.exists() {
                return Err(Failure { code: 1, message: format!("{d} has no {}: its setup is unknown, so it is not compared", identity::RUN_FILE) });
            }
            Ok((d.clone(), read_json::<identity::RunIdentity>(&path)?))
        })
        .collect::<Result<Vec<_>, _>>()?;
    identity::check_group(&identities).map_err(|why| Failure { code: 1, message: format!("these runs are not one group: {why}") })?;
    // The numbers compared are the summaries': each must be the summary of its folder's run.
    for ((dir, run), summary) in identities.iter().zip(&runs) {
        if summary.run_id.as_ref() != Some(&run.run_id) || summary.fingerprint.as_ref() != Some(&run.fingerprint) {
            return Err(Failure {
                code: 1,
                message: format!("{dir}/summary.json is not the summary of the run in {dir}/run.json; run `rds-bench summarize {dir}` again"),
            });
        }
    }
    // error.txt decides even when it came after the summary was written.
    let invalid: Vec<String> = dirs
        .iter()
        .zip(&runs)
        .filter_map(|(d, r)| {
            let late = Path::new(d).join("error.txt").exists().then(|| "the run failed (error.txt) after it was summarised".to_owned());
            r.invalid.clone().or(late).map(|why| format!("{d}: {why}"))
        })
        .collect();
    if !invalid.is_empty() {
        for line in &invalid {
            out!("invalid run {line}");
        }
        return Err(Failure { code: 1, message: format!("{} of the runs are invalid; leave them out or run them again", invalid.len()) });
    }
    let verdicts = compare::repeatable(&runs);
    for v in &verdicts {
        let spread = v.spread.map_or_else(|| "n/a".to_owned(), |s| format!("{:.1} %", s * 100.0));
        let step = v.step.map_or_else(String::new, |s| format!(", counter step {s:.2}"));
        out!(
            "{}: spread {spread}{step}, {}",
            v.metric,
            match (v.ok, v.spread) {
                (true, _) => "ok",
                (false, Some(_)) => "too wide",
                (false, None) => "missing in a run, or not comparable",
            }
        );
    }
    // The per-frame costs, shown for reading; they do not decide.
    for info in compare::informational(&runs) {
        let values: Vec<String> = info.values.iter().map(|v| v.map_or_else(|| "n/a".to_owned(), |v| format!("{v:.2}"))).collect();
        let spread = info.spread.map_or_else(|| "n/a".to_owned(), |s| format!("{:.1} %", s * 100.0));
        out!("{}: {} (spread {spread}, not gated)", info.metric, values.join(" "));
    }
    let ok = verdicts.iter().all(|v| v.ok);
    out!("repeatable: {}", if ok { "yes" } else { "no" });
    if ok {
        Ok(())
    } else {
        Err(Failure {
            code: 1,
            message: format!(
                "the runs are not repeatable: every metric must spread by less than {:.0} %, or differ by no more than its counter step",
                compare::MAX_SPREAD * 100.0
            ),
        })
    }
}

/// The longest go-ahead line read: `go`, a line end and some spaces.
const GO_LINE_MAX: u64 = 16;

/// The agent's starter. The agent puts this process into the run's job object before it writes
/// `go`, so the app it then starts, and everything the app starts, is in the job from its first
/// instruction. Prints the app's pid and returns; the app runs on. Without `go` (the agent ended
/// or failed to set up the job) nothing is started.
fn launch(args: &[String]) -> Result<(), Failure> {
    let Some((exe, rest)) = args.split_first() else {
        return Err(usage("usage: rds-bench launch EXE [ARG]..."));
    };
    // `go` and a line end; reading is capped so endless input without one cannot grow the buffer.
    let mut line = Vec::new();
    {
        use std::io::{BufRead as _, Read as _};
        std::io::stdin()
            .lock()
            .take(GO_LINE_MAX)
            .read_until(b'\n', &mut line)
            .map_err(|e| Failure { code: 1, message: format!("launch: cannot read the go-ahead: {e}") })?;
    }
    if line.trim_ascii() != b"go" {
        return Err(Failure { code: 1, message: "launch: no go-ahead, nothing started".into() });
    }
    let mut child = std::process::Command::new(exe)
        .args(rest)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| Failure { code: 1, message: format!("cannot start {exe}: {e}") })?;
    // The agent finds the app by this pid; without it the app would run where no run sees it.
    let printed = {
        use std::io::Write as _;
        let mut stdout = std::io::stdout().lock();
        writeln!(stdout, "{}", child.id()).and_then(|()| stdout.flush())
    };
    if let Err(e) = printed {
        let _ = child.kill();
        return Err(Failure { code: 1, message: format!("launch: cannot report the pid of {exe}, so it was ended again: {e}") });
    }
    Ok(())
}

fn png_diff(args: &[String]) -> Result<(), Failure> {
    let [a, b] = positional("png-diff", args, "A.png B.png", 2..=2)? else {
        return Err(usage("usage: rds-bench png-diff A.png B.png"));
    };
    let diff = png_diff::compare(Path::new(a), Path::new(b)).map_err(|message| Failure { code: 1, message })?;
    out!("max {}, {} pixels differ", diff.max_channel, diff.pixels_differing);
    Ok(())
}

fn gfx_log(args: &[String]) -> Result<(), Failure> {
    let [file] = positional("gfx-log", args, "FILE", 1..=1)? else {
        return Err(usage("usage: rds-bench gfx-log FILE"));
    };
    let path = Path::new(file);
    // A debug log may hold bytes from the server that are not UTF-8; they cannot name a PDU.
    let bytes = read_bytes(path, gfx_log::MAX_LOG_BYTES)?;
    for (name, n) in gfx_log::count(&String::from_utf8_lossy(&bytes)) {
        out!("{name}: {n}");
    }
    Ok(())
}

/// Writes `bytes` to a new temporary file beside `path` and returns its path. The name starts
/// with `.` and does not end in `.json`, so the agent skips it while it is written; it carries
/// the process id and a counter and is created exclusively, so two writers never share one.
fn write_temp(path: &Path, bytes: &[u8]) -> Result<PathBuf, Failure> {
    use std::io::Write as _;
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let Some(name) = path.file_name() else {
        return Err(usage(format!("`{}` names no file", path.display())));
    };
    let mut temp_name = std::ffi::OsString::from(".");
    temp_name.push(name);
    temp_name.push(format!(".{}-{}.tmp", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let temp = path.with_file_name(temp_name);
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&temp).map_err(|e| io_failure("cannot create", &temp, &e))?;
    if let Err(e) = file.write_all(bytes) {
        drop(file);
        let _ = std::fs::remove_file(&temp);
        return Err(io_failure("cannot write", &temp, &e));
    }
    Ok(temp)
}

/// Writes a temporary file beside `path`, then renames it over `path`, so a reader never sees a
/// half-written file.
fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), Failure> {
    let temp = write_temp(path, bytes)?;
    std::fs::rename(&temp, path).map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        io_failure("cannot rename into", path, &e)
    })
}

/// Like [`write_atomically`], but refuses to replace a file already at `path`: a queued job with
/// the same id would otherwise be lost without a word. A hard link appears whole and fails when
/// the name is taken.
fn write_new(path: &Path, bytes: &[u8]) -> Result<(), Failure> {
    let temp = write_temp(path, bytes)?;
    let linked = std::fs::hard_link(&temp, path);
    let _ = std::fs::remove_file(&temp);
    match linked {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(Failure { code: 1, message: format!("{} already exists; give the job a new `--id`", path.display()) })
        }
        Err(e) => Err(io_failure("cannot create", path, &e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn enqueue_writes_a_job_file_the_agent_can_read() {
        let dir = std::env::temp_dir().join(format!("rds-bench-enqueue-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let queue = dir.to_str().unwrap();
        let args = strings(&[
            "enqueue",
            "--queue",
            queue,
            "--app",
            "mpdf",
            "--exe",
            "C:/b/mpdf.exe",
            "--pdf",
            "C:/b/bench.pdf",
            "--client",
            "mstsc",
            "--id",
            "run-1",
            "--env",
            "A=1",
            "--arg",
            "--zoom",
            "--arg",
            "100",
            "--kind",
            "screenshot",
            "--control-cli",
            "C:/b/mpdf-cli.exe",
        ]);
        assert!(run(&args).is_ok());
        let text = std::fs::read_to_string(dir.join("run-1.json")).unwrap();
        let job: Job = serde_json::from_str(&text).unwrap();
        assert_eq!(job.args, ["--zoom", "100"]);
        assert_eq!(job.env.get("A").map(String::as_str), Some("1"));
        assert_eq!(job.kind, JobKind::Screenshot { control_cli: PathBuf::from("C:/b/mpdf-cli.exe") });
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temporary file is left behind");
        // The same id again is refused and the queued job stays as it was.
        let mut again = args.clone();
        let pdf = again.iter().position(|a| a == "C:/b/bench.pdf").unwrap();
        again[pdf] = "C:/b/other.pdf".into();
        assert!(matches!(run(&again), Err(Failure { code: 1, ref message }) if message.contains("already exists")));
        assert_eq!(std::fs::read_to_string(dir.join("run-1.json")).unwrap(), text);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temporary file is left behind");
        // An id the agent has taken (its job file now in done/) is refused too.
        std::fs::create_dir_all(dir.join("done")).unwrap();
        std::fs::rename(dir.join("run-1.json"), dir.join("done").join("run-1.json")).unwrap();
        assert!(matches!(run(&again), Err(Failure { code: 2, ref message }) if message.contains("used already")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn bad_arguments_are_usage_errors() {
        for args in [
            &["make-pdf", "--pages", "0", "--out", "x.pdf"][..],
            &["make-pdf", "--pages", "2", "--out", "x.pdf", "--colour", "red"],
            &["enqueue", "--queue", "q", "--app", "a", "--exe", "e", "--pdf", "p", "--client", "c", "--id", "../x"],
            &["enqueue", "--queue", "q", "--app", "a", "--exe", "e", "--pdf", "p", "--client", "c", "--kind", "screenshot"],
            &["summarize"],
            &["summarize", "a", "b"],
            &["compare", "only-one"],
            &["png-diff", "--out", "x"],
            &["gfx-log"],
        ] {
            assert!(matches!(run(&strings(args)), Err(Failure { code: 2, .. })), "{args:?}");
        }
    }

    #[test]
    fn close_takes_polite_or_force() {
        let base = ["--queue", "q", "--app", "a", "--exe", "e", "--pdf", "p", "--client", "c"];
        let job = |extra: &[&str]| job_from(&Options::parse(&strings(&[&base[..], extra].concat())).unwrap());
        assert!(!job(&[]).unwrap().force_close);
        assert!(!job(&["--close", "polite"]).unwrap().force_close);
        assert!(job(&["--close", "force"]).unwrap().force_close);
        assert!(matches!(job(&["--close", "now"]), Err(Failure { code: 2, .. })));
    }

    #[test]
    fn only_ctrl_and_one_to_sixty_four_processors_are_accepted() {
        let base = ["--queue", "q", "--app", "a", "--exe", "e", "--pdf", "p", "--client", "c"];
        let job = |extra: &[&str]| job_from(&Options::parse(&strings(&[&base[..], extra].concat())).unwrap());
        assert!(job(&["--modifiers", "ctrl", "--affinity", "1"]).is_ok());
        for bad in [&["--modifiers", "alt"][..], &["--affinity", "0"], &["--affinity", "65"]] {
            assert!(job(bad).is_err(), "{bad:?}");
        }
        let limited = job(&["--modifiers", "ctrl", "--affinity", "64"]).unwrap();
        assert_eq!((limited.modifiers, limited.affinity), (vec!["ctrl".to_owned()], Some(64)));
        let plain = job(&[]).unwrap();
        assert_eq!((plain.modifiers, plain.affinity), (Vec::<String>::new(), None));
        // A scroll job may name the CLI it asks for mPDF's state with.
        assert!(job(&["--modifiers", "ctrl", "--kind", "soak", "--control-cli", "c", "--cycles", "2", "--cycle-minutes", "4"]).is_err());
        let checked = job(&["--control-cli", "C:/b/mpdf-cli.exe"]).unwrap();
        assert_eq!(checked.kind, JobKind::Scroll { control_cli: Some(PathBuf::from("C:/b/mpdf-cli.exe")) });
    }

    #[test]
    fn a_soak_job_needs_its_cli_and_cycles() {
        let base = ["--queue", "q", "--app", "a", "--exe", "e", "--pdf", "p", "--client", "c"];
        let job = |extra: &[&str]| job_from(&Options::parse(&strings(&[&base[..], extra].concat())).unwrap());
        let soak = job(&["--kind", "soak", "--control-cli", "C:/b/mpdf-cli.exe", "--cycles", "24", "--cycle-minutes", "20"]).unwrap();
        assert_eq!(soak.kind, JobKind::Soak { control_cli: PathBuf::from("C:/b/mpdf-cli.exe"), cycles: 24, cycle_minutes: 20 });
        for bad in [
            &["--kind", "soak", "--cycles", "24", "--cycle-minutes", "20"][..],
            &["--kind", "soak", "--control-cli", "x", "--cycle-minutes", "20"],
            &["--kind", "soak", "--control-cli", "x", "--cycles", "24"],
            &["--kind", "soak", "--control-cli", "x", "--cycles", "1", "--cycle-minutes", "20"],
            &["--kind", "soak", "--control-cli", "x", "--cycles", "73", "--cycle-minutes", "20"],
            &["--kind", "soak", "--control-cli", "x", "--cycles", "two", "--cycle-minutes", "20"],
            // Cycles on another kind would be ignored without a word.
            &["--cycles", "24"],
            &["--kind", "screenshot", "--control-cli", "x", "--cycle-minutes", "20"],
        ] {
            assert!(matches!(job(bad), Err(Failure { code: 2, .. })), "{bad:?}");
        }
    }

    fn write_png(path: &Path, rgba: &[u8; 16]) {
        let file = std::fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), 2, 2);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header().unwrap().write_image_data(rgba).unwrap();
    }

    /// A soak run of three cycles with both pictures, and two hours of flat rows.
    fn write_soak(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        let args = strings(&[
            "--app",
            "mpdf",
            "--exe",
            "e",
            "--pdf",
            "p",
            "--client",
            "mstsc",
            "--id",
            "s",
            "--kind",
            "soak",
            "--control-cli",
            "cli",
            "--cycles",
            "3",
            "--cycle-minutes",
            "40",
        ]);
        std::fs::write(dir.join("job.json"), serde_json::to_string(&job_from(&Options::parse(&args).unwrap()).unwrap()).unwrap()).unwrap();
        let mut csv = format!("{}\n", soak::SOAK_CSV_HEADER);
        for minute in 0..120 {
            csv.push_str(&format!("12/04/2026 {:02}:{:02}:00.000,500,300,400,{}\n", 20 + minute / 60, minute % 60, 200 * soak::MIB));
        }
        std::fs::write(dir.join("soak.csv"), csv).unwrap();
        let mut cycles = format!("{}\n", soak::CYCLES_CSV_HEADER);
        for cycle in 1..=3 {
            cycles.push_str(&format!("{cycle},p,s,0.5,300,true,true,ok,{},true,\n", cycle > 1));
        }
        std::fs::write(dir.join("cycles.csv"), cycles).unwrap();
        for kind in soak::PICTURES {
            for cycle in 1..=3 {
                write_png(&dir.join(soak::picture_name(kind, cycle)), &[7; 16]);
            }
        }
    }

    #[test]
    fn soak_summary_passes_a_flat_soak_and_fails_a_changed_picture() {
        let root = std::env::temp_dir().join(format!("rds-bench-soak-{}", std::process::id()));
        let dir = root.join("soak-1");
        write_soak(&dir);
        let at = dir.to_str().unwrap();
        assert!(run(&strings(&["soak-summary", at, "--warmup-minutes", "60"])).is_ok());
        assert!(run(&strings(&["soak-summary", at])).is_ok());
        // A screen picture after a reconnect that differs fails the soak, as does a missing one.
        write_png(&dir.join(soak::picture_name("screen", 3)), &[8; 16]);
        assert!(matches!(run(&strings(&["soak-summary", at])), Err(Failure { code: 1, ref message }) if message.contains("not flat")));
        write_png(&dir.join(soak::picture_name("screen", 3)), &[7; 16]);
        std::fs::remove_file(dir.join(soak::picture_name("cycle", 2))).unwrap();
        assert!(matches!(run(&strings(&["soak-summary", at])), Err(Failure { code: 1, .. })));
        write_png(&dir.join(soak::picture_name("cycle", 2)), &[7; 16]);
        // A cycle that ended short of its notches fails the soak.
        let cycles = std::fs::read_to_string(dir.join("cycles.csv")).unwrap();
        std::fs::write(
            dir.join("cycles.csv"),
            cycles.replace("2,p,s,0.5,300,true,true,ok,true,true,", "2,p,s,0.5,120,true,true,ok,true,false,ended"),
        )
        .unwrap();
        assert!(matches!(run(&strings(&["soak-summary", at])), Err(Failure { code: 1, ref message }) if message.contains("not flat")));
        std::fs::write(dir.join("cycles.csv"), cycles).unwrap();
        // A screen that shows the same thing in every cycle, but not what mPDF drew, fails it.
        for cycle in 1..=3 {
            write_png(&dir.join(soak::picture_name("screen", cycle)), &[0; 16]);
        }
        assert!(matches!(run(&strings(&["soak-summary", at])), Err(Failure { code: 1, ref message }) if message.contains("not flat")));
        for cycle in 1..=3 {
            write_png(&dir.join(soak::picture_name("screen", cycle)), &[7; 16]);
        }
        assert!(run(&strings(&["soak-summary", at])).is_ok());
        // A soak that failed fails whatever its rows say.
        std::fs::write(dir.join("error.txt"), "the app went away in cycle 2\n").unwrap();
        assert!(matches!(run(&strings(&["soak-summary", at])), Err(Failure { code: 1, ref message }) if message.contains("went away")));
        // Also when it failed before writing its rows: the reason, not the missing file.
        std::fs::rename(dir.join("soak.csv"), dir.join("soak.bak")).unwrap();
        assert!(matches!(run(&strings(&["soak-summary", at])), Err(Failure { code: 1, ref message }) if message.contains("went away")));
        std::fs::rename(dir.join("soak.bak"), dir.join("soak.csv")).unwrap();
        std::fs::remove_file(dir.join("error.txt")).unwrap();
        // A hostile job.json cannot make it compare billions of pictures.
        let job = std::fs::read_to_string(dir.join("job.json")).unwrap();
        std::fs::write(dir.join("job.json"), job.replace(r#""cycles":3"#, r#""cycles":4294967295"#)).unwrap();
        let started = std::time::Instant::now();
        assert!(matches!(run(&strings(&["soak-summary", at])), Err(Failure { code: 1, ref message }) if message.contains("longer than")));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        std::fs::write(dir.join("job.json"), job).unwrap();
        for bad in [
            &["soak-summary"][..],
            &["soak-summary", "--warmup-minutes", "6"],
            &["soak-summary", at, "--warmup-minutes", "x"],
            &["soak-summary", at, "--colour", "red"],
        ] {
            assert!(matches!(run(&strings(bad)), Err(Failure { code: 2, .. })), "{bad:?}");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    fn job_json() -> String {
        let args = strings(&["--app", "mpdf", "--exe", "e", "--pdf", "p", "--client", "mstsc", "--id", "x"]);
        serde_json::to_string(&job_from(&Options::parse(&args).unwrap()).unwrap()).unwrap()
    }

    /// `run.json` with this id, for the default setup changed by `change`.
    fn write_identity(dir: &Path, run_id: &str, change: impl Fn(&mut identity::Fingerprint)) {
        let mut fingerprint = identity::Fingerprint {
            app: "mpdf".into(),
            exe: "C:\\bench\\mpdf.exe".into(),
            exe_sha256: "ab".into(),
            args: vec![],
            env: BTreeMap::new(),
            pdf: "C:\\bench\\bench.pdf".into(),
            pdf_sha256: "cd".into(),
            plan: Plan::default(),
            client: "mstsc".into(),
            os_build: Some("10.0.26100.1742".into()),
            host: "0123456789abcdef".into(),
            session: Some("rdp-tcp#0".into()),
            screen: [1920, 1080],
            modifiers: vec![],
            affinity: None,
            control: false,
        };
        change(&mut fingerprint);
        let run = identity::RunIdentity { run_id: run_id.into(), fingerprint };
        std::fs::write(dir.join(identity::RUN_FILE), serde_json::to_string(&run).unwrap()).unwrap();
    }

    /// A run folder with five seconds of counters: scroll 1..3, idle 3..5.
    fn write_run(dir: &Path, cpu: u64, encoding: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("job.json"), job_json()).unwrap();
        write_identity(dir, &dir.display().to_string(), |_| {});
        std::fs::write(
            dir.join("phases.json"),
            r#"{"scroll_start":"12/04/2026 14:00:01.000","scroll_end":"12/04/2026 14:00:03.000","idle_end":"12/04/2026 14:00:05.000"}"#,
        )
        .unwrap();
        std::fs::write(dir.join("tags.json"), r#"{"os_build":"10.0.26100.4652","session_dwm_pid":900,"session_name":"RDP-Tcp#0"}"#).unwrap();
        let mut csv = String::from(
            "\"(PDH-CSV 4.0) (UTC)(0)\",\"\\\\B\\RemoteFX Graphics(RDP-Tcp 0)\\Output Frames/Second\",\"\\\\B\\RemoteFX Graphics(RDP-Tcp 0)\\Average Encoding Time\"\r\n",
        );
        for s in 0..5 {
            csv.push_str(&format!("\"12/04/2026 14:00:0{s}.000\",\"30\",\"{encoding}\"\r\n"));
        }
        std::fs::write(dir.join("counters.csv"), csv).unwrap();
        // The job uses `cpu` % of a core throughout; GDI 120 at the first measured reading.
        let mut readings = String::from("time,cpu_ms,gdi,user,pids\n");
        for s in 0..5u64 {
            readings.push_str(&format!("12/04/2026 14:00:0{s}.000,{},{},40,4242\n", s * cpu * 10, 119 + s.min(2)));
        }
        std::fs::write(dir.join("job.csv"), readings).unwrap();
    }

    #[test]
    fn summarize_writes_a_summary_and_compare_judges_the_runs() {
        let root = std::env::temp_dir().join(format!("rds-bench-summarize-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        write_run(&a, 50, " ");
        write_run(&b, 51, " ");
        for dir in [&a, &b] {
            assert!(run(&strings(&["summarize", dir.to_str().unwrap()])).is_ok());
        }
        let summary: summary::RunSummary = serde_json::from_str(&std::fs::read_to_string(a.join("summary.json")).unwrap()).unwrap();
        assert_eq!(summary.scroll_cpu_core_pct, Some(50.0));
        assert_eq!(summary.output_fps, Some(30.0));
        assert_eq!((summary.gdi_first, summary.gdi_last), (Some(120.0), Some(121.0)));
        assert_eq!(summary.run_id.as_deref(), Some(a.display().to_string().as_str()));
        // Encoding time is blank in every row: `None`, so the runs cannot be called repeatable.
        assert_eq!(summary.encoding_ms, None);
        let compared = run(&strings(&["compare", a.to_str().unwrap(), b.to_str().unwrap()]));
        assert!(matches!(compared, Err(Failure { code: 1, .. })));

        // A run.json from an older agent (no `pdf`, no `host`) still gives a summary with the
        // run's id, but no fingerprint, and compare refuses the run.
        let older = root.join("older");
        write_run(&older, 50, " ");
        std::fs::write(
            older.join(identity::RUN_FILE),
            r#"{"run_id":"j0-mpdf-default-1-20261204T192020Z-11192","fingerprint":{"app":"mpdf","exe":"C:\\bench\\mpdf.exe"}}"#,
        )
        .unwrap();
        assert!(run(&strings(&["summarize", older.to_str().unwrap()])).is_ok());
        let summary: summary::RunSummary = serde_json::from_str(&std::fs::read_to_string(older.join("summary.json")).unwrap()).unwrap();
        assert_eq!(summary.run_id.as_deref(), Some("j0-mpdf-default-1-20261204T192020Z-11192"));
        assert_eq!((summary.fingerprint.is_none(), summary.scroll_cpu_core_pct), (true, Some(50.0)));
        assert!(summary.missing.iter().any(|m| m.contains("older agent")), "{:?}", summary.missing);
        assert!(matches!(run(&strings(&["compare", older.to_str().unwrap(), a.to_str().unwrap()])), Err(Failure { code: 1, .. })));
        // A run.json that is not a run's at all is still an error.
        std::fs::write(older.join(identity::RUN_FILE), r#"{"fingerprint":{}}"#).unwrap();
        assert!(matches!(run(&strings(&["summarize", older.to_str().unwrap()])), Err(Failure { code: 1, .. })));

        let missing = root.join("missing");
        std::fs::create_dir_all(&missing).unwrap();
        assert!(matches!(run(&strings(&["summarize", missing.to_str().unwrap()])), Err(Failure { code: 1, .. })));
        std::fs::write(missing.join("summary.json"), "{").unwrap();
        assert!(matches!(run(&strings(&["compare", missing.to_str().unwrap(), a.to_str().unwrap()])), Err(Failure { code: 1, .. })));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn summarize_reads_the_painter_lines_and_compare_allows_one_counter_step() {
        let root = std::env::temp_dir().join(format!("rds-bench-painter-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        write_run(&a, 50, "3");
        write_run(&b, 50, "4");
        for dir in [&a, &b] {
            assert!(run(&strings(&["summarize", dir.to_str().unwrap()])).is_ok());
        }
        let read = |dir: &Path| serde_json::from_str::<summary::RunSummary>(&std::fs::read_to_string(dir.join("summary.json")).unwrap()).unwrap();
        assert_eq!(read(&b).painter, None, "no log, no painter, and nothing missing for it");
        assert!(!read(&b).missing.iter().any(|m| m.contains("painter")), "{:?}", read(&b).missing);
        assert_eq!(read(&a).cpu_ms_per_output_frame, Some(50.0 * 10.0 / 30.0));
        // Encoding 3 ms against 4 ms is one counter step apart: repeatable.
        assert!(run(&strings(&["compare", a.to_str().unwrap(), b.to_str().unwrap()])).is_ok());

        // A scroll phase long enough for a painter line's 5 s (14:00:00 to 14:00:12, UTC by the
        // header's bias 0; the counters then fall short, which the painter does not mind): one
        // line whose period is inside, one after, and a character cut off at the end of the log.
        std::fs::write(
            a.join("phases.json"),
            r#"{"scroll_start":"12/04/2026 14:00:00.000","scroll_end":"12/04/2026 14:00:12.000","idle_end":"12/04/2026 14:00:15.000"}"#,
        )
        .unwrap();
        let mut log = b"2026-12-04T14:00:06.000Z DEBUG [main] diagnostics: software painter: 40 frames (0 unchanged), 1.5 ms each, p95 2.5 ms, 10.0 Mpx drawn, 20.0 Mpx presented\n\
2026-12-04T14:00:13.000Z DEBUG [main] diagnostics: software painter: 40 frames (0 unchanged), 9.0 ms each, p95 9.0 ms, 10.0 Mpx drawn, 20.0 Mpx presented\n"
            .to_vec();
        log.push(0xC3);
        std::fs::write(a.join("mpdf.log"), log).unwrap();
        assert!(run(&strings(&["summarize", a.to_str().unwrap()])).is_ok());
        let painter = read(&a).painter.unwrap();
        assert_eq!((painter.lines, painter.paint_ms_mean), (1, 1.5));

        // Without typeperf's bias the log cannot be placed in the phases: named, not guessed.
        let csv = std::fs::read_to_string(a.join("counters.csv")).unwrap().replace("(UTC)(0)", "(UTC)");
        std::fs::write(a.join("counters.csv"), csv).unwrap();
        assert!(run(&strings(&["summarize", a.to_str().unwrap()])).is_ok());
        let unplaced = read(&a);
        assert_eq!(unplaced.painter, None);
        assert!(unplaced.missing.iter().any(|m| m.contains("time zone bias")), "{:?}", unplaced.missing);

        // A log that cannot be read costs the painter numbers only; the run is still summarised.
        std::fs::remove_file(b.join("summary.json")).unwrap();
        std::fs::create_dir(b.join("mpdf.log")).unwrap();
        assert!(run(&strings(&["summarize", b.to_str().unwrap()])).is_ok());
        let unread = read(&b);
        assert_eq!((unread.painter, unread.output_fps), (None, Some(30.0)));
        assert!(unread.missing.iter().any(|m| m.starts_with("the painter lines")), "{:?}", unread.missing);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_run_with_an_error_is_summarized_as_invalid_and_not_compared() {
        let root = std::env::temp_dir().join(format!("rds-bench-invalid-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        write_run(&a, 50, "4");
        write_run(&b, 50, "4");
        std::fs::write(b.join("error.txt"), "stopped before notch 7 of 400: another window is under the cursor (pid 9); close first-run dialogs\n")
            .unwrap();
        for dir in [&a, &b] {
            assert!(run(&strings(&["summarize", dir.to_str().unwrap()])).is_ok());
        }
        let read = |dir: &Path| serde_json::from_str::<summary::RunSummary>(&std::fs::read_to_string(dir.join("summary.json")).unwrap()).unwrap();
        assert_eq!(read(&a).invalid, None);
        assert!(read(&b).invalid.unwrap().contains("pid 9"));
        let compared = run(&strings(&["compare", a.to_str().unwrap(), b.to_str().unwrap()]));
        assert!(matches!(compared, Err(Failure { code: 1, ref message }) if message.contains("invalid")), "{compared:?}");
        // A run that failed before it measured has only error.txt (and job.json): still a summary.
        let early = root.join("early");
        std::fs::create_dir_all(&early).unwrap();
        std::fs::write(early.join("error.txt"), "cannot start C:/x.exe: not found\n").unwrap();
        assert!(run(&strings(&["summarize", early.to_str().unwrap()])).is_ok());
        assert_eq!(read(&early).invalid.as_deref(), Some("cannot start C:/x.exe: not found"));
        // A run still under way is not summarised.
        let partial = root.join("run-9.partial");
        write_run(&partial, 50, "4");
        assert!(
            matches!(run(&strings(&["summarize", partial.to_str().unwrap()])), Err(Failure { code: 1, ref message }) if message.contains("under way"))
        );
        // One stopped while typeperf wrote: a cut-off counters.csv still gives the reason.
        std::fs::write(a.join("counters.csv"), "\"(PDH-CSV 4.0)\",\"\\\\h\\Pro").unwrap();
        std::fs::write(a.join("error.txt"), "typeperf did not finish within 20 s\n").unwrap();
        assert!(run(&strings(&["summarize", a.to_str().unwrap()])).is_ok());
        assert_eq!(read(&a).invalid.as_deref(), Some("typeperf did not finish within 20 s"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn compare_says_yes_for_runs_that_agree() {
        let root = std::env::temp_dir().join(format!("rds-bench-compare-{}", std::process::id()));
        let mut dirs = Vec::new();
        for (name, cpu) in [("a", 100.0), ("b", 102.0)] {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            write_identity(&dir, name, |_| {});
            let run: identity::RunIdentity = read_json(&dir.join(identity::RUN_FILE)).unwrap();
            let s = summary::RunSummary {
                scroll_cpu_core_pct: Some(cpu),
                output_fps: Some(30.0),
                encoding_ms: Some(5.0),
                run_id: Some(run.run_id),
                fingerprint: Some(run.fingerprint),
                ..Default::default()
            };
            std::fs::write(dir.join("summary.json"), serde_json::to_string(&s).unwrap()).unwrap();
            dirs.push(dir.to_str().unwrap().to_owned());
        }
        let mut args = vec!["compare".to_owned()];
        args.extend(dirs.iter().cloned());
        assert!(run(&args).is_ok());
        // Another setup in the group, one run copied to a second folder, or a run without its
        // run.json is refused.
        let b = Path::new(&dirs[1]);
        // A summary of another run copied into the folder is refused too.
        let a_summary = std::fs::read(Path::new(&dirs[0]).join("summary.json")).unwrap();
        let b_summary = std::fs::read(b.join("summary.json")).unwrap();
        std::fs::write(b.join("summary.json"), &a_summary).unwrap();
        let stale = run(&args);
        assert!(matches!(stale, Err(Failure { code: 1, ref message }) if message.contains("summarize")), "{stale:?}");
        std::fs::write(b.join("summary.json"), &b_summary).unwrap();
        write_identity(b, "b", |f| f.pdf_sha256 = "ef".into());
        let mixed = run(&args);
        assert!(matches!(mixed, Err(Failure { code: 1, ref message }) if message.contains("pdf_sha256 differ")), "{mixed:?}");
        write_identity(b, "a", |_| {});
        let copied = run(&args);
        assert!(matches!(copied, Err(Failure { code: 1, ref message }) if message.contains("same run")), "{copied:?}");
        std::fs::remove_file(b.join(identity::RUN_FILE)).unwrap();
        let unknown = run(&args);
        assert!(matches!(unknown, Err(Failure { code: 1, ref message }) if message.contains("setup is unknown")), "{unknown:?}");
        write_identity(b, "b", |_| {});
        // The same run twice, under two spellings, is refused rather than judged repeatable.
        let twice = format!("{}/../a", dirs[0]);
        let refused = run(&strings(&["compare", &dirs[0], &twice]));
        assert!(matches!(refused, Err(Failure { code: 2, ref message }) if message.contains("more than once")), "{refused:?}");
        // A run whose error.txt came after its summary is still refused.
        std::fs::write(Path::new(&dirs[1]).join("error.txt"), "the app did not close\n").unwrap();
        let late = run(&args);
        assert!(matches!(late, Err(Failure { code: 1, ref message }) if message.contains("invalid")), "{late:?}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn gfx_log_reads_a_log_that_is_not_utf8() {
        let path = std::env::temp_dir().join(format!("rds-bench-gfx-{}.log", std::process::id()));
        std::fs::write(&path, b"\xff\xfe RecvSolidFillPdu: surfaceId: 0\n").unwrap();
        assert!(run(&strings(&["gfx-log", path.to_str().unwrap()])).is_ok());
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(run(&strings(&["gfx-log", path.to_str().unwrap()])), Err(Failure { code: 1, .. })));
    }

    #[test]
    fn the_counter_list_has_one_path_per_line() {
        let lines: Vec<&str> = COUNTERS.lines().collect();
        assert_eq!(lines.len(), 9);
        assert!(lines.iter().all(|l| l.starts_with('\\')));
    }
}
