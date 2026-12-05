//! The soak job: hours of the same cycle with the app open, while the Remote Desktop session is
//! disconnected and reconnected from outside. Each cycle turns the wheel, goes back to the first
//! page and takes two pictures of it; a row of the app's resources is written every minute. The
//! verdict says whether GDI and USER objects, handles and private memory stayed flat after the
//! warm-up, and whether every cycle's pictures match the first cycle's.
//!
//! The Windows side is in `driver.rs`; what is here also runs where the results are read.

use std::path::Path;
#[cfg(any(windows, test))]
use std::process::{Command, Output, Stdio};
#[cfg(any(windows, test))]
use std::time::{Duration, Instant};

use chrono::{NaiveDateTime, TimeDelta};
use serde::Serialize;

use crate::counters::TIME_FORMAT;

#[cfg(windows)]
/// Wheel notches each cycle turns, down the document.
pub const NOTCHES_PER_CYCLE: u32 = 300;
#[cfg(windows)]
/// How fast a cycle turns them.
pub const NOTCHES_PER_SECOND: u32 = 20;
#[cfg(windows)]
/// How long the app gets after `Home` before its pictures are taken.
pub const SETTLE_AFTER_HOME: Duration = Duration::from_secs(5);
#[cfg(windows)]
/// How often a row of `soak.csv` is written.
pub const ROW_INTERVAL: Duration = Duration::from_secs(60);
/// The header of `soak.csv`. Each row sums the app's processes (its job object); a value that
/// could not be read for every process is a blank cell, which the verdict leaves out.
pub const SOAK_CSV_HEADER: &str = "time,gdi,user,handles,private_bytes";
/// The header of `cycles.csv`, one row per cycle: when it was planned to start and when its
/// scrolling did (`late_s` later, after waiting for the session to be connected), the notches
/// sent, whether the window was still maximised when the cycle began and when its screen was
/// captured (a reconnect can un-maximise it, which changes the picture), whether the screen
/// capture worked (`ok`, `failed`, or blank when none was taken), whether the pictures, taken in one
/// connection, followed a disconnect (`reconnected`), whether the cycle did all it should
/// (`complete`: every notch, the view moved, page 1 after `Home`, a capture, all within the
/// cycle), and what went wrong.
pub const CYCLES_CSV_HEADER: &str =
    "cycle,planned,scroll_start,late_s,notches,maximized_before,maximized_at_capture,screen,reconnected,complete,note";
#[cfg(windows)]
/// How long an external tool the agent runs (`cmd`, `wevtutil`, `tasklist`, `typeperf`,
/// `taskkill`) may take before it is ended and the run fails with that as its error.
pub const TOOL_TIMEOUT: Duration = Duration::from_secs(30);
/// Bytes per MB in the verdict: MiB, as Windows counts memory.
pub const MIB: u64 = 1024 * 1024;

/// The most each measure may move after the warm-up for the soak to count as flat.
pub const MAX_OBJECT_RANGE: u32 = 2;
pub const MAX_HANDLES_PER_HOUR: f64 = 10.0;
pub const MAX_PRIVATE_MB_PER_HOUR: f64 = 2.0;
pub const MAX_PEAK_OVER_WARMUP_MB: f64 = 32.0;

/// The two pictures each cycle takes: mPDF's own buffer through `ui screenshot`, and the window
/// as the session's screen shows it, which is what proves the picture after a reconnect.
pub const PICTURES: [&str; 2] = ["cycle", "screen"];

/// The file of a cycle's picture of one kind: `cycle-3.png`, `screen-3.png`.
pub fn picture_name(kind: &str, cycle: u32) -> String {
    format!("{kind}-{cycle}.png")
}

/// The environment variable that hands the capture script its output path, so no path is ever
/// written into the script's text.
#[cfg(any(windows, test))]
pub const CAPTURE_OUT_VAR: &str = "RDS_BENCH_CAPTURE_OUT";

/// The PowerShell script that copies the screen rectangle at (`left`, `top`), `width` × `height`
/// pixels, to the PNG named by [`CAPTURE_OUT_VAR`]. Only the four numbers go into its text; a
/// rectangle with no area gives `None`. Any error stops the script with a non-zero exit.
#[cfg(any(windows, test))]
pub fn capture_script(left: i32, top: i32, width: i32, height: i32) -> Option<String> {
    if width <= 0 || height <= 0 {
        return None;
    }
    Some(format!(
        "$ErrorActionPreference = 'Stop'; Add-Type -AssemblyName System.Drawing; \
         $bitmap = New-Object System.Drawing.Bitmap({width}, {height}, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb); \
         $graphics = [System.Drawing.Graphics]::FromImage($bitmap); \
         try {{ $graphics.CopyFromScreen({left}, {top}, 0, 0, $bitmap.Size); \
         $bitmap.Save($env:{CAPTURE_OUT_VAR}, [System.Drawing.Imaging.ImageFormat]::Png) }} \
         finally {{ $graphics.Dispose(); $bitmap.Dispose() }}"
    ))
}

