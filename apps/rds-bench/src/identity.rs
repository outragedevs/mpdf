//! Which run a folder holds and what it measured: `run.json`, written by the agent when the run
//! starts. Runs are compared only when they measured the same setup, and never one run twice.

use std::collections::BTreeMap;
#[cfg(any(windows, test))]
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::schedule::Plan;

/// The file in a run folder.
pub const RUN_FILE: &str = "run.json";

/// `run.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunIdentity {
    /// Unique per run, also when two queues reuse a job id: the job id, the start time in UTC and
    /// the agent's process id.
    pub run_id: String,
    pub fingerprint: Fingerprint,
}

/// Everything about a run's setup that changes what it measures. Two runs compare only when
/// these are equal field by field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    pub app: String,
    /// The program as started, and the SHA-256 of its file.
    pub exe: String,
    pub exe_sha256: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// The PDF as the app opened it, absolute, and the SHA-256 of its file: mPDF reopens a
    /// document at the page and zoom it was left at, which it keeps by path.
    pub pdf: String,
    pub pdf_sha256: String,
    pub plan: Plan,
    /// The job's client label. The graphics mode the client negotiated is not part of it:
    /// Windows logs it (RdpCoreTS events 162 and 170) for the whole server without naming the
    /// session, so with a second session connected the newest event may be that session's.
    /// `tags.json` keeps the events for reading.
    pub client: String,
    pub os_build: Option<String>,
    /// The machine measured on, as [`host_id`]: two servers with the same build and screen may
    /// still render differently (one with a GPU, one without).
    pub host: String,
    /// The session's window station (`rdp-tcp#1`) and screen size.
    pub session: Option<String>,
    pub screen: [i32; 2],
    /// Keys held around each notch (`ctrl`: a zoom run) and the processors the app may use.
    /// Left out when not set, so runs from before these options keep their fingerprint.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modifiers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affinity: Option<u32>,
    /// Whether mPDF ran with its control channel open (a scroll job's `--control-cli`, or a
    /// screenshot job), which a run without it does not pay for.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub control: bool,
}

// The agent hashes and reads the codec; elsewhere these are built only for their tests.

/// A stable name for the machine that does not reveal it: the first 16 hex digits of the
/// SHA-256 of its Windows `MachineGuid`, which is unique per installation.
#[cfg(any(windows, test))]
pub fn host_id(machine_guid: &str) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(format!("rds-bench host {}", machine_guid.trim().to_ascii_lowercase()).as_bytes());
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// Largest file hashed; a reader's program or a test PDF is far smaller.
#[cfg(any(windows, test))]
const MAX_HASHED_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// The SHA-256 of a file, in lower-case hex, read in pieces. A file larger than
/// [`MAX_HASHED_BYTES`] is refused rather than hashed in part.
#[cfg(any(windows, test))]
pub fn sha256_file(path: &Path) -> Result<String, String> {
    use sha2::Digest as _;
    use std::io::Read as _;
    let file = std::fs::File::open(path).map_err(|e| format!("cannot read {} to hash it: {e}", path.display()))?;
    let mut reader = file.take(MAX_HASHED_BYTES.saturating_add(1));
    let mut total: u64 = 0;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buffer).map_err(|e| format!("cannot read {} to hash it: {e}", path.display()))?;
        let Some(chunk) = buffer.get(..n) else { break };
        if chunk.is_empty() {
            break;
        }
        total = total.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
        if total > MAX_HASHED_BYTES {
            return Err(format!("{} is larger than {} GiB; rds-bench does not hash it", path.display(), MAX_HASHED_BYTES >> 30));
        }
        hasher.update(chunk);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// The fields in which two fingerprints differ, by name.
/// Prefixes of the inherited variables that change how the measured programs run: mPDF's own
/// settings, wgpu's and WebView2's. None of them holds a secret.
#[cfg(any(windows, test))]
const MEASURED_ENV: [&str; 3] = ["PDFCRAFT_", "WGPU_", "WEBVIEW2_"];

/// Environment overrides `rds-bench` applies when launching a measured app: turns on the
/// diagnostics log by default for mPDF jobs so benchmark runs capture painter summaries, unless
/// the job explicitly sets `PDFCRAFT_DIAGNOSTICS` (in any ASCII case, canonicalized to
/// `PDFCRAFT_DIAGNOSTICS`). Other measured apps keep their job environment untouched so
/// fingerprints stay comparable with archived runs.
#[cfg(any(windows, test))]
pub fn launch_env(app: &str, job: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut env = job.clone();
    if app.eq_ignore_ascii_case("mpdf") {
        let explicit = env.iter().rfind(|(k, _)| k.eq_ignore_ascii_case("PDFCRAFT_DIAGNOSTICS")).map(|(_, v)| v.clone());
        env.retain(|k, _| !k.eq_ignore_ascii_case("PDFCRAFT_DIAGNOSTICS"));
        env.insert("PDFCRAFT_DIAGNOSTICS".to_owned(), explicit.unwrap_or_else(|| "1".to_owned()));
    }
    env
}

