//! The diagnostics log: a file on the user's Desktop that says how a run went, for a
//! performance report from a machine we can't measure on (a terminal server without a
//! graphics processor). What goes into it and what never does: `logging`.
//!
//! Off by default so regular users never get an `mpdf.log` file on their Desktop;
//! `PDFCRAFT_DIAGNOSTICS=1` turns it on when collecting a report and `0` forces it off.
//! It needs no rights beyond the user's own: the Desktop is theirs, and when it can't be
//! written the file goes beside the ordinary log.

use std::path::{Path, PathBuf};

use crate::machine::Machine;

/// The file's name on the Desktop.
pub const FILE: &str = "mpdf.log";
/// The file's name beside the ordinary log, which is `mpdf.log` there.
pub const FALLBACK_FILE: &str = "mpdf-diagnostics.log";

/// Environment variables that change how the app draws, reported at the start when set.
const SWITCHES: [&str; 11] = [
    "PDFCRAFT_RENDERER",
    "PDFCRAFT_SOFTWARE_FAULT",
    "PDFCRAFT_REDUCED_EFFECTS",
    "PDFCRAFT_MAX_FPS",
    "PDFCRAFT_RENDER_THREADS",
    "PDFCRAFT_ZOOM_STRETCH",
    "WGPU_BACKEND",
    "WGPU_POWER_PREF",
    "WGPU_ADAPTER_NAME",
    "WGPU_DX12_PRESENTATION_SYSTEM",
    "RUST_LOG",
];

/// What the machine says about itself, reported at the start when set. None of it names the
/// user.
const MACHINE: [&str; 5] = ["NUMBER_OF_PROCESSORS", "PROCESSOR_IDENTIFIER", "PROCESSOR_ARCHITECTURE", "OS", "SESSIONNAME"];

/// `PDFCRAFT_DIAGNOSTICS`: `1` keeps the diagnostics log, `0` doesn't; anything else leaves
/// it to `default`.
pub fn enabled(value: Option<&str>, default: bool) -> bool {
    match value.map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => default,
    }
}

/// Whether this build keeps the diagnostics log unless told otherwise.
pub const fn by_default() -> bool {
    false
}

/// The user's Desktop folder, wherever the system keeps it (a redirected or roaming profile
/// moves it); `None` when there is none.
pub fn desktop() -> Option<PathBuf> {
    desktop_candidates().into_iter().find(|dir| dir.is_dir())
}

#[cfg(target_os = "windows")]
fn desktop_candidates() -> Vec<PathBuf> {
    let known = known_folders::get_known_folder_path(known_folders::KnownFolder::Desktop);
    let profile = std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join("Desktop"));
    known.into_iter().chain(profile).collect()
}

#[cfg(not(target_os = "windows"))]
fn desktop_candidates() -> Vec<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Desktop")).into_iter().collect()
}

/// Where the diagnostics log may go, best first: the Desktop, then beside the ordinary log.
pub fn candidates(desktop: Option<&Path>, logs: Option<&Path>) -> Vec<PathBuf> {
    desktop.map(|dir| dir.join(FILE)).into_iter().chain(logs.map(|dir| dir.join(FALLBACK_FILE))).collect()
}

/// The SIMD tier `vello_cpu` (`fearless_simd`) selects on this processor: `avx2`, `sse4.2`,
/// `neon`, or `fallback`. When `avx2` is present on x86 but a sibling `x86-64-v3` feature is
/// masked off (for example by a hypervisor), lists the missing features so a silent fallback is
/// visible in the diagnostics log.
pub fn simd_level() -> String {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        simd_summary_x86(|feature| match feature {
            "avx2" => std::arch::is_x86_feature_detected!("avx2"),
            "bmi1" => std::arch::is_x86_feature_detected!("bmi1"),
            "bmi2" => std::arch::is_x86_feature_detected!("bmi2"),
            "cmpxchg16b" => std::arch::is_x86_feature_detected!("cmpxchg16b"),
            "f16c" => std::arch::is_x86_feature_detected!("f16c"),
            "fma" => std::arch::is_x86_feature_detected!("fma"),
            "lzcnt" => std::arch::is_x86_feature_detected!("lzcnt"),
            "movbe" => std::arch::is_x86_feature_detected!("movbe"),
            "popcnt" => std::arch::is_x86_feature_detected!("popcnt"),
            "xsave" => std::arch::is_x86_feature_detected!("xsave"),
            "sse4.2" => std::arch::is_x86_feature_detected!("sse4.2"),
            _ => false,
        })
    }
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("neon") { "neon".to_owned() } else { "fallback".to_owned() }
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")))]
    {
        "fallback".to_owned()
    }
}

/// The `vello_cpu` (`fearless_simd`) x86 SIMD tier for the detected features `has`.
#[cfg(any(target_arch = "x86", target_arch = "x86_64", test))]
fn simd_summary_x86(has: impl Fn(&str) -> bool) -> String {
    const V3: [&str; 10] = ["avx2", "bmi1", "bmi2", "cmpxchg16b", "f16c", "fma", "lzcnt", "movbe", "popcnt", "xsave"];
    let missing: Vec<&str> = V3.into_iter().filter(|name| !has(name)).collect();
    if missing.is_empty() {
        return "avx2".to_owned();
    }
    let tier = if has("sse4.2") && has("cmpxchg16b") && has("popcnt") { "sse4.2" } else { "fallback" };
    if has("avx2") { format!("{tier} (avx2 blocked, missing: {})", missing.join(", ")) } else { tier.to_owned() }
}

