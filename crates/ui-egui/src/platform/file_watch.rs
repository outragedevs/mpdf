//! Reload a document when its file changes on disk (#431): a LaTeX or Typst build rewriting the
//! PDF that is open shows its new version without reopening it.
//!
//! Cheap by design. One worker thread looks at each open file's metadata (no reading) every
//! [`IDLE`], and blocks without waking at all while no open document has a file. A changed file
//! is read only once it has stopped changing ([`SETTLE`] apart) and ends like a whole PDF: its
//! last KiB is read first, so a file still being written costs one small read. The new bytes go
//! to the UI thread, which is woken for them: a clean document is reloaded in place, keeping its
//! tab, page, zoom and scroll; one with unsaved changes gets a notice instead. PdfCraft's own
//! saves are recognised by the file's stamp after writing, so they never reload.

use std::collections::{HashMap, HashSet};
use std::fs::{File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use pdfcraft_engine::DocId;

use crate::PdfCraftApp;

/// Initial cadence for a focused, visible local file right after focus or a change.
pub const IDLE: Duration = Duration::from_millis(250);
/// Upper bound of exponential backoff for an unchanged focused local file.
pub const IDLE_MAX: Duration = Duration::from_secs(5);
/// Initial cadence for a focused, visible file on a UNC / network path.
pub const REMOTE_IDLE: Duration = Duration::from_secs(2);
/// Cadence for background (non-visible) tabs while the window is focused, and remote backoff cap.
pub const BACKGROUND_IDLE: Duration = Duration::from_secs(10);
/// How long a changed file must stay the same before it is read: writers pause between chunks.
pub const SETTLE: Duration = Duration::from_millis(40);
/// How much of the end of a changed file is read to see whether it is a whole PDF.
const TAIL: usize = 1024;

/// One version of a file, told apart without reading it: its length and modification time, and
/// what the platform adds (Unix: device, inode and change time; Windows: creation and last-write
/// times in 100 ns ticks). The modification time alone is coarse on FAT and some network
/// drives, and a rebuild can keep the length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    extra: [u64; 4],
}

impl Stamp {
    fn of(meta: &Metadata) -> Self {
        #[cfg(unix)]
        let extra = {
            use std::os::unix::fs::MetadataExt;
            [meta.dev(), meta.ino(), meta.ctime().cast_unsigned(), meta.ctime_nsec().cast_unsigned()]
        };
        #[cfg(windows)]
        let extra = {
            use std::os::windows::fs::MetadataExt;
            [meta.creation_time(), meta.last_write_time(), 0, 0]
        };
        #[cfg(not(any(unix, windows)))]
        let extra = [0; 4];
        Self { len: meta.len(), modified: meta.modified().ok(), extra }
    }

    /// Only Unix change-time differs: metadata may have changed without a content edit.
    fn metadata_only_candidate(self, other: Self) -> bool {
        #[cfg(unix)]
        {
            self.len == other.len && self.modified == other.modified && self.extra.get(..2) == other.extra.get(..2)
        }
        #[cfg(not(unix))]
        {
            let _ = other;
            false
        }
    }

    /// The file at `path` now; `None` when it is missing, not a file or can't be read.
    pub fn at(path: &str) -> Option<Self> {
        std::fs::metadata(path).ok().filter(Metadata::is_file).map(|m| Self::of(&m))
    }
}

/// A file to watch, as the UI thread sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct Watched {
    pub doc: DocId,
    pub path: String,
    /// The version PdfCraft last read or wrote (`None`: the first one the watcher sees).
    pub known: Option<Stamp>,
    /// Which reading or writing of the file by PdfCraft this is for (an open, a save, Save As):
    /// a version the watcher found for an earlier one is older than the document is now.
    pub epoch: u64,
    /// Whether this document is currently shown in a visible pane (active or split front tab).
    pub visible: bool,
}

/// Message sent from the UI thread to the watcher worker whenever the watched set or window
/// focus/minimised state changes.
#[derive(Clone, Debug, PartialEq)]
struct WatchState {
    files: Vec<Watched>,
    /// `true` while the app window is focused and not minimised; `false` parks the worker thread
    /// with no timer wakeups or metadata polling until focus returns.
    active: bool,
}

