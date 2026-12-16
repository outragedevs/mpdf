//! What this build calls itself. A local or patched build sets `PDFCRAFT_BUILD_LABEL` at compile
//! time (`PDFCRAFT_BUILD_LABEL=titlebar cargo build`, or through `packaging/linux/package.sh`), so
//! it can be told from the release of the same version.

/// The release version from the workspace `Cargo.toml`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The compile-time build label, if any.
pub const LABEL: Option<&str> = option_env!("PDFCRAFT_BUILD_LABEL");

/// Raw contents of `upstream-release.rev` (`<tag> <commit>`), recording which PdfCraft release
/// this fork is based on.
const UPSTREAM_RELEASE_REV: &str = include_str!("../../../upstream-release.rev");

/// The version as shown to people: `1.0.0`, or `1.0.0 (titlebar)` for a labelled build.
pub fn version() -> String {
    describe(VERSION, LABEL)
}

/// The upstream PdfCraft release this fork is based on (e.g. `"0.22.0"`), parsed from
/// `upstream-release.rev`.
pub fn upstream_version() -> &'static str {
    parse_upstream_version(UPSTREAM_RELEASE_REV)
}

/// The upstream PdfCraft attribution label for display (e.g. `"PdfCraft 0.22.0"`, or `"PdfCraft"`
/// if `upstream-release.rev` has no version token).
pub fn upstream_name() -> String {
    format_upstream_name(upstream_version())
}

fn describe(version: &str, label: Option<&str>) -> String {
    match label.map(str::trim).filter(|l| !l.is_empty()) {
        Some(label) => format!("{version} ({label})"),
        None => version.to_owned(),
    }
}

fn parse_upstream_version(rev_file: &str) -> &str {
    let token = rev_file.split_whitespace().next().unwrap_or("");
    token.strip_prefix('v').unwrap_or(token)
}

fn format_upstream_name(upstream: &str) -> String {
    if upstream.is_empty() { "PdfCraft".to_owned() } else { format!("PdfCraft {upstream}") }
}

#[cfg(test)]
mod tests {
    use super::{describe, format_upstream_name, parse_upstream_version, upstream_name, upstream_version};

    #[test]
    fn a_label_follows_the_version_and_a_blank_one_is_ignored() {
        assert_eq!(describe("1.0.0", None), "1.0.0");
        assert_eq!(describe("1.0.0", Some("")), "1.0.0");
        assert_eq!(describe("1.0.0", Some("  ")), "1.0.0");
        assert_eq!(describe("1.0.0", Some("titlebar")), "1.0.0 (titlebar)");
    }

    #[test]
    fn upstream_version_is_parsed_from_release_rev() {
        assert_eq!(parse_upstream_version("v0.22.0 ac140f809d554981a5276d748e6193fcf4d4bdfa\n"), "0.22.0");
        assert_eq!(parse_upstream_version("  0.23.1 deadbeef "), "0.23.1");
        assert_eq!(parse_upstream_version("   \n"), "");
        assert_eq!(format_upstream_name("0.22.0"), "PdfCraft 0.22.0");
        assert_eq!(format_upstream_name(""), "PdfCraft");
        assert!(!upstream_version().is_empty());
        assert!(!upstream_version().starts_with('v'));
        assert_eq!(upstream_name(), format!("PdfCraft {}", upstream_version()));
    }
}
