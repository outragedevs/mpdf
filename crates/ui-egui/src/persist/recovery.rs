//! Autosave and crash recovery.
//!
//! While documents have unsaved changes, their working file is written every
//! `AUTOSAVE_SECS` to a recovery folder in the user's data directory. Each entry is
//! `<key>.pdf` plus `<key>.json` (name, original path, time). Saving, discarding or closing a
//! document removes its entry. At startup the app offers snapshots even when their metadata is
//! missing or damaged; those recover without an original path, so saving asks for a destination.
//! A recovered document's original path is only a suggestion: the folder is the user's, but
//! anyone who can write it can name any file in a sidecar, so the first Save after recovering
//! asks where, starting at that path, and later saves write where the user chose (#3923).
//!
//! Encrypted documents are stored encrypted (the working file is), so recovery never writes
//! plaintext of a protected document to disk.
//!
//! On Unix the folder is owner-only (`0o700`), so other accounts on the machine can't read the
//! snapshots of documents that aren't encrypted.
//!
//! A running instance holds an exclusively locked `instance-<pid>-<n>.lock` in the folder and
//! names it in the snapshots it writes, so a second instance can tell live autosaves from a
//! crash's leftovers and neither offers nor discards them (#2166). The OS releases the lock
//! when the process dies.

use std::collections::{HashMap, VecDeque};
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::thread::JoinHandle;

use crate::PdfCraftApp;

/// How often unsaved changes are written to the recovery folder.
pub const AUTOSAVE_SECS: f64 = 60.0;

/// Maximum time the UI thread waits for an in-flight background autosave when saving, closing,
/// flushing or shutting down, so a hung network share can never freeze the app indefinitely.
const AUTOSAVE_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// What a recovery entry records next to the PDF bytes.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RecoveryMeta {
    pub key: String,
    pub name: String,
    /// Where the document was saved before. After recovery the first Save offers it in the
    /// Save As dialog rather than writing it unasked (#3923).
    pub path: Option<String>,
    /// Seconds since the Unix epoch when the snapshot was taken.
    pub saved_at: u64,
    /// The bytes are encrypted; recovering asks for the password.
    pub encrypted: bool,
    /// The lock file of the instance that wrote the snapshot (see the module doc); missing in
    /// snapshots from before it.
    #[serde(default)]
    pub instance: Option<String>,
    /// The snapshot holds an already-initialized XFA form, so recovery must skip open-time XFA
    /// dataset import and opening scripts to preserve user edits.
    #[serde(default)]
    pub xfa_initialized: bool,
    /// A Fill & Sign signature/initials was placed since the last save, so the first save after
    /// recovery still asks whether to lock it (#2149).
    #[serde(default)]
    pub placed_signature: bool,
    /// Pending redaction save-naming state (`_Redacted` / avoiding overwrite of redacted files).
    #[serde(default)]
    pub redactions: crate::Redactions,
    /// The document has no saved on-disk baseline for `File ▸ Revert` until saved in this window.
    #[serde(default)]
    pub no_revert_base: bool,
    /// XFA scripts were disabled for this document after running past their budget.
    #[serde(default)]
    pub xfa_scripts_off: bool,
}

/// The recovery folder.
#[derive(Clone, Debug)]
pub struct RecoveryStore {
    dir: PathBuf,
    /// This instance's lock, held while it runs and shared by the store's clones (one store,
    /// one instance). Unset until [`claim`](Self::claim); `Some(None)` when claiming failed
    /// (the folder can't be written, or the platform has no file locks).
    lock: Arc<OnceLock<Option<InstanceLock>>>,
    /// Exclusive lock on `.recovery-prompt.lock` held while this instance is displaying or
    /// completing `Dialog::Recovery`. Released on prompt completion and on [`Self::release`].
    prompt_lock: Arc<Mutex<Option<PromptLock>>>,
    /// Completed once this store has tightened its portable folder ACL on Windows.
    /// `OnceLock` serializes concurrent writers so none can write confidential bytes before
    /// the first writer finishes restricting the directory.
    #[cfg(windows)]
    acl_checked: Arc<OnceLock<()>>,
}

/// An open, exclusively locked `instance-<pid>-<n>.lock` in the folder, released and removed
/// with the last clone of its store, or earlier by [`RecoveryStore::release`].
#[derive(Debug)]
struct InstanceLock {
    name: String,
    path: PathBuf,
    /// `None` once released.
    file: Mutex<Option<File>>,
}

