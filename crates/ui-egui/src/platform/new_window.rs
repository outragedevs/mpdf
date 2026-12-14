//! Launching an independent mPDF window (`--new-window`).
//!
//! Each window is a separate process so it works identically on both the Windows RDS CPU painter
//! (which manages a single root viewport) and the GPU backends, without sharing a UI thread lock.

use std::ffi::OsString;
use std::sync::Arc;

/// Minimum and maximum `--zoom` percentages accepted by [`crate::PdfCraftApp::set_option`].
const MIN_ZOOM_PERCENT: u32 = 8;
const MAX_ZOOM_PERCENT: u32 = 6400;
/// Sane coordinate bound for `--window-pos` so corrupted values are never forwarded.
const MAX_COORD: f32 = 100_000.0;

/// What a newly spawned mPDF window should open with.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NewWindowRequest {
    /// Optional file path on disk to open in the new window.
    pub path: Option<String>,
    /// Optional one-shot handoff bundle name in the private recovery folder (`--handoff <name>`)
    /// for opening an unsaved or pathless non-encrypted tab in a new window.
    pub handoff: Option<String>,
    /// Optional 1-based page number (`--page N`).
    pub page: Option<usize>,
    /// Optional zoom percentage (`--zoom Z`, 8–6400).
    pub zoom_percent: Option<u32>,
    /// Optional top-left window position (`--window-pos X,Y`, or `--window-pos-px X,Y` when
    /// `position_physical` is set on non-macOS): physical desktop pixels on Windows and X11
    /// tear-off, and logical screen points on macOS and manual `--window-pos` launches on Linux.
    pub position: Option<egui::Pos2>,
    /// When true on non-macOS, [`Self::position`] is in unified physical desktop pixels and is
    /// emitted as `--window-pos-px` so existing logical `--window-pos` callers on X11 stay intact.
    pub position_physical: bool,
    /// Optional one-shot confirmation marker name in the recovery folder (`--open-ack <name>`).
    pub open_ack: Option<String>,
    /// Optional JavaScript preference override (`--javascript=on|off`) so a newly spawned window
    /// immediately matches the parent window even before `app.ron` is flushed.
    pub javascript: Option<bool>,
}

/// Hook installed by the desktop app (or a test double) to launch a new window.
pub type NewWindowLauncher = Arc<dyn Fn(&NewWindowRequest) -> Result<(), String> + Send + Sync>;

/// Build the command-line arguments passed to the new `mpdf` process.
pub fn build_args(request: &NewWindowRequest) -> Vec<OsString> {
    let mut args = vec![OsString::from("--new-window")];
    if let Some(pos) = request.position
        && pos.x.is_finite()
        && pos.y.is_finite()
    {
        let x = pos.x.clamp(-MAX_COORD, MAX_COORD).round() as i32;
        let y = pos.y.clamp(-MAX_COORD, MAX_COORD).round() as i32;
        let flag = if request.position_physical && !cfg!(target_os = "macos") { "--window-pos-px" } else { "--window-pos" };
        args.push(OsString::from(flag));
        args.push(OsString::from(format!("{x},{y}")));
    }
    if let Some(page) = request.page.filter(|&p| p >= 1) {
        args.push(OsString::from("--page"));
        args.push(OsString::from(page.to_string()));
    }
    if let Some(zoom) = request.zoom_percent.filter(|z| (MIN_ZOOM_PERCENT..=MAX_ZOOM_PERCENT).contains(z)) {
        args.push(OsString::from("--zoom"));
        args.push(OsString::from(zoom.to_string()));
    }
    if let Some(ack) = request.open_ack.as_deref().filter(|a| crate::RecoveryStore::is_open_ack_name(a)) {
        args.push(OsString::from("--open-ack"));
        args.push(OsString::from(ack));
    }
    if let Some(handoff) = request.handoff.as_deref().filter(|h| crate::RecoveryStore::is_handoff_name(h)) {
        args.push(OsString::from("--handoff"));
        args.push(OsString::from(handoff));
    }
    if let Some(js) = request.javascript {
        args.push(OsString::from(if js { "--javascript=on" } else { "--javascript=off" }));
    }
    if request.handoff.is_none()
        && let Some(path) = request.path.as_deref().filter(|p| !p.is_empty())
    {
        // End option parsing so a filename starting with `--` is never read as a flag.
        args.push(OsString::from("--"));
        args.push(absolute_path(path));
    }
    args
}