/// The lines that open a run in the diagnostics log: the build, the machine, the switches in
/// force and what the machine said about its session and adapters. `var` reads an environment
/// variable.
pub fn header(version: &str, processors: usize, machine: &Machine, var: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let set = |names: &[&str]| -> String {
        let pairs: Vec<String> = names.iter().filter_map(|name| var(name).map(|value| format!("{name}={}", value.trim()))).collect();
        if pairs.is_empty() { "none".to_owned() } else { pairs.join(", ") }
    };
    vec![
        format!(
            "==== mPDF {version} started ({} {}; based on {}) ====",
            std::env::consts::OS,
            std::env::consts::ARCH,
            pdfcraft_engine::build_info::upstream_name()
        ),
        format!("processors: {processors} usable; machine: {}", set(&MACHINE)),
        format!("switches: {}", set(&SWITCHES)),
        format!("remote session: {}", if machine.remote { "yes" } else { "no" }),
        format!(
            "glass session: {}",
            match machine.glass_remote {
                Some(true) => "remote",
                Some(false) => "local",
                None => "unknown",
            }
        ),
        format!(
            "hardware adapter: {}",
            match machine.hardware_adapter {
                Some(true) => "yes",
                Some(false) => "no",
                None => "unknown",
            }
        ),
        format!("simd: {}", simd_level()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_turns_the_log_on_or_off_and_else_the_build_decides() {
        for default in [true, false] {
            assert!(enabled(Some("1"), default));
            assert!(enabled(Some(" 1 "), default));
            assert!(!enabled(Some("0"), default));
            for other in [None, Some(""), Some("yes"), Some("2")] {
                assert_eq!(enabled(other, default), default, "{other:?}");
            }
        }
        assert!(!by_default());
    }

    #[test]
    fn the_log_goes_to_the_desktop_and_else_beside_the_ordinary_log() {
        let (desktop, logs) = (Path::new("/home/u/Desktop"), Path::new("/data/logs"));
        assert_eq!(candidates(Some(desktop), Some(logs)), [desktop.join("mpdf.log"), logs.join("mpdf-diagnostics.log")]);
        assert_eq!(candidates(None, Some(logs)), [logs.join("mpdf-diagnostics.log")]);
        assert!(candidates(None, None).is_empty());
    }

    #[test]
    fn the_header_names_the_build_the_machine_and_the_switches_in_force() {
        let var = |name: &str| match name {
            "NUMBER_OF_PROCESSORS" => Some("8".to_owned()),
            "SESSIONNAME" => Some("RDP-Tcp#3".to_owned()),
            "PDFCRAFT_MAX_FPS" => Some(" 20 ".to_owned()),
            // Never asked for: nothing in the header names the user.
            "USERNAME" | "USERPROFILE" | "HOME" => Some("someone".to_owned()),
            _ => None,
        };
        let lines = header("1.0.0 (build-1)", 8, &Machine::default(), var);
        assert!(lines[0].starts_with("==== mPDF 1.0.0 (build-1) started ("), "{lines:?}");
        assert!(lines[0].contains(&format!("based on {}", pdfcraft_engine::build_info::upstream_name())), "{lines:?}");
        assert_eq!(lines[1], "processors: 8 usable; machine: NUMBER_OF_PROCESSORS=8, SESSIONNAME=RDP-Tcp#3");
        assert_eq!(lines[2], "switches: PDFCRAFT_MAX_FPS=20");
        assert!(!lines.join("\n").contains("someone"));
        assert_eq!(header("1", 2, &Machine::default(), |_| None)[2], "switches: none");
        let fault = |name: &str| (name == "PDFCRAFT_SOFTWARE_FAULT").then(|| "present".to_owned());
        assert_eq!(header("1", 2, &Machine::default(), fault)[2], "switches: PDFCRAFT_SOFTWARE_FAULT=present");
    }

    #[test]
    fn the_header_says_what_the_machine_said_about_its_session_and_adapters() {
        let lines = |machine: Machine| header("1", 2, &machine, |_| None)[3..6].to_vec();
        assert_eq!(
            lines(Machine { remote: true, glass_remote: Some(true), hardware_adapter: Some(false) }),
            ["remote session: yes", "glass session: remote", "hardware adapter: no"]
        );
        assert_eq!(
            lines(Machine { remote: false, glass_remote: Some(false), hardware_adapter: Some(true) }),
            ["remote session: no", "glass session: local", "hardware adapter: yes"]
        );
        assert_eq!(lines(Machine::default()), ["remote session: no", "glass session: unknown", "hardware adapter: unknown"]);
        let all = header("1", 2, &Machine::default(), |_| None);
        assert!(all[6].starts_with("simd: "), "{all:?}");
    }

    #[test]
    fn x86_simd_summary_reports_avx2_masked_v3_sse42_and_fallback() {
        assert_eq!(simd_summary_x86(|_| true), "avx2");
        assert_eq!(simd_summary_x86(|f| !matches!(f, "f16c" | "movbe")), "sse4.2 (avx2 blocked, missing: f16c, movbe)");
        assert_eq!(simd_summary_x86(|f| matches!(f, "sse4.2" | "cmpxchg16b" | "popcnt")), "sse4.2");
        assert_eq!(simd_summary_x86(|_| false), "fallback");
    }
}
