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
    pub pdf_sha256: String,
    pub plan: Plan,
    /// The job's client label and the graphics mode the session's client negotiated (the newest
    /// RdpCoreTS events 162 and 170), `None` when Windows logged none.
    pub client: String,
    pub codec: Option<String>,
    pub os_build: Option<String>,
    /// The session's window station (`rdp-tcp#1`) and screen size.
    pub session: Option<String>,
    pub screen: [i32; 2],
}

// The agent hashes and reads the codec; elsewhere these are built only for their tests.

/// Largest file hashed; a reader's program or a test PDF is far smaller.
#[cfg(any(windows, test))]
const MAX_HASHED_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// The SHA-256 of a file, in lower-case hex, read in pieces.
#[cfg(any(windows, test))]
pub fn sha256_file(path: &Path) -> Result<String, String> {
    use sha2::Digest as _;
    use std::io::Read as _;
    let file = std::fs::File::open(path).map_err(|e| format!("cannot read {} to hash it: {e}", path.display()))?;
    let mut reader = file.take(MAX_HASHED_BYTES);
    let mut hasher = sha2::Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buffer).map_err(|e| format!("cannot read {} to hash it: {e}", path.display()))?;
        let Some(chunk) = buffer.get(..n) else { break };
        if chunk.is_empty() {
            break;
        }
        hasher.update(chunk);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// The description of the newest event 162 (graphics protocol and AVC offered) and 170 (AVC 444
/// mode) in `wevtutil qe … /rd:true /f:text` output, newest first: what the client negotiated.
/// The event times are left out, so two runs over the same connection setup agree.
#[cfg(any(windows, test))]
pub fn codec(events: &str) -> Option<String> {
    let mut found: BTreeMap<&str, String> = BTreeMap::new();
    let mut id = None;
    let mut lines = events.lines();
    while let Some(line) = lines.next() {
        let line = line.trim().trim_matches('\0');
        if let Some(rest) = line.strip_prefix("Event ID:") {
            id = Some(rest.trim().trim_matches('\0').to_owned());
        } else if line.starts_with("Description:") {
            let text = lines.by_ref().map(|l| l.trim().replace('\0', "")).find(|l| !l.is_empty()).unwrap_or_default();
            for wanted in ["162", "170"] {
                if id.as_deref() == Some(wanted) {
                    found.entry(wanted).or_insert_with(|| text.clone());
                }
            }
            id = None;
        }
    }
    (!found.is_empty()).then(|| found.iter().map(|(id, text)| format!("{id}: {text}")).collect::<Vec<_>>().join(" | "))
}

/// The fields in which two fingerprints differ, by name.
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
            pdf_sha256: "cd".into(),
            plan: Plan::default(),
            client: "mstsc".into(),
            codec: Some("162: AVC available: 1".into()),
            os_build: Some("10.0.26100.1742".into()),
            session: Some("rdp-tcp#1".into()),
            screen: [1920, 1080],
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
    }

    #[test]
    fn the_codec_is_the_newest_description_of_each_event_without_times() {
        let events = "Event[0]\r\n  Event ID: 162\r\n  Date: 2026-12-04T18:20:10Z\r\n  Description: \r\nThe client supports version 0xA0600, AVC available: 1\0\r\n\r\n\
                      Event[1]\r\n  Event ID: 170\r\n  Description: \r\nAVC 444 mode: 1\r\n\r\n\
                      Event[2]\r\n  Event ID: 162\r\n  Description: \r\nThe client supports version 0xA0701, AVC available: 0\r\n";
        assert_eq!(codec(events).as_deref(), Some("162: The client supports version 0xA0600, AVC available: 1 | 170: AVC 444 mode: 1"));
        assert_eq!(codec(""), None);
    }

    #[test]
    fn files_hash_to_their_sha256() {
        let path = std::env::temp_dir().join(format!("rds-bench-hash-{}", std::process::id()));
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(sha256_file(&path).unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        std::fs::remove_file(&path).unwrap();
        assert!(sha256_file(&path).is_err());
    }
}
