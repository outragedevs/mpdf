//! Portable parts of the Windows agent: reading what Windows commands print, and the checks
//! the driver makes before it turns the wheel. They live here so they are tested on every
//! system; the agent itself builds only for Windows.

use chrono::{NaiveDate, NaiveDateTime, TimeDelta};

use crate::counters::split_csv_line;

/// The build number in what `cmd /c ver` prints, such as `10.0.26100.4652` from
/// `Microsoft Windows [Version 10.0.26100.4652]`.
pub fn parse_os_build(ver: &str) -> Option<String> {
    let (_, rest) = ver.split_once("[Version ")?;
    let (build, _) = rest.split_once(']')?;
    let build = build.trim();
    (!build.is_empty() && build.chars().all(|c| c.is_ascii_digit() || c == '.')).then(|| build.to_owned())
}

/// A top-level window the driver looked at: its process, and whether it is the window measured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowAt {
    pub pid: u32,
    pub is_target: bool,
    /// Its window class, which names the window in a failure.
    pub class: String,
}

/// Checks that the measured window is the top-level window under the cursor before each notch:
/// a first-run dialog, a prompt of the app's own or another app's window there would take the
/// wheel and the run would measure it. `target_enabled` is whether the measured window takes
/// input: a modal dialog of the app disables it (Acrobat's "default PDF application" question).
pub fn target_under_cursor(at_cursor: Option<WindowAt>, target_enabled: bool) -> Result<(), String> {
    match at_cursor {
        Some(w) if w.is_target && target_enabled => Ok(()),
        Some(w) if w.is_target => Err("the app's window is disabled by one of its own dialogs; close first-run dialogs".to_owned()),
        Some(w) => Err(format!("another window (pid {}, class `{}`) is under the cursor; close first-run dialogs and prompts", w.pid, w.class)),
        None => Err("no window is under the cursor; close first-run dialogs".to_owned()),
    }
}

/// Checks that the measured window has the focus: an app without it may ignore the wheel (mPDF's
/// page view does), and the run would measure nothing.
pub fn app_has_focus(focused: Option<WindowAt>) -> Result<(), String> {
    match focused {
        Some(w) if w.is_target => Ok(()),
        Some(w) => Err(format!("the app's window does not have the focus; a window of pid {} (class `{}`) has it", w.pid, w.class)),
        None => Err("no window has the focus; the app's window should".to_owned()),
    }
}

/// Checks what `mpdf-cli ui state` printed: the job's PDF is open and active, nothing else is
/// still opening, and no password is asked for. Before that, a screenshot would show the start
/// screen or a prompt, not the document.
pub fn document_ready(state: &str, pdf: &str) -> Result<(), String> {
    let state: serde_json::Value = serde_json::from_str(state).map_err(|e| format!("`ui state` printed no state: {e}"))?;
    if state.get("password_prompt").and_then(serde_json::Value::as_bool) == Some(true) {
        return Err(format!("mPDF asks for a password to open {pdf}"));
    }
    if state.get("pending_opens").and_then(serde_json::Value::as_array).is_some_and(|p| !p.is_empty()) {
        return Err(format!("mPDF is still opening documents ({pdf} among them?)"));
    }
    let documents = state.get("documents").and_then(serde_json::Value::as_array).map_or(&[][..], Vec::as_slice);
    let active = documents.iter().find(|d| d.get("active").and_then(serde_json::Value::as_bool) == Some(true));
    match active.and_then(|d| d.get("path")).and_then(serde_json::Value::as_str) {
        Some(path) if path.replace('/', "\\").eq_ignore_ascii_case(&pdf.replace('/', "\\")) => Ok(()),
        Some(path) => Err(format!("the active document is {path}, not {pdf}")),
        None => Err(format!("no document is open; {pdf} did not open")),
    }
}

/// The name a refused job file `name` is archived under in `done`: its own, or with
/// `.refused-N` added when that (or its note, `<name>.error.txt`) is `taken` by an earlier job.
pub fn archive_name(name: &str, taken: impl Fn(&str) -> bool) -> Option<String> {
    (0u32..1000)
        .map(|n| if n == 0 { name.to_owned() } else { format!("{name}.refused-{n}") })
        .find(|file| !taken(file) && !taken(&format!("{file}.error.txt")))
}

