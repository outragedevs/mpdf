//! Keep the shared reader pinned while preserving the app-owned inspector boundary.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

const SHARED_REV: &str = "9eb02be84f21898e247daeb2af5827c9fe85a3a0";
/// mPDF's fork of craft-libs (branch `mpdf/render-fixes`): [`SHARED_REV`] plus three rendering
/// fixes and a TIFF page opener (vendor/README.md). Only the packages in [`FORK_PACKAGES`] may
/// come from it, with the crates of [`FORK_COMPANIONS`]; a pinned package that is not named
/// there is still refused from any source but storytold's.
const FORK_URL: &str = "https://github.com/outragedevs/craft-libs.git";
const FORK_REV: &str = "b5e18e57331c980481aca6f3029ddc40ca434e73";
const FORK_PACKAGES: &[&str] = &["hayro", "hayro-interpret", "hayro-syntax", "craft-image-codecs"];
/// The craft-libs crates `craft-image-codecs` is built with: a package of a git repository
/// takes the repository's other crates from the same revision, so they come from the fork with
/// it. The fork does not change them. Nothing else may resolve to the fork.
const FORK_COMPANIONS: &[&str] = &["craft-dds", "craft-jpeg", "craft-metadata", "craft-tiff"];
const PACKAGES: &[(&str, &str)] = &[
    ("craft-pdf", "0.1.0"),
    ("hayro", "0.7.1"),
    ("hayro-interpret", "0.7.0"),
    ("hayro-syntax", "0.7.2"),
    ("hayro-jbig2", "0.3.0"),
    ("hayro-cmap", "0.1.0"),
    ("craft-image-codecs", "0.1.0"),
];

pub fn run(root: &Path) -> Result<(), String> {
    let output = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .current_dir(root)
        .args(["metadata", "--locked", "--format-version", "1"])
        .output()
        .map_err(|e| format!("cargo metadata: {e}"))?;
    if !output.status.success() {
        return Err(format!("cargo metadata: {}", String::from_utf8_lossy(&output.stderr)));
    }
    let metadata: Value = serde_json::from_slice(&output.stdout).map_err(|e| format!("cargo metadata: {e}"))?;
    validate(root, &metadata)?;
    println!(
        "PDF reader: craft-pdf and Hayro packages pinned to {SHARED_REV}, {} to the mPDF fork at {FORK_REV}; local lopdf inspector retained",
        FORK_PACKAGES.join(", ")
    );
    Ok(())
}

/// The one source a pinned package may resolve to: the mPDF fork for the packages it patches,
/// storytold's shared revision for every other one.
fn expected_source(name: &str) -> String {
    if FORK_PACKAGES.contains(&name) {
        format!("git+{FORK_URL}?rev={FORK_REV}#{FORK_REV}")
    } else {
        format!("git+https://github.com/storytold/craft-libs?rev={SHARED_REV}#{SHARED_REV}")
    }
}

