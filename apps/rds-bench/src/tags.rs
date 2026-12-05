//! Portable parts of the Windows agent: reading what Windows commands print, and the checks
//! the driver makes before it turns the wheel. They live here so they are tested on every
//! system; the agent itself builds only for Windows.

use chrono::{NaiveDate, NaiveDateTime, TimeDelta};

use crate::counters::split_csv_line;

/// The build number in what `cmd /c ver` prints, such as `10.0.26100.4652` from
/// `Microsoft Windows [Version 10.0.26100.4652]`.
/// The `MachineGuid` value from `reg query HKLM\SOFTWARE\Microsoft\Cryptography /v MachineGuid`.
/// Whether the cursor is still where the run put it (within 2 px): moved onto another panel of
/// the same window, the notches would scroll that panel and not the document.
pub fn cursor_at(pos: Option<(i32, i32)>, target: (i32, i32)) -> Result<(), String> {
    match pos {
        Some((x, y)) if (x - target.0).abs() <= 2 && (y - target.1).abs() <= 2 => Ok(()),
        Some((x, y)) => Err(format!("the cursor moved from the measured point ({}, {}) to ({x}, {y})", target.0, target.1)),
        None => Err("the cursor position cannot be read".to_owned()),
    }
}

pub fn parse_machine_guid(reg: &str) -> Option<String> {
    reg.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        (words.next()?.eq_ignore_ascii_case("MachineGuid") && words.next()? == "REG_SZ").then(|| words.next().map(str::to_owned)).flatten()
    })
}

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

/// What a scroll run reads from `mpdf-cli ui state` before its first notch and after its last:
/// the active page (1-based) and zoom, the first page on screen and the top of its rectangle
/// (so a scroll within one tall page shows as progress), and the dialog or prompt holding the
/// window, if any.
#[derive(Debug, Clone, PartialEq)]
pub struct UiState {
    pub page: Option<u64>,
    pub zoom_percent: Option<f64>,
    pub view: Option<(u64, f64)>,
    pub modal: Option<String>,
}

/// Reads [`UiState`] from what `ui state` printed. An mPDF whose state has no `modal` field
/// cannot say whether a prompt took the wheel, so it is refused rather than read as "none".
pub fn parse_ui_state(text: &str) -> Result<UiState, String> {
    let state: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("`ui state` printed no state: {e}"))?;
    let modal = match state.get("modal") {
        Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(title)) => Some(title.clone()),
        _ => return Err("`ui state` has no `modal` field (an mPDF older than this rds-bench?)".to_owned()),
    };
    let active = state.get("active");
    let page = active.and_then(|a| a.get("page")).and_then(serde_json::Value::as_u64);
    let zoom_percent = active.and_then(|a| a.get("zoom_percent")).and_then(serde_json::Value::as_f64);
    let first_on_screen = active.and_then(|a| a.get("pages_on_screen")).and_then(|p| p.get(0));
    let view = first_on_screen.and_then(|p| {
        let top = p.get("rect").and_then(|r| r.get(1)).and_then(serde_json::Value::as_f64)?;
        Some((p.get("page")?.as_u64()?, top))
    });
    Ok(UiState { page, zoom_percent, view, modal })
}

/// Why a scroll run did not measure scrolling, from mPDF's state before the first notch and
/// after the last: a dialog or prompt held the window (the notches went to it), or neither the
/// page, the zoom nor the view within the page moved (the notches went nowhere). `None` for a
/// run that moved.
pub fn progress_verdict(before: &UiState, after: &UiState) -> Option<String> {
    if let Some(title) = before.modal.as_ref().or(after.modal.as_ref()) {
        return Some(format!("modal: {title}"));
    }
    let (Some(from), Some(to)) = (before.page, after.page) else {
        return Some("no progress: no document is active".to_owned());
    };
    let zoomed = matches!((before.zoom_percent, after.zoom_percent), (Some(a), Some(b)) if a != b);
    let moved = matches!((before.view, after.view), (Some(a), Some(b)) if a != b);
    if from != to || zoomed || moved {
        return None;
    }
    Some(match after.zoom_percent {
        Some(zoom) => format!("no progress: page {to} before and after, at {zoom} %"),
        None => format!("no progress: page {to} before and after"),
    })
}

