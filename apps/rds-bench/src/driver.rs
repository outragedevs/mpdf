//! Runs one job inside the interactive Remote Desktop session: starts the app, turns the wheel
//! over it with `SendInput`, records the counters and closes it again.
//!
//! Everything here needs the session's desktop, so the agent that calls it must run in the
//! session (a Startup item of the measuring user), not over ssh. Times written to the run
//! folder are local, like the rows typeperf writes.

use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, NaiveDateTime, TimeDelta, Utc};
use serde::Serialize;
use winsafe::{self as w, co};

use crate::counters::TIME_FORMAT;
use crate::identity::{self, Fingerprint, RunIdentity};
use crate::job::{Job, JobKind};
use crate::schedule::wheel_offsets;
use crate::summary::{JOB_CSV_HEADER, Phases};
use crate::tags;

/// How long the app may take to show its window (or mPDF to write its control file).
const WINDOW_TIMEOUT: Duration = Duration::from_secs(30);
/// typeperf runs this long before the first notch, so the scroll phase starts with samples.
const TYPEPERF_LEAD: Duration = Duration::from_secs(2);
/// Extra samples after the idle phase, for typeperf's own start-up delay.
const TYPEPERF_SPARE_SAMPLES: u64 = 3;
/// How long the app has to close after a polite `taskkill`.
const CLOSE_GRACE: Duration = Duration::from_secs(10);
/// How long processes ended by force get to go.
const KILL_GRACE: Duration = Duration::from_secs(5);
/// How often the job is read (CPU time, processes, GDI and USER objects).
const JOB_INTERVAL: Duration = Duration::from_secs(1);
/// How long the starter (`rds-bench launch`) may take to start the app and print its pid.
const STARTER_TIMEOUT: Duration = Duration::from_secs(15);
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
    let job = &with_absolute_paths(job)?;
    write_json(&out.join("job.json"), job)?;
    let clock = Clock::new();
    write_identity(job, out)?;
    refuse_running(job)?;
    let log_start = mpdf_log_len(job);
    // With mPDF's CLI, mPDF gets a control file (in a private folder, as for a screenshot job)
    // and is asked for its state before the first notch and after the run.
    let JobKind::Scroll { control_cli } = &job.kind else {
        return Err("a scroll job runs only as a scroll job".into());
    };
    let private = control_cli.as_ref().map(|_| PrivateDir::create(&job.id)).transpose()?;
    let control = private.as_ref().map(|dir| dir.0.join("control.json"));
    let extra: Vec<String> = control.iter().flat_map(|c| ["--control".to_owned(), c.as_os_str().to_string_lossy().into_owned()]).collect();
    let launched = Instant::now();
    let app = launch(job, &extra)?;
    let checked = control_cli.as_deref().zip(control.as_deref());
    let result = scroll_app(job, out, &clock, &app, launched, checked);
    let closed = close(job, &app);
    copy_mpdf_log(job, out, log_start);
    result.and(closed)
}

/// Runs a screenshot job: mPDF with a control file, then its `state` and a screenshot through
/// `mpdf-cli ui`.
pub fn screenshot(job: &Job, out: &Path) -> Result<(), String> {
    let job = &with_absolute_paths(job)?;
    let JobKind::Screenshot { control_cli } = &job.kind else {
        return Err("a screenshot job needs `control_cli`".into());
    };
    write_json(&out.join("job.json"), job)?;
    write_identity(job, out)?;
    refuse_running(job)?;
    let log_start = mpdf_log_len(job);
    // The control file holds the channel's token: it goes in a folder of the agent's own, not in
    // the run folder that is copied off the server, and is removed however the run ends.
    let private = PrivateDir::create(&job.id)?;
    let control = private.0.join("control.json");
    let app = launch(job, &["--control".into(), control.as_os_str().to_string_lossy().into_owned()])?;
    let result = screenshot_app(job, out, control_cli, &control, &app);
    let closed = close(job, &app);
    copy_mpdf_log(job, out, log_start);
    result.and(closed)
}

