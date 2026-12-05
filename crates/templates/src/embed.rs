//! The layout of the `PDFCRAFT_TEMPLATES_DIR` build input and the Rust source that embeds it.
//! Shared by `build.rs` (which runs it) and the crate's tests (which check it on synthetic folders).
//!
//! Layout:
//!
//! ```text
//! <dir>/cover.png          the cover sheet (or cover.jpg / cover.jpeg), optional
//! <dir>/stamps/<Name>.png  one stamp picture per file (PNG or JPEG), optional;
//!                          the file name without its extension is the name shown in the list
//! ```
//!
//! At least one of the two must be there. Hidden files (a leading dot) are ignored everywhere,
//! and so are `README*` files in `<dir>`. Anything else, a file that is not a PNG or JPEG, a
//! picture over its size limit, an unusable or repeated name, makes the build fail with a message.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// The environment variable naming the folder.
pub const OPTION: &str = "PDFCRAFT_TEMPLATES_DIR";
/// What the crate holds when nothing is embedded.
pub const EMPTY: &str = "pub static COVER: Option<Template> = None;\npub static STAMPS: &[Template] = &[];\n";
/// The largest cover-sheet file embedded (a page-sized scan at print resolution is a few MiB).
pub const MAX_COVER_BYTES: u64 = 16 << 20;
/// The largest stamp picture embedded: what an image signature may be (`MAX_SIGNATURE_IMAGE_BYTES`).
pub const MAX_STAMP_BYTES: u64 = 4 << 20;
/// The most stamps embedded.
pub const MAX_STAMPS: usize = 100;
/// The longest stamp name, in characters.
pub const MAX_NAME_CHARS: usize = 80;

/// The generated source and the paths whose change must rebuild it.
pub struct Generated {
    pub source: String,
    pub watch: Vec<PathBuf>,
}

fn hidden(name: &str) -> bool {
    name.starts_with('.')
}

/// The picture kind of a file name's extension, if it is one a template may be.
fn picture_extension(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| ["png", "jpg", "jpeg"].iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// Read a picture of at most `cap` bytes and check it is a PNG or JPEG by its first bytes.
fn check_picture(path: &Path, cap: u64) -> Result<PathBuf, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{}: not a file", path.display()));
    }
    if meta.len() > cap {
        return Err(format!("{}: {} bytes, more than the {} MiB a template picture may have", path.display(), meta.len(), cap >> 20));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let png = bytes.starts_with(b"\x89PNG\r\n\x1a\n");
    let jpeg = bytes.starts_with(&[0xFF, 0xD8, 0xFF]);
    if !(png || jpeg) {
        return Err(format!("{}: not a PNG or JPEG picture", path.display()));
    }
    path.canonicalize().map_err(|e| format!("{}: {e}", path.display()))
}

/// The names of `dir`'s entries, sorted, as UTF-8.
fn entries(dir: &Path) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
        let name = entry.file_name().into_string().map_err(|n| format!("{}: the name {n:?} is not valid Unicode", dir.display()))?;
        out.push(name);
    }
    out.sort();
    Ok(out)
}

/// Whether `name` can be shown in the stamp list.
fn usable_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() || name.trim() != name {
        return Err(format!("{name:?}: a stamp name must not be empty or start or end with a space"));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(format!("{name:?}: a stamp name may have at most {MAX_NAME_CHARS} characters"));
    }
    if name.chars().any(char::is_control) {
        return Err(format!("{name:?}: a stamp name must not contain control characters"));
    }
    Ok(())
}

fn template(name: &str, file: &str, path: &Path) -> String {
    format!("Template {{ name: {name:?}, file: {file:?}, bytes: include_bytes!({:?}) }}", path.display().to_string())
}

/// Check `dir` against the layout and write the source that embeds it.
pub fn generate(dir: &Path) -> Result<Generated, String> {
    let mut watch = vec![dir.to_path_buf()];
    let mut cover = None;
    let mut has_stamps = false;
    for name in entries(dir)? {
        let path = dir.join(&name);
        if hidden(&name) || name.starts_with("README") {
            continue;
        }
        if name == "stamps" && path.is_dir() {
            has_stamps = true;
            continue;
        }
        let stem = Path::new(&name).file_stem().and_then(|s| s.to_str()).unwrap_or_default();
        if stem == "cover" && picture_extension(&path) {
            if cover.is_some() {
                return Err("more than one cover picture (cover.png, cover.jpg or cover.jpeg: keep one)".into());
            }
            let full = check_picture(&path, MAX_COVER_BYTES)?;
            watch.push(full.clone());
            cover = Some(template("cover", &name, &full));
            continue;
        }
        return Err(format!("{name:?} does not belong here: the folder holds cover.png (or .jpg) and a stamps folder"));
    }
    let mut stamps = Vec::new();
    if has_stamps {
        let folder = dir.join("stamps");
        watch.push(folder.clone());
        let mut seen: Vec<String> = Vec::new();
        for name in entries(&folder)? {
            if hidden(&name) {
                continue;
            }
            let path = folder.join(&name);
            if !picture_extension(&path) {
                return Err(format!("stamps/{name:?}: a stamp must be a PNG or JPEG file"));
            }
            let stem = Path::new(&name).file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_string();
            usable_name(&stem)?;
            let key = stem.to_lowercase();
            if seen.contains(&key) {
                return Err(format!("stamps: two pictures are named {stem:?}"));
            }
            seen.push(key);
            if seen.len() > MAX_STAMPS {
                return Err(format!("stamps: more than {MAX_STAMPS} pictures"));
            }
            let full = check_picture(&path, MAX_STAMP_BYTES)?;
            watch.push(full.clone());
            stamps.push((stem.clone(), template(&stem, &name, &full)));
        }
    }
    if cover.is_none() && stamps.is_empty() {
        return Err("neither cover.png (or .jpg) nor a picture in a stamps folder was found".into());
    }
    // Alphabetical whatever the case, as the list shows them.
    stamps.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()).then_with(|| a.0.cmp(&b.0)));
    let mut source = String::new();
    match cover {
        Some(c) => {
            let _ = writeln!(source, "pub static COVER: Option<Template> = Some({c});");
        }
        None => source.push_str("pub static COVER: Option<Template> = None;\n"),
    }
    source.push_str("pub static STAMPS: &[Template] = &[\n");
    for (_, s) in stamps {
        let _ = writeln!(source, "    {s},");
    }
    source.push_str("];\n");
    Ok(Generated { source, watch })
}
