//! PdfCraft desktop app.
//!
//! Usage: `pdfcraft [options] [files…]` (`-h` / `--help` prints a short version of this, [`USAGE`]).
//! `--two-paged` opens each command-line PDF in noncontinuous two-page view, without changing defaults.
//! An explicit `--layout` takes precedence for the active document, regardless of argument order.
//! `--create-images [images…]` stages the images in one PDF and asks for the page DPI.
//!
//! View options (applied after the files open; also the seed of the UI control channel):
//! `--page N  --zoom 150  --layout single|continuous|two-up|two-page  --continuous on|off  --panel comments|bookmarks|pages|fields|layers|attachments|none
//!  --theme light|dark|system  --language auto|<code>  --mode all|read|edit|convert|sign  --tool <catalogue id>  --left open|closed
//!  --organize on  --fields on  --dialog properties|shortcuts|about  --palette <query>  --home on
//!  --cover on|off  --default-layout single|continuous|two-up|two-page  --default-continuous on|off  --default-zoom fit-width|fit-page|<percent>  --always-default-view on|off
//!  --page-gaps on|off  --default-page-gaps on|off  --recent-files 0..50
//!  --combine-view grid|list  --combine-zoom 60..200`
//! `--combine files…` adds the files to the Combine files tab (File Explorer's "Combine files in
//! PdfCraft", #585), of the PdfCraft already running when there is one.
//! `--print files…` opens the files and shows the Print dialog, of a running mPDF if there is one.
//! `--save-fixed files…` opens the files and shows the Save as non-editable PDF dialog, of a
//! running mPDF if there is one.
//!
//! `--new-window` opens a window of its own. Without it, on Windows, a launch that only names files
//! hands them to the PdfCraft already running, where they open as tabs (`single_instance`).
//!
//! `--control <file>` enables the UI control channel (off by default): the app listens on a random
//! loopback port and writes `{"port", "token", "pid"}` to `<file>` (owner-only permissions). The
//! app doesn't start if it can't.
//! Agents then drive it with `mpdf-cli ui --control <file> <method> …`.

// Release builds on Windows are GUI-subsystem programs, so launching the app doesn't open a console
// window next to it (#57). `--version` and diagnostics then go nowhere when started from a terminal
// (std ignores the missing console handles, so nothing fails); debug builds keep the console.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::cell::Cell;
use std::rc::Rc;

use pdfcraft_ui_egui::PdfCraftApp;
use pdfcraft_ui_egui::effects;

#[cfg(target_os = "macos")]
mod apple_events;
mod diagnostics;
mod logging;
mod machine;
#[cfg(target_os = "windows")]
mod motion;
mod reopen;
mod single_instance;
// The CPU painter for Remote Desktop: used on Windows, compiled on the others for its tests.
#[cfg(any(windows, test))]
mod soft;
mod startup;
#[cfg(test)]
#[path = "windows_manifest.rs"]
mod windows_manifest;

/// The app icon (assets/app-icon/README.md). macOS gets the version on Apple's icon grid, with a
/// transparent margin; Windows gets the full-bleed tile.
#[cfg(target_os = "macos")]
const APP_ICON_PNG: &[u8] = include_bytes!("../../../assets/app-icon/pdfcraft-1024.png");
#[cfg(not(target_os = "macos"))]
const APP_ICON_PNG: &[u8] = include_bytes!("../../../assets/app-icon/pdfcraft-256.png");

/// What `-h` / `--help` prints (#4076): a hint, not the full option list (that is this file's
/// doc comment and the README). Scripts want `mpdf-cli`, which never opens a window.
const USAGE: &str = "\
Usage: mpdf [options] [files…]

Opens the files in the mPDF desktop app.

Options:
  --two-paged                 open command-line PDFs in noncontinuous two-page view
  --new-window                open a window of its own instead of passing the files to a running mPDF
  --create-images [images…]   put the images in one PDF and ask for the page DPI
  --combine files…            add the files to the Combine files tab, of a running mPDF if there is one
  --print files…              open the files and show the Print dialog, of a running mPDF if there is one
  --save-fixed files…         open the files and show Save as non-editable PDF, of a running mPDF if there is one
  --control <file>            enable the UI control channel (mpdf-cli ui --control <file> …)
  --page N, --zoom 150, --layout continuous, --theme dark, …
                              view settings applied once the files are open
  -h, --help                  print this and exit
  --version                   print the version and exit

To inspect, convert or edit PDFs from a script, use mpdf-cli (mpdf-cli --help).";

/// Print `text` for `--help` and `--version`. `println!` would panic on a full or closed
/// standard output; this exits normally instead.
fn print_and_exit(text: &str) -> eframe::Result {
    use std::io::Write;
    let _ = writeln!(std::io::stdout().lock(), "{text}");
    Ok(())
}

/// The app was called PrintCraft before; settings saved then are under this key.
const LEGACY_STORAGE_KEY: &str = "printcraft";

/// Advisory lock on `settings.lock` inside `settings_dir()` so only the first running window
/// writes back to `app.ron`. Released automatically by the OS when the process exits, or
/// explicitly before a wgpu relaunch.
struct SettingsOwnerLock(#[allow(dead_code)] std::fs::File);

/// Try to claim write ownership of `app.ron` in `dir`. Returns `Ok(Some(lock))` when this window
/// is the sole settings owner, `Ok(None)` when another running mPDF window already holds it, and
/// `Err` if the directory/lock cannot be created (in which case callers fall back to writable).
fn try_claim_settings_owner(dir: &std::path::Path) -> std::io::Result<Option<SettingsOwnerLock>> {
    std::fs::create_dir_all(dir)?;
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join("settings.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(SettingsOwnerLock(file))),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// Remove stale atomic-save staging temp files (> 1 h old) left behind in `dir` after a crash or
/// forced RDS logoff. Only called once this process owns `settings.lock`.
fn sweep_stale_settings_temps(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let now = std::time::SystemTime::now();
    let max_age = std::time::Duration::from_secs(3600);
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        let Some(name) = path.file_name().and_then(std::ffi::OsStr::to_str) else { continue };
        let is_staging = name.starts_with('.') && (name.ends_with(".pdfcraft-tmp") || (name.contains(".pdfcraft-") && name.ends_with(".tmp")));
        if is_staging
            && entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|mtime| now.duration_since(mtime).ok())
                .is_some_and(|age| age >= max_age)
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// The preferences folder (`app.ron`, docs/development.md). In portable mode
/// it is `mPDFData` beside the executable (#157); otherwise eframe's mPDF folder.
fn settings_dir() -> Option<std::path::PathBuf> {
    pdfcraft_ui_egui::portable::data_dir().map(std::path::Path::to_path_buf).or_else(|| eframe::storage_dir("mPDF"))
}

/// The ordinary log folder (`mpdf.log`). In portable mode it lives in `mPDFData\logs`; on Windows
/// installed copies use `%LOCALAPPDATA%\mPDF\logs` so up to 3 × 16 MiB logs never roam across RDS
/// profiles in `%APPDATA%`.
fn log_dir() -> Option<std::path::PathBuf> {
    if let Some(dir) = pdfcraft_ui_egui::portable::data_dir() {
        return Some(dir.join("logs"));
    }
    #[cfg(windows)]
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        return Some(std::path::PathBuf::from(local).join("mPDF").join("logs"));
    }
    eframe::storage_dir("mPDF").map(|d| d.join("logs"))
}

/// Remove stale roaming log files written by earlier builds to `%APPDATA%\mPDF\data\logs` once
/// installed Windows logs live under `%LOCALAPPDATA%\mPDF\logs`, so roaming RDS profiles do not
/// carry up to 48 MiB of dead log files forever. Best-effort and never removes anything outside
/// the three known log filenames.
#[cfg(windows)]
fn cleanup_legacy_roaming_logs(active_log_dir: &std::path::Path) {
    if pdfcraft_ui_egui::portable::data_dir().is_some() {
        return;
    }
    let Some(legacy_dir) = eframe::storage_dir("mPDF").map(|d| d.join("logs")) else {
        return;
    };
    if legacy_dir == active_log_dir || !legacy_dir.is_dir() {
        return;
    }
    for name in ["mpdf.log", "mpdf.1.log", "mpdf.2.log"] {
        let _ = std::fs::remove_file(legacy_dir.join(name));
    }
    let _ = std::fs::remove_dir(&legacy_dir);
}

/// Some launchers hand the app URIs rather than paths. Decode a local `file://` argument (`file:///path` or `file://localhost/path`) to a plain path here so the rest
/// of the app, which only ever opens paths, is unaffected. Other schemes (`http://`, `mailto:`…),
/// URIs naming another host, and plain paths pass through untouched.
fn path_from_arg(arg: String) -> String {
    let Some(rest) = arg.strip_prefix("file://") else { return arg };
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return arg;
    }
    // `file:///C:/x.pdf` on Windows names `C:/x.pdf`. `rest` starts with the one-byte '/', so
    // byte 1 is a char boundary.
    let rest = if cfg!(windows) && rest.as_bytes().get(2) == Some(&b':') { &rest[1..] } else { rest };
    let mut out = Vec::with_capacity(rest.len());
    let mut bytes = rest.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = bytes.clone().take(2).collect::<Vec<u8>>();
            if let Some(byte) = std::str::from_utf8(&hex).ok().filter(|h| h.len() == 2).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(byte);
                bytes.nth(1);
                continue;
            }
        }
        out.push(b);
    }
    String::from_utf8(out).unwrap_or(arg)
}

/// Some programs start the PDF reader with the path unquoted (`mpdf.exe P:\Docs\01 Contract.PDF`),
/// so a path with spaces arrives split into several arguments (Acrobat accepts this). When an
/// argument names no file but it and the ones after it, joined with one space, do, rejoin them
/// (the longest such run). Anything else is kept as given. Runs of several spaces can't be recovered: the split has lost them.
fn rejoin_split_paths(args: Vec<String>, exists: impl Fn(&str) -> bool) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut i = 0;
    while let Some(first) = args.get(i) {
        if exists(first) {
            out.push(first.clone());
            i += 1;
            continue;
        }
        // The longest run starting here that names a file; capped so a long list stays cheap.
        let end = (i + 2..=args.len().min(i + 32)).rev().find(|&j| args.get(i..j).is_some_and(|run| exists(&run.join(" "))));
        match end.and_then(|j| Some((j, args.get(i..j)?.join(" ")))) {
            Some((j, joined)) => {
                out.push(joined);
                i = j;
            }
            None => {
                out.push(first.clone());
                i += 1;
            }
        }
    }
    out
}