/// A folder in the agent user's own temporary folder (which other users cannot read), removed
/// when dropped.
struct PrivateDir(std::path::PathBuf);

impl PrivateDir {
    fn create(id: &str) -> Result<Self, String> {
        let stamp = DateTime::<Utc>::from(SystemTime::now()).format("%Y%m%dT%H%M%S%.9f");
        let dir = std::env::temp_dir().join(format!("rds-bench-{id}-{stamp}-{}", std::process::id()));
        std::fs::create_dir(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        Ok(Self(dir))
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0) {
            err!("rds-bench: cannot remove {}: {e}", self.0.display());
        }
    }
}

/// The machine's [`identity::host_id`]; a run that cannot name its machine is refused, since
/// `compare` could then take runs from two servers as repeats.
fn machine_host() -> Result<String, String> {
    command_text("reg", &["query", r"HKLM\SOFTWARE\Microsoft\Cryptography", "/v", "MachineGuid"])
        .as_deref()
        .and_then(tags::parse_machine_guid)
        .map(|guid| identity::host_id(&guid))
        .ok_or_else(|| "cannot read this machine's MachineGuid, so the run could not say which machine it measured".to_owned())
}

/// Writes `tags.json` and `run.json`: the run's id and the setup it measures.
fn write_identity(job: &Job, out: &Path) -> Result<(), String> {
    let tags = Tags::read(job);
    write_json(&out.join("tags.json"), &tags)?;
    let started = DateTime::<Utc>::from(SystemTime::now()).format("%Y%m%dT%H%M%S%.9fZ");
    let run = RunIdentity {
        run_id: format!("{}-{started}-{}", job.id, std::process::id()),
        fingerprint: Fingerprint {
            app: job.app.clone(),
            exe: job.exe.to_string_lossy().into_owned(),
            exe_sha256: identity::sha256_file(&job.exe)?,
            args: job.args.clone(),
            env: identity::effective_env(std::env::vars_os(), &job.env),
            pdf: job.pdf.to_string_lossy().into_owned(),
            pdf_sha256: identity::sha256_file(&job.pdf)?,
            plan: job.plan,
            client: job.client.clone(),
            os_build: tags.os_build.clone(),
            host: machine_host()?,
            session: tags.session_name.clone(),
            screen: tags.screen,
            modifiers: job.modifiers.clone(),
            affinity: job.affinity,
            control: matches!(job.kind, JobKind::Scroll { control_cli: Some(_) } | JobKind::Screenshot { .. }),
        },
    };
    write_json(&out.join(identity::RUN_FILE), &run)
}

