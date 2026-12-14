//! One PdfCraft per Windows sign-in: a launch that only names files hands them
//! to the PdfCraft that is already running, where they open as tabs, and exits (#282, #317, #1726).
//!
//! Outlook attachments, Explorer double-clicks and Open With all start `mpdf.exe "<file>"`, so
//! until now every file got
//! its own process and window. The first PdfCraft listens on a Unix domain socket. On Windows (10
//! 1803 and later) it is in `%LOCALAPPDATA%\mPDF` (a portable copy's too, as
//! `portable-instance-…` and never in its own folder, #889) and is named after the Windows
//! session (`instance-s1.sock` for session 1), so two sign-ins of the same
//! user never open files in each other's windows. It lives in a folder only the user can reach,
//! so other accounts can't create, replace or reach it: nobody else can intercept a launch or
//! open files in this user's window. The exchange is
//! one line each way, a JSON request naming absolute paths and `ok`, and the running app opens the
//! paths exactly as File ▸ Open would. A `--combine` launch (File Explorer's "Combine files in
//! PdfCraft", #585, one launch per selected file) hands them over the same way with
//! `"combine": true`, and the running app adds them to its Combine files tab instead.
//!
//! Every failure falls back to the old behaviour: a launch that can't hand its files over within
//! a few seconds opens its own window. `--new-window`, any other option, or no files at all also
//! starts a window of its own, as before. macOS keeps its current behaviour (it already routes
//! Finder opens to the running app through Apple events).
//!
//! On Windows the socket comes from `uds_windows`, already in the lockfile through zbus: `std` has
//! no Unix sockets on Windows, and calling Winsock directly would need `unsafe`, which the
//! workspace forbids.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

#[cfg(windows)]
use uds_windows::{UnixListener, UnixStream};

use pdfcraft_ui_egui::{OsEvent, OsEventsFn};

/// Longest request read: one line of JSON, far longer than any real list of paths.
#[cfg_attr(not(windows), allow(dead_code))]
const MAX_REQUEST: u64 = 1 << 20;

/// How long either side waits for the other before giving up.
#[cfg(windows)]
const TIMEOUT: Duration = Duration::from_secs(5);

/// How often a launch whose files were refused tries to take the socket over ([`wait_to_serve`]).
#[cfg(windows)]
const TAKE_OVER_EVERY: Duration = Duration::from_millis(250);

/// How long it keeps trying: a PdfCraft that refuses files is closing, and is gone well before.
#[cfg(windows)]
const TAKE_OVER_FOR: Duration = Duration::from_secs(15);

/// What the running app should do with handed-off files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Action {
    #[default]
    Open,
    Combine,
    Print,
    SaveFixed,
}

/// What this launch should do.
#[cfg_attr(not(windows), allow(dead_code))]
pub enum Claim {
    /// The running PdfCraft took the files: exit without a window.
    HandedOff,
    /// Open a window and accept later launches' files: this is the first PdfCraft, or the running
    /// one is closing and this window takes its socket over once it is free ([`wait_to_serve`]).
    Primary(Server),
    /// Open a window of its own and accept nothing (the behaviour before #282).
    Alone,
}

/// Files that later launches handed over, and how to wake the UI for them.
#[derive(Default)]
struct Inbox {
    /// The requests in the order they arrived: [`OsEvent::Open`] or, for `--combine`,
    /// [`OsEvent::Combine`]. One queue, so the UI handles an Open that came after a Combine after
    /// it, and that Open comes to the front instead of opening behind the Combine files tab.
    events: Vec<OsEvent>,
    wake: Option<Box<dyn Fn() + Send>>,
    /// The [`Server`] was dropped: the window is going away, so files are no longer taken.
    closed: bool,
}

/// The first PdfCraft's end of the socket. A background thread accepts launches until the
/// process exits; the UI picks their files up through [`Server::connect`]. Dropped, it takes no
/// more files: a launch is refused and opens its own window, as when this process has exited.
/// The process that starts itself again on wgpu drops it first, so the new process doesn't hand
/// its files to the window that is closing.
pub struct Server {
    inbox: Arc<Mutex<Inbox>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.inbox.lock().unwrap_or_else(PoisonError::into_inner).closed = true;
    }
}

impl Server {
    #[cfg_attr(not(windows), allow(dead_code))]
    fn new() -> Self {
        Self { inbox: Arc::default() }
    }

    /// Take no more files, as dropping it does, and hand back the requests the UI hasn't picked
    /// up yet, in the order they arrived. The process that starts itself again on wgpu names
    /// each such file in its log: their launches were told `ok` and opened no window of their
    /// own, and from now on a launch is told this window is closing.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn close(self) -> Vec<OsEvent> {
        let mut inbox = self.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        inbox.closed = true;
        std::mem::take(&mut inbox.events)
    }

    /// The queue the UI drains every frame (`PdfCraftApp::os_events`). Files that arrived before
    /// the window existed are in the first batch. A batch also brings the window forward, as the
    /// new window it replaces would have been.
    pub fn connect(&self, ctx: &egui::Context) -> OsEventsFn {
        let wake = ctx.clone();
        self.inbox.lock().unwrap_or_else(PoisonError::into_inner).wake = Some(Box::new(move || wake.request_repaint()));
        let inbox = Arc::clone(&self.inbox);
        let ctx = ctx.clone();
        Box::new(move || {
            let events = std::mem::take(&mut inbox.lock().unwrap_or_else(PoisonError::into_inner).events);
            if events.is_empty() {
                return Vec::new();
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            events
        })
    }
}