impl InstanceLock {
    fn held(&self) -> bool {
        self.file.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    fn release(&self) {
        // Taking the file out can't leave it half-released, so a poisoned lock is still usable.
        let file = self.file.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(file) = file {
            let _ = file.unlock();
            drop(file);
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        self.release();
    }
}

/// An exclusive lock on `.recovery-prompt.lock` held while a window displays or completes
/// `Dialog::Recovery`, preventing concurrently opened windows from showing duplicate Recovery
/// dialogs for the same crash while allowing later windows to discover fresh crash leftovers.
#[derive(Debug)]
struct PromptLock {
    file: File,
}

impl Drop for PromptLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Handle to a detached one-shot thread cancelling a document's pending `--handoff` ack/bundle
/// after Undo returns it to clean, supporting bounded per-document waiting.
pub(crate) struct PendingHandoffCancel {
    doc: pdfcraft_engine::DocId,
    done: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl PendingHandoffCancel {
    fn is_done(&self) -> bool {
        *self.done.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait_until(&mut self, deadline: std::time::Instant) -> bool {
        let mut guard = self.done.0.lock().unwrap_or_else(PoisonError::into_inner);
        while !*guard {
            let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
                return false;
            };
            if remaining.is_zero() {
                return false;
            }
            let (next, result) = self.done.1.wait_timeout(guard, remaining).unwrap_or_else(PoisonError::into_inner);
            guard = next;
            if result.timed_out() && !*guard {
                return false;
            }
        }
        drop(guard);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        true
    }
}

/// Tells this process's stores apart: tests make several, and a dropped one's lock is free.
static CLAIMS: AtomicU64 = AtomicU64::new(0);
/// Monotonic suffix so recovery keys never collide if a document is edited, undone to clean, and
/// edited again within the same second.
static RECOVERY_KEYS: AtomicU64 = AtomicU64::new(0);

fn next_recovery_key(doc: pdfcraft_engine::DocId) -> String {
    format!("{}-{}-{}-{}", now_secs(), std::process::id(), doc.0, RECOVERY_KEYS.fetch_add(1, Ordering::Relaxed))
}

/// Cached current Windows user SID (`whoami /user`), resolved at most once per process so neither
/// `default_dir` nor `create_dir` spawns `whoami.exe` repeatedly.
#[cfg(windows)]
fn cached_user_sid() -> Option<&'static str> {
    static SID: OnceLock<Option<String>> = OnceLock::new();
    SID.get_or_init(|| pdfcraft_platform::owner_only::current_user_sid().ok()).as_deref()
}

impl RecoveryStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            lock: Arc::default(),
            prompt_lock: Arc::default(),
            #[cfg(windows)]
            acl_checked: Arc::new(OnceLock::new()),
        }
    }

    /// Create the folder if it is missing. On Unix only the owner may open it (mode 0700). On
    /// Windows, startup only creates the folder without spawning child processes on the UI thread;
    /// portable folders are tightened synchronously right before writing confidential recovery
    /// payloads via [`Self::create_dir_for_secret_write`], while installed copies already live
    /// inside the user's private `%LOCALAPPDATA%` profile.
    fn create_dir(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let open_to_others = std::fs::metadata(&self.dir).is_ok_and(|m| m.permissions().mode() & 0o077 != 0);
            if open_to_others && let Err(e) = std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700)) {
                static WARNED: std::sync::Once = std::sync::Once::new();
                WARNED.call_once(|| log::warn!("recovery folder {} can't be made owner-only: {e}", self.dir.display()));
            }
        }
        Ok(())
    }

    /// Marker file written inside a Windows portable `mPDFData\Recovery` folder once
    /// `restrict_dir_to_owner` has succeeded for the current host, user, and canonical path, so
    /// subsequent portable launches skip spawning `whoami.exe` / `powershell.exe` altogether.
    ///
    /// Because the workspace forbids `unsafe` Win32 FFI, verifying an ACL requires spawning system
    /// tools, which would otherwise re-run on every portable window start. Recording the verified
    /// host/user/path here strictly improves on creation-only tightening (it also catches a copied
    /// `mPDFData\Recovery` folder) without spawning helper processes on repeat launches; if another
    /// local user already has write access to the portable folder beside `mpdf.exe`, they already
    /// control the executable itself.
    #[cfg(windows)]
    const PORTABLE_ACL_MARKER: &'static str = ".acl-ok";

    #[cfg(windows)]
    fn portable_acl_marker_value(&self) -> String {
        let host = std::env::var("COMPUTERNAME").unwrap_or_default();
        let domain = std::env::var("USERDOMAIN").unwrap_or_default();
        let user = std::env::var("USERNAME").unwrap_or_default();
        let dir = std::fs::canonicalize(&self.dir).unwrap_or_else(|_| self.dir.clone());
        format!("v1|{host}|{domain}|{user}|{}\n", dir.display())
    }

    #[cfg(windows)]
    fn has_valid_portable_acl_marker(&self) -> bool {
        use std::io::Read as _;
        let path = self.dir.join(Self::PORTABLE_ACL_MARKER);
        let Ok(meta) = std::fs::symlink_metadata(&path) else { return false };
        if !meta.is_file() || meta.len() > 4096 {
            return false;
        }
        let mut buf = String::new();
        if File::open(&path).and_then(|f| f.take(4097).read_to_string(&mut buf)).is_err() {
            return false;
        }
        buf == self.portable_acl_marker_value()
    }

    /// On Windows in portable mode (`mPDFData\Recovery`), tighten both new and pre-existing
    /// folders to owner + SYSTEM once per store (skipping child processes completely when
    /// `.acl-ok` already records a successful pass for this host/user/folder). `OnceLock`
    /// serializes concurrent callers so a background startup pass and the first write never race.
    #[cfg(windows)]
    fn ensure_portable_acl(&self) {
        let portable_recovery = crate::portable::data_dir().is_some_and(|p| self.dir.starts_with(p));
        if portable_recovery {
            self.acl_checked.get_or_init(|| {
                if self.has_valid_portable_acl_marker() {
                    return;
                }
                let restricted = cached_user_sid()
                    .ok_or_else(|| std::io::Error::other("current user SID is unavailable"))
                    .and_then(|me| pdfcraft_platform::owner_only::restrict_dir_to_owner(&self.dir, me));
                match restricted {
                    Ok(()) => {
                        let marker = self.dir.join(Self::PORTABLE_ACL_MARKER);
                        let _ = crate::editing::write_atomically(&marker.to_string_lossy(), self.portable_acl_marker_value().as_bytes());
                    }
                    Err(e) => {
                        static WARNED: std::sync::Once = std::sync::Once::new();
                        WARNED.call_once(|| log::warn!("recovery folder {} can't be made owner-only: {e}", self.dir.display()));
                    }
                }
            });
        }
    }

    /// Ensure the recovery folder exists and—on Windows in portable mode (`mPDFData\Recovery`)—
    /// tighten both new and pre-existing folders to owner + SYSTEM synchronously BEFORE writing
    /// confidential PDF bytes or document paths (installed `%LOCALAPPDATA%\mPDF\Recovery` relies
    /// on Windows' per-user profile ACL and spawns zero child processes).
    fn create_dir_for_secret_write(&self) -> std::io::Result<()> {
        self.create_dir()?;
        #[cfg(windows)]
        self.ensure_portable_acl();
        Ok(())
    }

    /// Mark the folder as in use by a running instance (see the module doc). Without a lock
    /// (the folder can't be written, or the platform has no file locks) snapshots are written
    /// and offered as before.
    pub fn claim(&self) {
        self.lock.get_or_init(|| {
            if let Err(e) = self.create_dir() {
                log::warn!("recovery folder {} can't be made: {e}", self.dir.display());
                return None;
            }
            #[cfg(windows)]
            if crate::portable::data_dir().is_some_and(|p| self.dir.starts_with(p))
                && self.acl_checked.get().is_none()
                && !self.has_valid_portable_acl_marker()
            {
                let store = self.clone();
                let _ = std::thread::Builder::new().name("recovery-acl".into()).spawn(move || {
                    store.ensure_portable_acl();
                });
            }
            let now_ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
            let mut last_err = None;
            for _ in 0..16 {
                let name = format!("instance-{}-{now_ns}-{}.lock", std::process::id(), CLAIMS.fetch_add(1, Ordering::Relaxed));
                let path = self.dir.join(&name);
                match File::options().read(true).write(true).create_new(true).open(&path) {
                    Ok(file) => match file.try_lock() {
                        Ok(()) => return Some(InstanceLock { name, path, file: Mutex::new(Some(file)) }),
                        Err(TryLockError::WouldBlock) => {
                            let _ = std::fs::remove_file(&path);
                            last_err = Some(std::io::Error::new(std::io::ErrorKind::WouldBlock, "held by another instance"));
                            break;
                        }
                        Err(TryLockError::Error(e)) => {
                            let _ = std::fs::remove_file(&path);
                            last_err = Some(e);
                            break;
                        }
                    },
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        last_err = Some(e);
                        continue;
                    }
                    Err(e) => {
                        last_err = Some(e);
                        break;
                    }
                }
            }
            if let Some(e) = last_err {
                log::warn!("recovery folder {} can't be claimed: {e}", self.dir.display());
            }
            None
        });
        self.sweep_stale();
    }

    /// Try to claim the folder-wide `.recovery-prompt.lock` without blocking so only one window
    /// presents `Dialog::Recovery` at a time. Never unlinks the lock file, avoiding unlink races
    /// across concurrent startups.
    fn try_claim_prompt_lock(&self) -> bool {
        let mut slot = self.prompt_lock.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_some() {
            return true;
        }
        let path = self.dir.join(".recovery-prompt.lock");
        let Ok(file) = File::options().read(true).write(true).create(true).truncate(false).open(&path) else {
            return true;
        };
        match file.try_lock() {
            Ok(()) => {
                *slot = Some(PromptLock { file });
                true
            }
            Err(TryLockError::WouldBlock) => false,
            Err(TryLockError::Error(_)) => true,
        }
    }

    /// Release this store's `.recovery-prompt.lock` if held.
    fn release_prompt_lock(&self) {
        let _ = self.prompt_lock.lock().unwrap_or_else(PoisonError::into_inner).take();
    }

    /// Remove stale leftovers left behind by killed processes or RDS logoffs:
    /// - `open-ack-*.txt` markers older than 1 hour,
    /// - dead `instance-*.lock` files whose exclusive lock is no longer held,
    /// - atomic-save staging temp files (`.*.pdfcraft-*.tmp` / `.*.pdfcraft-tmp`) older than 1 hour.
    pub fn sweep_stale(&self) {
        self.sweep_stale_older_than(std::time::Duration::from_secs(3600));
    }

    fn sweep_stale_older_than(&self, max_age: std::time::Duration) {
        let Ok(dir) = std::fs::read_dir(&self.dir) else { return };
        let now = std::time::SystemTime::now();
        let own_name = self.own_lock().map(|l| l.name.as_str());
        for entry in dir.flatten() {
            let path = entry.path();
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let Some(name) = path.file_name().and_then(std::ffi::OsStr::to_str) else { continue };
            if name.starts_with("instance-") && name.ends_with(".lock") {
                if own_name == Some(name) {
                    continue;
                }
                // Only sweep lock files older than `max_age` so a concurrently starting window's
                // freshly created lock file is never unlinked in the brief window before `try_lock`.
                let old_enough = entry
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|mtime| now.duration_since(mtime).ok())
                    .is_some_and(|age| age >= max_age);
                if old_enough
                    && let Ok(file) = File::options().read(true).write(true).open(&path)
                    && file.try_lock().is_ok()
                {
                    let _ = file.unlock();
                    drop(file);
                    let _ = std::fs::remove_file(&path);
                }
                continue;
            }
            let is_open_ack = Self::is_open_ack_name(name);
            let is_staging_tmp =
                name.starts_with('.') && (name.ends_with(".pdfcraft-tmp") || (name.contains(".pdfcraft-") && name.ends_with(".tmp")));
            if (is_open_ack || is_staging_tmp)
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

    /// Let the folder go while this instance still runs, keeping every snapshot: a second
    /// instance then offers them as a crash's leftovers. For a restart, whose next process
    /// recovers what this one leaves unsaved. Snapshots written after this name no instance.
    /// A store never claimed can't claim afterwards.
    pub fn release(&self) {
        self.release_prompt_lock();
        match self.lock.get() {
            Some(Some(lock)) => lock.release(),
            Some(None) => {}
            None => {
                let _ = self.lock.set(None);
            }
        }
    }

    fn own_lock(&self) -> Option<&InstanceLock> {
        self.lock.get().and_then(Option::as_ref).filter(|l| l.held())
    }

    /// The name of this instance's lock file, for the snapshots it writes.
    pub fn instance(&self) -> Option<String> {
        self.own_lock().map(|l| l.name.clone())
    }

    /// Whether the named peer instance lock file is positively known to have exited (either
    /// cleanly unlinked or unlocked on disk). Returns `false` when `instance` is `None`, invalid,
    /// belongs to this store itself, is still locked, or cannot be checked reliably.
    pub fn is_instance_definitely_exited(&self, instance: Option<&str>) -> bool {
        let Some(name) = instance else { return false };
        if self.own_lock().is_some_and(|l| l.name == name) {
            return false;
        }
        let plain = name.starts_with("instance-")
            && name.ends_with(".lock")
            && !name.contains("..")
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
        if !plain {
            return false;
        }
        let path = self.dir.join(name);
        match File::options().read(true).write(true).open(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(_) => false,
            Ok(file) => match file.try_lock() {
                Ok(()) => {
                    let _ = file.unlock();
                    drop(file);
                    let _ = std::fs::remove_file(&path);
                    true
                }
                Err(_) => false,
            },
        }
    }

    /// Whether `meta` was written by another instance that is still running. A lock file that
    /// is no longer held is a crash's leftover and is removed. The name comes from the sidecar,
    /// which is untrusted, so only a plain `instance-….lock` name in the folder is looked at.
    fn written_by_a_live_instance(&self, meta: &RecoveryMeta) -> bool {
        self.instance_lock_is_live(meta.instance.as_deref(), false)
    }

    fn instance_lock_is_live(&self, instance: Option<&str>, treat_own_as_live: bool) -> bool {
        let Some(name) = instance else { return false };
        if self.own_lock().is_some_and(|l| l.name == name) {
            return treat_own_as_live;
        }
        let plain = name.starts_with("instance-")
            && name.ends_with(".lock")
            && !name.contains("..")
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
        if !plain {
            return false;
        }
        let path = self.dir.join(name);
        let Ok(file) = File::options().read(true).write(true).open(&path) else { return false };
        match file.try_lock() {
            Err(TryLockError::WouldBlock) => true,
            Ok(()) => {
                let _ = file.unlock();
                drop(file);
                let _ = std::fs::remove_file(&path);
                false
            }
            // Can't tell (no file locks here): offered, as before.
            Err(TryLockError::Error(_)) => false,
        }
    }

    /// `Recovery` in the portable data folder in portable mode ([`crate::portable`]), otherwise
    /// the platform's per-user data folder: `~/Library/Application Support/mPDF/Recovery`
    /// (macOS) or `%LOCALAPPDATA%\mPDF\Recovery` (Windows).
    ///
    /// Portable mode is single-user by design (`mPDFData` holds settings, logs and digital IDs);
    /// [`create_dir`](Self::create_dir) restricts the folder to the current user (mode 0700 on
    /// Unix, owner + SYSTEM ACL on Windows) so other accounts cannot read snapshots. Multi-user
    /// RDS hosts should use the installed layout (`%LOCALAPPDATA%\mPDF\Recovery`).
    pub fn default_dir() -> Option<PathBuf> {
        if let Some(dir) = crate::portable::data_dir() {
            return Some(dir.join("Recovery"));
        }
        let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        if cfg!(target_os = "macos") {
            env("HOME").map(|h| h.join("Library/Application Support/mPDF/Recovery"))
        } else {
            env("LOCALAPPDATA").map(|d| d.join("mPDF").join("Recovery"))
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

impl RecoveryStore {
    /// Write (or replace) an entry. The PDF is written before its metadata, both atomically, so
    /// a listed entry always has complete bytes.
    pub fn write(&self, meta: &RecoveryMeta, bytes: &[u8]) -> std::io::Result<()> {
        self.create_dir_for_secret_write()?;
        crate::editing::write_atomically(&self.dir.join(format!("{}.pdf", meta.key)).to_string_lossy(), bytes)?;
        let json = serde_json::to_vec_pretty(meta).map_err(std::io::Error::other)?;
        crate::editing::write_atomically(&self.dir.join(format!("{}.json", meta.key)).to_string_lossy(), &json)
    }

    /// Whether either the `.pdf` or `.json` file for snapshot `key` still exists on disk.
    fn has_snapshot_files(&self, key: &str) -> bool {
        if Self::is_handoff_name(key) {
            return self.has_handoff(key);
        }
        self.dir.join(format!("{key}.pdf")).exists() || self.dir.join(format!("{key}.json")).exists()
    }

    pub fn remove(&self, key: &str) {
        if Self::is_handoff_name(key) {
            self.remove_handoff(key);
            return;
        }
        let _ = std::fs::remove_file(self.dir.join(format!("{key}.json")));
        let _ = std::fs::remove_file(self.dir.join(format!("{key}.pdf")));
    }

    /// Snapshots, newest first, leaving out what another running instance is autosaving (and any
    /// in-flight handoff bundles owned by a live instance; handoff bundles orphaned by a crashed
    /// parent are surfaced so the user can recover or discard them).
    /// Listing never removes a snapshot; missing metadata uses the file name.
    pub fn list(&self) -> Vec<RecoveryMeta> {
        let Ok(dir) = std::fs::read_dir(&self.dir) else { return Vec::new() };
        let mut out = Vec::new();
        for entry in dir.flatten() {
            let path = entry.path();
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let ext = path.extension().and_then(std::ffi::OsStr::to_str);
            let Some(key) = path.file_stem().and_then(std::ffi::OsStr::to_str) else { continue };
            if ext == Some("pdf") {
                let meta = read_meta(&path.with_extension("json")).and_then(|m| {
                    if m.key == key { Ok(m) } else { Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "snapshot key mismatch")) }
                });
                out.push(meta.unwrap_or_else(|e| {
                    log::warn!("recovering snapshot without metadata: {}: {e}", path.display());
                    let saved_at = entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_secs());
                    RecoveryMeta {
                        key: key.to_string(),
                        name: format!("{key}.pdf"),
                        path: None,
                        saved_at,
                        // This is only a display hint; opening the PDF still detects encryption.
                        encrypted: false,
                        instance: None,
                        xfa_initialized: false,
                        placed_signature: false,
                        redactions: crate::Redactions::default(),
                        no_revert_base: false,
                        xfa_scripts_off: false,
                    }
                }));
            } else if ext == Some("bin") && Self::is_handoff_name(key) {
                let handoff_meta = read_handoff_meta(&path.with_extension("meta")).ok();
                if handoff_meta.as_ref().is_some_and(|m| self.instance_lock_is_live(m.instance.as_deref(), true)) {
                    continue;
                }
                let saved_at = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs());
                let (name, orig_path, placed_signature, redactions, xfa_scripts_off) = match handoff_meta {
                    Some(m) => (m.name, m.path, m.placed_signature, m.redactions, m.xfa_scripts_off),
                    None => (format!("{key}.pdf"), None, false, crate::Redactions::default(), false),
                };
                out.push(RecoveryMeta {
                    key: key.to_string(),
                    name,
                    path: orig_path,
                    saved_at,
                    encrypted: false,
                    instance: None,
                    xfa_initialized: true,
                    placed_signature,
                    redactions,
                    no_revert_base: true,
                    xfa_scripts_off,
                });
            }
        }
        out.retain(|m| !self.written_by_a_live_instance(m));
        out.sort_by_key(|m| std::cmp::Reverse(m.saved_at));
        out
    }

    /// Always rewrite `meta`'s sidecar atomically (for instance when this instance adopts a
    /// crashed session's snapshot so newly opened windows see our live lock and don't offer the
    /// same document again). The PDF is untouched.
    pub fn adopt_meta(&self, meta: &RecoveryMeta) {
        if Self::is_handoff_name(&meta.key) {
            return;
        }
        let path = self.dir.join(format!("{}.json", meta.key));
        let written = serde_json::to_vec_pretty(meta)
            .map_err(std::io::Error::other)
            .and_then(|json| crate::editing::write_atomically(&path.to_string_lossy(), &json));
        if let Err(e) = written {
            log::warn!("couldn't update recovery metadata {}: {e}", path.display());
        }
    }

    /// Rewrite `meta`'s sidecar when it is missing, unreadable or names another key (a snapshot
    /// recovered without metadata), so damaged metadata doesn't stay behind. The PDF is untouched.
    pub fn repair_meta(&self, meta: &RecoveryMeta) {
        if Self::is_handoff_name(&meta.key) {
            return;
        }
        let path = self.dir.join(format!("{}.json", meta.key));
        let readable = read_meta(&path).is_ok_and(|m| m.key == meta.key);
        if readable {
            return;
        }
        self.adopt_meta(meta);
    }

    ///
    /// Only a regular file is read, and no more than it held when it was opened: anyone who can
    /// write the recovery folder can put a FIFO there, which would hold the read forever, or a
    /// link to a device such as `/dev/zero`, which never ends (#3923). Snapshots have no size
    /// limit of their own, as autosave writes whatever the document holds; orphaned handoff
    /// bundles enforce [`MAX_HANDOFF_BYTES`].
    pub fn read(&self, key: &str) -> std::io::Result<Vec<u8>> {
        use std::io::Read;
        if Self::is_handoff_name(key) {
            let path = self.dir.join(format!("{key}{HANDOFF_BIN_END}"));
            let meta = std::fs::symlink_metadata(&path)?;
            if !meta.is_file() {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "handoff entry is not a regular file"));
            }
            let len = meta.len();
            if len > MAX_HANDOFF_BYTES {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "handoff document is too large"));
            }
            let mut bytes = Vec::new();
            File::open(&path)?.take(len.saturating_add(1)).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > len {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "handoff document grew while it was read"));
            }
            return Ok(bytes);
        }
        let path = self.dir.join(format!("{key}.pdf"));
        let meta = std::fs::metadata(&path)?;
        if !meta.is_file() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "the recovery snapshot is not a regular file"));
        }
        let len = meta.len();
        let mut bytes = Vec::new();
        File::open(&path)?.take(len.saturating_add(1)).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > len {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "the recovery snapshot grew while it was read"));
        }
        Ok(bytes)
    }

    /// Remove every entry (clean quit, or "Discard all"), and metadata left without a snapshot.
    pub fn clear(&self) {
        for m in self.list() {
            self.remove(&m.key);
        }
        let Ok(dir) = std::fs::read_dir(&self.dir) else { return };
        for entry in dir.flatten() {
            let path = entry.path();
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let ext = path.extension().and_then(std::ffi::OsStr::to_str);
            // Only sidecars whose payload is gone: they hold no document content.
            let orphan_json = ext == Some("json") && !path.with_extension("pdf").exists();
            let orphan_handoff_meta = ext == Some("meta")
                && path.file_stem().and_then(std::ffi::OsStr::to_str).is_some_and(Self::is_handoff_name)
                && !path.with_extension("bin").exists()
                && !read_handoff_meta(&path).ok().is_some_and(|m| self.instance_lock_is_live(m.instance.as_deref(), true));
            if orphan_json || orphan_handoff_meta {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

/// How the lists of saved documents to open after a restart are named in the recovery folder: this
/// prefix, an identifier of the restart, and [`RESTART_FILES_END`]. Each restart writes its own,
/// and the process it starts is told which, so two windows restarting at once, or another launch
/// meanwhile, never take or overwrite another's.
const RESTART_FILES_START: &str = "open-after-restart-";
const RESTART_FILES_END: &str = ".list";

/// The most a list may hold: a JSON list of paths, far shorter for any real set of tabs; anything
/// longer is not one of ours.
const MAX_RESTART_FILES_BYTES: u64 = 1 << 20;

const OPEN_ACK_START: &str = "open-ack-";
const OPEN_ACK_END: &str = ".txt";
const MAX_OPEN_ACK_BYTES: u64 = 128;

const HANDOFF_START: &str = "handoff-";
const HANDOFF_BIN_END: &str = ".bin";
const HANDOFF_META_END: &str = ".meta";
const MAX_HANDOFF_NAME_LEN: usize = 96;
/// Maximum PDF payload allowed in a one-shot `--handoff` bundle (checked on both write and read so
/// a planted or oversized file cannot exhaust memory before the app reports an error).
pub const MAX_HANDOFF_BYTES: u64 = 256 * 1024 * 1024;

/// Metadata written alongside the working PDF bytes when handing off an unsaved or pathless
/// non-encrypted tab to a newly spawned window (`--handoff <name>`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HandoffMeta {
    /// Display title for the tab (original filename or untitled name).
    pub name: String,
    /// Original file path on disk, if any. Always treated as a Save-As suggestion until confirmed
    /// (`recovered_paths`, #3923), so an untrusted sidecar can never overwrite an arbitrary file.
    pub path: Option<String>,
    /// Whether the handed-off document had unsaved edits.
    pub dirty: bool,
    /// Whether a Fill & Sign signature/initials was placed since the last save, so the child still
    /// asks whether to lock it on first save (#2149).
    #[serde(default)]
    pub placed_signature: bool,
    /// Pending redaction save-naming state (`_Redacted` / avoiding overwrite of redacted files).
    #[serde(default)]
    pub redactions: crate::Redactions,
    /// The lock file of the parent instance that staged this handoff bundle, so live transfers are
    /// ignored by `list()`/`clear()` while bundles orphaned by a crashed parent are surfaced for
    /// recovery or cleanup.
    #[serde(default)]
    pub instance: Option<String>,
    /// XFA scripts were disabled for this document after running past their budget.
    #[serde(default)]
    pub xfa_scripts_off: bool,
}

/// Status of a one-shot open confirmation between a parent window and a newly spawned child.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenAckState {
    /// The child has not yet confirmed whether the file opened.
    Pending,
    /// The child opened the file successfully (with the content fingerprint of the bytes it read);
    /// the ack file has been removed.
    Opened(Option<String>),
    /// The child failed or cancelled opening; the ack file has been removed.
    Failed,
}

/// Outcome of [`RecoveryStore::commit_open_ack_if_pending`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenAckCommit {
    /// The marker was `"pending"` and has been transitioned atomically to `"ok"`.
    Committed,
    /// The source window explicitly marked the handoff `"cancel"`; the marker has been removed
    /// and the caller may discard the handoff bundle as well.
    Cancelled,
    /// The marker was missing, unreadable, or in another state (e.g. swept > 1 h after a crash);
    /// the caller should abort without deleting the handoff bundle so no copy of unsaved work is
    /// lost.
    Missing,
}