#[cfg(not(target_arch = "wasm32"))]
fn absolute_path(path: &str) -> OsString {
    std::path::absolute(path).map_or_else(|_| OsString::from(path), |p| p.into_os_string())
}

#[cfg(target_arch = "wasm32")]
fn absolute_path(path: &str) -> OsString {
    OsString::from(path)
}

/// Spawn a new mPDF process using the currently running executable.
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn(request: &NewWindowRequest) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("couldn't find the application executable: {e}"))?;
    let mut command = std::process::Command::new(exe);
    command.args(build_args(request));
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    // On Unix, reap the detached child on a helper thread so closed windows do not stay zombies
    // while the parent process remains open.
    #[cfg(unix)]
    {
        let _ = std::thread::Builder::new().name("mpdf-reap-window".into()).spawn(move || {
            let _ = child.wait();
        });
    }
    #[cfg(not(unix))]
    let _ = &mut child;
    Ok(())
}

/// New OS windows cannot be spawned from the web build.
#[cfg(target_arch = "wasm32")]
pub fn spawn(_request: &NewWindowRequest) -> Result<(), String> {
    Err("New windows are not available in the web version".into())
}

/// The desktop launcher wired into [`crate::PdfCraftApp::new_window_launcher`].
pub fn system_launcher() -> NewWindowLauncher {
    Arc::new(spawn)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: Vec<OsString>) -> Vec<String> {
        args.into_iter().map(|s| s.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn blank_window_passes_only_new_window() {
        assert_eq!(strings(build_args(&NewWindowRequest::default())), ["--new-window"]);
    }

    #[test]
    fn request_carries_position_page_zoom_and_path_after_double_dash() {
        let req = NewWindowRequest {
            path: Some("/tmp/--weird report.pdf".into()),
            handoff: None,
            page: Some(5),
            zoom_percent: Some(150),
            position: Some(egui::pos2(-1920.4, 84.6)),
            position_physical: false,
            open_ack: Some("open-ack-1-2-3.txt".into()),
            javascript: Some(false),
        };
        let args = strings(build_args(&req));
        assert_eq!(
            args[0..10],
            ["--new-window", "--window-pos", "-1920,85", "--page", "5", "--zoom", "150", "--open-ack", "open-ack-1-2-3.txt", "--javascript=off"]
        );
        assert_eq!(args[10], "--");
        assert!(args[11].ends_with("--weird report.pdf"), "{:?}", args[11]);

        let phys = NewWindowRequest { position: Some(egui::pos2(2200.0, 150.0)), position_physical: true, ..Default::default() };
        let expected_flag = if cfg!(target_os = "macos") { "--window-pos" } else { "--window-pos-px" };
        assert_eq!(strings(build_args(&phys)), ["--new-window", expected_flag, "2200,150"]);

        let handoff = NewWindowRequest {
            handoff: Some("handoff-1-2-3".into()),
            open_ack: Some("open-ack-1-2-3.txt".into()),
            page: Some(2),
            ..Default::default()
        };
        assert_eq!(strings(build_args(&handoff)), ["--new-window", "--page", "2", "--open-ack", "open-ack-1-2-3.txt", "--handoff", "handoff-1-2-3"]);
    }

    #[test]
    fn invalid_values_are_omitted_safely() {
        let req = NewWindowRequest {
            path: Some(String::new()),
            handoff: Some("../escape".into()),
            page: Some(0),
            zoom_percent: Some(99_999),
            position: Some(egui::pos2(f32::NAN, 10.0)),
            position_physical: true,
            open_ack: Some("../escape.txt".into()),
            javascript: None,
        };
        assert_eq!(strings(build_args(&req)), ["--new-window"]);
    }
}
