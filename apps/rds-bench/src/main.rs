//! rds-bench — measures mPDF and other PDF readers in Remote Desktop sessions.
//!
//! The Linux or Mac side makes the test PDF and queues jobs; the agent on the Windows server
//! runs them (wheel input, performance counters, screenshots) and the results are summarised
//! and compared afterwards. Nothing here opens a network connection: jobs and results move as
//! files in a shared folder.
//!
//! Usage: `rds-bench --help`, which prints `USAGE` below.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod job;
mod pdf;
mod schedule;

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use job::{Job, JobKind};
use schedule::Plan;

const USAGE: &str = "\
rds-bench make-pdf  --pages N --out FILE         write the synthetic test PDF (1 to 10000 pages)
rds-bench enqueue   --queue DIR --app NAME --exe PATH --pdf PATH --client NAME
                    [--id ID] [--env K=V]... [--arg A]... [--process NAME]...
                    [--kind scroll|screenshot] [--control-cli PATH]
                                                  write a job file into the agent's queue folder
rds-bench summarize | compare | png-diff | gfx-log  (not available in this build yet)
rds-bench agent                                   run queued jobs (Windows only)
";

/// The performance counters the agent records, one path per line.
#[cfg_attr(not(test), allow(dead_code, reason = "read by the Windows agent, which is not built yet"))]
pub const COUNTERS: &str = include_str!("../counters.txt");

/// Largest test PDF `make-pdf` writes: the file grows by about 4 KB a page.
const MAX_PAGES: u32 = 10_000;

/// A usage or I/O failure, printed as one line, with the exit code to end with.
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
                eprintln!("rds-bench: `{}` is not valid UTF-8", bad.to_string_lossy());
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
            print!("{USAGE}");
            Ok(())
        }
        "make-pdf" => make_pdf(&Options::parse(rest)?),
        "enqueue" => enqueue(&Options::parse(rest)?),
        "agent" => agent(rest),
        "summarize" | "compare" | "png-diff" | "gfx-log" => Err(usage(format!("`{command}` is not available in this build yet"))),
        other => Err(usage(format!("unknown command `{other}`\n{USAGE}"))),
    }
}

#[cfg(windows)]
fn agent(_args: &[String]) -> Result<(), Failure> {
    Err(usage("`agent` is not available in this build yet"))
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
    options.only(&["queue", "app", "exe", "pdf", "client", "id", "env", "arg", "process", "kind", "control-cli"])?;
    let job = job_from(options)?;
    let queue = PathBuf::from(options.required("queue")?);
    let text = serde_json::to_string_pretty(&job).map_err(|e| Failure { code: 1, message: format!("job: {e}") })?;
    let path = queue.join(job.file_name());
    write_atomically(&path, text.as_bytes())?;
    println!("{}", path.display());
    Ok(())
}

fn job_from(options: &Options) -> Result<Job, Failure> {
    let app = options.required("app")?.to_owned();
    let id = match options.one("id")? {
        Some(id) => id.to_owned(),
        None => format!("{app}-{}", chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).format("%Y%m%dT%H%M%S%3fZ")),
    };
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) || id.starts_with('.') {
        return Err(usage(format!("`--id` may hold only letters, digits, `-`, `_` and `.`, got `{id}`")));
    }
    let mut env = BTreeMap::new();
    for pair in options.all("env") {
        let Some((key, value)) = pair.split_once('=').filter(|(k, _)| !k.is_empty()) else {
            return Err(usage(format!("`--env` takes KEY=VALUE, got `{pair}`")));
        };
        env.insert(key.to_owned(), value.to_owned());
    }
    Ok(Job {
        id,
        app,
        exe: PathBuf::from(options.required("exe")?),
        args: options.all("arg").to_vec(),
        env,
        pdf: PathBuf::from(options.required("pdf")?),
        process_names: options.all("process").to_vec(),
        client: options.required("client")?.to_owned(),
        plan: Plan::default(),
        kind: kind_from(options)?,
    })
}

fn kind_from(options: &Options) -> Result<JobKind, Failure> {
    match (options.one("kind")?.unwrap_or("scroll"), options.one("control-cli")?) {
        ("scroll", None) => Ok(JobKind::Scroll),
        ("scroll", Some(_)) => Err(usage("`--control-cli` belongs to `--kind screenshot`")),
        ("screenshot", Some(cli)) => Ok(JobKind::Screenshot { control_cli: PathBuf::from(cli) }),
        ("screenshot", None) => Err(usage("`--kind screenshot` needs `--control-cli PATH` (mpdf-cli)")),
        (other, _) => Err(usage(format!("`--kind` is `scroll` or `screenshot`, got `{other}`"))),
    }
}

/// Writes a temporary file beside `path`, then renames it over `path`, so the agent polling the
/// queue never reads a half-written job.
fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), Failure> {
    let Some(name) = path.file_name() else {
        return Err(usage(format!("`{}` names no file", path.display())));
    };
    // The temporary name does not end in `.json`, so the agent skips it while it is written.
    let mut temp_name = std::ffi::OsString::from(".");
    temp_name.push(name);
    temp_name.push(".tmp");
    let temp = path.with_file_name(temp_name);
    std::fs::write(&temp, bytes).map_err(|e| io_failure("cannot write", &temp, &e))?;
    std::fs::rename(&temp, path).map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        io_failure("cannot rename into", path, &e)
    })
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
            "--process",
            "mpdf",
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
        ] {
            assert!(matches!(run(&strings(args)), Err(Failure { code: 2, .. })), "{args:?}");
        }
    }

    #[test]
    fn the_counter_list_has_one_path_per_line() {
        let lines: Vec<&str> = COUNTERS.lines().collect();
        assert_eq!(lines.len(), 9);
        assert!(lines.iter().all(|l| l.starts_with('\\')));
    }
}