/// Whether `name` is one [`RecoveryStore::write_restart_files`] could have given: a plain file name
/// in the recovery folder, so a name from the command line never reads or removes another file.
fn is_restart_list_name(name: &str) -> bool {
    name.strip_prefix(RESTART_FILES_START)
        .and_then(|rest| rest.strip_suffix(RESTART_FILES_END))
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

impl RecoveryStore {
    /// Write down `paths`, the saved documents open when the window was lost, for the process the
    /// restart starts to open ([`Self::take_restart_files`]), and give the list's name, which that
    /// process is told. Best effort: a failure costs reopening them by hand, never work. An empty
    /// list writes nothing and gives no name.
    pub fn write_restart_files(&self, paths: &[String]) -> std::io::Result<Option<String>> {
        if paths.is_empty() {
            return Ok(None);
        }
        self.create_dir_for_secret_write()?;
        let id = format!("{}-{}-{}", now_secs(), std::process::id(), CLAIMS.fetch_add(1, Ordering::Relaxed));
        let name = format!("{RESTART_FILES_START}{id}{RESTART_FILES_END}");
        let json = serde_json::to_vec(paths).map_err(std::io::Error::other)?;
        crate::editing::write_atomically(&self.dir.join(&name).to_string_lossy(), &json)?;
        Ok(Some(name))
    }

    /// The paths [`Self::write_restart_files`] wrote down under `name`, once: the list is removed
    /// as it is read. Only a name it could have given is used, and only a regular file of at most
    /// [`MAX_RESTART_FILES_BYTES`] is read, as for the sidecars; anything else gives nothing.
    pub fn take_restart_files(&self, name: &str) -> Vec<String> {
        use std::io::Read;
        if !is_restart_list_name(name) {
            log::warn!("not a list of files to open after a restart: {name}");
            return Vec::new();
        }
        let path = self.dir.join(name);
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            log::warn!("the files to open after the restart are not listed in {}", path.display());
            return Vec::new();
        };
        let read = (|| {
            if !meta.is_file() || meta.len() > MAX_RESTART_FILES_BYTES {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "not a list this app wrote"));
            }
            let mut bytes = Vec::new();
            File::open(&path)?.take(MAX_RESTART_FILES_BYTES).read_to_end(&mut bytes)?;
            serde_json::from_slice::<Vec<String>>(&bytes).map_err(std::io::Error::other)
        })();
        if meta.is_file() {
            let _ = std::fs::remove_file(&path);
        }
        read.unwrap_or_else(|e| {
            log::warn!("the files to open after a restart couldn't be read: {e}");
            Vec::new()
        })
    }

    /// Whether `name` is a valid plain filename created by [`Self::create_open_ack`].
    pub fn is_open_ack_name(name: &str) -> bool {
        name.strip_prefix(OPEN_ACK_START)
            .and_then(|rest| rest.strip_suffix(OPEN_ACK_END))
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    }

    /// Create a one-shot confirmation marker in the private recovery folder for a child window
    /// that is about to open a tab moved from this window.
    pub fn create_open_ack(&self) -> std::io::Result<String> {
        self.create_dir()?;
        let id = format!("{}-{}-{}", now_secs(), std::process::id(), CLAIMS.fetch_add(1, Ordering::Relaxed));
        let name = format!("{OPEN_ACK_START}{id}{OPEN_ACK_END}");
        let path = self.dir.join(&name);
        crate::editing::write_atomically(&path.to_string_lossy(), b"pending")?;
        Ok(name)
    }

    /// Deterministic 192-bit content fingerprint (`len` + two independent 64-bit hashes) so a
    /// parent window can confirm a newly spawned child opened the exact same PDF bytes before
    /// closing the source tab.
    pub fn content_fingerprint(bytes: &[u8]) -> String {
        let mut h1: u64 = 0xcbf29ce484222325;
        let mut h2: u64 = 0x84222325cbf29ce4;
        for &b in bytes {
            h1 ^= u64::from(b);
            h1 = h1.wrapping_mul(0x100000001b3);
            h2 = h2.wrapping_mul(0x9e3779b97f4a7c15).wrapping_add(u64::from(b) ^ 0xa5);
        }
        format!("{:x}-{h1:016x}-{h2:016x}", bytes.len())
    }

    /// Record whether the child window opened its document (`ok`) in the one-shot marker `name`,
    /// optionally including the [`Self::content_fingerprint`] of the opened bytes.
    pub fn write_open_ack(&self, name: &str, ok: bool) {
        self.write_open_ack_with_fingerprint(name, ok, None);
    }

    /// Variant of [`Self::write_open_ack`] carrying the content fingerprint of the opened bytes.
    pub fn write_open_ack_with_fingerprint(&self, name: &str, ok: bool, fingerprint: Option<&str>) {
        if !Self::is_open_ack_name(name) {
            return;
        }
        let path = self.dir.join(name);
        // Only update an existing regular marker file created by the parent.
        let Ok(meta) = std::fs::symlink_metadata(&path) else { return };
        if !meta.is_file() {
            return;
        }
        let payload = if ok {
            match fingerprint.filter(|fp| !fp.is_empty() && fp.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')) {
                Some(fp) => format!("ok:{fp}"),
                None => "ok".to_owned(),
            }
        } else {
            "err".to_owned()
        };
        if let Err(e) = crate::editing::write_atomically(&path.to_string_lossy(), payload.as_bytes()) {
            log::warn!("couldn't write open confirmation {name}: {e}");
        }
    }

    /// Poll a one-shot confirmation marker written by [`Self::write_open_ack`]. Removes the marker
    /// once it reaches [`OpenAckState::Opened`] or [`OpenAckState::Failed`].
    pub fn poll_open_ack(&self, name: &str) -> OpenAckState {
        use std::io::Read;
        if !Self::is_open_ack_name(name) {
            return OpenAckState::Failed;
        }
        let path = self.dir.join(name);
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            return OpenAckState::Failed;
        };
        if !meta.is_file() || meta.len() > MAX_OPEN_ACK_BYTES {
            let _ = std::fs::remove_file(&path);
            return OpenAckState::Failed;
        }
        let mut buf = String::new();
        let Ok(file) = File::open(&path) else {
            return OpenAckState::Pending;
        };
        let locked = match file.try_lock_shared() {
            Ok(()) => true,
            Err(TryLockError::WouldBlock) => return OpenAckState::Pending,
            Err(TryLockError::Error(_)) => false,
        };
        let read_ok = (&file).take(MAX_OPEN_ACK_BYTES).read_to_string(&mut buf).is_ok();
        if locked {
            let _ = file.unlock();
        }
        drop(file);
        if !read_ok {
            return OpenAckState::Pending;
        }
        let trimmed = buf.trim();
        if trimmed == "ok" {
            let _ = std::fs::remove_file(&path);
            OpenAckState::Opened(None)
        } else if let Some(fp) = trimmed.strip_prefix("ok:") {
            let _ = std::fs::remove_file(&path);
            OpenAckState::Opened(Some(fp.to_owned()))
        } else if trimmed == "pending" {
            OpenAckState::Pending
        } else {
            let _ = std::fs::remove_file(&path);
            OpenAckState::Failed
        }
    }

    /// Remove an unconsumed confirmation marker (on spawn failure, timeout or exit).
    pub fn remove_open_ack(&self, name: &str) {
        if !Self::is_open_ack_name(name) {
            return;
        }
        let path = self.dir.join(name);
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            let _ = std::fs::remove_file(&path);
        }
    }

    /// Mark an in-flight handoff confirmation marker as cancelled by the source window (e.g. the
    /// user closed the source tab and chose "Don't save" after the child started), so a child that
    /// already read the bundle aborts before committing (and cleans up any recovery snapshot it
    /// wrote). Serialized with [`Self::commit_open_ack_if_pending`] via an exclusive file lock.
    pub fn cancel_open_ack(&self, name: &str) {
        use std::io::{Read, Seek, SeekFrom, Write};
        if !Self::is_open_ack_name(name) {
            return;
        }
        let path = self.dir.join(name);
        if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            return;
        }
        let Ok(mut file) = File::options().read(true).write(true).open(&path) else { return };
        let locked = file.lock().is_ok();
        let mut buf = String::new();
        let _ = (&file).take(MAX_OPEN_ACK_BYTES).read_to_string(&mut buf);
        if buf.trim() == "pending" && file.seek(SeekFrom::Start(0)).is_ok() && file.set_len(0).is_ok() && file.write_all(b"cancel\n").is_ok() {
            let _ = file.sync_all();
        }
        if locked {
            let _ = file.unlock();
        }
    }

    /// Atomically transition an open-confirmation marker from `"pending"` to `"ok:<fp>"` (or
    /// `"ok"`), serialized against [`Self::cancel_open_ack`] with an exclusive file lock.
    /// Distinguishes an explicit `"cancel"` ([`OpenAckCommit::Cancelled`]) from a missing/swept
    /// marker ([`OpenAckCommit::Missing`]) so callers only delete the source handoff bundle on an
    /// explicit cancellation.
    pub fn commit_open_ack_if_pending(&self, name: &str, fingerprint: Option<&str>) -> OpenAckCommit {
        use std::io::{Read, Seek, SeekFrom, Write};
        if !Self::is_open_ack_name(name) {
            return OpenAckCommit::Missing;
        }
        let path = self.dir.join(name);
        if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            return OpenAckCommit::Missing;
        }
        let Ok(mut file) = File::options().read(true).write(true).open(&path) else {
            return OpenAckCommit::Missing;
        };
        let locked = file.lock().is_ok();
        let mut buf = String::new();
        let _ = (&file).take(MAX_OPEN_ACK_BYTES).read_to_string(&mut buf);
        let state = buf.trim();
        let outcome = if state == "pending" {
            let payload = match fingerprint {
                Some(fp) if !fp.is_empty() => format!("ok:{fp}\n"),
                _ => "ok\n".to_owned(),
            };
            if file.seek(SeekFrom::Start(0)).is_ok() && file.set_len(0).is_ok() && file.write_all(payload.as_bytes()).is_ok() {
                let _ = file.sync_all();
            }
            OpenAckCommit::Committed
        } else if state == "cancel" {
            OpenAckCommit::Cancelled
        } else {
            OpenAckCommit::Missing
        };
        if locked {
            let _ = file.unlock();
        }
        drop(file);
        if outcome == OpenAckCommit::Cancelled {
            let _ = std::fs::remove_file(&path);
        }
        outcome
    }

    /// Whether the source window explicitly cancelled this handoff (`"cancel"`). Removes the
    /// marker when cancelled.
    pub fn is_open_ack_cancelled(&self, name: &str) -> bool {
        use std::io::Read;
        if !Self::is_open_ack_name(name) {
            return false;
        }
        let path = self.dir.join(name);
        let Ok(meta) = std::fs::symlink_metadata(&path) else { return false };
        if !meta.is_file() || meta.len() > MAX_OPEN_ACK_BYTES {
            return false;
        }
        let mut buf = String::new();
        if File::open(&path).and_then(|f| f.take(MAX_OPEN_ACK_BYTES).read_to_string(&mut buf)).is_err() {
            return false;
        }
        if buf.trim() == "cancel" {
            let _ = std::fs::remove_file(&path);
            true
        } else {
            false
        }
    }

    /// Whether `name` is a valid plain handoff bundle identifier created by [`Self::write_handoff`].
    /// Disallows path separators, dots and traversal sequences so `--handoff` never touches files
    /// outside the private recovery folder.
    pub fn is_handoff_name(name: &str) -> bool {
        name.len() <= MAX_HANDOFF_NAME_LEN
            && name.strip_prefix(HANDOFF_START).is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    }

    /// Stage a one-shot handoff bundle (`<name>.bin` + `<name>.meta`) in the private recovery
    /// folder for a newly spawned window. Uses `.bin`/`.meta` (not `.pdf`/`.json`) so crash
    /// recovery listing and cleanup never mistake an in-flight handoff for a crashed autosave.
    pub fn write_handoff(&self, meta: &HandoffMeta, bytes: &[u8]) -> std::io::Result<String> {
        self.write_handoff_with_limit(meta, bytes, MAX_HANDOFF_BYTES)
    }

    fn write_handoff_with_limit(&self, meta: &HandoffMeta, bytes: &[u8], max_bytes: u64) -> std::io::Result<String> {
        if bytes.len() as u64 > max_bytes {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "handoff document is too large"));
        }
        self.create_dir_for_secret_write()?;
        let mut stamped = meta.clone();
        if stamped.instance.is_none() {
            stamped.instance = self.instance();
        }
        let name = format!("{HANDOFF_START}{}-{}-{}", now_secs(), std::process::id(), CLAIMS.fetch_add(1, Ordering::Relaxed));
        let bin_path = self.dir.join(format!("{name}{HANDOFF_BIN_END}"));
        let meta_path = self.dir.join(format!("{name}{HANDOFF_META_END}"));
        // Publish `.meta` (carrying the live owner's instance lock) BEFORE `.bin`: `list()` scans
        // `*.bin` and skips bundles owned by a live instance, so another window scanning mid-write
        // can never mistake a live handoff for an orphaned `.bin` without metadata.
        let json = serde_json::to_vec(&stamped).map_err(std::io::Error::other)?;
        crate::editing::write_atomically(&meta_path.to_string_lossy(), &json)?;
        if let Err(e) = crate::editing::write_atomically(&bin_path.to_string_lossy(), bytes) {
            let _ = std::fs::remove_file(&meta_path);
            return Err(e);
        }
        Ok(name)
    }

    /// Read a staged handoff bundle created by [`Self::write_handoff`] without deleting it yet,
    /// verifying both files are regular files (no symlinks/FIFOs, #3923) within [`MAX_HANDOFF_BYTES`].
    /// Callers remove the bundle via [`Self::remove_handoff`] once the handed-off document is
    /// safely open and persisted in the child's recovery store.
    pub fn read_handoff(&self, name: &str) -> std::io::Result<(HandoffMeta, Vec<u8>)> {
        self.read_handoff_with_limit(name, MAX_HANDOFF_BYTES)
    }

    fn read_handoff_with_limit(&self, name: &str, max_bytes: u64) -> std::io::Result<(HandoffMeta, Vec<u8>)> {
        use std::io::Read;
        if !Self::is_handoff_name(name) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid handoff bundle name"));
        }
        let bin_path = self.dir.join(format!("{name}{HANDOFF_BIN_END}"));
        let meta_path = self.dir.join(format!("{name}{HANDOFF_META_END}"));
        let meta_stat = std::fs::symlink_metadata(&meta_path)?;
        let bin_stat = std::fs::symlink_metadata(&bin_path)?;
        if !meta_stat.is_file() || !bin_stat.is_file() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "handoff entry is not a regular file"));
        }
        if meta_stat.len() > MAX_META_BYTES {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "handoff metadata is too large"));
        }
        let mut meta_bytes = Vec::new();
        File::open(&meta_path)?.take(MAX_META_BYTES.saturating_add(1)).read_to_end(&mut meta_bytes)?;
        if meta_bytes.len() as u64 > MAX_META_BYTES {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "handoff metadata grew while it was read"));
        }
        let meta: HandoffMeta = serde_json::from_slice(&meta_bytes).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        if meta.name.trim().is_empty() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "handoff metadata has an empty document name"));
        }
        let bin_len = bin_stat.len();
        if bin_len > max_bytes {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "handoff document is too large"));
        }
        let limit = bin_len.min(max_bytes);
        let mut bytes = Vec::new();
        File::open(&bin_path)?.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "handoff document grew while it was read"));
        }
        Ok((meta, bytes))
    }

    /// Consume a one-shot handoff bundle created by [`Self::write_handoff`], verifying both files
    /// are regular files (no symlinks/FIFOs, #3923) with bounded reads and removing them on read.
    pub fn take_handoff(&self, name: &str) -> std::io::Result<(HandoffMeta, Vec<u8>)> {
        let result = self.read_handoff(name);
        self.remove_handoff(name);
        result
    }

    /// Whether either file of a staged handoff bundle still exists on disk.
    pub fn has_handoff(&self, name: &str) -> bool {
        if !Self::is_handoff_name(name) {
            return false;
        }
        [HANDOFF_META_END, HANDOFF_BIN_END].iter().any(|end| std::fs::symlink_metadata(self.dir.join(format!("{name}{end}"))).is_ok())
    }

    /// Whether a staged handoff bundle is positively absent (`NotFound` for its `.meta` or `.bin`
    /// file), rather than inaccessible due to a permission or storage error.
    pub fn is_handoff_definitely_missing(&self, name: &str) -> bool {
        if !Self::is_handoff_name(name) {
            return false;
        }
        [HANDOFF_META_END, HANDOFF_BIN_END]
            .iter()
            .any(|end| matches!(std::fs::symlink_metadata(self.dir.join(format!("{name}{end}"))), Err(e) if e.kind() == std::io::ErrorKind::NotFound))
    }

    /// Remove an unconsumed handoff bundle (on spawn failure, child open failure, timeout or exit).
    /// Removes `.bin` BEFORE `.meta` so another window scanning `*.bin` mid-removal never sees a
    /// payload without its owner-instance metadata and mistakes it for an orphaned draft.
    pub fn remove_handoff(&self, name: &str) {
        if !Self::is_handoff_name(name) {
            return;
        }
        for end in [HANDOFF_BIN_END, HANDOFF_META_END] {
            let path = self.dir.join(format!("{name}{end}"));
            if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
                let _ = std::fs::remove_file(&path);
            }
        }
    }

    /// Clear the owner `instance` from an unconsumed handoff's `.meta` sidecar so [`Self::list`]
    /// surfaces it for recovery immediately while this window stays open (e.g. after Close All
    /// closed the source tab and the child process subsequently failed).
    ///
    /// Returns `Ok(true)` when the bundle is now orphaned (or already was), `Ok(false)` when the
    /// bundle no longer exists (e.g. consumed by the child), and `Err` on a transient I/O error
    /// (such as a full disk or file lock) so the caller can retain the entry and retry later.
    pub fn orphan_handoff(&self, name: &str) -> std::io::Result<bool> {
        use std::io::Read;
        if !Self::is_handoff_name(name) {
            return Ok(false);
        }
        let meta_path = self.dir.join(format!("{name}{HANDOFF_META_END}"));
        let bin_path = self.dir.join(format!("{name}{HANDOFF_BIN_END}"));
        match std::fs::symlink_metadata(&bin_path) {
            Ok(m) if m.is_file() => {}
            Ok(_) => return Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        }
        let meta_stat = match std::fs::symlink_metadata(&meta_path) {
            Ok(m) if m.is_file() && m.len() <= MAX_META_BYTES => m,
            Ok(_) => return Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        let _ = meta_stat;
        let mut bytes = Vec::new();
        let file = match File::open(&meta_path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        file.take(MAX_META_BYTES.saturating_add(1)).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_META_BYTES {
            return Ok(false);
        }
        let Ok(mut meta) = serde_json::from_slice::<HandoffMeta>(&bytes) else {
            return Ok(false);
        };
        if meta.instance.is_some() {
            meta.instance = None;
            let json = serde_json::to_vec_pretty(&meta).map_err(std::io::Error::other)?;
            crate::editing::write_atomically(&meta_path.to_string_lossy(), &json)?;
        }
        Ok(true)
    }
}

/// The most a sidecar may hold. One PdfCraft writes is a name, a path and a few fields, well under
/// this; anything longer is not one of ours (#3923).
const MAX_META_BYTES: u64 = 64 * 1024;

/// A sidecar's metadata, read through [`MAX_META_BYTES`] so a planted file can't make the start-up
/// listing read gigabytes. A longer file is refused, and its snapshot recovers without metadata.
fn read_meta(path: &Path) -> std::io::Result<RecoveryMeta> {
    use std::io::Read;
    let mut bytes = Vec::new();
    File::open(path)?.take(MAX_META_BYTES.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_META_BYTES {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "recovery metadata is too large"));
    }
    serde_json::from_slice(&bytes).map_err(std::io::Error::other)
}

fn read_handoff_meta(path: &Path) -> std::io::Result<HandoffMeta> {
    use std::io::Read;
    let stat = std::fs::symlink_metadata(path)?;
    if !stat.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "handoff metadata is not a regular file"));
    }
    if stat.len() > MAX_META_BYTES {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "handoff metadata is too large"));
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(MAX_META_BYTES.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_META_BYTES {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "handoff metadata grew while it was read"));
    }
    let meta: HandoffMeta = serde_json::from_slice(&bytes).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    if meta.name.trim().is_empty() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "handoff metadata has an empty document name"));
    }
    Ok(meta)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn lock_writer<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
type WriteHook = Arc<dyn Fn(&str) + Send + Sync>;

struct PendingWrite {
    seq: u64,
    doc: pdfcraft_engine::DocId,
    store: RecoveryStore,
    meta: RecoveryMeta,
    bytes: Arc<Vec<u8>>,
    wake: Option<egui::Context>,
    cleanup_handoff: Option<String>,
}

enum WorkerJob {
    Write(PendingWrite),
    Remove { store: RecoveryStore, key: Option<String>, handoff: Option<String> },
}