/// Waits for mPDF to write its control file.
fn wait_control_file(control: &Path, app: &App) -> Result<(), String> {
    let deadline = Instant::now() + WINDOW_TIMEOUT;
    while !control.is_file() {
        if Instant::now() >= deadline {
            return Err(format!("mPDF wrote no control file {} within {} s", control.display(), WINDOW_TIMEOUT.as_secs()));
        }
        if app.pids()?.is_empty() {
            return Err("the app exited before it wrote its control file".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

/// Asks mPDF for its state through `mpdf-cli ui state`, keeps what it printed in the run folder
/// as `file`, and reads the page, zoom and open dialog from it.
fn ui_state(cli: &Path, control: &Path, out: &Path, file: &str) -> Result<tags::UiState, String> {
    let state = run_cli(cli, &["ui", "--control", &control.as_os_str().to_string_lossy(), "state"])?;
    write_file(&out.join(file), state.as_bytes())?;
    tags::parse_ui_state(&state)
}

fn screenshot_app(job: &Job, out: &Path, cli: &Path, control: &Path, app: &App) -> Result<(), String> {
    wait_control_file(control, app)?;
    let (hwnd, _) = find_window(job, app)?;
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
    // A process it started may keep the pipes open, so the reading too ends at the deadline.
    let readers = read_pipe(child.stdout.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>))
        .and_then(|out| Ok((out, read_pipe(child.stderr.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>))?)));
    let (stdout, stderr) = match readers {
        Ok(readers) => readers,
        Err(why) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(why);
        }
    };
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

/// `checked` is mPDF's CLI and control file, for a run that asks mPDF for its state.
fn scroll_app(job: &Job, out: &Path, clock: &Clock, app: &App, launched: Instant, checked: Option<(&Path, &Path)>) -> Result<(), String> {
    if let Some((_, control)) = checked {
        wait_control_file(control, app)?;
    }
    let (hwnd, pid) = find_window(job, app)?;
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
    // The click may have landed on a link and opened mPDF's prompt inside its own window, where
    // the window checks below cannot see it: mPDF says so itself.
    let before = match checked {
        Some((cli, control)) => {
            let before = ui_state(cli, control, out, "state-before.json")?;
            if let Some(title) = &before.modal {
                return Err(format!("modal: {title}"));
            }
            Some(before)
        }
        None => None,
    };

    // A refused thread fails the run here; the caller then closes the app.
    let readings = JobSampler::start(app, *clock)?;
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
    let anchor = (Instant::now(), SystemTime::now());
    let wall = |at: Instant| clock.local(system_at(anchor, at));

    let ctrl = job.modifiers.iter().any(|m| m == "ctrl");
    let mut wheel = String::from("notch,planned,actual,late_ms\n");
    let mut stopped = None;
    for (index, offset) in offsets.iter().enumerate() {
        let planned = base + ms(*offset);
        std::thread::sleep(planned.saturating_duration_since(Instant::now()));
        // Before every notch, not only the first: a dialog that opens mid-run would take the
        // rest, and an app that lost the focus may ignore it. A few microseconds, well inside
        // the 50 ms between notches.
        // The window under the cursor is the app's also over its side panels, so the point is
        // checked as well: the notches must reach the page view at the window's centre.
        let checked = tags::cursor_at(w::GetCursorPos().ok().map(|p| (p.x, p.y)), (cx, cy))
            .and_then(|()| tags::target_under_cursor(window_at_cursor(&hwnd), hwnd.IsWindowEnabled()))
            .and_then(|()| tags::app_has_focus(focused_window(&hwnd)));
        // A notch sent once the scroll phase is over would land in the idle phase, which counts
        // as time without input.
        let checked = checked.and_then(|()| {
            tags::before_end(Instant::now(), scroll_end).map_err(|()| "the scroll phase is over, so the plan can no longer be kept".to_owned())
        });
        if let Err(why) = checked {
            stopped = Some((Instant::now(), format!("stopped before notch {index} of {}: {why}", offsets.len())));
            break;
        }
        send_notch(ctrl)?;
        let actual = Instant::now();
        let late = actual.saturating_duration_since(planned).as_secs_f64() * 1000.0;
        wheel.push_str(&format!("{index},{},{},{late:.1}\n", fmt(wall(planned)), fmt(wall(actual))));
        let on_time = tags::on_schedule(index, late, MAX_LATE_MS)
            .and_then(|()| tags::before_end(actual, scroll_end).map_err(|()| format!("it went out {late:.1} ms late, after the scroll phase ended")));
        if let Err(why) = on_time {
            stopped = Some((actual, format!("stopped after notch {index} of {}: {why}", offsets.len())));
            break;
        }
    }
    write_file(&out.join("wheel.csv"), wheel.as_bytes())?;
    if let Some((at, why)) = stopped {
        // The run ends here with its files as far as they go; the agent writes `why` to
        // error.txt, which `summarize` reports as `invalid`. typeperf is ended on drop.
        let end = wall(at.max(first_notch));
        write_json(&out.join("phases.json"), &Phases { scroll_start: wall(first_notch), scroll_end: end, idle_end: end })?;
        write_file(&out.join("job.csv"), readings.stop().as_bytes())?;
        return Err(why);
    }
    // The app must stay through the idle phase too: one that crashes or closes there leaves
    // counters that look like a quiet app.
    while Instant::now() < idle_end {
        if !hwnd.IsWindow() || !app.pids().is_ok_and(|pids| pids.contains(&pid)) {
            let why = format!("the app's window or its process (pid {pid}) went away during the idle phase");
            write_file(&out.join("job.csv"), readings.stop().as_bytes())?;
            return Err(why);
        }
        std::thread::sleep(idle_end.saturating_duration_since(Instant::now()).min(Duration::from_millis(250)));
    }
    write_json(&out.join("phases.json"), &Phases { scroll_start: wall(first_notch), scroll_end: wall(scroll_end), idle_end: wall(idle_end) })?;
    write_file(&out.join("job.csv"), readings.stop().as_bytes())?;
    typeperf.finish(Duration::from_secs(TYPEPERF_SPARE_SAMPLES + 15))?;
    let header = std::fs::read(out.join("counters.csv")).map_err(|e| format!("typeperf wrote no counters.csv: {e}"))?;
    let header = String::from_utf8_lossy(header.split(|b| *b == b'\n').next().unwrap_or_default()).into_owned();
    crate::counters::english_counters(&header)?;
    // Asked once the idle phase is over, so the request is not measured. A prompt opened during
    // the run is still open, and the page is where the last notch left it.
    if let (Some((cli, control)), Some(before)) = (checked, before) {
        let after = ui_state(cli, control, out, "state-after.json")?;
        if let Some(why) = tags::progress_verdict(&before, &after) {
            return Err(why);
        }
    }
    Ok(())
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

/// One wheel notch down; with `ctrl`, Ctrl is pressed before it and released after it in the
/// same `SendInput` call, which Windows inserts into the input stream without other input in
/// between, so Ctrl is never left down.
fn send_notch(ctrl: bool) -> Result<(), String> {
    let key = |flags| w::HwKbMouse::Kb(w::KEYBDINPUT { wVk: co::VK::CONTROL, dwFlags: flags, ..Default::default() });
    let wheel = w::HwKbMouse::Mouse(w::MOUSEINPUT { mouseData: NOTCH.cast_unsigned(), dwFlags: co::MOUSEEVENTF::WHEEL, ..Default::default() });
    let inputs = if ctrl { vec![key(co::KEYEVENTF::NoValue), wheel, key(co::KEYEVENTF::KEYUP)] } else { vec![wheel] };
    let sent = w::SendInput(&inputs).map_err(|e| format!("SendInput: {e} (is the agent running in an unlocked session?)"))?;
    if usize::try_from(sent).ok() != Some(inputs.len()) {
        // Blocked part way (by a window of higher integrity): Ctrl must not stay down.
        if ctrl {
            let _ = w::SendInput(&[key(co::KEYEVENTF::KEYUP)]);
        }
        return Err(format!("SendInput inserted {sent} of {} inputs", inputs.len()));
    }
    Ok(())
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

/// The job with its program and PDF paths made absolute against the agent's folder. The program
/// that is hashed is then the one started (a bare name would otherwise be looked up beside
/// rds-bench and on `PATH`), and the PDF path is the one the app opens and the readiness check
/// looks for.
fn with_absolute_paths(job: &Job) -> Result<Job, String> {
    let exe = std::path::absolute(&job.exe).map_err(|e| format!("the program path {}: {e}", job.exe.display()))?;
    let pdf = std::path::absolute(&job.pdf).map_err(|e| format!("the PDF path {}: {e}", job.pdf.display()))?;
    Ok(Job { exe, pdf, ..job.clone() })
}

/// The run's app: a job object that holds every process started for it, from the started
/// program's first instruction on, and every process those start in turn, also after the one
/// that started them has ended. The window search, the job readings and closing work on its
/// processes and on no other: a name or a pid alone never makes a process the app's.
struct App {
    job: Arc<win32job::Job>,
    /// The started program's pid, for messages.
    root: u32,
    /// The starter's pid; it ends once it has started the program and is never the app.
    starter: u32,
}

impl App {
    /// The processes in the job now. A failed reading is an error, never an empty job: an app
    /// whose job cannot be read is not taken for closed.
    fn pids(&self) -> Result<Vec<u32>, String> {
        job_pids(&self.job, self.starter)
    }
}

fn job_pids(job: &win32job::Job, starter: u32) -> Result<Vec<u32>, String> {
    job.query_process_id_list()
        .map(|pids| pids.into_iter().filter_map(|p| u32::try_from(p).ok()).filter(|p| *p != starter).collect())
        .map_err(|e| job_error("cannot list the processes of the run's job", e))
}

fn job_error(what: &str, e: win32job::JobError) -> String {
    format!("{what}: {}", std::io::Error::from(e))
}

/// Starts the job's program in a new job object, through `rds-bench launch`: the starter is put
/// into the job before it is told to go, so the program is in the job from its start, and so is
/// everything it starts (std cannot start a process suspended and resume it).
fn launch(job: &Job, extra: &[String]) -> Result<App, String> {
    let object = win32job::Job::create().map_err(|e| job_error("cannot create a job object", e))?;
    // Set before any process is in the job, so every one of them runs only on these processors.
    if let Some(count) = job.affinity {
        let limited = object.query_extended_limit_info().and_then(|mut info| {
            info.limit_affinity(tags::affinity_mask(count));
            object.set_extended_limit_info(&info)
        });
        limited.map_err(|e| job_error(&format!("cannot limit the run's job object to {count} processors (does the machine have that many?)"), e))?;
    }
    let me = std::env::current_exe().map_err(|e| format!("cannot find rds-bench itself to start the app: {e}"))?;
    let mut starter = Command::new(me)
        .arg("launch")
        .arg(&job.exe)
        .args(&job.args)
        .args(extra)
        .arg(&job.pdf)
        .envs(&job.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start rds-bench launch for {}: {e}", job.exe.display()))?;
    let stop = |starter: &mut Child, why: String| {
        // It waits for `go` and has started nothing; ending it ends the attempt.
        let _ = starter.kill();
        let _ = starter.wait();
        Err(why)
    };
    if let Err(e) = object.assign_process(starter.as_raw_handle().addr().cast_signed()) {
        return stop(&mut starter, job_error("cannot put the starter into the run's job object", e));
    }
    // The app inherits the starter's pipes and keeps them open, so stdout is read up to its
    // first line (the pid), not to its end; stderr is read only when the starter failed, and
    // then no app was started. The readers start before `go`, so a refused thread ends the
    // attempt before anything runs.
    let readers = first_line(starter.stdout.take())
        .and_then(|out| Ok((out, read_pipe(starter.stderr.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>))?)));
    let (stdout, stderr) = match readers {
        Ok(readers) => readers,
        Err(why) => return stop(&mut starter, why),
    };
    let go = starter.stdin.take().map(|mut input| {
        use std::io::Write as _;
        input.write_all(b"go\n")
    });
    if !matches!(go, Some(Ok(()))) {
        return stop(&mut starter, "cannot tell the starter to go".into());
    }
    let end = Instant::now() + STARTER_TIMEOUT;
    let status = loop {
        match starter.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
            _ => return stop(&mut starter, format!("rds-bench launch did not start {} within {} s", job.exe.display(), STARTER_TIMEOUT.as_secs())),
        }
    };
    let collect = |rx: std::sync::mpsc::Receiver<Vec<u8>>| lossy(&rx.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_default());
    if !status.success() {
        return Err(collect(stderr).trim().trim_start_matches("rds-bench: ").to_owned());
    }
    let printed = collect(stdout);
    let root = printed.trim().parse().map_err(|_| format!("rds-bench launch printed no pid for {}: `{}`", job.exe.display(), printed.trim()))?;
    Ok(App { job: Arc::new(object), root, starter: starter.id() })
}

/// Reads a pipe's first line, at most [`MAX_COMMAND_OUTPUT`] bytes, on its own thread; the
/// result arrives on the channel.
fn first_line(pipe: Option<std::process::ChildStdout>) -> Result<std::sync::mpsc::Receiver<Vec<u8>>, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    spawn("pipe reader", move || {
        use std::io::{BufRead as _, Read as _};
        let mut bytes = Vec::new();
        if let Some(pipe) = pipe {
            let mut reader = std::io::BufReader::new(pipe.take(u64::try_from(MAX_COMMAND_OUTPUT).unwrap_or(u64::MAX)));
            let _ = reader.read_until(b'\n', &mut bytes);
        }
        let _ = tx.send(bytes);
    })?;
    Ok(rx)
}

/// Starts a thread, as an error rather than a panic when Windows refuses one, so the caller can
/// end what it started and the agent goes on with the next job.
fn spawn<T: Send + 'static>(name: &str, work: impl FnOnce() -> T + Send + 'static) -> Result<std::thread::JoinHandle<T>, String> {
    std::thread::Builder::new().name(name.to_owned()).spawn(work).map_err(|e| format!("cannot start a {name} thread: {e}"))
}

/// Reads a pipe to its end, at most [`MAX_COMMAND_OUTPUT`] bytes, on its own thread, so a full
/// pipe never stalls the process; the result arrives on the channel.
fn read_pipe(pipe: Option<Box<dyn std::io::Read + Send>>) -> Result<std::sync::mpsc::Receiver<Vec<u8>>, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    spawn("pipe reader", move || {
        use std::io::Read as _;
        let mut bytes = Vec::new();
        if let Some(pipe) = pipe {
            let _ = pipe.take(u64::try_from(MAX_COMMAND_OUTPUT).unwrap_or(u64::MAX)).read_to_end(&mut bytes);
        }
        let _ = tx.send(bytes);
    })?;
    Ok(rx)
}