/// The variables the app sees that change the measurement: those it inherits with a
/// [`MEASURED_ENV`] prefix, with the job's own on top. Two runs with different inherited settings
/// then have different fingerprints, even from identical job files.
#[cfg(any(windows, test))]
pub fn effective_env(
    inherited: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
    job: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = inherited
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .filter(|(k, _)| MEASURED_ENV.iter().any(|p| k.to_ascii_uppercase().starts_with(p)))
        .collect();
    if job.contains_key("PDFCRAFT_DIAGNOSTICS") {
        env.retain(|k, _| !k.eq_ignore_ascii_case("PDFCRAFT_DIAGNOSTICS"));
    }
    env.extend(job.iter().map(|(k, v)| (k.clone(), v.clone())));
    env
}

pub fn differences(a: &Fingerprint, b: &Fingerprint) -> Vec<String> {
    let fields = |f: &Fingerprint| match serde_json::to_value(f) {
        Ok(serde_json::Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };
    let (a, b) = (fields(a), fields(b));
    let mut names: Vec<String> = a.keys().chain(b.keys()).cloned().collect();
    names.sort();
    names.dedup();
    names.into_iter().filter(|n| a.get(n) != b.get(n)).collect()
}

/// Why the runs (each with the folder it came from) cannot be compared as one group: a run id
/// given twice (one run copied to two folders), or a setup that differs from the first run's.
pub fn check_group(runs: &[(String, RunIdentity)]) -> Result<(), String> {
    let mut problems = Vec::new();
    for (i, (dir, run)) in runs.iter().enumerate() {
        if let Some((first, _)) = runs.iter().take(i).find(|(_, r)| r.run_id == run.run_id) {
            problems.push(format!("{dir} and {first} are the same run ({})", run.run_id));
        }
    }
    if let Some((first_dir, first)) = runs.first() {
        for (dir, run) in runs.iter().skip(1) {
            let differ = differences(&first.fingerprint, &run.fingerprint);
            if !differ.is_empty() {
                problems.push(format!("{dir} measured another setup than {first_dir}: {} differ", differ.join(", ")));
            }
        }
    }
    if problems.is_empty() { Ok(()) } else { Err(problems.join("; ")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fingerprint() -> Fingerprint {
        Fingerprint {
            app: "mpdf".into(),
            exe: "C:\\bench\\mpdf.exe".into(),
            exe_sha256: "ab".into(),
            args: vec![],
            env: BTreeMap::new(),
            pdf: "C:\\bench\\bench.pdf".into(),
            pdf_sha256: "cd".into(),
            plan: Plan::default(),
            client: "mstsc".into(),
            os_build: Some("10.0.26100.1742".into()),
            host: "0123456789abcdef".into(),
            session: Some("rdp-tcp#1".into()),
            screen: [1920, 1080],
            modifiers: vec![],
            affinity: None,
            control: false,
        }
    }

    fn run(id: &str, fingerprint: Fingerprint) -> (String, RunIdentity) {
        (format!("runs/{id}"), RunIdentity { run_id: id.into(), fingerprint })
    }

    #[test]
    fn a_group_must_share_its_setup_and_hold_each_run_once() {
        assert!(check_group(&[run("a", fingerprint()), run("b", fingerprint())]).is_ok());
        let twice = check_group(&[run("a", fingerprint()), run("a", fingerprint())]).unwrap_err();
        assert!(twice.contains("same run"), "{twice}");
        let mut other = fingerprint();
        other.env.insert("PDFCRAFT_RENDERER".into(), "cpu".into());
        other.screen = [1280, 720];
        let mixed = check_group(&[run("a", fingerprint()), run("b", other)]).unwrap_err();
        assert!(mixed.contains("env, screen differ"), "{mixed}");
        // A zoom run on one processor measures another setup than a scroll run on all of them.
        let limited = Fingerprint { modifiers: vec!["ctrl".into()], affinity: Some(1), ..fingerprint() };
        let mixed = check_group(&[run("a", fingerprint()), run("b", limited)]).unwrap_err();
        assert!(mixed.contains("affinity, modifiers differ"), "{mixed}");
        // A run with mPDF's control channel open measures another setup than one without it.
        let mixed = check_group(&[run("a", fingerprint()), run("b", Fingerprint { control: true, ..fingerprint() })]).unwrap_err();
        assert!(mixed.contains("control differ"), "{mixed}");
        // Unset, the new fields leave the fingerprint as runs before them wrote it.
        let text = serde_json::to_string(&fingerprint()).unwrap();
        assert!(!text.contains("control") && !text.contains("affinity") && !text.contains("modifiers"), "{text}");
    }

    #[test]
    fn files_hash_to_their_sha256() {
        let path = std::env::temp_dir().join(format!("rds-bench-hash-{}", std::process::id()));
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(sha256_file(&path).unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        std::fs::remove_file(&path).unwrap();
        assert!(sha256_file(&path).is_err());
    }

    #[test]
    fn inherited_measured_settings_are_part_of_the_fingerprint() {
        let inherited = [("PDFCRAFT_SCROLL_FPS", "0"), ("PDFCRAFT_LOG", "debug"), ("wgpu_backend", "dx12"), ("PATH", "C:\\x"), ("TOKEN", "s")]
            .map(|(k, v)| (k.into(), v.into()));
        let job = BTreeMap::from([("PDFCRAFT_LOG".to_owned(), "info".to_owned())]);
        let env = super::effective_env(inherited.into_iter(), &job);
        assert_eq!(
            env,
            BTreeMap::from([
                ("PDFCRAFT_LOG".to_owned(), "info".to_owned()),
                ("PDFCRAFT_SCROLL_FPS".to_owned(), "0".to_owned()),
                ("wgpu_backend".to_owned(), "dx12".to_owned()),
            ])
        );
    }

    #[test]
    fn launch_env_enables_diagnostics_and_matches_fingerprint() {
        let inherited = [("PDFCRAFT_DIAGNOSTICS", "0")].map(|(k, v)| (k.into(), v.into()));
        let empty = BTreeMap::new();
        let default_launch = super::launch_env("mpdf", &empty);
        assert_eq!(default_launch.get("PDFCRAFT_DIAGNOSTICS").map(String::as_str), Some("1"));
        let default_fp = super::effective_env(inherited.clone().into_iter(), &default_launch);
        assert_eq!(default_fp.get("PDFCRAFT_DIAGNOSTICS").map(String::as_str), Some("1"));

        let explicit_off = BTreeMap::from([("PDFCRAFT_DIAGNOSTICS".to_owned(), "0".to_owned())]);
        let off_launch = super::launch_env("mPDF", &explicit_off);
        assert_eq!(off_launch.get("PDFCRAFT_DIAGNOSTICS").map(String::as_str), Some("0"));
        let off_fp = super::effective_env(inherited.into_iter(), &off_launch);
        assert_eq!(off_fp.get("PDFCRAFT_DIAGNOSTICS").map(String::as_str), Some("0"));
        assert_ne!(default_fp, off_fp);

        // Case-insensitive job and inherited keys collapse to one canonical PDFCRAFT_DIAGNOSTICS entry.
        let lower_inherited = [("pdfcraft_diagnostics", "0")].map(|(k, v)| (k.into(), v.into()));
        let default_over_lower = super::effective_env(lower_inherited.into_iter(), &default_launch);
        assert_eq!(default_over_lower, BTreeMap::from([("PDFCRAFT_DIAGNOSTICS".to_owned(), "1".to_owned())]));

        let lower_off = BTreeMap::from([("pdfcraft_diagnostics".to_owned(), "0".to_owned())]);
        let lower_launch = super::launch_env("mpdf", &lower_off);
        assert_eq!(lower_launch, BTreeMap::from([("PDFCRAFT_DIAGNOSTICS".to_owned(), "0".to_owned())]));
        let upper_inherited = [("PDFCRAFT_DIAGNOSTICS", "1")].map(|(k, v)| (k.into(), v.into()));
        let lower_fp = super::effective_env(upper_inherited.into_iter(), &lower_launch);
        assert_eq!(lower_fp, BTreeMap::from([("PDFCRAFT_DIAGNOSTICS".to_owned(), "0".to_owned())]));
        assert_ne!(default_over_lower, lower_fp);

        // Non-mPDF readers (such as Acrobat) keep their environment untouched.
        assert!(super::launch_env("acrobat", &empty).is_empty());
    }

    #[test]
    fn the_host_id_is_stable_and_does_not_show_the_guid() {
        let a = super::host_id("6f1a2b3c-0000-4000-8000-123456789abc\r\n");
        assert_eq!(a, super::host_id("6F1A2B3C-0000-4000-8000-123456789ABC"));
        assert_eq!(a.len(), 16);
        assert!(!a.contains("6f1a"));
        assert_ne!(a, super::host_id("6f1a2b3c-0000-4000-8000-123456789abd"));
    }
}