#[derive(Default)]
struct WriterState {
    /// Queued snapshots and removals awaiting background execution; at most one `Write` per
    /// `meta.key` (newer replaces older in place so superseded snapshots drop their bytes at once).
    pending: VecDeque<WorkerJob>,
    /// Document, key and sequence currently being written to disk by the worker thread, if any.
    in_flight: Option<(pdfcraft_engine::DocId, String, u64)>,
    /// Whether the worker thread is currently executing a `WorkerJob::Remove`.
    in_flight_remove: bool,
    /// Latest sequence number enqueued for each key (removed when cancelled by `forget_recovery`).
    latest_seq: HashMap<String, u64>,
    /// Failed writes `(doc, key)` waiting to be polled on the UI thread.
    failed: Vec<(pdfcraft_engine::DocId, String)>,
    /// Snapshot keys whose background `WorkerJob::Remove` has finished, waiting to be pruned from
    /// `PdfCraftApp::pending_clean_keys`.
    removed_keys: Vec<String>,
    next_seq: u64,
    closed: bool,
    exited: bool,
    #[cfg(test)]
    write_hook: Option<WriteHook>,
    #[cfg(test)]
    wait_timeout: Option<std::time::Duration>,
}

#[derive(Default)]
struct WriterShared {
    state: Mutex<WriterState>,
    changed: Condvar,
    /// Fast-path flag so per-frame `poll_autosave_failures` avoids taking the mutex when no write
    /// has failed.
    has_failures: AtomicBool,
    /// Fast-path flag so per-frame pruning avoids taking the mutex when no removal finished.
    has_removed: AtomicBool,
}

/// Single ordered background writer for periodic recovery snapshots.
///
/// Spawned lazily on the first periodic autosave so read-only sessions start no extra thread.
/// Coalesces multiple snapshots for the same recovery key, preserves ordering against
/// [`PdfCraftApp::forget_recovery`], reports write errors back to the UI thread so failed
/// documents remain due, and joins cleanly on drop.
#[derive(Default)]
pub(crate) struct AutosaveWriter {
    shared: Arc<WriterShared>,
    thread: Option<JoinHandle<()>>,
}

/// Outcome of [`AutosaveWriter::flush`].
struct FlushOutcome {
    failures: Vec<(pdfcraft_engine::DocId, String)>,
    completed: bool,
}

impl AutosaveWriter {
    fn wait_timeout(&self) -> std::time::Duration {
        #[cfg(test)]
        if let Some(t) = lock_writer(&self.shared.state).wait_timeout {
            return t;
        }
        AUTOSAVE_WAIT_TIMEOUT
    }

    fn ensure_thread(&mut self) -> bool {
        if let Some(handle) = self.thread.as_ref() {
            let exited = handle.is_finished() || lock_writer(&self.shared.state).exited;
            if !exited {
                return true;
            }
            if let Some(old) = self.thread.take() {
                let _ = old.join();
            }
            let mut state = lock_writer(&self.shared.state);
            state.closed = false;
            state.exited = false;
            state.in_flight = None;
            state.in_flight_remove = false;
        }
        let shared = self.shared.clone();
        match std::thread::Builder::new().name("pdfcraft-autosave".into()).spawn(move || autosave_worker(shared)) {
            Ok(handle) => {
                self.thread = Some(handle);
                true
            }
            Err(e) => {
                log::warn!("could not start autosave writer thread: {e}");
                false
            }
        }
    }

    /// Queue a snapshot write on the background thread (replacing any older queued write for the
    /// same key). Falls back to writing synchronously if the worker thread could not be spawned.
    fn enqueue(
        &mut self,
        doc: pdfcraft_engine::DocId,
        store: RecoveryStore,
        meta: RecoveryMeta,
        bytes: Arc<Vec<u8>>,
        wake: Option<egui::Context>,
        cleanup_handoff: Option<String>,
    ) -> std::io::Result<()> {
        if !self.ensure_thread() {
            let res = store.write(&meta, &bytes);
            if res.is_ok()
                && let Some(handoff) = &cleanup_handoff
            {
                store.remove_handoff(handoff);
            }
            return res;
        }
        let mut state = lock_writer(&self.shared.state);
        state.next_seq = state.next_seq.wrapping_add(1);
        let seq = state.next_seq;
        state.latest_seq.insert(meta.key.clone(), seq);
        state.failed.retain(|(_, k)| k != &meta.key);
        self.shared.has_failures.store(!state.failed.is_empty(), Ordering::Release);
        let job = PendingWrite { seq, doc, store, meta, bytes, wake, cleanup_handoff };
        state.pending.retain(|p| !matches!(p, WorkerJob::Remove { key: Some(k), .. } if k == &job.meta.key));
        if let Some(WorkerJob::Write(existing)) = state.pending.iter_mut().find(|p| matches!(p, WorkerJob::Write(w) if w.meta.key == job.meta.key)) {
            *existing = job;
        } else {
            state.pending.push_back(WorkerJob::Write(job));
        }
        drop(state);
        self.shared.changed.notify_all();
        Ok(())
    }

    /// Non-blocking cancel and removal for Undo/Redo returning a document to clean: invalidates
    /// any queued or in-flight write for `key` immediately and schedules on-disk removal on the
    /// background worker so the UI thread never blocks on storage.
    fn cancel_and_remove_async(&mut self, store: RecoveryStore, key: Option<String>, handoff: Option<String>) {
        if key.is_none() && handoff.is_none() {
            return;
        }
        if !self.ensure_thread() {
            if let Some(k) = &key
                && self.cancel_and_wait_key(k)
            {
                store.remove(k);
            }
            if let Some(h) = &handoff {
                store.remove_handoff(h);
            }
            return;
        }
        let mut state = lock_writer(&self.shared.state);
        if let Some(k) = &key {
            state.latest_seq.remove(k);
            state.pending.retain(|p| !matches!(p, WorkerJob::Write(w) if w.meta.key == *k));
            state.failed.retain(|(_, fk)| fk != k);
            self.shared.has_failures.store(!state.failed.is_empty(), Ordering::Release);
        }
        state.pending.push_back(WorkerJob::Remove { store, key, handoff });
        drop(state);
        self.shared.changed.notify_all();
    }

    /// Cancel any queued write for `key` and wait (up to [`AUTOSAVE_WAIT_TIMEOUT`]) if a write
    /// for `key` is currently in flight. Returns `true` once no write for `key` remains in flight
    /// (so the caller may safely remove files synchronously), or `false` if waiting timed out on
    /// stalled storage (leaving cleanup to the background worker once its write returns).
    fn cancel_and_wait_key(&self, key: &str) -> bool {
        if self.thread.is_none() {
            return true;
        }
        let deadline = std::time::Instant::now() + self.wait_timeout();
        let mut state = lock_writer(&self.shared.state);
        state.latest_seq.remove(key);
        state.pending.retain(|p| !matches!(p, WorkerJob::Write(w) if w.meta.key == key));
        state.failed.retain(|(_, k)| k != key);
        let mut cleared = true;
        while state.in_flight.as_ref().is_some_and(|(_, k, _)| k == key) && !state.exited {
            let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
                log::warn!("timed out waiting for in-flight autosave for {key}; deferring cleanup to background writer");
                cleared = false;
                break;
            };
            if remaining.is_zero() {
                log::warn!("timed out waiting for in-flight autosave for {key}; deferring cleanup to background writer");
                cleared = false;
                break;
            }
            let (guard, result) = self.shared.changed.wait_timeout(state, remaining).unwrap_or_else(PoisonError::into_inner);
            state = guard;
            if result.timed_out() && state.in_flight.as_ref().is_some_and(|(_, k, _)| k == key) && !state.exited {
                log::warn!("timed out waiting for in-flight autosave for {key}; deferring cleanup to background writer");
                cleared = false;
                break;
            }
        }
        state.failed.retain(|(_, k)| k != key);
        self.shared.has_failures.store(!state.failed.is_empty(), Ordering::Release);
        cleared
    }

    /// Wait (up to [`AUTOSAVE_WAIT_TIMEOUT`]) until all queued and in-flight writes finish,
    /// returning recorded failures and whether every outstanding write completed. Any write still
    /// unfinished when the timeout expires (or if the worker exited early) is reported as failed
    /// so callers keep those documents due and do not race or lose them.
    fn flush(&self) -> FlushOutcome {
        if self.thread.is_none() {
            return FlushOutcome { failures: Vec::new(), completed: true };
        }
        let deadline = std::time::Instant::now() + self.wait_timeout();
        let mut state = lock_writer(&self.shared.state);
        while (!state.pending.is_empty() || state.in_flight.is_some() || state.in_flight_remove) && !state.exited {
            let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
                log::warn!("timed out flushing background autosave writes");
                break;
            };
            if remaining.is_zero() {
                log::warn!("timed out flushing background autosave writes");
                break;
            }
            let (guard, result) = self.shared.changed.wait_timeout(state, remaining).unwrap_or_else(PoisonError::into_inner);
            state = guard;
            if result.timed_out() && (!state.pending.is_empty() || state.in_flight.is_some() || state.in_flight_remove) && !state.exited {
                log::warn!("timed out flushing background autosave writes");
                break;
            }
        }
        let completed = state.pending.is_empty() && state.in_flight.is_none() && !state.in_flight_remove;
        let mut failures = std::mem::take(&mut state.failed);
        if !completed {
            if let Some((doc, key, seq)) = &state.in_flight
                && state.latest_seq.get(key) == Some(seq)
            {
                failures.push((*doc, key.clone()));
            }
            for job in &state.pending {
                if let WorkerJob::Write(job) = job
                    && state.latest_seq.get(&job.meta.key) == Some(&job.seq)
                {
                    failures.push((job.doc, job.meta.key.clone()));
                }
            }
        }
        self.shared.has_failures.store(false, Ordering::Release);
        FlushOutcome { failures, completed }
    }

    /// Drain failed writes reported by the background thread without blocking.
    fn take_failures(&self) -> Vec<(pdfcraft_engine::DocId, String)> {
        if !self.shared.has_failures.load(Ordering::Acquire) {
            return Vec::new();
        }
        let mut state = lock_writer(&self.shared.state);
        self.shared.has_failures.store(false, Ordering::Release);
        std::mem::take(&mut state.failed)
    }

    /// Drain snapshot keys whose background removal has finished without blocking.
    fn take_removed_keys(&self) -> Vec<String> {
        if !self.shared.has_removed.load(Ordering::Acquire) {
            return Vec::new();
        }
        let mut state = lock_writer(&self.shared.state);
        self.shared.has_removed.store(false, Ordering::Release);
        std::mem::take(&mut state.removed_keys)
    }

    #[cfg(test)]
    fn set_write_hook(&self, hook: Option<WriteHook>) {
        lock_writer(&self.shared.state).write_hook = hook;
    }

    #[cfg(test)]
    fn set_wait_timeout(&self, timeout: Option<std::time::Duration>) {
        lock_writer(&self.shared.state).wait_timeout = timeout;
    }
}

impl Drop for AutosaveWriter {
    fn drop(&mut self) {
        if let Some(handle) = self.thread.take() {
            let deadline = std::time::Instant::now() + self.wait_timeout();
            {
                let mut state = lock_writer(&self.shared.state);
                state.closed = true;
            }
            self.shared.changed.notify_all();
            let mut state = lock_writer(&self.shared.state);
            while !state.exited {
                let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
                    break;
                };
                if remaining.is_zero() {
                    break;
                }
                let (guard, result) = self.shared.changed.wait_timeout(state, remaining).unwrap_or_else(PoisonError::into_inner);
                state = guard;
                if result.timed_out() {
                    break;
                }
            }
            let exited = state.exited;
            drop(state);
            if exited {
                let _ = handle.join();
            } else {
                log::warn!("autosave writer thread did not exit before shutdown timeout; detaching");
            }
        }
    }
}

struct WorkerExitGuard(Arc<WriterShared>);

impl Drop for WorkerExitGuard {
    fn drop(&mut self) {
        {
            let mut state = lock_writer(&self.0.state);
            state.in_flight = None;
            state.in_flight_remove = false;
            state.exited = true;
        }
        self.0.changed.notify_all();
    }
}

fn autosave_worker(shared: Arc<WriterShared>) {
    let _exit = WorkerExitGuard(shared.clone());
    loop {
        let (job, hook) = {
            let mut state = lock_writer(&shared.state);
            loop {
                if let Some(job) = state.pending.pop_front() {
                    match &job {
                        WorkerJob::Write(w) => {
                            state.in_flight = Some((w.doc, w.meta.key.clone(), w.seq));
                        }
                        WorkerJob::Remove { .. } => {
                            state.in_flight_remove = true;
                        }
                    }
                    #[cfg(test)]
                    let hook = state.write_hook.clone();
                    #[cfg(not(test))]
                    let hook: Option<()> = None;
                    break (job, hook);
                }
                if state.closed {
                    return;
                }
                state = shared.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let job = match job {
            WorkerJob::Write(job) => job,
            WorkerJob::Remove { store, key, handoff } => {
                let removed_key = if let Some(key) = key {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| store.remove(&key)));
                    (!store.has_snapshot_files(&key)).then_some(key)
                } else {
                    None
                };
                if let Some(handoff) = handoff {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| store.remove_handoff(&handoff)));
                }
                {
                    let mut state = lock_writer(&shared.state);
                    state.in_flight_remove = false;
                    if let Some(key) = removed_key {
                        state.removed_keys.push(key);
                        shared.has_removed.store(true, Ordering::Release);
                    }
                    shared.changed.notify_all();
                }
                continue;
            }
        };
        #[cfg(test)]
        if let Some(hook) = hook {
            hook(&job.meta.key);
        }
        #[cfg(not(test))]
        let _ = hook;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.store.write(&job.meta, &job.bytes)))
            .unwrap_or_else(|_| Err(std::io::Error::other("autosave writer panicked")));
        // If `cancel_and_wait_key` timed out while this write was stalled on storage, remove any
        // files it created (including an orphaned `.pdf` from a partial failure where writing the
        // `.json` sidecar failed) before releasing `in_flight` so a forgotten document is never
        // resurrected once storage recovers.
        let cancelled_after_write = {
            let state = lock_writer(&shared.state);
            !state.latest_seq.contains_key(&job.meta.key)
        };
        if cancelled_after_write {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.store.remove(&job.meta.key)));
        } else if result.is_ok()
            && let Some(handoff) = &job.cleanup_handoff
        {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.store.remove_handoff(handoff)));
        }
        let mut notify_wake = None;
        {
            let mut state = lock_writer(&shared.state);
            state.in_flight = None;
            if let Err(e) = result {
                log::warn!("autosave failed: {e}");
                // Only report the failure if this write is still the latest for its key (not
                // superseded by a newer queued snapshot or cancelled by `forget_recovery`).
                if state.latest_seq.get(&job.meta.key) == Some(&job.seq) {
                    state.failed.push((job.doc, job.meta.key.clone()));
                    shared.has_failures.store(true, Ordering::Release);
                    notify_wake = job.wake;
                }
            }
            shared.changed.notify_all();
        }
        if let Some(ctx) = notify_wake {
            ctx.request_repaint();
        }
    }
}

/// Backoff schedule for retrying a deferred recovery scan while another window holds
/// `.recovery-prompt.lock`, avoiding continuous 1 Hz wake-ups on idle RDS windows.
fn recovery_scan_retry_delay(step: u8) -> std::time::Duration {
    let secs = match step {
        0 => 1,
        1 => 2,
        2 => 5,
        _ => 10,
    };
    std::time::Duration::from_secs(secs)
}

impl PdfCraftApp {
    /// Turn on autosave into `store`, and look for documents a previous session left behind.
    pub fn enable_recovery(&mut self, store: RecoveryStore) {
        self.enable_recovery_with_prompt(store, true);
    }

    /// Turn on autosave into `store`; when `offer_existing` is `false` (used by `--handoff`
    /// children so the Recovery modal never covers a transferred tab), claims this instance's lock
    /// and sweeps stale files without offering orphaned snapshots. When `offer_existing` is
    /// `true`, coordinates via `.recovery-prompt.lock` so concurrently opened windows never raise
    /// a duplicate Recovery dialog while later windows still see fresh crash leftovers.
    pub fn enable_recovery_with_prompt(&mut self, store: RecoveryStore, offer_existing: bool) {
        self.flush_autosave();
        if let Some(old) = &self.recovery {
            old.release_prompt_lock();
        }
        self.recovery_scan_pending = false;
        self.last_recovery_scan_poll = None;
        self.recovery_scan_backoff_step = 0;
        store.claim();
        if offer_existing {
            if store.try_claim_prompt_lock() {
                self.recoverable = store.list();
                if !self.recoverable.is_empty() {
                    self.dialog = Some(crate::Dialog::Recovery);
                } else {
                    store.release_prompt_lock();
                }
            } else {
                self.recoverable.clear();
                self.recovery_scan_pending = true;
            }
        } else {
            self.recoverable.clear();
        }
        self.recovery = Some(store);
    }