fn main() -> eframe::Result {
    // For the diagnostics log's time to the first pass.
    let process_started = std::time::Instant::now();
    // Before anything uses aws-lc: an `OPENSSL_ia32cap` naming a CPU feature this processor lacks
    // would stop it, so the program runs again without it (#2916, `crypto_env`).
    if let Some(code) = pdfcraft_platform::crypto_env::run_without_cpu_override() {
        std::process::exit(code);
    }
    // aws-lc detects the CPU's features here, where it used to before `main` (`init_crypto`).
    pdfcraft_engine::sign::init_crypto();
    // First, so the panic hook and every start-up warning are recorded (`logging`).
    let logger = logging::install(diagnostics::enabled(std::env::var("PDFCRAFT_DIAGNOSTICS").ok().as_deref(), diagnostics::by_default()));
    if let Some(value) = pdfcraft_platform::crypto_env::dropped() {
        let name = pdfcraft_platform::crypto_env::IA32CAP;
        log::warn!("{name} was set to {value}; mPDF started again without it (aws-lc stops on a CPU feature the processor lacks)");
    }
    // This build's name and starting language, before anything is shown.
    pdfcraft_ui_egui::i18n::set_brand(pdfcraft_ui_egui::i18n::Brand { name: "mPDF", language: Some("de") });
    // Last-resort guard (AGENTS.md §4): commands, edits, opens and saves catch panics and report
    // them; this hook logs every panic, caught or not, with a backtrace when RUST_BACKTRACE is set.
    std::panic::set_hook(Box::new(|info| {
        let trace = std::backtrace::Backtrace::capture();
        let report = if trace.status() == std::backtrace::BacktraceStatus::Captured {
            format!("internal error: {info}\n{trace}")
        } else {
            format!("internal error: {info}")
        };
        // Standard error and the log file; standard error alone when RUST_LOG turned errors off.
        if log::log_enabled!(log::Level::Error) {
            log::error!("{report}");
        } else {
            // `eprintln!` panics on a broken stderr pipe, and a panic inside the panic hook aborts.
            let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("mpdf: {report}\n"));
        }
    }));
    let mut startup = startup::Arguments::parse(std::env::args().skip(1));
    if startup.version {
        return print_and_exit(&format!("mpdf {}", pdfcraft_engine::build_info::version()));
    }
    if startup.help {
        return print_and_exit(USAGE);
    }
    startup.files = rejoin_split_paths(startup.files, |p| std::path::Path::new(p).is_file());
    // The log file stays in the local log folder (`%LOCALAPPDATA%\mPDF\logs` on Windows so logs
    // never roam across RDS profiles); opened after `--version` / `--help` (so those leave no file
    // behind) and before argument validation so GUI-subsystem Windows launches without stderr
    // still record why they exited.
    let logs = log_dir();
    if let (Some(logger), Some(dir)) = (logger, &logs) {
        #[cfg(windows)]
        cleanup_legacy_roaming_logs(dir);
        match logger.attach_dir(dir) {
            Ok(path) => {
                log::info!("{} {}, log file {}", pdfcraft_ui_egui::i18n::product_name(), pdfcraft_engine::build_info::version(), path.display())
            }
            // Standard error only by now (`attach_dir` gave up on the file); unlike `eprintln!`, never panics.
            Err(e) => log::warn!("no log file: {e}"),
        }
    }
    if let Some(error) = startup.validation_error() {
        log::error!("{error}");
        let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("mpdf: {error}\n"));
        return Err(eframe::Error::AppCreation(error.into()));
    }
    let may_hand_off = startup.may_hand_off();
    let action = startup.action();
    let startup::Arguments {
        files,
        options,
        control_file,
        restart_files,
        create_images,
        combine,
        print,
        save_fixed,
        new_window,
        relaunch_primary,
        relaunch_secondary,
        window_pos,
        window_pos_physical,
        open_ack,
        handoff,
        javascript,
        two_paged,
        ..
    } = startup;
    // If this process was launched solely for a one-shot `--handoff` move whose bundle was
    // already cancelled or removed by the source window (e.g. user chose Save or closed the tab
    // before this process finished starting), exit cleanly without creating an empty window.
    if let Some(ref handoff_name) = handoff
        && restart_files.is_none()
        && files.is_empty()
        && let Some(dir) = pdfcraft_ui_egui::RecoveryStore::default_dir()
    {
        let store = pdfcraft_ui_egui::RecoveryStore::new(dir);
        let cancelled = open_ack.as_deref().is_some_and(|ack| store.is_open_ack_cancelled(ack));
        if cancelled || store.is_handoff_definitely_missing(handoff_name) {
            if cancelled {
                store.remove_handoff(handoff_name);
                if let Some(ack) = open_ack.as_deref() {
                    store.remove_open_ack(ack);
                }
            } else if let Some(ack) = open_ack.as_deref() {
                store.write_open_ack(ack, false);
            }
            return Ok(());
        }
    }
    let integrated = cfg!(target_os = "macos");
    // Windows, Linux and the BSDs: a launch that only names files (an Outlook attachment, an
    // Explorer double-click, a file manager or `xdg-open`) hands them to the PdfCraft already
    // running and exits (#282, #317, #1726). Any option means the caller wants this launch's own
    // window.
    // Absolute for this instance too: links relative to a document resolve against its folder,
    // never the working directory.
    let files = single_instance::absolute(&files);
    let instance = match single_instance::claim(&files, may_hand_off, action) {
        single_instance::Claim::HandedOff => return Ok(()),
        single_instance::Claim::Primary(server) => Some(server),
        single_instance::Claim::Alone => None,
    };
    // Claim write ownership of `app.ron`: a sole `--new-window` instance still owns settings and
    // saves preferences/stamps normally; a second concurrent window sees `WouldBlock` and stays
    // read-only until the primary window exits and releases `settings.lock`. If the lock file
    // cannot be created or locked, fail safe into read-only mode so two windows never race on
    // `app.ron`, and inform the user.
    let mut read_only_settings = false;
    let mut settings_lock_error = None;
    let settings_owner = std::sync::Arc::new(std::sync::Mutex::new(settings_dir().and_then(|dir| match try_claim_settings_owner(&dir) {
        Ok(Some(owner)) => {
            sweep_stale_settings_temps(&dir);
            Some(owner)
        }
        Ok(None) => {
            read_only_settings = true;
            None
        }
        Err(e) => {
            log::warn!("couldn't claim settings lock in {}: {e}", dir.display());
            read_only_settings = true;
            settings_lock_error = Some(e.to_string());
            None
        }
    })));
    // What the session and the adapters are, for the renderer and the diagnostics log.
    #[cfg(windows)]
    let machine = machine::probe();
    #[cfg(not(windows))]
    let machine = machine::Machine::default();
    // After the hand-off, so only the launch that shows the window writes the diagnostics log.
    let diagnostics = logger.is_some_and(|logger| logger.diagnostics());
    if let (true, Some(logger)) = (diagnostics, logger) {
        start_diagnostics(logger, logs.as_deref(), &machine);
    }
    let renderer = std::env::var("PDFCRAFT_RENDERER").ok();
    let choice = renderer_choice(renderer.as_deref());
    let software = draws_in_software(choice, &machine);
    let reduced_effects = reduced_effects_choice(std::env::var("PDFCRAFT_REDUCED_EFFECTS").ok().as_deref());
    // Fixed before the adapter is known, so it follows the adapter the last start drew on.
    let dithering = reduced_effects.dithering_at_start(saved_settings().is_some_and(|s| effects::saved(&s)));
    let max_fps = max_fps_override(std::env::var("PDFCRAFT_MAX_FPS").ok().as_deref());
    if let Some(warning) = scroll_fps_warning(std::env::var("PDFCRAFT_SCROLL_FPS").ok().as_deref()) {
        log::warn!("{warning}");
    }
    let render_threads = render_threads_choice(std::env::var("PDFCRAFT_RENDER_THREADS").ok().as_deref());
    let zoom_stretch = zoom_stretch_choice(std::env::var("PDFCRAFT_ZOOM_STRETCH").ok().as_deref());
    let launch = Launch {
        files,
        options,
        control_file,
        restart_files,
        create_images,
        combine,
        print,
        save_fixed,
        new_window,
        relaunch_primary,
        relaunch_secondary,
        read_only_settings,
        settings_lock_error,
        window_pos,
        window_pos_physical,
        open_ack,
        handoff,
        javascript,
        integrated,
        two_paged,
        reduced_effects,
        dithering,
        max_fps,
        remote: machine.shown_remotely(),
        render_threads,
        zoom_stretch,
        diagnostics: diagnostics.then_some(process_started),
        software: software.then(|| software_renderer_line(choice, renderer.as_deref())),
        #[cfg(target_os = "windows")]
        soft_window: std::sync::Arc::new(std::sync::Mutex::new(None)),
    };
    // Finder, Open With and the Dock deliver files as Apple events, not arguments; catch the one
    // that launched us as well as later ones. Lives until the event loop returns.
    #[cfg(target_os = "macos")]
    let apple_events = apple_events::AppleEvents::install();
    // Set once the app is created, which is after the renderer has started.
    let started = Rc::new(Cell::new(false));
    #[cfg(windows)]
    if software {
        // The relaunch is this run going on: the control channel asked for stays on, and the
        // window keeps its primary vs secondary role across the restart.
        let control = launch.control_file.clone();
        let secondary_window = launch.secondary_window();
        let launch_javascript = launch.javascript;
        let restart = run_in_software(launch, started, instance.as_ref(), &machine, std::sync::Arc::clone(&settings_owner))?;
        return match restart {
            None => Ok(()),
            // Let go of the single-instance socket and settings lock first: from now on a launch
            // is told this window is closing, and the relaunched primary can reclaim ownership.
            Some((reason, list, live_javascript)) => {
                *settings_owner.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                for event in instance.map(single_instance::Server::close).unwrap_or_default() {
                    match event {
                        pdfcraft_ui_egui::OsEvent::Open(files) | pdfcraft_ui_egui::OsEvent::Combine(files) => {
                            for file in files {
                                log::warn!("not opened, it arrived while the window was restarting: {file}");
                            }
                        }
                        pdfcraft_ui_egui::OsEvent::Print(files) if !files.is_empty() => {
                            log::warn!("skipped {} queued print file(s) while the window was restarting", files.len());
                        }
                        pdfcraft_ui_egui::OsEvent::SaveFixed(files) if !files.is_empty() => {
                            log::warn!("skipped {} queued save-fixed file(s) while the window was restarting", files.len());
                        }
                        pdfcraft_ui_egui::OsEvent::Print(_) | pdfcraft_ui_egui::OsEvent::SaveFixed(_) | pdfcraft_ui_egui::OsEvent::Quit => {}
                    }
                }
                relaunch(&reason, list.as_deref(), control.as_deref(), secondary_window, live_javascript.or(launch_javascript))
            }
        };
    }
    let read_only_settings = launch.read_only_settings;
    let first = if choice == RendererChoice::Gl { eframe::Renderer::Glow } else { eframe::Renderer::Wgpu };
    let result = eframe::run_native(
        pdfcraft_ui_egui::i18n::product_name(),
        native_options(
            launch.integrated,
            first,
            launch.dithering,
            partial_repaint(launch.reduced_effects),
            launch.window_pos,
            launch.window_pos_physical,
            read_only_settings,
        ),
        app_creator(
            launch.clone(),
            Rc::clone(&started),
            instance.as_ref(),
            std::sync::Arc::clone(&settings_owner),
            #[cfg(target_os = "macos")]
            &apple_events,
        ),
    );
    match result {
        // Only a renderer that couldn't start: without a window or display at all, OpenGL can't
        // help either, and winit's own error says more.
        Err(e @ eframe::Error::Wgpu(_)) if retry_with_gl(choice, started.get()) => {
            // Old or unusual GPUs and drivers (#461, #435, #392) can't give wgpu a device; OpenGL
            // usually still works there, so that's better than quitting.
            log::error!("the GPU renderer (wgpu) didn't start: {e}. Starting with OpenGL instead; set PDFCRAFT_RENDERER=gl to skip wgpu.");
            eframe::run_native(
                pdfcraft_ui_egui::i18n::product_name(),
                native_options(
                    launch.integrated,
                    eframe::Renderer::Glow,
                    launch.dithering,
                    partial_repaint(launch.reduced_effects),
                    launch.window_pos,
                    launch.window_pos_physical,
                    read_only_settings,
                ),
                app_creator(
                    launch,
                    started,
                    instance.as_ref(),
                    std::sync::Arc::clone(&settings_owner),
                    #[cfg(target_os = "macos")]
                    &apple_events,
                ),
            )
        }
        other => other,
    }
}

