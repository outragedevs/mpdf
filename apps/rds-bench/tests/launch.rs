//! `rds-bench launch`, the agent's starter: nothing starts before the go-ahead.

#![cfg(unix)]

use std::io::Write as _;
use std::process::{Command, Stdio};

fn launch(input: &str, marker: &std::path::Path) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rds-bench"))
        .args(["launch", "sh", "-c", &format!("echo started > '{}'", marker.display())])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn the_app_starts_only_after_go_and_its_pid_is_printed() {
    let marker = std::env::temp_dir().join(format!("rds-bench-launch-{}", std::process::id()));
    let _ = std::fs::remove_file(&marker);

    let refused = launch("", &marker);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("no go-ahead"));
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(!marker.exists(), "nothing may start without the go-ahead");

    let started = launch("go\n", &marker);
    assert!(started.status.success(), "{}", String::from_utf8_lossy(&started.stderr));
    let pid: u32 = String::from_utf8_lossy(&started.stdout).trim().parse().unwrap();
    assert!(pid > 0);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !marker.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(marker.exists(), "the app ran");
    std::fs::remove_file(&marker).unwrap();
}

#[test]
fn endless_input_without_a_line_end_is_refused() {
    let marker = std::env::temp_dir().join(format!("rds-bench-launch-long-{}", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    let mut child = Command::new(env!("CARGO_BIN_EXE_rds-bench"))
        .args(["launch", "sh", "-c", &format!("echo started > '{}'", marker.display())])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    // The starter stops reading after its cap; the rest of this write may fail with a broken pipe.
    let _ = input.write_all(&vec![b'g'; 1 << 20]);
    drop(input);
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no go-ahead"));
    assert!(!marker.exists());
}
