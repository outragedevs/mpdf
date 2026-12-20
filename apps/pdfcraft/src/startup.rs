//! Native launch arguments and per-file view overrides (#1354).
use pdfcraft_ui_egui::PdfCraftApp;

#[derive(Default)]
pub(super) struct Arguments {
    pub files: Vec<String>,
    pub options: Vec<(String, String)>,
    pub control_file: Option<String>,
    /// `--restart-files <name>`: the list of saved documents a restart on wgpu left to open
    /// (`relaunch_command`).
    pub restart_files: Option<String>,
    pub create_images: bool,
    /// `--combine`: the files go to the Combine files tab.
    pub combine: bool,
    /// `--print`: open the file(s) and show the Print dialog.
    pub print: bool,
    /// `--save-fixed`: open the file(s) and show the Save as non-editable PDF dialog.
    pub save_fixed: bool,
    pub new_window: bool,
    /// `--relaunch-primary`: internal flag set when the primary window restarts on wgpu after
    /// losing its software presenter, so it keeps the primary role even without `--restart-files`
    /// while a restarting secondary window stays secondary even with `--restart-files`.
    pub relaunch_primary: bool,
    /// `--relaunch-secondary`: internal flag set when a secondary window restarts on wgpu after
    /// losing its software presenter, so it stays secondary while still offering recovery for
    /// unsaved tabs saved as recovery snapshots before the restart.
    pub relaunch_secondary: bool,
    /// `--window-pos X,Y` (or `--window-pos-px X,Y` for physical desktop pixels on X11): open the
    /// window at this desktop position instead of restoring the last saved position.
    pub window_pos: Option<egui::Pos2>,
    /// True when `--window-pos-px` was given (unified physical desktop pixels on X11/Windows).
    pub window_pos_physical: bool,
    window_pos_error: Option<String>,
    /// `--open-ack <name>`: one-shot confirmation marker in the recovery folder written once the
    /// startup document opens or fails (so the launching window only closes its source tab after
    /// this window confirms the open).
    pub open_ack: Option<String>,
    open_ack_error: Option<String>,
    /// `--handoff <name>`: one-shot handoff bundle in the private recovery folder for opening an
    /// unsaved or pathless non-encrypted tab in a newly spawned window.
    pub handoff: Option<String>,
    handoff_error: Option<String>,
    /// `--javascript=on|off`: explicit JavaScript preference forwarded from a launching window so
    /// newly spawned windows immediately honor the parent's current setting before opening files.
    pub javascript: Option<bool>,
    javascript_error: Option<String>,
    pub two_paged: bool,
    pub version: bool,
    pub help: bool,
}

impl Arguments {
    pub fn validation_error(&self) -> Option<String> {
        let mut flags = Vec::new();
        if self.create_images {
            flags.push("--create-images");
        }
        if self.combine {
            flags.push("--combine");
        }
        if self.print {
            flags.push("--print");
        }
        if self.save_fixed {
            flags.push("--save-fixed");
        }
        if flags.len() > 1 {
            return Some(format!("conflicting options: {} cannot be used together", flags.join(" and ")));
        }
        if self.print && self.files.is_empty() {
            return Some("--print requires at least one file".into());
        }
        if self.save_fixed && self.files.is_empty() {
            return Some("--save-fixed requires at least one file".into());
        }
        if let Some(err) = &self.window_pos_error {
            return Some(err.clone());
        }
        if let Some(err) = &self.open_ack_error {
            return Some(err.clone());
        }
        if let Some(err) = &self.handoff_error {
            return Some(err.clone());
        }
        if self.handoff.is_some() && (!flags.is_empty() || !self.files.is_empty()) {
            return Some("--handoff cannot be combined with files or other document actions".into());
        }
        if let Some(err) = &self.javascript_error {
            return Some(err.clone());
        }
        None
    }

    pub fn has_conflicting_actions(&self) -> bool {
        usize::from(self.create_images) + usize::from(self.combine) + usize::from(self.print) + usize::from(self.save_fixed) > 1
    }

    pub fn action(&self) -> super::single_instance::Action {
        if self.combine {
            super::single_instance::Action::Combine
        } else if self.print {
            super::single_instance::Action::Print
        } else if self.save_fixed {
            super::single_instance::Action::SaveFixed
        } else {
            super::single_instance::Action::Open
        }
    }

    pub fn may_hand_off(&self) -> bool {
        !self.new_window
            && !self.relaunch_primary
            && !self.relaunch_secondary
            && self.window_pos.is_none()
            && self.window_pos_error.is_none()
            && self.open_ack.is_none()
            && self.open_ack_error.is_none()
            && self.handoff.is_none()
            && self.handoff_error.is_none()
            && self.javascript.is_none()
            && self.javascript_error.is_none()
            && !self.files.is_empty()
            && self.options.is_empty()
            && self.control_file.is_none()
            && !self.create_images
            && !self.two_paged
            && !self.has_conflicting_actions()
    }

