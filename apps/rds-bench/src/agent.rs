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

/// Polls `queue` every two seconds and runs each job found there. Returns only when the
/// folders cannot be created.
pub fn run(queue: &Path, runs: &Path) -> Result<(), String> {
    let running = queue.join("running");
    let done = queue.join("done");
    for dir in [queue, &running, &done, runs] {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    // Before any window is looked at: rectangles and the screen capture then agree in pixels.
    driver::see_pixels()?;
    out!("rds-bench agent: polling {} every {} s, results in {}", queue.display(), POLL.as_secs(), runs.display());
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
            err!("rds-bench agent: cannot read {}: {e}", queue.display());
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
        err!("rds-bench agent: cannot move {} to {}: {e}", file.display(), running.display());
        return;
    }
    // A job that is refused before it runs gets a note beside it in `done`, never a file in a
    // run folder: that folder may hold an earlier run's results. Nor does it replace the job file
    // of that earlier run in `done`: it goes under a name of its own.
    let refuse = |message: String| {
        err!("rds-bench agent: {}", message.trim_end());
        let archived = name.to_str().and_then(|name| crate::tags::archive_name(name, |file| done.join(file).exists())).map(std::ffi::OsString::from);
        let Some(file) = archived else {
            err!("rds-bench agent: {} stays in {}: no free name in done", name.to_string_lossy(), running.display());
            return;
        };
        let mut note = file.clone();
        note.push(".error.txt");
        let _ = std::fs::write(done.join(note), message);
        let _ = std::fs::rename(&claimed, done.join(file));
    };
    let (id, result) = match read_job(&claimed) {
        // The job's file is archived under its name: a name that is not the id's could replace
        // another job's file in `done`.
        Ok(job) if std::ffi::OsStr::new(&job.file_name()) != name => {
            refuse(format!("the file {} holds the job `{}`; a job's file must be named {}\n", name.to_string_lossy(), job.id, job.file_name()));
            return;
        }
        Ok(job) if runs.join(&job.id).exists() || runs.join(partial(&job.id)).exists() => {
            refuse(format!("{} already exists; give the job a new id\n", runs.join(&job.id).display()));
            return;
        }
        Ok(job) => {
            let id = job.id.clone();
            out!("rds-bench agent: running {id} ({})", job.app);
            let result = run_job(&job, &runs.join(partial(&id)));
            (id, result)
        }
        Err(e) => {
            refuse(format!("{e}\n"));
            return;
        }
    };
    let mut unpublished = false;
    match &result {
        Ok(()) => out!("rds-bench agent: {id} done"),
        Err(message) => {
            err!("rds-bench agent: {id} failed: {message}");
            let out = runs.join(partial(&id));
            let written = std::fs::create_dir_all(&out).and_then(|()| std::fs::write(out.join("error.txt"), format!("{message}\n")));
            if let Err(e) = written {
                // Without its error the run would read as a good one: it keeps the `.partial`
                // name, which `summarize` refuses.
                err!("rds-bench agent: cannot write {}: {e}; the run stays {}", out.join("error.txt").display(), out.display());
                unpublished = true;
            }
        }
    }
    // The run folder gets its name only now, with the app closed and error.txt written: until
    // then `summarize` cannot read a run that may still fail.
    let (from, to) = (runs.join(partial(&id)), runs.join(&id));
    if from.exists()
        && !unpublished
        && let Err(e) = std::fs::rename(&from, &to)
    {
        err!("rds-bench agent: cannot rename {} to {}: {e}", from.display(), to.display());
    }
    // Never over an earlier job's file in `done`.
    let archived = name
        .to_str()
        .and_then(|n| crate::tags::archive_name(n, |file| done.join(file).exists()))
        .unwrap_or_else(|| name.to_string_lossy().into_owned());
    if let Err(e) = std::fs::rename(&claimed, done.join(archived)) {
        err!("rds-bench agent: cannot move {} to {}: {e}", claimed.display(), done.display());
    }
}

fn read_job(path: &Path) -> Result<Job, String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut text = String::new();
    file.take(MAX_JOB_BYTES).read_to_string(&mut text).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    crate::job::parse_job(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// The run folder's name while the run is under way.
fn partial(id: &str) -> String {
    format!("{id}.partial")
}

fn run_job(job: &Job, out: &Path) -> Result<(), String> {
    std::fs::create_dir_all(out).map_err(|e| format!("cannot create {}: {e}", out.display()))?;
    match job.kind {
        JobKind::Scroll { .. } => driver::scroll(job, out),
        JobKind::Screenshot { .. } => driver::screenshot(job, out),
        JobKind::Soak { .. } => driver::soak(job, out),
    }
}