/// Queue files from another launch (to open, combine, print or save fixed) and wake the UI;
/// `false`, queueing nothing, once the [`Server`] is dropped.
#[cfg_attr(not(windows), allow(dead_code))]
fn deliver(inbox: &Mutex<Inbox>, paths: Vec<String>, action: Action) -> bool {
    let mut inbox = inbox.lock().unwrap_or_else(PoisonError::into_inner);
    if inbox.closed {
        return false;
    }
    if paths.is_empty() {
        return true;
    }
    // A run of requests of one kind (File Explorer starts one launch per selected file) stays
    // one event; a request of another kind starts a new one after it.
    match (inbox.events.last_mut(), action) {
        (Some(OsEvent::Open(queued)), Action::Open)
        | (Some(OsEvent::Combine(queued)), Action::Combine)
        | (Some(OsEvent::Print(queued)), Action::Print)
        | (Some(OsEvent::SaveFixed(queued)), Action::SaveFixed) => queued.extend(paths),
        (_, Action::Open) => inbox.events.push(OsEvent::Open(paths)),
        (_, Action::Combine) => inbox.events.push(OsEvent::Combine(paths)),
        (_, Action::Print) => inbox.events.push(OsEvent::Print(paths)),
        (_, Action::SaveFixed) => inbox.events.push(OsEvent::SaveFixed(paths)),
    }
    if let Some(wake) = &inbox.wake {
        wake();
    }
    true
}

/// The request a launch sends: `{"open":[…]}` (with `"combine":true` for `--combine`), or
/// `{"action":"print"|"save_fixed","files":[…]}` so older running instances that only understand
/// `"open"` reject the request instead of silently opening a tab and replying `ok`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn request(paths: &[String], action: Action) -> String {
    let value = match action {
        Action::Open => serde_json::json!({ "open": paths }),
        Action::Combine => serde_json::json!({ "open": paths, "combine": true }),
        Action::Print => serde_json::json!({ "action": "print", "files": paths }),
        Action::SaveFixed => serde_json::json!({ "action": "save_fixed", "files": paths }),
    };
    let mut line = value.to_string();
    line.push('\n');
    line
}

/// The confirmation line the server writes for `action`, and the launcher requires before exiting.
#[cfg_attr(not(windows), allow(dead_code))]
fn expected_reply(action: Action) -> &'static str {
    match action {
        Action::Open | Action::Combine => "ok\n",
        Action::Print => "ok:print\n",
        Action::SaveFixed => "ok:save_fixed\n",
    }
}

fn parse_paths(array: &[serde_json::Value]) -> Option<Vec<String>> {
    let paths = array.iter().map(|p| p.as_str().filter(|s| !s.is_empty()).map(str::to_string)).collect::<Option<Vec<String>>>()?;
    (!paths.is_empty()).then_some(paths)
}

/// The paths a request names and what to do with them, or `None` when it isn't a valid request:
/// either `{"open":[…]}` (with optional boolean `"combine"`), or
/// `{"action":"print"|"save_fixed","files":[…]}`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn parse_request(line: &str) -> Option<(Vec<String>, Action)> {
    let value: serde_json::Value = serde_json::from_str(line.trim_end()).ok()?;
    if let Some(action_val) = value.get("action") {
        if value.get("open").is_some() || value.get("combine").is_some() {
            return None;
        }
        let action = match action_val.as_str()? {
            "print" => Action::Print,
            "save_fixed" => Action::SaveFixed,
            _ => return None,
        };
        let files = parse_paths(value.get("files")?.as_array()?)?;
        return Some((files, action));
    }
    if value.get("files").is_some() {
        return None;
    }
    let paths = parse_paths(value.get("open")?.as_array()?)?;
    let combine = match value.get("combine") {
        None => false,
        Some(c) => c.as_bool()?,
    };
    let action = if combine { Action::Combine } else { Action::Open };
    Some((paths, action))
}

/// File arguments made absolute against this launch's working folder, which the running app
/// doesn't share. A path that can't be made absolute is sent as it is. Of a file named with open
/// parameters (`manual.pdf#nameddest=Intro`, #3425), only the file is made absolute and the
/// parameters are sent as given: as part of the path, `//` and `/./` in a destination name were
/// folded, and on Windows `/` became `\`, `..` took the file name with it and a trailing dot went.
pub fn absolute(paths: &[String]) -> Vec<String> {
    let made = |p: &str| std::path::absolute(p).map_or_else(|_| p.to_string(), |a| a.to_string_lossy().into_owned());
    paths
        .iter()
        .map(|p| match pdfcraft_engine::open_parameters::split(p, |f| std::path::Path::new(f).is_file()) {
            // `file` is what comes before one of `p`'s `#`, so the rest starts at that `#`.
            Some((file, _)) => format!("{}{}", made(&file), p.get(file.len()..).unwrap_or_default()),
            None => made(p),
        })
        .collect()
}

