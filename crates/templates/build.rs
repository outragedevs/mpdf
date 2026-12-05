//! Embeds the office template pictures of the optional private build input
//! `PDFCRAFT_TEMPLATES_DIR` as `COVER` and `STAMPS` (layout and checks in `src/embed.rs`). Unset,
//! nothing is embedded. Set, a folder that breaks the layout fails the build. It only reads the
//! local folder (no network).

#[path = "src/embed.rs"]
mod embed;

use std::path::PathBuf;

/// Build-script entry point: write `templates.rs` to `OUT_DIR`.
fn main() {
    println!("cargo::rerun-if-env-changed={}", embed::OPTION);
    let src = match std::env::var_os(embed::OPTION).map(PathBuf::from) {
        None => embed::EMPTY.to_string(),
        Some(dir) => match embed::generate(&dir) {
            Ok(out) => {
                for path in &out.watch {
                    println!("cargo::rerun-if-changed={}", path.display());
                }
                out.source
            }
            Err(e) => {
                println!("cargo::error={}={}: {e}", embed::OPTION, dir.display());
                embed::EMPTY.to_string()
            }
        },
    };
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap_or_default()).join("templates.rs");
    if let Err(e) = std::fs::write(&out, src) {
        println!("cargo::error=writing {}: {e}", out.display());
    }
}