fn exe_name(job: &Job) -> Option<String> {
    job.exe.file_stem().map(|s| s.to_string_lossy().into_owned())
}

/// The agent's own session.
fn own_session() -> Option<u32> {
    tasks(&format!("PID eq {}", std::process::id())).first().map(|t| t.session)
}

/// Refuses a job whose program already runs in this session: the new start could hand the
/// document to that instance, outside the run's job, and the run would find no window of its
/// own. Fails, rather than starting, when the processes cannot be listed.
fn refuse_running(job: &Job) -> Result<(), String> {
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
    Ok(())
}

/// The largest visible top-level window of a process in the run's job whose title
/// names the job's document (its file name, or the job's `title` for a PDF that shows its
/// document title), and the pid that owns it. mPDF and Acrobat title their window so once the
/// document is open; a start screen or a window still loading is passed over until then.
fn find_window(job: &Job, app: &App) -> Result<(w::HWND, u32), String> {
    let deadline = Instant::now() + WINDOW_TIMEOUT;
    let expected = job.title.clone().unwrap_or_else(|| tags::file_name(&job.pdf.to_string_lossy()).to_owned());
    loop {
        // A failed reading finds no window this round; the loop tries again until the deadline.
        let pids = app.pids().unwrap_or_default();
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
        // Still the job's process after the search: its pid was not handed on in between.
        if let Some((hwnd, pid, _)) = best
            && app.pids().is_ok_and(|pids| pids.contains(&pid))
            && hwnd.GetWindowThreadProcessId().1 == pid
        {
            return Ok((hwnd, pid));
        }
        if Instant::now() >= deadline {
            return Err(match other_title {
                Some(why) => format!("{why} after {} s", WINDOW_TIMEOUT.as_secs()),
                None => format!(
                    "no visible window of {} (pid {}) or a process it started within {} s",
                    job.exe.display(),
                    app.root,
                    WINDOW_TIMEOUT.as_secs()
                ),
            });
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Open handles to processes of the job, each checked to be in the job after it was opened: a
/// pid listed by the job and still listed once the handle is open names that process, and
/// Windows gives its pid to no other process while the handle is open, so a pid passed on later
/// (to `taskkill`) still reaches it.
#[derive(Default)]
struct Members {
    held: Vec<(u32, w::guard::CloseHandleGuard<w::HPROCESS>)>,
    /// The job's processes at the last reading, held or not (one may refuse to be opened).
    listed: Vec<u32>,
}

impl Members {
    /// Opens the job's processes not held yet, and drops those that have left it. When the job
    /// cannot be read, the held processes stay as they are.
    fn refresh(&mut self, job: &win32job::Job, starter: u32, access: co::PROCESS) -> Result<(), String> {
        let listed = job_pids(job, starter)?;
        let opened: Vec<_> = listed
            .iter()
            .filter(|pid| !self.held.iter().any(|(p, _)| p == *pid))
            .filter_map(|pid| w::HPROCESS::OpenProcess(access, false, *pid).ok().map(|h| (*pid, h)))
            .collect();
        let confirmed = job_pids(job, starter)?;
        self.held.retain(|(pid, _)| confirmed.contains(pid));
        self.held.extend(opened.into_iter().filter(|(pid, _)| confirmed.contains(pid)));
        self.listed = confirmed;
        Ok(())
    }

    fn pids(&self) -> Vec<u32> {
        self.held.iter().map(|(pid, _)| *pid).collect()
    }

    /// Whether every listed process is held, so a sum over the held ones is the job's.
    fn complete(&self) -> bool {
        self.listed.iter().all(|pid| self.held.iter().any(|(p, _)| p == pid))
    }
}

/// Asks the job's processes to close and waits [`CLOSE_GRACE`] for the job to empty. One still
/// running may be asking to save: it is left open and the run fails, unless the job allows ending
/// it by force (`--close force`, for throwaway documents); then the job's processes, and only
/// they, are ended. A process outside the job is never closed.
fn close(job: &Job, app: &App) -> Result<(), String> {
    let access = co::PROCESS::SYNCHRONIZE | co::PROCESS::TERMINATE | co::PROCESS::QUERY_LIMITED_INFORMATION;
    let mut members = Members::default();
    members.refresh(&app.job, app.starter, access)?;
    for pid in members.pids() {
        let _ = taskkill(pid);
    }
    let open = wait_empty(app, CLOSE_GRACE)?;
    if !open.is_empty() && !job.force_close {
        return Err(format!(
            "the app (pids {open:?}) did not close within {} s when asked and was left open; it may be asking to save. Close it, then run the next job",
            CLOSE_GRACE.as_secs()
        ));
    }
    if open.is_empty() {
        return Ok(());
    }
    // A process may start another while the others end: the job is read again until empty.
    let end = Instant::now() + KILL_GRACE;
    while Instant::now() < end && !app.pids()?.is_empty() {
        members.refresh(&app.job, app.starter, access)?;
        for (_, handle) in &members.held {
            let _ = handle.TerminateProcess(1);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let left = app.pids()?;
    if !left.is_empty() {
        return Err(format!("the app (pids {left:?}) did not close, even by force"));
    }
    err!("rds-bench: closed pids {open:?} by force");
    Ok(())
}

/// The job's processes still running after `timeout`, read until the job is empty. Only a
/// reading of an empty job counts as closed; one that fails is tried again, and at the end it
/// fails the run.
fn wait_empty(app: &App, timeout: Duration) -> Result<Vec<u32>, String> {
    let end = Instant::now() + timeout;
    loop {
        let left = app.pids();
        match &left {
            Ok(pids) if pids.is_empty() => return left,
            _ if Instant::now() >= end => return left,
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn taskkill(pid: u32) -> bool {
    let pid = pid.to_string();
    Command::new("taskkill").args(["/pid", &pid]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

/// Reads the run's job once a second on its own thread, until stopped or dropped: its CPU time,
/// its processes and their GDI and USER objects, as the rows of `job.csv`.
struct JobSampler {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<String>>,
}

impl JobSampler {
    fn start(app: &App, clock: Clock) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let (job, starter) = (Arc::clone(&app.job), app.starter);
        let thread = spawn("job reader", move || {
            let mut csv = format!("{JOB_CSV_HEADER}\n");
            let mut members = Members::default();
            while !flag.load(Ordering::Relaxed) {
                // A value that cannot be read is a blank cell, which `summarize` leaves out;
                // written as 0 it would look like an app that costs nothing.
                let cpu = job.query_basic_and_io_accounting_info().ok().map(|a| (a.total_user_time + a.total_kernel_time).as_millis());
                // A failed reading of the job leaves its processes and their counts blank.
                let read = members.refresh(&job, starter, co::PROCESS::QUERY_LIMITED_INFORMATION).is_ok();
                let sum = |kind: co::GR| -> Option<u32> {
                    // A process that could not be opened would be missing from the sum.
                    if !read || !members.complete() {
                        return None;
                    }
                    members.held.iter().try_fold(0u32, |total, (_, handle)| gui_resources(handle, kind).map(|n| total.saturating_add(n)))
                };
                let cell = |v: Option<String>| v.unwrap_or_default();
                let pids = if read { members.listed.iter().map(u32::to_string).collect::<Vec<_>>().join(" ") } else { String::new() };
                csv.push_str(&format!(
                    "{},{},{},{},{pids}\n",
                    fmt(clock.now()),
                    cell(cpu.map(|c| c.to_string())),
                    cell(sum(co::GR::GDIOBJECTS).map(|n| n.to_string())),
                    cell(sum(co::GR::USEROBJECTS).map(|n| n.to_string())),
                ));
                std::thread::sleep(JOB_INTERVAL);
            }
            csv
        })?;
        Ok(Self { stop, thread: Some(thread) })
    }

    /// Stops reading and returns `job.csv`.
    fn stop(mut self) -> String {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().and_then(|t| t.join().ok()).unwrap_or_else(|| format!("{JOB_CSV_HEADER}\n"))
    }
}

/// A process's GDI or USER objects. `GetGuiResources` returns 0 both for a process with none
/// (most of a browser view's helpers) and on failure; winsafe reports both as an error, and only
/// the one whose last error is not `ERROR_SUCCESS` is a failure.
fn gui_resources(process: &w::HPROCESS, kind: co::GR) -> Option<u32> {
    // A count of 0 leaves the last error as it was, so an earlier failure on this thread would
    // make a real 0 look like a failure.
    w::SetLastError(co::ERROR::SUCCESS);
    match process.GetGuiResources(kind) {
        Ok(n) => Some(n),
        Err(co::ERROR::SUCCESS) => Some(0),
        Err(_) => None,
    }
}

impl Drop for JobSampler {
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
        err!("rds-bench: mPDF wrote no diagnostics log in any of {:?}", mpdf_logs(job));
        return;
    };
    let copied = std::fs::File::open(&log).and_then(|mut file| {
        file.seek(std::io::SeekFrom::Start(from))?;
        let mut bytes = Vec::new();
        file.take(MAX_LOG_BYTES).read_to_end(&mut bytes)?;
        std::fs::write(out.join("mpdf.log"), bytes)
    });
    if let Err(e) = copied {
        err!("rds-bench: cannot copy {}: {e}", log.display());
    }
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| format!("{}: {e}", path.display()))?;
    write_file(path, text.as_bytes())
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))
}
