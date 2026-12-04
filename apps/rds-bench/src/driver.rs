//! Runs one job inside the interactive Remote Desktop session: starts the app, turns the wheel
//! over it with `SendInput`, records the counters and closes it again.
//!
//! Everything here needs the session's desktop, so the agent that calls it must run in the
//! session (a Startup item of the measuring user), not over ssh. Times written to the run
//! folder are local, like the rows typeperf writes.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, NaiveDateTime, TimeDelta, Utc};
use serde::Serialize;
use winsafe::{self as w, co};

use crate::counters::TIME_FORMAT;
use crate::job::{Job, JobKind};
use crate::schedule::wheel_offsets;
use crate::summary::{GDI_CSV_HEADER, Phases};
use crate::tags;

/// How long the app may take to show its window (or mPDF to write its control file).
const WINDOW_TIMEOUT: Duration = Duration::from_secs(30);
/// typeperf runs this long before the first notch, so the scroll phase starts with samples.
const TYPEPERF_LEAD: Duration = Duration::from_secs(2);
/// Extra samples after the idle phase, for typeperf's own start-up delay.
const TYPEPERF_SPARE_SAMPLES: u64 = 3;
/// How long the app has to close after a polite `taskkill`.
const CLOSE_GRACE: Duration = Duration::from_secs(10);
/// How often GDI and USER objects are read.
const GDI_INTERVAL: Duration = Duration::from_secs(1);
/// One wheel notch down (`WHEEL_DELTA`, negative scrolls towards the end of the document).
const NOTCH: i32 = -120;
/// Smallest width and height a window must have to count as the app's main window.
const MIN_WINDOW_SIDE: i32 = 200;
/// Time the app gets to take the focus after the driver's click.
const FOCUS_SETTLE: Duration = Duration::from_millis(500);
/// A notch sent later than this after its planned time fails the run: five notch intervals at
/// the default 20 a second. On the test VM, with mPDF taking five of eight cores, notches went out
/// up to about 100 ms late.
const MAX_LATE_MS: f64 = 250.0;
/// Longest `mpdf-cli ui` call of a screenshot job.
const CLI_TIMEOUT: Duration = Duration::from_secs(60);
/// Most of mPDF's log one run copies; a run writes a few hundred kilobytes.
const MAX_LOG_BYTES: u64 = 64 * 1024 * 1024;
/// The command lines the agent runs print a few kilobytes; more is cut, not kept.
const MAX_COMMAND_OUTPUT: usize = 64 * 1024;

/// Runs a scroll job and writes its files into `out` (see `docs/development.md`, "Measuring
/// over Remote Desktop").
pub fn scroll(job: &Job, out: &Path) -> Result<(), String> {
    let job = &with_absolute_pdf(job)?;
    write_json(&out.join("job.json"), job)?;
    let clock = Clock::new();
    write_json(&out.join("tags.json"), &Tags::read(job))?;
    let before = refuse_running(job)?;
    let log_start = mpdf_log_len(job);
    let launched = Instant::now();
    let mut app = launch(job, &[])?;
    let mut held = Held::default();
    let result = scroll_app(job, out, &clock, &mut app, launched, &before, &mut held);
    let closed = close(job, &mut app, &mut held);
    copy_mpdf_log(job, out, log_start);
    result.and(closed)
}

/// Runs a screenshot job: mPDF with a control file, then its `state` and a screenshot through
/// `mpdf-cli ui`.
pub fn screenshot(job: &Job, out: &Path) -> Result<(), String> {
    let job = &with_absolute_pdf(job)?;
    let JobKind::Screenshot { control_cli } = &job.kind else {
        return Err("a screenshot job needs `control_cli`".into());
    };
    write_json(&out.join("job.json"), job)?;
    write_json(&out.join("tags.json"), &Tags::read(job))?;
    refuse_running(job)?;
    let log_start = mpdf_log_len(job);
    let control = out.join("control.json");
    let mut app = launch(job, &["--control".into(), control.as_os_str().to_string_lossy().into_owned()])?;
    let mut held = Held::default();
    let result = screenshot_app(job, out, control_cli, &control, &mut app, &mut held);
    let closed = close(job, &mut app, &mut held);
    copy_mpdf_log(job, out, log_start);
    result.and(closed)
}