/// The file name in a path; either separator may divide it, as a job is written on any system.
pub fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Checks that a window title contains `name` (case ignored): the app has opened the document.
pub fn title_names_document(title: &str, name: &str) -> Result<(), String> {
    if !name.is_empty() && title.to_lowercase().contains(&name.to_lowercase()) {
        Ok(())
    } else {
        Err(format!("the app's window title `{title}` does not name {name}: the document is not open"))
    }
}

/// The window station name (`rdp-tcp#1`) of session `id` in what `qwinsta` prints. A session
/// without one (a disconnected session) gives `None`.
pub fn session_name(qwinsta: &str, id: u32) -> Option<String> {
    qwinsta.lines().skip(1).find_map(|line| {
        let fields: Vec<&str> = line.trim_start_matches(['>', ' ']).split_whitespace().collect();
        // Name, user and id; a session without a user has only name and id before the state.
        let (name, rest) = fields.split_first()?;
        let found = rest.iter().take(2).any(|f| f.parse::<u32>().ok() == Some(id));
        (found && name.contains('#')).then(|| (*name).to_owned())
    })
}

/// One process in a listing: pid, parent pid and creation time (any monotonic unit; `None` when
/// it could not be read).
pub type ProcessEntry = (u32, u32, Option<u64>);

/// `root` and every process it started, and they in turn. Windows keeps a dead parent's pid in
/// its children and may give that pid to a new process, so a child counts only when it was
/// created no earlier than its parent: an older process naming a reused pid is not the app's,
/// and one whose time is unknown is left out. The walk is bounded so a cycle in the listing ends.
pub fn descendants(root: u32, processes: &[ProcessEntry]) -> Vec<u32> {
    let created = |pid: u32| processes.iter().find(|(p, _, _)| *p == pid).and_then(|(_, _, t)| *t);
    let mut found = vec![root];
    let mut next = 0;
    while let Some(&parent) = found.get(next) {
        next += 1;
        if found.len() > processes.len() {
            break;
        }
        let Some(born) = created(parent) else { continue };
        for &(pid, ppid, time) in processes {
            if ppid == parent && pid != parent && !found.contains(&pid) && time.is_some_and(|t| t >= born) {
                found.push(pid);
            }
        }
    }
    found
}

/// Fails when a notch went out more than `max_late_ms` after its planned time: the agent fell
/// behind (a busy server), so the input was not the planned steady stream.
pub fn on_schedule(index: usize, late_ms: f64, max_late_ms: f64) -> Result<(), String> {
    if late_ms <= max_late_ms {
        Ok(())
    } else {
        Err(format!("notch {index} went out {late_ms:.0} ms late (at most {max_late_ms:.0}); the server was too busy for a steady wheel"))
    }
}

/// One process in what `tasklist /fo csv /nh` prints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub image: String,
    pub pid: u32,
    pub session: u32,
}

/// Parses `tasklist /fo csv /nh`: `"Image Name","PID","Session Name","Session#","Mem Usage"`.
/// Lines that do not read (tasklist's "INFO: No tasks are running" among them) are skipped.
pub fn parse_tasklist(text: &str) -> Vec<Task> {
    text.lines()
        .filter_map(|line| {
            let cells = split_csv_line(line).ok()?;
            let (image, pid, session) = (cells.first()?, cells.get(1)?, cells.get(3)?);
            Some(Task { image: image.clone(), pid: pid.trim().parse().ok()?, session: session.trim().parse().ok()? })
        })
        .collect()
}

/// The pids of the tasks whose image, without `.exe`, is one of `names` (any case).
pub fn named_pids(tasks: &[Task], names: &[String]) -> Vec<u32> {
    tasks
        .iter()
        .filter(|t| {
            let stem = t.image.len().checked_sub(4).and_then(|cut| {
                let (stem, ext) = (t.image.get(..cut)?, t.image.get(cut..)?);
                ext.eq_ignore_ascii_case(".exe").then_some(stem)
            });
            let stem = stem.unwrap_or(&t.image);
            names.iter().any(|n| n.eq_ignore_ascii_case(stem))
        })
        .map(|t| t.pid)
        .collect()
}

/// A screen coordinate in the 0..=65535 range `SendInput` takes with `MOUSEEVENTF_ABSOLUTE`.
/// `extent` is the screen's width or height in pixels.
pub fn absolute(pixel: i32, extent: i32) -> i32 {
    let last = i64::from(extent.saturating_sub(1).max(1));
    let pixel = i64::from(pixel).clamp(0, last);
    i32::try_from(pixel * 65_535 / last).unwrap_or(65_535)
}