/// Which renderer to start with, from `PDFCRAFT_RENDERER`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RendererChoice {
    /// wgpu, then OpenGL if wgpu can't start (unset, or anything unrecognised).
    Auto,
    /// wgpu only (`wgpu`): a failure is reported, not worked around.
    Wgpu,
    /// OpenGL only (`gl`, `opengl` or `glow`): for drivers where wgpu starts but misbehaves.
    Gl,
    /// The CPU painter (`software`, `soft` or `cpu`), on Windows only; wgpu when it can't start.
    Software,
}

/// Whether the window is drawn by the CPU painter: when asked for (`PDFCRAFT_RENDERER=software`),
/// or, unasked, in a remote session on a machine without a graphics processor, where wgpu would
/// draw on WARP. Never when wgpu or OpenGL was asked for, and never on a machine that didn't say.
fn draws_in_software(choice: RendererChoice, machine: &machine::Machine) -> bool {
    match choice {
        RendererChoice::Software => true,
        RendererChoice::Wgpu | RendererChoice::Gl => false,
        RendererChoice::Auto => machine.shown_remotely() && machine.hardware_adapter == Some(false),
    }
}

/// The diagnostics line naming the CPU painter and why it draws (`choice`, from `PDFCRAFT_RENDERER`
/// set to `value`, which the line names as it was set).
fn software_renderer_line(choice: RendererChoice, value: Option<&str>) -> String {
    match (choice, value) {
        (RendererChoice::Software, Some(value)) => format!("renderer: software (CPU painter, PDFCRAFT_RENDERER={})", value.trim()),
        _ => "renderer: software (CPU painter, remote session without a graphics adapter)".to_owned(),
    }
}

/// The command that starts this program again on wgpu after the CPU painter's window was lost:
/// `exe` with `PDFCRAFT_RENDERER=wgpu`; environment and working folder are inherited otherwise.
/// It names no files: the saved documents are written down in the recovery folder, in the list
/// `restart_files` names (`--restart-files`), which the new process opens as it opens any file
/// (`PdfCraftApp::take_restart_files`), and it offers the unsaved ones through its usual recovery
/// question. The list is this restart's own, so another launch never takes it. `--new-window` makes it open a window of
/// its own instead of only bringing another running mPDF forward (this window may have been
/// one of its own), so that question is asked; it takes the single-instance socket over once
/// this one has let it go.
/// `control`, the file given with `--control`, is passed on as it was: the relaunch is the same
/// run going on, so the control channel the user asked for stays on. The new process writes a
/// fresh port and token to the same file, owner-only, on loopback as before. It never draws on
/// the CPU, so it never restarts again.
#[cfg_attr(not(any(windows, test)), expect(dead_code, reason = "the CPU painter, and so the restart, is on Windows alone"))]
fn relaunch_command(
    exe: &std::path::Path,
    restart_files: Option<&str>,
    control: Option<&str>,
    secondary_window: bool,
    javascript: Option<bool>,
) -> std::process::Command {
    let mut command = std::process::Command::new(exe);
    command.arg("--new-window");
    if secondary_window {
        command.arg("--relaunch-secondary");
    } else {
        command.arg("--relaunch-primary");
    }
    if let Some(js) = javascript {
        command.arg(if js { "--javascript=on" } else { "--javascript=off" });
    }
    if let Some(list) = restart_files {
        command.arg("--restart-files").arg(list);
    }
    if let Some(file) = control {
        command.arg("--control").arg(file);
    }
    command.env("PDFCRAFT_RENDERER", "wgpu");
    command
}

/// Start this program again on wgpu ([`relaunch_command`]) and end this one. The unsaved changes
/// are already in the recovery folder, with this instance's lock on it let go, so if the new
/// process can't be started nothing is lost: the error is logged ([`relaunch_failed`]), this
/// process ends with it, and the next start offers them. Never tried twice.
#[cfg(windows)]
fn relaunch(reason: &str, restart_files: Option<&str>, control: Option<&str>, secondary_window: bool, javascript: Option<bool>) -> eframe::Result {
    log::warn!("restarting on wgpu: {reason}");
    match std::env::current_exe().and_then(|exe| relaunch_command(&exe, restart_files, control, secondary_window, javascript).spawn()) {
        Ok(_) => Ok(()),
        Err(e) => {
            let store = pdfcraft_ui_egui::RecoveryStore::default_dir().map(pdfcraft_ui_egui::RecoveryStore::new);
            let e = relaunch_failed(&e, reason, restart_files, store.as_ref());
            log::error!("{e}");
            Err(eframe::Error::AppCreation(e.into()))
        }
    }
}

/// The new process couldn't be started (`error`) after the window was lost (`reason`): the list
/// of saved documents written for it (`restart_files`, in `store`) is removed, as only that
/// process would have been told its name and nothing else ever opens it, and the message says
/// what the next start brings back: the unsaved changes, and the saved documents only through
/// "reopen last session".
#[cfg_attr(not(any(windows, test)), expect(dead_code, reason = "the CPU painter, and so the restart, is on Windows alone"))]
fn relaunch_failed(error: &std::io::Error, reason: &str, restart_files: Option<&str>, store: Option<&pdfcraft_ui_egui::RecoveryStore>) -> String {
    if let (Some(list), Some(store)) = (restart_files, store) {
        store.take_restart_files(list);
    }
    format!(
        "couldn't start mPDF again on wgpu ({error}) after the window could no longer be shown ({reason}); start mPDF again: it offers the unsaved changes, and the saved documents open again only with \"reopen last session\" on"
    )
}

/// The frame cap while effects are reduced, the same for every frame on the CPU painter and on
/// wgpu: `max_fps` frames a second, `None` for 0.
fn frame_cap(max_fps: u32) -> Option<effects::FrameCap> {
    effects::FrameCap::per_second(max_fps)
}

fn renderer_choice(value: Option<&str>) -> RendererChoice {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("wgpu") => RendererChoice::Wgpu,
        Some("gl" | "opengl" | "glow") => RendererChoice::Gl,
        // The painter exists on Windows alone; elsewhere the value is not recognised.
        Some("software" | "soft" | "cpu") if cfg!(target_os = "windows") => RendererChoice::Software,
        _ => RendererChoice::Auto,
    }
}

/// What [`run_in_software`] returns when the window was lost and must relaunch on wgpu:
/// `(reason, restart_files_name, javascript_override)`.
#[cfg(windows)]
type SoftwareRelaunch = (String, Option<String>, Option<bool>);

/// Run the window with the CPU painter, on an event loop that eframe's wgpu path takes over when
/// the painter can't start on the window (Windows allows one event loop per process). OpenGL is
/// not tried after that. `Some` when the window was lost and the program should start again on
/// wgpu ([`relaunch`]): why, and the saved documents that were open.
#[cfg(windows)]
fn run_in_software(
    launch: Launch,
    started: Rc<Cell<bool>>,
    instance: Option<&single_instance::Server>,
    machine: &machine::Machine,
    settings_owner: std::sync::Arc<std::sync::Mutex<Option<SettingsOwnerLock>>>,
) -> eframe::Result<Option<SoftwareRelaunch>> {
    use winit::platform::run_on_demand::EventLoopExtRunOnDemand as _;
    let name = pdfcraft_ui_egui::i18n::product_name();
    let mut event_loop = winit::event_loop::EventLoop::<eframe::UserEvent>::with_user_event().build()?;
    let read_only_settings = launch.read_only_settings;
    let options = || {
        native_options(
            launch.integrated,
            eframe::Renderer::Wgpu,
            launch.dithering,
            partial_repaint(launch.reduced_effects),
            launch.window_pos,
            launch.window_pos_physical,
            read_only_settings,
        )
    };
    let eframe::NativeOptions { viewport, clipboard_shortcuts, .. } = options();
    let settings_file = settings_dir().map(|d| d.join("app.ron"));
    let soft_window_slot = std::sync::Arc::clone(&launch.soft_window);
    let setup = soft::runner::Setup {
        viewport,
        settings_file,
        read_only_settings,
        window_pos_physical: launch.window_pos_physical,
        clipboard_shortcuts,
        // Explicit PDFCRAFT_MAX_FPS wins; otherwise remote sessions pace at ~30 fps and local at 60 fps.
        frame_interval: soft::pacing::frame_interval(machine.shown_remotely(), launch.max_fps),
        max_fps: launch.max_fps,
        app_creator: app_creator(launch.clone(), Rc::clone(&started), instance, settings_owner),
        window_created: Box::new(move |window| {
            set_taskbar_icon(window);
            if let Ok(mut slot) = soft_window_slot.lock() {
                *slot = Some(std::sync::Arc::clone(window));
            }
        }),
        fault: soft::fault::Fault::from_process(),
        remote: machine.shown_remotely(),
    };
    match soft::runner::run(setup, &mut event_loop) {
        Ok(soft::runner::Ended::Closed) => Ok(None),
        // Already in the log.
        Err(e) => Err(eframe::Error::AppCreation(e.into())),
        Ok(soft::runner::Ended::Fallback { reason, app_creator }) => {
            log::error!("the CPU painter didn't start: {reason}; drawing with wgpu");
            let mut app = eframe::create_native(name, options(), app_creator, &event_loop);
            event_loop.run_app_on_demand(&mut app)?;
            // eframe logs its own error and ends the loop; an app never created means wgpu failed.
            if started.get() {
                Ok(None)
            } else {
                let e = format!("wgpu didn't start either, after the CPU painter didn't start ({reason}); its error is above");
                log::error!("{e}");
                Err(eframe::Error::AppCreation(e.into()))
            }
        }
        // The documents are kept: unsaved ones in the recovery folder, which the next start
        // offers, and the instance's lock on it is let go. `main` starts the program again.
        Ok(soft::runner::Ended::Restart { reason, list, javascript }) => Ok(Some((reason, list, javascript))),
    }
}