/// Decide what this launch does. `files` are absolute ([`absolute`]); `may_hand_off` is false
/// when the launch asked for anything besides opening (or combining, printing or saving fixed)
/// files, so it gets its own window.
pub fn claim(files: &[String], may_hand_off: bool, action: Action) -> Claim {
    #[cfg(windows)]
    {
        match socket_path() {
            Some(path) => claim_at(&path, files, may_hand_off, action),
            None => Claim::Alone,
        }
    }
    // macOS hands files over through its own open events; elsewhere (the Linux build used only
    // for development) every launch gets its own window.
    #[cfg(not(windows))]
    {
        let _ = (files, may_hand_off, action);
        Claim::Alone
    }
}

/// The socket in `%LOCALAPPDATA%\mPDF` (beside the crash-recovery folder); none when
/// `%LOCALAPPDATA%` is unset.
#[cfg(windows)]
fn socket_path() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok();
    let portable = pdfcraft_ui_egui::portable::data_dir().is_some();
    let name = socket_name_for_exe(session_id(), std::env::var("SESSIONNAME").ok().as_deref(), portable, exe.as_deref());
    // %LOCALAPPDATA% is private to the user's sign-in, so other accounts can't receive this
    // user's file paths or send it files to open. A portable copy uses it too (#889), under its
    // own name so it never hands files to an installed copy (which keeps its settings elsewhere).
    // Never the portable folder itself: it may sit where other accounts can write (`C:\Tools`).
    std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).map(|d| std::path::PathBuf::from(d).join("mPDF").join(name))
}

/// The Windows session this process runs in, from its access token: the console, each Remote
/// Desktop sign-in and session 0 (services) each have their own. `None` if Windows won't say.
#[cfg(windows)]
pub(crate) fn session_id() -> Option<u32> {
    use winsafe::{HACCESSTOKEN, TokenInfo, co::TOKEN_INFORMATION_CLASS};
    match HACCESSTOKEN::GetCurrentProcessToken().GetTokenInformation(TOKEN_INFORMATION_CLASS::SessionId) {
        Ok(TokenInfo::SessionId(id)) => Some(*id),
        _ => None,
    }
}

/// The socket's file name for a Windows session. The same user signed in twice (at the console
/// and over Remote Desktop) gets one socket per session, so a file never opens in a window on the
/// other screen. The session is the token's session id (`session`): a launch from Task Scheduler,
/// a service or a remote shell has no `SESSIONNAME` but still runs in a session, so it finds the
/// window of the session it runs in (#3338), and never one in another session (review on #3340).
/// Only if the id can't be read does `SESSIONNAME` (`Console`, `RDP-Tcp#3`…) name it, letters,
/// digits and `-` kept.
#[cfg_attr(not(windows), allow(dead_code))]
fn socket_name(session: Option<u32>, session_name: Option<&str>) -> String {
    if let Some(id) = session {
        return format!("instance-s{id}.sock");
    }
    let name: String = session_name.unwrap_or_default().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(32).collect();
    if name.is_empty() { "instance.sock".to_string() } else { format!("instance-{name}.sock") }
}

/// Prefix the session socket name with portable mode and a short hash of the executable path so
/// two separate mPDF copies in the same Windows session (e.g. MSI + a second registered copy)
/// never hand Explorer actions across to each other, while multiple launches of the same copy
/// still share one window.
#[cfg_attr(not(windows), allow(dead_code))]
fn socket_name_for_exe(session: Option<u32>, session_name: Option<&str>, portable: bool, exe: Option<&std::path::Path>) -> String {
    let base = socket_name(session, session_name);
    let kind = if portable { 'p' } else { 'i' };
    match exe {
        Some(path) => {
            let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            let normalized = canonical.to_string_lossy().replace('/', "\\").to_lowercase();
            let mut hash: u64 = 0xcbf29ce484222325;
            for b in normalized.as_bytes() {
                hash ^= u64::from(*b);
                hash = hash.wrapping_mul(0x100000001b3);
            }
            // Keep the prefix compact (9 bytes, same length as `portable-`) to stay well under
            // Windows' 108-byte Unix domain socket path limit.
            format!("{kind}{:07x}-{base}", ((hash ^ (hash >> 32)) as u32) & 0x0fff_ffff)
        }
        None if portable => format!("portable-{base}"),
        None => base,
    }
}

/// Held while a launch finds out whether it is the first, so launches that start together (several
/// files selected in Explorer and opened at once) take turns: the first one is listening before
/// the next one looks. Without it a launch could find the socket bound but not yet listening,
/// fail to clear it ("Access is denied") and open a window of its own. The lock is on a file
/// beside the socket, which is never deleted; the system releases it when the process ends,
/// however it ends. Best effort: without the lock the launch goes on as before.
#[cfg(windows)]
fn election(socket: &std::path::Path) -> Option<std::fs::File> {
    if let Some(dir) = socket.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(socket.with_extension("lock")).ok()?;
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        match file.try_lock() {
            Ok(()) => return Some(file),
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => {
                log::info!("single instance: no election lock ({e})");
                return None;
            }
        }
    }
}

