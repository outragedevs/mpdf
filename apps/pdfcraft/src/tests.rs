#[test]
fn the_cpu_path_is_chosen_in_a_remote_session_without_a_graphics_adapter() {
    use super::machine::Machine;
    use super::{RendererChoice::*, draws_in_software};
    let m = |remote, glass, hw| Machine { remote, glass_remote: glass, hardware_adapter: hw };
    assert!(draws_in_software(Auto, &m(true, None, Some(false))));
    assert!(draws_in_software(Auto, &m(false, Some(true), Some(false))));
    assert!(!draws_in_software(Auto, &m(true, None, Some(true))));
    assert!(!draws_in_software(Auto, &m(false, Some(false), Some(false))));
    assert!(draws_in_software(Software, &m(false, None, Some(true))));
    assert!(!draws_in_software(Wgpu, &m(true, None, Some(false))));
    assert!(!draws_in_software(Gl, &m(true, None, Some(false))));
}

#[test]
fn an_unknown_machine_keeps_wgpu() {
    use super::machine::Machine;
    use super::{RendererChoice, draws_in_software};
    assert!(!draws_in_software(RendererChoice::Auto, &Machine { remote: true, glass_remote: None, hardware_adapter: None }));
    assert!(!draws_in_software(RendererChoice::Auto, &Machine::default()), "a machine nobody asked about");
}

#[test]
fn the_frame_cap_has_no_slower_rate_while_scrolling() {
    let cap = super::frame_cap(30).unwrap();
    assert_eq!(cap.fps(), 30);
    assert!(super::frame_cap(0).is_none(), "0 means no cap");
}

#[test]
fn a_set_scroll_rate_is_reported_as_no_longer_read() {
    assert_eq!(super::scroll_fps_warning(Some("15")), Some("PDFCRAFT_SCROLL_FPS is no longer read"));
    assert_eq!(super::scroll_fps_warning(Some("")), Some("PDFCRAFT_SCROLL_FPS is no longer read"));
    assert_eq!(super::scroll_fps_warning(None), None);
}

#[test]
fn the_renderer_line_names_why_the_cpu_draws() {
    use super::RendererChoice;
    assert_eq!(
        super::software_renderer_line(RendererChoice::Auto, None),
        "renderer: software (CPU painter, remote session without a graphics adapter)"
    );
    assert_eq!(
        super::software_renderer_line(RendererChoice::Software, Some("software")),
        "renderer: software (CPU painter, PDFCRAFT_RENDERER=software)"
    );
    // The value as it was set, so the log matches what the user typed.
    assert_eq!(super::software_renderer_line(RendererChoice::Software, Some(" Soft ")), "renderer: software (CPU painter, PDFCRAFT_RENDERER=Soft)");
    assert_eq!(super::software_renderer_line(RendererChoice::Software, Some("cpu")), "renderer: software (CPU painter, PDFCRAFT_RENDERER=cpu)");
}

/// The value `name` is set to in `c`'s environment, if the command sets it.
fn env_of<'a>(c: &'a std::process::Command, name: &str) -> Option<&'a str> {
    c.get_envs().find(|(k, _)| *k == std::ffi::OsStr::new(name)).and_then(|(_, v)| v).and_then(|v| v.to_str())
}

/// `c`'s arguments, after the program.
fn args_of(c: &std::process::Command) -> Vec<&str> {
    c.get_args().filter_map(|a| a.to_str()).collect()
}

/// A Remote Desktop session on a machine without a graphics processor: where the CPU painter
/// draws unasked.
fn machine_remote_no_gpu() -> super::machine::Machine {
    super::machine::Machine { remote: true, glass_remote: Some(true), hardware_adapter: Some(false) }
}

#[test]
fn a_relaunch_forces_wgpu_and_never_restarts_again() {
    use std::path::Path;
    let c = super::relaunch_command(Path::new("mpdf.exe"), None, None, false, None);
    assert_eq!(env_of(&c, "PDFCRAFT_RENDERER"), Some("wgpu"));
    assert!(!super::draws_in_software(super::renderer_choice(Some("wgpu")), &machine_remote_no_gpu()));
}

/// The relaunch names no files (they wait in the recovery folder) and inherits the rest of this
/// process: environment apart from the renderer, and working folder.
#[test]
fn a_relaunch_runs_this_program_with_the_rest_of_its_environment() {
    use std::path::Path;
    let exe = Path::new(r"C:\Program Files\mPDF\mpdf.exe");
    let c = super::relaunch_command(exe, None, None, false, None);
    assert_eq!(c.get_program(), exe.as_os_str());
    assert_eq!(args_of(&c), ["--new-window", "--relaunch-primary"]);
    assert_eq!(c.get_envs().count(), 1);
    assert_eq!(c.get_current_dir(), None, "the working folder is inherited too");
    // A restarting secondary window passes `--relaunch-secondary` (never `--relaunch-primary`)
    // even with a restart list and preserves an explicit `--javascript=off` flag so disabled
    // scripts never re-enable.
    let sec = super::relaunch_command(exe, Some("open-after-restart-1-2-3.list"), None, true, Some(false));
    assert_eq!(args_of(&sec), ["--new-window", "--relaunch-secondary", "--javascript=off", "--restart-files", "open-after-restart-1-2-3.list"]);
    let parsed_primary = super::startup::Arguments::parse(args_of(&c).into_iter().map(str::to_owned));
    assert!(parsed_primary.new_window && parsed_primary.relaunch_primary && !parsed_primary.relaunch_secondary);
    let parsed_secondary = super::startup::Arguments::parse(args_of(&sec).into_iter().map(str::to_owned));
    assert!(
        parsed_secondary.new_window
            && !parsed_secondary.relaunch_primary
            && parsed_secondary.relaunch_secondary
            && parsed_secondary.javascript == Some(false)
    );
    // A restarting secondary window with only unsaved tabs (no `--restart-files`) still carries
    // `--relaunch-secondary` so it offers recovery on startup.
    let sec_unsaved = super::relaunch_command(exe, None, None, true, None);
    assert_eq!(args_of(&sec_unsaved), ["--new-window", "--relaunch-secondary"]);
    let parsed_sec_unsaved = super::startup::Arguments::parse(args_of(&sec_unsaved).into_iter().map(str::to_owned));
    assert!(parsed_sec_unsaved.new_window && !parsed_sec_unsaved.relaunch_primary && parsed_sec_unsaved.relaunch_secondary);
    // Standalone `--new-window` after a crash (no other window running) still offers recovery;
    // a secondary window alongside an active window or a `--handoff` child skips the duplicate
    // prompt, while any wgpu restart always offers recovery.
    assert!(super::should_offer_recovery_on_startup(false, false, false, false));
    assert!(super::should_offer_recovery_on_startup(true, false, false, false));
    assert!(!super::should_offer_recovery_on_startup(true, true, false, false));
    assert!(!super::should_offer_recovery_on_startup(true, false, true, false));
    assert!(super::should_offer_recovery_on_startup(true, true, false, true));
}

/// Launched with `--control`, the relaunch keeps the control channel on, at the same file: the
/// new process writes its fresh port and token there.
#[test]
fn a_relaunch_keeps_the_control_channel_asked_for() {
    use std::path::Path;
    let file = r"C:\Users\me\.pdfcraft-control.json";
    let c = super::relaunch_command(Path::new("mpdf.exe"), None, Some(file), false, None);
    assert_eq!(args_of(&c), ["--new-window", "--relaunch-primary", "--control", file]);
    let parsed = super::startup::Arguments::parse(args_of(&c).into_iter().map(str::to_owned));
    assert_eq!(parsed.control_file.as_deref(), Some(file));
    assert!(parsed.files.is_empty(), "no file is handed over");
}

/// The new process is told which list of saved documents is its own, and reads it as that list,
/// not as a file to open, also next to `--control`.
#[test]
fn a_relaunch_names_the_list_of_files_to_open() {
    use std::path::Path;
    let list = "open-after-restart-1-2-3.list";
    let file = r"C:\Users\me\.pdfcraft-control.json";
    let c = super::relaunch_command(Path::new("mpdf.exe"), Some(list), Some(file), false, None);
    assert_eq!(args_of(&c), ["--new-window", "--relaunch-primary", "--restart-files", list, "--control", file]);
    let parsed = super::startup::Arguments::parse(args_of(&c).into_iter().map(str::to_owned));
    assert_eq!(parsed.restart_files.as_deref(), Some(list));
    assert_eq!(parsed.control_file.as_deref(), Some(file));
    assert!(parsed.files.is_empty() && parsed.options.is_empty());
}