/// Notches a zoom run turns the same way before it turns back. Not a divisor of the default
/// plan's 400 notches, so the run does not end at the zoom it started at, which the progress
/// check would take for no change.
pub const ZOOM_TURN: usize = 15;

/// The wheel delta of notch `index`: one notch down (`-120`) for scrolling; for a zoom run
/// (`ctrl`) [`ZOOM_TURN`] notches in, then as many out, and so on, so the zoom changes with every notch
/// instead of stopping at mPDF's smallest or largest zoom after a few seconds.
pub fn notch_delta(index: usize, ctrl: bool) -> i32 {
    if ctrl && (index / ZOOM_TURN).is_multiple_of(2) { 120 } else { -120 }
}

/// The affinity mask of the first `count` logical processors: `count` low bits set, all of them
/// from 64 on.
pub fn affinity_mask(count: u32) -> usize {
    1usize.checked_shl(count).map_or(usize::MAX, |bit| bit - 1)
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

/// Whether `qwinsta` lists session `id` as disconnected (`Disc`). A session it does not list,
/// or output that does not read, is not shown disconnected.
pub fn session_disconnected(qwinsta: &str, id: u32) -> bool {
    qwinsta.lines().skip(1).any(|line| {
        let fields: Vec<&str> = line.trim_start_matches(['>', ' ']).split_whitespace().collect();
        fields.iter().position(|f| f.parse::<u32>().ok() == Some(id)).is_some_and(|at| fields.get(at + 1) == Some(&"Disc"))
    })
}

/// Fails when a notch went out more than `max_late_ms` after its planned time: the agent fell
/// behind (a busy server), so the input was not the planned steady stream.
/// Whether `at` is still before the end of the scroll phase: a notch at or after it would land in
/// the idle phase, which counts as time without input.
pub fn before_end<T: PartialOrd>(at: T, end: T) -> Result<(), ()> {
    if at < end { Ok(()) } else { Err(()) }
}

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

    fn state(page: u64, modal: Option<&str>) -> UiState {
        UiState { page: Some(page), zoom_percent: None, view: None, modal: modal.map(str::to_owned) }
    }

    #[test]
    fn a_run_whose_page_did_not_move_or_that_shows_a_dialog_is_invalid() {
        assert_eq!(progress_verdict(&state(1, None), &state(1, None)), Some("no progress: page 1 before and after".into()));
        assert_eq!(progress_verdict(&state(1, None), &state(37, Some("Open link?"))), Some("modal: Open link?".into()));
        assert_eq!(progress_verdict(&state(1, None), &state(37, None)), None);
        // A prompt already open before the first notch took the wheel from the start.
        assert_eq!(progress_verdict(&state(1, Some("Save changes?")), &state(37, None)), Some("modal: Save changes?".into()));
        // A zoom series moves the zoom, not necessarily the page.
        let zoom = |page, zoom| UiState { page: Some(page), zoom_percent: Some(zoom), view: None, modal: None };
        assert_eq!(progress_verdict(&zoom(1, 100.0), &zoom(1, 400.0)), None);
        assert_eq!(progress_verdict(&zoom(1, 100.0), &zoom(1, 100.0)), Some("no progress: page 1 before and after, at 100 %".into()));
        let none = UiState { page: None, zoom_percent: None, view: None, modal: None };
        assert_eq!(progress_verdict(&none, &none), Some("no progress: no document is active".into()));
        // A scroll within one tall page moves the page's rectangle, not the page number.
        let view = |top| UiState { page: Some(1), zoom_percent: Some(800.0), view: Some((1, top)), modal: None };
        assert_eq!(progress_verdict(&view(100.0), &view(-2400.0)), None);
        assert!(progress_verdict(&view(100.0), &view(100.0)).is_some());
    }

    #[test]
    fn a_zoom_run_turns_back_before_it_reaches_a_limit() {
        assert!((0..400).all(|i| notch_delta(i, false) == -120));
        let zoom: Vec<i32> = (0..60).map(|i| notch_delta(i, true)).collect();
        assert!(zoom[..15].iter().all(|d| *d == 120) && zoom[15..30].iter().all(|d| *d == -120));
        assert!(zoom[30..45].iter().all(|d| *d == 120) && zoom[45..].iter().all(|d| *d == -120));
        // Never more than fifteen steps from where it started, and not back there after the
        // default plan's 400 notches.
        let mut level = 0i32;
        for i in 0..400 {
            level += notch_delta(i, true).signum();
            assert!((0..=15).contains(&level), "notch {i}: {level}");
        }
        assert_ne!(level, 0);
    }

    #[test]
    fn an_affinity_names_the_first_processors() {
        assert_eq!(affinity_mask(1), 0b1);
        assert_eq!(affinity_mask(4), 0b1111);
        assert_eq!(affinity_mask(64), usize::MAX);
    }

    #[test]
    fn ui_state_is_read_from_what_mpdf_cli_printed() {
        let text = r#"{"active": {"page": 3, "zoom_percent": 125.0}, "modal": "Open this web page?", "documents": []}"#;
        assert_eq!(
            parse_ui_state(text).unwrap(),
            UiState { page: Some(3), zoom_percent: Some(125.0), view: None, modal: Some("Open this web page?".into()) }
        );
        assert_eq!(
            parse_ui_state(r#"{"active": null, "modal": null}"#).unwrap(),
            UiState { page: None, zoom_percent: None, view: None, modal: None }
        );
        let text = r#"{"active": {"page": 1, "zoom_percent": 400.0, "pages_on_screen": [{"page": 1, "rect": [0.0, -812.5, 900.0, 3000.0]}]}, "modal": null}"#;
        assert_eq!(parse_ui_state(text).unwrap().view, Some((1, -812.5)));
        // An mPDF without the `modal` field cannot say whether a prompt is open.
        assert!(parse_ui_state(r#"{"active": {"page": 1}}"#).unwrap_err().contains("modal"));
        assert!(parse_ui_state("not json").is_err());
    }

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
    fn only_a_session_listed_as_disc_is_disconnected() {
        let out = " SESSIONNAME   USERNAME   ID  STATE\r\n rdp-tcp#0     bench      27  Active\r\n               other      17  Disc\r\n";
        assert!(session_disconnected(out, 17));
        // Active (a locked desktop stays Active), not listed, or no output: not shown.
        assert!(!session_disconnected(out, 27));
        assert!(!session_disconnected(out, 5));
        assert!(!session_disconnected("", 17));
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

    #[test]
    fn a_notch_at_or_after_the_end_of_scrolling_is_refused() {
        assert_eq!(super::before_end(9, 10), Ok(()));
        assert_eq!(super::before_end(10, 10), Err(()));
        assert_eq!(super::before_end(11, 10), Err(()));
    }

    #[test]
    fn the_machine_guid_is_read_from_reg() {
        let reg =
            "\r\nHKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Cryptography\r\n    MachineGuid    REG_SZ    6f1a2b3c-0000-4000-8000-123456789abc\r\n\r\n";
        assert_eq!(super::parse_machine_guid(reg).as_deref(), Some("6f1a2b3c-0000-4000-8000-123456789abc"));
        assert_eq!(super::parse_machine_guid("ERROR: not found"), None);
    }

    #[test]
    fn a_cursor_moved_off_the_measured_point_stops_the_run() {
        assert_eq!(super::cursor_at(Some((501, 399)), (500, 400)), Ok(()));
        assert!(super::cursor_at(Some((120, 400)), (500, 400)).is_err_and(|e| e.contains("(120, 400)")));
        assert!(super::cursor_at(None, (500, 400)).is_err());
    }
}