    /// Release the folder-wide `.recovery-prompt.lock` once `Dialog::Recovery` is closed and no
    /// recovery opens or recovery password prompts remain in flight, and retry a deferred recovery
    /// scan once another window's prompt lock is released.
    pub(crate) fn sync_recovery_prompt_lock(&mut self) {
        self.pending_handoff_cancels.retain_mut(|pending| {
            if pending.is_done() {
                if let Some(handle) = pending.handle.take() {
                    let _ = handle.join();
                }
                false
            } else {
                true
            }
        });
        let removed = self.autosave_writer.take_removed_keys();
        if !removed.is_empty() {
            self.pending_clean_keys.retain(|_, keys| {
                keys.retain(|k| !removed.contains(k));
                !keys.is_empty()
            });
        }
        if self.recovery_scan_pending
            && !self.has_blocking_prompt()
            && let Some(store) = self.recovery.clone()
        {
            let retry_interval = recovery_scan_retry_delay(self.recovery_scan_backoff_step);
            let now = std::time::Instant::now();
            let due = self.run_inline
                || self.ctx.is_none()
                || self.last_recovery_scan_poll.is_none_or(|t| now.saturating_duration_since(t) >= retry_interval);
            if due {
                self.last_recovery_scan_poll = Some(now);
                if store.try_claim_prompt_lock() {
                    self.recovery_scan_pending = false;
                    self.recovery_scan_backoff_step = 0;
                    let own_keys: std::collections::HashSet<&str> =
                        self.recovery_keys.values().chain(self.orphaned_handoff_keys.values()).map(String::as_str).collect();
                    let own_inst = store.instance();
                    self.recoverable = store
                        .list()
                        .into_iter()
                        .filter(|m| !own_keys.contains(m.key.as_str()) && (own_inst.is_none() || m.instance != own_inst))
                        .collect();
                    if !self.recoverable.is_empty() {
                        self.dialog = Some(crate::Dialog::Recovery);
                        return;
                    }
                    store.release_prompt_lock();
                } else {
                    self.recovery_scan_backoff_step = self.recovery_scan_backoff_step.saturating_add(1);
                    if let Some(ctx) = self.ctx.as_ref() {
                        ctx.request_repaint_after(recovery_scan_retry_delay(self.recovery_scan_backoff_step));
                    }
                }
            } else if let Some(ctx) = self.ctx.as_ref()
                && let Some(last) = self.last_recovery_scan_poll
            {
                ctx.request_repaint_after(retry_interval.saturating_sub(now.saturating_duration_since(last)));
            }
        }
        if let Some(store) = &self.recovery
            && !matches!(self.dialog, Some(crate::Dialog::Recovery))
            && !self.pending_opens.iter().any(|p| p.recovered.is_some())
            && self.password_prompt.as_ref().is_none_or(|p| p.recovered.is_none())
        {
            store.release_prompt_lock();
        }
    }

    /// Apply any background autosave failures reported by the writer thread so the affected
    /// documents remain due for the next autosave tick.
    fn apply_autosave_failures(&mut self, failures: Vec<(pdfcraft_engine::DocId, String)>) {
        for (doc, key) in failures {
            if self.recovery_keys.get(&doc).is_some_and(|k| k == &key) {
                self.session.autosave_failed(doc);
            }
        }
    }

    /// Non-blocking poll for background autosave failures.
    fn poll_autosave_failures(&mut self) {
        let failures = self.autosave_writer.take_failures();
        if !failures.is_empty() {
            self.apply_autosave_failures(failures);
        }
    }

    /// Wait for any queued or in-flight background autosaves to complete and record any failures.
    /// Returns `true` if every outstanding write finished before the wait timeout.
    pub(crate) fn flush_autosave(&mut self) -> bool {
        let outcome = self.autosave_writer.flush();
        if !outcome.failures.is_empty() {
            self.apply_autosave_failures(outcome.failures);
        }
        outcome.completed
    }

    /// Write snapshots of documents changed since the last autosave synchronously (used on crash
    /// guard, after redactions, and in tests). If a background write is still stalled past the
    /// flush timeout, skips the synchronous write and leaves pending documents due so an older
    /// background write cannot later overwrite a newer snapshot under the same key.
    pub fn autosave_now(&mut self) {
        if !self.flush_autosave() {
            for snap in self.session.autosave_snapshots() {
                self.session.autosave_failed(snap.doc);
            }
            return;
        }
        let Some(store) = self.recovery.clone() else { return };
        self.autosave_into(&store);
    }

    /// Queue snapshots of documents changed since the last autosave onto the background writer
    /// thread so periodic autosave disk I/O does not stall the UI thread.
    fn autosave_async(&mut self, ctx: &egui::Context) {
        let Some(store) = self.recovery.clone() else { return };
        for snap in self.session.autosave_snapshots() {
            let key = self.recovery_keys.entry(snap.doc).or_insert_with(|| next_recovery_key(snap.doc)).clone();
            let meta = RecoveryMeta {
                key,
                name: snap.name,
                path: snap.path,
                saved_at: now_secs(),
                encrypted: snap.encrypted,
                instance: store.instance(),
                xfa_initialized: snap.xfa_initialized,
                placed_signature: self.placed_signatures.contains(&snap.doc),
                redactions: self.redactions.get(&snap.doc).copied().unwrap_or_default(),
                no_revert_base: snap.no_revert_base,
                xfa_scripts_off: snap.xfa_scripts_off,
            };
            let cleanup_handoff = self.orphaned_handoff_keys.get(&snap.doc).cloned();
            if let Err(e) = self.autosave_writer.enqueue(snap.doc, store.clone(), meta, snap.bytes, Some(ctx.clone()), cleanup_handoff) {
                log::warn!("autosave failed: {e}");
                self.session.autosave_failed(snap.doc);
            }
        }
    }

    /// [`Self::autosave_now`] into `store`. A snapshot that could not be written leaves its
    /// document due ([`pdfcraft_engine::Session::autosave_due`]).
    pub(crate) fn autosave_into(&mut self, store: &RecoveryStore) {
        for snap in self.session.autosave_snapshots() {
            let key = self.recovery_keys.entry(snap.doc).or_insert_with(|| next_recovery_key(snap.doc)).clone();
            let meta = RecoveryMeta {
                key,
                name: snap.name,
                path: snap.path,
                saved_at: now_secs(),
                encrypted: snap.encrypted,
                instance: store.instance(),
                xfa_initialized: snap.xfa_initialized,
                placed_signature: self.placed_signatures.contains(&snap.doc),
                redactions: self.redactions.get(&snap.doc).copied().unwrap_or_default(),
                no_revert_base: snap.no_revert_base,
                xfa_scripts_off: snap.xfa_scripts_off,
            };
            if let Err(e) = store.write(&meta, &snap.bytes) {
                log::warn!("autosave failed: {e}");
                // Still due: the next autosave writes it. After `renew_recovery` there is no
                // older snapshot to fall back on.
                self.session.autosave_failed(snap.doc);
            } else if let Some(handoff) = self.orphaned_handoff_keys.remove(&snap.doc) {
                store.remove_handoff(&handoff);
            }
        }
    }

    /// The saved documents the restart that started this process left to open, in the list named
    /// `name` ([`RecoveryStore::take_restart_files`]), from the recovery folder this app autosaves
    /// into; empty without one. The caller opens them as it opens any file, so one that is gone
    /// gives the usual message.
    pub fn take_restart_files(&self, name: &str) -> Vec<String> {
        self.recovery.as_ref().map(|store| store.take_restart_files(name)).unwrap_or_default()
    }

    /// Read a staged `--handoff` bundle from this app's recovery store without removing it yet.
    pub(crate) fn read_handoff(&self, name: &str) -> std::io::Result<(HandoffMeta, Vec<u8>)> {
        let store = self
            .recovery
            .as_ref()
            .or(self.restart_store.as_ref())
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "recovery folder is unavailable"))?;
        store.read_handoff(name)
    }

    /// Remove a staged `--handoff` bundle from this app's recovery store.
    pub(crate) fn remove_handoff(&self, name: &str) {
        if let Some(store) = self.recovery.as_ref().or(self.restart_store.as_ref()) {
            store.remove_handoff(name);
        }
    }

    /// Synchronously persist a recovery snapshot for document `id` if it is due.
    /// Returns `true` when the document does not need a snapshot or its snapshot was durably
    /// written to `self.recovery`, and `false` otherwise.
    pub(crate) fn autosave_doc_now(&mut self, id: pdfcraft_engine::DocId) -> bool {
        if !self.session.autosave_due(id) {
            return true;
        }
        if self.recovery.is_none() {
            return false;
        }
        self.autosave_now();
        !self.session.autosave_due(id)
    }

    /// Consume a one-shot `--handoff` bundle from this app's recovery store.
    pub fn take_handoff(&self, name: &str) -> std::io::Result<(HandoffMeta, Vec<u8>)> {
        let store = self
            .recovery
            .as_ref()
            .or(self.restart_store.as_ref())
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "recovery folder is unavailable"))?;
        store.take_handoff(name)
    }

    /// Drop a document's on-disk recovery snapshot without clearing [`Self::recovered_paths`]
    /// (used when replacing a snapshot in place via [`Self::renew_recovery`], where the user has
    /// not yet confirmed the path via Save).
    fn drop_recovery_snapshot(&mut self, doc: pdfcraft_engine::DocId) {
        if let (Some(store), Some(key)) = (&self.recovery, self.recovery_keys.remove(&doc))
            && self.autosave_writer.cancel_and_wait_key(&key)
        {
            store.remove(&key);
        }
        if let (Some(store), Some(handoff)) = (&self.recovery, self.orphaned_handoff_keys.remove(&doc)) {
            store.remove_handoff(&handoff);
        }
    }

    /// Drop a document's recovery entry (it was saved, discarded or closed).
    pub(crate) fn forget_recovery(&mut self, doc: pdfcraft_engine::DocId) {
        // Saved (to a destination the user chose), closed or reloaded from its file: the path is
        // no longer only what the sidecar said.
        self.recovered_paths.remove(&doc);
        if let (Some(store), Some(keys)) = (&self.recovery, self.pending_clean_keys.remove(&doc)) {
            for key in keys {
                if self.autosave_writer.cancel_and_wait_key(&key) {
                    store.remove(&key);
                }
            }
        }
        self.drop_recovery_snapshot(doc);
    }

    /// Wait (bounded by `AUTOSAVE_WAIT_TIMEOUT`) for detached handoff-cancel threads started by
    /// `forget_recovery_on_clean` to finish — either for one specific `doc` or for all documents
    /// (`None`). Returns `true` when every matching cancellation finished before the timeout.
    pub(crate) fn wait_pending_handoff_cancels(&mut self, filter: Option<pdfcraft_engine::DocId>) -> bool {
        if self.pending_handoff_cancels.is_empty() {
            return true;
        }
        let deadline = std::time::Instant::now() + self.autosave_writer.wait_timeout();
        let mut all_done = true;
        self.pending_handoff_cancels.retain_mut(|pending| {
            if filter.is_some_and(|doc| pending.doc != doc) {
                return true;
            }
            if pending.wait_until(deadline) {
                false
            } else {
                all_done = false;
                true
            }
        });
        if !all_done {
            log::warn!("timed out waiting for detached handoff cancellation");
        }
        all_done
    }

    /// Detach any unconfirmed `--handoff` transfers for `doc` and cancel them on a dedicated
    /// background thread (with inline fallback if thread spawning fails or in inline tests),
    /// tracked in `pending_handoff_cancels` so callers can wait with a bounded timeout.
    pub(crate) fn cancel_pending_handoffs_async(&mut self, doc: pdfcraft_engine::DocId) {
        let pending_handoffs = self.take_pending_handoffs_for_doc(doc);
        if pending_handoffs.is_empty() {
            return;
        }
        let run_cancels = |items: Vec<(RecoveryStore, Option<String>, Option<String>)>| {
            for (h_store, ack, h_name) in items {
                if let Some(ack) = &ack {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h_store.cancel_open_ack(ack)));
                }
                if let Some(h_name) = &h_name {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h_store.remove_handoff(h_name)));
                }
            }
        };
        if self.ctx.is_some() && !self.run_inline {
            let fallback = pending_handoffs.clone();
            let done = Arc::new((Mutex::new(false), Condvar::new()));
            let done_bg = done.clone();
            let spawn = std::thread::Builder::new().name("pdfcraft-cancel-handoff".into()).spawn(move || {
                run_cancels(pending_handoffs);
                let mut g = done_bg.0.lock().unwrap_or_else(PoisonError::into_inner);
                *g = true;
                done_bg.1.notify_all();
            });
            match spawn {
                Ok(handle) => self.pending_handoff_cancels.push(PendingHandoffCancel { doc, done, handle: Some(handle) }),
                Err(e) => {
                    log::warn!("could not start handoff cancel thread: {e}; cancelling inline");
                    run_cancels(fallback);
                }
            }
        } else {
            run_cancels(pending_handoffs);
        }
    }

    /// Drop a document's recovery snapshot after Undo/Redo returns it to clean, without blocking
    /// the UI thread if a background autosave is currently in flight or storage is slow. Also
    /// cancels any unconfirmed `--handoff` transfer immediately on its own thread (independent of
    /// `autosave_writer`, so a stalled autosave write cannot delay cancellation before a child
    /// commits the pre-Undo handoff).
    pub(crate) fn forget_recovery_on_clean(&mut self, doc: pdfcraft_engine::DocId) {
        self.cancel_pending_handoffs_async(doc);
        self.recovered_paths.remove(&doc);
        let key = self.recovery_keys.remove(&doc);
        let handoff = self.orphaned_handoff_keys.remove(&doc);
        let async_io = self.ctx.is_some() && !self.run_inline;
        let Some(store) = self.recovery.clone() else { return };
        if async_io {
            if let Some(k) = &key {
                self.pending_clean_keys.entry(doc).or_default().push(k.clone());
            }
            self.autosave_writer.cancel_and_remove_async(store, key, handoff);
        } else {
            if let Some(key) = key
                && self.autosave_writer.cancel_and_wait_key(&key)
            {
                store.remove(&key);
            }
            if let Some(handoff) = handoff {
                store.remove_handoff(&handoff);
            }
        }
    }

    /// Replace a document's recovery snapshot with its current state now. After an edit that takes
    /// content out (Apply Redactions, Sanitize, Remove Hidden Information), the last snapshot still
    /// holds what went, until the next autosave, and for good if the app is killed before then.
    /// Keeps `recovered_paths` intact so a sidecar-suggested path still requires Save As (#3923).
    pub(crate) fn renew_recovery(&mut self, doc: pdfcraft_engine::DocId) {
        self.cancel_pending_handoffs_for_doc(doc);
        // Wait (bounded) for any detached handoff cancellation of *this* document started by
        // `forget_recovery_on_clean` before replacing its snapshot.
        self.wait_pending_handoff_cancels(Some(doc));
        // Also remove any snapshot keys of *this* document still queued for async cleanup behind
        // another document's stalled autosave write so pre-redaction snapshots cannot survive.
        if let (Some(store), Some(keys)) = (&self.recovery, self.pending_clean_keys.remove(&doc)) {
            for key in keys {
                if self.autosave_writer.cancel_and_wait_key(&key) {
                    store.remove(&key);
                }
            }
        }
        self.drop_recovery_snapshot(doc);
        self.autosave_now();
    }

    /// Autosave when the interval has passed (called by `logic`, which also runs while hidden).
    ///
    /// The deadline is monotonic (`std::time::Instant`): egui's input clock does not advance
    /// during a hidden `run_logic`, so using it would stall autosave or restart its interval.
    pub(crate) fn autosave_tick(&mut self, ctx: &egui::Context, now: std::time::Instant) {
        if self.recovery.is_none() {
            return;
        }
        self.poll_autosave_failures();
        // The first tick starts the interval, as the old zero clock did: it does not snapshot
        // immediately just because no deadline had been recorded yet.
        let Some(last) = self.last_autosave else {
            self.last_autosave = Some(now);
            if self.session.has_pending_autosave() {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(AUTOSAVE_SECS));
            }
            return;
        };
        if now.duration_since(last).as_secs_f64() >= AUTOSAVE_SECS {
            self.last_autosave = Some(now);
            if self.ctx.is_some() && !self.run_inline {
                self.autosave_async(ctx);
            } else {
                self.autosave_now();
            }
        }
        // An idle native window has no input-driven frames. Wake it at the existing
        // autosave deadline, without keeping clean or already-snapshotted documents awake.
        if self.session.has_pending_autosave() {
            let next = self.last_autosave.unwrap_or(now) + std::time::Duration::from_secs_f64(AUTOSAVE_SECS);
            ctx.request_repaint_after(next.saturating_duration_since(now));
        }
    }

    /// Reopen recovered documents (`keys`), as unsaved changes at their original paths.
    pub fn recover(&mut self, keys: &[String]) {
        let Some(store) = self.recovery.clone() else { return };
        for key in keys {
            let Some(meta) = self.recoverable.iter().find(|m| &m.key == key).cloned() else { continue };
            if self.ctx.is_some() && !self.run_inline {
                self.startup_superseded = true;
                let result = self.schedule_open(crate::OpenRequest {
                    name: meta.name.clone(),
                    path: None,
                    stamp: None,
                    input: crate::open_worker::Input::Recovery(store.clone(), key.clone()),
                    password: None,
                    activate: true,
                    after_open: None,
                    recovered: Some(meta.clone()),
                    then: None,
                });
                if let Err(error) = result {
                    self.notify_fmt("Couldn't recover {name}: {e}", &[("name", &meta.name), ("e", &error)]);
                }
                continue;
            }
            let bytes = match store.read(key) {
                Ok(b) => b,
                Err(e) => {
                    self.notify_fmt("Couldn't recover {name}: {e}", &[("name", &meta.name), ("e", &e.to_string())]);
                    continue;
                }
            };
            match self.open_recovered_bytes(&meta.name, bytes, meta.xfa_initialized) {
                Ok(()) if self.password_prompt.is_none() => self.finish_recovery(&meta),
                // Encrypted: the password prompt opens it, and finishes its recovery once it
                // does. The association travels with the prompt, so cancelling it cannot hand
                // this snapshot's path to the next document that is unlocked (#813).
                Ok(()) => {
                    if let Some(prompt) = self.password_prompt.as_mut() {
                        prompt.recovered = Some(meta.clone());
                    }
                }
                Err(e) => self.notify_fmt("Couldn't recover {name}: {e}", &[("name", &meta.name), ("e", &e.to_string())]),
            }
        }
        self.recoverable.retain(|m| !keys.contains(&m.key));
        if self.recoverable.is_empty() && matches!(self.dialog, Some(crate::Dialog::Recovery)) {
            self.dialog = None;
        }
        self.sync_recovery_prompt_lock();
    }

    /// The most recently opened tab came from `meta`: keep its recovery entry and path.
    pub(crate) fn finish_recovery(&mut self, meta: &RecoveryMeta) {
        let Some(id) = self.views.last().map(|v| v.id) else { return };
        self.session.mark_recovered(id, meta.path.clone());
        if meta.no_revert_base {
            self.session.mark_no_revert_base(id);
        }
        if meta.xfa_scripts_off {
            self.session.disable_xfa_scripts(id);
        }
        if meta.path.is_some() {
            self.recovered_paths.insert(id);
        }
        if meta.placed_signature {
            self.placed_signatures.insert(id);
        }
        if meta.redactions.applied > 0 || meta.redactions.restores_saved() {
            self.redactions.insert(id, meta.redactions);
        }
        // Recovering an orphaned `handoff-*` bundle promotes it into a normal recovery snapshot
        // owned by this instance before deleting the old `.bin`/`.meta` files. If promotion fails
        // right now (e.g. full disk), remember the old handoff key separately rather than storing
        // a `handoff-*` stem in `recovery_keys`, so the next autosave writes under a normal key
        // and cleans up the old bundle only after succeeding.
        if RecoveryStore::is_handoff_name(&meta.key) {
            self.orphaned_handoff_keys.insert(id, meta.key.clone());
            self.session.autosave_failed(id);
            let _ = self.autosave_doc_now(id);
            return;
        }
        self.recovery_keys.insert(id, meta.key.clone());
        // Always rewrite the sidecar naming *this* live instance so newly opened windows see our
        // live lock and never re-offer the already-recovered snapshot, and so any damaged metadata
        // is repaired immediately.
        if let Some(store) = &self.recovery {
            let mut meta = meta.clone();
            meta.instance = store.instance();
            if let Some(doc) = self.session.get(id) {
                meta.encrypted = doc.info.encrypted;
                meta.xfa_initialized = doc.info.xfa.is_some();
                meta.no_revert_base = !doc.has_revert_base();
                meta.xfa_scripts_off = doc.xfa_scripts_off();
            }
            meta.placed_signature = self.placed_signatures.contains(&id);
            meta.redactions = self.redactions.get(&id).copied().unwrap_or_default();
            store.adopt_meta(&meta);
        }
    }

    /// Delete recovery entries the user chose not to recover.
    pub fn discard_recovered(&mut self, keys: &[String]) {
        if let Some(store) = &self.recovery {
            for k in keys {
                store.remove(k);
            }
        }
        self.recoverable.retain(|m| !keys.contains(&m.key));
        if self.recoverable.is_empty() && matches!(self.dialog, Some(crate::Dialog::Recovery)) {
            self.dialog = None;
        }
        self.sync_recovery_prompt_lock();
    }

    /// Clean shutdown: documents were saved or discarded, so nothing needs recovering.
    pub fn shutdown_recovery(&mut self) {
        self.wait_pending_handoff_cancels(None);
        if self.first_dirty().is_none()
            && let Some(store) = &self.recovery
        {
            let keys: Vec<String> = self.recovery_keys.values().cloned().collect();
            for key in &keys {
                if self.autosave_writer.cancel_and_wait_key(key) {
                    store.remove(key);
                }
            }
            self.recovery_keys.clear();
        } else {
            self.flush_autosave();
        }
    }
}

