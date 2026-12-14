//! Renaming an open document's file on disk (#2102, #2867): the checks a new name has to pass,
//! then the move, after which the document keeps its tab, undo history and everything else; only
//! its file name and path change.
//!
//! The rules are the same on every system, so a file renamed on one keeps working when the folder
//! is synced to another: no path separators or `< > : " | ? *`, no control characters, no Windows
//! device names (`CON`, `NUL`, `COM0`-`COM9`, `LPT0`-`LPT9` and the superscript-digit forms),
//! no name ending in a dot or a space, at most 255 bytes of UTF-8 and 255 UTF-16 code units, and
//! a full path within this system's limit. The file keeps its extension: a name typed without it gets it back.

use std::path::{Path, PathBuf};

use crate::{DocId, Session};

/// Why a file could not be renamed. The messages say what to do instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenameError {
    /// The document was never saved, so there is no file to rename.
    NoFile,
    /// The document has unsaved changes: save them first (the file on disk is not this version).
    Unsaved,
    /// The new name is empty.
    Empty,
    /// The new name can't be used as a file name.
    Invalid(InvalidName),
    /// Another file already has that name.
    Exists(String),
    /// The move was not made (in use by another program, no permission, …).
    Failed(RenameFailure),
    /// The same file is open a second time in this session, as that document: renaming it here
    /// would leave the other pointing at the old name, which its next save in place would bring
    /// back, the file then under two names with different contents.
    OpenElsewhere(DocId),
    /// The new name is the one that open document saves to: its file was moved or deleted
    /// outside, so the name looks free, but the document still writes there when it is saved in
    /// place, which would replace the renamed file.
    TargetOpen(DocId),
}

/// Why a name can't be a file's. A viewer says each in its own words and language.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InvalidName {
    /// It holds a character no file name may hold.
    Character(char),
    /// It holds control characters.
    Control,
    /// It ends with a dot.
    EndsWithDot,
    /// Its stem is a name Windows reserves for a device.
    Device(String),
    /// It is longer than file systems take: the limit, in bytes.
    TooLong(usize),
    /// The full path would be longer than this system takes: the limit, in characters.
    PathTooLong(usize),
}

impl std::fmt::Display for InvalidName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Character(c) => write!(f, "a file name can't contain {c}"),
            Self::Control => write!(f, "a file name can't contain control characters"),
            Self::EndsWithDot => write!(f, "a file name can't end with a dot"),
            Self::Device(stem) => write!(f, "{stem} is a name Windows reserves for a device"),
            Self::TooLong(limit) => write!(f, "a file name can be at most {limit} bytes"),
            Self::PathTooLong(limit) => write!(f, "the full path would be over this system's limit of {limit} characters: use a shorter name"),
        }
    }
}

/// Why the move was not made. A viewer says each in its own words and language.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenameFailure {
    /// The document was closed meanwhile.
    Closed,
    /// The system refused the access: the file is in use, or the folder can't be written.
    Denied,
    /// The file is not where it was opened from.
    Gone,
    /// The file system has no step that renames without the risk of replacing another file
    /// ([`no_safe_move`]).
    NoSafeMove,
    /// The system has no move that can be kept inside the allowed folder ([`no_rooted_move`]).
    NoRootedMove,
    /// Anything else, in the system's words.
    Other(String),
}

impl std::fmt::Display for RenameFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed => write!(f, "the document is no longer open"),
            Self::Denied => write!(f, "it is open in another program, or you don't have permission"),
            Self::Gone => write!(f, "it is no longer where it was opened from"),
            Self::NoSafeMove => write!(
                f,
                "this drive can't rename a file without the risk of replacing another one: rename it in the file manager, then open it again"
            ),
            Self::NoRootedMove => write!(
                f,
                "this system can't keep a rename inside the allowed folder if a folder on the way is replaced meanwhile: rename it in the file manager, or from a session not confined to a folder (started without --root or --automation-write-root), then open it again"
            ),
            Self::Other(why) => write!(f, "{why}"),
        }
    }
}

// The moves are functions of `std::io`; the two refusals of their own go through its error.
impl std::error::Error for RenameFailure {}

impl From<std::io::Error> for RenameFailure {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::PermissionDenied => Self::Denied,
            std::io::ErrorKind::NotFound => Self::Gone,
            _ => match e.get_ref().and_then(|own| own.downcast_ref::<Self>()) {
                Some(own) => own.clone(),
                None => Self::Other(e.to_string()),
            },
        }
    }
}

impl std::fmt::Display for RenameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoFile => write!(f, "the document has no file yet: save it first"),
            Self::Unsaved => write!(f, "the document has unsaved changes: save them before renaming"),
            Self::Empty => write!(f, "the name is empty"),
            Self::Invalid(why) => write!(f, "{why}"),
            Self::Exists(name) => write!(f, "a file named {name} already exists in that folder"),
            Self::Failed(why) => write!(f, "the file could not be renamed: {why}"),
            Self::OpenElsewhere(other) => write!(f, "the same file is open a second time, as document {}: close that one, then rename", other.0),
            Self::TargetOpen(other) => write!(
                f,
                "that name is where open document {} saves to (its file is no longer there): close that one or save it under another name, then rename",
                other.0
            ),
        }
    }
}

impl std::error::Error for RenameError {}

/// Characters no file name may hold on Windows, refused everywhere.
const RESERVED_CHARS: [char; 9] = ['<', '>', ':', '"', '/', '\\', '|', '?', '*'];
/// Windows device names, refused as a name's stem on every system.
const DEVICE_NAMES: [&str; 33] = [
    "CON",
    "PRN",
    "AUX",
    "NUL",
    "COM0",
    "COM1",
    "COM2",
    "COM3",
    "COM4",
    "COM5",
    "COM6",
    "COM7",
    "COM8",
    "COM9",
    "COM\u{b9}",
    "COM\u{b2}",
    "COM\u{b3}",
    "LPT0",
    "LPT1",
    "LPT2",
    "LPT3",
    "LPT4",
    "LPT5",
    "LPT6",
    "LPT7",
    "LPT8",
    "LPT9",
    "LPT\u{b9}",
    "LPT\u{b2}",
    "LPT\u{b3}",
    "CONIN$",
    "CONOUT$",
    "CLOCK$",
];
/// The longest full path this system takes, where it can be known: Windows' `MAX_PATH` (260 with
/// the closing NUL, in UTF-16 units; a `\\?\` path is exempt), Linux's `PATH_MAX` (4096 bytes) and
/// macOS's (1024 bytes). Elsewhere there is no limit to check.
#[cfg(windows)]
const MAX_PATH_LEN: Option<usize> = Some(259);
#[cfg(target_os = "macos")]
const MAX_PATH_LEN: Option<usize> = Some(1023);
#[cfg(target_os = "linux")]
const MAX_PATH_LEN: Option<usize> = Some(4095);
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
const MAX_PATH_LEN: Option<usize> = None;

/// The length of `path` in the unit this system limits it in.
fn path_len(path: &Path) -> usize {
    #[cfg(windows)]
    {
        path.as_os_str().encode_wide().count()
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().len()
    }
    // Neither: the encoded length.
    #[cfg(not(any(unix, windows)))]
    {
        path.as_os_str().len()
    }
}
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
/// The longest file name the common file systems take: 255 bytes of UTF-8 (ext4, APFS) and 255
/// UTF-16 code units (NTFS), so a name is checked against both, never by its characters.
const MAX_NAME_LEN: usize = 255;

/// The extension of the file at `current` that a new name keeps: what follows its last dot.
/// `None` for a name without one, and for one whose last dot ends the name or is followed by
/// text ending in a space (`notes.`, `report.pdf `): added back, that would make a name ending
/// in a dot or a space, which [`new_file_name`] refuses or trims away.
pub fn kept_extension(current: &Path) -> Option<String> {
    let ext = current.extension()?.to_string_lossy().into_owned();
    (!ext.is_empty() && ext.trim_end() == ext).then_some(ext)
}

/// The file name `typed` gives the document now at `current`: `typed` is the full file name,
/// trimmed and checked, with `current`'s extension ([`kept_extension`]) added back when it
/// was left out. A caller that means "the name before the extension" (the Rename dialog) adds
/// the extension itself, so that `report.pdf` typed for `report.pdf.pdf` is not taken for the
/// full name.
pub fn new_file_name(current: &Path, typed: &str) -> Result<String, RenameError> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Err(RenameError::Empty);
    }
    if let Some(c) = typed.chars().find(|c| RESERVED_CHARS.contains(c)) {
        return Err(RenameError::Invalid(InvalidName::Character(c)));
    }
    if typed.chars().any(char::is_control) {
        return Err(RenameError::Invalid(InvalidName::Control));
    }
    if typed.ends_with('.') {
        return Err(RenameError::Invalid(InvalidName::EndsWithDot));
    }
    let ext = kept_extension(current);
    let name = match &ext {
        Some(ext) if !typed.to_lowercase().ends_with(&format!(".{}", ext.to_lowercase())) => format!("{typed}.{ext}"),
        _ => typed.to_owned(),
    };
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    if DEVICE_NAMES.iter().any(|d| d.eq_ignore_ascii_case(stem)) {
        return Err(RenameError::Invalid(InvalidName::Device(stem.to_owned())));
    }
    if name.len() > MAX_NAME_LEN || name.encode_utf16().count() > MAX_NAME_LEN {
        return Err(RenameError::Invalid(InvalidName::TooLong(MAX_NAME_LEN)));
    }
    if let Some(limit) = MAX_PATH_LEN {
        let full = current.with_file_name(&name);
        // Windows' `\\?\` prefix lifts the limit.
        let extended = cfg!(windows) && full.to_string_lossy().starts_with(r"\\?\");
        if !extended && path_len(&full) > limit {
            return Err(RenameError::Invalid(InvalidName::PathTooLong(limit)));
        }
    }
    Ok(name)
}