/// [`claim`] with the socket at `path`.
#[cfg(windows)]
fn claim_at(path: &std::path::Path, files: &[String], may_hand_off: bool, action: Action) -> Claim {
    // Released when this function returns: by then this launch listens, or has handed over.
    let _election = election(path);
    // Two launches can start together: the one that loses the race to bind hands over to the
    // one that won. A third round is for a socket that vanishes in between.
    for _ in 0..3 {
        match UnixStream::connect(path) {
            Ok(stream) => {
                if !may_hand_off {
                    // A PdfCraft that is closing (the one that starts itself again on wgpu, with
                    // nothing saved to name) says so: take its socket over once it is free.
                    if check_closing(&stream) {
                        log::info!("the running PdfCraft is closing; this window takes files from later launches once it is gone");
                        return wait_to_serve(path.to_owned());
                    }
                    return Claim::Alone;
                }
                return match hand_off(&stream, files, action) {
                    Ok(()) => Claim::HandedOff,
                    // Refused by a PdfCraft that is closing (the one that starts itself again on
                    // wgpu), or it didn't answer: this window takes the socket over once it is
                    // free, so a later double-click doesn't open yet another window.
                    Err(e) => {
                        log::warn!("couldn't hand the files to the running PdfCraft ({e}); opening a new window");
                        wait_to_serve(path.to_owned())
                    }
                };
            }
            // Nobody is listening: no socket yet, or one left by a PdfCraft that didn't exit
            // cleanly (connecting to it is refused). Clear it and become the first. Removed
            // without asking `path.exists()` first: on Windows that follows the socket's reparse
            // point, which can fail, and a leftover socket would then block every later start.
            Err(_) => match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                // Another launch has bound the socket and is about to listen: try it again.
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                Err(e) => {
                    log::info!("single instance off: can't clear {} ({e})", path.display());
                    return Claim::Alone;
                }
            },
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match UnixListener::bind(path) {
            Ok(listener) => return serve(listener),
            // Another launch bound it first: hand over to that one on the next round.
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => continue,
            // Older Windows, a path too long for a socket address, a file system without socket
            // support (some network or removable drives): this launch works as before.
            Err(e) => {
                log::info!("single instance off: can't listen at {} ({e})", path.display());
                return Claim::Alone;
            }
        }
    }
    Claim::Alone
}

/// Send `files` over `stream` and wait for the running app's action-specific confirmation.
#[cfg(windows)]
fn hand_off(stream: &UnixStream, files: &[String], action: Action) -> std::io::Result<()> {
    use std::io::{BufRead, Read, Write};
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let mut writer = stream;
    writer.write_all(request(files, action).as_bytes())?;
    let mut reply = String::new();
    std::io::BufReader::new(stream.take(32)).read_line(&mut reply)?;
    if reply == expected_reply(action) { Ok(()) } else { Err(std::io::Error::other("the running PdfCraft didn't confirm the requested action")) }
}

/// Accept launches on a background thread until the [`Server`] is dropped ([`accept`]).
#[cfg(windows)]
fn serve(listener: UnixListener) -> Claim {
    let server = Server::new();
    let inbox = Arc::clone(&server.inbox);
    let started = std::thread::Builder::new().name("single-instance".into()).spawn(move || accept(&listener, &inbox));
    match started {
        Ok(_) => Claim::Primary(server),
        Err(e) => {
            log::warn!("single instance off: no listener thread ({e})");
            Claim::Alone
        }
    }
}

/// Take launches' files from `listener` into `inbox` until the [`Server`] is dropped. The first
/// launch refused after that ends it, and the socket is let go, so that launch can take it over.
#[cfg(windows)]
fn accept(listener: &UnixListener, inbox: &Mutex<Inbox>) {
    for stream in listener.incoming() {
        let result = stream.and_then(|s| receive(&s, inbox));
        if inbox.lock().unwrap_or_else(PoisonError::into_inner).closed {
            return;
        }
        if let Err(e) = result {
            log::warn!("single instance: a launch's request failed ({e})");
            // Don't spin if accepting keeps failing.
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// A window whose files the running PdfCraft refused: it opens on its own, and a background
/// thread takes the socket over as soon as nobody listens there ([`take_over`]), then serves later
/// launches as the first PdfCraft would. Its [`Server`] queues their files meanwhile.
#[cfg(windows)]
fn wait_to_serve(path: std::path::PathBuf) -> Claim {
    let server = Server::new();
    let inbox = Arc::clone(&server.inbox);
    let started = std::thread::Builder::new().name("single-instance-wait".into()).spawn(move || {
        let listen = || {
            // As a launch does, so two windows waiting never both bind.
            let _election = election(&path);
            listen_if_free(&path)
        };
        take_over(&inbox, TAKE_OVER_EVERY, TAKE_OVER_FOR, listen, |listener, inbox| accept(&listener, inbox));
    });
    match started {
        Ok(_) => Claim::Primary(server),
        Err(e) => {
            log::warn!("single instance off: no thread to wait for the socket ({e})");
            Claim::Alone
        }
    }
}

/// Every `every`, for up to `wait`, try `listen`; once it gives a listener, `serve` with it and
/// `inbox`. Stops at once when the [`Server`] is dropped, and gives up after `wait` with one log
/// line. Runs on its own thread: it sleeps between tries.
#[cfg_attr(not(windows), allow(dead_code))]
fn take_over<L>(inbox: &Mutex<Inbox>, every: Duration, wait: Duration, mut listen: impl FnMut() -> Option<L>, serve: impl FnOnce(L, &Mutex<Inbox>)) {
    let deadline = Instant::now() + wait;
    loop {
        std::thread::sleep(every);
        if inbox.lock().unwrap_or_else(PoisonError::into_inner).closed {
            return;
        }
        if let Some(listener) = listen() {
            log::info!("single instance: this window now takes files from later launches");
            serve(listener, inbox);
            return;
        }
        if Instant::now() >= deadline {
            log::info!("single instance: the socket stayed taken for {} s; this window takes no files from later launches", wait.as_secs());
            return;
        }
    }
}

/// Listen at `path` if nobody does: `None` while a PdfCraft still accepts there, or the socket
/// can't be cleared or bound.
#[cfg(windows)]
fn listen_if_free(path: &std::path::Path) -> Option<UnixListener> {
    // Someone listens: the closing PdfCraft (it reads an empty line as a check and goes on).
    if UnixStream::connect(path).is_ok() {
        return None;
    }
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }
    UnixListener::bind(path).ok()
}

/// Ask the running PdfCraft whether it is closing, for a launch that wants its own window. No
/// answer, or any error, counts as running.
#[cfg(windows)]
fn check_closing(stream: &UnixStream) -> bool {
    use std::io::{BufRead, Read, Write};
    let asked = (|| {
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        let mut writer = stream;
        writer.write_all(CHECK)?;
        let mut reply = String::new();
        std::io::BufReader::new(stream.take(16)).read_line(&mut reply)?;
        Ok::<_, std::io::Error>(reply)
    })();
    asked.is_ok_and(|reply| is_closing(&reply))
}

/// What a launch sends to check only that a PdfCraft runs.
#[cfg_attr(not(windows), allow(dead_code))]
const CHECK: &[u8] = b"\n";

/// The answer to [`CHECK`] from a PdfCraft whose [`Server`] was dropped.
const CLOSING: &str = "closing\n";

/// The answer to a check: [`CLOSING`] once the [`Server`] is dropped, otherwise none.
#[cfg_attr(not(windows), allow(dead_code))]
fn check_answer(inbox: &Mutex<Inbox>) -> Option<&'static str> {
    inbox.lock().unwrap_or_else(PoisonError::into_inner).closed.then_some(CLOSING)
}

/// Whether `reply` to a check says the running PdfCraft is closing.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_closing(reply: &str) -> bool {
    reply == CLOSING
}