/// Whether the screen capture shows what mPDF's buffer holds at the same size. The buffer is
/// the window's client area in pixels; a capture of another size was taken in scaled
/// coordinates (display scaling above 100 % seen by a process that is not DPI aware) and shows
/// a part of the window, which compared with the next cycle's same part could pass while the
/// rest of the window is wrong.
#[cfg(any(windows, test))]
pub fn capture_size_matches(buffer: &Path, screen: &Path) -> Result<(), String> {
    let (bw, bh) = crate::png_diff::size(buffer)?;
    let (sw, sh) = crate::png_diff::size(screen)?;
    if (bw, bh) != (sw, sh) {
        return Err(format!("the capture is {sw}×{sh} pixels but mPDF's buffer is {bw}×{bh}: the screen was read in scaled coordinates"));
    }
    Ok(())
}

/// One row of `soak.csv`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SoakRow {
    /// Local time, typeperf's format.
    pub time: NaiveDateTime,
    pub gdi: Option<u32>,
    pub user: Option<u32>,
    pub handles: Option<u32>,
    pub private_bytes: Option<u64>,
}

impl SoakRow {
    /// The row as a line of `soak.csv`, without the line end.
    #[cfg(any(windows, test))]
    pub fn to_csv(self) -> String {
        let cell = |v: Option<u64>| v.map_or_else(String::new, |v| v.to_string());
        format!(
            "{},{},{},{},{}",
            self.time.format(TIME_FORMAT),
            cell(self.gdi.map(u64::from)),
            cell(self.user.map(u64::from)),
            cell(self.handles.map(u64::from)),
            cell(self.private_bytes)
        )
    }
}

/// Most rows read: four days of one a minute. `soak.csv` comes from the server.
const MAX_ROWS: usize = 4 * 24 * 60;

/// Reads `soak.csv`. A cut-off last line (the agent ended while writing it) is left out.
pub fn parse_soak_csv(text: &str) -> Result<Vec<SoakRow>, String> {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some(SOAK_CSV_HEADER) {
        return Err(format!("the first line is not `{SOAK_CSV_HEADER}`"));
    }
    let complete = if text.ends_with('\n') { usize::MAX } else { text.lines().count().saturating_sub(2) };
    let mut rows = Vec::new();
    for (index, line) in lines.enumerate().filter(|(_, l)| !l.trim().is_empty()) {
        if index >= complete {
            break;
        }
        if rows.len() >= MAX_ROWS {
            return Err(format!("more than {MAX_ROWS} rows"));
        }
        let number = index + 2;
        // At most six cells: five and one more to see that there are too many.
        let cells: Vec<&str> = line.splitn(6, ',').map(str::trim).collect();
        let [time, gdi, user, handles, private] = cells.as_slice() else {
            return Err(format!(
                "line {number}: expected 5 cells, got {}",
                if cells.len() == 6 { "more".to_owned() } else { cells.len().to_string() }
            ));
        };
        let time = NaiveDateTime::parse_from_str(time, TIME_FORMAT).map_err(|e| format!("line {number}: time `{time}`: {e}"))?;
        let number_in = |cell: &str| -> Result<Option<u64>, String> {
            if cell.is_empty() { Ok(None) } else { cell.parse().map(Some).map_err(|_| format!("line {number}: `{cell}` is not a count")) }
        };
        let small = |cell: &str| -> Result<Option<u32>, String> {
            number_in(cell)?.map(|v| u32::try_from(v).map_err(|_| format!("line {number}: `{cell}` is too large"))).transpose()
        };
        rows.push(SoakRow { time, gdi: small(gdi)?, user: small(user)?, handles: small(handles)?, private_bytes: number_in(private)? });
    }
    Ok(rows)
}