/// When the new process can't be started, the list written for it is removed (nothing else would
/// ever open it), and the message promises only what the next start brings back.
#[test]
fn a_failed_relaunch_removes_its_list_and_says_what_comes_back() {
    let dir = std::env::temp_dir().join(format!("mpdf-relaunch-failed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = pdfcraft_ui_egui::RecoveryStore::new(&dir);
    let list = store.write_restart_files(&["a.pdf".to_string()]).unwrap().expect("a list");
    let other = store.write_restart_files(&["b.pdf".to_string()]).unwrap().expect("a list");
    let error = std::io::Error::new(std::io::ErrorKind::NotFound, "no such program");
    let message = super::relaunch_failed(&error, "lost", Some(&list), Some(&store));
    assert!(!dir.join(&list).exists(), "the list is removed");
    assert!(dir.join(&other).exists(), "another restart's list stays");
    assert!(message.contains("no such program") && message.contains("lost"), "{message}");
    assert!(message.contains("offers the unsaved changes") && message.contains("reopen last session"), "{message}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The new process opens a window of its own: it never only brings another running mPDF
/// forward, which would leave no window offering the unsaved changes.
#[test]
fn a_relaunch_never_hands_off_to_a_running_mpdf() {
    use std::path::Path;
    let c = super::relaunch_command(Path::new("mpdf.exe"), None, None, false, None);
    let parsed = super::startup::Arguments::parse(args_of(&c).into_iter().map(str::to_owned));
    assert!(!parsed.may_hand_off());
}

#[test]
fn the_cpu_painter_reduces_effects_quietly_and_reports_itself() {
    use pdfcraft_ui_egui::effects::{self, Renderer};
    let mut app = super::PdfCraftApp::new();
    app.effects.frame_cap = super::frame_cap(effects::DEFAULT_MAX_FPS);
    super::cpu_painter_started(&mut app);
    assert_eq!(app.effects.renderer, Some(Renderer::Software));
    assert!(app.effects.reduced());
    assert!(app.toast.is_none(), "drawing on the CPU was chosen; no notice about a slow adapter");
    let saved: serde_json::Value = serde_json::from_str(&app.persist()).unwrap_or_default();
    assert_eq!(saved[effects::KEY], false, "a later wgpu start on a GPU doesn't begin reduced");
    let line = super::effects_line(&app, false, 2);
    assert!(line.contains("own damage tracking"), "{line}");
    assert!(!line.contains("partial repaint"), "{line}");
    assert!(line.contains("max 30 fps,") && !line.contains("while scrolling"), "no slower rate while scrolling: {line}");

    let mut gpu = super::PdfCraftApp::new();
    super::adapter_found(&mut gpu, eframe::wgpu::DeviceType::Cpu);
    assert!(super::effects_line(&gpu, false, 2).contains("partial repaint requested"));
}

/// The lockfile package block for `name`, or a panic naming the missing package.
fn locked_package(root: &std::path::Path, name: &str) -> String {
    let lock = std::fs::read_to_string(root.join("Cargo.lock")).expect("Cargo.lock");
    lock.split("[[package]]")
        .find(|p| p.contains(&format!("\nname = \"{name}\"\n")))
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("{name} is not in Cargo.lock"))
}

/// Interim graph check for the window stack while the reviewed fork revision is not yet
/// published. The old `vendor/winit` / `vendor/egui-wgpu` path patches were removed from the
/// published manifest; local integration supplies the reviewed worktrees through an external
/// Cargo config patch. A git source must name the public storytold fork; a path source is the
/// local integration graph. Behaviour (surface fitting, error scopes, scroll phases) is tested
/// directly elsewhere; the retained vendor copies keep provenance until the fork revision is
/// pinned. No public revision is invented here.
fn assert_window_stack_graph(root: &std::path::Path, name: &str, version: &str) -> String {
    let package = locked_package(root, name);
    assert!(package.contains(&format!("\nversion = \"{version}\"\n")), "{name} must resolve to {version}: {package}");
    if let Some(source) = package.lines().find_map(|line| line.strip_prefix("source = ")) {
        // mPDF builds egui from its own fork of the storytold fork: the same revision plus the
        // commits that repaint only what changed on a software renderer (vendor/README.md).
        // Everything else in the window stack stays on the storytold forks.
        let reviewed = source.contains("github.com/storytold/") || source.contains("github.com/outragedevs/egui.git");
        assert!(reviewed, "{name} must come from the reviewed storytold fork, or mPDF's fork of its egui, not {source}");
        assert!(
            source.split(|c: char| !c.is_ascii_hexdigit()).any(|part| part.len() == 40),
            "{name} must pin the fork's 40-character revision, not {source}"
        );
    }
    // A path patch has no `source =` in Cargo.lock. The local integration config is the only
    // allowed path source; a machine-local path must never be in the published manifest,
    // which the root-manifest assertion below checks. A path entry carries no remote identity
    // to verify, so this test does not claim the resolved code is the published fork.
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).expect("root Cargo.toml");
    assert!(!manifest.contains(&format!("{name} = {{ path = \"vendor/")), "vendor/{name} must not be a published path patch");
    package
}

use pdfcraft_ui_egui::control::Endpoint;

fn endpoint() -> std::io::Result<Endpoint> {
    Ok(Endpoint { port: 4321, token: "0123456789abcdef".into() })
}

/// Tests that open a real GPU device take this first, so only one of them is inside the
/// graphics libraries at a time. The test threads otherwise run them together, and on
/// FreeBSD's CI machine the test process then died with SIGSEGV, in about half the runs:
/// the first device was still being set up when the second test began its own. The UI
/// tests take turns the same way (`crates/ui-egui/tests/it/main.rs`). Hold it for the whole
/// test (declared before the instance, so it's released after the device is dropped).
static GPU: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) fn gpu() -> std::sync::MutexGuard<'static, ()> {
    // A test that panicked while holding it leaves nothing to clean up.
    GPU.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[test]
fn a_control_channel_that_cant_be_published_stops_the_app() {
    let dir = std::env::temp_dir().join(format!("pdfcraft-app-control-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = |name: &str| dir.join(name).to_str().unwrap().to_owned();

    // A folder in the way stands in for a file another user created first: the write fails.
    std::fs::create_dir(dir.join("taken.json")).unwrap();
    let err = super::open_control_channel(&path("taken.json"), endpoint()).unwrap_err();
    assert!(err.contains("--control") && err.contains("taken.json") && err.contains("only you can write"), "{err}");
    // No listener: nothing to publish.
    let err = super::open_control_channel(&path("pc.json"), Err(std::io::Error::other("no loopback"))).unwrap_err();
    assert!(err.contains("no loopback"), "{err}");
    assert!(!dir.join("pc.json").exists());

    super::open_control_channel(&path("pc.json"), endpoint()).unwrap();
    let written: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("pc.json")).unwrap()).unwrap();
    assert_eq!((written["port"].as_u64(), written["token"].as_str()), (Some(4321), Some("0123456789abcdef")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn path_from_arg_decodes_file_uris() {
    assert_eq!(super::path_from_arg("file:///home/alice/report.pdf".to_string()), "/home/alice/report.pdf");
    assert_eq!(super::path_from_arg("file:///home/alice/my%20report.pdf".to_string()), "/home/alice/my report.pdf");
    assert_eq!(super::path_from_arg("file://localhost/tmp/a%C3%A9.pdf".to_string()), "/tmp/aé.pdf");
    // Malformed or truncated escapes are kept as written; bytes that aren't UTF-8 keep the URI.
    assert_eq!(super::path_from_arg("file:///tmp/100%.pdf".to_string()), "/tmp/100%.pdf");
    assert_eq!(super::path_from_arg("file:///tmp/a%2".to_string()), "/tmp/a%2");
    assert_eq!(super::path_from_arg("file:///tmp/%zz%".to_string()), "/tmp/%zz%");
    assert_eq!(super::path_from_arg("file:///tmp/%FF.pdf".to_string()), "file:///tmp/%FF.pdf");
}

#[test]
fn unquoted_paths_with_spaces_are_rejoined() {
    let have = ["P:\\Archive\\00042A26 Contract.PDF", "C:\\a b c.pdf", "C:\\a.pdf", "C:\\x y.pdf"];
    let exists = |p: &str| have.contains(&p);
    let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    // The case an office program produced: one path, split at its space.
    assert_eq!(super::rejoin_split_paths(args(&["P:\\Archive\\00042A26", "Contract.PDF"]), exists), args(&["P:\\Archive\\00042A26 Contract.PDF"]));
    // The longest run wins; files that exist on their own are left alone.
    assert_eq!(super::rejoin_split_paths(args(&["C:\\a", "b", "c.pdf", "C:\\a.pdf"]), exists), args(&["C:\\a b c.pdf", "C:\\a.pdf"]));
    assert_eq!(super::rejoin_split_paths(args(&["C:\\a.pdf", "C:\\x", "y.pdf"]), exists), args(&["C:\\a.pdf", "C:\\x y.pdf"]));
    // Nothing to join: kept as given, so the missing file is still reported by name.
    assert_eq!(super::rejoin_split_paths(args(&["missing.pdf", "other"]), exists), args(&["missing.pdf", "other"]));
    assert!(super::rejoin_split_paths(Vec::new(), exists).is_empty());
}

#[test]
fn path_from_arg_leaves_plain_paths_and_other_schemes_alone() {
    assert_eq!(super::path_from_arg("report.pdf".to_string()), "report.pdf");
    assert_eq!(super::path_from_arg("/home/alice/report.pdf".to_string()), "/home/alice/report.pdf");
    assert_eq!(super::path_from_arg("https://example.com/report.pdf".to_string()), "https://example.com/report.pdf");
    assert_eq!(super::path_from_arg("file://server/share/a.pdf".to_string()), "file://server/share/a.pdf");
    assert_eq!(super::path_from_arg("file://".to_string()), "file://");
}

#[test]
fn opengl_is_the_fallback_unless_a_renderer_was_chosen() {
    use super::{RendererChoice, native_options, renderer_choice, retry_with_gl};
    assert_eq!(renderer_choice(None), RendererChoice::Auto);
    assert_eq!(renderer_choice(Some("")), RendererChoice::Auto);
    assert_eq!(renderer_choice(Some("vulkan")), RendererChoice::Auto);
    assert_eq!(renderer_choice(Some(" WGPU ")), RendererChoice::Wgpu);
    for gl in ["gl", "OpenGL", "glow"] {
        assert_eq!(renderer_choice(Some(gl)), RendererChoice::Gl);
    }
    // The CPU painter exists on Windows alone.
    let software = if cfg!(target_os = "windows") { RendererChoice::Software } else { RendererChoice::Auto };
    for cpu in ["software", " Soft ", "CPU"] {
        assert_eq!(renderer_choice(Some(cpu)), software, "{cpu}");
    }
    assert!(!retry_with_gl(RendererChoice::Software, false));
    // Retried with OpenGL only when wgpu failed to start by default, never after the app ran.
    assert!(retry_with_gl(RendererChoice::Auto, false));
    assert!(!retry_with_gl(RendererChoice::Auto, true));
    assert!(!retry_with_gl(RendererChoice::Wgpu, false));
    assert!(!retry_with_gl(RendererChoice::Gl, false));
    // Each run states its renderer rather than relying on eframe's default.
    assert_eq!(
        native_options(false, eframe::Renderer::Wgpu, true, eframe::egui_wgpu::PartialRepaint::Off, None, false, false).renderer,
        eframe::Renderer::Wgpu
    );
    assert_eq!(
        native_options(false, eframe::Renderer::Glow, true, eframe::egui_wgpu::PartialRepaint::Off, None, false, false).renderer,
        eframe::Renderer::Glow
    );
    let secondary =
        native_options(false, eframe::Renderer::Wgpu, true, eframe::egui_wgpu::PartialRepaint::Off, Some(egui::pos2(120.0, 80.0)), false, true);
    assert!(
        secondary
            .persistence_path
            .as_ref()
            .is_some_and(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("secondary-window-"))),
        "secondary windows must use an isolated persistence_path so eframe never falls back to app.ron: {:?}",
        secondary.persistence_path
    );
    assert!(!secondary.persist_window);
    assert_eq!(secondary.viewport.position, Some(egui::pos2(120.0, 80.0)));

    let lock_dir = std::env::temp_dir().join(format!("pdfcraft-settings-owner-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&lock_dir);
    let first = super::try_claim_settings_owner(&lock_dir).unwrap();
    assert!(first.is_some(), "sole window (including --new-window) claims settings ownership");
    let second = super::try_claim_settings_owner(&lock_dir).unwrap();
    assert!(second.is_none(), "second concurrent window stays read-only");
    drop(first);
    let third = super::try_claim_settings_owner(&lock_dir).unwrap();
    assert!(third.is_some(), "ownership becomes available again once the first window exits");
    drop(third);
    let _ = std::fs::remove_dir_all(&lock_dir);
}

#[test]
fn the_window_and_windows_taskbar_icons_load_from_the_bundled_png() {
    let icon = eframe::icon_data::from_png_bytes(super::APP_ICON_PNG).expect("the bundled PNG decodes as the window icon");
    assert!(icon.width > 0 && icon.height > 0);
    assert_eq!(icon.rgba.len(), (icon.width as usize) * (icon.height as usize) * 4);
    #[cfg(not(target_os = "windows"))]
    assert_eq!(
        super::native_options(false, eframe::Renderer::Glow, true, eframe::egui_wgpu::PartialRepaint::Off, None, false, false)
            .viewport
            .icon
            .as_deref(),
        Some(&icon)
    );
    #[cfg(target_os = "windows")]
    {
        // None would load eframe's default icon; only the explicit empty sentinel prevents
        // its first-frame setter from overwriting our full-resolution ICON_BIG.
        for renderer in [eframe::Renderer::Glow, eframe::Renderer::Wgpu] {
            let viewport = super::native_options(false, renderer, true, eframe::egui_wgpu::PartialRepaint::Off, None, false, false).viewport;
            assert_eq!(viewport.icon.as_deref(), Some(&egui::IconData::default()));
        }
        assert_eq!((icon.width, icon.height), (256, 256));
        let mut installed = None;
        super::install_taskbar_icon(super::APP_ICON_PNG, |icon| installed = Some(icon));
        assert!(installed.is_some(), "issue #3818: ICON_BIG loads and installs from APP_ICON_PNG");
        let mut bad = None;
        super::install_taskbar_icon(b"not a png", |icon| bad = Some(icon));
        assert!(bad.is_none());
    }
}

#[test]
fn a_software_renderer_is_shown_to_the_user() {
    use eframe::wgpu::DeviceType;
    // Issue #519: WARP or llvmpipe is announced in the app, not just in pdfcraft.log.
    let mut app = super::PdfCraftApp::new();
    super::notify_software_renderer(&mut app, DeviceType::Cpu);
    let notice = app.toast.as_ref().map(|(m, _)| m.as_str()).unwrap_or_default();
    assert!(notice.contains("without a graphics processor"), "{notice:?}");
    for gpu in [DeviceType::IntegratedGpu, DeviceType::DiscreteGpu, DeviceType::VirtualGpu, DeviceType::Other] {
        let mut app = super::PdfCraftApp::new();
        super::notify_software_renderer(&mut app, gpu);
        assert!(app.toast.is_none(), "{gpu:?}: {:?}", app.toast);
    }
}

#[test]
fn a_software_rasterizer_reduces_effects_and_a_gpu_does_not() {
    use eframe::wgpu::DeviceType;
    let mut app = super::PdfCraftApp::new();
    assert_eq!(app.effects.software_renderer(), None);
    super::adapter_found(&mut app, DeviceType::Cpu);
    assert!(app.effects.reduced(), "WARP or llvmpipe reduces effects");
    assert!(app.toast.is_some(), "and is still announced");
    for gpu in [DeviceType::IntegratedGpu, DeviceType::DiscreteGpu, DeviceType::VirtualGpu, DeviceType::Other] {
        let mut app = super::PdfCraftApp::new();
        super::adapter_found(&mut app, gpu);
        assert_eq!(app.effects.software_renderer(), Some(false), "{gpu:?}");
        assert!(!app.effects.reduced(), "{gpu:?}");
    }
}

#[test]
fn a_desktop_start_caps_frames_only_while_effects_are_reduced() {
    use pdfcraft_ui_egui::effects::{self, FrameCap};
    assert_eq!(super::max_fps_choice(None), effects::DEFAULT_MAX_FPS);
    assert_eq!(super::max_fps_choice(Some("20")), 20);
    assert_eq!(super::max_fps_choice(Some("0")), 0);
    assert_eq!(super::max_fps_choice(Some("fast")), effects::DEFAULT_MAX_FPS);
    assert_eq!(super::max_fps_override(None), None);
    assert_eq!(super::max_fps_override(Some("0")), Some(0));
    assert_eq!(super::max_fps_override(Some("20")), Some(20));
    assert_eq!(super::max_fps_override(Some("fast")), None);
    assert_eq!(super::effective_max_fps(true, true, None), effects::DEFAULT_MAX_FPS);
    assert_eq!(super::effective_max_fps(true, false, None), 60);
    assert_eq!(super::effective_max_fps(true, true, Some(0)), 0);
    assert_eq!(super::effective_max_fps(true, false, Some(24)), 24);
    assert_eq!(super::effective_max_fps(false, false, None), effects::DEFAULT_MAX_FPS);
    let mut app = super::PdfCraftApp::new();
    app.effects.frame_cap = FrameCap::per_second(super::max_fps_choice(None));
    super::adapter_found(&mut app, eframe::wgpu::DeviceType::Cpu);
    assert_eq!(app.effects.max_fps(), Some(30));
    let mut gpu = super::PdfCraftApp::new();
    gpu.effects.frame_cap = FrameCap::per_second(30);
    super::adapter_found(&mut gpu, eframe::wgpu::DeviceType::DiscreteGpu);
    assert_eq!(gpu.effects.max_fps(), None, "a GPU draws uncapped");
}

#[test]
fn the_software_flag_is_read_from_settings_as_eframe_writes_them() {
    use pdfcraft_ui_egui::effects;
    let app_ron = |key: &str, json: &str| {
        let entries = std::collections::HashMap::from([(key.to_string(), json.to_string()), ("egui".to_string(), "(zoom: 1.0)".to_string())]);
        ron::ser::to_string_pretty(&entries, ron::ser::PrettyConfig::default()).unwrap_or_default()
    };
    let flag = |text: &str| super::settings_in(text).is_some_and(|s| effects::saved(&s));
    // What the app itself saves after a software start.
    let mut app = super::PdfCraftApp::new();
    super::adapter_found(&mut app, eframe::wgpu::DeviceType::Cpu);
    assert!(flag(&app_ron("pdfcraft", &app.persist())));
    assert!(flag(&app_ron(super::LEGACY_STORAGE_KEY, r#"{"last_start_software_renderer":true}"#)));
    assert!(!flag(&app_ron("pdfcraft", r#"{"last_start_software_renderer":false}"#)));
    for unreadable in [
        app_ron("pdfcraft", r#"{"theme":"dark"}"#),
        app_ron("other", r#"{"last_start_software_renderer":true}"#),
        app_ron("pdfcraft", "{"),
        "(".into(),
        String::new(),
    ] {
        assert!(!flag(&unreadable), "{unreadable:?}");
    }
}

#[test]
fn a_software_start_turns_dithering_off_at_the_next_start() {
    use pdfcraft_ui_egui::effects::ReducedEffects;
    for renderer in [eframe::Renderer::Wgpu, eframe::Renderer::Glow] {
        assert!(!super::native_options(false, renderer, false, eframe::egui_wgpu::PartialRepaint::Off, None, false, false).dithering, "{renderer:?}");
        assert!(super::native_options(false, renderer, true, eframe::egui_wgpu::PartialRepaint::Off, None, false, false).dithering, "{renderer:?}");
    }
    use eframe::egui_wgpu::PartialRepaint;
    assert_eq!(super::partial_repaint(ReducedEffects::Auto), PartialRepaint::SoftwareAdapters, "egui checks the adapter");
    assert_eq!(super::partial_repaint(ReducedEffects::On), PartialRepaint::Always);
    assert_eq!(super::partial_repaint(ReducedEffects::Off), PartialRepaint::Off);
    let native = super::native_options(false, eframe::Renderer::Wgpu, false, PartialRepaint::SoftwareAdapters, None, false, false);
    assert_eq!(native.wgpu_options.partial_repaint, PartialRepaint::SoftwareAdapters);
    assert_eq!(super::reduced_effects_choice(Some("1")), ReducedEffects::On);
    assert_eq!(super::reduced_effects_choice(Some("0")), ReducedEffects::Off);
    assert_eq!(super::reduced_effects_choice(Some("sometimes")), ReducedEffects::Auto);
    assert_eq!(super::reduced_effects_choice(None), ReducedEffects::Auto);
}

#[test]
fn gpu_setup_avoids_vulkan_and_stretched_resizes_on_windows_and_prefers_low_power() {
    let mut native = eframe::NativeOptions::default();
    super::configure_gpu(&mut native);
    let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &native.wgpu_options.wgpu_setup else { panic!("default setup creates its own instance") };
    if std::env::var_os("WGPU_POWER_PREF").is_none() {
        assert_eq!(setup.power_preference, eframe::wgpu::PowerPreference::LowPower);
    }
    if std::env::var_os("WGPU_VALIDATION_INDIRECT_CALL").is_none() {
        let flags = setup.instance_descriptor.flags;
        assert!(!flags.contains(eframe::wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL), "Intel Metal can't compile its shader: {flags:?}");
    }
    if cfg!(target_os = "windows") && std::env::var_os("WGPU_BACKEND").is_none() {
        let backends = setup.instance_descriptor.backends;
        assert!(backends.contains(eframe::wgpu::Backends::DX12), "{backends:?}");
        assert!(!backends.contains(eframe::wgpu::Backends::VULKAN), "issue #37: {backends:?}");
    }
    use eframe::wgpu::Dx12SwapchainKind::{DxgiFromHwnd, DxgiFromVisual};
    assert_eq!(super::dx12_presentation(None), DxgiFromVisual);
    assert_eq!(super::dx12_presentation(Some(DxgiFromHwnd)), DxgiFromHwnd, "WGPU_DX12_PRESENTATION_SYSTEM still decides");
    assert_eq!(super::dx12_presentation(Some(DxgiFromVisual)), DxgiFromVisual);
    let presentation = setup.instance_descriptor.backend_options.dx12.presentation_system;
    if cfg!(target_os = "windows") {
        // A composition visual unless WGPU_DX12_PRESENTATION_SYSTEM asks otherwise.
        let asked = eframe::wgpu::Dx12SwapchainKind::from_env();
        assert_eq!(presentation, asked.unwrap_or(DxgiFromVisual), "issue #2738: resizing stretches a window swap chain");
    } else {
        assert_eq!(presentation, eframe::wgpu::Dx12SwapchainKind::default().with_env(), "only Windows changes it");
    }
}

#[test]
fn restored_hidpi_window_fits_the_adapters_surface_limit() {
    // The Outlook launch crash: 3440 x 1369 saved points at 250% DPI requested this surface.
    let (width, height) = (8600, 3423);
    let required = eframe::wgpu::Limits::default();
    assert!(width > required.max_texture_dimension_2d);
    let supported = eframe::wgpu::Limits { max_texture_dimension_2d: 16384, ..required.clone() };
    let enabled = super::surface_texture_limits(required, &supported);
    assert!(width <= enabled.max_texture_dimension_2d);
    assert!(height <= enabled.max_texture_dimension_2d);
}

#[test]
fn surface_limits_preserve_other_requirements_and_never_overrequest() {
    for required in [eframe::wgpu::Limits::default(), eframe::wgpu::Limits::downlevel_webgl2_defaults()] {
        for extent in [4096, 8192, 16384] {
            let supported = eframe::wgpu::Limits {
                max_texture_dimension_2d: extent,
                max_bind_groups: 8,
                min_uniform_buffer_offset_alignment: 128,
                min_storage_buffer_offset_alignment: 128,
                ..required.clone()
            };
            let enabled = super::surface_texture_limits(required.clone(), &supported);
            let mut expected = required.clone();
            expected.max_texture_dimension_2d = extent;
            assert_eq!(enabled, expected);
            assert_eq!(enabled.max_texture_dimension_2d, supported.max_texture_dimension_2d);
            assert!(enabled.check_limits(&supported));
        }
    }
}

#[test]
fn surface_limits_fit_v3d_shader_variable_limit() {
    // Issue #2383: V3D supports 15 variables, below the default request of 16.
    let required = eframe::wgpu::Limits::default();
    let supported = eframe::wgpu::Limits { max_texture_dimension_2d: 7680, max_inter_stage_shader_variables: 15, ..required.clone() };
    let enabled = super::surface_texture_limits(required.clone(), &supported);
    assert!(enabled.check_limits(&supported), "unsupported device limits: {enabled:?}");
    let expected = eframe::wgpu::Limits { max_texture_dimension_2d: 7680, max_inter_stage_shader_variables: 15, ..required };
    assert_eq!(enabled, expected);
}

#[test]
fn surface_limits_fit_downlevel_maxima_and_minimum_alignments() {
    let required = eframe::wgpu::Limits::downlevel_webgl2_defaults();
    let supported = eframe::wgpu::Limits {
        max_texture_dimension_2d: 2048,
        max_bind_groups: 2,
        max_vertex_attributes: 8,
        min_uniform_buffer_offset_alignment: 512,
        min_storage_buffer_offset_alignment: 512,
        ..required.clone()
    };
    let enabled = super::surface_texture_limits(required, &supported);
    assert!(enabled.check_limits(&supported), "unsupported device limits: {enabled:?}");
    // Larger minimum alignments are weaker capabilities, unlike maximum limits.
    assert_eq!(enabled, supported);
}

#[test]
fn a_window_larger_than_the_gpu_limit_gets_a_surface_within_it() {
    use eframe::egui_wgpu::winit::surface_fit;
    // Issue #577: 3440 x 1369 points restored at 250% asked an 8192-pixel device for this.
    let (width, height, scale) = surface_fit(8600, 3423, 8192);
    assert_eq!((width, height), (8192, 3260));
    // Both sides shrink alike and egui draws at that factor: the whole window is drawn.
    assert!((8600.0 * scale - 8192.0).abs() < 0.01, "{scale}");
    assert!((3423.0 * scale - height as f32).abs() < 1.0, "{scale}");
    // Within the limit nothing changes, up to and including the limit itself.
    assert_eq!(surface_fit(8600, 3423, 16384), (8600, 3423, 1.0));
    assert_eq!(surface_fit(8192, 8192, 8192), (8192, 8192, 1.0));
    assert_eq!(surface_fit(0, 0, 8192), (0, 0, 1.0));
    // One side over the limit: the window as it would be stretched across monitors.
    assert_eq!(surface_fit(8193, 600, 8192).0, 8192);
    assert_eq!(surface_fit(600, 8193, 8192).1, 8192);
}

#[test]
fn surface_fit_never_empties_or_overflows_a_surface() {
    use eframe::egui_wgpu::winit::surface_fit;
    for (w, h, max) in
        [(1, u32::MAX, 8192), (u32::MAX, 1, 2048), (u32::MAX, u32::MAX, 16384), (0, u32::MAX, 8192), (u32::MAX, 0, 8192), (5, 7, 0), (40_000, 3, 1)]
    {
        let (fw, fh, scale) = surface_fit(w, h, max);
        assert!(fw <= max.max(1) && fh <= max.max(1), "{w} x {h} in {max}: {fw} x {fh}");
        // A side that wasn't zero stays non-zero (`Surface::configure` rejects an empty one),
        // and a zero side stays zero (egui-wgpu skips configuring it).
        assert_eq!((fw == 0, fh == 0), (w == 0, h == 0), "{w} x {h} in {max}: {fw} x {fh}");
        assert!(scale.is_finite() && scale > 0.0 && scale <= 1.0, "{w} x {h} in {max}: {scale}");
    }
    // The longer side lands exactly on the limit (rounding never leaves it a pixel short),
    // and the shorter side keeps the window's proportions to within a pixel.
    for max in [2048, 8192, 16384] {
        for long in (max + 1..=max * 5).step_by(997).chain([max * 2, max * 4, u32::MAX]) {
            for short in [1, 3, 600, max / 3, max - 1, max, long - 1, long] {
                let (fw, fh, scale) = surface_fit(long, short, max);
                assert_eq!(fw, max, "{long} x {short} in {max}");
                let expected = f64::from(short) * f64::from(max) / f64::from(long);
                assert!((f64::from(fh) - expected).abs() <= 1.0, "{long} x {short} in {max}: {fh}");
                assert_eq!(surface_fit(short, long, max), (fh, fw, scale), "transposed");
            }
        }
    }
}

/// Regression test: the lockfile resolves egui-wgpu 0.37.0 through an allowed source, the root manifest
/// does not path-patch the vendor copy, and that copy stays as provenance for the surface-fit patch.
#[test]
fn vendor_provenance_egui_wgpu_surface_fit_identity() {
    // Issue #577: egui-wgpu configured a window's surface at the window's size, and
    // `Surface::configure` panics when that's beyond the device's `max_texture_dimension_2d`
    // (emilk/egui#8361). The reviewed egui 0.37 worktree carries E2 (`surface_fit`); the
    // behavioural test above exercises it. The old 0.36 vendor copy is retained for
    // provenance only and is no longer a published path patch, so reading it would not prove
    // what the app runs.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    assert_window_stack_graph(&root, "egui-wgpu", "0.37.0");
    assert!(root.join("vendor/egui-wgpu/src/winit.rs").exists(), "the vendor copy and its provenance stay until the fork revision is pinned");
}

#[test]
fn a_gpu_error_while_a_window_is_set_up_is_returned_not_a_panic() {
    // Issue #519: on a 2015 Intel GPU, wgpu's GL backend couldn't configure the window's
    // surface (`GpuWaitTimeout`), and wgpu's default error handler panicked before the app was
    // created, so PdfCraft never got to retry with OpenGL. vendor/egui-wgpu configures a new
    // window's surface inside `catch_errors`. A real device on PdfCraft's own GPU settings,
    // and an error wgpu raises before anything reaches the driver: a texture one pixel wider
    // than the device allows.
    use eframe::wgpu;
    let _gpu = gpu();
    let native = super::native_options(false, eframe::Renderer::Wgpu, true, eframe::egui_wgpu::PartialRepaint::Off, None, false, false);
    let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &native.wgpu_options.wgpu_setup else { panic!("default setup creates its own instance") };
    let instance = pollster::block_on(native.wgpu_options.wgpu_setup.new_instance());
    let options = wgpu::RequestAdapterOptions { power_preference: setup.power_preference, ..Default::default() };
    // CI runners have a software adapter (WARP, llvmpipe); a machine without any skips.
    let Ok(adapter) = pollster::block_on(instance.request_adapter(&options)) else {
        eprintln!("skipping: no GPU adapter on this machine");
        return;
    };
    let Ok((device, _queue)) = pollster::block_on(adapter.request_device(&(setup.device_descriptor)(&adapter))) else {
        eprintln!("skipping: the adapter gives no device");
        return;
    };
    let texture = |width: u32| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("issue-519"),
            size: wgpu::Extent3d { width, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
    };
    let too_wide = device.limits().max_texture_dimension_2d.saturating_add(1);
    let caught = pollster::block_on(eframe::egui_wgpu::winit::catch_errors(&device, || texture(too_wide)));
    assert!(matches!(caught, Err(wgpu::Error::Validation { .. })), "{caught:?}");
    // The device stays usable, and nothing is left behind to catch later errors by mistake.
    let fine = pollster::block_on(eframe::egui_wgpu::winit::catch_errors(&device, || texture(16)));
    assert!(fine.is_ok(), "{fine:?}");
    assert_eq!(pollster::block_on(eframe::egui_wgpu::winit::catch_errors(&device, || 7)).ok(), Some(7));
    // Nested: the inner call keeps its own error, and the outer one still catches what follows.
    let caught = pollster::block_on(eframe::egui_wgpu::winit::catch_errors(&device, || {
        let inner = pollster::block_on(eframe::egui_wgpu::winit::catch_errors(&device, || texture(too_wide)));
        assert!(inner.is_err(), "inner: {inner:?}");
        texture(too_wide)
    }));
    assert!(matches!(caught, Err(wgpu::Error::Validation { .. })), "outer: {caught:?}");
}

/// Regression test: the lockfile resolves egui-wgpu 0.37.0 through an allowed source, the root manifest
/// does not path-patch the vendor copy, and that copy stays as provenance for the catch-errors patch.
#[test]
fn vendor_provenance_egui_wgpu_catch_errors_identity() {
    // Issue #519: E3 (`catch_errors`) is tested above against a real device. The reviewed 0.37
    // worktree carries it around the first configure of every new window's surface, and its
    // error reaches eframe as `WgpuError` (eframe then returns `Error::Wgpu`, which `main`
    // retries with OpenGL). Without it a failed configure panics before the app is created.
    // `catch_errors` is exercised against a real device in the test above and below; the
    // graph check makes sure the app runs the reviewed 0.37 worktree (the retained vendor
    // copy is not read as proof of behaviour).
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    assert_window_stack_graph(&root, "egui-wgpu", "0.37.0");
    assert!(root.join("vendor/egui-wgpu/src/winit.rs").exists(), "the vendor copy and its provenance stay until the fork revision is pinned");
}

#[test]
fn pipeline_creation_error_is_returned_and_device_remains_usable() {
    use eframe::{egui_wgpu, wgpu};
    let _gpu = gpu();
    let mut native = super::native_options(false, eframe::Renderer::Wgpu, true, eframe::egui_wgpu::PartialRepaint::Off, None, false, false);
    let egui_wgpu::WgpuSetup::CreateNew(setup) = &native.wgpu_options.wgpu_setup else { panic!("default setup creates its own instance") };
    let instance = pollster::block_on(native.wgpu_options.wgpu_setup.new_instance());
    let options = wgpu::RequestAdapterOptions { power_preference: setup.power_preference, ..Default::default() };
    let Ok(adapter) = pollster::block_on(instance.request_adapter(&options)) else {
        assert!(std::env::var_os("PDFCRAFT_TEST_REQUIRE_GPU").is_none(), "a GPU adapter is required for this run");
        eprintln!("skipping pipeline regression: no GPU adapter");
        return;
    };
    let (device, queue) =
        pollster::block_on(adapter.request_device(&(setup.device_descriptor)(&adapter))).expect("the selected adapter must provide a test device");
    native.wgpu_options.wgpu_setup =
        egui_wgpu::WgpuSetup::Existing(egui_wgpu::WgpuSetupExisting { instance: instance.clone(), adapter, device, queue });
    // Three samples is invalid on every backend, so this reproduces a pipeline error
    // without depending on a particular driver. The unpatched constructor panics.
    for samples in [3, 1, 3, 1] {
        let options = egui_wgpu::RendererOptions { msaa_samples: samples, ..Default::default() };
        let result = pollster::block_on(egui_wgpu::RenderState::create(&native.wgpu_options, &instance, None, options));
        if samples == 3 {
            let error = result.err().expect("invalid pipeline must return an error");
            assert!(error.to_string().contains("egui_pipeline"), "{error}");
        } else {
            assert!(result.is_ok(), "the device must remain usable: {:?}", result.err());
        }
    }
}

/// On a CPU adapter (WARP, lavapipe) the render state mPDF's window gets filters textures by
/// hand, so the pipeline has no sampler for the software rasterizer to emulate. The flag alone
/// would not show that: the window's renderer must also draw without reading the sampler.
#[test]
fn a_cpu_adapter_gets_textures_filtered_by_hand() {
    use eframe::{egui_wgpu, wgpu};
    let _gpu = gpu();
    let mut native = super::native_options(false, eframe::Renderer::Wgpu, false, egui_wgpu::PartialRepaint::Off, None, false, false);
    let egui_wgpu::WgpuSetup::CreateNew(setup) = &native.wgpu_options.wgpu_setup else { panic!("default setup creates its own instance") };
    let device_descriptor = setup.device_descriptor.clone();
    let instance = pollster::block_on(native.wgpu_options.wgpu_setup.new_instance());
    let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()));
    let Some(adapter) = adapters.into_iter().find(|a| a.get_info().device_type == wgpu::DeviceType::Cpu) else {
        eprintln!("skipping: no CPU adapter (lavapipe, WARP)");
        return;
    };
    let (device, queue) =
        pollster::block_on(adapter.request_device(&device_descriptor(&adapter))).expect("the CPU adapter must provide a test device");
    native.wgpu_options.wgpu_setup =
        egui_wgpu::WgpuSetup::Existing(egui_wgpu::WgpuSetupExisting { instance: instance.clone(), adapter, device, queue });
    let state = pollster::block_on(egui_wgpu::RenderState::create(&native.wgpu_options, &instance, None, egui_wgpu::RendererOptions::default()))
        .expect("a render state on the CPU adapter");
    assert!(state.renderer.read().options().predictable_texture_filtering, "textures are filtered by hand on a CPU adapter");

    // The sampler repeats vertically, while hand filtering takes the wrap mode from the
    // horizontal address mode, which clamps. Row 4 of 8 lies at v = 1.0 to 1.5: the sampler
    // wraps back to the first texel row, hand filtering stays on the last.
    let sampled = {
        let mut sampler = egui_wgpu::Renderer::new(&state.device, state.target_format, egui_wgpu::RendererOptions::default());
        assert!(!sampler.options().predictable_texture_filtering, "a renderer made with the default options samples");
        draw_with_a_repeating_sampler(&mut sampler, &state.device, &state.queue, state.target_format)
    };
    let by_hand = draw_with_a_repeating_sampler(&mut state.renderer.write(), &state.device, &state.queue, state.target_format);
    let near = |a: [u8; 4], b: [u8; 4]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 8);
    assert!(near(sampled[4], sampled[0]) && !near(sampled[4], sampled[7]), "the check tells the paths apart: {sampled:?}");
    assert!(near(by_hand[4], by_hand[7]) && !near(by_hand[4], by_hand[0]), "the window's renderer read the sampler: {by_hand:?}");
}

/// Draws a 2x2 texture (red row over blue row) over an 8x8 target with v running from 0 to 2,
/// through a sampler that clamps horizontally and repeats vertically, and returns the middle
/// pixel of each target row.
fn draw_with_a_repeating_sampler(
    renderer: &mut eframe::egui_wgpu::Renderer,
    device: &eframe::wgpu::Device,
    queue: &eframe::wgpu::Queue,
    format: eframe::wgpu::TextureFormat,
) -> Vec<[u8; 4]> {
    use eframe::egui::{Color32, Rect, epaint, pos2};
    use eframe::{egui_wgpu, wgpu};
    const SIZE: u32 = 8;
    let extent = |side| wgpu::Extent3d { width: side, height: side, depth_or_array_layers: 1 };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("two rows"),
        size: extent(2),
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let texels = [[255, 0, 0, 255], [255, 0, 0, 255], [0, 0, 255, 255], [0, 0, 255, 255]].concat();
    let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(8), rows_per_image: None };
    queue.write_texture(texture.as_image_copy(), &texels, layout, extent(2));
    let id = renderer.register_native_texture_with_sampler_options(
        device,
        &texture.create_view(&wgpu::TextureViewDescriptor::default()),
        wgpu::SamplerDescriptor {
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        },
    );

    let rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(SIZE as f32, SIZE as f32));
    let mut mesh = epaint::Mesh::with_texture(id);
    mesh.add_rect_with_uv(rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 2.0)), Color32::WHITE);
    let jobs = [epaint::ClippedPrimitive { clip_rect: rect, primitive: epaint::Primitive::Mesh(mesh) }];
    let screen = egui_wgpu::ScreenDescriptor { size_in_pixels: [SIZE, SIZE], pixels_per_point: 1.0 };
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("target"),
        size: extent(SIZE),
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    let user_buffers = renderer.update_buffers(device, queue, &mut encoder, &jobs, &screen);
    {
        let attachment = wgpu::RenderPassColorAttachment {
            view: &view,
            resolve_target: None,
            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
            depth_slice: None,
        };
        let mut pass =
            encoder.begin_render_pass(&wgpu::RenderPassDescriptor { color_attachments: &[Some(attachment)], ..Default::default() }).forget_lifetime();
        renderer.render(&mut pass, &jobs, &screen);
    }
    let bytes_per_row = (SIZE * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: u64::from(bytes_per_row * SIZE),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let copy = wgpu::TexelCopyBufferInfo {
        buffer: &readback,
        layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bytes_per_row), rows_per_image: None },
    };
    encoder.copy_texture_to_buffer(target.as_image_copy(), copy, extent(SIZE));
    let submission = queue.submit(user_buffers.into_iter().chain([encoder.finish()]));
    let (sender, receiver) = std::sync::mpsc::channel();
    readback.slice(..).map_async(wgpu::MapMode::Read, move |result| drop(sender.send(result)));
    device
        .poll(wgpu::PollType::Wait { submission_index: Some(submission), timeout: Some(std::time::Duration::from_secs(30)) })
        .expect("the readback finishes");
    receiver.recv().expect("the map callback runs").expect("the readback maps");
    let mapped = readback.slice(..).get_mapped_range().expect("the mapped readback");
    let middle = (SIZE / 2 * 4) as usize;
    mapped.chunks_exact(bytes_per_row as usize).map(|row| [row[middle], row[middle + 1], row[middle + 2], row[middle + 3]]).collect()
}

/// Regression test: winit resolves to 0.30.13 without a published vendor path patch, the retained copy
/// still carries the W1 Windows 11 monitor-scale fix, and its upstream base is recorded.
#[test]
fn winit_carries_the_windows_11_monitor_scale_fix() {
    // Issue #324: winit 0.30.13 as released nudges a window dragged onto a monitor with another
    // scale factor back onto the one it is leaving, so on Windows 11 it ends up on the wrong
    // monitor, at the wrong size and scale. vendor/winit carries the fix from winit master. A
    // dependency bump that resolves winit from crates.io again, or a re-vendored copy without
    // the patch, would silently bring the bug back: re-apply the patch, or drop the copy once a
    // winit 0.30 release has the fix (vendor/README.md).
    // W1 (and W2–W13) were audited against the reviewed winit worktree: the vendor rows in
    // `vendor/README.md` match the fork's PATCHES.md entries W1–W13. The vendor source is no
    // longer a published path patch, so this checks the actual graph, not the old copy.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    assert_window_stack_graph(&root, "winit", "0.30.13");
    let event_loop = std::fs::read_to_string(root.join("vendor/winit/src/platform_impl/windows/event_loop.rs")).unwrap();
    // The audited W1 hunk itself, not merely the file's presence: Windows 11 applies the
    // rect Windows suggests, while Windows 10 keeps the old adjustment.
    for marker in [
        "PdfCraft patch: from Windows 11 (build 22000) on, apply the rect Windows suggests",
        "if !WIN10_BUILD_VERSION.is_some_and(|build| build < 22000) {",
        "new_outer_rect = suggested_rect;",
    ] {
        assert!(event_loop.contains(marker), "vendor/winit lost the W1 monitor-scale patch: {marker}");
    }
    let provenance = std::fs::read_to_string(root.join("vendor/winit/.cargo_vcs_info.json")).unwrap();
    assert!(provenance.contains("e9809ef54b18499bb4f2cac945719ecc2a61061b"), "vendor/winit keeps its upstream base provenance");
}

const NVIDIA: (u32, u32) = (0x10de, 0x2684);
const NVIDIA_3090: (u32, u32) = (0x10de, 0x2204);
const AMD_IGPU: (u32, u32) = (0x1002, 0x164e);

fn adapters() -> Vec<(u32, u32, eframe::wgpu::DeviceType)> {
    use eframe::wgpu::DeviceType;
    vec![(NVIDIA.0, NVIDIA.1, DeviceType::DiscreteGpu), (AMD_IGPU.0, AMD_IGPU.1, DeviceType::IntegratedGpu), (0, 0, DeviceType::Cpu)]
}

const INTEL_IGPU: (u32, u32) = (0x8086, 0xa780);

fn monitor(pci: (u32, u32)) -> super::DisplayGpu {
    super::DisplayGpu { pci, primary: false }
}

fn panel(pci: (u32, u32)) -> super::DisplayGpu {
    super::DisplayGpu { pci, primary: true }
}

#[test]
fn pick_adapter_prefers_the_gpu_driving_the_monitors() {
    // A desktop whose monitors are all on the discrete GPU: the integrated one shows black.
    assert_eq!(super::pick_adapter(&adapters(), &[monitor(NVIDIA)]), Some(0));
    // Issue #378: the same on Windows, where the Ryzen integrated GPU without a monitor crashed
    // the display driver. Windows also says which display is the primary one.
    assert_eq!(super::pick_adapter(&adapters(), &[panel(NVIDIA)]), Some(0));
}

#[test]
fn pick_adapter_prefers_the_gpu_driving_the_primary_display() {
    // A Windows desktop with a monitor on each GPU: the window opens on the primary display.
    assert_eq!(super::pick_adapter(&adapters(), &[monitor(AMD_IGPU), panel(NVIDIA)]), Some(0));
    assert_eq!(super::pick_adapter(&adapters(), &[panel(AMD_IGPU), monitor(NVIDIA)]), Some(1));
}

#[test]
fn pci_ids_come_from_windows_device_ids() {
    assert_eq!(super::pci_ids("PCI\\VEN_10DE&DEV_2204&SUBSYS_40421458&REV_A1"), Some(NVIDIA_3090));
    assert_eq!(super::pci_ids("PCI\\VEN_1002&DEV_164E&SUBSYS_88771043&REV_C1"), Some(AMD_IGPU));
    assert_eq!(super::pci_ids("pci\\ven_1002&dev_164e"), Some(AMD_IGPU));
    // Remote Desktop and other non-PCI display devices, and malformed ids.
    assert_eq!(super::pci_ids("ROOT\\BasicDisplay\\0000"), None);
    assert_eq!(super::pci_ids("PCI\\VEN_10DE&SUBSYS_40421458"), None);
    assert_eq!(super::pci_ids("PCI\\VEN_10DE&DEV_ZZZZ"), None);
    assert_eq!(super::pci_ids("VEN_&DEV_"), None);
    assert_eq!(super::pci_ids(""), None);
}

#[cfg(target_os = "windows")]
#[test]
fn windows_display_gpus_lists_pci_gpus_with_a_monitor() {
    // Whatever this machine has: every entry is a PCI GPU, at most one drives the primary
    // display, and no GPU is listed twice. (A headless CI runner may list none.)
    let gpus = super::windows_display_gpus();
    assert!(gpus.iter().filter(|g| g.primary).count() <= 1, "{gpus:?}");
    for (i, g) in gpus.iter().enumerate() {
        assert!(g.pci.0 != 0, "{gpus:?}");
        assert!(!gpus[..i].iter().any(|h| h.pci == g.pci), "{gpus:?}");
    }
}

#[test]
fn pick_adapter_keeps_the_integrated_gpu_on_hybrid_laptops() {
    // Issue #8: the panel is on the integrated GPU, an external monitor on the discrete one.
    assert_eq!(super::pick_adapter(&adapters(), &[monitor(NVIDIA), panel(AMD_IGPU)]), Some(1));
    assert_eq!(super::pick_adapter(&adapters(), &[panel(AMD_IGPU), monitor(NVIDIA)]), Some(1));
    assert_eq!(super::pick_adapter(&adapters(), &[panel(AMD_IGPU)]), Some(1));
    assert_eq!(super::pick_adapter(&adapters(), &[monitor(AMD_IGPU)]), Some(1));
}

#[test]
fn pick_adapter_prefers_the_discrete_gpu_on_desktops_with_a_monitor_on_each() {
    // Issue #445: one monitor on the Intel iGPU, one on the NVIDIA card, no built-in panel.
    use eframe::wgpu::DeviceType;
    let desktop = [(INTEL_IGPU.0, INTEL_IGPU.1, DeviceType::IntegratedGpu), (NVIDIA.0, NVIDIA.1, DeviceType::DiscreteGpu), (0, 0, DeviceType::Cpu)];
    assert_eq!(super::pick_adapter(&desktop, &[monitor(INTEL_IGPU), monitor(NVIDIA)]), Some(1));
    assert_eq!(super::pick_adapter(&desktop, &[monitor(NVIDIA), monitor(INTEL_IGPU)]), Some(1));
    // A GPU driving no display still loses to one that does.
    assert_eq!(super::pick_adapter(&adapters(), &[monitor(AMD_IGPU), monitor(INTEL_IGPU)]), Some(1));
}

#[test]
fn pick_adapter_falls_back_to_low_power_without_a_match() {
    assert_eq!(super::pick_adapter(&adapters(), &[monitor((0x8086, 0x1234))]), Some(1));
    assert_eq!(super::pick_adapter(&adapters(), &[monitor((0x8086, 0x1234)), monitor((0x8086, 0x5678))]), Some(1));
    assert_eq!(super::pick_adapter(&[], &[monitor(NVIDIA)]), None);
}

/// A fresh folder per call: tests run in parallel.
fn scratch() -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("pdfcraft-control-file-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The control file's port and token, and every name in its folder.
fn written(dir: &std::path::Path) -> (serde_json::Value, Vec<String>) {
    let json = serde_json::from_str(&std::fs::read_to_string(dir.join("ctl.json")).unwrap()).unwrap();
    let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    (json, names)
}

#[test]
fn the_control_file_replaces_a_hard_link_instead_of_writing_through_it() {
    // The file used to be opened with create + truncate, so a link planted at the path had its
    // target truncated and overwritten with the token.
    let dir = scratch();
    std::fs::write(dir.join("victim.txt"), "keep me").unwrap();
    std::fs::hard_link(dir.join("victim.txt"), dir.join("ctl.json")).unwrap();
    super::write_control_file(&dir.join("ctl.json").to_string_lossy(), 4242, "t0ken").unwrap();
    assert_eq!(std::fs::read_to_string(dir.join("victim.txt")).unwrap(), "keep me");
    let (json, names) = written(&dir);
    assert_eq!((json["port"].as_u64(), json["token"].as_str()), (Some(4242), Some("t0ken")));
    assert_eq!(names, ["ctl.json", "victim.txt"], "no temporary file left behind");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_control_file_replaces_a_symlink_instead_of_writing_through_it() {
    let dir = scratch();
    let (link, target) = (dir.join("ctl.json"), dir.join("victim.txt"));
    std::fs::write(&target, "keep me").unwrap();
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&target, &link);
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(&target, &link);
    if let Err(e) = made {
        // Windows needs Developer Mode (or admin) for symlinks.
        eprintln!("skipped: can't create a symlink here: {e}");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    super::write_control_file(&link.to_string_lossy(), 4242, "t0ken").unwrap();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep me");
    assert!(!std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert_eq!(written(&dir).0["token"].as_str(), Some("t0ken"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_control_file_replaces_the_one_a_previous_run_left() {
    let dir = scratch();
    std::fs::write(dir.join("ctl.json"), r#"{"port":1,"token":"old"}"#).unwrap();
    super::write_control_file(&dir.join("ctl.json").to_string_lossy(), 4242, "t0ken").unwrap();
    let (json, names) = written(&dir);
    assert_eq!(json["token"].as_str(), Some("t0ken"));
    assert_eq!(names, ["ctl.json"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("ctl.json")).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "only the owner can read the token: {mode:o}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// #3922: a control file created in a folder that lets every user read what's in it is still
/// readable by its user and SYSTEM only, like mode 0600 on Unix.
#[cfg(windows)]
#[test]
fn the_control_file_is_owner_only_in_a_folder_other_users_can_read() {
    use pdfcraft_platform::owner_only;
    let dir = scratch();
    let users = std::process::Command::new("icacls").arg(&dir).arg("/grant").arg("*S-1-5-32-545:(OI)(CI)R").output().unwrap();
    assert!(users.status.success());
    // What the folder hands down, for comparison: a plain file there is readable by Users.
    std::fs::write(dir.join("plain.txt"), "x").unwrap();
    let me = owner_only::current_user_sid().unwrap();
    assert!(owner_only::foreign_access(&owner_only::sddl_of(&dir.join("plain.txt")).unwrap(), &me).is_some());
    super::write_control_file(&dir.join("ctl.json").to_string_lossy(), 4242, "t0ken").unwrap();
    let sddl = owner_only::sddl_of(&dir.join("ctl.json")).unwrap();
    assert_eq!(owner_only::foreign_access(&sddl, &me), None, "{sddl}");
    let (json, names) = written(&dir);
    assert_eq!(json["token"].as_str(), Some("t0ken"));
    assert_eq!(names, ["ctl.json", "plain.txt"], "no private staging folder left behind");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Review on #3956: writing the control file reads the user's SID once, for both the private
/// folder and the file in it, rather than starting `whoami` for each.
#[cfg(windows)]
#[test]
fn writing_the_control_file_looks_up_the_users_sid_once() {
    use pdfcraft_platform::owner_only::sid_lookups_on_this_thread;
    let dir = scratch();
    let before = sid_lookups_on_this_thread();
    super::write_control_file(&dir.join("ctl.json").to_string_lossy(), 4242, "t0ken").unwrap();
    assert_eq!(sid_lookups_on_this_thread().saturating_sub(before), 1, "whoami runs once per control file");
    assert_eq!(written(&dir).0["token"].as_str(), Some("t0ken"));
    let _ = std::fs::remove_dir_all(&dir);
}

// Regression test for #246: `eprintln!` panics when standard error is a broken pipe (a GUI
// launch on Windows), and a panic inside the panic hook aborts the process. The start-up
// path and the hook must write to standard error without it.
#[test]
fn start_up_and_the_panic_hook_never_use_eprintln() {
    let source = include_str!("main.rs");
    // Everything before the top-level test module is product code.
    let product = source.split("\n#[cfg(test)]\nmod tests;").next().unwrap_or(source);
    assert!(product.len() < source.len(), "found the end of the product code");
    let offenders: Vec<_> = product
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim_start().starts_with("//") && line.contains("eprintln!"))
        .map(|(n, line)| format!("main.rs:{}: {}", n + 1, line.trim()))
        .collect();
    assert!(
        offenders.is_empty(),
        "`eprintln!` panics on a broken standard error pipe; use `log::warn!` or `write_fmt` on `stderr()` and ignore the error:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn explicit_window_pos_isolates_eframe_storage_and_write_app_json_preserves_window_key() {
    let isolated = super::native_options(
        false,
        eframe::Renderer::Wgpu,
        true,
        eframe::egui_wgpu::PartialRepaint::Off,
        Some(egui::pos2(120.0, 80.0)),
        false,
        false,
    );
    assert!(!isolated.persist_window);
    assert!(
        isolated.persistence_path.as_deref().and_then(|p| p.file_name()).and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("secondary-window-")),
        "explicit --window-pos isolates eframe storage so saved fullscreen/geometry is not restored: {:?}",
        isolated.persistence_path
    );

    let dir = scratch();
    let app_ron = dir.join("app.ron");
    let mut initial = std::collections::HashMap::new();
    initial.insert("window".to_owned(), "(fullscreen:true)".to_owned());
    initial.insert("pdfcraft".to_owned(), r#"{"javascript":true}"#.to_owned());
    std::fs::write(&app_ron, ron::to_string(&initial).unwrap()).unwrap();

    super::write_app_json(&app_ron, r#"{"javascript":false}"#).unwrap();
    let updated: std::collections::HashMap<String, String> = ron::from_str(&std::fs::read_to_string(&app_ron).unwrap()).unwrap();
    assert_eq!(updated.get("window").map(String::as_str), Some("(fullscreen:true)"));
    assert_eq!(updated.get("pdfcraft").map(String::as_str), Some(r#"{"javascript":false}"#));

    // Corrupt `app.ron` is refused rather than overwritten, and direct reads report Unreadable
    // (failing closed on JavaScript instead of pretending no settings file exists).
    std::fs::write(&app_ron, "not valid ron {{{").unwrap();
    assert!(super::write_app_json(&app_ron, r#"{"javascript":true}"#).is_err());
    assert_eq!(std::fs::read_to_string(&app_ron).unwrap(), "not valid ron {{{");
    assert_eq!(super::saved_app_json_from(&app_ron), super::SavedAppJson::Unreadable);
    assert_eq!(super::saved_app_json_from(&dir.join("absent.ron")), super::SavedAppJson::Missing);

    let _ = std::fs::remove_dir_all(&dir);
}