fn validate(root: &Path, metadata: &Value) -> Result<(), String> {
    let packages = metadata.get("packages").and_then(Value::as_array).ok_or("cargo metadata has no packages")?;
    let one_package = |name: &str| -> Result<&Value, String> {
        let matches: Vec<_> = packages.iter().filter(|p| p.get("name").and_then(Value::as_str) == Some(name)).collect();
        if matches.len() != 1 {
            return Err(format!("{name}: expected one resolved package, found {}", matches.len()));
        }
        matches.first().copied().ok_or_else(|| format!("missing {name}"))
    };
    for &(name, version) in PACKAGES {
        let package = one_package(name)?;
        let source = expected_source(name);
        if package.get("version").and_then(Value::as_str) != Some(version) || package.get("source").and_then(Value::as_str) != Some(source.as_str()) {
            return Err(format!("{name}: expected {version} from {source}; got {package}"));
        }
    }
    // Whatever comes from the fork is one of the packages it is there for, at the pinned revision.
    let fork = format!("git+{FORK_URL}?rev={FORK_REV}#{FORK_REV}");
    for package in packages {
        let (name, source) = (package.get("name").and_then(Value::as_str).unwrap_or(""), package.get("source").and_then(Value::as_str).unwrap_or(""));
        if !source.contains("outragedevs/craft-libs") {
            continue;
        }
        if source != fork || !(FORK_PACKAGES.contains(&name) || FORK_COMPANIONS.contains(&name)) {
            return Err(format!(
                "{name}: only {} and the crates built with them may come from the mPDF fork, at {FORK_REV}; got {source}",
                FORK_PACKAGES.join(", ")
            ));
        }
    }
    let inspector = one_package("lopdf")?;
    let manifest = root.join("vendor/lopdf/Cargo.toml");
    if inspector.get("version").and_then(Value::as_str) != Some("0.45.0")
        || inspector.get("source") != Some(&Value::Null)
        || inspector.get("manifest_path").and_then(Value::as_str).map(Path::new) != Some(manifest.as_path())
    {
        return Err("lopdf: expected the existing local vendor/lopdf inspector at version 0.45.0".into());
    }
    let nodes = metadata.get("resolve").and_then(|r| r.get("nodes")).and_then(Value::as_array).ok_or("cargo metadata has no resolved nodes")?;
    let shared_id = one_package("craft-pdf")?.get("id").and_then(Value::as_str).ok_or("craft-pdf has no package id")?;
    let node = nodes.iter().find(|n| n.get("id").and_then(Value::as_str) == Some(shared_id)).ok_or("craft-pdf has no resolved node")?;
    let features = node.get("features").and_then(Value::as_array).ok_or("craft-pdf has no resolved features")?;
    let actual: BTreeSet<_> = features.iter().filter_map(Value::as_str).collect();
    let expected: BTreeSet<_> = ["read", "interpret", "raster"].into_iter().collect();
    if !expected.is_subset(&actual) {
        return Err(format!("craft-pdf: expected reader features {expected:?}; got {features:?}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const STORYTOLD: &str =
        "git+https://github.com/storytold/craft-libs?rev=9eb02be84f21898e247daeb2af5827c9fe85a3a0#9eb02be84f21898e247daeb2af5827c9fe85a3a0";
    const FORK: &str =
        "git+https://github.com/outragedevs/craft-libs.git?rev=b5e18e57331c980481aca6f3029ddc40ca434e73#b5e18e57331c980481aca6f3029ddc40ca434e73";

    /// The graph the gate accepts, with `sources` overriding a package's source by name.
    fn metadata(root: &Path, sources: &[(&str, &str)]) -> Value {
        let mut packages: Vec<Value> = PACKAGES
            .iter()
            .map(|&(name, version)| {
                let default = if FORK_PACKAGES.contains(&name) { FORK } else { STORYTOLD };
                let source = sources.iter().find(|(n, _)| *n == name).map_or(default, |(_, s)| *s);
                json!({ "name": name, "version": version, "source": source, "id": name })
            })
            .collect();
        packages.push(
            json!({ "name": "lopdf", "version": "0.45.0", "source": null, "id": "lopdf", "manifest_path": root.join("vendor/lopdf/Cargo.toml") }),
        );
        json!({ "packages": packages, "resolve": { "nodes": [{ "id": "craft-pdf", "features": ["read", "interpret", "raster"] }] } })
    }

    #[test]
    fn the_patched_packages_come_from_the_fork_and_the_rest_from_storytold() {
        let root = Path::new("/repo");
        validate(root, &metadata(root, &[])).unwrap();
    }

    #[test]
    fn a_patched_package_from_storytold_is_refused() {
        let root = Path::new("/repo");
        for name in FORK_PACKAGES {
            let error = validate(root, &metadata(root, &[(name, STORYTOLD)])).unwrap_err();
            assert!(error.starts_with(&format!("{name}: expected")) && error.contains("outragedevs"), "{error}");
        }
    }

    #[test]
    fn only_the_named_packages_may_come_from_the_fork() {
        let root = Path::new("/repo");
        for name in ["craft-pdf", "hayro-jbig2", "hayro-cmap"] {
            let error = validate(root, &metadata(root, &[(name, FORK)])).unwrap_err();
            assert!(error.starts_with(&format!("{name}: expected")), "{error}");
        }
    }

    #[test]
    fn another_fork_revision_or_source_is_refused() {
        let root = Path::new("/repo");
        // Whatever the pinned revision is: this one is no revision of the fork.
        let moved = FORK.replace(FORK_REV, &"0".repeat(FORK_REV.len()));
        assert_ne!(moved, FORK);
        let elsewhere = FORK.replace("outragedevs", "someone");
        for source in [moved.as_str(), elsewhere.as_str()] {
            assert!(validate(root, &metadata(root, &[("hayro-syntax", source)])).is_err(), "{source}");
        }
    }

    /// The crates `craft-image-codecs` is built with come from the fork with it; any other
    /// package from there, or one of them at another revision, is refused.
    #[test]
    fn nothing_else_comes_from_the_fork() {
        let root = Path::new("/repo");
        let with = |name: &str, source: &str| {
            let mut graph = metadata(root, &[]);
            graph["packages"].as_array_mut().unwrap().push(json!({ "name": name, "version": "0.1.0", "source": source, "id": name }));
            validate(root, &graph)
        };
        for name in FORK_COMPANIONS {
            with(name, FORK).unwrap();
            assert!(with(name, &FORK.replace(FORK_REV, &"0".repeat(FORK_REV.len()))).is_err(), "{name} at another revision");
        }
        let error = with("craft-cms", FORK).unwrap_err();
        assert!(error.starts_with("craft-cms: only"), "{error}");
    }

    #[test]
    fn two_copies_of_a_package_are_refused() {
        let root = Path::new("/repo");
        let mut graph = metadata(root, &[]);
        let copy = json!({ "name": "hayro-interpret", "version": "0.7.0", "source": STORYTOLD, "id": "other" });
        graph["packages"].as_array_mut().unwrap().push(copy);
        let error = validate(root, &graph).unwrap_err();
        assert_eq!(error, "hayro-interpret: expected one resolved package, found 2");
    }
}