/// What `soak-summary` prints.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SoakVerdict {
    /// Largest less smallest GDI objects after the warm-up.
    pub gdi_range: u32,
    /// The same for USER objects.
    pub user_range: u32,
    /// Handles gained per hour after the warm-up (least-squares slope).
    pub handles_per_hour: f64,
    /// Private memory gained per hour after the warm-up, MiB (least-squares slope).
    pub private_mb_per_hour: f64,
    /// The largest private memory after the warm-up less the largest during it, MiB.
    pub private_peak_over_warmup_mb: f64,
    /// Every cycle's pictures are identical to the first cycle's, and each cycle's screen
    /// capture to its own buffer picture.
    pub screenshots_identical: bool,
    /// Every cycle sent all its notches, came back to page 1 and was captured
    /// (`cycles.csv`'s `complete`).
    pub cycles_complete: bool,
    /// Cycles after the first that followed a disconnect: the pictures after a reconnect are
    /// what the soak is for, so at least one is needed.
    pub reconnects_seen: u32,
    /// All of the limits held. Too few rows after the warm-up to tell (fewer than two with every
    /// value) is not flat; the measures it could not work out are then 0.
    pub flat: bool,
}

/// The verdict over `rows`, the first `warmup_minutes` (from the first row) being the warm-up,
/// and `picture_max`: the largest channel difference of each later cycle's pictures against the
/// first cycle's (255 for one that is missing or cannot be compared). No pictures at all is not
/// identical. `cycles` is what `cycles.csv` says ([`check_cycles`]): every cycle complete and at
/// least one reconnect are needed.
pub fn verdict(rows: &[SoakRow], warmup_minutes: u32, picture_max: &[u8], cycles: &CycleCheck, planned_minutes: u32) -> SoakVerdict {
    let cycles_complete = cycles.reasons.is_empty();
    let first = rows.iter().map(|r| r.time).min();
    // A time near the end of what chrono holds (the file comes from the server) leaves no
    // warm-up end, and so nothing after it: not flat, never a panic.
    let warmup_end = first.and_then(|t| t.checked_add_signed(TimeDelta::minutes(i64::from(warmup_minutes))));
    // The row at the boundary belongs to both, so the warm-up always has the first row.
    let warm: Vec<&SoakRow> = rows.iter().filter(|r| warmup_end.is_some_and(|end| r.time <= end)).collect();
    let after: Vec<&SoakRow> = rows.iter().filter(|r| warmup_end.is_some_and(|end| r.time >= end)).collect();
    let hours = |r: &SoakRow| first.map_or(0.0, |f| (r.time - f).as_seconds_f64() / 3600.0);
    let range = |get: fn(&SoakRow) -> Option<u32>| {
        let values: Vec<u32> = after.iter().filter_map(|r| get(r)).collect();
        values.iter().max().zip(values.iter().min()).map_or(0, |(max, min)| max - min)
    };
    // Each measure reads the rows that have its value, but a verdict needs at least two rows
    // with every value: two rows of objects and two others of memory prove nothing together.
    // Counted by minute: rows the sampler wrote together to catch up count once.
    let complete_rows = after
        .iter()
        .filter(|r| r.gdi.is_some() && r.user.is_some() && r.handles.is_some() && r.private_bytes.is_some())
        .map(|r| r.time.and_utc().timestamp().div_euclid(60))
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let slope = |get: &dyn Fn(&SoakRow) -> Option<f64>| {
        let points: Vec<(f64, f64)> = after.iter().filter_map(|r| Some((hours(r), get(r)?))).collect();
        least_squares_slope(&points)
    };
    let mb = |bytes: u64| bytes as f64 / MIB as f64;
    let gdi_range = range(|r| r.gdi);
    let user_range = range(|r| r.user);
    let handles = slope(&|r| r.handles.map(f64::from));
    let private = slope(&|r| r.private_bytes.map(mb));
    let peak = |set: &[&SoakRow]| set.iter().filter_map(|r| r.private_bytes).max();
    let over = peak(&after).zip(peak(&warm)).map(|(after, warm)| mb(after) - mb(warm));
    let screenshots_identical = !picture_max.is_empty() && picture_max.iter().all(|max| *max == 0);
    // Readings that stopped part way, or a file cut short, leave the rest of the soak
    // unmeasured: of the rows planned after the warm-up (one a minute), at least nine in ten
    // must be there with every value.
    let planned_after = usize::try_from(planned_minutes.saturating_sub(warmup_minutes)).unwrap_or(usize::MAX);
    let covered = complete_rows >= 2 && complete_rows.saturating_mul(10) >= planned_after.saturating_mul(9);
    let flat = covered
        && gdi_range <= MAX_OBJECT_RANGE
        && user_range <= MAX_OBJECT_RANGE
        && handles.is_some_and(|h| h <= MAX_HANDLES_PER_HOUR)
        && private.is_some_and(|p| p <= MAX_PRIVATE_MB_PER_HOUR)
        && over.is_some_and(|o| o <= MAX_PEAK_OVER_WARMUP_MB)
        && screenshots_identical
        && cycles_complete
        && cycles.reconnects >= 1;
    SoakVerdict {
        gdi_range,
        user_range,
        handles_per_hour: handles.unwrap_or(0.0),
        private_mb_per_hour: private.unwrap_or(0.0),
        private_peak_over_warmup_mb: over.unwrap_or(0.0),
        screenshots_identical,
        cycles_complete,
        reconnects_seen: cycles.reconnects,
        flat,
    }
}

