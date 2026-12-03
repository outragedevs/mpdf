//! What a file is, told the way File ▸ Open tells it. A file that starts with the signature of a
//! GIF, PCX or JPEG 2000 image (formats mPDF removed, why/removed-features.md) is handed to the
//! open path itself ([`crate::open::opens_like_file_open`]): it is a PDF if that path opens it, or
//! finds that it wants a password, and that image otherwise. Neither the signature nor a `%PDF-`
//! decides alone. The open worker, the pickers, the stamp library, placing a stamp or mark and
//! Combine all ask here, so they agree with File ▸ Open. Each answer reads the caller's shared
//! buffer: nothing is copied to be probed.

use std::sync::Arc;

use pdfcraft_create::{FileKind, RemovedFormat, SourceKind};

use crate::open::opens_like_file_open;

/// What `bytes` named `name` are: what Create reads, a format mPDF removed, or neither. A file
/// with a removed image's signature is opened at most once here, so a caller that needs both
/// answers (the open worker) asks this rather than [`source_kind`] and [`removed_format_kind`].
pub fn file_kind(name: &str, bytes: &Arc<Vec<u8>>) -> FileKind {
    pdfcraft_create::file_kind_with(name, bytes, opens_like_file_open)
}

/// Whether `bytes` named `name` is a PDF, an image Create can embed or plain text (a `.txt` or
/// `.text` file). `None` for anything else.
pub fn source_kind(name: &str, bytes: &Arc<Vec<u8>>) -> Option<SourceKind> {
    match file_kind(name, bytes) {
        FileKind::Source(kind) => Some(kind),
        FileKind::Removed(_) | FileKind::Unknown => None,
    }
}

/// Which format mPDF removed `bytes` named `name` are in, if any.
pub fn removed_format_kind(name: &str, bytes: &Arc<Vec<u8>>) -> Option<RemovedFormat> {
    match file_kind(name, bytes) {
        FileKind::Removed(format) => Some(format),
        FileKind::Source(_) | FileKind::Unknown => None,
    }
}

/// Whether `bytes` named `name` are in a format mPDF removed ([`removed_format_kind`]).
pub fn removed_format(name: &str, bytes: &Arc<Vec<u8>>) -> bool {
    removed_format_kind(name, bytes).is_some()
}

/// Whether `bytes` are a GIF, PCX or JPEG 2000 image: they start with the signature of one and
/// don't open as a PDF. What a custom stamp saved before those formats were removed can still
/// hold. Nothing is decoded.
pub fn removed_image(bytes: &Arc<Vec<u8>>) -> bool {
    pdfcraft_create::starts_like_removed_image(bytes) && !opens_like_file_open(bytes)
}