/// The path the document now at `current` moves to when renamed to `typed`: the same folder,
/// [`new_file_name`]. `Ok(None)` when nothing would change.
pub fn rename_target(current: &Path, typed: &str) -> Result<Option<PathBuf>, RenameError> {
    let name = new_file_name(current, typed)?;
    let target = current.with_file_name(&name);
    if target == current {
        return Ok(None);
    }
    // A name that only changes letter case is the same entry on Windows and macOS: let it through.
    // A link that has the new name is another entry, wherever it points (also nowhere, and also
    // a hard link to the document itself). Only the name is looked at, never what a link under
    // it points to: a confined caller checks the new path after this, and a link in the folder
    // may point outside the folders it may touch.
    if target.symlink_metadata().is_ok() && !same_entry(current, &target) {
        return Err(RenameError::Exists(name));
    }
    Ok(Some(target))
}

/// Whether the paths `a` and `b` lead to one directory entry, so that renaming the file at one
/// takes it away from under the other: the same path, paths that differ in a link on the way
/// (or are a link to the file and the file), in `.` and `..`, or in letter case where the
/// folder ignores it. Both are resolved by the system, which follows links and gives each name
/// as the folder stores it; where the system keeps a name as it was typed, the names are also
/// taken as one when they are one file in one folder and differ in case alone.
///
/// A hard link is another entry and is not one file here: renaming one name of a file leaves
/// its other names where they are. (Two hard links whose names differ only in case, in a
/// folder that tells case apart, do count as one: the refusal that follows is the safe side.)
/// A path that cannot be resolved (the file is gone) is compared as written, made absolute.
fn one_entry(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let (Ok(real_a), Ok(real_b)) = (a.canonicalize(), b.canonicalize()) else {
        return matches!((std::path::absolute(a), std::path::absolute(b)), (Ok(a), Ok(b)) if a == b);
    };
    if real_a == real_b {
        return true;
    }
    let same_case = match (real_a.file_name(), real_b.file_name()) {
        (Some(x), Some(y)) => x.to_string_lossy().to_lowercase() == y.to_string_lossy().to_lowercase(),
        _ => false,
    };
    same_case && real_a.parent() == real_b.parent() && same_file(&real_a, &real_b)
}

/// Whether two paths, resolved already, are one file: one device and inode. Elsewhere the
/// system's resolved paths say so by themselves ([`one_entry`]), and this is never the case.
fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        matches!((a.metadata(), b.metadata()), (Ok(a), Ok(b)) if (a.dev(), a.ino()) == (b.dev(), b.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = (a, b);
        false
    }
}

/// Whether `a` and `b` are one directory entry under two spellings: a rename that only changes
/// letter case on a case-insensitive file system.
///
/// The two names are compared themselves, never what a link among them points to: a link to the
/// document under the new name is another directory entry, and "renaming" onto it would replace
/// it (and renaming a link onto the file it points to would replace the file with the link).
///
/// Guard: one file is not yet one entry. A hard link to the document is the same file (device
/// and inode) under a second entry, and renaming one entry of a file onto another of the same
/// file is, by POSIX, a success that changes nothing: the document would be reported under a
/// name it never got, with the old one still there. So a file with more names than one is the
/// same entry only when its folder shows that it is ([`links_are_one_entry`]); otherwise the
/// name is taken, like any other.
fn same_entry(a: &Path, b: &Path) -> bool {
    let (Ok(meta_a), Ok(meta_b)) = (a.symlink_metadata(), b.symlink_metadata()) else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let file = (meta_a.dev(), meta_a.ino());
        if file != (meta_b.dev(), meta_b.ino()) {
            return false;
        }
        // The file has one name in all, and both spellings found it.
        meta_a.nlink() <= 1 || links_are_one_entry(a, b, file)
    }
    // Windows resolves each name to the path of the entry it opened, in the case the folder
    // stores: two spellings of one entry give one path, two hard links give two.
    #[cfg(not(unix))]
    {
        !meta_a.file_type().is_symlink()
            && !meta_b.file_type().is_symlink()
            && matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
    }
}

/// Whether `a` and `b`, two names in one folder that both lead to `file` (device and inode), a
/// file with hard links, are one entry of that folder. They are when the folder has a single
/// entry for the file. When it has several (hard links to the document next to it), they are
/// when the names differ in letter case only and the folder does not list both as written: a
/// folder that tells case apart lists both of two entries it found by their exact names, and
/// one that folds case can't hold two entries that differ in case alone.
#[cfg(unix)]
fn links_are_one_entry(a: &Path, b: &Path, file: (u64, u64)) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Some(folder), Some(name_a), Some(name_b)) = (a.parent(), a.file_name(), b.file_name()) else { return false };
    if b.parent() != Some(folder) {
        return false;
    }
    let folder = if folder.as_os_str().is_empty() { Path::new(".") } else { folder };
    let Ok(entries) = std::fs::read_dir(folder) else { return false };
    let (mut links, mut lists_a, mut lists_b) = (0usize, false, false);
    for entry in entries {
        let Ok(entry) = entry else { return false };
        // The entry itself (a link is not followed); one that went meanwhile is not counted.
        let Ok(meta) = entry.metadata() else { continue };
        if (meta.dev(), meta.ino()) != file {
            continue;
        }
        links = links.saturating_add(1);
        lists_a |= entry.file_name() == name_a;
        lists_b |= entry.file_name() == name_b;
    }
    let folded = |name: &std::ffi::OsStr| name.to_string_lossy().to_lowercase();
    links == 1 || (!(lists_a && lists_b) && folded(name_a) == folded(name_b))
}

/// `path` with its folder resolved by the system (links, `.` and `..`, the stored spelling of
/// each folder's name) and its file name as written; where the folder can't be resolved (it is
/// gone), the whole path as written, made absolute. For a path whose file need not exist.
fn in_resolved_folder(path: &Path) -> Option<(PathBuf, std::ffi::OsString)> {
    let name = path.file_name()?.to_owned();
    let folder = match path.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    };
    let folder = folder.canonicalize().or_else(|_| std::path::absolute(folder)).ok()?;
    Some((folder, name))
}

/// `name` with the case of each letter changed, where that is one letter again; `None` when no
/// letter changes.
fn other_case(name: &str) -> Option<String> {
    fn one(mut cased: impl Iterator<Item = char>) -> Option<char> {
        let c = cased.next()?;
        cased.next().is_none().then_some(c)
    }
    let swapped: String =
        name.chars().map(|c| one(c.to_uppercase()).filter(|u| *u != c).or_else(|| one(c.to_lowercase()).filter(|l| *l != c)).unwrap_or(c)).collect();
    (swapped != name).then_some(swapped)
}

/// Whether the folder of `existing`, a file that is there, takes two names that differ in
/// letter case alone as one: asked of the folder itself, by looking the file up under its name
/// in the other case. Where that can't be asked (the file is gone, its name has no letter), the
/// answer is yes: the refusal that follows from it is the safe side.
fn folder_ignores_case(existing: &Path) -> bool {
    let Some(swapped) = existing.file_name().and_then(|n| other_case(&n.to_string_lossy())) else { return true };
    existing.symlink_metadata().is_err() || same_entry(existing, &existing.with_file_name(swapped))
}

/// Whether `owned`, the path an open document saves to, is the name `target`, which a file in
/// the folder of `current` (a file that is there) is about to get. Unlike [`one_entry`] this is
/// for a `target` and an `owned` that need not exist: a document whose file was moved or
/// deleted outside still saves in place to its path. Both folders are resolved by the system,
/// so a link on the way or another spelling of the folder is seen through, and the names are
/// compared as the folder compares them: as written, or without regard to letter case where it
/// ignores that ([`folder_ignores_case`]).
///
/// Not seen here: two spellings the folder takes as one for another reason than case (the
/// Unicode form of a letter on APFS). [`Session::rename_with`] asks the system once more after
/// the move, when the name exists and the system can say.
fn names_one_place(owned: &Path, target: &Path, current: &Path) -> bool {
    if one_entry(owned, target) {
        return true;
    }
    let (Some((folder_a, name_a)), Some((folder_b, name_b))) = (in_resolved_folder(owned), in_resolved_folder(target)) else { return false };
    if folder_a != folder_b {
        return false;
    }
    name_a == name_b || (folder_ignores_case(current) && name_a.to_string_lossy().to_lowercase() == name_b.to_string_lossy().to_lowercase())
}

/// Move `old` to `new`, never replacing a file that already has that name (`AlreadyExists`).
///
/// `std::fs::rename` replaces its target on every system and std has no no-replace rename, so
/// the move is the system's own ([`rename_exclusive`]): one step of the file system on Windows,
/// Linux and macOS, which refuses a taken name and leaves the file under exactly one name
/// whenever the process stops, before the step or after it. The move is never made by checking
/// and then renaming, which would replace a file created in between. The same entry under
/// another letter case is plainly renamed (nothing to replace).
///
/// Guard: the order. The system's step comes first and anything else only where the file system
/// answers that it has no such step (FAT and exFAT on macOS, some network file systems). A hard
/// link followed by the removal of the old name also refuses a taken name, but it is two steps:
/// a process that stops between them leaves the file under both names, which a caller that
/// promises atomic writes (automation) may not do.
///
/// `strict` is for those callers: where the file system has no such step the move is refused
/// ([`no_safe_move`]). The app's own rename dialog is not strict and goes on there with a hard
/// link and the removal of the old name, or, on macOS, where no link can be made either, over a
/// name it claimed first ([`without_exclusive_rename`], which says what each leaves open).
fn move_no_replace(old: &Path, new: &Path, strict: bool) -> std::io::Result<()> {
    if same_entry(old, new) {
        return std::fs::rename(old, new);
    }
    rename_exclusive(old, new, strict)
}

