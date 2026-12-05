//! Every test that makes a wgpu device holds `crate::gpu()` for its whole run.
//!
//! On Linux without a GPU, wgpu runs on Mesa's lavapipe through the Vulkan loader. In debug
//! builds wgpu names its objects (`vkSetDebugUtilsObjectNameEXT`), and the loader answers that
//! by walking its global list of instances, drivers and devices. Another thread creating or
//! dropping an instance or device at the same moment changes that list under it, and the test
//! binary dies with SIGSEGV inside `libvulkan.so.1`. A test that renders without the lock is
//! enough to bring down all 1900 tests, so this scan names it instead.
//!
//! A test needs the lock when it, or a function in the same file that it calls, renders:
//! `h.render()`, a `ui.screenshot` over the control channel (the harness renders to answer it),
//! or a renderer built eagerly with `.wgpu()`. A function that takes the lock itself covers
//! what it calls.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// What makes the harness create or use a wgpu device.
const RENDERS: [&str; 3] = [".render()", "\"ui.screenshot\"", ".wgpu()"];

/// Whether a function takes the lock: `crate::gpu()`, `gpu()`, or `flag.then(crate::gpu)` when
/// the rendering is gated by the same flag. `builder.wgpu()` is not a lock.
fn locks(body: &str) -> bool {
    calls(body, "gpu") || body.contains("then(gpu)") || body.contains("then(crate::gpu)")
}

struct Function {
    name: String,
    is_test: bool,
    body: String,
}

/// Splits a file into its functions at any depth (a helper nested in a test is its own entry,
/// and its text is also part of the test's body). Brace counting ignores braces in strings and
/// comments well enough for this code base: a mismatch only shifts where a body ends.
fn functions(source: &str) -> Vec<Function> {
    let lines: Vec<&str> = source.lines().collect();
    let mut found = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix("fn ").or_else(|| trimmed.strip_prefix("pub fn ")).or_else(|| trimmed.strip_prefix("pub(crate) fn "))
        else {
            continue;
        };
        let name: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        if name.is_empty() {
            continue;
        }
        let is_test = lines[..i].iter().rev().map(|l| l.trim()).take_while(|l| l.starts_with("#[") || l.starts_with("///")).any(|l| l == "#[test]");
        let mut depth = 0i32;
        let mut opened = false;
        let mut body = String::new();
        for l in &lines[i..] {
            body.push_str(l);
            body.push('\n');
            for c in l.chars() {
                match c {
                    '{' => {
                        depth += 1;
                        opened = true;
                    }
                    '}' => depth -= 1,
                    _ => {}
                }
            }
            if opened && depth <= 0 {
                break;
            }
        }
        found.push(Function { name, is_test, body });
    }
    found
}

/// Whether `body` calls the function `name` (not a method of that name).
fn calls(body: &str, name: &str) -> bool {
    let pattern = format!("{name}(");
    body.match_indices(&pattern).any(|(at, _)| {
        let before = body[..at].chars().next_back();
        // `fn name(` is the definition, `.name(` a method, `x_name(` another function.
        !matches!(before, Some(c) if c.is_alphanumeric() || c == '_' || c == '.') && !body[..at].ends_with("fn ")
    })
}

/// The tests in `source` that render without holding the lock.
fn unlocked(source: &str) -> Vec<String> {
    let all = functions(source);
    let locked = |f: &Function| locks(&f.body);
    // Functions that render and leave the lock to their caller, grown until nothing changes.
    let mut needs: BTreeSet<String> =
        all.iter().filter(|f| !locked(f) && RENDERS.iter().any(|r| f.body.contains(r))).map(|f| f.name.clone()).collect();
    loop {
        let more: Vec<String> = all
            .iter()
            .filter(|f| !locked(f) && !needs.contains(&f.name) && needs.iter().any(|n| *n != f.name && calls(&f.body, n)))
            .map(|f| f.name.clone())
            .collect();
        if more.is_empty() {
            break;
        }
        needs.extend(more);
    }
    let mut out: Vec<String> = all.iter().filter(|f| f.is_test && needs.contains(&f.name)).map(|f| f.name.clone()).collect();
    out.dedup();
    out
}

#[test]
fn every_test_that_renders_holds_the_gpu_lock() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/it");
    let mut missing: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut scanned = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "rs") || path.file_name().is_some_and(|n| n == "gpu_lock.rs") {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        scanned += 1;
        let tests = unlocked(&source);
        if !tests.is_empty() {
            missing.insert(path.file_name().unwrap().to_string_lossy().into_owned(), tests);
        }
    }
    assert!(scanned > 50, "the scan reads the test files ({scanned} found in {})", dir.display());
    assert!(
        missing.is_empty(),
        "these tests render without `let _gpu = crate::gpu();` before their harness, so they can crash \
         the whole test binary in the Vulkan loader (see tests/it/gpu_lock.rs): {missing:#?}"
    );
}

/// The scan itself: what it must flag and what it must let pass.
#[test]
fn the_gpu_lock_scan_follows_helpers_and_accepts_locks() {
    let source = r#"
fn shot(h: &mut H) {
    h.render().unwrap();
}

fn locked_helper(h: &mut H) {
    let _gpu = crate::gpu();
    h.render().unwrap();
}

fn eager(pages: usize) -> H {
    let mut builder = Harness::builder();
    if std::env::var_os("SNAPSHOT").is_some() {
        builder = builder.wgpu();
    }
    builder.build()
}

#[test]
fn eager_renderer() {
    let h = eager(3);
}

#[test]
fn direct() {
    let mut h = harness();
    h.render().unwrap();
}

#[test]
fn through_a_helper() {
    let mut h = harness();
    shot(&mut h);
}

#[test]
fn screenshot_over_the_channel() {
    let (mut h, c) = harness();
    ok(&mut h, &c, "ui.screenshot", json!({}));
}

#[test]
fn holds_the_lock() {
    let _gpu = crate::gpu();
    let mut h = harness();
    shot(&mut h);
}

#[test]
fn helper_holds_the_lock() {
    let mut h = harness();
    locked_helper(&mut h);
}

#[test]
fn gated_lock() {
    let shots = std::env::var_os("SHOTS").is_some();
    let _gpu = shots.then(crate::gpu);
    let mut h = harness();
    if shots { h.render().unwrap(); }
}

#[test]
fn no_rendering() {
    let mut h = harness();
    h.run_steps(2);
    h.snapshot_tool();
}
"#;
    assert_eq!(unlocked(source), ["eager_renderer", "direct", "through_a_helper", "screenshot_over_the_channel"]);
}
