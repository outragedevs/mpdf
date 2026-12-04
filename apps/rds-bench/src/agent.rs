//! The agent: polls a queue folder for job files and runs them one at a time.
//!
//! It runs in the measuring user's Remote Desktop session (started from the Startup folder), so
//! the driver's input reaches a desktop. A job file `queue/<id>.json` moves to
//! `queue/running/` while it runs and to `queue/done/` afterwards; its results go to
//! `runs/<id>/`. A failed job leaves `runs/<id>/error.txt` and the agent goes on polling.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::driver;
use crate::job::{Job, JobKind};

/// How often the queue folder is looked at.
const POLL: Duration = Duration::from_secs(2);
/// A job file is a few hundred bytes; anything far larger is not one.
const MAX_JOB_BYTES: u64 = 1024 * 1024;
/// Longest run a job may plan (warm-up, scroll and idle); the default plan takes 35 s.
const MAX_RUN_MS: u64 = 30 * 60 * 1000;

/// Polls `queue` every two seconds and runs each job found there. Returns only when the
/// folders cannot be created.
pub fn run(queue: &Path, runs: &Path) -> Result<(), String> {
    let running = queue.join("running");
    let done = queue.join("done");
    for dir in [queue, &running, &done, runs] {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    println!("rds-bench agent: polling {} every {} s, results in {}", queue.display(), POLL.as_secs(), runs.display());
    loop {
        for file in queued(queue) {
            run_one(&file, &running, &done, runs);
        }
        std::thread::sleep(POLL);
    }
}

/// The job files waiting in `queue`, oldest name first. Temporary files (`.<name>.tmp`) and
/// hidden files are skipped.
fn queued(queue: &Path) -> Vec<PathBuf> {
    let entries = match std::fs::read_dir(queue) {
        Ok(entries) => entries,
        Err(e) => {
            eprintln!("rds-bench agent: cannot read {}: {e}", queue.display());
            return Vec::new();
        }
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("json")))
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| !n.starts_with('.')))
        .collect();
    files.sort();
    files
}

fn run_one(file: &Path, running: &Path, done: &Path, runs: &Path) {
    let Some(name) = file.file_name() else { return };
    let claimed = running.join(name);
    if let Err(e) = std::fs::rename(file, &claimed) {
        eprintln!("rds-bench agent: cannot move {} to {}: {e}", file.display(), running.display());
        return;
    }
    // The run folder is named by the job's id; a file that does not read is named by its stem.
    let stem =
        file.file_stem().map(|s| s.to_string_lossy().into_owned()).filter(|s| crate::job::valid_id(s)).unwrap_or_else(|| "unreadable-job".into());
    let (id, result) = match read_job(&claimed) {
        Ok(job) if runs.join(&job.id).exists() => {
            // Never written into: that folder holds an earlier run's results.
            let message = format!("{} already exists; give the job a new id\n", runs.join(&job.id).display());
            eprintln!("rds-bench agent: {}", message.trim_end());
            let mut note = name.to_owned();
            note.push(".error.txt");
            let _ = std::fs::write(done.join(note), message);
            let _ = std::fs::rename(&claimed, done.join(name));
            return;
        }
        Ok(job) => {
            let id = job.id.clone();
            println!("rds-bench agent: running {id} ({})", job.app);
            let result = run_job(&job, &runs.join(&id));
            (id, result)
        }
        Err(e) => (stem, Err(e)),
    };
    match &result {
        Ok(()) => println!("rds-bench agent: {id} done"),
        Err(message) => {
            eprintln!("rds-bench agent: {id} failed: {message}");
            let out = runs.join(&id);
            let written = std::fs::create_dir_all(&out).and_then(|()| std::fs::write(out.join("error.txt"), format!("{message}\n")));
            if let Err(e) = written {
                eprintln!("rds-bench agent: cannot write {}: {e}", out.join("error.txt").display());
            }
        }
    }
    if let Err(e) = std::fs::rename(&claimed, done.join(name)) {
        eprintln!("rds-bench agent: cannot move {} to {}: {e}", claimed.display(), done.display());
    }
}

fn read_job(path: &Path) -> Result<Job, String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut text = String::new();
    file.take(MAX_JOB_BYTES).read_to_string(&mut text).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let job: Job = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    // The id names a folder: the same rule `enqueue` applies, for a file written by hand.
    if !crate::job::valid_id(&job.id) {
        return Err(format!("{}: the id `{}` may hold only letters, digits, `-`, `_` and `.`", path.display(), job.id));
    }
    let plan = &job.plan;
    let total = u64::from(plan.warmup_ms) + u64::from(plan.scroll_ms) + u64::from(plan.idle_ms);
    if total > MAX_RUN_MS {
        return Err(format!("{}: the plan runs {total} ms; at most {MAX_RUN_MS} ms", path.display()));
    }
    Ok(job)
}

fn run_job(job: &Job, out: &Path) -> Result<(), String> {
    std::fs::create_dir_all(out).map_err(|e| format!("cannot create {}: {e}", out.display()))?;
    match job.kind {
        JobKind::Scroll => driver::scroll(job, out),
        JobKind::Screenshot { .. } => driver::screenshot(job, out),
    }
}