/// Whether the window repaints only what changed between frames, with reduced effects: on a
/// software rasterizer every repainted pixel costs CPU time, and a frame that looks the same is
/// not drawn at all. egui decides by the adapter, as reduced effects do; `PDFCRAFT_REDUCED_EFFECTS`
/// forces it either way.
fn partial_repaint(effects: effects::ReducedEffects) -> eframe::egui_wgpu::PartialRepaint {
    use eframe::egui_wgpu::PartialRepaint;
    match effects {
        effects::ReducedEffects::Auto => PartialRepaint::SoftwareAdapters,
        effects::ReducedEffects::On => PartialRepaint::Always,
        effects::ReducedEffects::Off => PartialRepaint::Off,
    }
}

/// `PDFCRAFT_REDUCED_EFFECTS`: `1` forces reduced effects, `0` forbids them, unset leaves them to
/// the adapter. Anything else is reported and left to the adapter.
fn reduced_effects_choice(value: Option<&str>) -> effects::ReducedEffects {
    let choice = effects::ReducedEffects::from_env(value);
    if let Some(v) = value
        && choice == effects::ReducedEffects::Auto
        && !v.trim().is_empty()
    {
        log::warn!("PDFCRAFT_REDUCED_EFFECTS={v:?} is neither 0 nor 1; effects follow the graphics adapter");
    }
    choice
}

/// `PDFCRAFT_MAX_FPS`: explicit frames-a-second override (`0`: no cap), or `None` when unset or
/// invalid (invalid non-empty values are logged).
fn max_fps_override(value: Option<&str>) -> Option<u32> {
    match (effects::max_fps_from_env(value), value) {
        (Some(fps), _) => Some(fps),
        (None, Some(v)) if !v.trim().is_empty() => {
            log::warn!("PDFCRAFT_MAX_FPS={v:?} is not 0 to {}; using {}", effects::MAX_FPS_LIMIT, effects::DEFAULT_MAX_FPS);
            None
        }
        _ => None,
    }
}

/// `PDFCRAFT_MAX_FPS` resolved to a concrete rate for wgpu/OpenGL: the explicit override, or
/// [`effects::DEFAULT_MAX_FPS`] when unset or invalid.
#[cfg_attr(not(test), expect(dead_code, reason = "used by tests; desktop launch uses max_fps_override directly"))]
fn max_fps_choice(value: Option<&str>) -> u32 {
    max_fps_override(value).unwrap_or(effects::DEFAULT_MAX_FPS)
}

/// Effective frame cap reported for the startup renderer: explicit `PDFCRAFT_MAX_FPS` wins; on the
/// CPU painter without an override, a local session runs at 60 fps and a remote session at
/// [`effects::DEFAULT_MAX_FPS`]; wgpu/OpenGL uses [`effects::DEFAULT_MAX_FPS`].
fn effective_max_fps(cpu_painter: bool, remote: bool, max_fps: Option<u32>) -> u32 {
    match max_fps {
        Some(fps) => fps,
        None if cpu_painter && !remote => 60,
        None => effects::DEFAULT_MAX_FPS,
    }
}

/// The warning for `PDFCRAFT_SCROLL_FPS` when it is set at all: scrolled frames once came less
/// often than others, and a setting left over from then changes nothing.
fn scroll_fps_warning(value: Option<&str>) -> Option<&'static str> {
    value.map(|_| "PDFCRAFT_SCROLL_FPS is no longer read")
}

/// `PDFCRAFT_ZOOM_STRETCH`: `1` makes the CPU painter stretch a zoomed page's old raster until the
/// new one arrives, as wgpu does, instead of showing the page's paper. Said in the log when set.
fn zoom_stretch_choice(value: Option<&str>) -> bool {
    let stretch = effects::zoom_stretch_from_env(value);
    match value.map(str::trim) {
        _ if stretch => log::info!("PDFCRAFT_ZOOM_STRETCH=1: the CPU painter stretches a zoomed page's old raster until the new one arrives"),
        None | Some("" | "0") => {}
        Some(v) => {
            log::warn!("PDFCRAFT_ZOOM_STRETCH={v:?} is neither 0 nor 1; the CPU painter shows a zoomed page's paper until its new raster arrives")
        }
    }
    stretch
}

/// `PDFCRAFT_RENDER_THREADS`: how many threads draw page pictures; unset leaves it to the
/// machine and the adapter. Anything else is reported and left to them too.
fn render_threads_choice(value: Option<&str>) -> Option<usize> {
    let threads = effects::render_threads_from_env(value);
    if let (None, Some(v)) = (threads, value)
        && !v.trim().is_empty()
    {
        log::warn!("PDFCRAFT_RENDER_THREADS={v:?} is not 1 to {}; the machine decides", effects::MAX_RENDER_THREADS);
    }
    threads
}

/// Open the diagnostics log (the Desktop, else beside the ordinary log) and write the start of
/// this run to it. Without a place for it the records stay in memory, bounded, and are lost.
fn start_diagnostics(logger: &logging::AppLogger, logs: Option<&std::path::Path>, machine: &machine::Machine) {
    let desktop = diagnostics::desktop();
    let opened = diagnostics::candidates(desktop.as_deref(), logs).into_iter().find_map(|path| match logger.attach_diagnostics(&path) {
        Ok(()) => Some(path),
        Err(e) => {
            log::warn!("no diagnostics log: {e}");
            None
        }
    });
    if let Some(path) = opened {
        log::info!("diagnostics log {}", path.display());
    }
    for line in diagnostics::header(&pdfcraft_engine::build_info::version(), effects::processors(), machine, |name| std::env::var(name).ok()) {
        log::info!(target: pdfcraft_ui_egui::perf::TARGET, "{line}");
    }
}

/// Generous upper bound for reading `app.ron` directly: large enough for a custom stamp library
/// encoded as Base64 in JSON (multiple stamps of up to several MiB each) while still guarding
/// against unbounded reads from a corrupt or non-regular file.
const MAX_SETTINGS_BYTES: u64 = 256 * 1024 * 1024;

/// Outcome of reading the `"pdfcraft"` JSON entry from `app.ron` directly.
#[derive(Debug, PartialEq, Eq)]
enum SavedAppJson {
    Found(String),
    Missing,
    Unreadable,
}