#[cfg(test)]
mod idle_tests {
    use super::*;
    use std::time::Duration;

    pub(super) struct TestDir(PathBuf);

    impl TestDir {
        /// A new folder of this test's own. The tests run on parallel threads of one process, and
        /// two can read the same clock time (it moves in microseconds on macOS), so a counter
        /// tells their folders apart; the time keeps runs of the process apart.
        pub(super) fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().join(format!("pdfcraft-idle-recovery-{}-{nonce}-{n}", std::process::id()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        /// The folder.
        pub(super) fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        /// Remove the folder and what the test left in it.
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Folders made at the same moment on parallel threads, as the tests make theirs, are each
    /// their own: none fails because another test's folder took its name.
    #[test]
    fn test_folders_made_at_once_on_parallel_threads_are_each_their_own() {
        let start = std::sync::Barrier::new(8);
        let dirs: Vec<PathBuf> = std::thread::scope(|s| {
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        start.wait();
                        (0..25).map(|_| TestDir::new()).collect::<Vec<_>>()
                    })
                })
                .collect();
            threads.into_iter().flat_map(|t| t.join().unwrap()).map(|d| d.path().to_path_buf()).collect()
        });
        let distinct: std::collections::HashSet<&PathBuf> = dirs.iter().collect();
        assert_eq!(distinct.len(), 200);
    }

    /// Releasing lets another instance offer this one's snapshots while it still runs, keeps the
    /// snapshots, and doesn't claim again.
    #[test]
    fn a_released_store_keeps_its_snapshots_for_the_next_instance() {
        let dir = TestDir::new();
        let store = RecoveryStore::new(dir.path());
        store.claim();
        let meta = RecoveryMeta {
            key: "k".into(),
            name: "a.pdf".into(),
            path: None,
            saved_at: 0,
            encrypted: false,
            instance: store.instance(),
            xfa_initialized: false,
            placed_signature: false,
            redactions: crate::Redactions::default(),
            no_revert_base: false,
            xfa_scripts_off: false,
        };
        store.write(&meta, b"%PDF-1.7").unwrap();
        assert!(RecoveryStore::new(dir.path()).list().is_empty(), "held by a live instance");
        store.release();
        assert_eq!(store.instance(), None);
        assert_eq!(RecoveryStore::new(dir.path()).list().len(), 1, "offered once let go");
        store.claim();
        assert_eq!(store.instance(), None, "not claimed again");
        let unclaimed = RecoveryStore::new(dir.path());
        unclaimed.release();
        unclaimed.claim();
        assert_eq!(unclaimed.instance(), None, "a released store never claims");
    }

    fn frame(app: &mut PdfCraftApp, ctx: &egui::Context, now: std::time::Instant) -> Duration {
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.autosave_tick(ui.ctx(), now);
        });
        // Headless timer test: acknowledge texture uploads without a GPU backend.
        out.textures_delta.clear();
        out.viewport_output[&egui::ViewportId::ROOT].repaint_delay
    }

    /// #3923 (review on #4327): a snapshot that is not a regular file is refused before it is
    /// opened. A FIFO in the recovery folder would otherwise hold the read, and the recovery with
    /// it, until something wrote to it.
    #[cfg(unix)]
    #[test]
    fn a_snapshot_that_is_not_a_regular_file_is_refused_at_once() {
        let dir = TestDir::new();
        let store = RecoveryStore::new(dir.path());
        let fifo = dir.path().join("planted.pdf");
        match std::process::Command::new("mkfifo").arg(&fifo).status() {
            Ok(s) if s.success() => {}
            _ => return, // No mkfifo here: nothing to plant.
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = store.clone();
        std::thread::spawn(move || {
            let _ = tx.send(reader.read("planted").map(|b| b.len()));
        });
        let read = rx.recv_timeout(Duration::from_secs(5)).expect("the read returned instead of waiting on the FIFO");
        assert_eq!(read.map_err(|e| e.kind()), Err(std::io::ErrorKind::InvalidInput));
        // A directory under the name is refused the same way.
        std::fs::create_dir(dir.path().join("folder.pdf")).unwrap();
        assert_eq!(store.read("folder").map_err(|e| e.kind()), Err(std::io::ErrorKind::InvalidInput));
    }

    /// Check that an idle dirty document schedules a bounded write and autosaves without input, then stops
    /// waking the window.
    #[test]
    fn idle_dirty_document_requests_its_deadline_and_writes_without_input() {
        let dir = TestDir::new();
        let store = RecoveryStore::new(dir.path());
        let mut app = PdfCraftApp::new();
        app.enable_recovery(store.clone());
        let bytes = app.session.create_blank(200.0, 300.0, 1).unwrap();
        let id = app.session.open_new("Untitled.pdf", bytes).unwrap();
        let ctx = egui::Context::default();
        let base = std::time::Instant::now();
        frame(&mut app, &ctx, base);
        let mut delay = Duration::ZERO;
        for _ in 0..4 {
            delay = frame(&mut app, &ctx, base + Duration::from_secs(15));
        }
        assert!(delay > Duration::ZERO && delay <= Duration::from_secs(45), "idle deadline: {delay:?}");
        assert!(store.list().is_empty());
        frame(&mut app, &ctx, base + Duration::from_secs(60));
        assert_eq!(store.list().len(), 1, "timer frame writes the snapshot without input");
        assert!(app.session.get(id).unwrap().dirty, "autosave does not mark the document saved");
        assert!(!app.session.has_pending_autosave());
        for _ in 0..4 {
            delay = frame(&mut app, &ctx, base + Duration::from_secs(61));
        }
        assert_eq!(delay, Duration::MAX, "unchanged snapshot needs no periodic wake");
    }

    /// Check that an edit after autosave schedules the next deadline, keeps the old snapshot until then, and
    /// replaces it on time.
    #[test]
    fn second_edit_after_autosave_schedules_next_deadline_and_updates_snapshot() {
        let dir = TestDir::new();
        let store = RecoveryStore::new(dir.path());
        let mut app = PdfCraftApp::new();
        app.enable_recovery(store.clone());
        let bytes = app.session.create_blank(200.0, 300.0, 1).unwrap();
        let id = app.session.open_new("Untitled.pdf", bytes).unwrap();
        let ctx = egui::Context::default();
        let base = std::time::Instant::now();
        frame(&mut app, &ctx, base);
        frame(&mut app, &ctx, base + Duration::from_secs(60));
        let entries = store.list();
        assert_eq!(entries.len(), 1);
        let key = entries[0].key.clone();
        let first = store.read(&key).unwrap();
        assert!(!app.session.has_pending_autosave());
        let mut delay = Duration::ZERO;
        for _ in 0..4 {
            delay = frame(&mut app, &ctx, base + Duration::from_secs(61));
        }
        assert_eq!(delay, Duration::MAX);

        app.session.apply(id, pdfcraft_engine::Edit::SetInfo { key: "Title".into(), value: "Second edit".into() }).unwrap();
        assert!(app.session.has_pending_autosave());
        for _ in 0..4 {
            delay = frame(&mut app, &ctx, base + Duration::from_secs(75));
        }
        assert!(delay > Duration::ZERO && delay <= Duration::from_secs(45), "second edit wakes by 120 seconds: {delay:?}");
        assert_eq!(store.read(&key).unwrap(), first, "editing does not overwrite the snapshot before its deadline");
        frame(&mut app, &ctx, base + Duration::from_secs(119));
        assert_eq!(store.read(&key).unwrap(), first);
        frame(&mut app, &ctx, base + Duration::from_secs(120));
        let entries = store.list();
        assert_eq!(entries.len(), 1, "the same document replaces its existing snapshot");
        assert_eq!(entries[0].key, key);
        let second = store.read(&key).unwrap();
        assert_ne!(second, first);
        let mut recovered = pdfcraft_engine::Session::new();
        let restored = recovered.open("Snapshot.pdf", None, second.into(), None).unwrap();
        assert_eq!(recovered.get(restored).unwrap().info_value("Title"), Some("Second edit".into()));
        assert!(app.session.get(id).unwrap().dirty);
        assert!(!app.session.has_pending_autosave());
        for _ in 0..4 {
            delay = frame(&mut app, &ctx, base + Duration::from_secs(121));
        }
        assert_eq!(delay, Duration::MAX, "the second snapshot also lets the window sleep");
    }

    /// Check that a clean document and a document with recovery disabled never schedule an autosave.
    #[test]
    fn clean_documents_and_disabled_recovery_do_not_schedule_autosave() {
        for recovery_enabled in [false, true] {
            let dir = TestDir::new();
            let mut app = PdfCraftApp::new();
            if recovery_enabled {
                app.enable_recovery(RecoveryStore::new(dir.path()));
            }
            let bytes = app.session.create_blank(200.0, 300.0, 1).unwrap();
            if recovery_enabled {
                app.session.open("Clean.pdf", None, bytes, None).unwrap();
            } else {
                app.session.open_new("Unsaved.pdf", bytes).unwrap();
            }
            let ctx = egui::Context::default();
            let base = std::time::Instant::now();
            let mut delay = Duration::ZERO;
            for _ in 0..4 {
                delay = frame(&mut app, &ctx, base + Duration::from_secs(15));
            }
            assert_eq!(delay, Duration::MAX);
        }
    }
}

#[cfg(test)]
mod sidecar_tests {
    use super::idle_tests::TestDir;
    use super::*;
    use crate::SaveTarget;

    /// #3923: a sidecar names a file the user can write (here, one that is not the document's).
    /// After Recover, Save asks where instead of writing that file; the file the user picks is
    /// the document's file from then on.
    #[test]
    fn the_first_save_after_recovering_asks_instead_of_writing_the_sidecars_path() {
        let dir = TestDir::new();
        let store = RecoveryStore::new(dir.path().join("recovery"));
        let named = dir.path().join("named.pdf");
        std::fs::write(&named, b"someone else's file").unwrap();
        {
            let mut crashed = PdfCraftApp::new();
            crashed.enable_recovery(store.clone());
            let bytes = crashed.session.create_blank(200.0, 300.0, 1).unwrap();
            crashed.open_bytes("work.pdf", Some(named.to_string_lossy().into_owned()), bytes.to_vec()).unwrap();
            assert!(crashed.apply_edit(pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 }));
            crashed.autosave_now();
        }

        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.enable_recovery(store.clone());
        let keys: Vec<String> = app.recoverable.iter().map(|m| m.key.clone()).collect();
        assert_eq!(keys.len(), 1);
        app.recover(&keys);
        assert_eq!(app.views.len(), 1);
        let chosen = dir.path().join("chosen.pdf");
        app.pick_override = Some(vec![chosen.to_string_lossy().into_owned()]);

        assert!(!app.save_active(SaveTarget::InPlace), "Save asks instead of writing the sidecar's path");
        app.process_picked();
        assert_eq!(std::fs::read(&named).unwrap(), b"someone else's file", "the named file is untouched");
        assert!(std::fs::read(&chosen).unwrap().starts_with(b"%PDF"), "the document went where the user chose");

        // The chosen file is the document's file now: the next Save writes it without asking.
        app.pick_override = None;
        assert!(app.apply_edit(pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 }));
        assert!(app.save_active(SaveTarget::InPlace));
    }

    /// #3923: a sidecar longer than any PdfCraft writes is not read whole; its snapshot is
    /// offered without metadata, so it has no path to save to.
    #[test]
    fn an_oversized_sidecar_is_not_read() {
        let dir = TestDir::new();
        let store = RecoveryStore::new(dir.path());
        let meta = RecoveryMeta {
            key: "planted".into(),
            // Over 64 KiB, and still valid metadata that names a file.
            name: "x".repeat(70_000),
            path: Some(dir.path().join("named.pdf").to_string_lossy().into_owned()),
            saved_at: 1,
            encrypted: false,
            instance: None,
            xfa_initialized: false,
            placed_signature: false,
            redactions: crate::Redactions::default(),
            no_revert_base: false,
            xfa_scripts_off: false,
        };
        store.write(&meta, b"%PDF-1.7\n").unwrap();
        let listed = store.list();
        assert_eq!(listed.len(), 1);
        assert_eq!((listed[0].name.as_str(), listed[0].path.as_deref()), ("planted.pdf", None));
        // A sidecar of ordinary size is still read.
        store.write(&RecoveryMeta { name: "work.pdf".into(), ..meta.clone() }, b"%PDF-1.7\n").unwrap();
        assert_eq!(store.list()[0].path, meta.path);
    }
}

#[cfg(test)]
mod restart_files_tests {
    use super::idle_tests::TestDir;
    use super::*;

    /// The paths written for a restart are read once, in order, under the name given.
    #[test]
    fn the_files_to_open_after_a_restart_are_taken_once() {
        let dir = TestDir::new();
        let store = RecoveryStore::new(dir.path().join("recovery"));
        let paths = vec![r"C:\Docs\Angebot „A“.pdf".to_string(), "/tmp/gone.pdf".to_string()];
        let name = store.write_restart_files(&paths).unwrap().expect("a list");
        assert!(store.list().is_empty(), "not taken for a snapshot");
        assert_eq!(store.take_restart_files(&name), paths);
        assert!(store.take_restart_files(&name).is_empty(), "taken once");
        assert_eq!(store.write_restart_files(&[]).unwrap(), None, "an empty list writes nothing");
    }

    /// Two restarts at once write two lists; each process takes its own.
    #[test]
    fn each_restart_has_a_list_of_its_own() {
        let dir = TestDir::new();
        let store = RecoveryStore::new(dir.path().join("recovery"));
        let first = store.write_restart_files(&["a.pdf".to_string()]).unwrap().expect("a list");
        let second = store.write_restart_files(&["b.pdf".to_string()]).unwrap().expect("a list");
        assert_ne!(first, second);
        assert_eq!(store.take_restart_files(&second), ["b.pdf"]);
        assert_eq!(store.take_restart_files(&first), ["a.pdf"]);
    }