/// The fields of a Windows `SYSTEMTIME` as a time, `None` if they name no time.
pub fn system_time(year: u16, month: u16, day: u16, hour: u16, minute: u16, second: u16, millis: u16) -> Option<NaiveDateTime> {
    NaiveDate::from_ymd_opt(i32::from(year), u32::from(month), u32::from(day))?.and_hms_milli_opt(
        u32::from(hour),
        u32::from(minute),
        u32::from(second),
        u32::from(millis),
    )
}

/// How far local time is ahead of UTC, from two clock readings taken back to back, rounded to
/// whole minutes so the milliseconds between the readings fall away.
pub fn local_offset(local: NaiveDateTime, utc: NaiveDateTime) -> TimeDelta {
    let seconds = (local - utc).num_seconds();
    TimeDelta::minutes((seconds + seconds.signum() * 30) / 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_os_build_is_read_from_ver() {
        assert_eq!(parse_os_build("\r\nMicrosoft Windows [Version 10.0.26100.4652]\r\n").as_deref(), Some("10.0.26100.4652"));
        assert_eq!(parse_os_build("nonsense"), None);
    }

    #[test]
    fn the_target_must_be_under_the_cursor() {
        let window = |pid, is_target| Some(WindowAt { pid, is_target, class: "C".into() });
        assert!(target_under_cursor(window(42, true), true).is_ok());
        assert!(target_under_cursor(window(42, true), false).unwrap_err().contains("disabled"));
        // A prompt of the app's own process is not the measured window either.
        assert!(target_under_cursor(window(42, false), true).unwrap_err().contains("pid 42, class `C`"));
        assert!(target_under_cursor(window(7, false), true).unwrap_err().contains("pid 7"));
        assert!(target_under_cursor(None, true).is_err());
    }

    #[test]
    fn named_pids_match_the_image_without_its_extension() {
        let tasks = parse_tasklist(
            "\"Acrobat.EXE\",\"10\",\"RDP-Tcp#1\",\"3\",\"1 K\"\r\n\"msedgewebview2.exe\",\"11\",\"RDP-Tcp#1\",\"3\",\"1 K\"\r\n\"mpdfx.exe\",\"12\",\"RDP-Tcp#1\",\"3\",\"1 K\"\r\n",
        );
        assert_eq!(named_pids(&tasks, &["acrobat".into(), "msedgewebview2".into()]), [10, 11]);
        assert_eq!(named_pids(&tasks, &["mpdf".into()]), Vec::<u32>::new());
    }

    #[test]
    fn the_app_must_take_the_focus() {
        let window = |pid, is_target| Some(WindowAt { pid, is_target, class: "C".into() });
        assert!(app_has_focus(window(42, true)).is_ok());
        assert!(app_has_focus(window(42, false)).unwrap_err().contains("pid 42"));
        assert!(app_has_focus(window(7, false)).unwrap_err().contains("pid 7"));
        assert!(app_has_focus(None).is_err());
    }

    #[test]
    fn a_screenshot_waits_for_the_jobs_document() {
        let pdf = r"C:\bench\bench.pdf";
        let state = |docs: &str, pending: &str, password: bool| {
            format!(r#"{{"documents": {docs}, "pending_opens": {pending}, "password_prompt": {password}}}"#)
        };
        let open = r#"[{"active": true, "path": "C:\\Bench\\bench.pdf"}]"#;
        assert!(document_ready(&state(open, "[]", false), pdf).is_ok());
        assert!(document_ready(&state("[]", "[]", false), pdf).unwrap_err().contains("did not open"));
        assert!(document_ready(&state(open, r#"["x.pdf"]"#, false), pdf).unwrap_err().contains("still opening"));
        assert!(document_ready(&state(open, "[]", true), pdf).unwrap_err().contains("password"));
        let other = r#"[{"active": false, "path": "C:\\bench\\bench.pdf"}, {"active": true, "path": "C:\\o.pdf"}]"#;
        assert!(document_ready(&state(other, "[]", false), pdf).unwrap_err().contains("o.pdf"));
        assert!(document_ready("not json", pdf).is_err());
    }

    #[test]
    fn a_refused_job_does_not_replace_an_archived_one() {
        assert_eq!(archive_name("a.json", |_| false).as_deref(), Some("a.json"));
        let done = ["a.json", "a.json.refused-1.error.txt"];
        assert_eq!(archive_name("a.json", |f| done.contains(&f)).as_deref(), Some("a.json.refused-2"));
        assert_eq!(archive_name("a.json", |_| true), None);
    }

    #[test]
    fn the_title_must_name_the_document() {
        assert_eq!(file_name(r"C:\bench\bench.pdf"), "bench.pdf");
        assert_eq!(file_name("C:/bench/bench.pdf"), "bench.pdf");
        assert!(title_names_document("bench.pdf — mPDF", "bench.pdf").is_ok());
        assert!(title_names_document("Bench.PDF - Adobe Acrobat (64-bit)", "bench.pdf").is_ok());
        assert!(title_names_document("mPDF", "bench.pdf").unwrap_err().contains("not open"));
        // A PDF that shows its document title: the job names that title.
        assert!(title_names_document("Quarterly report — mPDF", "Quarterly report").is_ok());
        assert!(title_names_document("anything", "").is_err());
    }

    #[test]
    fn qwinsta_names_the_sessions_window_station() {
        let out = " SESSIONNAME               USERNAME                 ID  STATE   TYPE        DEVICE \r\n>services                                            0  Disc\r\n rdp-tcp#0                 rdtest                   14  Active\r\n rdp-tcp#1                 bench                    16  Active\r\n rdp-tcp                                         65537  Listen\r\n                           other                    17  Disc\r\n";
        assert_eq!(session_name(out, 16).as_deref(), Some("rdp-tcp#1"));
        assert_eq!(session_name(out, 14).as_deref(), Some("rdp-tcp#0"));
        assert_eq!(session_name(out, 0), None);
        assert_eq!(session_name(out, 17), None);
        assert_eq!(session_name(out, 1), None);
    }

    #[test]
    fn descendants_follow_the_tree_and_leave_others_out() {
        // 10 started 11, 11 started 12; 20 is unrelated; 30 and 31 name each other as parent.
        let tree = [(10, 1, Some(100)), (11, 10, Some(110)), (12, 11, Some(120)), (20, 1, Some(5)), (30, 31, Some(1)), (31, 30, Some(1))];
        assert_eq!(descendants(10, &tree), [10, 11, 12]);
        assert_eq!(descendants(99, &tree), [99]);
        assert_eq!(descendants(30, &tree), [30, 31]);
        // 40 is older than 10: its parent pid 10 was another, earlier process. 41's time is unknown.
        let reused = [(10, 1, Some(100)), (40, 10, Some(50)), (41, 10, None), (42, 10, Some(100))];
        assert_eq!(descendants(10, &reused), [10, 42]);
    }

    #[test]
    fn a_notch_far_behind_its_time_fails_the_run() {
        assert!(on_schedule(3, 97.0, 250.0).is_ok());
        assert!(on_schedule(3, 251.0, 250.0).unwrap_err().contains("notch 3"));
    }

    #[test]
    fn tasklist_rows_give_image_pid_and_session() {
        let text = "\"dwm.exe\",\"1234\",\"RDP-Tcp#0\",\"2\",\"40,120 K\"\r\nINFO: No tasks are running which match the specified criteria.\r\n\"x\",\"pid\",\"s\",\"1\",\"0 K\"\r\n";
        assert_eq!(parse_tasklist(text), [Task { image: "dwm.exe".into(), pid: 1234, session: 2 }]);
        assert!(parse_tasklist("").is_empty());
    }

    #[test]
    fn absolute_coordinates_span_the_screen() {
        assert_eq!(absolute(0, 1920), 0);
        assert_eq!(absolute(1919, 1920), 65_535);
        assert_eq!(absolute(960, 1920), 32_784);
        assert_eq!(absolute(-5, 1920), 0);
        assert_eq!(absolute(5000, 1920), 65_535);
        assert_eq!(absolute(0, 0), 0);
    }

    #[test]
    fn the_local_offset_is_rounded_to_minutes() {
        let utc = system_time(2026, 12, 4, 13, 0, 0, 0).unwrap();
        let local = system_time(2026, 12, 4, 14, 0, 0, 3).unwrap();
        assert_eq!(local_offset(local, utc), TimeDelta::hours(1));
        assert_eq!(local_offset(utc, local), TimeDelta::hours(-1));
        assert_eq!(local_offset(utc, utc), TimeDelta::zero());
        assert_eq!(system_time(2026, 13, 1, 0, 0, 0, 0), None);
    }
}