/// Read the app's saved JSON string in `app.ron`, retrying briefly if another GPU window is mid-write
/// (eframe truncates `app.ron` in place while saving).
fn saved_app_json_from(path: &std::path::Path) -> SavedAppJson {
    use std::io::Read;
    const ATTEMPTS: u32 = 4;
    const RETRY_PAUSE: std::time::Duration = std::time::Duration::from_millis(50);
    for attempt in 0..ATTEMPTS {
        match std::fs::File::open(path) {
            Ok(file) => {
                let mut text = String::new();
                if file.take(MAX_SETTINGS_BYTES.saturating_add(1)).read_to_string(&mut text).is_ok()
                    && text.len() as u64 <= MAX_SETTINGS_BYTES
                    && let Some(json) = app_json_in(&text)
                {
                    return SavedAppJson::Found(json);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return SavedAppJson::Missing,
            Err(_) => {}
        }
        if attempt + 1 < ATTEMPTS {
            std::thread::sleep(RETRY_PAUSE);
        }
    }
    SavedAppJson::Unreadable
}

fn saved_app_json() -> SavedAppJson {
    let Some(dir) = settings_dir() else { return SavedAppJson::Missing };
    saved_app_json_from(&dir.join("app.ron"))
}

/// The app's saved settings, read before eframe opens them (which is after the renderer
/// started). `None` when there are none or they can't be read; eframe logs that itself.
fn saved_settings() -> Option<serde_json::Value> {
    match saved_app_json() {
        SavedAppJson::Found(json) => serde_json::from_str(&json).ok(),
        SavedAppJson::Missing | SavedAppJson::Unreadable => None,
    }
}

/// The app's JSON string in the text of `app.ron`: eframe's RON map from key to string, where they
/// are the JSON under the app's storage key ([`PdfCraftApp::persist`]).
fn app_json_in(app_ron: &str) -> Option<String> {
    let entries: std::collections::HashMap<String, String> = ron::from_str(app_ron).ok()?;
    entries.get("pdfcraft").or_else(|| entries.get(LEGACY_STORAGE_KEY)).cloned()
}

/// Update only the `"pdfcraft"` JSON entry inside `app.ron`, preserving existing `"window"` and
/// `"egui"` keys. Used on GPU runs with `--window-pos` where eframe's own `persistence_path` is
/// isolated so persisted window geometry/fullscreen is never restored over the requested position.
fn write_app_json(path: &std::path::Path, json: &str) -> std::io::Result<()> {
    use std::io::Read;
    let mut entries: std::collections::HashMap<String, String> = match std::fs::File::open(path) {
        Ok(file) => {
            let mut text = String::new();
            file.take(MAX_SETTINGS_BYTES.saturating_add(1)).read_to_string(&mut text)?;
            if text.len() as u64 > MAX_SETTINGS_BYTES {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "settings file too large"));
            }
            ron::from_str(&text).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::collections::HashMap::new(),
        Err(e) => return Err(e),
    };
    entries.insert("pdfcraft".to_owned(), json.to_owned());
    let serialized = ron::ser::to_string_pretty(&entries, ron::ser::PrettyConfig::default()).map_err(std::io::Error::other)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    pdfcraft_platform::staging::write_atomically(path, serialized.as_bytes(), pdfcraft_platform::staging::StagingName::TagThenSuffix)
}

/// The app's settings in the text of `app.ron`: eframe's RON map from key to string, where they
/// are the JSON under the app's storage key ([`PdfCraftApp::persist`]).
#[cfg(test)]
fn settings_in(app_ron: &str) -> Option<serde_json::Value> {
    serde_json::from_str(&app_json_in(app_ron)?).ok()
}

/// Whether a failed run should be retried with OpenGL: only when wgpu was tried first by choice of
/// nobody, and it failed before the app was created (so while starting the renderer, not later).
fn retry_with_gl(choice: RendererChoice, app_started: bool) -> bool {
    choice == RendererChoice::Auto && !app_started
}

/// The window and renderer settings for one run.
fn native_options(
    integrated: bool,
    renderer: eframe::Renderer,
    dithering: bool,
    partial_repaint: eframe::egui_wgpu::PartialRepaint,
    window_pos: Option<egui::Pos2>,
    window_pos_physical: bool,
    secondary_window: bool,
) -> eframe::NativeOptions {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(pdfcraft_ui_egui::i18n::product_name())
        .with_inner_size(pdfcraft_ui_egui::window_state::DEFAULT_SIZE)
        .with_min_inner_size(pdfcraft_ui_egui::MIN_WINDOW_SIZE)
        .with_drag_and_drop(true);
    // macOS `--window-pos` is logical screen points; Windows software runner reads `viewport.position`
    // as unified physical pixels and runs `place_on_monitors` before showing; Linux `--window-pos`
    // keeps its documented logical screen points, while Linux `--window-pos-px` skips `with_position`
    // and applies exact physical pixels in `configure_platform_window`.
    if let Some(pos) = window_pos
        && (cfg!(any(target_os = "macos", target_os = "windows")) || !window_pos_physical)
    {
        viewport = viewport.with_position(pos);
    }
    // eframe replaces ICON_BIG with a system-sized icon on its first active frame.
    // An explicitly empty icon disables that setter (None selects eframe's default).
    // Windows installs both sizes directly through winit in app_creator instead.
    #[cfg(target_os = "windows")]
    {
        viewport = viewport.with_icon(egui::IconData::default());
    }
    // Dock, taskbar, Alt-Tab and launcher icon when running unbundled.
    #[cfg(not(target_os = "windows"))]
    match eframe::icon_data::from_png_bytes(APP_ICON_PNG) {
        Ok(icon) => viewport = viewport.with_icon(icon),
        Err(e) => log::warn!("app icon: {e}"),
    }
    if integrated {
        viewport = viewport.with_fullsize_content_view(true).with_titlebar_shown(false).with_title_shown(false);
    }
    // Isolate eframe's `FileStorage` whenever this window must not overwrite `app.ron`
    // (`read_only_settings`) OR whenever `--window-pos` is explicit: eframe reads `"window"` from
    // `persistence_path` unconditionally (even with `persist_window: false`) and would otherwise
    // restore fullscreen/maximized/geometry over `--window-pos`. Passing `None` would fall back to
    // the default `mPDF/app.ron`, so point eframe at a non-existent per-process path while keeping
    // `FileStorage.dirty == false` (so eframe never creates it on disk).
    let isolate_storage = secondary_window || window_pos.is_some();
    let persistence_path = if isolate_storage {
        Some(settings_dir().unwrap_or_else(std::env::temp_dir).join(format!("secondary-window-{}.ron", std::process::id())))
    } else {
        settings_dir().map(|d| d.join("app.ron"))
    };
    // Set explicitly, so the renderer never depends on which one eframe defaults to.
    let mut native = eframe::NativeOptions { viewport, persistence_path, persist_window: !isolate_storage, renderer, ..Default::default() };
    // mPDF draws its interface with embedded faces only; eframe's provider would read every
    // installed face, including proprietary ones, into every UI pass.
    native.system_font_fallback = false;
    // Noise in every pixel against banding in gradients; a software rasterizer computes it on
    // the CPU, so it is left out after a start that drew in software (`effects`).
    native.dithering = dithering;
    native.wgpu_options.partial_repaint = partial_repaint;
    if renderer == eframe::Renderer::Wgpu {
        configure_gpu(&mut native);
    }
    native
}

/// What the command line asked for, kept so a second run (with OpenGL) can start the same way.
#[derive(Clone)]
struct Launch {
    files: Vec<String>,
    options: Vec<(String, String)>,
    control_file: Option<String>,
    /// `--restart-files`: the saved documents a restart left to open.
    restart_files: Option<String>,
    create_images: bool,
    /// `--combine`: the files go to the Combine files tab.
    combine: bool,
    /// `--print`: open the files and show the Print dialog.
    print: bool,
    /// `--save-fixed`: open the files and show the Save as non-editable PDF dialog.
    save_fixed: bool,
    /// `--new-window`: open a standalone window without duplicating the last session's tabs.
    new_window: bool,
    /// `--relaunch-primary`: internal flag preserving the primary role across a wgpu restart.
    relaunch_primary: bool,
    /// `--relaunch-secondary`: internal flag marking a secondary window restarting on wgpu so it
    /// stays secondary while still offering recovery for unsaved tabs.
    relaunch_secondary: bool,
    /// Another mPDF instance currently owns `settings.lock` (or locking failed), so this window
    /// inherits `app.ron` read-only and never overwrites it.
    read_only_settings: bool,
    /// Error encountered while claiming `settings.lock`, surfaced to the user on startup.
    settings_lock_error: Option<String>,
    /// `--window-pos X,Y` or `--window-pos-px X,Y`: explicit starting position.
    window_pos: Option<egui::Pos2>,
    /// True when `--window-pos-px` was passed (unified physical desktop pixels on X11/Windows).
    window_pos_physical: bool,
    /// `--open-ack <name>`: one-shot open confirmation marker in the recovery folder.
    open_ack: Option<String>,
    /// `--handoff <name>`: one-shot unsaved/pathless tab handoff bundle in the recovery folder.
    handoff: Option<String>,
    /// `--javascript=on|off`: explicit JavaScript switch forwarded from a parent window.
    javascript: Option<bool>,
    integrated: bool,
    two_paged: bool,
    /// `PDFCRAFT_REDUCED_EFFECTS`.
    reduced_effects: effects::ReducedEffects,
    /// `PDFCRAFT_RENDER_THREADS`.
    render_threads: Option<usize>,
    /// `PDFCRAFT_ZOOM_STRETCH`.
    zoom_stretch: bool,
    /// When the process started, while the diagnostics log is kept.
    diagnostics: Option<std::time::Instant>,
    /// Whether egui dithers ([`effects::ReducedEffects::dithering_at_start`]).
    dithering: bool,
    /// `PDFCRAFT_MAX_FPS`: explicit frame cap override (`Some(0)` for uncapped), or `None` for the
    /// default rate.
    max_fps: Option<u32>,
    /// Whether the session was remote at launch (`Machine::shown_remotely`).
    remote: bool,
    /// The diagnostics line saying why the CPU painter draws ([`software_renderer_line`]), or
    /// `None` when it doesn't ([`draws_in_software`]).
    software: Option<String>,
    /// Handle to the software runner's winit window so cross-DPI tab tear-off can query monitor
    /// scale factors on Windows just like the eframe path.
    #[cfg(target_os = "windows")]
    soft_window: std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<winit::window::Window>>>>,
}

impl Launch {
    /// Whether this run is a secondary window (`--new-window` that is not a primary window
    /// restarting on wgpu): reads settings on startup without overwriting `app.ron` or duplicating
    /// the last session's tabs.
    fn secondary_window(&self) -> bool {
        self.new_window && !self.relaunch_primary
    }

    /// Whether this launch should check for orphaned recovery snapshots on startup: only
    /// `--handoff` children skip the prompt so the modal never steals focus from a torn-off tab;
    /// duplicate prompts across concurrent windows are coordinated by `RecoveryStore`'s prompt
    /// lock, so new windows still discover fresh crash leftovers from later secondary crashes.
    fn offer_recovery_on_startup(&self) -> bool {
        should_offer_recovery_on_startup(self.handoff.is_some(), self.relaunch_primary || self.relaunch_secondary || self.restart_files.is_some())
    }
}

fn should_offer_recovery_on_startup(is_handoff: bool, is_restart: bool) -> bool {
    is_restart || !is_handoff
}

/// Decode `png` as a [`winit::window::Icon`] for the Windows taskbar and Alt+Tab (`ICON_BIG`).
#[cfg(target_os = "windows")]
fn taskbar_icon(png: &[u8]) -> Option<winit::window::Icon> {
    let icon = match eframe::icon_data::from_png_bytes(png) {
        Ok(icon) => icon,
        Err(e) => {
            log::warn!("taskbar icon: {e}");
            return None;
        }
    };
    match winit::window::Icon::from_rgba(icon.rgba, icon.width, icon.height) {
        Ok(icon) => Some(icon),
        Err(e) => {
            log::warn!("taskbar icon: {e}");
            None
        }
    }
}

/// Install the decoded [`winit::window::Icon`] from `png` via `set` when decoding succeeds.
#[cfg(target_os = "windows")]
fn install_taskbar_icon(png: &[u8], set: impl FnOnce(winit::window::Icon)) {
    if let Some(icon) = taskbar_icon(png) {
        set(icon);
    }
}

/// Install both window icons before the first frame. eframe's icon setter is disabled in
/// `native_options`, so it cannot replace the full-resolution taskbar/Alt+Tab icon (#3818).
#[cfg(target_os = "windows")]
fn set_taskbar_icon(window: &winit::window::Window) {
    use winit::platform::windows::{IconExtWindows as _, WindowExtWindows as _};
    install_taskbar_icon(APP_ICON_PNG, |icon| window.set_taskbar_icon(Some(icon)));
    // The title bar's icon: the small image drawn for this scale in the exe's own icon (build.rs).
    let side = (16.0 * window.scale_factor()).round().clamp(16.0, 256.0) as u32;
    match winit::window::Icon::from_resource(1, Some(winit::dpi::PhysicalSize::new(side, side))) {
        Ok(icon) => window.set_window_icon(Some(icon)),
        Err(e) => log::warn!("window icon: {e}"),
    }
}

/// Restore persisted settings (falling back to a direct read of `app.ron` when eframe storage is
/// isolated), apply any `--javascript=on|off` override, and wire read-only promotion / atomic
/// settings saving as needed.
fn configure_startup_settings(
    app: &mut PdfCraftApp,
    storage: Option<&dyn eframe::Storage>,
    read_only_settings: bool,
    window_pos: Option<egui::Pos2>,
    javascript: Option<bool>,
    software: bool,
    settings_owner: std::sync::Arc<std::sync::Mutex<Option<SettingsOwnerLock>>>,
) {
    let mut unreadable_settings = false;
    let stored_json = storage.and_then(|s| s.get_string("pdfcraft").or_else(|| s.get_string(LEGACY_STORAGE_KEY))).or_else(|| {
        if !(read_only_settings || window_pos.is_some()) {
            return None;
        }
        match saved_app_json() {
            SavedAppJson::Found(json) => Some(json),
            SavedAppJson::Missing => None,
            SavedAppJson::Unreadable => {
                unreadable_settings = true;
                None
            }
        }
    });
    if let Some(json) = stored_json {
        app.restore(&json);
    } else if unreadable_settings && javascript.is_none() {
        // `app.ron` exists on disk but could not be parsed (e.g. corrupt or truncated); fail
        // closed on JavaScript so XFA opening scripts do not run when the saved choice may be off.
        log::warn!("settings file could not be read on startup; keeping JavaScript disabled for safety");
        app.session.set_javascript(false);
    }
    // Apply any explicit `--javascript=on|off` forwarded from a parent window before any
    // startup document (including XFA forms) opens, and retain it across settings promotion.
    app.javascript_override = javascript;
    if let Some(js) = javascript {
        app.session.set_javascript(js);
    }
    app.read_only_settings = read_only_settings;
    if read_only_settings && let Some(dir) = settings_dir() {
        let owner_slot = std::sync::Arc::clone(&settings_owner);
        app.settings_promoter = Some(std::sync::Arc::new(move || {
            let Ok(Some(lock)) = try_claim_settings_owner(&dir) else { return None };
            *owner_slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(lock);
            let app_ron = dir.join("app.ron");
            let saved_json = match saved_app_json_from(&app_ron) {
                SavedAppJson::Found(json) => Some(json),
                SavedAppJson::Missing | SavedAppJson::Unreadable => None,
            };
            let writer: pdfcraft_ui_egui::SettingsWriter =
                std::sync::Arc::new(move |json| write_app_json(&app_ron, json).map_err(|e| format!("{}: {e}", app_ron.display())));
            Some(pdfcraft_ui_egui::PromotedSettings { saved_json, writer })
        }));
    }
    if !software {
        if !read_only_settings
            && window_pos.is_some()
            && let Some(app_ron) = settings_dir().map(|d| d.join("app.ron"))
        {
            app.settings_writer =
                Some(std::sync::Arc::new(move |json| write_app_json(&app_ron, json).map_err(|e| format!("{}: {e}", app_ron.display()))));
        }
        app.initial_window_pos = window_pos;
    }
}

/// Wire Windows/Linux window setup: explicit `--window-pos` placement in unified physical desktop
/// pixels on mixed-DPI monitors, live destination-monitor scale lookup for cross-DPI tab tear-off,
/// plus Windows taskbar icon and animation preference.
#[cfg(not(target_os = "macos"))]
fn configure_platform_window(
    app: &mut PdfCraftApp,
    cc: &eframe::CreationContext<'_>,
    #[cfg(target_os = "windows")] soft_window: &std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<winit::window::Window>>>>,
    window_pos: Option<egui::Pos2>,
    window_pos_physical: bool,
    software: bool,
) {
    if let Some(window) = cc.winit_window() {
        #[cfg(target_os = "windows")]
        set_taskbar_icon(window);
        if !software
            && (cfg!(target_os = "windows") || window_pos_physical)
            && let Some(pos) = window_pos
        {
            let monitors: Vec<startup::MonitorInfo> = window
                .available_monitors()
                .map(|m| {
                    let origin = m.position();
                    let size = m.size();
                    startup::MonitorInfo {
                        origin_px: (origin.x, origin.y),
                        size_px: (size.width, size.height),
                        scale: f64::from(cc.egui_ctx.zoom_factor()) * m.scale_factor(),
                    }
                })
                .collect();
            let clamp_size = if window_pos_physical {
                let outer = window.outer_size();
                let inner = window.inner_size();
                let (resized, fitted_outer) =
                    startup::fit_window_to_monitor(pos, (outer.width, outer.height), (inner.width, inner.height), &monitors);
                if let Some((w, h)) = resized {
                    let _ = window.request_inner_size(winit::dpi::PhysicalSize::new(w, h));
                }
                fitted_outer
            } else {
                // Keep the original 64 pt edge margin for explicit `--window-pos` launches.
                (0, 0)
            };
            let (_, phys) = startup::place_on_monitors(pos, clamp_size, &monitors);
            window.set_fullscreen(None);
            window.set_maximized(false);
            let (px, py) = phys.unwrap_or((pos.x.round() as i32, pos.y.round() as i32));
            window.set_outer_position(winit::dpi::PhysicalPosition::new(px, py));
            app.initial_window_pos = None;
        }
    }
    #[cfg(target_os = "windows")]
    let scale_window = cc.winit_window().cloned().or_else(|| soft_window.lock().ok().and_then(|g| g.clone()));
    #[cfg(not(target_os = "windows"))]
    let scale_window = cc.winit_window().cloned();
    if let Some(window) = scale_window {
        app.monitor_at = Some(std::sync::Arc::new(move |pos_px| {
            let monitors: Vec<startup::MonitorInfo> = window
                .available_monitors()
                .map(|m| {
                    let origin = m.position();
                    let size = m.size();
                    startup::MonitorInfo { origin_px: (origin.x, origin.y), size_px: (size.width, size.height), scale: m.scale_factor() }
                })
                .collect();
            startup::destination_monitor_for_point(pos_px, &monitors)
        }));
    }
    #[cfg(target_os = "windows")]
    {
        app.motion.source = Some(motion::source());
    }
}

fn app_creator<'a>(
    launch: Launch,
    started: Rc<Cell<bool>>,
    instance: Option<&'a single_instance::Server>,
    settings_owner: std::sync::Arc<std::sync::Mutex<Option<SettingsOwnerLock>>>,
    #[cfg(target_os = "macos")] apple_events: &'a apple_events::AppleEvents,
) -> eframe::AppCreator<'a> {
    let secondary_window = launch.secondary_window();
    let offer_recovery = launch.offer_recovery_on_startup();
    let Launch {
        files,
        options,
        control_file,
        restart_files,
        create_images,
        combine,
        print,
        save_fixed,
        new_window: _,
        relaunch_primary: _,
        relaunch_secondary: _,
        read_only_settings,
        settings_lock_error,
        window_pos,
        #[cfg(not(target_os = "macos"))]
        window_pos_physical,
        #[cfg(target_os = "macos")]
            window_pos_physical: _,
        open_ack,
        handoff,
        javascript,
        integrated,
        two_paged,
        reduced_effects,
        dithering,
        max_fps,
        remote,
        render_threads,
        zoom_stretch,
        diagnostics,
        software,
        #[cfg(target_os = "windows")]
        soft_window,
    } = launch;
    Box::new(move |cc| {
        started.set(true);
        // A software launch whose painter didn't start runs on wgpu, with this same creator.
        let software = software.filter(|_| cc.wgpu_render_state.is_none());
        // Klassisch unless the saved settings choose Modern (`PdfCraftApp::installed`).
        let mut app = PdfCraftApp::installed();
        // First start (or settings from before Units existed): the region's unit.
        app.units = pdfcraft_ui_egui::units::Unit::system();
        // `--reduced_effects` (an option, applied below) overrides the environment.
        app.effects.mode = reduced_effects;
        app.effects.render_threads = render_threads;
        app.effects.zoom_stretch = zoom_stretch;
        if let Some(process_started) = diagnostics {
            app.perf.enable(Some(process_started));
        }
        // The system's reopen-windows choice (macOS) starts the preference; a saved choice replaces it.
        app.reopen_last_session = reopen::system_default();
        configure_startup_settings(&mut app, cc.storage, read_only_settings, window_pos, javascript, software.is_some(), settings_owner);
        if let Some(err) = settings_lock_error {
            app.notify_fmt("Settings couldn't be locked ({e}); preferences are read-only in this window.", &[("e", &err)]);
        }
        app.window_state = pdfcraft_ui_egui::window_state::WindowState::started_with(cc.storage);
        app.integrated_titlebar = integrated;
        // Windows' Animation effects setting, which Preferences ▸ Animation effects follows unless
        // it is set to On or Off.
        #[cfg(not(target_os = "macos"))]
        configure_platform_window(
            &mut app,
            cc,
            #[cfg(target_os = "windows")]
            &soft_window,
            window_pos,
            window_pos_physical,
            software.is_some(),
        );
        app.printer_source = Some(pdfcraft_ui_egui::system_printers());
        app.two_sided_source = Some(pdfcraft_ui_egui::system_two_sided());
        app.new_window_launcher = Some(pdfcraft_ui_egui::new_window::system_launcher());
        app.os_key_store_ids = cfg!(any(target_os = "macos", target_os = "windows"));
        #[cfg(target_os = "macos")]
        {
            app.os_events = Some(apple_events.connect(&cc.egui_ctx));
            // The native menu bar. Its Quit (⌘Q) closes the window rather than ending the process as
            // winit's does (#1136), so `guard_quit` asks about unsaved changes, as for the close
            // button.
            if !app.install_native_menu(&cc.egui_ctx) {
                log::warn!("couldn't install the macOS menu bar; the menus stay in the window");
            }
        }
        if let Some(server) = instance {
            app.os_events = Some(server.connect(&cc.egui_ctx));
        }
        if let Some(file) = &control_file {
            let client = app.attach_control(&cc.egui_ctx);
            open_control_channel(file, pdfcraft_ui_egui::control::serve(client))?;
        }
        // Autosave unsaved changes; offer to recover documents a crashed session left behind
        // in primary launches (secondary `--new-window` / `--handoff` windows claim their own
        // lock and sweep stale files without raising a duplicate Recovery dialog).
        if let Some(dir) = pdfcraft_ui_egui::RecoveryStore::default_dir() {
            let store = pdfcraft_ui_egui::RecoveryStore::new(dir);
            if let Some(ack) = open_ack {
                app.set_open_ack(store.clone(), ack);
            }
            app.enable_recovery_with_prompt(store, offer_recovery);
        }
        if let Some(state) = &cc.wgpu_render_state {
            let adapter = state.adapter.get_info();
            let max_texture_dimension_2d = state.device.limits().max_texture_dimension_2d;
            let renderer = format!(
                "renderer: wgpu; adapter: {} ({:?}, {:?}); driver: {} {}; surface: {:?}; max_texture_dimension_2d: {max_texture_dimension_2d}",
                adapter.name, adapter.device_type, adapter.backend, adapter.driver, adapter.driver_info, state.target_format
            );
            log::info!("{renderer}");
            log::info!(target: pdfcraft_ui_egui::perf::TARGET, "{renderer}");
            app.effects.renderer = Some(effects::Renderer::Wgpu);
            app.effects.frame_cap = frame_cap(effective_max_fps(false, remote, max_fps));
            adapter_found(&mut app, adapter.device_type);
            log_effects(&app, dithering);
        } else if let Some(renderer) = software {
            log::info!("{renderer}");
            log::info!(target: pdfcraft_ui_egui::perf::TARGET, "{renderer}");
            app.effects.frame_cap = frame_cap(effective_max_fps(true, remote, max_fps));
            cpu_painter_started(&mut app);
            // The painter doesn't dither.
            log_effects(&app, false);
        } else {
            app.effects.renderer = Some(effects::Renderer::OpenGl);
            app.effects.frame_cap = frame_cap(effective_max_fps(false, remote, max_fps));
            log::info!("renderer: OpenGL (glow)");
            log::info!(target: pdfcraft_ui_egui::perf::TARGET, "renderer: OpenGL (glow)");
            log_effects(&app, dithering);
        }
        // A portable marker whose data folder can't be written (#157): say where settings went.
        if let Some(w) = &pdfcraft_ui_egui::portable::current().unwritable {
            app.notify_fmt(
                "Portable mode is off: {folder} can't be written ({error}). Settings are kept in your user folder instead.",
                &[("folder", &w.folder.display().to_string()), ("error", &w.error)],
            );
        }
        let defer_layout = two_paged && (!files.is_empty() || handoff.is_some()) && !create_images;
        // A deliberate `--new-window` (or `--handoff`) starts clean rather than duplicating every
        // tab from the previous session (a wgpu restart still uses `--restart-files`).
        let reopen_session = !secondary_window && handoff.is_none();
        if !reopen_session {
            app.preserve_last_session = true;
        }
        // The saved documents a restart on wgpu left to open (`relaunch_command`): opened as
        // files named on the command line are, before them.
        let restarted = restart_files.map(|list| app.take_restart_files(&list)).unwrap_or_default();
        if let Some(handoff_name) = handoff {
            startup::open_files(&mut app, &restarted, two_paged);
            startup::open_handoff_with_options(&mut app, &cc.egui_ctx, &handoff_name, two_paged, &options, defer_layout);
        } else if create_images {
            startup::open_files(&mut app, &restarted, false);
            if let Err(e) = app.begin_image_import_paths(&files) {
                app.notify(e);
            }
            startup::apply_options(&mut app, &options, defer_layout);
        } else if combine {
            if reopen_session {
                app.reopen_last_files(&restarted);
            }
            startup::open_files(&mut app, &restarted, false);
            app.combine_paths(&files);
            startup::apply_options(&mut app, &options, defer_layout);
        } else {
            // With the preference on, last session's files come back first; files named on
            // the command line open after them, in front (#442).
            let skip: Vec<String> = restarted.iter().chain(files.iter()).cloned().collect();
            if reopen_session {
                app.reopen_last_files(&skip);
            }
            startup::open_files(&mut app, &restarted, two_paged);
            let then = if print {
                Some("print.dialog")
            } else if save_fixed {
                Some("file.save_fixed")
            } else {
                None
            };
            startup::open_files_with_options(&mut app, &cc.egui_ctx, &files, two_paged, then, &options, defer_layout);
        }
        // If `--open-ack` was passed without a target file that claimed it, settle it as failed
        // immediately instead of making the parent wait until timeout.
        if app.startup_open_ack_pending() {
            app.fail_unfinished_open_acks();
        }
        Ok(Box::new(app))
    })
}