/// The least-squares slope of `points` (x, y); `None` for fewer than two distinct x values.
fn least_squares_slope(points: &[(f64, f64)]) -> Option<f64> {
    let points: Vec<(f64, f64)> = points.iter().copied().filter(|(x, y)| x.is_finite() && y.is_finite()).collect();
    if points.len() < 2 {
        return None;
    }
    let n = points.len() as f64;
    let mean_x = points.iter().map(|(x, _)| x).sum::<f64>() / n;
    let mean_y = points.iter().map(|(_, y)| y).sum::<f64>() / n;
    let sxx: f64 = points.iter().map(|(x, _)| (x - mean_x).powi(2)).sum();
    let sxy: f64 = points.iter().map(|(x, y)| (x - mean_x) * (y - mean_y)).sum();
    (sxx > 0.0).then(|| sxy / sxx)
}

/// Each later cycle's pictures against the first cycle's, both kinds ([`PICTURES`]), and each
/// cycle's screen capture against its own buffer picture, so a screen that stayed black or stale
/// in every cycle alike does not pass: the largest channel difference, 255 for a picture that is
/// missing or cannot be compared, and a note for each of those.
pub fn picture_diffs(dir: &Path, cycles: u32) -> (Vec<u8>, Vec<String>) {
    let mut diffs = Vec::new();
    let mut notes = Vec::new();
    for cycle in 1..=cycles {
        let (buffer, screen) = (picture_name("cycle", cycle), picture_name("screen", cycle));
        match crate::png_diff::compare(&dir.join(&buffer), &dir.join(&screen)) {
            Ok(diff) => {
                if diff.max_channel > 0 {
                    notes.push(format!("{screen} differs from {buffer} in {} pixels", diff.pixels_differing));
                }
                diffs.push(diff.max_channel);
            }
            Err(why) => {
                notes.push(format!("{screen} against {buffer}: {why}"));
                diffs.push(u8::MAX);
            }
        }
    }
    for kind in PICTURES {
        let first = dir.join(picture_name(kind, 1));
        for cycle in 2..=cycles {
            let path = dir.join(picture_name(kind, cycle));
            match crate::png_diff::compare(&first, &path) {
                Ok(diff) => diffs.push(diff.max_channel),
                Err(why) => {
                    notes.push(format!("{} against {}: {why}", picture_name(kind, cycle), picture_name(kind, 1)));
                    diffs.push(u8::MAX);
                }
            }
        }
    }
    (diffs, notes)
}

/// What `cycles.csv` says about the cycles: why some are not complete, and how many cycles
/// after the first followed a disconnect.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CycleCheck {
    /// A row whose `complete` is not `true`, a cycle with no row, a row for a cycle beyond the
    /// job's, or a file that does not read. Empty when every cycle has one complete row.
    pub reasons: Vec<String>,
    /// Cycles after the first whose `reconnected` is `true`.
    pub reconnects: u32,
}

