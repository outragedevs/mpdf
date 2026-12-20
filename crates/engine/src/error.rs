//! The errors editing and combining report.

/// Why a file can't be a source for Combine Files (or Insert / Replace pages).
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum SourceProblem {
    #[error("it is password-protected")]
    Password,
    #[error("the password is wrong")]
    WrongPassword,
    #[error("its security settings don't allow copying pages")]
    NotPermitted,
    #[error("{0}")]
    Unreadable(String),
}

fn format_print_memory_limit(limit_mib: usize, page: usize, approx_pages: usize) -> String {
    if approx_pages > 0 {
        format!(
            "print as image exceeded the {limit_mib} MiB memory limit on page {page} (about {approx_pages} pages fit; try a lower DPI or smaller page range)"
        )
    } else {
        format!("print as image exceeded the {limit_mib} MiB memory limit on page {page} (try a lower DPI or smaller page range)")
    }
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum EditError {
    #[error("no such document")]
    NoDocument,
    #[error("this document can't be edited: {0}")]
    ReadOnly(String),
    #[error("the document's security settings don't allow {0}; open it with the owner password to make this change")]
    NotPermitted(&'static str),
    #[error("{0}")]
    Organize(#[from] pdfcraft_organize::OrganizeError),
    #[error("{0}")]
    Bookmark(#[from] pdfcraft_organize::OutlineError),
    #[error("{0}")]
    Comment(#[from] pdfcraft_annot::AnnotError),
    #[error("{0}")]
    Protection(String),
    #[error("the password is incorrect")]
    WrongPassword,
    #[error("{0}")]
    Form(#[from] pdfcraft_forms::FormError),
    #[error(transparent)]
    Redact(#[from] pdfcraft_redact::RedactError),
    #[error("{0}")]
    Print(String),
    #[error("{}", format_print_memory_limit(*limit_mib, *page, *approx_pages))]
    PrintMemoryLimit { limit_mib: usize, page: usize, approx_pages: usize },
    #[error("enhancing scans exceeded the {limit_mib} MiB memory limit on page {page} (try a smaller page range)")]
    ScanCleanMemoryLimit { limit_mib: usize, page: usize },
    #[error("{0}")]
    Accessibility(String),
    #[error(transparent)]
    Data(#[from] pdfcraft_xfdf::DataError),
    #[error("{0}")]
    Edit(#[from] pdfcraft_edit::EditError),
    #[error("{0}")]
    Create(#[from] pdfcraft_create::CreateError),
    #[error("the edited document could not be written: {0}")]
    Write(String),
    #[error("the edited document could not be reopened: {0}")]
    Reopen(String),
    #[error("couldn't use {0}")]
    Source(String),
    /// The file (named) is not a PDF, nor an image or text file Create converts. Its own variant,
    /// so the interface says it in its language.
    #[error("couldn't use {0}: this file type can't be converted; use a PDF, a PNG, JPEG, TIFF or BMP image, or a .txt file")]
    Unconvertible(String),
    #[error("nothing to undo")]
    NothingToUndo,
    #[error("nothing to redo")]
    NothingToRedo,
    #[error("{0}")]
    Sign(String),
    #[error("{0}")]
    Optimize(String),
    #[error("cancelled")]
    Cancelled,
    #[error("{0} isn't possible in a signed document: it would rewrite the file and invalidate the signatures")]
    SignedRewrite(String),
    #[error("this document is signed: rewriting it would invalidate its signatures (save it incrementally instead)")]
    Signed,
    #[error("{0}")]
    Invalid(String),
}

impl From<pdfcraft_sign::SignError> for EditError {
    fn from(e: pdfcraft_sign::SignError) -> Self {
        EditError::Sign(e.to_string())
    }
}

impl EditError {
    /// The 0-based index of the page that doesn't exist, when that is the whole error, so an
    /// interface can say it in its own language.
    pub fn missing_page(&self) -> Option<usize> {
        match self {
            EditError::Edit(pdfcraft_edit::EditError::NoSuchPage(page)) => Some(*page),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the crates below the interface say to a person (errors, warnings, signature details,
    /// tool descriptions) names this app mPDF, not the original PdfCraft. Only names written into
    /// files or handed to the system stay, each listed here with why; crate names, `PDFCRAFT_*`
    /// variables and identifiers such as `PdfCraftImageCrop` are not the word on its own. The
    /// interface renames its own strings (`i18n::set_brand`), so `ui-egui` isn't scanned.
    #[test]
    fn no_message_below_the_interface_names_pdfcraft() {
        const KEPT: &[(&str, &str)] = &[
            ("DEFAULT_AUTHOR: &str = \"PdfCraft\"", "a comment's author, written into the file"),
            ("b\"Producer\"", "the Producer entry written into a created PDF"),
            ("%PdfCraft\\n", "the marker of the content mPDF wraps, read back from files"),
            ("/Registry (PdfCraft)", "the OCR CMap's registry, written into the file"),
            ("GENERATOR: &str = \"PdfCraft\"", "the generator written into an RTF file"),
            ("APPLICATION: &str = \"PdfCraft\"", "the application written into a Word file"),
            ("\"PdfCraft Shaped Text\"", "the name of a font written into the file"),
            ("job_option_value(value, \"PdfCraft\")", "a print job option handed to the spooler"),
            ("Object::name(\"PdfCraft\")", "the signature handler's name, written into the file"),
            ("format!(\"PdfCraft {upstream}\")", "the upstream project name shown in About and diagnostics (build_info::upstream_name)"),
        ];
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut found = Vec::new();
        let mut stack: Vec<std::path::PathBuf> = std::fs::read_dir(&crates)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.file_name().is_some_and(|n| n != "ui-egui"))
            .map(|p| p.join("src"))
            .filter(|p| p.is_dir())
            .collect();
        while let Some(dir) = stack.pop() {
            for path in std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok().map(|e| e.path())) {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned();
                if path.is_dir() {
                    if name != "tests" {
                        stack.push(path);
                    }
                    continue;
                }
                if !name.ends_with(".rs") || name.ends_with("tests.rs") || name.ends_with("_test.rs") {
                    continue;
                }
                let source = std::fs::read_to_string(&path).unwrap();
                for (n, line) in source.lines().take_while(|l| !l.starts_with("#[cfg(test)]")).enumerate() {
                    let said = line
                        .match_indices("PdfCraft")
                        .any(|(at, word)| !line[at + word.len()..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'));
                    if said && !line.trim_start().starts_with("//") && !KEPT.iter().any(|(kept, _)| line.contains(kept)) {
                        found.push(format!("{}:{}: {}", path.display(), n + 1, line.trim()));
                    }
                }
            }
        }
        assert!(found.is_empty(), "say mPDF in these:\n{}", found.join("\n"));
    }

    #[test]
    fn a_missing_page_is_told_apart_from_other_errors() {
        assert_eq!(EditError::Edit(pdfcraft_edit::EditError::NoSuchPage(9)).missing_page(), Some(9));
        assert_eq!(EditError::Invalid("page 10 does not exist".into()).missing_page(), None);
    }
}