/// What the app does about the adapter wgpu draws on: announce a software rasterizer, and reduce
/// effects while one draws (`pdfcraft_ui_egui::effects`).
fn adapter_found(app: &mut PdfCraftApp, device_type: eframe::wgpu::DeviceType) {
    notify_software_renderer(app, device_type);
    app.effects.set_software_renderer(device_type == eframe::wgpu::DeviceType::Cpu);
}

/// What the app does when the CPU painter draws the window: reduced effects, without the notice
/// about a slow adapter (drawing on the CPU was chosen), and nothing saved that would make a later
/// start on a graphics processor begin reduced.
fn cpu_painter_started(app: &mut PdfCraftApp) {
    app.effects.renderer = Some(effects::Renderer::Software);
    app.effects.use_cpu_painter();
}

/// Say in the log whether effects are reduced and why, so a report shows it.
fn log_effects(app: &PdfCraftApp, dithering: bool) {
    // The limit as documents opened from now on get it; the app sets it again every pass.
    pdfcraft_engine::set_render_thread_limit(app.effects.render_thread_limit(effects::processors()));
    let effects = effects_line(app, dithering, pdfcraft_engine::render_thread_count());
    log::info!("{effects}");
    log::info!(target: pdfcraft_ui_egui::perf::TARGET, "{effects}");
}