    pub fn parse(args: impl IntoIterator<Item = String>) -> Self {
        let mut parsed = Self::default();
        let mut args = args.into_iter();
        let mut options_ended = false;
        while let Some(a) = args.next() {
            if options_ended {
                parsed.files.push(super::path_from_arg(a));
                continue;
            }
            match a.as_str() {
                "--" => options_ended = true,
                "--version" => {
                    parsed.version = true;
                    break;
                }
                "-h" | "--help" => {
                    parsed.help = true;
                    break;
                }
                "--control" => parsed.control_file = args.next(),
                "--restart-files" => parsed.restart_files = args.next(),
                "--create-images" => parsed.create_images = true,
                // File Explorer's "Combine files in PdfCraft" (#585): the files go to the Combine
                // files tab, of the running PdfCraft when there is one.
                "--combine" => parsed.combine = true,
                // File Explorer's print verb: open the file and show the Print dialog.
                "--print" => parsed.print = true,
                flag if flag.starts_with("--print=") => {
                    log::warn!("{flag}: use --print without a value");
                }
                // File Explorer's Save as non-editable PDF verb: open the file and show the dialog.
                "--save-fixed" => parsed.save_fixed = true,
                flag if flag.starts_with("--save-fixed=") => {
                    log::warn!("{flag}: use --save-fixed without a value");
                }
                "--new-window" => parsed.new_window = true,
                "--relaunch-primary" => parsed.relaunch_primary = true,
                "--relaunch-secondary" => parsed.relaunch_secondary = true,
                "--handoff" => match args.next() {
                    Some(name) if pdfcraft_ui_egui::RecoveryStore::is_handoff_name(&name) => {
                        parsed.handoff = Some(name);
                        parsed.handoff_error = None;
                    }
                    Some(name) => {
                        parsed.handoff = None;
                        parsed.handoff_error = Some(format!("--handoff {name:?}: invalid handoff bundle name"));
                    }
                    None => {
                        parsed.handoff = None;
                        parsed.handoff_error = Some("--handoff requires a handoff bundle name".into());
                    }
                },
                flag if flag.starts_with("--handoff=") => {
                    let name = flag.trim_start_matches("--handoff=");
                    if pdfcraft_ui_egui::RecoveryStore::is_handoff_name(name) {
                        parsed.handoff = Some(name.to_owned());
                        parsed.handoff_error = None;
                    } else {
                        parsed.handoff = None;
                        parsed.handoff_error = Some(format!("--handoff {name:?}: invalid handoff bundle name"));
                    }
                }
                "--open-ack" => match args.next() {
                    Some(name) if pdfcraft_ui_egui::RecoveryStore::is_open_ack_name(&name) => {
                        parsed.open_ack = Some(name);
                        parsed.open_ack_error = None;
                    }
                    Some(name) => {
                        parsed.open_ack = None;
                        parsed.open_ack_error = Some(format!("--open-ack {name:?}: invalid confirmation marker name"));
                    }
                    None => {
                        parsed.open_ack = None;
                        parsed.open_ack_error = Some("--open-ack requires a confirmation marker name".into());
                    }
                },
                flag @ ("--window-pos" | "--window-pos-px") => {
                    let physical = flag == "--window-pos-px";
                    match args.next() {
                        Some(raw) => match parse_window_pos(&raw) {
                            Ok(pos) => {
                                parsed.window_pos = Some(pos);
                                parsed.window_pos_physical = physical;
                                parsed.window_pos_error = None;
                            }
                            Err(e) => {
                                parsed.window_pos = None;
                                parsed.window_pos_physical = false;
                                parsed.window_pos_error = Some(e);
                            }
                        },
                        None => {
                            parsed.window_pos = None;
                            parsed.window_pos_physical = false;
                            parsed.window_pos_error = Some(format!("{flag} requires X,Y coordinates"));
                        }
                    }
                }
                flag if flag.starts_with("--window-pos=") || flag.starts_with("--window-pos-px=") => {
                    let (physical, raw) = match flag.strip_prefix("--window-pos-px=") {
                        Some(rest) => (true, rest),
                        None => (false, flag.trim_start_matches("--window-pos=")),
                    };
                    match parse_window_pos(raw) {
                        Ok(pos) => {
                            parsed.window_pos = Some(pos);
                            parsed.window_pos_physical = physical;
                            parsed.window_pos_error = None;
                        }
                        Err(e) => {
                            parsed.window_pos = None;
                            parsed.window_pos_physical = false;
                            parsed.window_pos_error = Some(e);
                        }
                    }
                }
                "--javascript" => match args.next() {
                    Some(raw) => match parse_bool_flag("--javascript", &raw) {
                        Ok(on) => {
                            parsed.javascript = Some(on);
                            parsed.javascript_error = None;
                        }
                        Err(e) => {
                            parsed.javascript = None;
                            parsed.javascript_error = Some(e);
                        }
                    },
                    None => {
                        parsed.javascript = None;
                        parsed.javascript_error = Some("--javascript requires on or off".into());
                    }
                },
                flag if flag.starts_with("--javascript=") => {
                    let raw = flag.trim_start_matches("--javascript=");
                    match parse_bool_flag("--javascript", raw) {
                        Ok(on) => {
                            parsed.javascript = Some(on);
                            parsed.javascript_error = None;
                        }
                        Err(e) => {
                            parsed.javascript = None;
                            parsed.javascript_error = Some(e);
                        }
                    }
                }
                "--two-paged" => parsed.two_paged = true,
                flag if flag.starts_with("--two-paged=") => {
                    // It has no value: do not consume the following filename on malformed use.
                    log::warn!("{flag}: use --two-paged without a value");
                }
                flag if flag.starts_with("--") => {
                    let value = args.next().unwrap_or_default();
                    parsed.options.push((flag.trim_start_matches("--").to_string(), value));
                }
                _ => parsed.files.push(super::path_from_arg(a)),
            }
        }
        parsed
    }
}

/// Parse a `--flag=on|off` boolean value.
fn parse_bool_flag(flag: &str, raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" => Ok(true),
        "off" | "false" | "0" => Ok(false),
        _ => Err(format!("{flag} {raw:?}: expected on or off")),
    }
}

/// Parse `--window-pos X,Y` (physical desktop pixels on Windows, logical screen points on
/// macOS/Linux; allows negative coordinates for monitors left of or above the primary monitor).
pub(super) fn parse_window_pos(raw: &str) -> Result<egui::Pos2, String> {
    const LIMIT: f32 = 100_000.0;
    let Some((x, y)) = raw.split_once(',') else {
        return Err(format!("--window-pos {raw:?}: expected X,Y coordinates"));
    };
    let x: f32 = x.trim().parse().map_err(|_| format!("--window-pos {raw:?}: expected X,Y coordinates"))?;
    let y: f32 = y.trim().parse().map_err(|_| format!("--window-pos {raw:?}: expected X,Y coordinates"))?;
    if !x.is_finite() || !y.is_finite() || x.abs() > LIMIT || y.abs() > LIMIT {
        return Err(format!("--window-pos {raw:?}: coordinates out of range"));
    }
    Ok(egui::pos2(x, y))
}

/// One display's physical geometry and effective scale (`zoom * monitor.scale_factor()`).
#[cfg_attr(all(target_os = "macos", not(test)), expect(dead_code, reason = "used on Windows/Linux and tests"))]
#[derive(Clone, Copy, Debug)]
pub(super) struct MonitorInfo {
    pub origin_px: (i32, i32),
    pub size_px: (u32, u32),
    pub scale: f64,
}

/// Clamp an explicit `--window-pos` / `--window-pos-px` (in unified physical desktop pixels) onto
/// the nearest available monitor so the window (`window_size_px`, falling back to a minimum edge
/// margin when `(0, 0)`) stays inside that monitor's usable area. Because physical virtual-screen
/// rectangles never overlap across mixed-DPI monitors, monitor selection is completely independent
/// of enumeration order.
#[cfg_attr(all(target_os = "macos", not(test)), expect(dead_code, reason = "used on Windows/Linux and tests"))]
pub(super) fn place_on_monitors(pos_px: egui::Pos2, window_size_px: (u32, u32), monitors: &[MonitorInfo]) -> (egui::Pos2, Option<(i32, i32)>) {
    const EDGE_MARGIN_POINTS: f64 = 64.0;
    let phys_rect = |m: MonitorInfo| {
        let min_x = f64::from(m.origin_px.0);
        let min_y = f64::from(m.origin_px.1);
        let max_x = min_x + f64::from(m.size_px.0);
        let max_y = min_y + f64::from(m.size_px.1);
        (min_x, min_y, max_x, max_y)
    };
    let clamp_in = |m: MonitorInfo| {
        let scale = if m.scale.is_finite() && m.scale > 0.0 { m.scale } else { 1.0 };
        let min_margin = (EDGE_MARGIN_POINTS * scale).round();
        let margin_x = if window_size_px.0 > 0 { f64::from(window_size_px.0) } else { min_margin };
        let margin_y = if window_size_px.1 > 0 { f64::from(window_size_px.1) } else { min_margin };
        let (min_x, min_y, max_x, max_y) = phys_rect(m);
        let clamp_max_x = (max_x - margin_x).max(min_x);
        let clamp_max_y = (max_y - margin_y).max(min_y);
        let px_x = f64::from(pos_px.x).clamp(min_x, clamp_max_x).round() as i32;
        let px_y = f64::from(pos_px.y).clamp(min_y, clamp_max_y).round() as i32;
        let logical = egui::pos2((f64::from(px_x) / scale) as f32, (f64::from(px_y) / scale) as f32);
        (logical, (px_x, px_y))
    };
    let contains = |m: MonitorInfo| {
        let (min_x, min_y, max_x, max_y) = phys_rect(m);
        let (x, y) = (f64::from(pos_px.x), f64::from(pos_px.y));
        x >= min_x && x < max_x && y >= min_y && y < max_y
    };
    if let Some(monitor) = monitors.iter().copied().find(|&m| contains(m)) {
        let (logical, phys) = clamp_in(monitor);
        return (logical, Some(phys));
    }
    monitors
        .iter()
        .copied()
        .map(clamp_in)
        .min_by(|(_, (ax, ay)), (_, (bx, by))| {
            let da = (f64::from(*ax) - f64::from(pos_px.x)).powi(2) + (f64::from(*ay) - f64::from(pos_px.y)).powi(2);
            let db = (f64::from(*bx) - f64::from(pos_px.x)).powi(2) + (f64::from(*by) - f64::from(pos_px.y)).powi(2);
            da.total_cmp(&db)
        })
        .map_or((pos_px, None), |(logical, phys)| (logical, Some(phys)))
}