    /// A list that isn't one this app wrote gives nothing, and a name that isn't one it gives
    /// reads and removes nothing, inside the recovery folder or out of it.
    #[test]
    fn a_foreign_restart_list_gives_nothing() {
        let dir = TestDir::new();
        let store = RecoveryStore::new(dir.path().join("recovery"));
        std::fs::create_dir_all(store.dir()).unwrap();
        let name = "open-after-restart-1-2-3.list";
        std::fs::write(store.dir().join(name), b"not json").unwrap();
        assert!(store.take_restart_files(name).is_empty());
        assert!(!store.dir().join(name).exists(), "removed");
        std::fs::create_dir(store.dir().join(name)).unwrap();
        assert!(store.take_restart_files(name).is_empty(), "a folder is not read");
        assert!(store.dir().join(name).is_dir(), "nor removed");
        std::fs::write(dir.path().join("open-after-restart-x.list"), br#"["/etc/passwd"]"#).unwrap();
        std::fs::write(store.dir().join("k.json"), br#"["a.pdf"]"#).unwrap();
        for name in ["../open-after-restart-x.list", "k.json", "open-after-restart-.list", "open-after-restart-a/b.list"] {
            assert!(store.take_restart_files(name).is_empty(), "{name}");
        }
        assert!(dir.path().join("open-after-restart-x.list").exists() && store.dir().join("k.json").exists(), "nothing removed");
    }
}

#[cfg(test)]
mod restart_password_tests {
    use super::idle_tests::TestDir;
    use super::*;

    /// A restart snapshots a form with unsaved changes, also while autosave is off, without the
    /// value typed into its Password field (#3926, #3944).
    #[test]
    fn a_restart_snapshot_holds_no_password_value() {
        let dir = TestDir::new();
        let store = RecoveryStore::new(dir.path().join("recovery"));
        let mut app = PdfCraftApp::new();
        app.restart_store = Some(store.clone());
        let xfa = pdfcraft_xfa::fixtures::shell(&pdfcraft_xfa::fixtures::fields_template(""));
        app.open_bytes("form.pdf", None, xfa).unwrap();
        let id = app.views[0].id;
        let pin = app.session.get(id).unwrap().form.iter().find(|f| f.name.contains("pin")).unwrap().name.clone();
        app.session
            .apply(id, pdfcraft_engine::Edit::SetFieldValue { name: pin, value: pdfcraft_engine::FieldValue::Text("hunter2".into()) })
            .unwrap();
        assert!(app.session.get(id).unwrap().dirty);
        let leaks = |bytes: &[u8]| bytes.windows(7).any(|w| w == b"hunter2");
        assert!(leaks(&app.session.get(id).unwrap().bytes), "the open document keeps the value");

        let ctx = egui::Context::default();
        crate::restart::request(&ctx, "test");
        app.answer_restart(&ctx);

        assert!(crate::restart::ready(&ctx));
        let offered = store.list();
        assert_eq!(offered.len(), 1, "the unsaved form is kept");
        assert!(!leaks(&store.read(&offered[0].key).unwrap()), "no password value in the snapshot");
    }
}

#[cfg(test)]
mod async_autosave_tests {
    use super::idle_tests::TestDir;
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    /// Unwind-safe gate for holding the background writer inside its test hook: dropping the
    /// guard always releases the worker so a failing assertion never deadlocks
    /// `AutosaveWriter::drop`.
    struct GateGuard {
        state: Arc<(Mutex<bool>, Condvar)>,
    }

    impl GateGuard {
        fn release(&self) {
            let mut released = lock_writer(&self.state.0);
            *released = true;
            self.state.1.notify_all();
        }
    }

    impl Drop for GateGuard {
        fn drop(&mut self) {
            self.release();
        }
    }

    fn test_gate() -> (std::sync::mpsc::Receiver<()>, GateGuard, WriteHook) {
        let (tx, rx) = std::sync::mpsc::channel();
        let state = Arc::new((Mutex::new(false), Condvar::new()));
        let guard = GateGuard { state: state.clone() };
        let hook: WriteHook = Arc::new(move |_| {
            let _ = tx.send(());
            let mut released = lock_writer(&state.0);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !*released {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                released = state.1.wait_timeout(released, remaining).unwrap_or_else(PoisonError::into_inner).0;
            }
        });
        (rx, guard, hook)
    }

    fn frame(app: &mut PdfCraftApp, ctx: &egui::Context, now: Instant) -> Duration {
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.autosave_tick(ui.ctx(), now);
        });
        out.textures_delta.clear();
        out.viewport_output[&egui::ViewportId::ROOT].repaint_delay
    }

    #[test]
    fn periodic_autosave_writes_asynchronously_without_waking_idle_window() {
        let dir = TestDir::new();
        let store = RecoveryStore::new(dir.path().join("recovery"));
        let ctx = egui::Context::default();
        let mut app = PdfCraftApp::new();
        app.ctx = Some(ctx.clone());
        app.enable_recovery(store.clone());

        let (entered, gate, hook) = test_gate();
        app.autosave_writer.set_write_hook(Some(hook));

        let bytes = app.session.create_blank(200.0, 300.0, 1).unwrap();
        let id = app.session.open_new("Work.pdf", bytes).unwrap();
        let base = Instant::now();
        frame(&mut app, &ctx, base);

        // Reaching AUTOSAVE_SECS returns immediately on the UI thread while the background writer
        // is still blocked in the write hook.
        frame(&mut app, &ctx, base + Duration::from_secs(60));
        entered.recv_timeout(Duration::from_secs(5)).expect("background writer started");
        assert!(store.list().is_empty(), "disk write happens on the background thread, not inline");
        gate.release();

        app.flush_autosave();
        assert_eq!(store.list().len(), 1);
        assert!(app.session.get(id).unwrap().dirty);
        assert!(!app.session.has_pending_autosave());
        let mut delay = Duration::ZERO;
        for _ in 0..4 {
            delay = frame(&mut app, &ctx, base + Duration::from_secs(61));
        }
        assert_eq!(delay, Duration::MAX, "completed async autosave keeps the idle window asleep");
    }

    #[test]
    fn coalesces_superseded_snapshots_for_same_key_while_busy() {
        let dir = TestDir::new();
        let store = RecoveryStore::new(dir.path().join("recovery"));
        let mut writer = AutosaveWriter::default();

        let (entered, gate, k1_hook) = test_gate();
        let k2_writes = Arc::new(AtomicUsize::new(0));
        let count = k2_writes.clone();
        writer.set_write_hook(Some(Arc::new(move |key| {
            if key == "k1" {
                k1_hook(key);
            } else if key == "k2" {
                count.fetch_add(1, Ordering::Relaxed);
            }
        })));

        let meta = |key: &str| RecoveryMeta {
            key: key.into(),
            name: format!("{key}.pdf"),
            path: None,
            saved_at: 1,
            encrypted: false,
            instance: None,
            xfa_initialized: false,
            placed_signature: false,
            redactions: crate::Redactions::default(),
            no_revert_base: false,
            xfa_scripts_off: false,
        };
        writer.enqueue(pdfcraft_engine::DocId(1), store.clone(), meta("k1"), Arc::new(b"%PDF-1.7-k1".to_vec()), None, None).unwrap();
        entered.recv_timeout(Duration::from_secs(5)).expect("k1 write started");

        // While k1 is blocked in flight, enqueue two versions of k2; the first must be coalesced
        // away and only the newest bytes written once.
        let v1 = Arc::new(b"%PDF-1.7-v1".to_vec());
        let v1_weak = Arc::downgrade(&v1);
        writer.enqueue(pdfcraft_engine::DocId(2), store.clone(), meta("k2"), v1, None, None).unwrap();
        writer.enqueue(pdfcraft_engine::DocId(2), store.clone(), meta("k2"), Arc::new(b"%PDF-1.7-v2".to_vec()), None, None).unwrap();
        assert!(v1_weak.upgrade().is_none(), "superseded snapshot buffer must be dropped immediately");

        gate.release();
        let flushed = writer.flush();
        assert!(flushed.completed && flushed.failures.is_empty());
        assert_eq!(k2_writes.load(Ordering::Relaxed), 1, "coalesced key must write only once");
        assert_eq!(store.read("k2").unwrap(), b"%PDF-1.7-v2");
    }

