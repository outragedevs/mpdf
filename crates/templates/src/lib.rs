//! Office template pictures compiled into the build: a cover sheet and stamp pictures (a
//! signature with or without an office stamp). They come from the optional private build input
//! `PDFCRAFT_TEMPLATES_DIR` (layout in `embed.rs`), never from this repository. Without it both
//! lists are empty and the template buttons stay hidden.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

/// One embedded picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Template {
    /// The name shown for it: a stamp's file name without its extension, `cover` for the cover.
    pub name: &'static str,
    /// Its file name in the build input (`Name.png`).
    pub file: &'static str,
    /// The PNG or JPEG file.
    pub bytes: &'static [u8],
}

include!(concat!(env!("OUT_DIR"), "/templates.rs"));

// Run by build.rs; here only for its tests, which leave some of it unused.
#[cfg(test)]
#[allow(dead_code)]
mod embed;

#[cfg(test)]
mod tests {
    use super::embed::{MAX_STAMP_BYTES, generate};
    use std::path::{Path, PathBuf};

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nsynthetic";
    const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3];

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mpdf-templates-input-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("stamps")).unwrap();
        dir
    }

    fn write(dir: &Path, name: &str, bytes: &[u8]) {
        std::fs::write(dir.join(name), bytes).unwrap();
    }

    /// The cover and every stamp are embedded, stamps in alphabetical order whatever the case,
    /// hidden files and a README left out.
    #[test]
    fn a_folder_in_the_layout_is_embedded() {
        let dir = folder("ok");
        write(&dir, "cover.png", PNG);
        write(&dir, "README.txt", b"notes");
        write(&dir, ".DS_Store", b"x");
        write(&dir, "stamps/zoe Beispiel.PNG", PNG);
        write(&dir, "stamps/Anna Muster.jpg", JPEG);
        write(&dir, "stamps/.hidden.png", b"x");
        let out = generate(&dir).unwrap();
        let src = out.source;
        assert!(src.contains("pub static COVER: Option<Template> = Some(Template { name: \"cover\", file: \"cover.png\""), "{src}");
        let anna = src.find("\"Anna Muster\"").unwrap();
        let zoe = src.find("\"zoe Beispiel\"").unwrap();
        assert!(anna < zoe, "{src}");
        assert_eq!(src.matches("include_bytes!").count(), 3, "{src}");
        assert!(out.watch.contains(&dir.join("stamps")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Stamps alone, or a cover alone, are fine.
    #[test]
    fn either_part_may_be_left_out() {
        let dir = folder("parts");
        write(&dir, "stamps/A.png", PNG);
        assert!(generate(&dir).unwrap().source.contains("COVER: Option<Template> = None"));
        std::fs::remove_dir_all(dir.join("stamps")).unwrap();
        write(&dir, "cover.jpeg", JPEG);
        assert!(generate(&dir).unwrap().source.contains("STAMPS: &[Template] = &[\n];"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Each broken input fails with a message that names the problem.
    #[test]
    fn a_broken_folder_fails_the_build() {
        type Files = &'static [(&'static str, &'static [u8])];
        let cases: &[(&str, Files, &str)] = &[
            ("empty", &[], "neither cover.png"),
            ("stray", &[("Deckblatt.png", PNG)], "does not belong here"),
            ("two-covers", &[("cover.png", PNG), ("cover.jpg", JPEG)], "more than one cover"),
            ("not-a-picture", &[("cover.png", b"GIF89a")], "not a PNG or JPEG"),
            ("text-stamp", &[("stamps/notes.txt", b"x")], "must be a PNG or JPEG"),
            ("twice", &[("stamps/Anna.png", PNG), ("stamps/anna.jpg", JPEG)], "two pictures are named"),
            ("space", &[("stamps/ Anna.png", PNG)], "start or end with a space"),
        ];
        for (name, files, message) in cases {
            let dir = folder(name);
            for (file, bytes) in *files {
                write(&dir, file, bytes);
            }
            let e = generate(&dir).err().unwrap_or_else(|| panic!("{name} passed"));
            assert!(e.contains(message), "{name}: {e}");
            std::fs::remove_dir_all(&dir).unwrap();
        }
        let dir = folder("huge");
        let mut big = PNG.to_vec();
        big.resize(usize::try_from(MAX_STAMP_BYTES).unwrap() + 1, 0);
        write(&dir, "stamps/Big.png", &big);
        assert!(generate(&dir).err().unwrap().contains("MiB"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(generate(&dir).err().unwrap().contains(&dir.display().to_string()), "a missing folder names itself");
    }

    /// Built without the input (as CI builds), nothing is embedded.
    #[test]
    fn without_the_input_nothing_is_embedded() {
        if std::env::var_os(super::embed::OPTION).is_none() {
            assert!(super::COVER.is_none() && super::STAMPS.is_empty());
        }
    }
}