/// Reads `cycles.csv` for the job's `cycles` ([`CycleCheck`]).
pub fn check_cycles(text: &str, cycles: u32) -> CycleCheck {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some(CYCLES_CSV_HEADER) {
        return CycleCheck { reasons: vec![format!("cycles.csv: the first line is not `{CYCLES_CSV_HEADER}`")], reconnects: 0 };
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut reasons = Vec::new();
    let mut reconnects = 0u32;
    for line in lines.filter(|l| !l.trim().is_empty()) {
        // A corrupt file must not grow the list without bound; a hundred reasons say enough.
        if reasons.len() >= 100 {
            reasons.push("cycles.csv: more lines that do not check; stopped reading".into());
            break;
        }
        let cells: Vec<&str> = line.splitn(11, ',').collect();
        let (Some(cycle), Some(reconnected), Some(complete)) = (cells.first().and_then(|c| c.trim().parse::<u32>().ok()), cells.get(8), cells.get(9))
        else {
            reasons.push(format!("cycles.csv: a line that does not read: `{}`", line.chars().take(80).collect::<String>()));
            continue;
        };
        if cycle == 0 || cycle > cycles || !seen.insert(cycle) {
            reasons.push(format!("cycles.csv: an unexpected row for cycle {cycle}"));
        } else {
            if complete.trim() != "true" {
                reasons.push(format!("cycle {cycle} is not complete: {}", cells.get(10).map_or("", |n| n.trim())));
            }
            if cycle > 1 && reconnected.trim() == "true" {
                reconnects = reconnects.saturating_add(1);
            }
        }
        if reasons.len() > 100 {
            break;
        }
    }
    reasons.extend((1..=cycles).filter(|c| !seen.contains(c)).take(100).map(|c| format!("cycle {c} has no row in cycles.csv")));
    CycleCheck { reasons, reconnects }
}

#[cfg(any(windows, test))]
/// Most output kept from a tool; more is read and dropped, so the tool never stalls on a full
/// pipe.
const MAX_TOOL_OUTPUT: u64 = 64 * 1024;

#[cfg(any(windows, test))]
/// How long an ended tool is waited for before it is left behind.
const REAP_LIMIT: Duration = Duration::from_secs(5);

#[cfg(any(windows, test))]
/// Why a tool run by [`run_with_timeout`] gave no output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolError {
    /// It could not be started, or waiting for it failed.
    Failed(String),
    /// It did not finish in time and was ended.
    TimedOut(String),
}

#[cfg(any(windows, test))]
impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed(why) | Self::TimedOut(why) => f.write_str(why),
        }
    }
}

#[cfg(any(windows, test))]
/// Runs `command` with no input and its output captured, and ends it when it has not finished
/// within `limit`, which is then an error: a hung tool fails the run instead of stopping the
/// agent. The output is cut at 64 KiB. A process the tool started that keeps its output open
/// past the limit is an error too.
pub fn run_with_timeout(command: &mut Command, limit: Duration) -> Result<Output, ToolError> {
    let what =
        format!("{} {}", command.get_program().to_string_lossy(), command.get_args().map(|a| a.to_string_lossy()).collect::<Vec<_>>().join(" "));
    let what = what.trim_end().to_owned();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| ToolError::Failed(format!("cannot run {what}: {e}")))?;
    let readers = read_all(child.stdout.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>))
        .and_then(|out| Ok((out, read_all(child.stderr.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>))?)));
    // Ended and then waited for at most a few seconds: a tool that cannot be ended (Windows
    // still cancelling its I/O) must not hold the agent either. It is then left behind.
    let end_child = |child: &mut std::process::Child| {
        let _ = child.kill();
        let reaped = Instant::now() + REAP_LIMIT;
        while matches!(child.try_wait(), Ok(None)) && Instant::now() < reaped {
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let (stdout, stderr) = match readers {
        Ok(readers) => readers,
        Err(why) => {
            end_child(&mut child);
            return Err(ToolError::Failed(why));
        }
    };
    let end = Instant::now() + limit;
    let timed_out = || ToolError::TimedOut(format!("{what} did not finish within {} s and was ended", limit.as_secs()));
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= end => {
                end_child(&mut child);
                return Err(timed_out());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                end_child(&mut child);
                return Err(ToolError::Failed(format!("{what}: {e}")));
            }
        }
    };
    let collect = |rx: std::sync::mpsc::Receiver<Vec<u8>>| rx.recv_timeout(end.saturating_duration_since(Instant::now())).map_err(|_| timed_out());
    Ok(Output { status, stdout: collect(stdout)?, stderr: collect(stderr)? })
}

