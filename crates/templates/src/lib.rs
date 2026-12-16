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

    fn encoded(format: craft_image_codecs::Format) -> Vec<u8> {
        let img = craft_image_codecs::Image::from_u8(4, 3, craft_image_codecs::ChannelLayout::Rgb, [40u8, 80, 160].repeat(12)).unwrap();
        craft_image_codecs::encode(&img, format, &craft_image_codecs::EncodeOptions::default()).unwrap()
    }

    static PNG_BYTES: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| encoded(craft_image_codecs::Format::Png));
    static JPEG_BYTES: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| encoded(craft_image_codecs::Format::Jpeg));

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
        write(&dir, "cover.png", &PNG_BYTES);
        write(&dir, "README.txt", b"notes");
        write(&dir, ".DS_Store", b"x");
        write(&dir, "stamps/zoe Beispiel.PNG", &PNG_BYTES);
        write(&dir, "stamps/Anna Muster.jpg", &JPEG_BYTES);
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
        write(&dir, "stamps/A.png", &PNG_BYTES);
        assert!(generate(&dir).unwrap().source.contains("COVER: Option<Template> = None"));
        std::fs::remove_dir_all(dir.join("stamps")).unwrap();
        write(&dir, "cover.jpeg", &JPEG_BYTES);
        assert!(generate(&dir).unwrap().source.contains("STAMPS: &[Template] = &[\n];"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Each broken input fails with a message that names the problem.
    #[test]
    fn a_broken_folder_fails_the_build() {
        let (png, jpeg) = (PNG_BYTES.clone(), JPEG_BYTES.clone());
        // A PNG cut off in its picture data, and a JPEG whose data after its header is noise.
        let cut = png[..png.len() - 20].to_vec();
        let mut noise = jpeg[..4].to_vec();
        noise.extend([7u8; 64]);
        type Files = Vec<(&'static str, Vec<u8>)>;
        let cases: Vec<(&str, Files, &str)> = vec![
            ("empty", vec![], "neither cover.png"),
            ("stray", vec![("Deckblatt.png", png.clone())], "does not belong here"),
            ("two-covers", vec![("cover.png", png.clone()), ("cover.jpg", jpeg.clone())], "more than one cover"),
            ("not-a-picture", vec![("cover.png", b"GIF89a".to_vec())], "not a PNG or JPEG"),
            ("text-stamp", vec![("stamps/notes.txt", b"x".to_vec())], "must be a PNG or JPEG"),
            ("twice", vec![("stamps/Anna.png", png.clone()), ("stamps/anna.jpg", jpeg.clone())], "two pictures are named"),
            ("space", vec![("stamps/ Anna.png", png.clone())], "start or end with a space"),
            ("cut-off", vec![("stamps/Anna.png", cut)], "Anna.png"),
            ("noise", vec![("cover.jpg", noise)], "can't be decoded"),
        ];
        for (name, files, message) in cases {
            let dir = folder(name);
            for (file, bytes) in files {
                write(&dir, file, &bytes);
            }
            let e = generate(&dir).err().unwrap_or_else(|| panic!("{name} passed"));
            assert!(e.contains(message), "{name}: {e}");
            std::fs::remove_dir_all(&dir).unwrap();
        }
        let dir = folder("huge");
        let mut big = PNG_BYTES.clone();
        big.resize(usize::try_from(MAX_STAMP_BYTES).unwrap() + 1, 0);
        write(&dir, "stamps/Big.png", &big);
        assert!(generate(&dir).err().unwrap().contains("MiB"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(generate(&dir).err().unwrap().contains(&dir.display().to_string()), "a missing folder names itself");

        // A cover one row over the pixels a JPEG is turned upright within (64 Mi) fails.
        let dir = folder("vast");
        let (w, h) = (16384u32, 4097u32);
        let img = craft_image_codecs::Image::from_u8(w, h, craft_image_codecs::ChannelLayout::Gray, vec![255; (w * h) as usize]).unwrap();
        let vast = craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &craft_image_codecs::EncodeOptions::default()).unwrap();
        write(&dir, "cover.png", &vast);
        assert!(generate(&dir).err().unwrap().contains("can't be decoded"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Built without the input (as CI builds), nothing is embedded.
    #[test]
    fn without_the_input_nothing_is_embedded() {
        if std::env::var_os(super::embed::OPTION).is_none() {
            assert!(super::COVER.is_none() && super::STAMPS.is_empty());
        }
    }

    /// `PDFCRAFT_TEMPLATES_REQUIRED=1` rejects a missing or blank `PDFCRAFT_TEMPLATES_DIR`.
    #[test]
    fn required_guard_rejects_missing_or_blank_dir() {
        use super::embed::{is_required, resolve_build_input};
        use std::ffi::{OsStr, OsString};

        assert!(is_required(Some(OsStr::new("1"))));
        assert!(is_required(Some(OsStr::new(" 1 "))));
        assert!(!is_required(Some(OsStr::new("0"))));
        assert!(!is_required(Some(OsStr::new(""))));
        assert!(!is_required(None));

        assert_eq!(resolve_build_input(None, None), Ok(None));
        assert_eq!(resolve_build_input(Some(OsString::from("   ")), None), Ok(None));
        assert_eq!(resolve_build_input(Some(OsString::from("templates")), Some(OsStr::new("1"))), Ok(Some(PathBuf::from("templates"))));
        assert!(resolve_build_input(None, Some(OsStr::new("1"))).is_err());
        assert!(resolve_build_input(Some(OsString::from("")), Some(OsStr::new("1"))).is_err());
        assert!(resolve_build_input(Some(OsString::from("  ")), Some(OsStr::new("1"))).is_err());
    }
}
