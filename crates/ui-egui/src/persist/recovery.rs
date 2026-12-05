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

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use crate::PdfCraftApp;

/// How often unsaved changes are written to the recovery folder.
pub const AUTOSAVE_SECS: f64 = 60.0;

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
}

/// The recovery folder.
#[derive(Clone, Debug)]
pub struct RecoveryStore {
    dir: PathBuf,
    /// This instance's lock, held while it runs and shared by the store's clones (one store,
    /// one instance). Unset until [`claim`](Self::claim); `Some(None)` when claiming failed
    /// (the folder can't be written, or the platform has no file locks).
    lock: Arc<OnceLock<Option<InstanceLock>>>,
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

/// Tells this process's stores apart: tests make several, and a dropped one's lock is free.
static CLAIMS: AtomicU64 = AtomicU64::new(0);

impl RecoveryStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into(), lock: Arc::default() }
    }

    /// Create the folder if it is missing. On Unix only the owner may open it: snapshots are
    /// unsaved copies of open documents, and with the default mode other accounts on the
    /// machine could read them. A folder an earlier version made is tightened too. A volume
    /// that can't change modes (FAT, some network shares) works as before, with one warning in
    /// the log.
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

    /// Mark the folder as in use by a running instance (see the module doc). Without a lock
    /// (the folder can't be written, or the platform has no file locks) snapshots are written
    /// and offered as before.
    pub fn claim(&self) {
        self.lock.get_or_init(|| {
            if let Err(e) = self.create_dir() {
                log::warn!("recovery folder {} can't be made: {e}", self.dir.display());
                return None;
            }
            let name = format!("instance-{}-{}.lock", std::process::id(), CLAIMS.fetch_add(1, Ordering::Relaxed));
            let path = self.dir.join(&name);
            let locked = File::options().read(true).write(true).create(true).truncate(false).open(&path).and_then(|file| match file.try_lock() {
                Ok(()) => Ok(file),
                Err(TryLockError::WouldBlock) => Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "held by another instance")),
                Err(TryLockError::Error(e)) => Err(e),
            });
            match locked {
                Ok(file) => Some(InstanceLock { name, path, file: Mutex::new(Some(file)) }),
                Err(e) => {
                    let _ = std::fs::remove_file(&path);
                    log::warn!("recovery folder {} can't be claimed: {e}", self.dir.display());
                    None
                }
            }
        });
    }

    /// Let the folder go while this instance still runs, keeping every snapshot: a second
    /// instance then offers them as a crash's leftovers. For a restart, whose next process
    /// recovers what this one leaves unsaved. Snapshots written after this name no instance.
    /// A store never claimed can't claim afterwards.
    pub fn release(&self) {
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

    /// Whether `meta` was written by another instance that is still running. A lock file that
    /// is no longer held is a crash's leftover and is removed. The name comes from the sidecar,
    /// which is untrusted, so only a plain `instance-….lock` name in the folder is looked at.
    fn written_by_a_live_instance(&self, meta: &RecoveryMeta) -> bool {
        let Some(name) = meta.instance.as_deref() else { return false };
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
        self.create_dir()?;
        crate::editing::write_atomically(&self.dir.join(format!("{}.pdf", meta.key)).to_string_lossy(), bytes)?;
        let json = serde_json::to_vec_pretty(meta).map_err(std::io::Error::other)?;
        crate::editing::write_atomically(&self.dir.join(format!("{}.json", meta.key)).to_string_lossy(), &json)
    }

    pub fn remove(&self, key: &str) {
        let _ = std::fs::remove_file(self.dir.join(format!("{key}.json")));
        let _ = std::fs::remove_file(self.dir.join(format!("{key}.pdf")));
    }

    /// Snapshots, newest first, leaving out what another running instance is autosaving.
    /// Listing never removes a snapshot; missing metadata uses the file name.
    pub fn list(&self) -> Vec<RecoveryMeta> {
        let Ok(dir) = std::fs::read_dir(&self.dir) else { return Vec::new() };
        let mut out = Vec::new();
        for entry in dir.flatten() {
            let path = entry.path();
            if path.extension().and_then(std::ffi::OsStr::to_str) != Some("pdf") || !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let Some(key) = path.file_stem().and_then(std::ffi::OsStr::to_str) else { continue };
            let meta = read_meta(&path.with_extension("json"))
                .and_then(|m| if m.key == key { Ok(m) } else { Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "snapshot key mismatch")) });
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
                }
            }));
        }
        out.retain(|m| !self.written_by_a_live_instance(m));
        out.sort_by_key(|m| std::cmp::Reverse(m.saved_at));
        out
    }

    /// Rewrite `meta`'s sidecar when it is missing, unreadable or names another key (a snapshot
    /// recovered without metadata), so damaged metadata doesn't stay behind. The PDF is untouched.
    pub fn repair_meta(&self, meta: &RecoveryMeta) {
        let path = self.dir.join(format!("{}.json", meta.key));
        let readable = read_meta(&path).is_ok_and(|m| m.key == meta.key);
        if readable {
            return;
        }
        let written = serde_json::to_vec_pretty(meta)
            .map_err(std::io::Error::other)
            .and_then(|json| crate::editing::write_atomically(&path.to_string_lossy(), &json));
        if let Err(e) = written {
            log::warn!("couldn't replace recovery metadata {}: {e}", path.display());
        }
    }

    ///
    /// Only a regular file is read, and no more than it held when it was opened: anyone who can
    /// write the recovery folder can put a FIFO there, which would hold the read forever, or a
    /// link to a device such as `/dev/zero`, which never ends (#3923). Snapshots have no size
    /// limit of their own, as autosave writes whatever the document holds.
    pub fn read(&self, key: &str) -> std::io::Result<Vec<u8>> {
        use std::io::Read;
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
            // Only sidecars whose PDF is gone: they hold no document content.
            if path.extension().and_then(std::ffi::OsStr::to_str) == Some("json")
                && entry.file_type().is_ok_and(|t| t.is_file())
                && !path.with_extension("pdf").exists()
            {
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
        self.create_dir()?;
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

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl PdfCraftApp {
    /// Turn on autosave into `store`, and look for documents a previous session left behind.
    pub fn enable_recovery(&mut self, store: RecoveryStore) {
        store.claim();
        self.recoverable = store.list();
        if !self.recoverable.is_empty() {
            self.dialog = Some(crate::Dialog::Recovery);
        }
        self.recovery = Some(store);
    }

    /// Write snapshots of documents changed since the last autosave (called periodically).
    pub fn autosave_now(&mut self) {
        let Some(store) = self.recovery.clone() else { return };
        self.autosave_into(&store);
    }

    /// [`Self::autosave_now`] into `store`. A snapshot that could not be written leaves its
    /// document due ([`pdfcraft_engine::Session::autosave_due`]).
    pub(crate) fn autosave_into(&mut self, store: &RecoveryStore) {
        for snap in self.session.autosave_snapshots() {
            let key = self.recovery_keys.entry(snap.doc).or_insert_with(|| format!("{}-{}-{}", now_secs(), std::process::id(), snap.doc.0)).clone();
            let meta =
                RecoveryMeta { key, name: snap.name, path: snap.path, saved_at: now_secs(), encrypted: snap.encrypted, instance: store.instance() };
            if let Err(e) = store.write(&meta, &snap.bytes) {
                log::warn!("autosave failed: {e}");
                // Still due: the next autosave writes it. After `renew_recovery` there is no
                // older snapshot to fall back on.
                self.session.autosave_failed(snap.doc);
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

    /// Drop a document's recovery entry (it was saved, discarded or closed).
    pub(crate) fn forget_recovery(&mut self, doc: pdfcraft_engine::DocId) {
        // Saved (to a destination the user chose), closed or reloaded from its file: the path is
        // no longer only what the sidecar said.
        self.recovered_paths.remove(&doc);
        if let (Some(store), Some(key)) = (&self.recovery, self.recovery_keys.remove(&doc)) {
            store.remove(&key);
        }
    }

    /// Replace a document's recovery snapshot with its current state now. After an edit that takes
    /// content out (Apply Redactions, Sanitize, Remove Hidden Information), the last snapshot still
    /// holds what went, until the next autosave, and for good if the app is killed before then.
    pub(crate) fn renew_recovery(&mut self, doc: pdfcraft_engine::DocId) {
        self.forget_recovery(doc);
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
            self.autosave_now();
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
            match self.open_bytes(&meta.name, None, bytes) {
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
    }

    /// The most recently opened tab came from `meta`: keep its recovery entry and path.
    pub(crate) fn finish_recovery(&mut self, meta: &RecoveryMeta) {
        let Some(id) = self.views.last().map(|v| v.id) else { return };
        self.session.mark_recovered(id, meta.path.clone());
        if meta.path.is_some() {
            self.recovered_paths.insert(id);
        }
        self.recovery_keys.insert(id, meta.key.clone());
        // A snapshot recovered without readable metadata gets a fresh sidecar now, so the
        // damaged one doesn't linger until the next autosave (or forever, if none comes).
        if let Some(store) = &self.recovery {
            let mut meta = meta.clone();
            if let Some(doc) = self.session.get(id) {
                meta.encrypted = doc.info.encrypted;
            }
            store.repair_meta(&meta);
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
    }

    /// Clean shutdown: documents were saved or discarded, so nothing needs recovering.
    pub fn shutdown_recovery(&mut self) {
        if self.first_dirty().is_none()
            && let Some(store) = &self.recovery
        {
            for key in self.recovery_keys.values() {
                store.remove(key);
            }
            self.recovery_keys.clear();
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
        let meta = RecoveryMeta { key: "k".into(), name: "a.pdf".into(), path: None, saved_at: 0, encrypted: false, instance: store.instance() };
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