/// Whether a picture for a mark or stamp is read as a PDF page rather than as an image: a file
/// with a removed image's signature when it opens as a PDF, any other with a PDF header where the
/// reader looks for one.
pub fn reads_as_pdf(bytes: &Arc<Vec<u8>>) -> bool {
    if pdfcraft_create::starts_like_removed_image(bytes) { opens_like_file_open(bytes) } else { pdfcraft_create::has_pdf_header(bytes) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Session;
    use pdfcraft_cos::{SaveOptions, write_full};

    fn arc(bytes: &[u8]) -> Arc<Vec<u8>> {
        Arc::new(bytes.to_vec())
    }

    fn blank() -> Vec<u8> {
        write_full(&pdfcraft_create::blank(200.0, 100.0, 1).unwrap(), &SaveOptions::default()).unwrap()
    }

    fn prefixed(prefix: &[u8], pdf: &[u8]) -> Arc<Vec<u8>> {
        let mut out = prefix.to_vec();
        out.extend_from_slice(pdf);
        Arc::new(out)
    }

    /// Whether File ▸ Open's own path (as the CLI's `info` reaches it) opens `bytes`.
    fn session_opens(bytes: &Arc<Vec<u8>>) -> bool {
        Session::new().open("x.pdf", None, bytes.clone(), None).is_ok()
    }

    /// A file with a removed image's signature is that image unless File ▸ Open's path opens it
    /// (or finds it wants a password): neither the signature nor a PDF header decides alone.
    #[test]
    fn a_removed_image_is_told_from_a_pdf_as_file_open_tells_it() {
        assert!(removed_image(&arc(b"GIF89a\x01\x00\x01\x00")));
        assert!(removed_image(&arc(&[0xFF, 0x4F, 0xFF, 0x51, 0])));
        // A GIF with "%PDF-" in a comment extension, well inside the header search: a GIF.
        let mut gif = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff!\xfe\x0e%PDF-1.7 note\x00".to_vec();
        gif.extend_from_slice(b",\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;");
        let gif = Arc::new(gif);
        assert!(!session_opens(&gif));
        assert!(removed_image(&gif) && removed_format("stamp.pdf", &gif) && !reads_as_pdf(&gif));
        assert_eq!(source_kind("stamp.pdf", &gif), None);
        assert!(removed_image(&arc(b"GIF89a junk before the header\n%PDF-1.7\n")));
        // A real PDF whose leading bytes look like a GIF: a PDF.
        let pdf = prefixed(b"GIF89a\n", &blank());
        assert!(session_opens(&pdf) && !removed_image(&pdf) && reads_as_pdf(&pdf));
        assert_eq!(file_kind("stamp.gif", &pdf), FileKind::Source(SourceKind::Pdf));
        // One that wants a password is a PDF, so the open flows can ask for it.
        let mut s = Session::new();
        let id = s.open("a.pdf", None, Arc::new(crate::tests::fixture(1)), None).unwrap();
        s.apply(id, crate::Edit::Protect(crate::Protection { open_password: Some("pw".into()), ..Default::default() })).unwrap();
        let locked = prefixed(b"GIF89a\n", &s.save_bytes(id).unwrap());
        assert!(!removed_image(&locked) && !removed_format("secret.gif", &locked));
        assert_eq!(source_kind("secret.pdf", &locked), Some(SourceKind::Pdf));
        // A PCX-like prefix (a 4-bit one) and the header past the header search: recovered.
        let mut pad = vec![0x0A, 5, 1, 4];
        pad.resize(pdfcraft_create::PDF_HEADER_SEARCH + 512, 0);
        let late = prefixed(&pad, &blank());
        assert!(session_opens(&late) && !removed_image(&late));
        assert_eq!(file_kind("scan.pdf", &late), FileKind::Source(SourceKind::Pdf));
        // The same prefix and padding with nothing a reader can open: a PCX.
        assert_eq!(file_kind("scan.pdf", &Arc::new(pad)), FileKind::Removed(RemovedFormat::Image));
    }

    /// Combine, Insert and Create classify a file once: given the answer, `as_pdf_of` doesn't
    /// probe again, and `as_pdf`, `insert_source` and `convert_to_pdf` probe a file with a
    /// removed image's signature exactly once.
    #[test]
    fn a_file_is_probed_once_along_each_path() {
        let probes = || crate::open::PROBES.with(std::cell::Cell::get);
        let pdf = prefixed(b"GIF89a\n", &blank());
        let gif = arc(b"GIF89a\x01\x00\x01\x00");
        let mut s = Session::new();
        let dest = s.open("dest.pdf", None, Arc::new(crate::tests::fixture(1)), None).unwrap();
        for (name, bytes) in [("scan.pdf", &pdf), ("scan.pdf", &gif)] {
            let kind = {
                let before = probes();
                let kind = file_kind(name, bytes);
                assert_eq!(probes() - before, 1, "{name}: classified with one probe");
                kind
            };
            let before = probes();
            let _ = s.as_pdf_of(name, bytes, kind);
            assert_eq!(probes(), before, "{name}: the answer given is used, not worked out again");
            for (path, run) in [
                ("as_pdf", Box::new(|| drop(s.as_pdf(name, bytes))) as Box<dyn Fn()>),
                ("insert_source", Box::new(|| drop(s.insert_source(dest, name, bytes)))),
                ("convert_to_pdf", Box::new(|| drop(s.convert_to_pdf(name, bytes)))),
            ] {
                let before = probes();
                run();
                assert_eq!(probes() - before, 1, "{name}: {path} probes once");
            }
        }
        assert!(s.as_pdf("scan.pdf", &pdf).is_ok() && s.as_pdf("scan.pdf", &gif).is_err());
    }

    /// A PDF with a GIF-like prefix whose catalog names a /Pages object that isn't there: File ▸
    /// Open repairs the page tree and opens it, so it is a PDF, not refused as a GIF before the
    /// repair can run.
    #[test]
    fn a_pdf_whose_page_tree_needs_repair_is_a_pdf() {
        let objs = [
            "<< /Type /Catalog /Pages 9 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R >>",
            "<< /Length 0 >>\nstream\n\nendstream",
        ];
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offsets {
            pdf.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
        let broken = prefixed(b"GIF89a\n", &pdf);
        assert!(session_opens(&broken), "File ▸ Open repairs and opens it");
        assert!(!removed_image(&broken), "so it is a PDF");
        assert_eq!(file_kind("doc.pdf", &broken), FileKind::Source(SourceKind::Pdf));
    }
}
