//! An `OPENSSL_ia32cap` left in the environment must not stop PdfCraft (#2916).
//!
//! aws-lc, the cryptography library behind digital signatures (through `aws-lc-rs`) and TLS,
//! reads `OPENSSL_ia32cap` when it detects the CPU's features on x86 and x86-64. A value that
//! asks for a feature the processor doesn't have makes it print "Fatal Error: HW capability
//! found: …, but HW capability requested: …" and call `abort()`. On Windows that is exit code
//! 0xC0000409 with no window, no message and nothing in the log. Tuning guides and other
//! programs leave the variable set for every program, so PdfCraft never started on those PCs
//! while other apps did.
//!
//! Two parts keep PdfCraft running:
//! - `.cargo/config.toml` builds aws-lc with `BORINGSSL_NO_STATIC_INITIALIZER`, so it detects
//!   the CPU when `CRYPTO_library_init` is called instead of in a static initializer before
//!   `main`.
//! - [`run_without_cpu_override`], the first thing each executable's `main` does, runs the
//!   program again without the variable. Then `main` calls `pdfcraft_sign::init_crypto`, so the
//!   CPU is detected at start as before, and every operation gets its fast code.
//!
//! Removing the variable from this process instead wouldn't work: aws-lc reads it through the C
//! runtime's `getenv`, whose copy of the environment `std::env::remove_var` doesn't change on
//! Windows, and the workspace has no `unsafe` to call the C runtime with.

use std::ffi::OsString;
use std::io::Write as _;

/// The variable aws-lc reads on x86 and x86-64.
pub const IA32CAP: &str = "OPENSSL_ia32cap";

/// Set in the program started again to the value it was started without, for its log.
pub const DROPPED: &str = "PDFCRAFT_DROPPED_OPENSSL_IA32CAP";

/// When `OPENSSL_ia32cap` is set: run this executable again, with the same arguments and
/// standard streams but without the variable. On Unix it takes this process's place (the process
/// id that was started is the program, so ending it ends the work) and this doesn't return;
/// elsewhere it is a second process, whose exit code this returns once it ends.
///
/// `None` when the variable isn't set, on processors aws-lc doesn't read it for (not x86), on
/// macOS (Finder hands files to the process it started, through Apple events, so a second one
/// would never get them), or when the program can't be started again. Then the caller carries
/// on: a value that asks for a missing CPU feature still stops it, at its first use of aws-lc.
pub fn run_without_cpu_override() -> Option<i32> {
    if !cfg!(any(target_arch = "x86", target_arch = "x86_64")) || cfg!(target_os = "macos") {
        return None;
    }
    let value = std::env::var_os(IA32CAP)?;
    let again = std::env::current_exe().and_then(|exe| run_again(&exe, std::env::args_os(), &value));
    match again {
        Ok(code) => code,
        Err(e) => {
            // No logger yet; unlike `eprintln!`, this never panics on a closed standard error.
            let _ = writeln!(std::io::stderr(), "{IA32CAP} is set to {}, and starting again without it failed: {e}", shown(&value));
            None
        }
    }
}

/// `exe` with the arguments `args` (the first of them the program's name, as the system gives
/// them) and without the variable, which was `value`.
fn without_the_override(exe: &std::path::Path, args: impl Iterator<Item = OsString>, value: &OsString) -> std::process::Command {
    let mut command = std::process::Command::new(exe);
    command.args(args.skip(1)).env_remove(IA32CAP).env(DROPPED, value);
    command
}

/// Replace this process with `exe`. Returns only when that fails, or with `Ok(None)` when this
/// process is already one that was started so.
///
/// Guard: replacing a process ends in a loop without end when what starts it sets the variable
/// again (a wrapper the system runs for the executable); it is done once.
#[cfg(unix)]
fn run_again(exe: &std::path::Path, args: impl Iterator<Item = OsString>, value: &OsString) -> std::io::Result<Option<i32>> {
    use std::os::unix::process::CommandExt as _;

    if std::env::var_os(DROPPED).is_some() {
        return Ok(None);
    }
    let mut args = args.peekable();
    let name = args.peek().cloned();
    let mut command = without_the_override(exe, args, value);
    if let Some(name) = name {
        command.arg0(name);
    }
    Err(command.exec())
}