#[cfg(test)]
thread_local! {
    /// The steps moves were made by on this thread, for the tests to see which one was taken.
    static STEPS: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Note that a move was made by `step` (tests only).
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[cfg_attr(not(test), allow(unused_variables))]
fn made_by(step: &'static str) {
    #[cfg(test)]
    STEPS.with_borrow_mut(|steps| steps.push(step));
}

/// Why a move is refused where the file system has no step that makes it at once and without
/// the risk of replacing a file.
#[cfg(not(windows))]
fn no_safe_move() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::Unsupported, RenameFailure::NoSafeMove)
}

/// Rename `old` to `new` in one step that fails (`AlreadyExists`) when `new` is taken: Linux's
/// `renameat2(RENAME_NOREPLACE)` and macOS's `renameatx_np(RENAME_EXCL)`. A file system that does
/// not take them (FAT and exFAT on macOS, some network file systems) has no such step at all:
/// [`without_exclusive_rename`].
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rename_exclusive(old: &Path, new: &Path, strict: bool) -> std::io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    use rustix::io::Errno;
    // macOS answers `ENOTSUP` on FAT and exFAT, a different number from `EOPNOTSUPP` there and the
    // same one on Linux, so these are compared, not matched (one pattern would be unreachable).
    let unsupported = [Errno::INVAL, Errno::NOSYS, Errno::OPNOTSUPP, Errno::NOTSUP];
    match renameat_with(CWD, old, CWD, new, RenameFlags::NOREPLACE) {
        Err(e) if unsupported.contains(&e) => without_exclusive_rename(old, new, strict),
        Err(e) => Err(e.into()),
        Ok(()) => {
            made_by("exclusive");
            Ok(())
        }
    }
}

/// Windows' own no-replace move: `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`, one request
/// to the file system (or to the server of a share) that fails when the new name is taken. std
/// does not expose it and calling it needs `unsafe`, which this workspace forbids, so it is
/// reached through `atomicwrites::move_atomic`, which on Windows is that one call and nothing
/// else (no fallback that could replace a file). It works on FAT, exFAT and network shares, so
/// Windows needs neither a hard link nor a placeholder, strict or not.
#[cfg(windows)]
fn rename_exclusive(old: &Path, new: &Path, _strict: bool) -> std::io::Result<()> {
    atomicwrites::move_atomic(old, new)?;
    made_by("exclusive");
    Ok(())
}

/// No no-replace rename is known for other systems: refused.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn rename_exclusive(_old: &Path, _new: &Path, _strict: bool) -> std::io::Result<()> {
    Err(no_safe_move())
}

/// The move on a file system without a no-replace rename. Nothing there moves a file in one
/// step that can't replace another, so a `strict` caller is refused. The app's own dialog goes
/// on: with a hard link, which fails by itself when `new` is taken, and then the removal of
/// `old` (if `old` can't be removed the new name is taken away again, so a failure the process
/// lives through never leaves both; one it does not live through can, which is why this is not
/// for strict callers). Where no hard link can be made (FAT and exFAT, or any other error that
/// means the link can't be made) macOS goes on over a name it claimed first
/// ([`rename_over_placeholder`]), and the Linux build used only for development refuses the
/// dialog too ([`no_safe_move`]): a program that replaces the placeholder at the wrong moment
/// would lose its file to the rename.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn without_exclusive_rename(old: &Path, new: &Path, strict: bool) -> std::io::Result<()> {
    if strict {
        return Err(no_safe_move());
    }
    match std::fs::hard_link(old, new) {
        Ok(()) => {
            std::fs::remove_file(old).inspect_err(|_| {
                let _ = std::fs::remove_file(new);
            })?;
            made_by("link");
            Ok(())
        }
        Err(e) if matches!(e.kind(), std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::NotFound) => Err(e),
        #[cfg(target_os = "linux")]
        Err(_) => Err(no_safe_move()),
        #[cfg(target_os = "macos")]
        Err(_) => {
            rename_over_placeholder(old, new)?;
            made_by("placeholder");
            Ok(())
        }
    }
}

/// Whether the name `new` still is the placeholder we made (`claim`, our open handle to it) and
/// nobody wrote to it: the same file by device and inode, itself (a link is not), and empty.
///
/// Guard: this is what keeps the rename, and the cleanup after a failed one, from touching
/// another program's file. An empty file under the name is not enough: a program that removed
/// our placeholder and made its own empty file has a file of its own there. While `claim` is
/// open its inode can't be given to another file, so the comparison can't be fooled by a reused
/// number.
#[cfg(target_os = "macos")]
fn claim_is_untouched(claim: &std::fs::File, new: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Ok(ours), Ok(named)) = (claim.metadata(), new.symlink_metadata()) else { return false };
    named.file_type().is_file() && named.len() == 0 && (ours.dev(), ours.ino()) == (named.dev(), named.ino())
}

/// Move `old` to `new` where neither a hard link nor a no-replace rename can be had, for a
/// caller that is not strict: claim the name `new` with an empty file of our own, then rename
/// `old` onto that file.
///
/// Guard: the claim. `create_new` makes the placeholder only when nothing has the name, a link
/// (also one that leads nowhere) included, in one step of the file system, so a name that is
/// taken, or taken by another program at this very moment, is answered `AlreadyExists` and that
/// program's file stays as it is. That is what a check followed by `std::fs::rename` can't give:
/// `rename` replaces whatever has the name. From the claim on, the only file `rename` is meant to
/// replace is our own empty one. Since `old` exists, the claim also fails when `new` is `old`
/// under another spelling the file system folds (letter case, Unicode form): the placeholder is
/// never the document itself.
///
/// What is left open: a program that does not ask whether the name is free, and removes or
/// replaces our placeholder with a file of its own, between our last look at the name
/// ([`claim_is_untouched`]) and the rename right after it, loses that file to the rename. These
/// file systems have no rename that names the file it expects to replace, so this can't be
/// closed, only kept to those two system calls; a program that creates its file only where
/// there is none (as this one does) never gets there, because the name is ours from the claim on.
#[cfg(target_os = "macos")]
fn rename_over_placeholder(old: &Path, new: &Path) -> std::io::Result<()> {
    let claim = std::fs::OpenOptions::new().write(true).create_new(true).open(new)?;
    rename_onto_claim(old, new, &claim)
}

/// The second half of [`rename_over_placeholder`]: rename `old` onto the name `new`, which
/// `claim` (kept open) claimed, if it still is that placeholder.
///
/// A rename that fails takes the placeholder away again, under the same condition, looked at
/// right before the removal: a failure leaves no stray name and does not delete a file another
/// program put there. (The file system removes by name only, so a file swapped in between that
/// look and the removal is not safe from it; that is the same pair of calls as above.)
#[cfg(target_os = "macos")]
fn rename_onto_claim(old: &Path, new: &Path, claim: &std::fs::File) -> std::io::Result<()> {
    if !claim_is_untouched(claim, new) {
        return Err(std::io::ErrorKind::AlreadyExists.into());
    }
    std::fs::rename(old, new).inspect_err(|_| remove_claim(claim, new))
}

/// Take the placeholder `claim` away again, if the name `new` still is it.
#[cfg(target_os = "macos")]
fn remove_claim(claim: &std::fs::File, new: &Path) {
    if claim_is_untouched(claim, new) {
        let _ = std::fs::remove_file(new);
    }
}

/// Why a move that has to stay inside a folder is refused on a system without a move that can
/// be kept there (Windows, and the Linux build used only for development).
#[cfg(not(target_os = "macos"))]
fn no_rooted_move() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::Unsupported, RenameFailure::NoRootedMove)
}

/// The move made below a folder, without following a link (macOS; see
/// [`Session::rename_file_in`]).
#[cfg(target_os = "macos")]
mod rooted {
    use rustix::fs::{AtFlags, Mode, OFlags, RenameFlags, openat, renameat, renameat_with, statat};
    use rustix::io::Errno;
    use std::io::{Error, ErrorKind, Result};
    use std::os::fd::OwnedFd;
    use std::path::{Component, Path};

    fn refused(what: &str) -> Error {
        Error::other(format!("the move can't be kept inside the allowed folder: {what}"))
    }

    fn open_dir(parent: &OwnedFd, name: &std::ffi::OsStr) -> Result<OwnedFd> {
        openat(parent, name, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty()).map_err(|e| match e {
            Errno::LOOP | Errno::NOTDIR => refused("a folder on the way is a link"),
            e => e.into(),
        })
    }

    /// `path` relative to `root`: as written, or else with its folder's links resolved (the file
    /// itself is never resolved). Names below `root` only; `..` and the like are refused.
    fn below(root: &Path, path: &Path) -> Result<std::path::PathBuf> {
        let rel = match path.strip_prefix(root) {
            Ok(rel) => rel.to_path_buf(),
            Err(_) => {
                let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return Err(refused("no folder")) };
                let dir = dir.canonicalize()?;
                dir.strip_prefix(root.canonicalize()?).map_err(|_| refused("the file is outside it"))?.join(name)
            }
        };
        if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
            return Err(refused("an odd name on the way"));
        }
        Ok(rel)
    }

    /// Same as [`super::move_no_replace`], with `old` and `new` (one folder, below `root`) reached
    /// from an open `root` by names opened without following links.
    pub(super) fn move_no_replace(root: &Path, old: &Path, new: &Path) -> Result<()> {
        let (old, new) = (below(root, old)?, below(root, new)?);
        let (Some(folder), Some(from), Some(to)) = (old.parent(), old.file_name(), new.file_name()) else { return Err(refused("no file name")) };
        if new.parent() != Some(folder) {
            return Err(refused("the new name is in another folder"));
        }
        let mut dir = openat(rustix::fs::CWD, root, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?;
        for part in folder.components() {
            dir = open_dir(&dir, part.as_os_str())?;
        }
        let kept = |e: Errno| -> Error { e.into() };
        // As in [`super::rename_exclusive`]: macOS answers `ENOTSUP` on FAT and exFAT.
        let unsupported = [Errno::INVAL, Errno::NOSYS, Errno::OPNOTSUPP, Errno::NOTSUP];
        match renameat_with(&dir, from, &dir, to, RenameFlags::NOREPLACE) {
            Ok(()) => Ok(()),
            Err(Errno::EXIST) => {
                // The same file under another letter case (case-insensitive folders) is renamed.
                let at = |n: &std::ffi::OsStr| statat(&dir, n, AtFlags::SYMLINK_NOFOLLOW);
                match (at(from), at(to)) {
                    // One name in all (`st_nlink`): a hard link to the file under the other
                    // case, in a folder that tells case apart, is a second entry, and renaming
                    // onto it would succeed without renaming anything.
                    (Ok(a), Ok(b))
                        if (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino)
                            && a.st_nlink <= 1
                            && from.to_string_lossy().to_lowercase() == to.to_string_lossy().to_lowercase() =>
                    {
                        renameat(&dir, from, &dir, to).map_err(kept)
                    }
                    _ => Err(ErrorKind::AlreadyExists.into()),
                }
            }
            // No no-replace rename here. A hard link and then the removal of the old name
            // would refuse a taken name too, but in two steps: a process that stops between them
            // leaves the file under both names. This move is only ever an automation caller's,
            // which promises atomic writes, so it is refused, as the unconfined strict move is.
            Err(e) if unsupported.contains(&e) => Err(super::no_safe_move()),
            Err(e) => Err(e.into()),
        }
    }
}