/// The log line about effects, with `threads` drawing page pictures.
fn effects_line(app: &PdfCraftApp, dithering: bool, threads: usize) -> String {
    let cpu_painter = app.effects.renderer == Some(effects::Renderer::Software);
    let why = match app.effects.mode {
        effects::ReducedEffects::On => "PDFCRAFT_REDUCED_EFFECTS=1",
        effects::ReducedEffects::Off => "PDFCRAFT_REDUCED_EFFECTS=0",
        effects::ReducedEffects::Auto if cpu_painter && app.effects.reduced() => "CPU painter",
        effects::ReducedEffects::Auto if app.effects.reduced() => "software renderer",
        effects::ReducedEffects::Auto => "graphics processor",
    };
    let cap = match app.effects.max_fps() {
        Some(fps) => format!("max {fps} fps"),
        None => "no frame cap".to_string(),
    };
    let state = if app.effects.reduced() { "on" } else { "off" };
    // The CPU painter tracks what changed itself; with wgpu, egui decides whether partial repaint
    // applies, and warns when it can't.
    let repaint = if cpu_painter {
        "own damage tracking"
    } else if app.effects.reduced() && app.effects.software_renderer().is_some() {
        "partial repaint requested"
    } else {
        "partial repaint off"
    };
    format!("reduced effects: {state} ({why}), {cap}, dithering {}, {repaint}, {threads} page render threads", if dithering { "on" } else { "off" })
}

/// Tell the user when wgpu draws on the processor (WARP on Windows, llvmpipe on Linux) rather than
/// a GPU, which makes everything slower. egui-wgpu only logs it, so the reporter of #519 had to find
/// it in pdfcraft.log. The OpenGL fallback isn't covered: glow only reports its renderer through
/// `unsafe` calls.
fn notify_software_renderer(app: &mut PdfCraftApp, device_type: eframe::wgpu::DeviceType) {
    if device_type == eframe::wgpu::DeviceType::Cpu {
        app.notify_tr("PdfCraft is drawing without a graphics processor, so it may be slow. Updating the graphics driver may help.");
    }
}

/// Publish a started control channel in `file`.
///
/// A failure stops the app. `--control` was asked for, so carrying on without it would leave a
/// script driving nothing, and the file that couldn't be replaced may be another user's, planted
/// at a shared path such as `/tmp/pc.json` to receive the commands. This runs before any document
/// opens, so nothing is lost.
fn open_control_channel(file: &str, endpoint: std::io::Result<pdfcraft_ui_egui::control::Endpoint>) -> Result<(), String> {
    match endpoint.and_then(|ep| write_control_file(file, ep.port, &ep.token).map(|()| ep.port)) {
        // Never the token (app-agents.md rule 14): it stays in the owner-only file.
        Ok(port) => {
            log::info!("UI control channel on 127.0.0.1:{port} (connection details in {file})");
            Ok(())
        }
        Err(e) => {
            // cmd.exe doesn't expand `~` (#3922).
            let example = if cfg!(windows) { r"%USERPROFILE%\.pdfcraft-control.json" } else { "~/.pdfcraft-control.json" };
            let message = format!("--control {file}: {e}. Use a control file in a folder only you can write, such as {example}");
            log::error!("{message}");
            Err(message)
        }
    }
}

/// Write the control endpoint so that only the current user can read the token.
///
/// The JSON goes to a new file, created fresh and owner-only, which then replaces `path`. On Unix
/// the file sits next to `path` with mode 0600. On Windows it sits in a new folder next to `path`
/// whose access list, of this user and SYSTEM only, it inherits when it is created, so no other
/// account can open it at any time (#3922; review on #3956). Opening `path` itself would follow a
/// link planted there and truncate whatever it points at; a rename replaces the link and leaves
/// its target alone. A reader polling for the file also never sees it half-written.
fn write_control_file(path: &str, port: u16, token: &str) -> std::io::Result<()> {
    use std::io::ErrorKind;
    let json = serde_json::json!({ "port": port, "token": token, "pid": std::process::id() }).to_string();
    let path = std::path::Path::new(path);
    let name = path.file_name().ok_or_else(|| std::io::Error::new(ErrorKind::InvalidInput, "not a file name"))?;
    // Windows: the user's SID, read once for the private folder and for the file in it, since each
    // lookup starts `whoami` (review on #3956).
    #[cfg(windows)]
    let me = pdfcraft_platform::owner_only::current_user_sid()?;
    #[cfg(windows)]
    let restrict = |file: &std::path::Path| pdfcraft_platform::owner_only::restrict_to_owner(file, &me);
    #[cfg(not(windows))]
    let restrict = |_: &std::path::Path| Ok::<(), std::io::Error>(());
    // Unpredictable suffixes, so the name can't be planted in advance. `RandomState` is keyed from
    // the operating system's random source.
    let random = std::hash::RandomState::new();
    for i in 0..16u32 {
        let mut staged = std::ffi::OsString::from(".");
        staged.push(name);
        staged.push(format!(".{:016x}.tmp", std::hash::BuildHasher::hash_one(&random, i)));
        let staged = path.with_file_name(staged);
        // Windows: a file created next to `path` would inherit that folder's access list, which may
        // let other users read it, and restricting it afterwards leaves a window in which one of
        // them opens a handle; Windows checks access only when a handle is opened, so a later
        // change of the list doesn't revoke it. The file is created in a private folder instead,
        // and that folder is removed once the file has left it.
        #[cfg(windows)]
        let (staging, staged) = {
            match pdfcraft_platform::owner_only::create_private_dir(&staged, &me) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                // As for a file below: something at the name we may not open still takes it.
                Err(e) if e.kind() == ErrorKind::PermissionDenied && staged.symlink_metadata().is_ok() => continue,
                Err(e) => return Err(e),
            }
            let file = staged.join(name);
            (staged, file)
        };
        let done = stage_control_file(&staged, path, &json, &restrict);
        #[cfg(windows)]
        let _ = std::fs::remove_dir(&staging);
        match done {
            Some(done) => return done,
            None => continue,
        }
    }
    Err(std::io::Error::new(ErrorKind::AlreadyExists, "no free name for the control file's temporary copy"))
}

/// Create `staged` fresh and owner-only, `restrict` it, write `json` to it and rename it to `path`.
/// `None` when something already has the name, so the caller tries another. On any other failure
/// the new file is removed and nothing is left at `path`'s side.
fn stage_control_file(
    staged: &std::path::Path,
    path: &std::path::Path,
    json: &str,
    restrict: &dyn Fn(&std::path::Path) -> std::io::Result<()>,
) -> Option<std::io::Result<()>> {
    use std::io::{ErrorKind, Write};
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = match opts.open(staged) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => return None,
        // Windows refuses `create_new` on a folder with "access denied"; the name is taken all
        // the same. A folder we can't write to, with nothing at the name, still fails here.
        Err(e) if e.kind() == ErrorKind::PermissionDenied && staged.symlink_metadata().is_ok() => return None,
        Err(e) => return Some(Err(e)),
    };
    // Windows: the file inherited the private folder's list. It also gets a list of its own, so it
    // stays private wherever the rename puts it, and that is checked before the token is written;
    // nothing is written if that fails (#3922). Unix has mode 0600 above, and `restrict` does nothing.
    if let Err(e) = restrict(staged) {
        drop(file);
        let _ = std::fs::remove_file(staged);
        return Some(Err(e));
    }
    // The block closes the file before it is renamed.
    let written = {
        let mut file = file;
        file.write_all(json.as_bytes())
    };
    let done = written.and_then(|()| std::fs::rename(staged, path));
    if done.is_err() {
        let _ = std::fs::remove_file(staged);
    }
    Some(done)
}