fn screenshot_app(job: &Job, out: &Path, cli: &Path, control: &Path, app: &mut Child, held: &mut Held) -> Result<(), String> {
    let deadline = Instant::now() + WINDOW_TIMEOUT;
    while !control.is_file() {
        if Instant::now() >= deadline {
            return Err(format!("mPDF wrote no control file {} within {} s", control.display(), WINDOW_TIMEOUT.as_secs()));
        }
        if let Ok(Some(status)) = app.try_wait() {
            return Err(format!("the app exited ({status}) before it wrote its control file"));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let (hwnd, pid) = find_window(job, app)?;
    held.add_owner(pid, &hwnd)?;
    maximize(&hwnd);
    // The same settling time a scroll run gives the app before its first notch.
    std::thread::sleep(Duration::from_millis(u64::from(job.plan.warmup_ms)));
    let control_text = control.as_os_str().to_string_lossy().into_owned();
    // The job's document must be open and showing before the picture means anything.
    let pdf = job.pdf.to_string_lossy();
    let deadline = Instant::now() + WINDOW_TIMEOUT;
    let state = loop {
        let state = run_cli(cli, &["ui", "--control", &control_text, "state"])?;
        match tags::document_ready(&state, &pdf) {
            Ok(()) => break state,
            Err(why) if Instant::now() >= deadline => {
                write_file(&out.join("state.json"), state.as_bytes())?;
                return Err(format!("{why} (after {} s)", WINDOW_TIMEOUT.as_secs()));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(500)),
        }
    };
    write_file(&out.join("state.json"), state.as_bytes())?;
    let png = out.join("screen.png");
    run_cli(cli, &["ui", "--control", &control_text, "screenshot", "--out", &png.as_os_str().to_string_lossy()])?;
    if !png.is_file() {
        return Err(format!("{} wrote no {}", cli.display(), png.display()));
    }
    Ok(())
}

/// Runs `mpdf-cli` and returns what it printed; a failure carries its error output. One that
/// runs longer than [`CLI_TIMEOUT`] (a hung process, or the wrong program) is ended and fails,
/// so the agent goes on to close the app and take the next job.
fn run_cli(cli: &Path, args: &[&str]) -> Result<String, String> {
    let what = || format!("{} {}", cli.display(), args.join(" "));
    let mut child = Command::new(cli)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {}: {e}", cli.display()))?;
    // The pipes are read on their own threads, so a full pipe never stalls the process; a
    // process it started may keep them open, so the reading too ends at the deadline.
    let read = |pipe: Option<Box<dyn std::io::Read + Send>>| {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            use std::io::Read as _;
            let mut bytes = Vec::new();
            if let Some(pipe) = pipe {
                let _ = pipe.take(u64::try_from(MAX_COMMAND_OUTPUT).unwrap_or(u64::MAX)).read_to_end(&mut bytes);
            }
            let _ = tx.send(bytes);
        });
        rx
    };
    let stdout = read(child.stdout.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>));
    let stderr = read(child.stderr.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>));
    let end = Instant::now() + CLI_TIMEOUT;
    let timed_out = || format!("{} did not finish within {} s and was ended", what(), CLI_TIMEOUT.as_secs());
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= end => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(timed_out());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(format!("{}: {e}", what())),
        }
    };
    let collect = |rx: std::sync::mpsc::Receiver<Vec<u8>>| rx.recv_timeout(end.saturating_duration_since(Instant::now())).map_err(|_| timed_out());
    let (stdout, stderr) = (collect(stdout)?, collect(stderr)?);
    if !status.success() {
        return Err(format!("{} failed ({status}): {}", what(), lossy(&stderr).trim()));
    }
    Ok(lossy(&stdout))
}