impl Session {
    /// Another open document than `id` whose file is the one at `path` ([`one_entry`]): opened a
    /// second time under the same path, through a link, or under another letter case where the
    /// folder ignores it. Each such document holds its own copy of the file and its own edits,
    /// and saves in place to the path it was opened from.
    /// Excludes unsaved handed-off drafts (`no_revert_base`) whose `path` is only a Save-As
    /// suggestion rather than an open file that saves in place.
    pub fn other_document_at(&self, id: DocId, path: &Path) -> Option<DocId> {
        self.docs
            .iter()
            .filter(|d| d.id != id && !d.editor.as_ref().is_some_and(|e| e.no_revert_base))
            .find(|d| d.path.as_deref().is_some_and(|p| one_entry(Path::new(p), path)))
            .map(|d| d.id)
    }

    /// Another open document than `id` that saves to the name `target`, which the file at
    /// `current` is about to get ([`names_one_place`]). Its file need not be there: one moved or
    /// deleted outside leaves the name free on disk and the document still saving to it.
    fn other_document_saving_to(&self, id: DocId, target: &Path, current: &Path) -> Option<DocId> {
        self.docs
            .iter()
            .filter(|d| d.id != id && !d.editor.as_ref().is_some_and(|e| e.no_revert_base))
            .find(|d| d.path.as_deref().is_some_and(|p| names_one_place(Path::new(p), target, current)))
            .map(|d| d.id)
    }

    /// Another open document than `id` that saves to `path`, a place this document is about to
    /// be written to under a name of its own choosing (Save As). The file need not exist, as in
    /// [`RenameError::TargetOpen`]; where the folder can't say whether it tells letter case
    /// apart (nothing is at `path` yet), names that differ in case alone count as one.
    pub fn other_document_saving_at(&self, id: DocId, path: &Path) -> Option<DocId> {
        self.other_document_saving_to(id, path, path)
    }

    /// Rename the file of document `id` to `typed` (see [`rename_target`]), in its own folder. The
    /// document must have a file and no unsaved changes, no other open document may have the
    /// same file ([`RenameError::OpenElsewhere`]) and none may save to the new name
    /// ([`RenameError::TargetOpen`]). Returns the new path; the document keeps its undo history,
    /// only its name and path change. Whenever this returns an error the file has the name it
    /// had and the document its name and path.
    ///
    /// This is the app's own rename. It never replaces a file it can see, and on a file system
    /// without a no-replace rename (FAT and exFAT on macOS) it goes on rather than refuse: with
    /// a hard link and the removal of the old name, or over a name it claimed first
    /// ([`without_exclusive_rename`]).
    pub fn rename_file(&mut self, id: DocId, typed: &str) -> Result<String, RenameError> {
        self.rename_with(id, typed, None, false)
    }

    /// [`rename_file`](Self::rename_file) for an automation caller, which promises never to
    /// replace a file and to write atomically: the move is made only by the system's no-replace
    /// rename, one step of the file system that leaves the file under exactly one name whenever
    /// the process stops, and refused on a file system that has no such step.
    ///
    /// With the write folder `root` the caller is confined to, on macOS the move itself
    /// is made below that folder, with no link followed on the way (the folder is opened, each
    /// name down to the file's folder is opened with `O_NOFOLLOW`, and the file is renamed with
    /// `renameat` there), so a folder swapped for a link between the caller's check and the move
    /// can't carry the file out of `root`. Where that can't be done the rename is refused rather
    /// than made unconfined.
    ///
    /// Windows has no such move behind a safe function (its folders are opened by path, and
    /// `MoveFileExW` takes two paths), so with a `root` every rename is refused there
    /// ([`no_rooted_move`]), and on any other system, the Linux build used only for development
    /// included. Without one the move is the same everywhere.
    pub fn rename_file_in(&mut self, id: DocId, typed: &str, root: Option<&Path>) -> Result<String, RenameError> {
        self.rename_with(id, typed, root, true)
    }

    /// What is known to stand in the way of renaming document `id`'s file to `typed` before
    /// anything is written: the document has no file, the name can't be one or is taken
    /// ([`rename_target`]), the same file is open as another document
    /// ([`RenameError::OpenElsewhere`]), or another open document saves to the new name
    /// ([`RenameError::TargetOpen`]). `Ok(None)` when the name is the one the file has, else the
    /// path the file would move to.
    ///
    /// Unsaved changes are not looked at: this is what a caller asks before it saves them for the
    /// rename (the app's Save and Rename), so that a rename that is going to be refused saves
    /// nothing. [`rename_file`](Self::rename_file) asks the same again before the move. What only
    /// the move can tell (the folder can't be written, the file is in use, a file appeared under
    /// the name meanwhile) is not known here.
    pub fn rename_check(&self, id: DocId, typed: &str) -> Result<Option<PathBuf>, RenameError> {
        let doc = self.get(id).ok_or(RenameError::Failed(RenameFailure::Closed))?;
        let current = PathBuf::from(doc.path.clone().ok_or(RenameError::NoFile)?);
        let Some(target) = rename_target(&current, typed)? else { return Ok(None) };
        // Guard: a second document opened from the same file keeps the old path, and its next
        // save in place would write the old name again, next to the renamed file, each with one
        // document's edits. Its path is not moved along instead: what it holds is its own copy
        // of the file, and whoever shows it (the viewer's watch of the file on disk) knows it by
        // the path it was opened from. So the rename is refused until the other one is closed.
        if let Some(other) = self.other_document_at(id, &current) {
            return Err(RenameError::OpenElsewhere(other));
        }
        // Guard: a name that is free on disk may still be where another open document saves to
        // (its file was moved or deleted outside). Renamed to it, both documents would save in
        // place to one file, each replacing the other's version.
        if let Some(other) = self.other_document_saving_to(id, &target, &current) {
            return Err(RenameError::TargetOpen(other));
        }
        Ok(Some(target))
    }