/// If the window's outer size `(outer_w, outer_h)` exceeds the destination monitor containing
/// physical point `pos_px`, return `(Some((new_inner_w, new_inner_h)), fitted_outer)` so the
/// torn-off window shrinks to fit smaller displays instead of extending past their right/bottom
/// edges. Preserves native frame decorations (`outer - inner`).
#[cfg_attr(all(target_os = "macos", not(test)), expect(dead_code, reason = "used on Windows/Linux and tests"))]
pub(super) fn fit_window_to_monitor(
    pos_px: egui::Pos2,
    outer: (u32, u32),
    inner: (u32, u32),
    monitors: &[MonitorInfo],
) -> (Option<(u32, u32)>, (u32, u32)) {
    let Some(dest) = destination_monitor_for_point(pos_px, monitors) else {
        return (None, outer);
    };
    let mon_w = dest.bounds.width().max(1.0).round() as u32;
    let mon_h = dest.bounds.height().max(1.0).round() as u32;
    if outer.0 <= mon_w && outer.1 <= mon_h {
        return (None, outer);
    }
    let frame_w = outer.0.saturating_sub(inner.0);
    let frame_h = outer.1.saturating_sub(inner.1);
    let max_inner_w = mon_w.saturating_sub(frame_w).max(1);
    let max_inner_h = mon_h.saturating_sub(frame_h).max(1);
    let new_inner = (inner.0.min(max_inner_w), inner.1.min(max_inner_h));
    let fitted_outer = (outer.0.min(mon_w), outer.1.min(mon_h));
    (Some(new_inner), fitted_outer)
}

/// Return the native scale factor and physical rectangle of the monitor containing physical
/// desktop point `pos_px` (or the nearest monitor when slightly outside all monitor rectangles).
#[cfg_attr(all(target_os = "macos", not(test)), expect(dead_code, reason = "used on Windows/Linux and tests"))]
pub(super) fn destination_monitor_for_point(pos_px: egui::Pos2, monitors: &[MonitorInfo]) -> Option<pdfcraft_ui_egui::DestinationMonitor> {
    if !(pos_px.x.is_finite() && pos_px.y.is_finite()) {
        return None;
    }
    let contains = |m: MonitorInfo| {
        let min_x = f64::from(m.origin_px.0);
        let min_y = f64::from(m.origin_px.1);
        let max_x = min_x + f64::from(m.size_px.0);
        let max_y = min_y + f64::from(m.size_px.1);
        let (x, y) = (f64::from(pos_px.x), f64::from(pos_px.y));
        x >= min_x && x < max_x && y >= min_y && y < max_y
    };
    let chosen = monitors.iter().copied().find(|&m| contains(m)).or_else(|| {
        monitors.iter().copied().min_by(|a, b| {
            let dist = |m: MonitorInfo| {
                let min_x = f64::from(m.origin_px.0);
                let min_y = f64::from(m.origin_px.1);
                let max_x = (min_x + f64::from(m.size_px.0) - 1.0).max(min_x);
                let max_y = (min_y + f64::from(m.size_px.1) - 1.0).max(min_y);
                let cx = f64::from(pos_px.x).clamp(min_x, max_x);
                let cy = f64::from(pos_px.y).clamp(min_y, max_y);
                (cx - f64::from(pos_px.x)).powi(2) + (cy - f64::from(pos_px.y)).powi(2)
            };
            dist(*a).total_cmp(&dist(*b))
        })
    })?;
    if !(chosen.scale.is_finite() && chosen.scale > 0.0) {
        return None;
    }
    let min = egui::pos2(chosen.origin_px.0 as f32, chosen.origin_px.1 as f32);
    let max = egui::pos2(
        (chosen.origin_px.0 as f64 + f64::from(chosen.size_px.0)) as f32,
        (chosen.origin_px.1 as f64 + f64::from(chosen.size_px.1)) as f32,
    );
    Some(pdfcraft_ui_egui::DestinationMonitor { scale: chosen.scale as f32, bounds: egui::Rect::from_min_max(min, max) })
}

/// UI-state options that must run *after* command-line files open (e.g. `--home on report.pdf`
/// opens `report.pdf` and then switches back to Home, and `--tools full report.pdf` expands All
/// tools after `finish_open` resets it).
fn is_post_open_ui_option(key: &str) -> bool {
    matches!(key, "home" | "mode" | "left" | "dialog" | "tools" | "palette" | "quick")
}

pub(super) fn open_files(app: &mut PdfCraftApp, files: &[String], two_paged: bool) {
    open_files_then(app, files, two_paged, None);
}

pub(super) fn open_files_then(app: &mut PdfCraftApp, files: &[String], two_paged: bool, then: Option<&'static str>) {
    for path in files {
        if two_paged {
            // The per-file override wins over initial view without changing saved defaults.
            app.open_path_with_display_then(path, pdfcraft_ui_egui::canvas::PageLayout::TwoUp, false, then);
        } else {
            app.open_path_then(path, then);
        }
    }
}

pub(super) fn apply_options(app: &mut PdfCraftApp, options: &[(String, String)], defer_layout: bool) {
    for (k, v) in options {
        let result = if defer_layout && k == "layout" { app.set_launch_layout(v) } else { app.set_option(k, v) };
        if let Err(e) = result {
            log::warn!("--{k} {v}: {e}");
        }
    }
}

/// Open a one-shot `--handoff <name>` bundle with launch-time document and UI options (`--page`,
/// `--zoom`, `--two-paged`, …) applied in their original order.
pub(super) fn open_handoff_with_options(
    app: &mut PdfCraftApp,
    ctx: &egui::Context,
    handoff: &str,
    two_paged: bool,
    options: &[(String, String)],
    defer_layout: bool,
) {
    let mut post_open = Vec::new();
    let mut pre_open = Vec::new();
    for (k, v) in options {
        if PdfCraftApp::is_document_option(k) || is_post_open_ui_option(k) {
            post_open.push((k.clone(), v.clone()));
        } else {
            pre_open.push((k.clone(), v.clone()));
        }
    }
    apply_options(app, &pre_open, false);
    let display_override = two_paged.then_some((pdfcraft_ui_egui::canvas::PageLayout::TwoUp, false));
    let mut outcome = Ok(());
    app.with_inline_context(ctx, |app| {
        outcome = app.open_handoff_with_launch_options(handoff, display_override, post_open);
    });
    match outcome {
        Ok(()) => {}
        Err(pdfcraft_ui_egui::HandoffOpenError::CancelledOrMissing) if app.views.is_empty() && !app.has_blocking_prompt() => {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            ctx.request_repaint();
        }
        Err(_) => {
            if defer_layout {
                apply_options(app, options, true);
            }
        }
    }
}