/// Read one launch's request, queue its files and confirm.
#[cfg(windows)]
fn receive(stream: &UnixStream, inbox: &Mutex<Inbox>) -> std::io::Result<()> {
    use std::io::{BufRead, Read, Write};
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let mut line = String::new();
    std::io::BufReader::new(stream.take(MAX_REQUEST)).read_line(&mut line)?;
    // A launch that wanted its own window only checked that this one is running (an empty line,
    // or none at all from older launches); it is told when this one is closing.
    if line.trim().is_empty() {
        if let Some(answer) = check_answer(inbox) {
            let mut writer = stream;
            // The launch may have gone already; then nobody needs the answer.
            let _ = writer.write_all(answer.as_bytes());
        }
        return Ok(());
    }
    let (paths, action) = parse_request(&line).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "not an open request"))?;
    // No `ok`: the launch opens its own window instead.
    if !deliver(inbox, paths, action) {
        return Err(std::io::Error::other("closing, so the launch opens its own window"));
    }
    let mut writer = stream;
    writer.write_all(expected_reply(action).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_names_the_paths_and_round_trips() {
        let paths = vec![r"C:\Users\me\Documents\Quote.pdf".to_string(), r"D:\Scans\Plan „A“ 1.pdf".to_string()];
        let line = request(&paths, Action::Open);
        assert!(line.ends_with('\n') && !line.trim_end().contains('\n'), "one line");
        assert_eq!(parse_request(&line), Some((paths.clone(), Action::Open)));
        assert!(!line.contains("combine") && !line.contains("action"), "an open request says nothing extra");
        assert_eq!(expected_reply(Action::Open), "ok\n");
        let line = request(&paths, Action::Combine);
        assert_eq!(parse_request(&line), Some((paths.clone(), Action::Combine)), "a --combine launch's request");
        assert_eq!(expected_reply(Action::Combine), "ok\n");
        let line = request(&paths, Action::Print);
        assert!(!line.contains("\"open\""), "older servers must reject print instead of opening a plain tab");
        assert_eq!(parse_request(&line), Some((paths.clone(), Action::Print)), "a --print launch's request");
        assert_eq!(expected_reply(Action::Print), "ok:print\n");
        let line = request(&paths, Action::SaveFixed);
        assert!(!line.contains("\"open\""), "older servers must reject save_fixed instead of opening a plain tab");
        assert_eq!(parse_request(&line), Some((paths, Action::SaveFixed)), "a --save-fixed launch's request");
        assert_eq!(expected_reply(Action::SaveFixed), "ok:save_fixed\n");
    }

    #[test]
    fn anything_but_a_list_of_paths_is_refused() {
        for line in [
            "",
            "ok\n",
            "{}",
            r#"{"open":[]}"#,
            r#"{"open":[""]}"#,
            r#"{"open":["a.pdf",3]}"#,
            r#"{"open":"a.pdf"}"#,
            "[\"a.pdf\"]",
            r#"{"open":["a.pdf"],"combine":"yes"}"#,
            r#"{"open":["a.pdf"],"combine":1}"#,
            r#"{"action":"print","files":[]}"#,
            r#"{"action":"print","files":[""]}"#,
            r#"{"action":"unknown","files":["a.pdf"]}"#,
            r#"{"action":1,"files":["a.pdf"]}"#,
            r#"{"open":["a.pdf"],"action":"print"}"#,
            r#"{"open":["a.pdf"],"files":["a.pdf"]}"#,
            r#"{"action":"print","files":["a.pdf"],"combine":true}"#,
        ] {
            assert_eq!(parse_request(line), None, "{line:?}");
        }
        assert_eq!(parse_request(r#"{"open":["a.pdf"],"combine":false}"#), Some((vec!["a.pdf".to_string()], Action::Open)));
    }

    #[test]
    fn relative_paths_are_made_absolute_against_this_launch() {
        let out = absolute(&["Quote.pdf".to_string()]);
        assert_eq!(out, vec![std::env::current_dir().unwrap().join("Quote.pdf").to_string_lossy().into_owned()]);
        let already = std::env::current_dir().unwrap().join("x.pdf").to_string_lossy().into_owned();
        assert_eq!(absolute(std::slice::from_ref(&already)), vec![already]);
    }

    /// #3425: the open parameters after a file reach the running app as they were given. Made
    /// absolute with the file, `a//b/./c` became `a/b/c` (`a\b\c` on Windows), and on Windows
    /// `x/../y` lost the file name and `Intro.` its dot.
    #[test]
    fn only_the_file_before_open_parameters_is_made_absolute() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-instance-{}-open-parameters", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (manual, notes) = (dir.join("manual.pdf"), dir.join("notes#2.pdf"));
        std::fs::write(&manual, b"%PDF-1.7").unwrap();
        std::fs::write(&notes, b"%PDF-1.7").unwrap();
        let made = |p: &std::path::Path| std::path::absolute(p).unwrap().to_string_lossy().into_owned();
        for parameters in ["#nameddest=a//b/./c", "#nameddest=x/../y", "#Intro.", "#page=2"] {
            let given = format!("{}{parameters}", manual.to_string_lossy());
            assert_eq!(absolute(&[given]), vec![format!("{}{parameters}", made(&manual))], "{parameters}");
        }
        // A file with `#` in its name is made absolute whole, as before.
        assert_eq!(absolute(&[notes.to_string_lossy().into_owned()]), vec![made(&notes)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn each_windows_session_gets_its_own_socket_name() {
        // The session id decides: #3338, a launch from Task Scheduler (no SESSIONNAME) in the
        // console's session finds the window opened from Explorer there...
        assert_eq!(socket_name(Some(1), None), socket_name(Some(1), Some("Console")));
        // ...and (review on #3340) one in a Remote Desktop session never reaches the console's.
        assert_ne!(socket_name(Some(2), None), socket_name(Some(1), Some("Console")));
        assert_ne!(socket_name(Some(2), Some("RDP-Tcp#3")), socket_name(Some(3), Some("RDP-Tcp#3")));
        assert_eq!(socket_name(Some(4_000_000_000), None), "instance-s4000000000.sock");
        // Only without an id does SESSIONNAME name it.
        assert_eq!(socket_name(None, Some("Console")), "instance-Console.sock");
        assert_eq!(socket_name(None, Some("RDP-Tcp#3")), "instance-RDP-Tcp3.sock");
        assert_ne!(socket_name(None, Some("RDP-Tcp#3")), socket_name(None, Some("RDP-Tcp#4")));
        assert_eq!(socket_name(None, Some(r"..\x/y:z")), "instance-xyz.sock", "never a path");
        assert_eq!(socket_name(None, None), "instance.sock");
        assert_eq!(socket_name(None, Some("")), "instance.sock");
        // Separate installations in the same session get separate sockets; casing/slashes of the
        // same installation share one socket and keep the session suffix.
        let msi = std::path::Path::new(r"C:\Program Files\Merkel\mPDF\mpdf.exe");
        let msi_lower = std::path::Path::new("c:/program files/merkel/mpdf/mpdf.exe");
        let other = std::path::Path::new(r"C:\Apps\mPDF-Test\mpdf.exe");
        assert_eq!(socket_name_for_exe(Some(1), None, false, Some(msi)), socket_name_for_exe(Some(1), None, false, Some(msi_lower)));
        assert_ne!(socket_name_for_exe(Some(1), None, false, Some(msi)), socket_name_for_exe(Some(1), None, false, Some(other)));
        assert!(socket_name_for_exe(Some(1), None, false, Some(msi)).ends_with("instance-s1.sock"));
        assert!(socket_name_for_exe(Some(1), None, true, Some(msi)).starts_with('p'));
        assert!(socket_name_for_exe(Some(1), None, true, Some(msi)).len() <= "portable-instance-s1.sock".len());
    }

    #[test]
    fn delivered_files_reach_the_ui_once_wake_it_and_bring_the_window_forward() {
        let server = Server::new();
        // Before the window exists: queued, nothing to wake yet.
        deliver(&server.inbox, vec!["a.pdf".into()], Action::Open);
        let ctx = egui::Context::default();
        let mut poll = server.connect(&ctx);
        deliver(&server.inbox, vec!["b.pdf".into()], Action::Open);
        let events = poll();
        assert!(matches!(events.as_slice(), [OsEvent::Open(p)] if p == &["a.pdf", "b.pdf"]));
        assert!(poll().is_empty(), "each file is delivered once");
        // Files to combine (one launch each, from File Explorer) arrive as one Combine event,
        // apart from files to open.
        deliver(&server.inbox, vec!["c.pdf".into()], Action::Combine);
        deliver(&server.inbox, vec!["e.pdf".into()], Action::Combine);
        let events = poll();
        assert!(matches!(events.as_slice(), [OsEvent::Combine(c)] if c == &["c.pdf", "e.pdf"]), "{events:?}");
        // #2503 review: requests reach the UI in the order they arrived, so an Open after a
        // Combine is handled after it and comes to the front instead of opening behind the
        // Combine files tab.
        deliver(&server.inbox, vec!["f.pdf".into()], Action::Combine);
        deliver(&server.inbox, vec!["g.pdf".into()], Action::Open);
        deliver(&server.inbox, vec!["h.pdf".into()], Action::Combine);
        deliver(&server.inbox, vec!["i.pdf".into()], Action::Print);
        deliver(&server.inbox, vec!["j.pdf".into()], Action::SaveFixed);
        let events = poll();
        assert!(
            matches!(
                events.as_slice(),
                [OsEvent::Combine(f), OsEvent::Open(g), OsEvent::Combine(h), OsEvent::Print(i), OsEvent::SaveFixed(j)]
                    if f == &["f.pdf"] && g == &["g.pdf"] && h == &["h.pdf"] && i == &["i.pdf"] && j == &["j.pdf"]
            ),
            "{events:?}"
        );
        assert!(poll().is_empty());
    }

    #[test]
    fn a_dropped_server_takes_no_more_files() {
        let server = Server::new();
        let inbox = Arc::clone(&server.inbox);
        assert!(deliver(&inbox, vec!["a.pdf".into()], Action::Open));
        drop(server);
        assert!(!deliver(&inbox, vec!["b.pdf".into()], Action::Open), "refused once the window is going away");
        let events = std::mem::take(&mut inbox.lock().unwrap().events);
        assert!(matches!(events.as_slice(), [OsEvent::Open(p)] if p == &["a.pdf"]), "{events:?}");
    }

    /// The process that starts itself again drops its server first: the new process's files must
    /// not go to the window that is closing, even while the old process still listens. The new
    /// window then takes the socket over, so a later double-click opens no second window.
    #[cfg(windows)]
    #[test]
    fn a_refused_launch_takes_over_once_the_first_drops_its_server() {
        let path = socket("dropped");
        let Claim::Primary(first) = claim_at(&path, &[], true, Action::Open) else { panic!("the first launch listens") };
        let mut first_poll = first.connect(&egui::Context::default());
        drop(first);
        let Claim::Primary(second) = claim_at(&path, &["C:\\a.pdf".into()], true, Action::Open) else {
            panic!("refused, the launch opens its own window and waits for the socket")
        };
        assert!(first_poll().is_empty(), "the closing window took nothing");
        let mut poll = second.connect(&egui::Context::default());
        // Listening within a few tries once the first let go.
        let deadline = Instant::now() + Duration::from_secs(5);
        while UnixStream::connect(&path).is_err() {
            assert!(Instant::now() < deadline, "the second window took the socket over");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(matches!(claim_at(&path, &["C:\\b.pdf".into()], true, Action::Open), Claim::HandedOff));
        assert!(matches!(poll().as_slice(), [OsEvent::Open(p)] if p == &["C:\\b.pdf"]));
    }

    /// Closed, the server takes no more files, and the requests the UI hadn't picked up come
    /// back, in order, to go to the process that starts next.
    #[test]
    fn a_closed_server_hands_back_what_the_ui_did_not_take() {
        let server = Server::new();
        let inbox = Arc::clone(&server.inbox);
        let mut poll = server.connect(&egui::Context::default());
        assert!(deliver(&inbox, vec!["taken.pdf".into()], Action::Open));
        assert_eq!(poll().len(), 1, "picked up by the UI");
        assert!(deliver(&inbox, vec!["a.pdf".into()], Action::Open));
        assert!(deliver(&inbox, vec!["b.pdf".into()], Action::Combine));
        let left = server.close();
        assert_eq!(left, [OsEvent::Open(vec!["a.pdf".into()]), OsEvent::Combine(vec!["b.pdf".into()])]);
        assert!(!deliver(&inbox, vec!["c.pdf".into()], Action::Open), "refused once closed");
        assert!(poll().is_empty());
    }

    #[test]
    fn a_check_learns_that_a_dropped_server_is_closing() {
        let server = Server::new();
        let inbox = Arc::clone(&server.inbox);
        assert_eq!(check_answer(&inbox), None, "running: a launch with options keeps its own window");
        assert!(!is_closing(""), "no answer counts as running");
        drop(server);
        let answer = check_answer(&inbox).expect("a dropped server answers the check");
        assert!(is_closing(answer), "and the launch waits to take the socket over");
    }

    /// The relaunch with nothing saved to name starts without arguments, so it doesn't hand off;
    /// it still takes the socket over from the closing window.
    #[cfg(windows)]
    #[test]
    fn a_launch_without_files_takes_over_from_a_closing_window() {
        let path = socket("closing-no-files");
        let Claim::Primary(first) = claim_at(&path, &[], true, Action::Open) else { panic!("the first launch listens") };
        // While the first runs, a launch without files keeps its own window.
        assert!(matches!(claim_at(&path, &[], false, Action::Open), Claim::Alone));
        drop(first);
        let Claim::Primary(second) = claim_at(&path, &[], false, Action::Open) else { panic!("told the first is closing, it waits for the socket") };
        let mut poll = second.connect(&egui::Context::default());
        let deadline = Instant::now() + Duration::from_secs(5);
        while UnixStream::connect(&path).is_err() {
            assert!(Instant::now() < deadline, "the second window took the socket over");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(matches!(claim_at(&path, &["C:\\b.pdf".into()], true, Action::Open), Claim::HandedOff));
        assert!(matches!(poll().as_slice(), [OsEvent::Open(p)] if p == &["C:\\b.pdf"]));
    }

    #[test]
    fn a_waiting_window_takes_over_once_the_socket_is_free() {
        let inbox = Mutex::new(Inbox::default());
        let mut tries = 0;
        let mut served = None;
        let listen = || {
            tries += 1;
            (tries == 3).then_some("listener")
        };
        take_over(&inbox, Duration::from_millis(1), Duration::from_secs(5), listen, |l, _| served = Some(l));
        assert_eq!(served, Some("listener"), "served once the third try got the socket");
    }

    #[test]
    fn a_waiting_window_gives_up_quietly_and_stops_when_closed() {
        let inbox = Mutex::new(Inbox::default());
        let mut tries = 0_u32;
        let started = Instant::now();
        take_over(
            &inbox,
            Duration::from_millis(5),
            Duration::from_millis(50),
            || -> Option<()> {
                tries += 1;
                None
            },
            |_, _| panic!("never served"),
        );
        assert!(started.elapsed() >= Duration::from_millis(50), "tried for the whole wait");
        assert!((2..=20).contains(&tries), "one try per interval, no hot loop: {tries}");
        // Dropped server: no more tries at all.
        inbox.lock().unwrap().closed = true;
        let mut tried = false;
        take_over(
            &inbox,
            Duration::from_millis(1),
            Duration::from_secs(5),
            || -> Option<()> {
                tried = true;
                None
            },
            |_, _| panic!("never served"),
        );
        assert!(!tried);
    }

    /// The socket is named by the session the process runs in, which Windows always gives.
    #[cfg(windows)]
    #[test]
    fn this_process_has_a_session_id() {
        let id = super::session_id();
        assert!(id.is_some(), "the access token names the session");
        let name = socket_name(id, None);
        assert!(socket_path().is_none_or(|p| p.file_name().is_some_and(|f| f.to_string_lossy().ends_with(&name))), "{name}");
    }

    #[cfg(windows)]
    fn socket(test: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("pdfcraft-instance-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join(socket_name(None, None))
    }

    #[cfg(windows)]
    #[test]
    fn a_second_launch_hands_its_files_to_the_first() {
        let path = socket("hand-off");
        let Claim::Primary(first) = claim_at(&path, &[], true, Action::Open) else { panic!("the first launch listens") };
        let mut poll = first.connect(&egui::Context::default());
        assert!(matches!(claim_at(&path, &["C:\\a.pdf".into()], true, Action::Open), Claim::HandedOff));
        assert!(matches!(poll().as_slice(), [OsEvent::Open(p)] if p == &["C:\\a.pdf"]));
        // A --combine launch hands its file over for the Combine files tab (#585).
        assert!(matches!(claim_at(&path, &["C:\\c.pdf".into()], true, Action::Combine), Claim::HandedOff));
        assert!(matches!(poll().as_slice(), [OsEvent::Combine(p)] if p == &["C:\\c.pdf"]));
        // --print and --save-fixed launches hand over too.
        assert!(matches!(claim_at(&path, &["C:\\p.pdf".into()], true, Action::Print), Claim::HandedOff));
        assert!(matches!(poll().as_slice(), [OsEvent::Print(p)] if p == &["C:\\p.pdf"]));
        assert!(matches!(claim_at(&path, &["C:\\f.pdf".into()], true, Action::SaveFixed), Claim::HandedOff));
        assert!(matches!(poll().as_slice(), [OsEvent::SaveFixed(p)] if p == &["C:\\f.pdf"]));
        // A launch with options keeps its own window and doesn't take over the socket.
        assert!(matches!(claim_at(&path, &["C:\\b.pdf".into()], false, Action::Open), Claim::Alone));
        assert!(poll().is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn launches_started_together_share_one_window() {
        // Several files selected in Explorer or a file manager and opened at once: one process per file.
        let path = socket("together");
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let launches: Vec<_> = (0..8)
            .map(|i| {
                let (path, barrier) = (path.clone(), Arc::clone(&barrier));
                std::thread::spawn(move || {
                    barrier.wait();
                    claim_at(&path, &[format!("C:\\{i}.pdf")], true, Action::Open)
                })
            })
            .collect();
        // The first launch's listener lives until every other launch has handed over.
        let claims: Vec<Claim> = launches.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(claims.iter().filter(|c| matches!(c, Claim::Primary(_))).count(), 1, "one window");
        assert_eq!(claims.iter().filter(|c| matches!(c, Claim::HandedOff)).count(), 7, "the rest hand over");
    }

    #[cfg(windows)]
    #[test]
    fn a_socket_left_by_a_crashed_instance_is_replaced() {
        let path = socket("stale");
        // Bind and drop: the file stays, nobody listens.
        drop(UnixListener::bind({
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            &path
        }));
        // `symlink_metadata`, not `exists`, which follows the socket's reparse point and can fail.
        assert!(std::fs::symlink_metadata(&path).is_ok(), "the socket file stays behind");
        assert!(matches!(claim_at(&path, &["C:\\a.pdf".into()], true, Action::Open), Claim::Primary(_)));
    }
}