/// Whether `path` names a UNC / network share (avoid aggressive polling over SMB).
/// Distinguishes Windows verbatim/device local paths (`\\?\C:\...`, `\\.\...`) from extended UNC
/// paths (`\\?\UNC\server\share\...`).
fn is_remote_path(path: &str) -> bool {
    if let Some(rest) = path.strip_prefix(r"\\?\").or_else(|| path.strip_prefix(r"\\.\")) {
        return rest.as_bytes().get(..4).is_some_and(|p| p.eq_ignore_ascii_case(br"UNC\"));
    }
    if let Some(rest) = path.strip_prefix("//?/").or_else(|| path.strip_prefix("//./")) {
        return rest.as_bytes().get(..4).is_some_and(|p| p.eq_ignore_ascii_case(b"UNC/"));
    }
    path.starts_with(r"\\") || path.starts_with("//")
}

/// Polling interval for one entry after `unchanged_ticks` consecutive unchanged checks.
fn next_interval(visible: bool, remote: bool, unchanged_ticks: u32) -> Duration {
    if !visible {
        return BACKGROUND_IDLE;
    }
    let (base, cap) = if remote { (REMOTE_IDLE, BACKGROUND_IDLE) } else { (IDLE, IDLE_MAX) };
    let shift = unchanged_ticks.min(5);
    base.saturating_mul(1_u32 << shift).min(cap)
}

/// A new version of a watched file, read and ready to open.
pub struct Changed {
    pub doc: DocId,
    /// The file it was read from, and the epoch it was watched for (see [`Watched`]).
    pub path: String,
    pub epoch: u64,
    pub stamp: Stamp,
    pub bytes: Arc<Vec<u8>>,
}

/// The watcher's record of one file.
struct Entry {
    doc: DocId,
    path: String,
    epoch: u64,
    known: Option<Stamp>,
    /// The `Watched::known` value last reported by the UI thread, so resending the list on focus
    /// or visibility changes does not clobber a newer stamp the worker already observed (e.g. an
    /// incomplete PDF version).
    reported_known: Option<Stamp>,
    /// A changed version seen once, waiting to be seen unchanged again.
    pending: Option<Stamp>,
    visible: bool,
    remote: bool,
    unchanged_ticks: u32,
    next_check: Instant,
}

/// Looks at the watched files: on the worker thread, or on the UI thread in tests.
#[derive(Default)]
pub struct Watcher {
    files: Vec<Entry>,
}

impl Watcher {
    /// Watch `list` from now on. A file watched already keeps its pending change; a version the
    /// UI thread knows (it just read or saved the file) replaces the watcher's own.
    fn set(&mut self, list: Vec<Watched>) {
        self.set_at(list, Instant::now());
    }

    fn set_at(&mut self, list: Vec<Watched>, now: Instant) {
        let old = std::mem::take(&mut self.files);
        self.files = list
            .into_iter()
            .map(|w| {
                let prev = old.iter().find(|e| e.doc == w.doc && e.path == w.path);
                let became_visible = w.visible && !prev.is_some_and(|e| e.visible);
                let remote = is_remote_path(&w.path);
                let pending = prev.and_then(|e| e.pending);
                let (unchanged_ticks, next_check) = match prev {
                    // Never shorten an active settle window when a tab becomes visible or updates.
                    Some(prev) if pending.is_some() => (0, prev.next_check),
                    Some(prev) if !became_visible && prev.epoch == w.epoch => (prev.unchanged_ticks, prev.next_check),
                    _ => (0, now),
                };
                let known = match prev {
                    Some(prev) if prev.epoch == w.epoch && prev.reported_known == w.known => prev.known,
                    Some(prev) => w.known.or(prev.known),
                    None => w.known,
                };
                Entry {
                    known,
                    reported_known: w.known,
                    pending,
                    doc: w.doc,
                    path: w.path,
                    epoch: w.epoch,
                    visible: w.visible,
                    remote,
                    unchanged_ticks,
                    next_check,
                }
            })
            .collect();
    }

    /// Mark every watched entry due for an immediate check (e.g. when the window regains focus),
    /// preserving any in-flight [`SETTLE`] deadline so a fast focus toggle never reads a file
    /// before its stability window expires.
    fn check_all_now(&mut self, now: Instant) {
        for e in &mut self.files {
            e.unchanged_ticks = 0;
            if e.pending.is_none() {
                e.next_check = now;
            }
        }
    }

    /// Look at every file unconditionally (used by inline tests).
    fn tick(&mut self) -> (Vec<Changed>, bool) {
        let now = Instant::now();
        for e in &mut self.files {
            e.next_check = now;
        }
        let (found, _) = self.tick_at(now);
        let settling = self.files.iter().any(|e| e.pending.is_some());
        (found, settling)
    }

    /// Check entries whose `next_check <= now`, returning found changes and the duration until the
    /// next due check (`None` when no files are watched). Each entry's next deadline (including
    /// the [`SETTLE`] window) is measured from the completion of its own metadata/read call so a
    /// slow earlier SMB call never shortens a later file's settle interval.
    fn tick_at(&mut self, now: Instant) -> (Vec<Changed>, Option<Duration>) {
        let mut found = Vec::new();
        for e in &mut self.files {
            if e.next_check > now {
                continue;
            }
            // Missing (deleted, or being replaced) or unreadable: the document stays as it is.
            let stamp = Stamp::at(&e.path);
            let checked = Instant::now();
            let Some(now_stamp) = stamp else {
                e.pending = None;
                e.unchanged_ticks = e.unchanged_ticks.saturating_add(1);
                e.next_check = checked + next_interval(e.visible, e.remote, e.unchanged_ticks);
                continue;
            };
            let known = *e.known.get_or_insert(now_stamp);
            if now_stamp == known {
                e.pending = None;
                e.unchanged_ticks = e.unchanged_ticks.saturating_add(1);
                e.next_check = checked + next_interval(e.visible, e.remote, e.unchanged_ticks);
                continue;
            }
            if e.pending != Some(now_stamp) {
                // Changed since the last look: read it once it stops changing.
                e.pending = Some(now_stamp);
                e.unchanged_ticks = 0;
                e.next_check = checked + SETTLE;
                continue;
            }
            e.pending = None;
            e.unchanged_ticks = 0;
            let version = read_whole_pdf(&e.path, now_stamp);
            let finished = Instant::now();
            match version {
                Version::Ready(bytes) => {
                    e.known = Some(now_stamp);
                    e.next_check = finished + next_interval(e.visible, e.remote, 0);
                    found.push(Changed { doc: e.doc, path: e.path.clone(), epoch: e.epoch, stamp: now_stamp, bytes });
                }
                // Not a whole PDF in this version (a build that failed or paused): wait for the
                // next one.
                Version::Incomplete => {
                    e.known = Some(now_stamp);
                    e.next_check = finished + next_interval(e.visible, e.remote, 0);
                }
                // Changed again while being read, or held by its writer: look again soon.
                Version::Busy => {
                    e.next_check = finished + SETTLE;
                }
            }
        }
        let after = Instant::now();
        let next = self.files.iter().map(|e| e.next_check.saturating_duration_since(after)).min();
        (found, next)
    }
}

/// Verify a metadata-only candidate without allocating a second PDF. The stamp must stay
/// fixed throughout; changed bytes, a replacement or any read failure still count as a change.
fn contents_match(path: &str, stamp: Stamp, expected: &[u8]) -> bool {
    let Ok(mut file) = File::open(path) else { return false };
    if !file.metadata().is_ok_and(|m| Stamp::of(&m) == stamp) {
        return false;
    }
    let mut buffer = [0u8; 8192];
    for chunk in expected.chunks(buffer.len()) {
        let Some(out) = buffer.get_mut(..chunk.len()) else { return false };
        if file.read_exact(out).is_err() || out != chunk {
            return false;
        }
    }
    let mut tail = [0];
    matches!(file.read(&mut tail), Ok(0)) && file.metadata().is_ok_and(|m| Stamp::of(&m) == stamp) && Stamp::at(path) == Some(stamp)
}

/// What a changed file turned out to be.
enum Version {
    /// A whole PDF, read.
    Ready(Arc<Vec<u8>>),
    /// Not a whole PDF: a build that failed or paused.
    Incomplete,
    /// Changing, replaced or held by its writer: look again.
    Busy,
}

/// Read `path` if it is still the version `stamp` and ends like a whole PDF (`%%EOF` in its last
/// KiB, read first). The whole file is then read into a buffer of exactly its size.
fn read_whole_pdf(path: &str, stamp: Stamp) -> Version {
    // Windows refuses to open a file its writer holds exclusively: not ready yet.
    let Ok(mut file) = File::open(path) else { return Version::Busy };
    let Ok(meta) = file.metadata() else { return Version::Busy };
    if Stamp::of(&meta) != stamp {
        return Version::Busy;
    }
    let len = meta.len();
    let mut end = [0u8; TAIL];
    let tail = usize::try_from(len).map_or(TAIL, |l| l.min(TAIL));
    let (Some(end), Ok(back)) = (end.get_mut(..tail), i64::try_from(tail)) else { return Version::Incomplete };
    if file.seek(SeekFrom::End(-back)).is_err() || file.read_exact(end).is_err() {
        return Version::Busy;
    }
    if !end.windows(5).any(|w| w == b"%%EOF") {
        return Version::Incomplete;
    }
    let mut bytes = Vec::new();
    // Too big to hold: the open version stays.
    let Ok(size) = usize::try_from(len) else { return Version::Incomplete };
    if bytes.try_reserve_exact(size).is_err() {
        return Version::Incomplete;
    }
    if file.seek(SeekFrom::Start(0)).is_err() || file.read_to_end(&mut bytes).is_err() {
        return Version::Busy;
    }
    // Still that version, under that name: a writer may have replaced the file meanwhile.
    if bytes.len() != size || Stamp::at(path) != Some(stamp) {
        return Version::Busy;
    }
    Version::Ready(Arc::new(bytes))
}

/// The worker thread: watches the newest state the UI thread sent and hands back new versions,
/// waking the UI for them. Parks with no timer wakeups whenever no files are watched or the window
/// is unfocused/minimised, and immediately re-checks all files when focus returns. Ends when the
/// app (its inbox's sender) is gone.
fn run(inbox: mpsc::Receiver<WatchState>, out: Arc<Mutex<Vec<Changed>>>, ctx: egui::Context) {
    let mut watcher = Watcher::default();
    let mut active = false;
    // `None`: nothing to watch or window unfocused/minimised, so block until woken.
    let mut wait: Option<Duration> = None;
    loop {
        let message = match wait {
            None => inbox.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(wait) => inbox.recv_timeout(wait),
        };
        let mut refocused = false;
        let mut apply = |state: WatchState| {
            // Detect any false -> true transition even when focus loss and regain are queued
            // back-to-back during a slow metadata read.
            if !active && state.active {
                refocused = true;
            }
            active = state.active;
            watcher.set(state.files);
        };
        match message {
            Ok(state) => apply(state),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        while let Ok(state) = inbox.try_recv() {
            apply(state);
        }
        if !active || watcher.files.is_empty() {
            wait = None;
            continue;
        }
        let now = Instant::now();
        if refocused {
            // Focus just returned (or the worker just started): check every open file right away.
            watcher.check_all_now(now);
        }
        let (found, next) = watcher.tick_at(now);
        if !found.is_empty() {
            out.lock().unwrap_or_else(PoisonError::into_inner).extend(found);
            ctx.request_repaint();
        }
        wait = next;
    }
}

/// The app's side of the watcher.
#[derive(Default)]
pub struct FileWatch {
    /// The worker's inbox (`None` until a document with a file is open).
    inbox: Option<mpsc::Sender<WatchState>>,
    found: Arc<Mutex<Vec<Changed>>>,
    /// What the watcher was last told.
    sent: Vec<Watched>,
    /// Reusable set for O(n) per-frame deduplication of split-view documents.
    seen_docs: HashSet<DocId>,
    /// Whether the window was focused and not minimised in the last state sent.
    sent_active: bool,
    /// In tests ([`PdfCraftApp::run_inline`]) there is no thread: each frame looks once.
    inline: Watcher,
    /// The version of each document's file that PdfCraft last read or wrote.
    known: HashMap<DocId, Stamp>,
    /// The version each document came from (its open, reload or last save). Unlike `known`,
    /// a version found on disk and not applied (the document had unsaved changes) is not
    /// recorded here, so Save can tell that the file is not the one the document came from.
    basis: HashMap<DocId, Stamp>,
    /// How many times PdfCraft has read or written each document's file: a version the watcher
    /// found before the latest one is older than the document in memory, and is not applied
    /// (#1802).
    epoch: HashMap<DocId, u64>,
    /// The notice bar's Reload was pressed for this document.
    pub reload_request: Option<DocId>,
    /// The newest version found for the active document while a dialog was open over it,
    /// applied when the dialog closes (#3917).
    held: Option<Changed>,
}

impl FileWatch {
    /// PdfCraft read or wrote `path` for `doc`: that version is not a change, and anything the
    /// watcher found before it is stale.
    pub fn known_now(&mut self, doc: DocId, path: &str) {
        self.known_as(doc, Stamp::at(path));
    }

    /// Remember `stamp`, read before the file was, for `doc`.
    pub fn known_as(&mut self, doc: DocId, stamp: Option<Stamp>) {
        if let Some(stamp) = stamp {
            self.known.insert(doc, stamp);
            self.basis.insert(doc, stamp);
        }
        self.bump(doc);
    }

    /// Whether the file at `path` is another version than the one `doc` came from: something
    /// else wrote it since the document was opened, reloaded or last saved (#2166). A file
    /// that is missing or can't be looked at, or a document whose version was never recorded,
    /// is not a difference.
    pub fn disk_differs(&self, doc: DocId, path: &str, saved: Option<Arc<Vec<u8>>>) -> bool {
        match (Stamp::at(path), self.basis.get(&doc)) {
            (Some(now), Some(basis)) => {
                now != *basis && !(now.metadata_only_candidate(*basis) && saved.is_some_and(|bytes| contents_match(path, now, &bytes)))
            }
            _ => false,
        }
    }

    /// The file of `doc` was renamed to `new`, and `was` is what stood under its old name just
    /// before (its stamp, and whether it was another version than the one the document came
    /// from: [`Self::disk_differs`], asked before the move). Returns whether the renamed file is
    /// the version the document came from, having been checked: only then is it recorded as that
    /// version, so the rename is not taken for a change on disk.
    ///
    /// Otherwise another program wrote the file and PdfCraft never read what it holds. Nothing
    /// is recorded: Save still finds the file changed and asks before writing over it, and the
    /// watcher, which is told the new name with the version it knew, still finds the new
    /// version there and reloads it or says so (#2166). Recording the renamed file here made
    /// those unread bytes the document's own version, and the next Save wrote over them unasked.
    ///
    /// A rename changes the stamp on Unix (the change time), so the same stamp is not enough
    /// there: the file is then read once and compared with `saved`, the bytes the document came
    /// from, as [`Self::disk_differs`] does for a stamp that differs in the change time alone.
    pub fn renamed(&mut self, doc: DocId, was: (Option<Stamp>, bool), new: &str, saved: Option<Arc<Vec<u8>>>) -> bool {
        let (before, differed) = was;
        let after = Stamp::at(new);
        let same = !differed
            && match (before, after) {
                (Some(before), Some(after)) => after == before || saved.is_some_and(|bytes| contents_match(new, after, &bytes)),
                _ => false,
            };
        if same {
            self.known_as(doc, after);
        }
        same
    }

    fn bump(&mut self, doc: DocId) {
        let epoch = self.epoch.entry(doc).or_default();
        *epoch = epoch.wrapping_add(1);
    }

    fn epoch(&self, doc: DocId) -> u64 {
        self.epoch.get(&doc).copied().unwrap_or(0)
    }
}

impl PdfCraftApp {
    /// The documents currently shown on screen (matching [`Self::views_on_screen`]: active/main
    /// pane, split pane, and side-by-side comparison partner) without per-frame heap allocation.
    fn visible_docs(&self) -> [Option<DocId>; 3] {
        let mut docs = [None; 3];
        let mut count = 0_usize;
        self.for_each_view_on_screen(|i| {
            if let Some(v) = self.views.get(i)
                && let Some(slot) = docs.get_mut(count)
            {
                *slot = Some(v.id);
                count += 1;
            }
        });
        docs
    }

    /// Every frame: tell the watcher about files opened, closed, saved or focus changes (without
    /// allocating when nothing changed), and reload what changed on disk.
    pub(crate) fn watch_files(&mut self, ctx: &egui::Context) {
        if let Some(id) = self.watch.reload_request.take() {
            self.reload_from_disk(id);
        }
        let active = ctx.input(|i| i.focused && !i.viewport().minimized.unwrap_or(false));
        let visible = self.visible_docs();
        self.watch.seen_docs.clear();
        let mut sent = self.watch.sent.iter();
        let mut unchanged = self.watch.sent_active == active;
        if self.reload_changed_files {
            for v in &self.views {
                if !self.watch.seen_docs.insert(v.id) || self.recovered_paths.contains(&v.id) {
                    continue;
                }
                let Some(path) = self.session.get(v.id).and_then(|d| d.path.as_deref()) else { continue };
                let known = self.watch.known.get(&v.id).copied();
                let epoch = self.watch.epoch(v.id);
                let shown = visible.contains(&Some(v.id));
                if !sent.next().is_some_and(|w| w.doc == v.id && w.path == path && w.known == known && w.epoch == epoch && w.visible == shown) {
                    unchanged = false;
                }
            }
        }
        if sent.next().is_some() {
            unchanged = false;
        }
        if !unchanged {
            self.watch.seen_docs.clear();
            let mut list: Vec<Watched> = Vec::new();
            if self.reload_changed_files {
                for v in &self.views {
                    if !self.watch.seen_docs.insert(v.id) || self.recovered_paths.contains(&v.id) {
                        continue;
                    }
                    let Some(path) = self.session.get(v.id).and_then(|d| d.path.as_deref()) else { continue };
                    list.push(Watched {
                        doc: v.id,
                        path: path.to_owned(),
                        known: self.watch.known.get(&v.id).copied(),
                        epoch: self.watch.epoch(v.id),
                        visible: visible.contains(&Some(v.id)),
                    });
                }
            }
            let open: Vec<DocId> = self.views.iter().map(|v| v.id).collect();
            self.watch.known.retain(|doc, _| open.contains(doc));
            self.watch.basis.retain(|doc, _| open.contains(doc));
            self.watch.epoch.retain(|doc, _| open.contains(doc));
            if self.send_to_watcher(WatchState { files: list.clone(), active }) {
                self.watch.sent = list;
                self.watch.sent_active = active;
            }
        }
        if self.run_inline {
            let (found, _) = self.watch.inline.tick();
            self.watch.found.lock().unwrap_or_else(PoisonError::into_inner).extend(found);
        }
        let mut found = std::mem::take(&mut *self.watch.found.lock().unwrap_or_else(PoisonError::into_inner));
        if !self.holds_reload()
            && let Some(held) = self.watch.held.take()
        {
            // Dropped when reloading was turned off meanwhile (in Preferences, the dialog itself)
            // or when a newer version of the same document was just found: only that one loads.
            if self.reload_changed_files && !found.iter().any(|c| c.doc == held.doc) {
                found.insert(0, held);
            }
        }
        for c in found {
            self.file_changed(c);
        }
    }

    /// A dialog or prompt about the active document is open: its new version waits (#3917). The
    /// full-screen prompt is not modal elsewhere, but it is about the version on screen.
    fn holds_reload(&self) -> bool {
        self.modal_open() || self.pending_full_screen.is_some()
    }

    /// Hand `state` to the watcher, starting it when needed. `false`: not delivered (no context
    /// yet, or the worker couldn't start or ended); the next frame tries again.
    fn send_to_watcher(&mut self, state: WatchState) -> bool {
        if self.run_inline {
            self.watch.inline.set(state.files);
            return true;
        }
        if self.watch.inbox.is_none() {
            if state.files.is_empty() {
                return true;
            }
            let Some(ctx) = self.ctx.clone() else { return false };
            let (tx, rx) = mpsc::channel();
            let out = self.watch.found.clone();
            if std::thread::Builder::new().name("pdfcraft-watch".into()).spawn(move || run(rx, out, ctx)).is_err() {
                return false;
            }
            self.watch.inbox = Some(tx);
        }
        let delivered = self.watch.inbox.as_ref().is_some_and(|tx| tx.send(state).is_ok());
        if !delivered {
            // The worker ended (it panicked): start a new one next frame.
            self.watch.inbox = None;
        }
        delivered
    }

    /// A watched file has a new version: reload its document, or ask first when it has unsaved
    /// changes.
    fn file_changed(&mut self, c: Changed) {
        if self.recovered_paths.contains(&c.doc) {
            return;
        }
        let Some(i) = self.views.iter().position(|v| v.id == c.doc) else { return };
        // A dialog acts on the active document when its OK is pressed: replacing the document
        // under it would apply the dialog to another version (#3917). Keep the newest version
        // found until the dialog closes; the checks below run then.
        // The active tab may be another tab of the document than its first (split view).
        if self.holds_reload() && self.active.and_then(|a| self.views.get(a)).is_some_and(|v| v.id == c.doc) {
            self.watch.held = Some(c);
            return;
        }
        // Found for an earlier reading or writing of the file, or for another file than the
        // document's now (a save, Save As or a reopen came between): older than the document in
        // memory, so it is not applied over it (#1802). The watcher was told the newer version.
        let same_file = self.session.get(c.doc).and_then(|d| d.path.as_deref()) == Some(c.path.as_str());
        if !same_file || self.watch.epoch(c.doc) != c.epoch {
            return;
        }
        // PdfCraft wrote this version itself (a save), or it was handled already.
        if self.watch.known.get(&c.doc) == Some(&c.stamp) {
            return;
        }
        // LaunchServices recovery (and Finder metadata edits) changes ctime. The worker
        // already read the stable file: identical saved bytes are not a document change.
        if self.session.get(c.doc).is_some_and(|d| d.saved_bytes().as_slice() == c.bytes.as_slice()) {
            self.watch.known_as(c.doc, Some(c.stamp));
            return;
        }
        self.watch.known.insert(c.doc, c.stamp);
        // Unsaved work in any tab of the document (in split view each holds typing of its own)
        // is asked about, in each of them.
        if self.document_has_unsaved_work(c.doc) {
            for view in self.views.iter_mut().filter(|v| v.id == c.doc) {
                view.disk_changed = true;
            }
            return;
        }
        self.reload_view(i, c.bytes);
    }

    /// The notice bar's Reload: read the file now and replace the document, unsaved changes and
    /// all.
    fn reload_from_disk(&mut self, doc: DocId) {
        if self.recovered_paths.contains(&doc) {
            return;
        }
        let Some(i) = self.views.iter().position(|v| v.id == doc) else { return };
        let Some(path) = self.session.get(doc).and_then(|d| d.path.clone()) else { return };
        let stamp = Stamp::at(&path);
        match std::fs::read(&path) {
            Ok(bytes) => {
                self.watch.known_as(doc, stamp);
                self.reload_view(i, Arc::new(bytes));
            }
            Err(e) => {
                let name = self.session.get(doc).map(|d| d.name.clone()).unwrap_or_default();
                self.notify_fmt("Couldn't read {name}: {e}", &[("name", &name), ("e", &e.to_string())]);
            }
        }
    }

    /// Open `bytes` in place of tab `i`'s document, keeping the tab and the reader's place. A
    /// version that can't be opened leaves the document as it was, and says so.
    fn reload_view(&mut self, i: usize, bytes: Arc<Vec<u8>>) {
        let Some(id) = self.views.get(i).map(|v| v.id) else { return };
        match self.session.reload(id, bytes) {
            Ok(()) => {
                // Whatever was unsaved is gone, so there is nothing left to recover, and no
                // signature placed since the last save is left to ask about locking (#2149).
                self.forget_recovery(id);
                self.placed_signatures.remove(&id);
                // Nor a redaction applied or undone in it: the document is the file's again.
                self.redactions.remove(&id);
                // In every tab of the document: each one's form typing is an unsaved change of
                // the old version, which a later Save from any tab would have committed.
                if let Some(doc) = self.session.get(id) {
                    self.views.iter_mut().filter(|v| v.id == id).for_each(|view| view.reloaded(doc));
                }
                self.views_know(id);
                // Answered for every tab of the document.
                for view in self.views.iter_mut().filter(|v| v.id == id) {
                    view.disk_changed = false;
                }
                // What the form's scripts said while it opened, as on opening.
                let out = self.session.take_js_output(id);
                self.handle_js(id, out);
            }
            Err(e) => {
                let name = self.session.get(id).map(|d| d.name.clone()).unwrap_or_default();
                self.notify_fmt("Couldn't reload {name}: {e}", &[("name", &name), ("e", &e.to_string())]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use egui_kittest::Harness;

    use super::*;
    use crate::SaveTarget;

    /// An `n`-page PDF with a proper xref table.
    fn fixture(n: usize) -> Vec<u8> {
        let mut objs: Vec<String> = vec!["<< /Type /Catalog /Pages 2 0 R >>".into()];
        let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 3 + i)).collect();
        objs.push(format!("<< /Type /Pages /Kids [{}] /Count {n} /MediaBox [0 0 200 300] >>", kids.join(" ")));
        for _ in 0..n {
            objs.push("<< /Type /Page /Parent 2 0 R >>".into());
        }
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offsets {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
        out
    }

    /// A fresh temporary folder with `thesis.pdf` in it, removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(test: &str, bytes: &[u8]) -> (Self, String) {
            let dir = std::env::temp_dir().join(format!("pdfcraft-watch-{test}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("thesis.pdf").to_string_lossy().into_owned();
            std::fs::write(&path, bytes).unwrap();
            (Self(dir), path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Rewrite `path` as a build does, with a later modification time.
    fn rebuild(path: &str, bytes: &[u8]) {
        std::fs::write(path, bytes).unwrap();
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() + Duration::from_secs(60)).unwrap();
    }

    fn harness(path: &str) -> Harness<'static, PdfCraftApp> {
        let path = path.to_owned();
        let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_cc| {
            let mut app = PdfCraftApp::new();
            app.set_option("language", "en").unwrap();
            app.run_inline = true;
            app.open_path(&path);
            app
        });
        h.run_steps(4);
        h
    }

    /// Version B of the open file, found by the watcher but not yet applied: queued as the worker
    /// thread queues what it finds between frames.
    fn find_new_version(app: &mut PdfCraftApp, path: &str, bytes: &[u8]) -> Vec<Changed> {
        rebuild(path, bytes);
        // One look sees the change, the next sees it settled and reads it.
        let (mut found, _) = app.watch.inline.tick();
        found.extend(app.watch.inline.tick().0);
        assert_eq!(found.len(), 1, "the watcher found the new version");
        found
    }

    fn doc<'a>(h: &'a Harness<'static, PdfCraftApp>) -> &'a pdfcraft_engine::Document {
        let app = h.state();
        app.session.get(app.views[0].id).unwrap()
    }

    /// #2348 review (CodeRabbit): a reload from disk replaces the document, so a signature
    /// placed since the last save is gone and the next save doesn't ask to lock it. A reload
    /// that fails keeps the document, and the mark with it.
    #[test]
    fn reloading_from_disk_forgets_a_signature_just_placed() {
        let (_dir, path) = TempDir::new("lock-reload", &fixture(1));
        let mut h = harness(&path);
        h.run_steps(3);
        let id = h.state().views[0].id;
        h.state_mut().placed_signatures.insert(id);
        h.state_mut().reload_view(0, Arc::new(b"not a pdf".to_vec()));
        assert!(h.state().placed_signatures.contains(&id), "a failed reload keeps the mark");
        h.state_mut().reload_view(0, Arc::new(fixture(2)));
        assert!(!h.state().placed_signatures.contains(&id), "the reloaded document has no placed signature");
    }

    /// Split view with the second pane in use: a new version of the file shows in both tabs,
    /// and what Apply redactions noted for the replaced document is forgotten. The document's
    /// first tab was replaced by hand and the tab in use was taken for the one the change came
    /// through, so it went on showing the old version's pages.
    #[test]
    fn a_new_version_shows_in_both_panes_when_the_second_is_in_use() {
        let (_dir, path) = TempDir::new("twin-reload", &fixture(2));
        let mut h = harness(&path);
        let app = h.state_mut();
        app.split_tab(0, false);
        app.settle_panes();
        assert_eq!((app.views.len(), app.active), (2, Some(1)), "the second pane is in use");
        let id = app.views[0].id;
        app.redactions.insert(id, crate::Redactions { applied: 1, ..Default::default() });
        for c in find_new_version(app, &path, &fixture(3)) {
            app.file_changed(c);
        }
        h.run_steps(2);
        let app = h.state();
        assert_eq!(app.session.get(id).unwrap().info.pages.len(), 3, "reloaded");
        assert_eq!((app.views[0].page_count(), app.views[1].page_count()), (3, 3), "both tabs show the new version");
        assert!(!app.redactions.contains_key(&id), "the file's version has no redaction applied in it");
    }

    /// A note being written (on the page, in the panel or in a pop-up) is not unsaved work that
    /// holds a reload back, but it is the person's: with the page it was on replaced, it is set
    /// aside in the tab that was in use and in the other one. The tab in use dropped it. The
    /// same holds for a drawing of clicks, whose end is said.
    #[test]
    fn a_new_version_sets_a_note_being_written_aside() {
        use crate::comments::{CommentTool, Composer, ComposerKind, Gesture};
        for (split, at) in [(false, 0), (true, 0), (true, 1)] {
            let (_dir, path) = TempDir::new("note-reload", &fixture(2));
            let mut h = harness(&path);
            let app = h.state_mut();
            if split {
                app.split_tab(0, false);
                app.settle_panes();
            }
            let comments = &mut app.views[at].comments;
            comments.composer = Some(Composer { page: 1, at: [10.0, 10.0], kind: ComposerKind::Note, text: "a note".into(), focus: false });
            comments.popup_reply = Some((1, 0, "a reply".into()));
            comments.gesture = Some(Gesture::Draw { page: 1, tool: CommentTool::Polygon, points: vec![[1.0, 1.0]] });
            for c in find_new_version(app, &path, &fixture(3)) {
                app.file_changed(c);
            }
            app.settle_panes();
            let view = &app.views[at];
            assert_eq!(view.page_count(), 3, "reloaded");
            let mut aside: Vec<&str> = view.stranded.iter().map(|s| s.text.as_str()).collect();
            aside.sort_unstable();
            assert_eq!(aside, ["a note", "a reply"], "split: {split}, tab {at}");
            assert!(view.comments.composer.is_none() && view.comments.gesture.is_none() && view.comments.notice.is_some());
        }
    }

    /// Split view: each tab of a document holds typing of its own. A new version of the file
    /// is not put in the document's place while its second tab alone holds unsaved work: both
    /// tabs say the file changed, and the work stays. The document's first tab used to answer
    /// for it, and the reload went through under the typing.
    #[test]
    fn a_new_version_asks_first_when_only_the_second_pane_holds_work() {
        let (_dir, path) = TempDir::new("twin-work", &fixture(2));
        let mut h = harness(&path);
        let app = h.state_mut();
        app.split_tab(0, false);
        assert_eq!(app.views.len(), 2, "the document shows in both panes");
        app.views[1].pending_edit = Some(pdfcraft_engine::Edit::SetInfo { key: "Title".into(), value: "typed".into() });
        assert!(!app.has_unsaved_work(0) && app.has_unsaved_work(1));
        for c in find_new_version(app, &path, &fixture(3)) {
            app.file_changed(c);
        }
        assert_eq!(doc(&h).info.pages.len(), 2, "the document was not replaced under the work");
        let app = h.state_mut();
        assert!(app.views.iter().all(|v| v.disk_changed), "both tabs say the file changed on disk");
        assert!(app.views[1].pending_edit.is_some(), "the work is still there");
        // Reload answers for both tabs.
        app.reload_view(0, Arc::new(fixture(3)));
        assert_eq!(doc(&h).info.pages.len(), 3);
        assert!(h.state().views.iter().all(|v| !v.disk_changed));
    }

    /// Reload was confirmed to drop the unsaved changes: form typing is one in either tab. The
    /// tab not in use kept its own, and a later Save from any tab wrote it into the new version.
    #[test]
    fn a_confirmed_reload_drops_the_form_typing_of_both_panes() {
        let form = include_bytes!("../../tests/data/form.pdf").to_vec();
        for active in [0, 1] {
            let (_dir, path) = TempDir::new("twin-typing", &form);
            let mut h = harness(&path);
            let app = h.state_mut();
            app.split_tab(0, false);
            app.settle_panes();
            let id = app.views[0].id;
            for tab in [0, 1] {
                let field = app.session.get(id).unwrap().form.iter().find(|f| f.name == "name").unwrap();
                let mut focus = crate::forms_ui::open_focus(field, 0);
                focus.text = "a draft".into();
                app.views[tab].forms.focus = Some(focus);
            }
            app.active = Some(active);
            app.reload_from_disk(id);
            app.settle_panes();
            for tab in [0, 1] {
                assert!(app.views[tab].forms.focus.is_none(), "tab {tab} with {active} in use");
            }
            assert!(app.commit_typing_in(id));
            assert!(!app.session.get(id).unwrap().dirty, "a Save has nothing of it to write");
        }
    }

    /// A dialog about the active document holds its new version back (#3917), also when the
    /// active tab is the document's second one.
    #[test]
    fn a_dialog_over_the_second_pane_holds_the_new_version_back() {
        let (_dir, path) = TempDir::new("twin-dialog", &fixture(2));
        let mut h = harness(&path);
        let app = h.state_mut();
        app.split_tab(0, false);
        assert_eq!((app.views.len(), app.active), (2, Some(1)), "the second tab is the active one");
        app.dialog = Some(crate::Dialog::RenameFile);
        for c in find_new_version(app, &path, &fixture(3)) {
            app.file_changed(c);
        }
        assert!(app.watch.held.is_some(), "kept until the dialog closes");
        assert_eq!(doc(&h).info.pages.len(), 2, "the document was not replaced under the dialog");
    }

    /// Association recovery changes ctime without replacing PDF contents. It must neither
    /// discard undo history nor make the next Save ask to overwrite our own metadata change.
    #[cfg(target_os = "macos")]
    #[test]
    fn association_metadata_does_not_reload_or_block_save() {
        let (_dir, path) = TempDir::new("association-metadata", &fixture(2));
        let mut h = harness(&path);
        let app = h.state_mut();
        app.views[0].select_pages(&[0]);
        app.apply_edit(pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 });
        xattr::set(&path, "com.apple.quarantine", b"2082;1234;Preview;").unwrap();
        // Exercise Save before the worker has consumed the metadata change.
        assert!(h.state_mut().save_active(SaveTarget::InPlace), "ctime alone must not cause an overwrite prompt");
        xattr::set(&path, "com.apple.quarantine", b"2082;5678;Preview;").unwrap();
        h.run_steps(4);
        assert!(doc(&h).can_undo().is_some(), "metadata-only events must not reload and clear history");
        assert!(!h.state().views[0].disk_changed);
    }

    /// The repair parser's 64 KiB cap must not override the shared writer's larger limit.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_large_binding_does_not_block_a_document_save() {
        let (_dir, path) = TempDir::new("large-binding-save", &fixture(2));
        let binding = vec![b'x'; 65537];
        xattr::set(&path, "com.apple.LaunchServices.OpenWith", &binding).unwrap();
        xattr::set(&path, "com.apple.quarantine", b"0082;1234;Preview;").unwrap();
        let mut h = harness(&path);
        let app = h.state_mut();
        app.views[0].select_pages(&[0]);
        app.apply_edit(pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 });
        assert!(app.save_active(SaveTarget::InPlace), "the document save uses upstream preservation limits");
        let mut saved = vec![0; binding.len()];
        let count = rustix::fs::lgetxattr(&path, "com.apple.LaunchServices.OpenWith", saved.as_mut_slice()).unwrap();
        assert_eq!(count, binding.len());
        assert_eq!(saved, binding);
        assert_eq!(xattr::get(&path, "com.apple.quarantine").unwrap(), Some(b"0082;1234;Preview;".to_vec()));
    }

    /// Retaining mtime and length must not hide an actual external edit behind metadata noise.
    #[cfg(unix)]
    #[test]
    fn same_length_and_mtime_content_edits_still_require_overwrite_confirmation() {
        let (_dir, path) = TempDir::new("ctime-content", &fixture(2));
        let mut h = harness(&path);
        let old = std::fs::metadata(&path).unwrap().modified().unwrap();
        let changed = String::from_utf8(fixture(2)).unwrap().replace("200 300", "201 300");
        std::fs::write(&path, changed).unwrap();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(old).unwrap();
        let app = h.state_mut();
        app.views[0].select_pages(&[0]);
        app.apply_edit(pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 });
        assert!(!app.save_active(SaveTarget::InPlace));
        assert!(matches!(app.dialog, Some(crate::Dialog::OverwriteChanged)));
    }

    /// #1802: the watcher found version B of the file, then the user saved version C over it
    /// before B was applied. B is older than the document now: it is not applied, the undo history
    /// stays, and C stays on disk.
    #[test]
    fn a_version_found_before_a_save_is_not_applied_over_it() {
        let (_dir, path) = TempDir::new("stale-save", &fixture(2));
        let mut h = harness(&path);
        let stale = find_new_version(h.state_mut(), &path, &fixture(3));
        let app = h.state_mut();
        app.views[0].select_pages(&[0]);
        app.apply_edit(pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 });
        // B is on disk, not the A the document came from: Save asks first (#2166), and the
        // user saves C over it.
        assert!(!app.save_active(SaveTarget::InPlace), "asks before writing over B");
        app.overwrite_changed_file();
        assert!(!doc(&h).dirty, "saved version C");
        let app = h.state_mut();
        app.watch.found.lock().unwrap().extend(stale);
        h.run_steps(3);
        let d = doc(&h);
        assert_eq!(d.info.pages.len(), 2, "the stale version was not applied over the saved one");
        assert!(d.can_undo().is_some() && !d.dirty, "the saved document and its history stay");
        assert_eq!(Stamp::at(&path), h.state().watch.known.get(&h.state().views[0].id).copied(), "C is still on disk");
    }

    /// #1802: version B found under the old path, then Save As to another file: B is not applied
    /// to the document under its new path.
    #[test]
    fn a_version_found_before_save_as_is_not_applied_to_the_new_file() {
        let (dir, path) = TempDir::new("stale-save-as", &fixture(2));
        let mut h = harness(&path);
        let stale = find_new_version(h.state_mut(), &path, &fixture(3));
        let new_path = dir.0.join("copy.pdf").to_string_lossy().into_owned();
        let app = h.state_mut();
        app.views[0].select_pages(&[0]);
        app.apply_edit(pdfcraft_engine::Edit::RotatePages { pages: vec![0], degrees: 90 });
        app.save_override = Some(new_path.clone());
        assert!(app.save_active(SaveTarget::As), "saved as the new file");
        app.watch.found.lock().unwrap().extend(stale);
        h.run_steps(3);
        let d = doc(&h);
        assert_eq!(d.path.as_deref(), Some(new_path.as_str()));
        assert_eq!(d.info.pages.len(), 2, "the old file's version was not applied to the new one");
        assert!(d.can_undo().is_some() && !d.dirty, "the saved document and its history stay");
    }

    #[test]
    fn paused_watcher_does_not_poll_until_refocused() {
        let (_dir, path) = TempDir::new("paused-focus", &fixture(1));
        let initial = Stamp::at(&path);
        let doc_id = DocId(1);
        let entry = Watched { doc: doc_id, path: path.clone(), known: initial, epoch: 1, visible: true };
        let (tx, rx) = mpsc::channel();
        let out: Arc<Mutex<Vec<Changed>>> = Arc::new(Mutex::new(Vec::new()));
        let worker_out = Arc::clone(&out);
        let ctx = egui::Context::default();
        let handle = std::thread::spawn(move || run(rx, worker_out, ctx));

        // Window is unfocused/minimised: worker must park and never poll.
        tx.send(WatchState { files: vec![entry.clone()], active: false }).unwrap();
        rebuild(&path, &fixture(2));
        std::thread::sleep(Duration::from_millis(350));
        assert!(out.lock().unwrap().is_empty(), "paused watcher must not poll while unfocused");

        // Window regains focus: worker wakes immediately, sees the change, settles, and reports it.
        tx.send(WatchState { files: vec![entry], active: true }).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if !out.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(out.lock().unwrap().len(), 1, "refocusing must detect changes made while paused");
        drop(tx);
        handle.join().unwrap();
    }

    #[test]
    fn queued_unfocus_then_refocus_checks_background_tabs_immediately() {
        let (_dir, path) = TempDir::new("queued-refocus", &fixture(1));
        let initial = Stamp::at(&path);
        // Background tab (`visible: false`): next scheduled check is BACKGROUND_IDLE (10 s) away.
        let entry = Watched { doc: DocId(2), path: path.clone(), known: initial, epoch: 1, visible: false };
        let (tx, rx) = mpsc::channel();
        let out: Arc<Mutex<Vec<Changed>>> = Arc::new(Mutex::new(Vec::new()));
        let worker_out = Arc::clone(&out);
        let ctx = egui::Context::default();
        let handle = std::thread::spawn(move || run(rx, worker_out, ctx));

        tx.send(WatchState { files: vec![entry.clone()], active: true }).unwrap();
        std::thread::sleep(Duration::from_millis(80));
        rebuild(&path, &fixture(2));
        // Queue focus loss and immediate regain back-to-back.
        tx.send(WatchState { files: vec![entry.clone()], active: false }).unwrap();
        tx.send(WatchState { files: vec![entry], active: true }).unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if !out.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(out.lock().unwrap().len(), 1, "coalesced false -> true focus transition must re-check immediately");
        drop(tx);
        handle.join().unwrap();
    }

    #[test]
    fn backoff_background_cadence_and_remote_paths() {
        assert!(is_remote_path(r"\\fileserver\share\mandant.pdf"));
        assert!(is_remote_path(r"\\?\UNC\fileserver\share\mandant.pdf"));
        assert!(is_remote_path(r"\\?\unc\fileserver\share\mandant.pdf"));
        assert!(is_remote_path("//fileserver/share/mandant.pdf"));
        assert!(!is_remote_path(r"\\?\C:\Documents\file.pdf"));
        assert!(!is_remote_path(r"\\.\C:\Documents\file.pdf"));
        assert!(!is_remote_path(r"C:\Users\alice\doc.pdf"));
        assert!(!is_remote_path("/home/alice/doc.pdf"));

        // Local visible tab backs off from IDLE (250 ms) up to IDLE_MAX (5 s).
        assert_eq!(next_interval(true, false, 0), IDLE);
        assert_eq!(next_interval(true, false, 1), Duration::from_millis(500));
        assert_eq!(next_interval(true, false, 2), Duration::from_secs(1));
        assert_eq!(next_interval(true, false, 10), IDLE_MAX);

        // Remote UNC visible tab starts at REMOTE_IDLE (2 s) and caps at BACKGROUND_IDLE (10 s).
        assert_eq!(next_interval(true, true, 0), REMOTE_IDLE);
        assert_eq!(next_interval(true, true, 1), Duration::from_secs(4));
        assert_eq!(next_interval(true, true, 10), BACKGROUND_IDLE);

        // Background tabs always use BACKGROUND_IDLE (10 s).
        assert_eq!(next_interval(false, false, 0), BACKGROUND_IDLE);
        assert_eq!(next_interval(false, true, 0), BACKGROUND_IDLE);

        // Split view deduplicates the same document into a single watched entry.
        let (_dir, path) = TempDir::new("split-dedup", &fixture(2));
        let mut h = harness(&path);
        let app = h.state_mut();
        app.split_tab(0, false);
        app.settle_panes();
        h.run_steps(2);
        let sent = &h.state().watch.sent;
        assert_eq!(sent.len(), 1, "split view must watch the shared document once");
        assert!(sent[0].visible, "shared document shown in a pane is marked visible");
    }
}