#[cfg(any(windows, test))]
/// Reads a pipe to its end on its own thread, keeping the first [`MAX_TOOL_OUTPUT`] bytes; the
/// result arrives on the channel. A refused thread is an error, not a panic.
fn read_all(pipe: Option<Box<dyn std::io::Read + Send>>) -> Result<std::sync::mpsc::Receiver<Vec<u8>>, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("tool output".into())
        .spawn(move || {
            use std::io::Read as _;
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = (&mut pipe).take(MAX_TOOL_OUTPUT).read_to_end(&mut bytes);
                let _ = std::io::copy(&mut pipe, &mut std::io::sink());
            }
            let _ = tx.send(bytes);
        })
        .map_err(|e| format!("cannot start a tool output thread: {e}"))?;
    Ok(rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDateTime, TimeDelta};

    fn png(path: &Path, width: u32, height: u32) {
        let file = std::fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let pixels = usize::try_from(width * height * 4).unwrap();
        encoder.write_header().unwrap().write_image_data(&vec![200; pixels]).unwrap();
    }

    /// At 125 % display scaling a process that is not DPI aware read the window as 1536×792 and
    /// captured that corner of the 1920×991 window: a capture of another size than mPDF's buffer
    /// is refused instead of compared.
    #[test]
    fn a_capture_of_another_size_than_the_buffer_is_refused() {
        let dir = std::env::temp_dir().join(format!("rds-bench-capture-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (buffer, screen) = (dir.join("cycle-1.png"), dir.join("screen-1.png"));
        png(&buffer, 40, 20);
        png(&screen, 32, 16);
        let why = capture_size_matches(&buffer, &screen).unwrap_err();
        assert!(why.contains("32×16") && why.contains("40×20"), "{why}");
        png(&screen, 40, 20);
        assert_eq!(capture_size_matches(&buffer, &screen), Ok(()));
        std::fs::write(&screen, b"not a png").unwrap();
        assert!(capture_size_matches(&buffer, &screen).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The minutes the test soaks plan: the eight hours of [`rows`].
    const PLANNED: u32 = 8 * 60;

    /// Every cycle complete, one after a reconnect.
    fn cycles_ok() -> CycleCheck {
        CycleCheck { reasons: Vec::new(), reconnects: 1 }
    }

    fn start() -> NaiveDateTime {
        NaiveDateTime::parse_from_str("12/04/2026 20:00:00.000", crate::counters::TIME_FORMAT).unwrap()
    }

    /// Eight hours of rows a minute apart; `private(minute)` gives the private bytes. GDI wobbles
    /// by one object, as it does when a menu opens and closes.
    fn rows(private: impl Fn(u32) -> u64) -> Vec<SoakRow> {
        (0..8 * 60)
            .map(|minute| SoakRow {
                time: start() + TimeDelta::minutes(i64::from(minute)),
                gdi: Some(500 + minute % 2),
                user: Some(300),
                handles: Some(400),
                private_bytes: Some(private(minute)),
            })
            .collect()
    }

    /// Grows by 50 MiB in the first hour (warm-up), then stays.
    fn rows_flat() -> Vec<SoakRow> {
        rows(|minute| (200 + u64::from(minute.min(60)) * 50 / 60) * MIB)
    }

    fn rows_with_private_growth_mb_per_hour(mb: f64) -> Vec<SoakRow> {
        rows(|minute| 200 * MIB + (f64::from(minute) / 60.0 * mb * MIB as f64) as u64)
    }

    #[test]
    fn a_flat_soak_passes_and_a_leak_fails() {
        assert!(verdict(&rows_flat(), 60, &[0, 0, 0], &cycles_ok(), PLANNED).flat);
        let leaking = rows_with_private_growth_mb_per_hour(5.0);
        let v = verdict(&leaking, 60, &[0, 0, 0], &cycles_ok(), PLANNED);
        assert!(!v.flat && v.private_mb_per_hour > 4.9);
        assert!(!verdict(&rows_flat(), 60, &[0, 3, 0], &cycles_ok(), PLANNED).screenshots_identical);
    }

    #[test]
    fn handles_or_objects_that_grow_fail_and_too_few_rows_prove_nothing() {
        let mut growing = rows_flat();
        for (minute, row) in growing.iter_mut().enumerate() {
            row.handles = Some(400 + u32::try_from(minute).unwrap() / 4); // 15 an hour
        }
        let v = verdict(&growing, 60, &[0], &cycles_ok(), PLANNED);
        assert!(!v.flat && v.handles_per_hour > 14.0, "{v:?}");
        let mut gdi = rows_flat();
        gdi.last_mut().unwrap().gdi = Some(510);
        assert_eq!(verdict(&gdi, 60, &[0], &cycles_ok(), PLANNED).gdi_range, 10);
        assert!(!verdict(&gdi, 60, &[0], &cycles_ok(), PLANNED).flat);
        // A jump after the warm-up that then stays is a slope of almost nothing but a new peak.
        let mut jump = rows_flat();
        for row in jump.iter_mut().skip(7 * 60) {
            row.private_bytes = Some(300 * MIB);
        }
        let v = verdict(&jump, 60, &[0], &cycles_ok(), PLANNED);
        assert!(!v.flat && v.private_peak_over_warmup_mb > 49.0, "{v:?}");
        // Blank cells are left out, not read as 0.
        let mut blanks = rows_flat();
        let last = blanks.len() - 1;
        blanks[last].gdi = None;
        blanks[last].private_bytes = None;
        assert!(verdict(&blanks, 60, &[0], &cycles_ok(), PLANNED).flat);
        // Readings that stopped part way: a third of the rows after the warm-up blank.
        for row in blanks.iter_mut().step_by(3) {
            row.gdi = None;
            row.private_bytes = None;
        }
        assert!(!verdict(&blanks, 60, &[0], &cycles_ok(), PLANNED).flat);
        // A file cut short after two hours of an eight-hour plan: most minutes are missing.
        let cut: Vec<SoakRow> = rows_flat().into_iter().take(2 * 60).collect();
        assert!(verdict(&cut, 60, &[0], &cycles_ok(), 2 * 60).flat);
        assert!(!verdict(&cut, 60, &[0], &cycles_ok(), PLANNED).flat);
        // Rows written in a burst within one minute count as one.
        let burst: Vec<SoakRow> = cut.iter().take(61).copied().chain(cut[61..].iter().map(|r| SoakRow { time: cut[61].time, ..*r })).collect();
        assert!(!verdict(&burst, 60, &[0], &cycles_ok(), 2 * 60).flat);
        // Nothing after the warm-up, or no pictures, is not flat.
        assert!(!verdict(&rows_flat(), 8 * 60, &[0], &cycles_ok(), PLANNED).flat);
        assert!(!verdict(&[], 60, &[0], &cycles_ok(), PLANNED).flat);
        assert!(!verdict(&rows_flat(), 60, &[], &cycles_ok(), PLANNED).flat);
        // A cycle that did not do all it should is not flat, whatever the rows say.
        let short = CycleCheck { reasons: vec!["cycle 2 is not complete".into()], reconnects: 1 };
        let v = verdict(&rows_flat(), 60, &[0, 0, 0], &short, PLANNED);
        assert!(!v.flat && !v.cycles_complete);
        // A soak in which the session was never seen disconnected proves nothing about reconnects.
        let v = verdict(&rows_flat(), 60, &[0, 0, 0], &CycleCheck::default(), PLANNED);
        assert!(!v.flat && v.cycles_complete && v.reconnects_seen == 0);
        // Two rows with the objects and two others with the memory are not two complete rows.
        let split: Vec<SoakRow> = (0..4)
            .map(|minute| SoakRow {
                time: start() + TimeDelta::minutes(61 + minute),
                gdi: (minute < 2).then_some(500),
                user: (minute < 2).then_some(300),
                handles: (minute < 2).then_some(400),
                private_bytes: (minute >= 2).then_some(200 * MIB),
            })
            .chain([SoakRow { time: start(), gdi: Some(500), user: Some(300), handles: Some(400), private_bytes: Some(200 * MIB) }])
            .collect();
        assert!(!verdict(&split, 60, &[0], &cycles_ok(), PLANNED).flat);
        // A time at the end of what chrono holds leaves no warm-up end: not flat, no panic.
        let last = [SoakRow { time: NaiveDateTime::MAX, gdi: Some(1), user: Some(1), handles: Some(1), private_bytes: Some(1) }];
        assert!(!verdict(&last, 60, &[0], &cycles_ok(), PLANNED).flat);
    }

    #[test]
    fn a_cycle_short_of_notches_or_not_back_at_page_one_is_not_complete() {
        let row =
            |cycle: u32, reconnected: &str, complete: &str, note: &str| format!("{cycle},p,s,0.5,300,true,true,ok,{reconnected},{complete},{note}\n");
        let csv = |rows: &[String]| format!("{CYCLES_CSV_HEADER}\n{}", rows.concat());
        let fine = check_cycles(&csv(&[row(1, "false", "true", ""), row(2, "true", "true", "")]), 2);
        assert_eq!(fine, CycleCheck { reasons: vec![], reconnects: 1 });
        // A reconnect before the first cycle is not one the pictures are compared after.
        assert_eq!(check_cycles(&csv(&[row(1, "true", "true", ""), row(2, "false", "true", "")]), 2).reconnects, 0);
        let short = check_cycles(&csv(&[row(1, "false", "true", ""), row(2, "true", "false", "the cycle ended after 120 notches")]), 2);
        assert_eq!(short.reasons, ["cycle 2 is not complete: the cycle ended after 120 notches"]);
        assert_eq!(check_cycles(&csv(&[row(1, "false", "true", "")]), 2).reasons, ["cycle 2 has no row in cycles.csv"]);
        let twice = csv(&[row(1, "false", "true", ""), row(1, "false", "true", ""), row(2, "false", "true", "")]);
        assert_eq!(check_cycles(&twice, 2).reasons.len(), 1);
        let extra = csv(&[row(1, "false", "true", ""), row(2, "false", "true", ""), row(3, "false", "true", "")]);
        assert_eq!(check_cycles(&extra, 2).reasons.len(), 1);
        assert!(!check_cycles("cycle,planned\n1,x\n", 1).reasons.is_empty());
        assert!(!check_cycles(&csv(&["x,y\n".into()]), 1).reasons.is_empty());
        // A file of broken lines gives a bounded list.
        let broken = csv(&vec!["x\n".to_owned(); 10_000]);
        assert_eq!(check_cycles(&broken, 1).reasons.len(), 102); // 100, "stopped reading", cycle 1 missing
    }

    #[test]
    fn soak_rows_round_trip_and_a_cut_off_last_line_is_left_out() {
        let rows = rows_flat();
        let mut csv = format!("{SOAK_CSV_HEADER}\n");
        for row in &rows {
            csv.push_str(&row.to_csv());
            csv.push('\n');
        }
        assert_eq!(parse_soak_csv(&csv).unwrap(), rows);
        let blank = SoakRow { gdi: None, private_bytes: None, ..rows[0] };
        assert_eq!(parse_soak_csv(&format!("{SOAK_CSV_HEADER}\n{}\n", blank.to_csv())).unwrap(), [blank]);
        // The agent may have been ended while writing the last row.
        assert_eq!(parse_soak_csv(&format!("{csv}12/04/2026 04:00:00.000,50")).unwrap(), rows);
        assert!(parse_soak_csv("time,gdi\n").is_err());
        assert!(parse_soak_csv(&format!("{SOAK_CSV_HEADER}\nx,1,2,3,4\n")).unwrap_err().contains("line 2"));
        // A line of commas is refused after six cells, not split whole.
        assert!(parse_soak_csv(&format!("{SOAK_CSV_HEADER}\n{}\n", ",".repeat(100_000))).unwrap_err().contains("more"));
        assert!(parse_soak_csv(&format!("{SOAK_CSV_HEADER}\n12/04/2026 20:00:00.000,-1,2,3,4\n")).is_err());
        assert!(parse_soak_csv(&format!("{SOAK_CSV_HEADER}\n12/04/2026 20:00:00.000,99999999999,2,3,4\n")).unwrap_err().contains("too large"));
    }

    /// A shell running `windows` (cmd) or `unix` (sh), so the tool tests run on both.
    fn shell(windows: &str, unix: &str) -> std::process::Command {
        let mut command = std::process::Command::new(if cfg!(windows) { "cmd" } else { "sh" });
        command.args(if cfg!(windows) { ["/c", windows] } else { ["-c", unix] });
        command
    }

    #[test]
    fn a_tool_that_finishes_gives_its_output() {
        let mut echo = shell("echo hello& echo oops 1>&2& exit 3", "echo hello; echo oops >&2; exit 3");
        let output = run_with_timeout(&mut echo, std::time::Duration::from_secs(10)).unwrap();
        // cmd ends its lines with CR LF.
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim_end().to_owned();
        assert_eq!((text(&output.stdout), text(&output.stderr), output.status.code()), ("hello".into(), "oops".into(), Some(3)));
        assert!(
            run_with_timeout(&mut std::process::Command::new("/nonexistent/tool"), std::time::Duration::from_secs(1))
                .unwrap_err()
                .to_string()
                .contains("cannot run")
        );
    }

    #[test]
    fn the_capture_script_holds_only_the_rectangle() {
        let script = capture_script(-8, 12, 1920, 1080).unwrap();
        assert!(
            script.contains("Bitmap(1920, 1080, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)")
                && script.contains("CopyFromScreen(-8, 12, 0, 0"),
            "{script}"
        );
        assert!(script.contains(&format!("$env:{CAPTURE_OUT_VAR}")) && !script.contains(".png"), "{script}");
        assert_eq!(capture_script(0, 0, 0, 1080), None);
        assert_eq!(capture_script(0, 0, 1920, -1), None);
    }

    #[test]
    fn a_tool_that_never_returns_times_out() {
        let started = std::time::Instant::now();
        let mut sleeping = shell("ping -n 31 127.0.0.1 >nul", "sleep 30");
        let why = run_with_timeout(&mut sleeping, std::time::Duration::from_secs(1)).unwrap_err();
        assert!(matches!(&why, ToolError::TimedOut(text) if text.contains("within 1 s")), "{why}");
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }
}