/// Open command-line files, carry document-dependent and post-open UI options (`--page`, `--zoom`,
/// `--layout`, `--continuous`, `--home`, …) in their original order into the target file so they
/// apply after the display override (`--two-paged`) and survive async opens and password prompts.
pub(super) fn open_files_with_options(
    app: &mut PdfCraftApp,
    ctx: &egui::Context,
    files: &[String],
    two_paged: bool,
    then: Option<&'static str>,
    options: &[(String, String)],
    defer_layout: bool,
) {
    if files.is_empty() {
        apply_options(app, options, defer_layout);
        return;
    }
    let mut post_open = Vec::new();
    let mut pre_open = Vec::new();
    for (k, v) in options {
        if PdfCraftApp::is_document_option(k) || (then.is_none() && is_post_open_ui_option(k)) {
            post_open.push((k.clone(), v.clone()));
        } else {
            pre_open.push((k.clone(), v.clone()));
        }
    }
    apply_options(app, &pre_open, false);
    let display_override = two_paged.then_some((pdfcraft_ui_egui::canvas::PageLayout::TwoUp, false));
    if let Some(command) = then {
        if let Some((first, rest)) = files.split_first() {
            app.with_inline_context(ctx, |app| {
                app.open_path_with_launch_options(first, display_override, Some(command), post_open);
                open_files_then(app, rest, two_paged, Some(command));
            });
        }
    } else if let Some((last, init)) = files.split_last() {
        let mut fallback_doc = None;
        let mut fallback_pending = false;
        for path in init {
            let outcome = if two_paged {
                app.open_path_with_display_then(path, pdfcraft_ui_egui::canvas::PageLayout::TwoUp, false, None)
            } else {
                app.open_path_then(path, None)
            };
            match outcome {
                pdfcraft_ui_egui::OpenOutcome::Opened | pdfcraft_ui_egui::OpenOutcome::Focused if app.password_prompt.is_none() => {
                    if let Some(id) = app.active.and_then(|i| app.views.get(i)).map(|v| v.id) {
                        fallback_doc = Some(id);
                        fallback_pending = false;
                    }
                }
                pdfcraft_ui_egui::OpenOutcome::Opened | pdfcraft_ui_egui::OpenOutcome::Focused | pdfcraft_ui_egui::OpenOutcome::Pending => {
                    fallback_pending = true;
                }
                pdfcraft_ui_egui::OpenOutcome::Failed => {}
            }
        }
        app.launch_fallback_doc = fallback_doc;
        app.launch_fallback_pending = fallback_pending;
        let outcome = app.open_path_with_launch_options(last, display_override, None, post_open.clone());
        match outcome {
            pdfcraft_ui_egui::OpenOutcome::Opened | pdfcraft_ui_egui::OpenOutcome::Focused if app.password_prompt.is_none() => {
                app.launch_fallback_doc = None;
                app.launch_fallback_pending = false;
            }
            pdfcraft_ui_egui::OpenOutcome::Failed => {
                app.apply_failed_launch_options(&post_open);
            }
            pdfcraft_ui_egui::OpenOutcome::Opened | pdfcraft_ui_egui::OpenOutcome::Focused | pdfcraft_ui_egui::OpenOutcome::Pending => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Arguments {
        Arguments::parse(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn standalone_flag_keeps_files_in_either_position() {
        for args in
            [["--two-paged", "first.pdf", "second.pdf"], ["first.pdf", "--two-paged", "second.pdf"], ["first.pdf", "second.pdf", "--two-paged"]]
        {
            let parsed = parse(&args);
            assert!(parsed.two_paged);
            assert_eq!(parsed.files, ["first.pdf", "second.pdf"]);
            assert!(parsed.options.is_empty());
            assert!(!parsed.may_hand_off());
        }
        let empty = parse(&["--two-paged"]);
        assert!(empty.two_paged && empty.files.is_empty());
        let normal = parse(&["first.pdf", "second.pdf"]);
        assert!(!normal.two_paged);
        assert!(normal.may_hand_off());
        for args in [
            &["--new-window", "first.pdf"][..],
            &["--layout", "two-page", "first.pdf"],
            &["--control", "control.json", "first.pdf"],
            &["--create-images", "first.png"],
        ] {
            assert!(!parse(args).may_hand_off());
        }
    }

    #[test]
    fn existing_layout_options_are_preserved_in_either_order() {
        for args in [["--two-paged", "--layout", "single", "file.pdf"], ["--layout", "single", "--two-paged", "file.pdf"]] {
            let parsed = parse(&args);
            assert!(parsed.two_paged);
            assert_eq!(parsed.files, ["file.pdf"]);
            assert_eq!(parsed.options, [("layout".into(), "single".into())]);
        }
        let parsed = parse(&["--two-paged", "--default-layout", "two-up", "file.pdf"]);
        assert_eq!(parsed.options, [("default-layout".into(), "two-up".into())]);
    }

    #[test]
    fn newer_options_and_version_are_preserved() {
        let parsed = parse(&["--two-paged", "--new-window", "--grid-zoom", "150", "--default-mode", "read", "file:///tmp/a%20b.pdf"]);
        assert!(parsed.two_paged && parsed.new_window);
        assert_eq!(parsed.files, ["/tmp/a b.pdf"]);
        assert_eq!(parsed.options, [("grid-zoom".into(), "150".into()), ("default-mode".into(), "read".into())]);
        assert!(!parsed.may_hand_off());
        let version = parse(&["--two-paged", "--version", "ignored.pdf"]);
        assert!(version.version && version.files.is_empty());
    }

    #[test]
    fn help_keeps_the_headless_early_exit() {
        for flag in ["-h", "--help"] {
            let args = parse(&["--two-paged", flag, "ignored.pdf"]);
            assert!(args.help && args.files.is_empty());
        }
    }

    #[test]
    fn malformed_boolean_does_not_eat_a_file_or_option() {
        let args = parse(&["--two-paged=false", "first.pdf", "--layout", "single", "second.pdf"]);
        assert!(!args.two_paged);
        assert_eq!(args.files, ["first.pdf", "second.pdf"]);
        assert_eq!(args.options, [("layout".into(), "single".into())]);
        let print_bad = parse(&["--print=1", "first.pdf"]);
        assert!(!print_bad.print && print_bad.files == ["first.pdf"] && print_bad.options.is_empty());
        let fixed_bad = parse(&["--save-fixed=yes", "first.pdf"]);
        assert!(!fixed_bad.save_fixed && fixed_bad.files == ["first.pdf"] && fixed_bad.options.is_empty());
    }

    #[test]
    fn print_and_save_fixed_flags_hand_off_and_reject_conflicts() {
        use super::super::single_instance::Action;
        let p = parse(&["--print", "invoice.pdf"]);
        assert!(p.print && !p.save_fixed && p.may_hand_off() && p.action() == Action::Print);
        let f = parse(&["--save-fixed", "jab.pdf"]);
        assert!(f.save_fixed && !f.print && f.may_hand_off() && f.action() == Action::SaveFixed);
        let empty = parse(&["--print"]);
        assert!(empty.print && !empty.may_hand_off());
        let empty_msg = empty.validation_error().expect("--print without file must error");
        assert!(empty_msg.contains("--print"), "{empty_msg}");
        let empty_fixed = parse(&["--save-fixed"]);
        let empty_fixed_msg = empty_fixed.validation_error().expect("--save-fixed without file must error");
        assert!(empty_fixed_msg.contains("--save-fixed"), "{empty_fixed_msg}");
        let conflict = parse(&["--print", "--save-fixed", "invoice.pdf"]);
        assert!(conflict.has_conflicting_actions() && !conflict.may_hand_off());
        let msg = conflict.validation_error().expect("conflict message");
        assert!(msg.contains("--print") && msg.contains("--save-fixed"), "{msg}");
        let conflict_combine = parse(&["--combine", "--print", "invoice.pdf"]);
        assert!(conflict_combine.has_conflicting_actions() && !conflict_combine.may_hand_off());
        let msg = conflict_combine.validation_error().expect("conflict message");
        assert!(msg.contains("--combine") && msg.contains("--print"), "{msg}");
    }

    #[test]
    fn open_files_then_opens_requested_dialog_and_queues_later_files() {
        let path = std::env::temp_dir().join(format!("pdfcraft-open-then-{}.pdf", std::process::id()));
        std::fs::write(&path, include_bytes!("../../../crates/ui-egui/tests/data/form.pdf")).unwrap();
        let second_path = path.with_extension("second.pdf");
        std::fs::copy(&path, &second_path).unwrap();
        let first = path.to_str().unwrap().to_string();
        let second = second_path.to_str().unwrap().to_string();

        let mut app = PdfCraftApp::new();
        let ctx = egui::Context::default();
        let woke = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let woke_flag = std::sync::Arc::clone(&woke);
        ctx.set_request_repaint_callback(move |_| {
            woke_flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        app.printer_source = Some(std::sync::Arc::new(move || {
            let _ = done_tx.send(());
            Vec::new()
        }));
        app.with_inline_context(&ctx, |app| {
            open_files_then(app, &[first.clone(), second.clone()], false, Some("print.dialog"));
        });
        // First file opens and shows Print; second file waits until Print closes instead of
        // replacing the dialog. Cold-start printer discovery wakes the window once done.
        assert_eq!(app.views.len(), 1);
        assert!(matches!(app.dialog, Some(pdfcraft_ui_egui::Dialog::Print)));
        done_rx.recv_timeout(std::time::Duration::from_secs(5)).expect("printer discovery finishes");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !woke.load(std::sync::atomic::Ordering::SeqCst) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(woke.load(std::sync::atomic::Ordering::SeqCst), "cold-start --print must wake the window when printer discovery finishes");

        let mut app = PdfCraftApp::new();
        open_files_then(&mut app, std::slice::from_ref(&first), false, Some("file.save_fixed"));
        assert!(matches!(app.dialog, Some(pdfcraft_ui_egui::Dialog::SaveFixed)));

        // `--page 999` with `#nameddest=Intro` and `--print` still parses the path fragment and
        // clamps page 999 to the last page before `open_print` snapshots `current_page`.
        let multi = path.with_extension("multi.pdf");
        let two_page = pdfcraft_engine::Session::new().create_blank(595.0, 842.0, 2).unwrap();
        std::fs::write(&multi, &*two_page).unwrap();
        let multi_with_fragment = format!("{}#nameddest=Intro", multi.to_str().unwrap());
        let mut app = PdfCraftApp::new();
        let clamp_opts = vec![("page".to_string(), "999".to_string())];
        open_files_with_options(&mut app, &egui::Context::default(), &[multi_with_fragment], false, Some("print.dialog"), &clamp_opts, false);
        assert!(matches!(app.dialog, Some(pdfcraft_ui_egui::Dialog::Print)));
        assert_eq!(app.print_draft.current_page, 1, "Print dialog clamps page 999 to last page (0-based index 1)");

        // Document options (`--page`, `--zoom`, `--layout`) with `--print` on an encrypted PDF must
        // not mutate an earlier restored tab and must apply to the encrypted PDF once unlocked.
        let encrypted = path.with_extension("encrypted.pdf");
        let mut enc_session = pdfcraft_engine::Session::new();
        let enc_id = enc_session.open_new("enc.pdf", two_page.clone()).unwrap();
        enc_session
            .apply(enc_id, pdfcraft_engine::Edit::Protect(pdfcraft_engine::Protection { open_password: Some("secret".into()), ..Default::default() }))
            .unwrap();
        std::fs::write(&encrypted, &*enc_session.save_bytes(enc_id).unwrap()).unwrap();
        let encrypted_str = encrypted.to_str().unwrap().to_string();
        let mut app = PdfCraftApp::new();
        app.set_option("default-layout", "continuous").unwrap();
        app.open_bytes("restored.pdf", None, two_page.to_vec()).unwrap();
        let restored_zoom = app.views[0].zoom;
        assert_eq!(app.views[0].current, 0);
        let enc_opts = vec![("page".into(), "2".into()), ("zoom".into(), "150".into()), ("layout".into(), "single".into())];
        open_files_with_options(&mut app, &egui::Context::default(), &[encrypted_str], false, Some("print.dialog"), &enc_opts, false);
        assert_eq!(app.views[0].current, 0, "restored tab stays on page 1 while encrypted PDF awaits password");
        assert!((app.views[0].zoom - restored_zoom).abs() < 1e-4, "restored tab zoom is untouched");
        assert!(app.views[0].continuous(), "restored tab layout is untouched");
        assert!(app.dialog.is_none(), "Print waits for password");
        app.submit_password(Some("secret".into()));
        assert_eq!(app.views.len(), 2);
        assert!(matches!(app.dialog, Some(pdfcraft_ui_egui::Dialog::Print)));
        assert_eq!(app.print_draft.current_page, 1, "unlocked PDF opens Print on page 2");
        assert!((app.views[1].zoom - 1.5).abs() < 1e-4, "unlocked PDF gets --zoom 150");
        assert!(!app.views[1].continuous(), "unlocked PDF gets --layout single");

        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(second_path).unwrap();
        std::fs::remove_file(multi).unwrap();
        std::fs::remove_file(encrypted).unwrap();
    }

    #[test]
    fn startup_override_is_per_file_and_does_not_persist() {
        use std::io::Write as _;
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("pdfcraft-two-paged-{}-{nonce}.pdf", std::process::id()));
        let mut file = std::fs::OpenOptions::new().create_new(true).write(true).open(&path).unwrap();
        file.write_all(include_bytes!("../../../crates/ui-egui/tests/data/form.pdf")).unwrap();
        drop(file);
        let second_path = path.with_extension("second.pdf");
        std::fs::copy(&path, &second_path).unwrap();
        let text = path.to_str().unwrap();
        let second = second_path.to_str().unwrap();
        for enabled in [false, true] {
            let mut app = PdfCraftApp::new();
            app.set_option("default-layout", "single").unwrap();
            app.open_bytes("restored.pdf", None, include_bytes!("../../../crates/ui-egui/tests/data/form.pdf").to_vec()).unwrap();
            let restored = app.views[0].id;
            open_files(&mut app, &[text.into(), second.into()], enabled);
            assert_eq!(app.views.len(), 3);
            assert_eq!(app.views[0].id, restored);
            assert_eq!(app.views[0].layout, pdfcraft_ui_egui::canvas::PageLayout::Single);
            for view in app.views.iter().skip(1) {
                assert_eq!(
                    view.layout,
                    if enabled { pdfcraft_ui_egui::canvas::PageLayout::TwoUp } else { pdfcraft_ui_egui::canvas::PageLayout::Single }
                );
                assert!(!view.continuous());
            }
            let persisted: serde_json::Value = serde_json::from_str(&app.persist()).unwrap();
            assert_eq!(persisted["default_layout"], "single");
            assert!(persisted.get("two_paged").is_none());
            // Existing --layout applies after the flag to the active document only.
            if enabled {
                app.set_launch_layout("continuous").unwrap();
            } else {
                app.set_option("layout", "continuous").unwrap();
            }
            assert_eq!(app.views[2].layout, pdfcraft_ui_egui::canvas::PageLayout::Single);
            assert!(app.views[2].continuous());
            app.set_option("default-layout", "two-up").unwrap();
            assert_eq!(app.view_defaults.layout, pdfcraft_ui_egui::canvas::PageLayout::TwoUp);
            assert!(app.view_defaults.continuous);
            open_files(&mut app, &[], enabled);
            assert_eq!(app.views.len(), 3);
        }
        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(second_path).unwrap();
    }

    #[test]
    fn explicit_launch_layout_preserves_argument_order_and_active_file() {
        use pdfcraft_ui_egui::canvas::PageLayout;
        let path = std::env::temp_dir().join(format!("pdfcraft-explicit-layout-{}.pdf", std::process::id()));
        std::fs::write(&path, include_bytes!("../../../crates/ui-egui/tests/data/form.pdf")).unwrap();
        let second_path = path.with_extension("second.pdf");
        std::fs::copy(&path, &second_path).unwrap();
        let names = [path.to_str().unwrap(), second_path.to_str().unwrap()];
        for prefix in [["--two-paged", "--layout", "single"], ["--layout", "single", "--two-paged"]] {
            for count in [1, 2] {
                let args = Arguments::parse(prefix.into_iter().chain(names.iter().take(count).copied()).map(str::to_owned));
                let mut app = PdfCraftApp::new();
                app.set_option("default-layout", "continuous").unwrap();
                app.open_bytes("restored.pdf", None, include_bytes!("../../../crates/ui-egui/tests/data/form.pdf").to_vec()).unwrap();
                open_files(&mut app, &args.files, args.two_paged);
                for (key, value) in args.options {
                    assert_eq!(key, "layout");
                    app.set_launch_layout(&value).unwrap();
                }
                assert_eq!(app.active, Some(count));
                assert!(app.views[0].continuous());
                for view in app.views.iter().skip(1).take(count - 1) {
                    assert_eq!(view.layout, PageLayout::TwoUp);
                }
                assert_eq!(app.views[count].layout, PageLayout::Single);
                assert!(!app.views[count].continuous());
                assert!(app.view_defaults.continuous);
            }
        }
        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(second_path).unwrap();
    }

    #[test]
    fn window_pos_open_ack_and_double_dash_parse_and_validate() {
        let parsed = parse(&["--new-window", "--window-pos", "-1920,120", "--open-ack", "open-ack-1-2-3.txt", "--page", "3", "--", "--report.pdf"]);
        assert!(parsed.new_window);
        assert_eq!(parsed.window_pos, Some(egui::pos2(-1920.0, 120.0)));
        assert_eq!(parsed.open_ack.as_deref(), Some("open-ack-1-2-3.txt"));
        assert_eq!(parsed.options, [("page".into(), "3".into())]);
        assert_eq!(parsed.files, ["--report.pdf"]);
        assert!(!parsed.may_hand_off());
        assert!(parsed.validation_error().is_none());

        let eq = parse(&["--window-pos=50,80", "a.pdf"]);
        assert_eq!(eq.window_pos, Some(egui::pos2(50.0, 80.0)));
        assert!(!eq.may_hand_off());
        assert!(eq.validation_error().is_none());

        for bad in [
            &["--window-pos"][..],
            &["--window-pos", "abc"],
            &["--window-pos=10,NaN"],
            &["--window-pos", "999999,0"],
            &["--window-pos-px"],
            &["--window-pos-px=bad"],
            &["--open-ack"],
            &["--open-ack", "../escape.txt"],
        ] {
            let parsed = parse(bad);
            assert!(!parsed.may_hand_off());
            assert!(parsed.validation_error().is_some(), "expected error for {bad:?}");
        }
        let logical = parse(&["--window-pos", "500,200", "a.pdf"]);
        assert_eq!(logical.window_pos, Some(egui::pos2(500.0, 200.0)));
        assert!(!logical.window_pos_physical);
        assert!(logical.validation_error().is_none());
        let physical = parse(&["--window-pos-px", "2200,150", "a.pdf"]);
        assert_eq!(physical.window_pos, Some(egui::pos2(2200.0, 150.0)));
        assert!(physical.window_pos_physical);
        assert!(!physical.may_hand_off());
        assert!(physical.validation_error().is_none());

        let handoff = parse(&["--new-window", "--handoff", "handoff-1-2-3", "--page", "2"]);
        assert_eq!(handoff.handoff.as_deref(), Some("handoff-1-2-3"));
        assert!(!handoff.may_hand_off());
        assert!(handoff.validation_error().is_none());
        let handoff_eq = parse(&["--handoff=handoff-9-8-7"]);
        assert_eq!(handoff_eq.handoff.as_deref(), Some("handoff-9-8-7"));
        assert!(!handoff_eq.may_hand_off());
        assert!(handoff_eq.validation_error().is_none());
        for bad in [
            &["--handoff"][..],
            &["--handoff", "../escape"],
            &["--handoff=handoff-1.bin"],
            &["--handoff", "handoff-1-2-3", "a.pdf"],
            &["--handoff", "handoff-1-2-3", "--combine"],
        ] {
            let parsed = parse(bad);
            assert!(!parsed.may_hand_off());
            assert!(parsed.validation_error().is_some(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn open_handoff_with_options_restores_dirty_view_and_confirms_ack() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("pdfcraft-handoff-startup-{}-{nonce}", std::process::id()));
        let store = pdfcraft_ui_egui::RecoveryStore::new(&dir);
        let bytes = pdfcraft_engine::Session::new().create_blank(595.0, 842.0, 3).unwrap();
        let fp = pdfcraft_ui_egui::RecoveryStore::content_fingerprint(&bytes);
        let meta = pdfcraft_ui_egui::HandoffMeta {
            name: "Draft.pdf".into(),
            path: Some("/tmp/Draft.pdf".into()),
            dirty: true,
            placed_signature: true,
            redactions: pdfcraft_ui_egui::Redactions { applied: 1, ..Default::default() },
            instance: None,
            xfa_scripts_off: false,
        };
        let handoff_name = store.write_handoff(&meta, &bytes).unwrap();
        let ack_name = store.create_open_ack().unwrap();

        let mut app = PdfCraftApp::new();
        app.enable_recovery(store.clone());
        app.set_open_ack(store.clone(), ack_name.clone());
        let opts = vec![("page".into(), "3".into()), ("zoom".into(), "150".into())];
        open_handoff_with_options(&mut app, &egui::Context::default(), &handoff_name, false, &opts, false);

        assert_eq!(app.views.len(), 1);
        let id = app.views[0].id;
        let doc = app.session.get(id).unwrap();
        assert_eq!(doc.name, "Draft.pdf");
        assert_eq!(doc.path.as_deref(), Some("/tmp/Draft.pdf"));
        assert!(doc.dirty, "dirty flag preserved across handoff");
        assert!(!doc.has_revert_base(), "handed-off dirty document disables Revert until saved");
        assert!(app.session.autosave_snapshots().is_empty(), "dirty handoff persisted its recovery snapshot before confirming");
        assert_eq!(app.redactions.get(&id).copied().unwrap_or_default().applied, 1, "redaction state preserved across handoff");
        assert_eq!(app.views[0].current, 2, "--page 3 applied");
        assert!((app.views[0].zoom - 1.5).abs() < 0.01, "--zoom 150 applied");
        assert_eq!(store.poll_open_ack(&ack_name), pdfcraft_ui_egui::OpenAckState::Opened(Some(fp)));
        assert!(store.take_handoff(&handoff_name).is_err(), "handoff bundle deleted after open");

        // Verify the child wrote a real recovery snapshot on disk before confirming open_ack.
        let snapshot_count =
            std::fs::read_dir(&dir).unwrap().filter_map(Result::ok).filter(|e| e.file_name().to_string_lossy().ends_with(".pdf")).count();
        assert_eq!(snapshot_count, 1, "child wrote its own recovery snapshot immediately");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn place_on_monitors_uses_unified_physical_space_independent_of_order() {
        let primary = MonitorInfo { origin_px: (0, 0), size_px: (1920, 1080), scale: 1.0 };
        let hidpi_right = MonitorInfo { origin_px: (1920, 0), size_px: (2880, 1620), scale: 1.5 };
        let left = MonitorInfo { origin_px: (-1920, 0), size_px: (1920, 1080), scale: 1.0 };
        let forward = [primary, hidpi_right, left];
        let reversed = [hidpi_right, primary, left];

        // A point at x = 1600 belongs unambiguously to `primary` (0..1920) regardless of monitor order.
        assert_eq!(place_on_monitors(egui::pos2(1600.0, 150.0), (0, 0), &forward), (egui::pos2(1600.0, 150.0), Some((1600, 150))));
        assert_eq!(place_on_monitors(egui::pos2(1600.0, 150.0), (0, 0), &reversed), (egui::pos2(1600.0, 150.0), Some((1600, 150))));
        // With an explicit window size (1440x920), a drop near the bottom-right corner of primary
        // clamps to (480, 160) so the whole window stays on-screen instead of dangling off the edge.
        assert_eq!(place_on_monitors(egui::pos2(1850.0, 1050.0), (1440, 920), &forward), (egui::pos2(480.0, 160.0), Some((480, 160))));
        // A point at x = 2400 belongs unambiguously to `hidpi_right` (1920..4800, scale 1.5x).
        assert_eq!(place_on_monitors(egui::pos2(2400.0, 150.0), (0, 0), &forward), (egui::pos2(1600.0, 100.0), Some((2400, 150))));
        assert_eq!(place_on_monitors(egui::pos2(2400.0, 150.0), (0, 0), &reversed), (egui::pos2(1600.0, 100.0), Some((2400, 150))));
        // Left negative-coordinate monitor.
        assert_eq!(place_on_monitors(egui::pos2(-1500.0, 100.0), (0, 0), &forward), (egui::pos2(-1500.0, 100.0), Some((-1500, 100))));
        // Far off-screen right snaps to hidpi_right's right edge minus 64*1.5 = 96 physical px (4704).
        assert_eq!(place_on_monitors(egui::pos2(9000.0, 200.0), (0, 0), &forward), (egui::pos2(3136.0, 200.0 / 1.5), Some((4704, 200))));
        // Empty monitor list returns position unchanged with no physical override.
        assert_eq!(place_on_monitors(egui::pos2(40.0, 50.0), (0, 0), &[]), (egui::pos2(40.0, 50.0), None));
        assert_eq!(
            destination_monitor_for_point(egui::pos2(1600.0, 150.0), &forward),
            Some(pdfcraft_ui_egui::DestinationMonitor {
                scale: 1.0,
                bounds: egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1920.0, 1080.0)),
            })
        );
        let right = Some(pdfcraft_ui_egui::DestinationMonitor {
            scale: 1.5,
            bounds: egui::Rect::from_min_max(egui::pos2(1920.0, 0.0), egui::pos2(4800.0, 1620.0)),
        });
        assert_eq!(destination_monitor_for_point(egui::pos2(2400.0, 150.0), &forward), right);
        assert_eq!(destination_monitor_for_point(egui::pos2(2400.0, 150.0), &reversed), right);
        assert_eq!(destination_monitor_for_point(egui::pos2(9000.0, 200.0), &forward), right);
        assert_eq!(destination_monitor_for_point(egui::pos2(40.0, 50.0), &[]), None);

        // Tearing off a 1440x920 (outer 1444x952 with 4x32 frame) window onto a smaller 1280x720
        // monitor shrinks the inner size to fit (1276x688) and clamps position to (1920, 0).
        let small = MonitorInfo { origin_px: (1920, 0), size_px: (1280, 720), scale: 1.0 };
        let (resized, fitted_outer) = fit_window_to_monitor(egui::pos2(2400.0, 300.0), (1444, 952), (1440, 920), &[primary, small]);
        assert_eq!(resized, Some((1276, 688)));
        assert_eq!(fitted_outer, (1280, 720));
        assert_eq!(place_on_monitors(egui::pos2(2400.0, 300.0), fitted_outer, &[primary, small]), (egui::pos2(1920.0, 0.0), Some((1920, 0))));
    }

    #[test]
    fn post_open_options_and_layout_scrolling_order_are_preserved() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("pdfcraft-post-open-{}-{nonce}.pdf", std::process::id()));
        let two_page = pdfcraft_engine::Session::new().create_blank(595.0, 842.0, 2).unwrap();
        std::fs::write(&path, &*two_page).unwrap();
        let path_str = path.to_str().unwrap().to_string();

        // `--home on report.pdf` opens report.pdf and then switches to Home.
        let mut app = PdfCraftApp::new();
        let opts = vec![("home".into(), "on".into())];
        open_files_with_options(&mut app, &egui::Context::default(), std::slice::from_ref(&path_str), false, None, &opts, false);
        assert_eq!(app.views.len(), 1);
        assert!(app.active.is_none(), "--home on applies after opening the file");

        // `--two-paged --layout single --continuous on report.pdf` applies TwoUp, then single,
        // then enables continuous scrolling in exact command-line order.
        let mut app = PdfCraftApp::new();
        let opts = vec![("layout".into(), "single".into()), ("continuous".into(), "on".into())];
        open_files_with_options(&mut app, &egui::Context::default(), std::slice::from_ref(&path_str), true, None, &opts, true);
        assert_eq!(app.views.len(), 1);
        assert_eq!(app.views[0].layout, pdfcraft_ui_egui::canvas::PageLayout::Single);
        assert!(app.views[0].continuous(), "--continuous on after --layout single keeps continuous scrolling on");

        // `--tools full report.pdf` expands All tools after the file opens.
        let mut app = PdfCraftApp::new();
        let opts = vec![("tools".into(), "full".into())];
        open_files_with_options(&mut app, &egui::Context::default(), std::slice::from_ref(&path_str), false, None, &opts, false);
        assert_eq!(app.views.len(), 1);
        assert!(app.all_tools_full, "--tools full stays expanded after opening the file");

        // `--dialog preferences missing.pdf` still opens Preferences when the file fails to read,
        // without altering a tab restored from a previous session.
        let mut app = PdfCraftApp::new();
        app.open_bytes("restored.pdf", Some("/tmp/restored.pdf".into()), two_page.to_vec()).unwrap();
        let missing = path.with_extension("does-not-exist.pdf").to_string_lossy().into_owned();
        let opts = vec![("dialog".into(), "preferences".into()), ("page".into(), "2".into())];
        open_files_with_options(&mut app, &egui::Context::default(), std::slice::from_ref(&missing), false, None, &opts, false);
        assert_eq!(app.views.len(), 1);
        assert_eq!(app.views[0].current, 0, "restored session tab is not modified when CLI file fails");
        assert!(matches!(app.dialog, Some(pdfcraft_ui_egui::Dialog::Preferences)), "--dialog preferences applies even when file open fails");

        // `good.pdf missing.pdf --page 2`: when the final CLI file fails, view options fall back
        // to the last file opened by this CLI launch.
        let mut app = PdfCraftApp::new();
        let opts = vec![("page".into(), "2".into())];
        open_files_with_options(&mut app, &egui::Context::default(), &[path_str, missing], false, None, &opts, false);
        assert_eq!(app.views.len(), 1);
        assert_eq!(app.views[0].current, 1, "view options apply to earlier CLI file when last file fails");

        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn document_options_survive_password_prompt_on_normal_open() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let encrypted = std::env::temp_dir().join(format!("pdfcraft-new-win-enc-{}-{nonce}.pdf", std::process::id()));
        let two_page = pdfcraft_engine::Session::new().create_blank(595.0, 842.0, 2).unwrap();
        let mut enc_session = pdfcraft_engine::Session::new();
        let enc_id = enc_session.open_new("enc.pdf", two_page.clone()).unwrap();
        enc_session
            .apply(enc_id, pdfcraft_engine::Edit::Protect(pdfcraft_engine::Protection { open_password: Some("secret".into()), ..Default::default() }))
            .unwrap();
        std::fs::write(&encrypted, &*enc_session.save_bytes(enc_id).unwrap()).unwrap();
        let path_str = encrypted.to_str().unwrap().to_string();

        let mut app = PdfCraftApp::new();
        let opts = vec![("page".into(), "2".into()), ("zoom".into(), "150".into())];
        open_files_with_options(&mut app, &egui::Context::default(), &[path_str], false, None, &opts, false);
        assert!(app.views.is_empty(), "waiting for password");
        app.submit_password(Some("secret".into()));
        assert_eq!(app.views.len(), 1);
        assert_eq!(app.views[0].current, 1, "page 2 applied after unlock");
        assert!((app.views[0].zoom - 1.5).abs() < 1e-4, "zoom 150 applied after unlock");

        // Cancelling the password prompt still applies non-document UI options (`--dialog`).
        let mut app = PdfCraftApp::new();
        let path_str = encrypted.to_str().unwrap().to_string();
        let opts = vec![("dialog".into(), "preferences".into()), ("page".into(), "2".into())];
        open_files_with_options(&mut app, &egui::Context::default(), &[path_str], false, None, &opts, false);
        assert!(app.views.is_empty(), "waiting for password");
        app.submit_password(None);
        assert!(app.views.is_empty());
        assert!(matches!(app.dialog, Some(pdfcraft_ui_egui::Dialog::Preferences)), "--dialog preferences opens after cancelling password prompt");

        // `encrypted.pdf missing.pdf --page 2`: when the final file fails on the worker while an
        // earlier CLI file is awaiting a password prompt, `--page 2` reaches `encrypted.pdf`
        // regardless of whether the user unlocks before or after the missing-file error arrives.
        let mut app = PdfCraftApp::new();
        let path_str = encrypted.to_str().unwrap().to_string();
        let missing = encrypted.with_extension("missing.pdf").to_string_lossy().into_owned();
        let opts = vec![("page".into(), "2".into())];
        open_files_with_options(&mut app, &egui::Context::default(), &[path_str, missing], false, None, &opts, false);
        assert!(app.views.is_empty(), "waiting for password");
        app.submit_password(Some("secret".into()));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while app.views.first().is_some_and(|v| v.current != 1) && std::time::Instant::now() < deadline {
            app.poll_pending_opens();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(app.views.len(), 1);
        assert_eq!(app.views[0].current, 1, "page 2 applied to earlier pending CLI file once unlocked");

        // `good.pdf encrypted.pdf missing.pdf --page 2`: cancelling the middle password prompt
        // preserves the fallback to `good.pdf` so `--page 2` still applies when `missing.pdf` fails.
        let good = encrypted.with_extension("good.pdf");
        std::fs::write(&good, &*two_page).unwrap();
        let mut app = PdfCraftApp::new();
        let good_str = good.to_str().unwrap().to_string();
        let enc_str = encrypted.to_str().unwrap().to_string();
        let missing = encrypted.with_extension("missing.pdf").to_string_lossy().into_owned();
        let opts = vec![("page".into(), "2".into())];
        open_files_with_options(&mut app, &egui::Context::default(), &[good_str, enc_str, missing], false, None, &opts, false);
        assert_eq!(app.views.len(), 1, "good.pdf opened before password prompt");
        app.submit_password(None);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while app.views[0].current != 1 && std::time::Instant::now() < deadline {
            app.poll_pending_opens();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(app.views[0].current, 1, "page 2 still falls back to good.pdf after cancelling locked.pdf");
        std::fs::remove_file(good).unwrap();

        std::fs::remove_file(encrypted).unwrap();
    }

    #[test]
    fn javascript_flag_parses_validates_and_disables_hand_off() {
        let off = Arguments::parse(["--new-window".into(), "--javascript=off".into(), "a.pdf".into()]);
        assert_eq!(off.javascript, Some(false));
        assert_eq!(off.validation_error(), None);
        assert!(!off.may_hand_off());

        let on = Arguments::parse(["--javascript".into(), "on".into(), "a.pdf".into()]);
        assert_eq!(on.javascript, Some(true));
        assert_eq!(on.validation_error(), None);
        assert!(!on.may_hand_off());

        let bad = Arguments::parse(["--javascript=maybe".into()]);
        assert_eq!(bad.javascript, None);
        assert!(bad.validation_error().is_some());

        let missing = Arguments::parse(["--javascript".into()]);
        assert!(missing.validation_error().is_some());
    }
}

#[cfg(test)]
mod repeated_file_tests {
    use super::*;

    #[test]
    fn a_repeated_file_reuses_its_tab_and_receives_the_launch_override() {
        use pdfcraft_ui_egui::canvas::PageLayout;
        let path = std::env::temp_dir().join(format!("pdfcraft-repeated-startup-{}.pdf", std::process::id()));
        std::fs::write(&path, include_bytes!("../../../crates/ui-egui/tests/data/form.pdf")).unwrap();
        let name = path.to_str().unwrap().to_string();
        let mut app = PdfCraftApp::new();
        app.set_option("default-layout", "continuous").unwrap();
        app.open_path(&name);
        let original = app.views[0].id;
        open_files(&mut app, &[name.clone(), name], true);
        assert_eq!(app.views.len(), 1);
        assert_eq!(app.views[0].id, original);
        assert_eq!(app.views[0].layout, PageLayout::TwoUp);
        assert!(!app.views[0].continuous());
        app.set_launch_layout("single").unwrap();
        assert_eq!(app.views[0].layout, PageLayout::Single);
        assert!(app.view_defaults.continuous);
        std::fs::remove_file(path).unwrap();
    }
}
