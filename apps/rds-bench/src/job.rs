//! One measurement run, as a file the Windows agent picks up from its queue folder.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::schedule::Plan;

/// What the agent does with the app once it is open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum JobKind {
    /// Turn the wheel over the page by the plan and record the counters.
    Scroll,
    /// Take a screenshot through mPDF's control channel with this CLI.
    Screenshot { control_cli: PathBuf },
}

/// One run: which app to start with which PDF, from which client, and what to measure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    /// Unique within the queue; names the job file and the results folder.
    pub id: String,
    /// Short label for the app under test, such as `mpdf`.
    pub app: String,
    pub exe: PathBuf,
    /// Arguments before the PDF path.
    pub args: Vec<String>,
    /// Environment variables set for the app.
    pub env: BTreeMap<String, String>,
    pub pdf: PathBuf,
    /// Process names whose counters belong to this app (an app may start helper processes).
    pub process_names: Vec<String>,
    /// The Remote Desktop client the session runs in, as a label.
    pub client: String,
    pub plan: Plan,
    pub kind: JobKind,
}

impl Job {
    /// The job's file name in the queue folder.
    pub fn file_name(&self) -> String {
        format!("{}.json", self.id)
    }
}

/// Whether `id` can name a job file and a run folder: letters, digits, `-`, `_` and `.`, not
/// starting with `.`.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && !id.starts_with('.') && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Job {
        Job {
            id: "mpdf-1".into(),
            app: "mpdf".into(),
            exe: PathBuf::from(r"C:\bench\mpdf.exe"),
            args: vec!["--zoom".into(), "100".into()],
            env: BTreeMap::from([("PDFCRAFT_LOG".into(), "info".into())]),
            pdf: PathBuf::from(r"C:\bench\bench.pdf"),
            process_names: vec!["mpdf".into()],
            client: "mstsc".into(),
            plan: Plan::default(),
            kind: JobKind::Screenshot { control_cli: PathBuf::from(r"C:\bench\mpdf-cli.exe") },
        }
    }

    #[test]
    fn a_job_round_trips_through_its_file() {
        let screenshot = sample();
        let scroll = Job { kind: JobKind::Scroll, ..sample() };
        for job in [screenshot, scroll] {
            let text = serde_json::to_string_pretty(&job).unwrap();
            let back: Job = serde_json::from_str(&text).unwrap();
            assert_eq!(back, job);
            assert_eq!(job.file_name(), "mpdf-1.json");
        }
    }
}