    #[test]
    fn forget_recovery_prevents_in_flight_write_from_resurrecting_snapshot() {
        let dir = TestDir::new();
        let store = RecoveryStore::new(dir.path().join("recovery"));
        let ctx = egui::Context::default();
        let mut app = PdfCraftApp::new();
        app.ctx = Some(ctx.clone());
        app.enable_recovery(store.clone());

        let (entered, gate, hook) = test_gate();
        app.autosave_writer.set_write_hook(Some(hook));

        let bytes = app.session.create_blank(200.0, 300.0, 1).unwrap();
        let id = app.session.open_new("Work.pdf", bytes).unwrap();
        let base = Instant::now();
        frame(&mut app, &ctx, base);
        frame(&mut app, &ctx, base + Duration::from_secs(60));
        entered.recv_timeout(Duration::from_secs(5)).expect("in-flight write started");

        // Release the in-flight write concurrently with `forget_recovery`: forgetting must wait
        // for the in-flight write to finish before removing the files so they are never resurrected.
        let unblocker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            gate.release();
        });
        app.forget_recovery(id);
        unblocker.join().unwrap();
        app.flush_autosave();
        assert!(store.list().is_empty(), "forgotten snapshot must not be resurrected by an in-flight write");
    }

    #[test]
    fn failed_async_autosave_marks_document_due_and_retries_next_interval() {
        let dir = TestDir::new();
        let store_dir = dir.path().join("recovery");
        // Block directory creation with a regular file so the background write fails.
        std::fs::write(&store_dir, b"").unwrap();
        let store = RecoveryStore::new(&store_dir);
        let ctx = egui::Context::default();
        let repainted = Arc::new(AtomicBool::new(false));
        let repainted_flag = repainted.clone();
        ctx.set_request_repaint_callback(move |info| {
            if info.delay.is_zero() {
                repainted_flag.store(true, Ordering::Release);
            }
        });
        let mut app = PdfCraftApp::new();
        app.ctx = Some(ctx.clone());
        app.enable_recovery(store.clone());

        let bytes = app.session.create_blank(200.0, 300.0, 1).unwrap();
        let _id = app.session.open_new("Retry.pdf", bytes).unwrap();
        let base = Instant::now();
        frame(&mut app, &ctx, base);
        repainted.store(false, Ordering::Release);
        frame(&mut app, &ctx, base + Duration::from_secs(60));

        // Wait for both the failure flag and the worker's immediate `request_repaint()` callback
        // before polling so settling frames cannot race with the repaint notification.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !app.autosave_writer.shared.has_failures.load(Ordering::Acquire) || !repainted.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "background write did not report failure and request repaint");
            std::thread::sleep(Duration::from_millis(2));
        }
        let mut delay = frame(&mut app, &ctx, base + Duration::from_secs(61));
        assert!(app.session.has_pending_autosave(), "failed async write must leave document due");
        // Settle egui's immediate wakeup from the worker's `request_repaint()` so the bounded retry
        // deadline is reported.
        for _ in 0..4 {
            delay = frame(&mut app, &ctx, base + Duration::from_secs(61));
        }
        assert!(delay > Duration::ZERO && delay <= Duration::from_secs(60), "retry deadline: {delay:?}");

        // Unblock the folder and advance to the next interval: retry must succeed asynchronously.
        std::fs::remove_file(&store_dir).unwrap();
        frame(&mut app, &ctx, base + Duration::from_secs(120));
        app.flush_autosave();
        assert_eq!(store.list().len(), 1, "next interval must write the snapshot once unblocked");
        assert!(!app.session.has_pending_autosave());
    }

    #[test]
    fn hung_autosave_times_out_cancel_flush_and_drop_and_cleans_up_late_write() {
        let dir = TestDir::new();
        let store = RecoveryStore::new(dir.path().join("recovery"));
        let mut writer = AutosaveWriter::default();
        writer.set_wait_timeout(Some(Duration::from_millis(40)));

        let (entered, gate, hook) = test_gate();
        writer.set_write_hook(Some(hook));

        let meta = RecoveryMeta {
            key: "hung".into(),
            name: "Hung.pdf".into(),
            path: None,
            saved_at: 1,
            encrypted: false,
            instance: None,
            xfa_initialized: false,
            placed_signature: false,
            redactions: crate::Redactions::default(),
            no_revert_base: false,
            xfa_scripts_off: false,
        };
        writer.enqueue(pdfcraft_engine::DocId(1), store.clone(), meta, Arc::new(b"%PDF-1.7-hung".to_vec()), None, None).unwrap();
        entered.recv_timeout(Duration::from_secs(5)).expect("hung write started");

        let started = Instant::now();
        assert!(!writer.cancel_and_wait_key("hung"), "timed-out cancel must return false so UI skips sync removal");
        assert!(started.elapsed() < Duration::from_secs(2), "cancel_and_wait_key must bound waiting on hung storage");

        let started = Instant::now();
        let flushed = writer.flush();
        assert!(!flushed.completed, "flush must report incomplete while a hung write is still in flight");
        assert!(started.elapsed() < Duration::from_secs(2), "flush must bound waiting on hung storage");

        let shared = writer.shared.clone();
        let started = Instant::now();
        drop(writer);
        assert!(started.elapsed() < Duration::from_secs(2), "drop must detach a hung worker instead of blocking forever");

        // Once the stalled write eventually completes, the cancelled snapshot must be cleaned up.
        gate.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !lock_writer(&shared.state).exited {
            assert!(Instant::now() < deadline, "detached worker did not finish after gate release");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(store.list().is_empty(), "late-finishing cancelled write must not leave a resurrected snapshot");
    }

    #[test]
    fn stalled_flush_marks_document_due_and_skips_racing_sync_autosave() {
        let dir = TestDir::new();
        let store = RecoveryStore::new(dir.path().join("recovery"));
        let ctx = egui::Context::default();
        let mut app = PdfCraftApp::new();
        app.ctx = Some(ctx.clone());
        app.enable_recovery(store.clone());
        app.autosave_writer.set_wait_timeout(Some(Duration::from_millis(40)));

        let (entered, gate, hook) = test_gate();
        app.autosave_writer.set_write_hook(Some(hook));

        let bytes = app.session.create_blank(200.0, 300.0, 1).unwrap();
        let id = app.session.open_new("Stalled.pdf", bytes).unwrap();
        let base = Instant::now();
        frame(&mut app, &ctx, base);
        frame(&mut app, &ctx, base + Duration::from_secs(60));
        entered.recv_timeout(Duration::from_secs(5)).expect("background write started");

        // Flush times out while the background write is still stalled: must report incomplete,
        // mark the document due again, and refuse to race a synchronous write under the same key.
        assert!(!app.flush_autosave());
        assert!(app.session.autosave_due(id), "incomplete flush must leave the in-flight document due");
        app.autosave_now();
        assert!(store.list().is_empty(), "autosave_now must not race a synchronous write past a stalled worker");
        assert!(app.session.autosave_due(id));

        // Releasing the worker finishes the stalled write cleanly.
        gate.release();
        app.autosave_writer.set_wait_timeout(Some(Duration::from_secs(5)));
        assert!(app.flush_autosave());
        assert_eq!(store.list().len(), 1);
    }

    #[test]
    fn cancelled_partial_write_failure_still_cleans_up_orphaned_pdf() {
        let dir = TestDir::new();
        let store_dir = dir.path().join("recovery");
        let store = RecoveryStore::new(&store_dir);
        let mut writer = AutosaveWriter::default();
        writer.set_wait_timeout(Some(Duration::from_millis(40)));

        // Block only the `.json` sidecar path with a directory so `RecoveryStore::write` writes
        // the `.pdf` successfully and then fails while writing `.json`.
        std::fs::create_dir_all(store_dir.join("partial.json")).unwrap();
        let (entered, gate, hook) = test_gate();
        writer.set_write_hook(Some(hook));

        let meta = RecoveryMeta {
            key: "partial".into(),
            name: "Partial.pdf".into(),
            path: None,
            saved_at: 1,
            encrypted: false,
            instance: None,
            xfa_initialized: false,
            placed_signature: false,
            redactions: crate::Redactions::default(),
            no_revert_base: false,
            xfa_scripts_off: false,
        };
        writer.enqueue(pdfcraft_engine::DocId(1), store.clone(), meta, Arc::new(b"%PDF-1.7-partial".to_vec()), None, None).unwrap();
        entered.recv_timeout(Duration::from_secs(5)).expect("partial write started");
        assert!(!writer.cancel_and_wait_key("partial"));

        gate.release();
        writer.set_wait_timeout(Some(Duration::from_secs(5)));
        let flushed = writer.flush();
        assert!(flushed.completed);
        assert!(!store_dir.join("partial.pdf").exists(), "orphaned PDF from cancelled partial write must be removed");
    }

    #[test]
    fn exited_worker_does_not_block_waiters_and_restarts_on_next_enqueue() {
        let dir = TestDir::new();
        let store = RecoveryStore::new(dir.path().join("recovery"));
        let mut writer = AutosaveWriter::default();

        let meta = |key: &str| RecoveryMeta {
            key: key.into(),
            name: format!("{key}.pdf"),
            path: None,
            saved_at: 1,
            encrypted: false,
            instance: None,
            xfa_initialized: false,
            placed_signature: false,
            redactions: crate::Redactions::default(),
            no_revert_base: false,
            xfa_scripts_off: false,
        };
        writer.enqueue(pdfcraft_engine::DocId(1), store.clone(), meta("first"), Arc::new(b"%PDF-1.7-1".to_vec()), None, None).unwrap();
        let flushed = writer.flush();
        assert!(flushed.completed && flushed.failures.is_empty());

        // Stop the worker thread early while leaving the writer alive.
        {
            let mut state = lock_writer(&writer.shared.state);
            state.closed = true;
        }
        writer.shared.changed.notify_all();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !lock_writer(&writer.shared.state).exited {
            assert!(Instant::now() < deadline, "worker did not exit");
            std::thread::sleep(Duration::from_millis(2));
        }

        // Even with a long timeout, waiters must notice the exited worker immediately.
        writer.set_wait_timeout(Some(Duration::from_secs(30)));
        {
            let mut state = lock_writer(&writer.shared.state);
            state.in_flight = Some((pdfcraft_engine::DocId(9), "stale".into(), 99));
        }
        let started = Instant::now();
        assert!(writer.cancel_and_wait_key("stale"));
        let flushed = writer.flush();
        assert!(!flushed.completed);
        assert!(started.elapsed() < Duration::from_secs(2), "waiters must not hang when worker has exited");

        // Enqueueing a new snapshot must respawn the worker and write cleanly.
        writer.enqueue(pdfcraft_engine::DocId(2), store.clone(), meta("second"), Arc::new(b"%PDF-1.7-2".to_vec()), None, None).unwrap();
        let flushed = writer.flush();
        assert!(flushed.completed && flushed.failures.is_empty());
        assert_eq!(store.read("second").unwrap(), b"%PDF-1.7-2");
    }

    #[test]
    fn handoff_bundle_round_trips_once_stays_out_of_recovery_list_and_rejects_bad_names() {
        let dir = TestDir::new();
        let store = RecoveryStore::new(dir.path().join("recovery"));
        store.claim();
        let meta = HandoffMeta {
            name: "Draft.pdf".into(),
            path: Some("/tmp/Draft.pdf".into()),
            dirty: true,
            placed_signature: true,
            redactions: crate::Redactions { applied: 2, undone_after_save: 0, saved_cut_off: false },
            instance: store.instance(),
            xfa_scripts_off: false,
        };
        let payload = b"%PDF-1.7\n%handoff-payload\n".to_vec();

        let name = store.write_handoff(&meta, &payload).unwrap();
        assert!(RecoveryStore::is_handoff_name(&name));
        assert!(store.has_handoff(&name));
        // While the parent instance is live, the in-flight handoff is invisible to list()/clear().
        assert!(store.list().is_empty(), "live handoff bundle is invisible to crash recovery list");
        let peer = RecoveryStore::new(dir.path().join("recovery"));
        assert!(peer.list().is_empty(), "live handoff bundle is invisible to another instance");
        store.clear();
        // read_handoff leaves the bundle intact until explicitly removed.
        assert_eq!(store.read_handoff(&name).unwrap(), (meta.clone(), payload.clone()));
        assert!(store.has_handoff(&name));
        assert_eq!(store.take_handoff(&name).unwrap(), (meta.clone(), payload.clone()));
        assert!(!store.has_handoff(&name));
        // One-shot consumption removes both files.
        assert!(store.take_handoff(&name).is_err(), "handoff bundle can only be consumed once");

        // Oversized payloads are rejected on both write and read before reading unbounded bytes.
        let big = vec![b'x'; 256];
        assert!(store.write_handoff_with_limit(&meta, &big, 128).is_err(), "oversized write rejected");
        let staged_big = store.write_handoff_with_limit(&meta, &big, 256).unwrap();
        assert!(store.read_handoff_with_limit(&staged_big, 128).is_err(), "oversized read rejected");
        store.remove_handoff(&staged_big);
        assert!(!store.has_handoff(&staged_big));

        // Invalid / traversal names are rejected without touching unrelated files.
        std::fs::write(dir.path().join("handoff-outside.bin"), b"keep").unwrap();
        std::fs::write(dir.path().join("handoff-outside.meta"), b"keep").unwrap();
        for bad in ["../handoff-outside", "handoff-", "other-123", "handoff-1.bin", "handoff-a/b"] {
            assert!(!RecoveryStore::is_handoff_name(bad), "expected invalid: {bad}");
            assert!(store.take_handoff(bad).is_err());
            store.remove_handoff(bad);
        }
        assert!(dir.path().join("handoff-outside.bin").exists());
        assert!(dir.path().join("handoff-outside.meta").exists());

        // remove_handoff cleans up unconsumed bundles.
        let orphan = store.write_handoff(&meta, &payload).unwrap();
        store.remove_handoff(&orphan);
        assert!(store.take_handoff(&orphan).is_err());

        // Once the parent instance releases its lock (crash), an orphaned handoff bundle is
        // surfaced by list(), readable via read(), and sweepable via clear().
        let crashed = store.write_handoff(&meta, &payload).unwrap();
        store.release();
        let next = RecoveryStore::new(dir.path().join("recovery"));
        next.claim();
        let listed = next.list();
        assert_eq!(listed.len(), 1, "orphaned handoff surfaced after parent crash");
        assert_eq!(listed[0].key, crashed);
        assert_eq!(listed[0].name, "Draft.pdf");
        assert!(listed[0].xfa_initialized);
        assert_eq!(next.read(&crashed).unwrap(), payload);
        next.clear();
        assert!(!next.has_handoff(&crashed), "Discard all / clear sweeps orphaned handoff bundles");
    }

    #[test]
    fn recovered_document_is_adopted_by_live_instance_and_not_offered_again() {
        let dir = TestDir::new();
        let pdf = include_bytes!("../../tests/data/form.pdf");

        // Simulate a crashed first instance leaving an autosave snapshot behind.
        let crashed_store = RecoveryStore::new(dir.path());
        let mut crashed = crate::PdfCraftApp::new();
        crashed.enable_recovery(crashed_store.clone());
        crashed.open_bytes("Bescheid.pdf", Some("/tmp/Bescheid.pdf".into()), pdf.to_vec()).unwrap();
        let id = crashed.views[0].id;
        crashed.session.apply(id, pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 }).unwrap();
        crashed.autosave_now();
        crashed_store.release();
        drop(crashed);

        // Window A starts and recovers the snapshot; its sidecar must now name Window A's live lock.
        let store_a = RecoveryStore::new(dir.path());
        let mut win_a = crate::PdfCraftApp::new();
        win_a.enable_recovery(store_a.clone());
        assert_eq!(win_a.recoverable.len(), 1);
        let key = win_a.recoverable[0].key.clone();
        win_a.recover(&[key]);
        assert_eq!(win_a.views.len(), 1);

        // Window B opens while Window A is still alive: the recovered snapshot must NOT be offered again.
        let store_b = RecoveryStore::new(dir.path());
        store_b.claim();
        assert!(store_b.list().is_empty(), "already-recovered snapshot must be hidden from new windows");
    }

    #[test]
    fn undoing_back_to_clean_drops_stale_autosave_snapshot() {
        let dir = TestDir::new();
        let pdf = include_bytes!("../../tests/data/form.pdf");

        let store = RecoveryStore::new(dir.path());
        let mut app = crate::PdfCraftApp::new();
        app.enable_recovery(store.clone());
        app.open_bytes("clean.pdf", Some("/tmp/clean.pdf".into()), pdf.to_vec()).unwrap();
        let id = app.views[0].id;
        app.session.apply(id, pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 }).unwrap();
        app.autosave_now();
        assert!(app.recovery_keys.contains_key(&id), "snapshot exists while dirty");

        // Undo returns the document to clean: the stale autosave snapshot must be removed at once.
        app.undo();
        assert!(!app.session.get(id).unwrap().dirty);
        assert!(!app.recovery_keys.contains_key(&id), "snapshot key cleared on clean undo");
        store.release();
        drop(app);

        let next = RecoveryStore::new(dir.path());
        next.claim();
        assert!(next.list().is_empty(), "undone changes must not be offered after a subsequent crash");
    }

    #[test]
    fn sweep_stale_removes_old_open_acks_staging_temps_and_dead_locks() {
        let dir = TestDir::new();
        let store = RecoveryStore::new(dir.path());
        store.claim();

        let ack = store.create_open_ack().unwrap();
        let dead_lock = dir.path().join("instance-999999-0.lock");
        std::fs::write(&dead_lock, b"").unwrap();
        let staging_tmp = dir.path().join(".1.json.pdfcraft-0000000000000001.tmp");
        std::fs::write(&staging_tmp, b"partial").unwrap();

        // A freshly created unlocked lock (such as a concurrently starting window before `try_lock`)
        // must NOT be swept by the default 1-hour threshold.
        store.sweep_stale();
        assert!(dead_lock.exists(), "fresh lock file must not be swept before max_age");
        assert!(dir.path().join(&ack).exists(), "fresh open-ack must not be swept before max_age");
        assert!(staging_tmp.exists(), "fresh staging temp must not be swept before max_age");

        // Sweep with zero max_age removes the ack, staging temp, and dead lock while keeping our own lock.
        store.sweep_stale_older_than(std::time::Duration::ZERO);
        assert!(!dir.path().join(&ack).exists(), "stale open-ack swept");
        assert!(!dead_lock.exists(), "dead instance lock swept");
        assert!(!staging_tmp.exists(), "stale staging temp swept");
        let own = store.instance().unwrap();
        assert!(dir.path().join(own).exists(), "live instance lock kept");
    }

    #[test]
    fn undoing_back_to_clean_does_not_block_on_in_flight_autosave_and_still_removes_snapshot() {
        let dir = TestDir::new();
        let pdf = include_bytes!("../../tests/data/form.pdf");

        let store = RecoveryStore::new(dir.path());
        let mut app = crate::PdfCraftApp::new();
        let ctx = egui::Context::default();
        app.ctx = Some(ctx.clone());
        app.run_inline = false;
        app.enable_recovery(store.clone());
        app.open_bytes("async-clean.pdf", Some("/tmp/async-clean.pdf".into()), pdf.to_vec()).unwrap();
        let id = app.views[0].id;
        app.session.apply(id, pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 }).unwrap();

        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let entered_hook = entered.clone();
        let release_hook = release.clone();
        app.autosave_writer.set_write_hook(Some(Arc::new(move |_| {
            {
                let mut g = entered_hook.0.lock().unwrap();
                *g = true;
                entered_hook.1.notify_all();
            }
            let mut g = release_hook.0.lock().unwrap();
            while !*g {
                g = release_hook.1.wait(g).unwrap();
            }
        })));

        app.autosave_async(&ctx);
        {
            let mut g = entered.0.lock().unwrap();
            while !*g {
                g = entered.1.wait(g).unwrap();
            }
        }

        // Undo while the background write is still stalled in the hook: must return immediately
        // without waiting for the hook or the 5-second timeout.
        let t0 = std::time::Instant::now();
        app.undo();
        assert!(t0.elapsed() < std::time::Duration::from_millis(500), "undo must not block on in-flight autosave");
        assert!(!app.recovery_keys.contains_key(&id));

        // Let the background write finish, then flush: the worker must remove the cancelled snapshot.
        {
            let mut g = release.0.lock().unwrap();
            *g = true;
            release.1.notify_all();
        }
        assert!(app.flush_autosave());
        store.release();
        drop(app);

        let next = RecoveryStore::new(dir.path());
        next.claim();
        assert!(next.list().is_empty(), "cancelled in-flight snapshot must be removed once worker finishes");
    }

    #[test]
    fn undoing_back_to_clean_cancels_pending_handoff_even_while_autosave_writer_is_stalled() {
        let dir = TestDir::new();
        let pdf = include_bytes!("../../tests/data/form.pdf");

        let store = RecoveryStore::new(dir.path());
        let mut app = crate::PdfCraftApp::new();
        let ctx = egui::Context::default();
        app.ctx = Some(ctx.clone());
        app.run_inline = false;
        let launched = Arc::new(Mutex::new(Vec::<crate::new_window::NewWindowRequest>::new()));
        let sink = Arc::clone(&launched);
        app.new_window_launcher = Some(Arc::new(move |req| {
            sink.lock().unwrap().push(req.clone());
            Ok(())
        }));
        app.enable_recovery(store.clone());
        app.open_bytes("stalled-handoff.pdf", Some("/tmp/stalled-handoff.pdf".into()), pdf.to_vec()).unwrap();
        let id = app.views[0].id;
        app.session.apply(id, pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 }).unwrap();

        // Stage and launch a handoff synchronously via `open_tab_in_new_window_sync`.
        app.open_tab_in_new_window_sync(0, None).unwrap();
        let req = launched.lock().unwrap().remove(0);
        let handoff = req.handoff.unwrap();
        let ack = req.open_ack.unwrap();
        assert!(store.has_handoff(&handoff));

        // Stall `autosave_writer` on an in-flight write.
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let entered_hook = entered.clone();
        let release_hook = release.clone();
        app.autosave_writer.set_write_hook(Some(Arc::new(move |_| {
            {
                let mut g = entered_hook.0.lock().unwrap();
                *g = true;
                entered_hook.1.notify_all();
            }
            let mut g = release_hook.0.lock().unwrap();
            while !*g {
                g = release_hook.1.wait(g).unwrap();
            }
        })));
        app.autosave_async(&ctx);
        {
            let mut g = entered.0.lock().unwrap();
            while !*g {
                g = entered.1.wait(g).unwrap();
            }
        }

        // Undo back to clean while `autosave_writer` is STILL stalled: UI returns immediately AND
        // the pending handoff is cancelled independently of the stalled autosave queue.
        let t0 = std::time::Instant::now();
        app.undo();
        assert!(t0.elapsed() < std::time::Duration::from_millis(500), "undo must not block");
        assert!(app.wait_pending_handoff_cancels(Some(id)));
        assert!(!store.has_handoff(&handoff), "handoff removed while autosave writer is still stalled");
        assert_eq!(store.poll_open_ack(&ack), OpenAckState::Failed, "open-ack cancelled while autosave writer is still stalled");
        // Missing (already swept) open-ack marker returns Missing so caller doesn't delete handoff.
        assert_eq!(store.commit_open_ack_if_pending(&ack, Some("fp")), OpenAckCommit::Missing);

        // Unblock the stalled writer so cleanup finishes cleanly.
        {
            let mut g = release.0.lock().unwrap();
            *g = true;
            release.1.notify_all();
        }
        assert!(app.flush_autosave());
    }

    #[test]
    fn prompt_lock_blocks_duplicate_recovery_modal_and_allows_later_crash_discovery() {
        let dir = TestDir::new();
        let pdf = include_bytes!("../../tests/data/form.pdf");

        // Crash 1 leaves a snapshot behind.
        let crashed1_store = RecoveryStore::new(dir.path());
        let mut crashed1 = crate::PdfCraftApp::new();
        crashed1.enable_recovery(crashed1_store.clone());
        crashed1.open_bytes("first.pdf", Some("/tmp/first.pdf".into()), pdf.to_vec()).unwrap();
        let id1 = crashed1.views[0].id;
        crashed1.session.apply(id1, pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 }).unwrap();
        crashed1.autosave_now();
        crashed1_store.release();
        drop(crashed1);

        // Window A starts and shows Dialog::Recovery (holding `.recovery-prompt.lock`).
        let store_a = RecoveryStore::new(dir.path());
        let mut win_a = crate::PdfCraftApp::new();
        win_a.enable_recovery(store_a.clone());
        assert_eq!(win_a.dialog, Some(crate::Dialog::Recovery));
        assert_eq!(win_a.recoverable.len(), 1);

        // Window B starts while Window A's Recovery dialog is still unanswered: must NOT duplicate,
        // and records a deferred scan so it still discovers new leftovers once Window A finishes.
        let store_b = RecoveryStore::new(dir.path());
        let mut win_b = crate::PdfCraftApp::new();
        win_b.enable_recovery(store_b.clone());
        assert_eq!(win_b.dialog, None, "concurrent window must not duplicate active Recovery dialog");
        assert!(win_b.recoverable.is_empty());
        assert!(win_b.recovery_scan_pending, "deferred recovery scan queued while prompt lock is busy");

        // Window A recovers Doc 1 -> sidecar adopted and prompt lock released.
        let key1 = win_a.recoverable[0].key.clone();
        win_a.recover(&[key1]);
        assert_eq!(win_a.dialog, None);

        // Window B retries its deferred scan now that the prompt lock is free: Window A's live doc
        // is hidden, so no duplicate dialog opens and the deferred flag clears.
        win_b.sync_recovery_prompt_lock();
        assert_eq!(win_b.dialog, None);
        assert!(!win_b.recovery_scan_pending);

        // Later, Window B edits Doc 2 and crashes while Window A is still alive.
        win_b.open_bytes("second.pdf", Some("/tmp/second.pdf".into()), pdf.to_vec()).unwrap();
        let id2 = win_b.views[0].id;
        win_b.session.apply(id2, pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 }).unwrap();
        win_b.autosave_now();
        store_b.release();
        drop(win_b);

        // Window C starts while Window A is still alive: discovers Window B's new crash leftover
        // without re-offering Window A's live document!
        let store_c = RecoveryStore::new(dir.path());
        let mut win_c = crate::PdfCraftApp::new();
        win_c.enable_recovery(store_c.clone());
        assert_eq!(win_c.dialog, Some(crate::Dialog::Recovery));
        assert_eq!(win_c.recoverable.len(), 1);
        assert_eq!(win_c.recoverable[0].name, "second.pdf");
    }

    #[test]
    fn recovery_scan_retry_delay_backs_off_to_10_seconds() {
        assert_eq!(recovery_scan_retry_delay(0), std::time::Duration::from_secs(1));
        assert_eq!(recovery_scan_retry_delay(1), std::time::Duration::from_secs(2));
        assert_eq!(recovery_scan_retry_delay(2), std::time::Duration::from_secs(5));
        assert_eq!(recovery_scan_retry_delay(3), std::time::Duration::from_secs(10));
        assert_eq!(recovery_scan_retry_delay(u8::MAX), std::time::Duration::from_secs(10));
    }
}