fn scroll_app(job: &Job, out: &Path, clock: &Clock, app: &mut Child, launched: Instant, before: &[u32], held: &mut Held) -> Result<(), String> {
    let (hwnd, pid) = find_window(job, app)?;
    held.add_owner(pid, &hwnd)?;
    maximize(&hwnd);
    let rect = hwnd.GetWindowRect().map_err(|e| format!("GetWindowRect: {e}"))?;
    let (cx, cy) = (rect.left / 2 + rect.right / 2, rect.top / 2 + rect.bottom / 2);
    let (screen_w, screen_h) = screen();
    send(w::HwKbMouse::Mouse(w::MOUSEINPUT {
        dx: tags::absolute(cx, screen_w),
        dy: tags::absolute(cy, screen_h),
        dwFlags: co::MOUSEEVENTF::MOVE | co::MOUSEEVENTF::ABSOLUTE,
        ..Default::default()
    }))?;
    // SendInput only queues the move: the checks below read the cursor once it is there.
    let moved = Instant::now() + Duration::from_secs(1);
    while w::GetCursorPos().ok().is_none_or(|p| (p.x - cx).abs() > 2 || (p.y - cy).abs() > 2) {
        if Instant::now() >= moved {
            return Err(format!("the cursor did not reach the window's centre ({cx}, {cy}) within 1 s"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // A person clicks into the window before scrolling, and so does the driver: Windows refuses
    // SetForegroundWindow to a background process like the agent, and mPDF's page view scrolls
    // with the wheel only while its window has the focus. Checked first, so the click lands on
    // the app and not on a dialog.
    tags::target_under_cursor(window_at_cursor(&hwnd), hwnd.IsWindowEnabled())?;
    for flags in [co::MOUSEEVENTF::LEFTDOWN, co::MOUSEEVENTF::LEFTUP] {
        send(w::HwKbMouse::Mouse(w::MOUSEINPUT { dwFlags: flags, ..Default::default() }))?;
    }
    std::thread::sleep(FOCUS_SETTLE);
    tags::app_has_focus(focused_window(&hwnd))?;

    let gdi = GdiSampler::start(pid, *clock);
    // typeperf expands `\Process(*)` once, when it starts: it starts after the app's window is
    // up, or the app's Process and input-delay columns never appear.
    let plan = &job.plan;
    let offsets = wheel_offsets(plan);
    let typeperf_start = Instant::now();
    let first_notch = (launched + ms(plan.warmup_ms)).max(typeperf_start + TYPEPERF_LEAD);
    let base = first_notch.checked_sub(ms(plan.warmup_ms)).unwrap_or(launched);
    let scroll_end = first_notch + ms(plan.scroll_ms);
    let idle_end = scroll_end + ms(plan.idle_ms);
    let seconds = idle_end.saturating_duration_since(typeperf_start).as_millis().div_ceil(1000);
    let samples = u64::try_from(seconds).unwrap_or(u64::MAX).saturating_add(TYPEPERF_SPARE_SAMPLES);
    let mut typeperf = Typeperf::start(out, samples)?;
    // The app's processes, looked at when the counters start, when the scroll ends and at the
    // end: a helper that lives only part of the run still counts.
    let session = own_session();
    let mut seen = app_pids(job, app, session, before);
    let anchor = (Instant::now(), SystemTime::now());
    let wall = |at: Instant| clock.local(system_at(anchor, at));

    let mut wheel = String::from("notch,planned,actual,late_ms\n");
    let mut stopped = None;
    for (index, offset) in offsets.iter().enumerate() {
        let planned = base + ms(*offset);
        std::thread::sleep(planned.saturating_duration_since(Instant::now()));
        // Before every notch, not only the first: a dialog that opens mid-run would take the
        // rest, and an app that lost the focus may ignore it. A few microseconds, well inside
        // the 50 ms between notches.
        let checked =
            tags::target_under_cursor(window_at_cursor(&hwnd), hwnd.IsWindowEnabled()).and_then(|()| tags::app_has_focus(focused_window(&hwnd)));
        if let Err(why) = checked {
            stopped = Some((Instant::now(), format!("stopped before notch {index} of {}: {why}", offsets.len())));
            break;
        }
        send(w::HwKbMouse::Mouse(w::MOUSEINPUT { mouseData: NOTCH.cast_unsigned(), dwFlags: co::MOUSEEVENTF::WHEEL, ..Default::default() }))?;
        let actual = Instant::now();
        let late = actual.saturating_duration_since(planned).as_secs_f64() * 1000.0;
        wheel.push_str(&format!("{index},{},{},{late:.1}\n", fmt(wall(planned)), fmt(wall(actual))));
        if let Err(why) = tags::on_schedule(index, late, MAX_LATE_MS) {
            stopped = Some((actual, format!("stopped after notch {index} of {}: {why}", offsets.len())));
            break;
        }
    }
    merge(&mut seen, app_pids(job, app, session, before));
    write_file(&out.join("wheel.csv"), wheel.as_bytes())?;
    if let Some((at, why)) = stopped {
        // The run ends here with its files as far as they go; the agent writes `why` to
        // error.txt, which `summarize` reports as `invalid`. typeperf is ended on drop.
        let end = wall(at.max(first_notch));
        write_json(&out.join("phases.json"), &Phases { scroll_start: wall(first_notch), scroll_end: end, idle_end: end })?;
        write_file(&out.join("gdi.csv"), gdi.stop().as_bytes())?;
        return Err(why);
    }
    // The app must stay through the idle phase too: one that crashes or closes there leaves
    // counters that look like a quiet app.
    while Instant::now() < idle_end {
        if !hwnd.IsWindow() || !held.alive(pid) {
            let why = format!("the app's window or its process (pid {pid}) went away during the idle phase");
            write_file(&out.join("gdi.csv"), gdi.stop().as_bytes())?;
            return Err(why);
        }
        std::thread::sleep(idle_end.saturating_duration_since(Instant::now()).min(Duration::from_millis(250)));
    }
    // `summarize` counts these pids, and not the same app running in another session.
    merge(&mut seen, app_pids(job, app, session, before));
    write_json(&out.join("pids.json"), &AppPids { app_pids: seen })?;
    write_json(&out.join("phases.json"), &Phases { scroll_start: wall(first_notch), scroll_end: wall(scroll_end), idle_end: wall(idle_end) })?;
    write_file(&out.join("gdi.csv"), gdi.stop().as_bytes())?;
    typeperf.finish(Duration::from_secs(TYPEPERF_SPARE_SAMPLES + 15))?;
    let header = std::fs::read(out.join("counters.csv")).map_err(|e| format!("typeperf wrote no counters.csv: {e}"))?;
    let header = String::from_utf8_lossy(header.split(|b| *b == b'\n').next().unwrap_or_default()).into_owned();
    crate::counters::english_counters(&header)
}

/// The top-level window under the cursor, against the measured window. A child window there may
/// belong to a helper process of the app (an embedded browser view), so its top-level ancestor
/// is what counts; a dialog or prompt is top-level itself.
fn window_at_cursor(target: &w::HWND) -> Option<tags::WindowAt> {
    let root = w::GetCursorPos().ok().and_then(w::HWND::WindowFromPoint).map(|h| h.GetAncestor(co::GA::ROOT).unwrap_or(h))?;
    Some(tags::WindowAt { pid: root.GetWindowThreadProcessId().1, is_target: root == *target, class: root.GetClassName().unwrap_or_default() })
}

/// The foreground window, against the measured window.
fn focused_window(target: &w::HWND) -> Option<tags::WindowAt> {
    let window = w::HWND::GetForegroundWindow()?;
    Some(tags::WindowAt { pid: window.GetWindowThreadProcessId().1, is_target: window == *target, class: window.GetClassName().unwrap_or_default() })
}

/// Adds the pids of `more` that `pids` lacks.
fn merge(pids: &mut Vec<u32>, more: Vec<u32>) {
    for pid in more {
        if !pids.contains(&pid) {
            pids.push(pid);
        }
    }
}

/// The system time of an instant, from one reading of both clocks.
fn system_at((instant, system): (Instant, SystemTime), at: Instant) -> SystemTime {
    let moved = if at >= instant { system.checked_add(at - instant) } else { system.checked_sub(instant - at) };
    moved.unwrap_or(system)
}

fn ms(millis: u32) -> Duration {
    Duration::from_millis(u64::from(millis))
}

fn fmt(time: NaiveDateTime) -> String {
    time.format(TIME_FORMAT).to_string()
}

fn send(input: w::HwKbMouse) -> Result<(), String> {
    w::SendInput(&[input]).map(|_| ()).map_err(|e| format!("SendInput: {e} (is the agent running in an unlocked session?)"))
}

fn screen() -> (i32, i32) {
    (w::GetSystemMetrics(co::SM::CXSCREEN), w::GetSystemMetrics(co::SM::CYSCREEN))
}

fn maximize(hwnd: &w::HWND) {
    // Both report what the window was before, not success; the cursor check catches a window
    // that did not come to the front.
    // SW_MAXIMIZE and SW_SHOWMAXIMIZED are the same value (3); winsafe names only the latter.
    let _ = hwnd.ShowWindow(co::SW::SHOWMAXIMIZED);
    let _ = hwnd.SetForegroundWindow();
    std::thread::sleep(Duration::from_millis(500));
}

/// Local time from the system clock, by the offset Windows applies now (`GetLocalTime` against
/// `GetSystemTime`), since chrono here has no time-zone support.
#[derive(Clone, Copy)]
struct Clock {
    offset: TimeDelta,
}

impl Clock {
    fn new() -> Self {
        let read = |t: w::SYSTEMTIME| tags::system_time(t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds);
        let offset = match (read(w::GetLocalTime()), read(w::GetSystemTime())) {
            (Some(local), Some(utc)) => tags::local_offset(local, utc),
            _ => TimeDelta::zero(),
        };
        Self { offset }
    }

    fn local(&self, at: SystemTime) -> NaiveDateTime {
        DateTime::<Utc>::from(at).naive_utc() + self.offset
    }

    fn now(&self) -> NaiveDateTime {
        self.local(SystemTime::now())
    }
}

/// What `tags.json` records about the machine and the session.
#[derive(Serialize)]
struct Tags {
    os_build: Option<String>,
    client: String,
    /// The last RdpCoreTS events 162 (graphics mode offered) and 170 (AVC 444), newest first.
    codec_events: String,
    session_id: Option<u32>,
    /// The session's window station (`RDP-Tcp#1`), which names its RemoteFX counters.
    session_name: Option<String>,
    session_dwm_pid: Option<u32>,
    screen: [i32; 2],
}

impl Tags {
    fn read(job: &Job) -> Self {
        let os_build = command_text("cmd", &["/c", "ver"]).as_deref().and_then(tags::parse_os_build);
        let codec_events = command_text(
            "wevtutil",
            &[
                "qe",
                "Microsoft-Windows-RemoteDesktopServices-RdpCoreTS/Operational",
                "/q:*[System[(EventID=162 or EventID=170)]]",
                "/c:5",
                "/rd:true",
                "/f:text",
            ],
        )
        .unwrap_or_default();
        let session_id = own_session();
        // A process started by the task scheduler has no SESSIONNAME; `qwinsta` names the
        // window station of every session.
        let session_name = std::env::var("SESSIONNAME")
            .ok()
            .filter(|n| !n.is_empty())
            .or_else(|| session_id.and_then(|id| tags::session_name(&command_text("qwinsta", &[]).unwrap_or_default(), id)));
        let session_dwm_pid = session_id.and_then(|session| {
            let found = tasks_where(&["IMAGENAME eq dwm.exe", &format!("SESSION eq {session}")]);
            found.first().map(|t| t.pid)
        });
        let (w, h) = screen();
        Self { os_build, client: job.client.clone(), codec_events, session_id, session_name, session_dwm_pid, screen: [w, h] }
    }
}

fn tasks(filter: &str) -> Vec<tags::Task> {
    tasks_where(&[filter])
}

fn tasks_where(filters: &[&str]) -> Vec<tags::Task> {
    let mut args = vec!["/fo", "csv", "/nh"];
    for f in filters {
        args.extend(["/fi", f]);
    }
    command_text("tasklist", &args).map(|t| tags::parse_tasklist(&t)).unwrap_or_default()
}

/// What a command printed, `None` if it could not run or failed.
fn command_text(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    output.status.success().then(|| lossy(&output.stdout))
}

fn lossy(bytes: &[u8]) -> String {
    let cut = bytes.get(..MAX_COMMAND_OUTPUT).unwrap_or(bytes);
    String::from_utf8_lossy(cut).into_owned()
}

/// The job with its PDF path made absolute against the agent's folder, as the app would make
/// it: the same path then opens the file and is what the readiness check looks for.
fn with_absolute_pdf(job: &Job) -> Result<Job, String> {
    let pdf = std::path::absolute(&job.pdf).map_err(|e| format!("the PDF path {}: {e}", job.pdf.display()))?;
    Ok(Job { pdf, ..job.clone() })
}

fn launch(job: &Job, extra: &[String]) -> Result<Child, String> {
    Command::new(&job.exe)
        .args(&job.args)
        .args(extra)
        .arg(&job.pdf)
        .envs(&job.env)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", job.exe.display()))
}

/// The started process and every process it started, and they in turn: the only processes whose
/// windows the driver uses and which it closes. A name alone never makes a process the app's.
fn launched_pids(app: &Child) -> Vec<u32> {
    launched(app).into_iter().map(|(pid, _)| pid).collect()
}

/// [`launched_pids`] with each process's creation time, which identifies it beyond its pid.
fn launched(app: &Child) -> Vec<(u32, Option<u64>)> {
    let mut tree = Vec::new();
    if let Ok(mut snapshot) = w::HPROCESSLIST::CreateToolhelp32Snapshot(co::TH32CS::SNAPPROCESS, None) {
        for entry in snapshot.iter_processes().flatten() {
            tree.push((entry.th32ProcessID, entry.th32ParentProcessID, created(entry.th32ProcessID)));
        }
    }
    let found = tags::descendants(app.id(), &tree);
    found.into_iter().map(|pid| (pid, tree.iter().find(|(p, _, _)| *p == pid).and_then(|(_, _, t)| *t))).collect()
}

/// When the process was created, in 100 ns units; `None` when it cannot be opened.
fn created(pid: u32) -> Option<u64> {
    let process = w::HPROCESS::OpenProcess(co::PROCESS::QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    creation_time(&process)
}

fn creation_time(process: &w::HPROCESS) -> Option<u64> {
    let (creation, ..) = process.GetProcessTimes().ok()?;
    Some((u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
}

/// The pids whose counters count as the app's: the started process and its descendants, and
/// processes in this session named in `process_names` or after the program (a helper started
/// through a service), except those that ran before the job (`before`).
fn app_pids(job: &Job, app: &Child, session: Option<u32>, before: &[u32]) -> Vec<u32> {
    let mut pids = launched_pids(app);
    if let Some(session) = session {
        let found = tags::named_pids(&tasks(&format!("SESSION eq {session}")), &app_names(job));
        merge(&mut pids, found.into_iter().filter(|p| !before.contains(p)).collect());
    }
    pids
}

/// `process_names` and the started program's own name.
fn app_names(job: &Job) -> Vec<String> {
    let mut names = job.process_names.clone();
    names.extend(exe_name(job));
    names
}

fn exe_name(job: &Job) -> Option<String> {
    job.exe.file_stem().map(|s| s.to_string_lossy().into_owned())
}

/// The agent's own session.
fn own_session() -> Option<u32> {
    tasks(&format!("PID eq {}", std::process::id())).first().map(|t| t.session)
}

/// Refuses a job whose program already runs in this session: the new start could hand the
/// document to that instance, and the run would then measure it and close it, unsaved work and
/// all. Returns the pids of the job's named processes that run already (helpers such as a sync
/// service started at logon), which the run then leaves alone. Fails, rather than starting, when
/// the processes cannot be listed.
fn refuse_running(job: &Job) -> Result<Vec<u32>, String> {
    let listing = |filter: &str| -> Result<Vec<tags::Task>, String> {
        command_text("tasklist", &["/fo", "csv", "/nh", "/fi", filter])
            .map(|t| tags::parse_tasklist(&t))
            .ok_or_else(|| format!("cannot list the processes (tasklist /fi \"{filter}\"), so cannot tell whether the app runs already"))
    };
    let session = listing(&format!("PID eq {}", std::process::id()))?
        .first()
        .map(|t| t.session)
        .ok_or("tasklist does not list the agent itself, so its session is unknown")?;
    let in_session = listing(&format!("SESSION eq {session}"))?;
    let program = exe_name(job).into_iter().collect::<Vec<_>>();
    let running = tags::named_pids(&in_session, &program);
    if !running.is_empty() {
        return Err(format!("{program:?} already runs in this session (pids {running:?}); close it first"));
    }
    Ok(tags::named_pids(&in_session, &app_names(job)))
}

/// `pids.json`.
#[derive(Serialize)]
struct AppPids {
    app_pids: Vec<u32>,
}

/// The largest visible top-level window of the started process or one it started whose title
/// names the job's document (its file name, or the job's `title` for a PDF that shows its
/// document title), and the pid that owns it. mPDF and Acrobat title their window so once the
/// document is open; a start screen or a window still loading is passed over until then.
fn find_window(job: &Job, app: &Child) -> Result<(w::HWND, u32), String> {
    let deadline = Instant::now() + WINDOW_TIMEOUT;
    let expected = job.title.clone().unwrap_or_else(|| tags::file_name(&job.pdf.to_string_lossy()).to_owned());
    loop {
        let pids = launched_pids(app);
        let mut best: Option<(w::HWND, u32, i64)> = None;
        let mut other_title = None;
        // An error only means no window this round; the loop tries again.
        let _ = w::EnumWindows(|hwnd: w::HWND| {
            let pid = hwnd.GetWindowThreadProcessId().1;
            // Tool windows are never the app's main window: winit's 16×16 message window is one,
            // and before the real window shows it would otherwise be the largest visible.
            let tool = hwnd.GetWindowLongPtr(co::GWLP::EXSTYLE) & isize::try_from(co::WS_EX::TOOLWINDOW.raw()).unwrap_or(0) != 0;
            if pids.contains(&pid)
                && hwnd.IsWindowVisible()
                && !tool
                && let Ok(r) = hwnd.GetWindowRect()
            {
                let (width, height) = (r.right.saturating_sub(r.left), r.bottom.saturating_sub(r.top));
                let area = i64::from(width) * i64::from(height);
                let titled = tags::title_names_document(&hwnd.GetWindowText().unwrap_or_default(), &expected);
                if width >= MIN_WINDOW_SIDE && height >= MIN_WINDOW_SIDE {
                    match titled {
                        Ok(()) if best.as_ref().is_none_or(|(_, _, a)| area > *a) => best = Some((hwnd, pid, area)),
                        Ok(()) => {}
                        Err(why) => other_title = Some(why),
                    }
                }
            }
            true
        });
        if let Some((hwnd, pid, _)) = best {
            return Ok((hwnd, pid));
        }
        if Instant::now() >= deadline {
            return Err(match other_title {
                Some(why) => format!("{why} after {} s", WINDOW_TIMEOUT.as_secs()),
                None => format!(
                    "no visible window of {} (pid {}) or a process it started within {} s",
                    job.exe.display(),
                    app.id(),
                    WINDOW_TIMEOUT.as_secs()
                ),
            });
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Processes of the app the driver will close, each with an open handle from the moment it was
/// identified: Windows does not give the pid of a process to another while a handle to it is
/// open, so closing by pid later cannot reach an unrelated process.
#[derive(Default)]
struct Held(Vec<(u32, w::guard::CloseHandleGuard<w::HPROCESS>)>);

impl Held {
    /// Opens and keeps a handle to `pid` if the process is still the one identified: created at
    /// `born` (when known). A pid freed and given to another process in between is refused, and
    /// so is a process whose creation time cannot be read.
    fn add(&mut self, pid: u32, born: Option<u64>) -> bool {
        if self.0.iter().any(|(p, _)| *p == pid) {
            return true;
        }
        let access = co::PROCESS::SYNCHRONIZE | co::PROCESS::TERMINATE | co::PROCESS::QUERY_LIMITED_INFORMATION;
        let Ok(handle) = w::HPROCESS::OpenProcess(access, false, pid) else { return false };
        match (born, creation_time(&handle)) {
            (Some(expected), Some(actual)) if expected == actual => {
                self.0.push((pid, handle));
                true
            }
            _ => false,
        }
    }

    /// Keeps a handle to the process that owns the measured window, checked after opening it:
    /// the window still belongs to that pid, so the handle is that process's.
    fn add_owner(&mut self, pid: u32, hwnd: &w::HWND) -> Result<(), String> {
        let born = created(pid);
        let held = self.add(pid, born);
        if !held || hwnd.GetWindowThreadProcessId().1 != pid {
            return Err(format!("cannot hold the process of the app's window (pid {pid}); it may have just ended"));
        }
        Ok(())
    }

    /// Whether the held process `pid` still runs.
    fn alive(&self, pid: u32) -> bool {
        self.0.iter().any(|(p, handle)| *p == pid && !matches!(handle.WaitForSingleObject(Some(0)), Ok(co::WAIT::OBJECT_0)))
    }

    /// The held processes that have not ended within `timeout` (measured from now, shared).
    fn running(&self, timeout: Duration) -> Vec<u32> {
        let end = Instant::now() + timeout;
        self.0
            .iter()
            .filter(|(_, handle)| {
                let millis = u32::try_from(end.saturating_duration_since(Instant::now()).as_millis()).unwrap_or(u32::MAX);
                !matches!(handle.WaitForSingleObject(Some(millis)), Ok(co::WAIT::OBJECT_0))
            })
            .map(|(pid, _)| *pid)
            .collect()
    }
}

/// Asks the started process, the processes it started and the window's owner to close, and
/// waits [`CLOSE_GRACE`]. One still running may be asking to save: it is left open and the run
/// fails, unless the job allows ending it by force (`--close force`, for throwaway documents).
/// Processes the job did not start are never closed.
fn close(job: &Job, app: &mut Child, held: &mut Held) -> Result<(), String> {
    for (pid, born) in launched(app) {
        held.add(pid, born);
    }
    // Each still runs and is held, so its pid is still its own; the started process is held by
    // `app` itself even when `Held` could not open it.
    let root_unheld = !held.0.iter().any(|(p, _)| *p == app.id());
    let mut asked = held.running(Duration::ZERO);
    if root_unheld && matches!(app.try_wait(), Ok(None)) {
        asked.push(app.id());
    }
    for pid in asked {
        let _ = taskkill(pid);
    }
    let mut open = held.running(CLOSE_GRACE);
    if root_unheld && matches!(app.try_wait(), Ok(None)) {
        open.push(app.id());
    }
    if !open.is_empty() && !job.force_close {
        return Err(format!(
            "the app (pids {open:?}) did not close within {} s when asked and was left open; it may be asking to save. Close it, then run the next job",
            CLOSE_GRACE.as_secs()
        ));
    }
    for (pid, handle) in &held.0 {
        if open.contains(pid) {
            let _ = handle.TerminateProcess(1);
        }
    }
    if root_unheld && open.contains(&app.id()) {
        let _ = app.kill();
    }
    // Waits for the started process through its own handle too (one `Held` could not open is
    // not in the list), with a limit: a wait without one would hold up the whole queue.
    let reap_end = Instant::now() + Duration::from_secs(5);
    let reaped = loop {
        match app.try_wait() {
            Ok(Some(_)) => break true,
            Ok(None) if Instant::now() < reap_end => std::thread::sleep(Duration::from_millis(100)),
            _ => break false,
        }
    };
    let mut left = held.running(reap_end.saturating_duration_since(Instant::now()));
    if !reaped {
        merge(&mut left, vec![app.id()]);
    }
    if !left.is_empty() {
        return Err(format!("the app (pids {left:?}) did not close{}", if open.is_empty() { "" } else { ", even by force" }));
    }
    if !open.is_empty() {
        eprintln!("rds-bench: closed pids {open:?} by force");
    }
    Ok(())
}

fn taskkill(pid: u32) -> bool {
    let pid = pid.to_string();
    Command::new("taskkill").args(["/pid", &pid]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

/// Reads the app's GDI and USER objects once a second on its own thread, until stopped or
/// dropped.
struct GdiSampler {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<String>>,
}

impl GdiSampler {
    fn start(pid: u32, clock: Clock) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            let mut csv = format!("{GDI_CSV_HEADER}\n");
            let Ok(process) = w::HPROCESS::OpenProcess(co::PROCESS::QUERY_LIMITED_INFORMATION, false, pid) else {
                return csv;
            };
            while !flag.load(Ordering::Relaxed) {
                // A failed reading is a blank cell, which `summarize` leaves out; written as 0
                // it would look like the app freed every object.
                let read = |kind| process.GetGuiResources(kind).map_or_else(|_| String::new(), |n| n.to_string());
                csv.push_str(&format!("{},{},{}\n", fmt(clock.now()), read(co::GR::GDIOBJECTS), read(co::GR::USEROBJECTS)));
                std::thread::sleep(GDI_INTERVAL);
            }
            csv
        });
        Self { stop, thread: Some(thread) }
    }

    /// Stops reading and returns `gdi.csv`.
    fn stop(mut self) -> String {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().and_then(|t| t.join().ok()).unwrap_or_else(|| format!("{GDI_CSV_HEADER}\n"))
    }
}

impl Drop for GdiSampler {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// typeperf writing `counters.csv` in the run folder; ended by force if dropped while running.
struct Typeperf(Child);

impl Typeperf {
    fn start(out: &Path, samples: u64) -> Result<Self, String> {
        write_file(&out.join("counters.txt"), crate::COUNTERS.as_bytes())?;
        let samples = samples.to_string();
        Command::new("typeperf")
            .args(["-cf", "counters.txt", "-si", "1", "-sc", &samples, "-f", "CSV", "-o", "counters.csv", "-y"])
            .current_dir(out)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(Self)
            .map_err(|e| format!("cannot start typeperf: {e}"))
    }

    /// Waits for typeperf to take its last sample, at most `timeout`.
    fn finish(&mut self, timeout: Duration) -> Result<(), String> {
        let end = Instant::now() + timeout;
        loop {
            match self.0.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(()),
                Ok(Some(status)) => return Err(format!("typeperf failed ({status}); {}", crate::counters::ENGLISH_COUNTERS)),
                Ok(None) if Instant::now() >= end => return Err(format!("typeperf did not finish within {} s", timeout.as_secs())),
                Ok(None) => std::thread::sleep(Duration::from_millis(200)),
                Err(e) => return Err(format!("typeperf: {e}")),
            }
        }
    }
}

impl Drop for Typeperf {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// Where mPDF may write its diagnostics log, for mPDF jobs: the Desktop (where the system keeps
/// it, then the profile's), else beside its ordinary log (a portable copy's data folder, else the
/// installed data folder). The same places, in the same order, as mPDF's `diagnostics.rs`.
fn mpdf_logs(job: &Job) -> Vec<PathBuf> {
    if !job.app.eq_ignore_ascii_case("mpdf") {
        return Vec::new();
    }
    let desktop = known_folders::get_known_folder_path(known_folders::KnownFolder::Desktop);
    let profile = std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join("Desktop"));
    let portable = job.exe.parent().map(|dir| dir.join("mPDFData").join("logs"));
    let installed = std::env::var_os("APPDATA").map(|dir| PathBuf::from(dir).join("mPDF").join("data").join("logs"));
    let mut logs: Vec<PathBuf> = desktop.into_iter().chain(profile).map(|dir| dir.join("mpdf.log")).collect();
    logs.extend(portable.into_iter().chain(installed).map(|dir| dir.join("mpdf-diagnostics.log")));
    logs.dedup();
    logs
}

/// Each possible log's length before the run; mPDF appends to the one it uses.
fn mpdf_log_len(job: &Job) -> Vec<(PathBuf, u64)> {
    mpdf_logs(job)
        .into_iter()
        .map(|log| {
            let len = std::fs::metadata(&log).map_or(0, |m| m.len());
            (log, len)
        })
        .collect()
}

/// Copies what mPDF wrote to its log during this run, from the first place whose log changed
/// length (all of it if the log is now shorter, as after a new log was begun), for its pass-time
/// summaries.
fn copy_mpdf_log(job: &Job, out: &Path, before: Vec<(PathBuf, u64)>) {
    use std::io::{Read as _, Seek as _};
    if before.is_empty() {
        return;
    }
    let changed = before.into_iter().find_map(|(log, start)| {
        let len = std::fs::metadata(&log).ok()?.len();
        (len != start).then_some((log, if len >= start { start } else { 0 }))
    });
    let Some((log, from)) = changed else {
        eprintln!("rds-bench: mPDF wrote no diagnostics log in any of {:?}", mpdf_logs(job));
        return;
    };
    let copied = std::fs::File::open(&log).and_then(|mut file| {
        file.seek(std::io::SeekFrom::Start(from))?;
        let mut bytes = Vec::new();
        file.take(MAX_LOG_BYTES).read_to_end(&mut bytes)?;
        std::fs::write(out.join("mpdf.log"), bytes)
    });
    if let Err(e) = copied {
        eprintln!("rds-bench: cannot copy {}: {e}", log.display());
    }
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| format!("{}: {e}", path.display()))?;
    write_file(path, text.as_bytes())
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))
}