/// How wgpu finds a GPU. Each choice yields to its wgpu environment variable.
///
/// - Draw on the integrated GPU unless `WGPU_POWER_PREF` says otherwise. A PDF viewer has no use
///   for a discrete GPU, and on hybrid-graphics laptops (NVIDIA Optimus) the discrete one can lose
///   or corrupt its memory across suspend and screen lock, leaving the window illegible (issue #8).
///   It also saves battery. Machines with one GPU are unaffected.
/// - Draw on a GPU that a monitor is plugged into. Drawing on another one means every frame is
///   handed to the GPU that drives the display, and that path fails: on a desktop whose monitors
///   all hang off the discrete GPU, the integrated one leaves the window black under Wayland
///   compositors on NVIDIA, and on Windows an AMD Ryzen integrated GPU takes the display driver
///   down with it, blacking out every monitor for minutes (issue #378). When several GPUs drive a
///   display, the one driving the display the user most likely looks at wins: a built-in panel on
///   Linux (a hybrid laptop, issue #8), the primary display on Windows. Without either (a Linux
///   desktop with a monitor on each GPU, issue #445) the discrete one wins, as the integrated one
///   may fail to present there. Where the system doesn't say which GPU drives a display (macOS,
///   containers, remote sessions) the power preference alone decides.
/// - On Windows, use Direct3D 12, falling back to OpenGL, and never load Vulkan drivers unless
///   `WGPU_BACKEND` asks for them. Creating a Vulkan instance loads every installed Vulkan driver
///   into the process, and a faulty one (an Intel driver in issue #37) crashed PdfCraft before
///   its window appeared. D3D12 is the native, best-supported backend there.
/// - On Windows, Direct3D 12 presents through a DirectComposition visual rather than a swap chain
///   on the window itself, unless `WGPU_DX12_PRESENTATION_SYSTEM` says otherwise. While the window
///   is being resized, Windows stretched the window's swap chain, still at the old size, to the
///   new one, so the text shimmered and the left panel's width bounced for as long as the drag
///   lasted (issue #2738). A visual's last frame is shown at its own size instead.
fn configure_gpu(native: &mut eframe::NativeOptions) {
    let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut native.wgpu_options.wgpu_setup else { return };
    // Nothing draws or dispatches indirectly, so wgpu's check of indirect arguments only costs a
    // compute shader when the device is created, one that Metal can't compile on an Intel Iris
    // Pro: the device is lost and the window falls back to OpenGL. `WGPU_VALIDATION_INDIRECT_CALL=1`
    // turns the check back on.
    setup.instance_descriptor.flags = setup.instance_descriptor.flags.difference(eframe::wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL).with_env();
    // egui-wgpu requests only 8192 pixels even when the adapter can render larger surfaces.
    // A restored 3440-point window at 250% DPI requests 8600 pixels and otherwise panics in
    // Surface::configure before the app starts. Keep the renderer's other compatible requirements,
    // but enable the adapter's actual 2D texture extent (also for smaller/downlevel adapters).
    let device_descriptor = std::sync::Arc::clone(&setup.device_descriptor);
    setup.device_descriptor = std::sync::Arc::new(move |adapter| {
        let mut descriptor = device_descriptor(adapter);
        descriptor.required_limits = surface_texture_limits(descriptor.required_limits, &adapter.limits());
        descriptor
    });
    if std::env::var_os("WGPU_POWER_PREF").is_none() {
        setup.power_preference = eframe::wgpu::PowerPreference::LowPower;
        let displays = display_gpus();
        if !displays.is_empty() {
            setup.native_adapter_selector = Some(std::sync::Arc::new(move |adapters, surface| {
                let usable: Vec<&eframe::wgpu::Adapter> = adapters.iter().filter(|a| surface.is_none_or(|s| a.is_surface_supported(s))).collect();
                let infos: Vec<(u32, u32, eframe::wgpu::DeviceType)> = usable
                    .iter()
                    .map(|a| {
                        let info = a.get_info();
                        (info.vendor, info.device, info.device_type)
                    })
                    .collect();
                let picked = pick_adapter(&infos, &displays).and_then(|i| usable.get(i)).map(|a| (*a).clone());
                match &picked {
                    // Which GPU draws is the first question when a window stays black (#8, #378, #445).
                    Some(a) => {
                        let info = a.get_info();
                        log::info!("drawing on {} ({:?}, {:?})", info.name, info.device_type, info.backend);
                    }
                    None => log::warn!("no GPU can draw to this window; {} were considered", usable.len()),
                }
                picked.ok_or_else(|| "no GPU can draw to this window".to_string())
            }));
        }
    }
    if cfg!(target_os = "windows") && std::env::var_os("WGPU_BACKEND").is_none() {
        setup.instance_descriptor.backends = eframe::wgpu::Backends::DX12 | eframe::wgpu::Backends::GL;
    }
    if cfg!(target_os = "windows") {
        setup.instance_descriptor.backend_options.dx12.presentation_system = dx12_presentation(eframe::wgpu::Dx12SwapchainKind::from_env());
    }
}

/// How Direct3D 12 presents on Windows: through a DirectComposition visual (issue #2738), unless
/// `WGPU_DX12_PRESENTATION_SYSTEM` asked for something else (`asked`).
fn dx12_presentation(asked: Option<eframe::wgpu::Dx12SwapchainKind>) -> eframe::wgpu::Dx12SwapchainKind {
    asked.unwrap_or(eframe::wgpu::Dx12SwapchainKind::DxgiFromVisual)
}

/// Surface textures must fit the device's enabled limits, not just the physical GPU's limits.
/// Clamp egui-wgpu's backend-specific requirements before enabling the adapter's full 2D extent.
fn surface_texture_limits(mut required: eframe::wgpu::Limits, supported: &eframe::wgpu::Limits) -> eframe::wgpu::Limits {
    required = required.or_worse_values_from(supported);
    required.max_texture_dimension_2d = supported.max_texture_dimension_2d;
    required
}

/// A GPU with a connected monitor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DisplayGpu {
    /// PCI `(vendor, device)` ids.
    pci: (u32, u32),
    /// Whether it drives the display the user most likely looks at: on Linux a built-in panel
    /// (`eDP`, `LVDS` or `DSI`), on Windows the primary display.
    primary: bool,
}

/// The GPUs with a connected monitor, as far as the system says: Linux reads the DRM connectors
/// in sysfs, Windows asks for the display devices attached to the desktop. Empty elsewhere.
fn display_gpus() -> Vec<DisplayGpu> {
    #[cfg(target_os = "windows")]
    {
        windows_display_gpus()
    }
    #[cfg(unix)]
    {
        Vec::new()
    }
}

/// Records one display of GPU `pci`; a GPU driving several displays is one entry.
#[cfg_attr(unix, allow(dead_code))]
fn add_display_gpu(gpus: &mut Vec<DisplayGpu>, pci: (u32, u32), primary: bool) {
    match gpus.iter_mut().find(|g| g.pci == pci) {
        Some(gpu) => gpu.primary |= primary,
        None => gpus.push(DisplayGpu { pci, primary }),
    }
}

/// The GPUs driving a display attached to the desktop, from `EnumDisplayDevices`. Each entry it
/// lists is one display device of an adapter (`\\.\DISPLAY1`, "NVIDIA GeForce RTX 3090"), with the
/// adapter's PCI ids in its device id (`PCI\VEN_10DE&DEV_2204&SUBSYS_40421458&REV_A1`); a GPU with
/// no monitor lists its devices as not attached. Issue #378: a Ryzen desktop with the monitors on
/// an NVIDIA card, where the integrated GPU would otherwise be chosen.
#[cfg(target_os = "windows")]
fn windows_display_gpus() -> Vec<DisplayGpu> {
    use winsafe::co::DISPLAY_DEVICE as Flags;
    let mut gpus: Vec<DisplayGpu> = Vec::new();
    // A machine has a handful of display devices; the cap only bounds a runaway enumeration.
    for device in winsafe::EnumDisplayDevices(None, None).take(256) {
        let device = match device {
            Ok(d) => d,
            // The enumeration ends with "no more items" or, from a driver, with any error.
            Err(e) => {
                log::debug!("display devices: {e}");
                break;
            }
        };
        if !device.StateFlags.has(Flags::ATTACHED_TO_DESKTOP) {
            continue;
        }
        let Some(pci) = pci_ids(&device.DeviceID()) else { continue };
        add_display_gpu(&mut gpus, pci, device.StateFlags.has(Flags::PRIMARY_DEVICE));
    }
    gpus
}

/// The PCI `(vendor, device)` ids in a Windows device id such as
/// `PCI\VEN_10DE&DEV_2204&SUBSYS_40421458&REV_A1`; `None` for any other kind of device.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn pci_ids(device_id: &str) -> Option<(u32, u32)> {
    let field = |key: &str| {
        device_id.split(['\\', '&']).find_map(|part| {
            let (name, hex) = part.split_at_checked(key.len())?;
            if name.eq_ignore_ascii_case(key) { u32::from_str_radix(hex, 16).ok() } else { None }
        })
    };
    Some((field("VEN_")?, field("DEV_")?))
}

/// Index of the adapter to draw with: one that drives a display first. Among several of those, the one driving the
/// primary display (a hybrid laptop's panel, #8; the primary display on Windows, #378), or else,
/// with no primary display known (a Linux desktop with a monitor on each GPU, #445), the discrete
/// one. Otherwise the most frugal kind: integrated, discrete, other, virtual, software.
fn pick_adapter(adapters: &[(u32, u32, eframe::wgpu::DeviceType)], displays: &[DisplayGpu]) -> Option<usize> {
    use eframe::wgpu::DeviceType;
    let display = |pci: (u32, u32)| displays.iter().find(|g| g.pci == pci);
    let multi_gpu_desktop = displays.len() > 1 && !displays.iter().any(|g| g.primary);
    adapters
        .iter()
        .enumerate()
        .min_by_key(|(_, (vendor, device, kind))| {
            let shown = display((*vendor, *device));
            let drives_display = shown.is_some();
            let drives_primary = shown.is_some_and(|g| g.primary);
            let rank = match kind {
                // On a desktop with monitors on both, the integrated GPU can accept the window and
                // still fail to present to it (#445).
                DeviceType::DiscreteGpu if drives_display && multi_gpu_desktop => 0,
                DeviceType::IntegratedGpu => 1,
                DeviceType::DiscreteGpu => 2,
                DeviceType::Other => 3,
                DeviceType::VirtualGpu => 4,
                DeviceType::Cpu => 5,
            };
            (!drives_display, !drives_primary, rank)
        })
        .map(|(i, _)| i)
}

#[cfg(test)]
mod tests;