/// Run `exe` and wait for it: its exit code. A process can't be replaced here.
#[cfg(not(unix))]
fn run_again(exe: &std::path::Path, args: impl Iterator<Item = OsString>, value: &OsString) -> std::io::Result<Option<i32>> {
    let status = without_the_override(exe, args, value).status()?;
    Ok(Some(status.code().unwrap_or(1)))
}

/// The value this program was started without, when [`run_without_cpu_override`] started it.
pub fn dropped() -> Option<String> {
    std::env::var_os(DROPPED).map(|v| shown(&v))
}

/// A value for a message: lossy where it isn't Unicode, and short.
fn shown(value: &OsString) -> String {
    value.to_string_lossy().chars().take(64).collect()
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use std::ffi::{OsStr, OsString};
    use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
    use std::process::Command;

    /// Set for the copy of this test program that replaces itself.
    const AGAIN: &str = "PDFCRAFT_TEST_RUN_AGAIN";

    /// Not a test of its own: what [`the_process_started_is_the_program_run_again`] starts.
    #[test]
    fn replaces_itself_when_told_to() {
        if std::env::var_os(AGAIN).is_none() {
            return;
        }
        let script = r#"printf 'pid=%s cap=%s dropped=%s arg=' $$ "${OPENSSL_ia32cap-unset}" "$PDFCRAFT_DROPPED_OPENSSL_IA32CAP"; printf %s "$1""#;
        let args = ["name", "-c", script, "sh"].map(OsString::from).into_iter().chain([OsString::from_vec(b"a \xff b".to_vec())]);
        let value = std::env::var_os(super::IA32CAP).unwrap();
        let back = super::run_again(std::path::Path::new("/bin/sh"), args, &value);
        assert_eq!(back.unwrap(), None);
        println!("stayed");
    }

    fn started(dropped: Option<&str>) -> (u32, Vec<u8>) {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", "--nocapture", "crypto_env::tests::replaces_itself_when_told_to"]);
        command.env(AGAIN, "1").env(super::IA32CAP, "0x400").env_remove(super::DROPPED);
        if let Some(value) = dropped {
            command.env(super::DROPPED, value);
        }
        let child = command.stdout(std::process::Stdio::piped()).spawn().unwrap();
        let pid = child.id();
        (pid, child.wait_with_output().unwrap().stdout)
    }

    /// The process that was started is the program run again: no child is left to outlive it.
    /// It has the arguments byte for byte and not the variable.
    #[test]
    fn the_process_started_is_the_program_run_again() {
        let (pid, out) = started(None);
        let expected = [format!("pid={pid} cap=unset dropped=0x400 arg=").as_bytes(), b"a \xff b"].concat();
        assert!(out.ends_with(&expected), "{}", String::from_utf8_lossy(&out));
        // It is never replaced twice, whatever sets the variable again.
        let (_, out) = started(Some("0x400"));
        assert!(String::from_utf8_lossy(&out).contains("stayed"), "{}", String::from_utf8_lossy(&out));
    }

    /// The arguments but the program's name, and the one change to the environment.
    #[test]
    fn the_program_is_run_again_without_the_variable() {
        let args = ["name", "--one", "two"].map(OsString::from).into_iter();
        let command = super::without_the_override(std::path::Path::new("/exe"), args, &OsString::from("0x400"));
        assert_eq!(command.get_args().collect::<Vec<_>>(), [OsStr::new("--one"), OsStr::new("two")]);
        let env: Vec<_> = command.get_envs().collect();
        assert!(env.contains(&(OsStr::new(super::IA32CAP), None)) && env.contains(&(OsStr::new(super::DROPPED), Some(OsStr::from_bytes(b"0x400")))));
    }
}