    fn rename_with(&mut self, id: DocId, typed: &str, root: Option<&Path>, strict: bool) -> Result<String, RenameError> {
        let doc = self.get(id).ok_or(RenameError::Failed(RenameFailure::Closed))?;
        let current = PathBuf::from(doc.path.clone().ok_or(RenameError::NoFile)?);
        if doc.dirty {
            return Err(RenameError::Unsaved);
        }
        let Some(target) = self.rename_check(id, typed)? else {
            return Ok(current.to_string_lossy().into_owned());
        };
        // Whether the file itself is marked read-only is not checked: renaming needs write access
        // to the folder, not to the file, and the system says so when it refuses.
        // `rename_target` checked that the name is free, but a file may appear under it before the
        // move (a sync client, another program): `move_no_replace` refuses to replace it.
        let step = |from: &Path, to: &Path| -> std::io::Result<()> {
            if let Some(_root) = root {
                #[cfg(target_os = "macos")]
                return rooted::move_no_replace(_root, from, to);
                #[cfg(not(target_os = "macos"))]
                return Err(no_rooted_move());
            }
            move_no_replace(from, to, strict)
        };
        step(&current, &target).map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => {
                RenameError::Exists(target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
            }
            _ => RenameError::Failed(e.into()),
        })?;
        // Guard: the same question as before the move, asked of the system now that the name
        // exists. A folder may take two spellings as one by a rule not known here (the Unicode
        // form of a letter on APFS), and then the path of another open document leads to the
        // renamed file. The file is moved back and the rename refused. Should the way back be
        // refused (the old name was taken in this very moment), the file stays under the new
        // name and the document follows it, which is the lesser harm: a document at a path
        // where its file is not would be saved over whatever has that name by then.
        if let Some(other) = self.other_document_at(id, &target)
            && step(&target, &current).is_ok()
        {
            return Err(RenameError::TargetOpen(other));
        }
        let path = target.to_string_lossy().into_owned();
        if let Ok(doc) = self.doc_mut(id) {
            doc.name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.clone());
            doc.path = Some(path.clone());
        }
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(typed: &str) -> Result<String, RenameError> {
        // This helper checks the file-name component; a parent would also spend Windows' path budget.
        new_file_name(Path::new("report.pdf"), typed)
    }

    /// What refuses a rename is known while the document still has unsaved changes, and asking
    /// writes and moves nothing: the question a caller puts before it saves for the rename. The
    /// only way to learn it was the rename itself, which says no more than "unsaved" until the
    /// changes are written.
    #[test]
    fn what_refuses_a_rename_is_known_before_the_changes_are_saved() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-rename-check-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (file, gone) = (dir.join("first.pdf"), dir.join("gone.pdf"));
        let mut session = Session::new();
        let bytes = session.create_blank(200.0, 300.0, 1).unwrap();
        std::fs::write(&file, bytes.as_ref()).unwrap();
        std::fs::write(dir.join("taken.pdf"), b"another file").unwrap();
        let open = |session: &mut Session, path: &Path| {
            let path = path.to_string_lossy().into_owned();
            session.open(path.clone(), Some(path), bytes.clone(), None).unwrap()
        };
        let id = open(&mut session, &file);
        let other = open(&mut session, &gone);
        session.apply(id, crate::Edit::SetInfo { key: "Title".into(), value: "Unsaved".into() }).unwrap();
        assert!(session.get(id).unwrap().dirty);
        assert_eq!(session.rename_file(id, "gone"), Err(RenameError::Unsaved), "the rename itself says only this");
        assert_eq!(session.rename_check(id, "gone"), Err(RenameError::TargetOpen(other)));
        assert_eq!(session.rename_check(id, "taken"), Err(RenameError::Exists("taken.pdf".into())));
        assert_eq!(session.rename_check(id, ""), Err(RenameError::Empty));
        assert!(matches!(session.rename_check(id, "a:b"), Err(RenameError::Invalid(_))));
        assert_eq!(session.rename_check(id, "first"), Ok(None), "the name it has");
        assert_eq!(session.rename_check(id, "second"), Ok(Some(dir.join("second.pdf"))));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&file, dir.join("link.pdf")).unwrap();
            let twice = open(&mut session, &dir.join("link.pdf"));
            assert_eq!(session.rename_check(id, "second"), Err(RenameError::OpenElsewhere(twice)));
            session.close(twice);
        }
        let blank = session.create_blank(200.0, 300.0, 1).unwrap();
        let unfiled = session.open("new.pdf", None, blank, None).unwrap();
        assert_eq!(session.rename_check(unfiled, "second"), Err(RenameError::NoFile));
        session.close(unfiled);
        assert!(matches!(session.rename_check(unfiled, "second"), Err(RenameError::Failed(_))), "a document that is closed");
        // Nothing was written or moved, and the document is as it was.
        assert!(session.get(id).unwrap().dirty);
        assert_eq!(std::fs::read(&file).unwrap(), bytes.as_ref().clone());
        assert!(!gone.exists() && !dir.join("second.pdf").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A name ending in a dot or a space has no extension to add back: added, `notes.` made
    /// `new.` of `new`, a name the same rules refuse, and `report.pdf ` made `new.pdf `.
    #[test]
    fn an_extension_that_cannot_end_a_name_is_not_added_back() {
        assert_eq!(new_file_name(Path::new("notes."), "new").unwrap(), "new");
        assert_eq!(new_file_name(Path::new("report.pdf "), "new").unwrap(), "new");
        assert_eq!(new_file_name(Path::new("report.pdf "), "new.pdf").unwrap(), "new.pdf");
        assert_eq!(kept_extension(Path::new("report.pdf.pdf")).as_deref(), Some("pdf"));
        assert_eq!(kept_extension(Path::new("REPORT.PDF")).as_deref(), Some("PDF"));
        assert_eq!(kept_extension(Path::new("noext")), None);
        assert_eq!(kept_extension(Path::new(".hidden")), None);
        // The full name, as typed: one extension less is what was asked for.
        assert_eq!(new_file_name(Path::new("report.pdf.pdf"), "report.pdf").unwrap(), "report.pdf");
        assert_eq!(new_file_name(Path::new("report.pdf.pdf"), "report").unwrap(), "report.pdf");
    }

    #[test]
    fn the_extension_comes_back_when_left_out() {
        assert_eq!(name("Budget 2026"), Ok("Budget 2026.pdf".into()));
        assert_eq!(name("Budget.PDF"), Ok("Budget.PDF".into()));
        assert_eq!(name("  spaced  "), Ok("spaced.pdf".into()), "surrounding spaces are trimmed");
        assert_eq!(name("notes.txt"), Ok("notes.txt.pdf".into()), "another extension is part of the name");
        assert_eq!(name("年度 report"), Ok("年度 report.pdf".into()));
    }

    #[test]
    fn names_windows_or_other_systems_refuse_are_refused() {
        assert_eq!(name(""), Err(RenameError::Empty));
        assert_eq!(name("   "), Err(RenameError::Empty));
        for bad in ["a/b", "a\\b", "a:b", "a*b", "a?b", "a\"b", "a<b", "a>b", "a|b", "tab\there"] {
            assert!(matches!(name(bad), Err(RenameError::Invalid(_))), "{bad:?}");
        }
        for device in ["CON", "con", "Nul", "COM1", "lpt9", "aux.notes", "PRN "] {
            assert!(matches!(name(device), Err(RenameError::Invalid(_))), "{device:?}");
        }
        assert!(name("CONSOLE").is_ok(), "only the exact device names are reserved");
        assert!(matches!(name("trailing."), Err(RenameError::Invalid(_))));
        // A trailing space goes with the trim, which leaves the dot at the end to be refused.
        assert!(matches!(name("a. "), Err(RenameError::Invalid(_))));
        assert!(matches!(name("report.pdf."), Err(RenameError::Invalid(_))));
        assert!(matches!(name(&"x".repeat(252)), Err(RenameError::Invalid(_))), "252 + .pdf is over 255");
        assert!(name(&"x".repeat(251)).is_ok());
    }

    #[test]
    fn renaming_moves_the_file_and_refuses_what_it_must() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-rename-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("first.pdf");
        let mut session = Session::new();
        let bytes = session.create_blank(200.0, 300.0, 1).unwrap();
        std::fs::write(&file, bytes.as_ref()).unwrap();
        let id = session.open(file.to_string_lossy().into_owned(), Some(file.to_string_lossy().into_owned()), bytes.clone(), None).unwrap();
        std::fs::write(dir.join("taken.pdf"), b"other").unwrap();

        assert_eq!(session.rename_file(id, "taken"), Err(RenameError::Exists("taken.pdf".into())));
        assert_eq!(session.rename_file(id, "first"), Ok(file.to_string_lossy().into_owned()), "the same name changes nothing");

        let renamed = session.rename_file(id, "second").unwrap();
        assert!(!file.exists() && Path::new(&renamed).exists());
        let doc = session.get(id).unwrap();
        assert_eq!(doc.name, "second.pdf");
        assert_eq!(doc.path.as_deref(), Some(renamed.as_str()));

        // A case-only rename is the same file where the file system ignores case.
        let cased = session.rename_file(id, "Second").unwrap();
        assert!(Path::new(&cased).exists());
        assert_eq!(session.get(id).unwrap().name, "Second.pdf");

        // A read-only file in a writable folder renames, as it does in the file manager.
        let mut perms = std::fs::metadata(&cased).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&cased, perms.clone()).unwrap();
        let third = session.rename_file(id, "third");
        let moved = third.clone().unwrap_or_else(|_| cased.clone());
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&moved, perms).unwrap();
        assert!(third.is_ok(), "{third:?}");
        session.rename_file(id, "second").unwrap();

        session.doc_mut(id).unwrap().dirty = true;
        assert_eq!(session.rename_file(id, "third"), Err(RenameError::Unsaved));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_appears_under_the_new_name_is_never_replaced() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-rename-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (old, new) = (dir.join("old.pdf"), dir.join("new.pdf"));
        std::fs::write(&old, b"mine").unwrap();
        // Created after rename_target's check, before the move.
        std::fs::write(&new, b"theirs").unwrap();
        let err = move_no_replace(&old, &new, false).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&new).unwrap(), b"theirs", "the other file is untouched");
        assert_eq!(std::fs::read(&old).unwrap(), b"mine", "and nothing was moved");
        std::fs::remove_file(&new).unwrap();
        move_no_replace(&old, &new, false).unwrap();
        assert!(!old.exists(), "the old name is gone");
        assert_eq!(std::fs::read(&new).unwrap(), b"mine");
        assert_eq!(names_in(&dir), ["new.pdf"], "one name is left");
        // The same file under another letter case is renamed, not refused.
        move_no_replace(&new, &dir.join("NEW.pdf"), false).unwrap();
        assert_eq!(std::fs::read(dir.join("NEW.pdf")).unwrap(), b"mine");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn more_device_names_and_a_path_too_long_are_refused() {
        for device in ["COM0", "lpt0", "COM\u{b9}", "com\u{b2}.txt", "LPT\u{b3}"] {
            assert!(matches!(name(device), Err(RenameError::Invalid(_))), "{device:?}");
        }
        assert!(name("COM10").is_ok());
        if let Some(limit) = MAX_PATH_LEN {
            let folder = Path::new(if cfg!(windows) { "C:\\docs" } else { "/docs" });
            let mut dir = folder.to_path_buf();
            while path_len(&dir) < limit - 60 {
                dir.push("d".repeat(50));
            }
            let current = dir.join("report.pdf");
            assert!(new_file_name(&current, "short").is_ok());
            let long = "x".repeat(limit - path_len(&dir) - ".pdf".len());
            assert!(matches!(new_file_name(&current, &long), Err(RenameError::Invalid(_))), "one past the limit");
            assert!(new_file_name(&current, &long[1..]).is_ok(), "exactly at the limit");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_the_document_is_not_a_free_name() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-rename-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (file, link) = (dir.join("first.pdf"), dir.join("alias.pdf"));
        let mut session = Session::new();
        let bytes = session.create_blank(200.0, 300.0, 1).unwrap();
        std::fs::write(&file, bytes.as_ref()).unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let is_link = |p: &Path| p.symlink_metadata().unwrap().file_type().is_symlink();
        let id = session.open(file.to_string_lossy().into_owned(), Some(file.to_string_lossy().into_owned()), bytes.clone(), None).unwrap();

        // The link has the new name: the name is taken, though it leads to the document itself.
        assert_eq!(rename_target(&file, "alias"), Err(RenameError::Exists("alias.pdf".into())));
        assert_eq!(session.rename_file(id, "alias"), Err(RenameError::Exists("alias.pdf".into())));
        // And when the link appears after that check, the move refuses it.
        assert_eq!(move_no_replace(&file, &link, false).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        assert!(is_link(&link) && !is_link(&file), "both names are what they were");
        assert_eq!(&std::fs::read(&file).unwrap(), &*bytes);
        assert_eq!(session.get(id).unwrap().path.as_deref(), file.to_str());

        // The other way round, a document opened through a link is not moved onto its own file.
        assert_eq!(rename_target(&link, "first"), Err(RenameError::Exists("first.pdf".into())));
        assert_eq!(move_no_replace(&link, &file, false).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        assert!(is_link(&link) && !is_link(&file));
        assert_eq!(&std::fs::read(&file).unwrap(), &*bytes);

        // A link that leads nowhere has its name too.
        let dangling = dir.join("gone.pdf");
        std::os::unix::fs::symlink(dir.join("missing.pdf"), &dangling).unwrap();
        assert_eq!(rename_target(&file, "gone"), Err(RenameError::Exists("gone.pdf".into())));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A hard link to the document is the same file under a second name: that name is taken.
    /// Renaming one name of a file onto another of the same file succeeds and changes nothing, so
    /// the document would be reported under a name it never got.
    #[cfg(unix)]
    #[test]
    fn a_hard_link_to_the_document_is_not_a_free_name() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-rename-hardlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (file, link) = (dir.join("first.pdf"), dir.join("alias.pdf"));
        let mut session = Session::new();
        let bytes = session.create_blank(200.0, 300.0, 1).unwrap();
        std::fs::write(&file, bytes.as_ref()).unwrap();
        // Not every file system has hard links (FAT, exFAT): where none can be made there is
        // none to refuse.
        if std::fs::hard_link(&file, &link).is_err() {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let id = session.open(file.to_string_lossy().into_owned(), Some(file.to_string_lossy().into_owned()), bytes.clone(), None).unwrap();

        assert_eq!(rename_target(&file, "alias"), Err(RenameError::Exists("alias.pdf".into())));
        assert_eq!(session.rename_file(id, "alias"), Err(RenameError::Exists("alias.pdf".into())));
        assert_eq!(session.get(id).unwrap().path.as_deref(), file.to_str(), "the document is where it was");
        // And when the link appears after that check, the move refuses it.
        assert_eq!(move_no_replace(&file, &link, false).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(names_in(&dir), ["alias.pdf", "first.pdf"], "both names are still there");

        // With the link next to it, the document still takes another letter case of its own
        // name (one entry where the folder folds case, a free name where it doesn't).
        let cased = session.rename_file(id, "First").unwrap();
        assert_eq!(names_in(&dir), ["First.pdf", "alias.pdf"]);
        assert_eq!(session.get(id).unwrap().path.as_deref(), Some(cased.as_str()));
        assert_eq!(&std::fs::read(&link).unwrap(), &*bytes, "the link is untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Where hard links can't be made the move is the system's no-replace rename: it refuses a
    /// taken name by itself, with no check before it that a file could slip in after.
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[test]
    fn the_move_without_hard_links_refuses_a_taken_name_itself() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-rename-exclusive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (old, new) = (dir.join("old.pdf"), dir.join("new.pdf"));
        std::fs::write(&old, b"mine").unwrap();
        std::fs::write(&new, b"theirs").unwrap();
        let err = rename_exclusive(&old, &new, true).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists, "{err}");
        assert_eq!(std::fs::read(&new).unwrap(), b"theirs", "the other file is untouched");
        assert_eq!(std::fs::read(&old).unwrap(), b"mine", "and nothing was moved");
        std::fs::remove_file(&new).unwrap();
        // A link under the new name is taken as well, wherever it leads.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("missing.pdf"), &new).unwrap();
            assert_eq!(rename_exclusive(&old, &new, true).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
            std::fs::remove_file(&new).unwrap();
        }
        if let Err(e) = rename_exclusive(&old, &new, true) {
            // The tests run on a drive without such a step (FAT, exFAT): a strict move is
            // refused with nothing claimed, and the app's own goes ahead.
            assert_eq!(e.kind(), std::io::ErrorKind::Unsupported, "{e}");
            assert!(new.symlink_metadata().is_err() && old.exists());
            rename_exclusive(&old, &new, false).unwrap();
        }
        assert!(!old.exists());
        assert_eq!(std::fs::read(&new).unwrap(), b"mine");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A move that is refused where neither a no-replace rename nor a hard link can be had (a
    /// strict caller's) says what to do instead.
    #[cfg(not(windows))]
    #[test]
    fn a_move_that_cannot_be_made_safely_says_what_to_do() {
        let err = no_safe_move();
        assert_eq!(err.kind(), std::io::ErrorKind::Unsupported);
        assert!(err.to_string().contains("without the risk of replacing") && err.to_string().contains("file manager"), "{err}");
    }

    /// The steps the moves on this thread were made by since the last call.
    fn steps() -> Vec<&'static str> {
        STEPS.with_borrow_mut(std::mem::take)
    }

    /// The move is the system's own no-replace rename wherever the file system has it, also
    /// where a hard link could be made: one step, so the file never has both names, whenever the
    /// process stops. A hard link and the removal of the old name are two, and only the app's
    /// own rename falls back to them, where there is no such step; a strict (automation) move is
    /// refused there, with nothing moved.
    #[test]
    fn the_move_is_one_step_of_the_file_system_where_it_has_one() {
        let dir = placeholder_dir("one-step");
        let (old, new) = (dir.join("old.pdf"), dir.join("new.pdf"));
        std::fs::write(&old, b"mine").unwrap();
        steps();
        move_no_replace(&old, &new, false).unwrap();
        let made_by = steps();
        assert_eq!(names_in(&dir), ["new.pdf"]);
        // Windows, Linux and macOS have the step on their own file systems; the tests may also
        // run on a drive without it (FAT or exFAT on macOS).
        let has_step = made_by == ["exclusive"];
        assert!(has_step || made_by == ["link"] || made_by == ["placeholder"], "{made_by:?}");
        match move_no_replace(&new, &old, true) {
            Ok(()) => {
                assert!(has_step, "a strict move was made in more than one step: {made_by:?}");
                assert_eq!((steps(), names_in(&dir)), (vec!["exclusive"], vec!["old.pdf".to_string()]));
            }
            Err(e) => {
                assert!(!has_step, "{e}");
                assert_eq!((e.kind(), names_in(&dir)), (std::io::ErrorKind::Unsupported, vec!["new.pdf".to_string()]));
            }
        }
        // A file system that has hard links has the step as well (APFS, ext4, NTFS), and the
        // step is the one taken there, not the link.
        if std::fs::hard_link(&old, &new).is_ok() || std::fs::hard_link(&new, &old).is_ok() {
            assert!(has_step, "the move was made by {made_by:?}, not by the system's no-replace rename");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The app's own move where there is no no-replace rename: a hard link and the removal of
    /// the old name where links can be made, a claimed name where they can't (macOS; the Linux
    /// build refuses there); either way a taken name is refused and one name is left.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_move_without_a_no_replace_rename_links_or_claims() {
        let dir = placeholder_dir("fallback");
        let (old, new) = (dir.join("old.pdf"), dir.join("new.pdf"));
        std::fs::write(&old, b"mine").unwrap();
        std::fs::write(&new, b"theirs").unwrap();
        steps();
        let err = without_exclusive_rename(&old, &new, false).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists, "{err}");
        assert_eq!((std::fs::read(&old).unwrap(), std::fs::read(&new).unwrap()), (b"mine".to_vec(), b"theirs".to_vec()));
        assert!(steps().is_empty());
        std::fs::remove_file(&new).unwrap();
        let links = std::fs::hard_link(&old, dir.join("probe.pdf")).is_ok();
        let _ = std::fs::remove_file(dir.join("probe.pdf"));
        let moved = without_exclusive_rename(&old, &new, false);
        if cfg!(target_os = "linux") && !links {
            assert_eq!(moved.unwrap_err().kind(), std::io::ErrorKind::Unsupported);
            assert_eq!(names_in(&dir), ["old.pdf"]);
        } else {
            moved.unwrap();
            assert_eq!(steps(), [if links { "link" } else { "placeholder" }]);
            assert_eq!(names_in(&dir), ["new.pdf"]);
            assert_eq!(std::fs::read(&new).unwrap(), b"mine");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Where no hard link can be made, the Linux build refuses the app's own move too, with
    /// nothing moved and no placeholder made. A folder stands in for a file without a link:
    /// Linux makes no hard link to a folder.
    #[cfg(target_os = "linux")]
    #[test]
    fn without_a_link_the_linux_build_refuses_the_dialog_move() {
        let dir = placeholder_dir("no-link");
        let (old, new) = (dir.join("old"), dir.join("new.pdf"));
        std::fs::create_dir(&old).unwrap();
        steps();
        let err = without_exclusive_rename(&old, &new, false).unwrap_err();
        assert_eq!(RenameFailure::from(err), RenameFailure::NoSafeMove);
        assert_eq!((names_in(&dir), steps()), (vec!["old".to_string()], vec![]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The names in `dir`, sorted, without the `._name` companions macOS writes next to a file
    /// on drives that keep no extended attributes (FAT, exFAT).
    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.retain(|n| !n.starts_with("._"));
        names.sort();
        names
    }

    fn placeholder_dir(what: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pdfcraft-rename-placeholder-{what}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The move for drives with neither hard links nor a no-replace rename, for a caller that
    /// is not strict: a free name is taken, and exactly one name is left.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_move_over_a_placeholder_takes_a_free_name() {
        let dir = placeholder_dir("free");
        let (old, new) = (dir.join("old.pdf"), dir.join("new.pdf"));
        std::fs::write(&old, b"mine").unwrap();
        rename_over_placeholder(&old, &new).unwrap();
        assert!(!old.exists(), "the old name is gone");
        assert_eq!(std::fs::read(&new).unwrap(), b"mine");
        assert_eq!(names_in(&dir), ["new.pdf"], "one name is left");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_move_over_a_placeholder_refuses_a_taken_name() {
        let dir = placeholder_dir("taken");
        let (old, new) = (dir.join("old.pdf"), dir.join("new.pdf"));
        std::fs::write(&old, b"mine").unwrap();
        // Another program's file, also an empty one: it is theirs, not our placeholder.
        for theirs in [&b"theirs"[..], b""] {
            std::fs::write(&new, theirs).unwrap();
            let err = rename_over_placeholder(&old, &new).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists, "{err}");
            assert_eq!(std::fs::read(&new).unwrap(), theirs, "the other file is untouched");
            assert_eq!(std::fs::read(&old).unwrap(), b"mine", "and nothing was moved");
        }
        // A folder has its name too, and so has a link, wherever it leads.
        std::fs::remove_file(&new).unwrap();
        std::fs::create_dir(&new).unwrap();
        assert_eq!(rename_over_placeholder(&old, &new).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        assert!(new.is_dir() && old.exists());
        #[cfg(unix)]
        {
            std::fs::remove_dir(&new).unwrap();
            // Not every file system has links (FAT): where one can't be made there is none to refuse.
            if std::os::unix::fs::symlink(dir.join("missing.pdf"), &new).is_ok() {
                assert_eq!(rename_over_placeholder(&old, &new).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
                assert!(new.symlink_metadata().unwrap().file_type().is_symlink() && old.exists());
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_failed_move_over_a_placeholder_leaves_no_name_behind() {
        let dir = placeholder_dir("failed");
        // The document is gone (moved away by another program): the name is claimed, the rename
        // fails, and the claim is taken away again.
        let (old, new) = (dir.join("old.pdf"), dir.join("new.pdf"));
        let err = rename_over_placeholder(&old, &new).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound, "{err}");
        assert!(new.symlink_metadata().is_err(), "the placeholder is removed");
        assert!(names_in(&dir).is_empty());
        // The same through the whole move: a folder can't be hard linked, and can't be renamed
        // onto a file either.
        std::fs::create_dir(&old).unwrap();
        assert!(rename_over_placeholder(&old, &new).is_err());
        assert!(old.is_dir() && new.symlink_metadata().is_err(), "the placeholder is removed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A caller that promises never to replace a file (automation) is refused on a drive with
    /// neither hard links nor a no-replace rename, and nothing is claimed or moved; the app's
    /// own rename goes ahead there.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_strict_move_is_refused_where_no_step_refuses_a_taken_name() {
        let dir = placeholder_dir("strict");
        let (old, new) = (dir.join("old.pdf"), dir.join("new.pdf"));
        std::fs::write(&old, b"mine").unwrap();
        let err = without_exclusive_rename(&old, &new, true).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Unsupported, "{err}");
        assert_eq!(names_in(&dir), ["old.pdf"], "no placeholder, nothing moved");
        without_exclusive_rename(&old, &new, false).unwrap();
        assert_eq!(names_in(&dir), ["new.pdf"]);
        // Where the file system has a step that refuses a taken name, strict moves as well;
        // where it has none (the tests run on FAT or exFAT), the whole move is refused.
        match move_no_replace(&new, &old, true) {
            Ok(()) => assert_eq!(names_in(&dir), ["old.pdf"]),
            Err(e) => assert_eq!((e.kind(), names_in(&dir)), (std::io::ErrorKind::Unsupported, vec!["new.pdf".to_string()])),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The device and inode of the entry `path` itself.
    #[cfg(target_os = "macos")]
    fn entry_id(path: &Path) -> (u64, u64) {
        use std::os::unix::fs::MetadataExt;
        let meta = path.symlink_metadata().unwrap();
        (meta.dev(), meta.ino())
    }

    /// Another program takes our placeholder away and puts its own file under the name, an
    /// empty one too, before we rename: the name is theirs, and their file is not replaced.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_file_swapped_in_for_the_placeholder_is_not_replaced() {
        let dir = placeholder_dir("swapped");
        let (old, new) = (dir.join("old.pdf"), dir.join("new.pdf"));
        std::fs::write(&old, b"mine").unwrap();
        let claim = std::fs::OpenOptions::new().write(true).create_new(true).open(&new).unwrap();
        std::fs::remove_file(&new).unwrap();
        std::fs::write(&new, b"").unwrap();
        let theirs = entry_id(&new);
        let err = rename_onto_claim(&old, &new, &claim).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists, "{err}");
        assert_eq!(entry_id(&new), theirs, "their file still has the name");
        assert_eq!(std::fs::read(&new).unwrap(), b"");
        assert_eq!(std::fs::read(&old).unwrap(), b"mine", "and nothing was moved");
        // Written into through the name, the placeholder is theirs as well.
        let (old, new) = (dir.join("old.pdf"), dir.join("other.pdf"));
        let claim = std::fs::OpenOptions::new().write(true).create_new(true).open(&new).unwrap();
        std::fs::write(&new, b"theirs").unwrap();
        assert_eq!(rename_onto_claim(&old, &new, &claim).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&new).unwrap(), b"theirs");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A rename that failed takes our placeholder away again, and only ours: an empty file
    /// another program put in its place meanwhile is theirs and stays.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_cleanup_after_a_failed_move_removes_only_our_placeholder() {
        let dir = placeholder_dir("cleanup");
        let new = dir.join("new.pdf");
        let claim = std::fs::OpenOptions::new().write(true).create_new(true).open(&new).unwrap();
        std::fs::remove_file(&new).unwrap();
        std::fs::write(&new, b"").unwrap();
        let theirs = entry_id(&new);
        remove_claim(&claim, &new);
        assert_eq!(entry_id(&new), theirs, "their file is still there");
        // Ours goes.
        let ours = dir.join("ours.pdf");
        let claim = std::fs::OpenOptions::new().write(true).create_new(true).open(&ours).unwrap();
        remove_claim(&claim, &ours);
        assert_eq!(names_in(&dir), ["new.pdf"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Another letter case of the document's own name is never claimed with a placeholder: the
    /// whole move sees one file and renames it, and the claim alone finds the name taken.
    #[test]
    fn a_case_only_move_makes_no_placeholder() {
        let dir = placeholder_dir("case");
        let (old, new) = (dir.join("report.pdf"), dir.join("Report.pdf"));
        std::fs::write(&old, b"mine").unwrap();
        // Where case is told apart the two names are two files, and this is an ordinary move.
        #[cfg(target_os = "macos")]
        if new.exists() {
            let err = rename_over_placeholder(&old, &new).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists, "{err}");
            assert_eq!(std::fs::read(&old).unwrap(), b"mine", "the document is not emptied");
        }
        move_no_replace(&old, &new, false).unwrap();
        assert_eq!(names_in(&dir), ["Report.pdf"], "one name, in the new case");
        assert_eq!(std::fs::read(&new).unwrap(), b"mine");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One file opened twice is two documents, each saving in place to the path it was opened
    /// from: renaming through one moved the file and left the other at the old name, which its
    /// next save brought back, the file under two names with different contents. The rename is
    /// refused while the other is open, however its path is spelled, and goes through after.
    #[test]
    fn a_file_open_twice_is_not_renamed_from_under_the_other_document() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-rename-twice-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let file = dir.join("first.pdf");
        let mut session = Session::new();
        let bytes = session.create_blank(200.0, 300.0, 1).unwrap();
        std::fs::write(&file, bytes.as_ref()).unwrap();
        std::fs::write(dir.join("other.pdf"), bytes.as_ref()).unwrap();
        let open = |session: &mut Session, path: &Path| {
            let path = path.to_string_lossy().into_owned();
            session.open(path.clone(), Some(path), bytes.clone(), None).unwrap()
        };
        let id = open(&mut session, &file);
        let unrelated = open(&mut session, &dir.join("other.pdf"));
        assert_eq!(session.other_document_at(id, &file), None, "another file is no second handle");
        assert_eq!(session.rename_file(id, "first"), Ok(file.to_string_lossy().into_owned()), "the same name changes nothing");
        // The same path, the path spelled another way, a link to the file, and (where the
        // folder ignores it) another letter case.
        let mut spellings = vec![file.clone(), dir.join("sub").join("..").join("first.pdf")];
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&file, dir.join("link.pdf")).unwrap();
            spellings.push(dir.join("link.pdf"));
        }
        if dir.join("FIRST.PDF").exists() {
            spellings.push(dir.join("FIRST.PDF"));
        }
        for spelled in &spellings {
            let second = open(&mut session, spelled);
            assert_eq!(session.rename_file(id, "second"), Err(RenameError::OpenElsewhere(second)), "{}", spelled.display());
            assert_eq!(session.rename_file_in(id, "second", None), Err(RenameError::OpenElsewhere(second)), "{}", spelled.display());
            assert!(session.rename_file(id, "second").unwrap_err().to_string().contains(&format!("document {}", second.0)));
            assert!(file.exists() && !dir.join("second.pdf").exists(), "nothing moved: {}", spelled.display());
            assert_eq!(session.get(id).unwrap().path.as_deref(), Some(file.to_string_lossy().as_ref()));
            // Nor from the other side.
            if session.get(second).unwrap().path.as_deref() != Some(dir.join("link.pdf").to_string_lossy().as_ref()) {
                assert_eq!(session.rename_file(second, "second"), Err(RenameError::OpenElsewhere(id)), "{}", spelled.display());
            }
            session.close(second);
        }
        // A hard link is another name of the file, which a rename of this one leaves alone.
        std::fs::hard_link(&file, dir.join("hard.pdf")).unwrap();
        let linked = open(&mut session, &dir.join("hard.pdf"));
        assert_eq!(session.other_document_at(id, &file), None);
        // With the second document closed the rename goes through.
        let renamed = session.rename_file(id, "second").unwrap();
        assert!(!file.exists() && Path::new(&renamed).exists() && dir.join("hard.pdf").exists());
        assert_eq!(session.get(id).unwrap().name, "second.pdf");
        let _ = (unrelated, linked);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A document whose file was moved or deleted outside still saves in place to its path. The
    /// name looks free on disk, and a second document renamed to it would save to the same file:
    /// each save replaced the other document's version. Refused, however the other document's
    /// path is spelled, and allowed once that document is closed.
    #[test]
    fn a_name_another_open_document_saves_to_is_not_free() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-rename-owned-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let (file, gone) = (dir.join("first.pdf"), dir.join("gone.pdf"));
        let mut session = Session::new();
        let bytes = session.create_blank(200.0, 300.0, 1).unwrap();
        std::fs::write(&file, bytes.as_ref()).unwrap();
        let open = |session: &mut Session, path: &Path| {
            let path = path.to_string_lossy().into_owned();
            session.open(path.clone(), Some(path), bytes.clone(), None).unwrap()
        };
        let id = open(&mut session, &file);
        let folds_case = {
            std::fs::write(dir.join("probe"), b"").unwrap();
            let folds = dir.join("PROBE").exists();
            std::fs::remove_file(dir.join("probe")).unwrap();
            folds
        };
        assert_eq!(folder_ignores_case(&file), folds_case, "the folder is asked, not assumed");
        // The other document's path: as the name is typed, through `..`, through a link to the
        // folder, and in another letter case where the folder ignores it.
        let mut spellings = vec![gone.clone(), dir.join("sub").join("..").join("gone.pdf")];
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&dir, dir.join("sub").join("up")).unwrap();
            spellings.push(dir.join("sub").join("up").join("gone.pdf"));
        }
        if folds_case {
            spellings.push(dir.join("GONE.PDF"));
        }
        for spelled in &spellings {
            let other = open(&mut session, spelled);
            assert!(!gone.exists(), "the other document's file is not on disk");
            assert_eq!(session.rename_file(id, "gone"), Err(RenameError::TargetOpen(other)), "{}", spelled.display());
            assert_eq!(session.rename_file_in(id, "gone", None), Err(RenameError::TargetOpen(other)), "{}", spelled.display());
            assert!(session.rename_file(id, "gone").unwrap_err().to_string().contains(&format!("open document {}", other.0)));
            assert!(file.exists() && !gone.exists(), "nothing moved: {}", spelled.display());
            assert_eq!(session.get(id).unwrap().path.as_deref(), Some(file.to_string_lossy().as_ref()));
            session.close(other);
        }
        // A name that differs in case is another name where the folder tells case apart.
        if !folds_case {
            let other = open(&mut session, &dir.join("GONE.PDF"));
            let renamed = session.rename_file(id, "gone").unwrap();
            assert!(Path::new(&renamed).exists());
            session.rename_file(id, "first").unwrap();
            session.close(other);
        }
        // A document in another folder with the same file name does not own this one.
        let elsewhere = open(&mut session, &dir.join("sub").join("gone.pdf"));
        let renamed = session.rename_file(id, "gone").unwrap();
        assert!(!file.exists() && Path::new(&renamed).exists());
        assert_eq!(session.get(id).unwrap().name, "gone.pdf");
        let _ = elsewhere;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The folder may take two spellings as one by a rule the check before the move does not
    /// know: the composed and the decomposed form of a letter on APFS. The system says so once
    /// the name exists, and the file is moved back.
    #[test]
    fn a_name_the_folder_takes_as_another_documents_is_moved_back() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-rename-forms-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (composed, decomposed) = ("caf\u{e9}.pdf", "cafe\u{301}.pdf");
        std::fs::write(dir.join(composed), b"").unwrap();
        let one_name = dir.join(decomposed).exists();
        std::fs::remove_file(dir.join(composed)).unwrap();
        let file = dir.join("first.pdf");
        let mut session = Session::new();
        let bytes = session.create_blank(200.0, 300.0, 1).unwrap();
        std::fs::write(&file, bytes.as_ref()).unwrap();
        let open = |session: &mut Session, path: &Path| {
            let path = path.to_string_lossy().into_owned();
            session.open(path.clone(), Some(path), bytes.clone(), None).unwrap()
        };
        let id = open(&mut session, &file);
        let other = open(&mut session, &dir.join(composed));
        let renamed = session.rename_file(id, "cafe\u{301}");
        if one_name {
            assert_eq!(renamed, Err(RenameError::TargetOpen(other)));
            assert_eq!(names_in(&dir), ["first.pdf"], "the file has its old name again");
            assert_eq!(session.get(id).unwrap().path.as_deref(), Some(file.to_string_lossy().as_ref()));
        } else {
            assert!(renamed.is_ok(), "two names where the folder tells the forms apart: {renamed:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_folder_swapped_for_a_link_out_of_the_root_is_refused() {
        let base = std::env::temp_dir().join(format!("pdfcraft-rename-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (root, outside) = (base.join("root"), base.join("outside"));
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let (inside_file, outside_file) = (root.join("sub/a.pdf"), outside.join("a.pdf"));
        std::fs::write(&inside_file, b"in").unwrap();
        std::fs::write(&outside_file, b"out").unwrap();
        let root = root.canonicalize().unwrap();
        // Plain move below the root works.
        rooted::move_no_replace(&root, &root.join("sub/a.pdf"), &root.join("sub/b.pdf")).unwrap();
        assert!(root.join("sub/b.pdf").exists() && !inside_file.exists());
        // A taken name is refused, nothing replaced.
        std::fs::write(root.join("sub/c.pdf"), b"c").unwrap();
        let err = rooted::move_no_replace(&root, &root.join("sub/b.pdf"), &root.join("sub/c.pdf")).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        // `sub` is swapped for a link to a folder outside the root after the caller's check.
        std::fs::remove_dir_all(root.join("sub")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("sub")).unwrap();
        let err = rooted::move_no_replace(&root, &root.join("sub/a.pdf"), &root.join("sub/z.pdf")).unwrap_err();
        assert!(err.to_string().contains("allowed folder"), "{err}");
        assert!(outside_file.exists() && !outside.join("z.pdf").exists(), "nothing moved outside");
        // A file outside the root is refused too.
        assert!(rooted::move_no_replace(&root, &outside_file, &outside.join("y.pdf")).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A rename confined to a folder, its file's folder swapped for a link after the caller's
    /// check: refused, and neither file moves, where the move is confined (macOS). On other
    /// systems (Windows, the Linux build used only for development) every confined rename is
    /// refused, saying what to do. Without a folder to stay in, the rename goes ahead on all of
    /// them.
    #[test]
    fn a_confined_rename_stays_inside_the_folder_or_is_refused() {
        let base = std::env::temp_dir().join(format!("pdfcraft-rename-confined-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (root, outside) = (base.join("root"), base.join("outside"));
        for dir in [root.join("sub"), outside.clone()] {
            std::fs::create_dir_all(&dir).unwrap();
        }
        let mut session = Session::new();
        let bytes = session.create_blank(200.0, 300.0, 1).unwrap();
        let root = root.canonicalize().unwrap();
        let file = root.join("sub").join("a.pdf");
        std::fs::write(&file, bytes.as_ref()).unwrap();
        std::fs::write(outside.join("b.pdf"), b"another file").unwrap();
        let path = file.to_string_lossy().into_owned();
        let id = session.open(path.clone(), Some(path), bytes, None).unwrap();
        // Reasons that are known before the move come first, on every system.
        assert_eq!(session.rename_file_in(id, "", Some(&root)), Err(RenameError::Empty));
        assert_eq!(session.rename_file_in(id, "a", Some(&root)), Ok(file.to_string_lossy().into_owned()), "the name it has");
        let confined = session.rename_file_in(id, "b", Some(&root));
        if cfg!(target_os = "macos") {
            assert!(confined.is_ok_and(|to| to.ends_with("b.pdf")));
            assert_eq!(names_in(&root.join("sub")), ["b.pdf"]);
        } else {
            let said = confined.unwrap_err().to_string();
            assert!(said.contains("allowed folder") && said.contains("--root"), "{said}");
            assert_eq!(names_in(&root.join("sub")), ["a.pdf"]);
            assert!(session.rename_file_in(id, "b", None).is_ok());
        }
        #[cfg(unix)]
        {
            let before = session.get(id).unwrap().path.clone();
            std::fs::rename(root.join("sub"), root.join("kept")).unwrap();
            std::os::unix::fs::symlink(&outside, root.join("sub")).unwrap();
            let refused = session.rename_file_in(id, "c", Some(&root)).unwrap_err().to_string();
            assert!(refused.contains("allowed folder"), "{refused}");
            assert_eq!((names_in(&outside), names_in(&root.join("kept"))), (vec!["b.pdf".to_string()], vec!["b.pdf".to_string()]));
            assert_eq!(session.get(id).unwrap().path, before);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Why a move was not made is a kind of its own, also the two refusals that come out of the
    /// moves as errors of the system's type; the tools' text is what it was.
    #[test]
    fn why_a_move_was_not_made_is_typed() {
        use std::io::{Error, ErrorKind};
        let kind = |e: Error| RenameFailure::from(e);
        assert_eq!(kind(ErrorKind::PermissionDenied.into()), RenameFailure::Denied);
        assert_eq!(kind(ErrorKind::NotFound.into()), RenameFailure::Gone);
        assert_eq!(kind(Error::other("disk error")), RenameFailure::Other("disk error".into()));
        #[cfg(not(windows))]
        assert_eq!(kind(no_safe_move()), RenameFailure::NoSafeMove);
        #[cfg(not(target_os = "macos"))]
        assert_eq!(kind(no_rooted_move()), RenameFailure::NoRootedMove);
        assert_eq!(
            RenameError::Failed(RenameFailure::NoSafeMove).to_string(),
            "the file could not be renamed: this drive can't rename a file without the risk of replacing another one: rename it in the file manager, then open it again"
        );
        assert_eq!(RenameError::Invalid(InvalidName::Character(':')).to_string(), "a file name can't contain :");
    }
}
