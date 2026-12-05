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
//! or a renderer built eagerly with `.wgpu()`. A function that takes the lock itself, at the top
//! of its body and before its harness, covers what it calls.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// What makes the harness create or use a wgpu device.
const RENDERS: [&str; 3] = [".render()", "\"ui.screenshot\"", ".wgpu()"];

/// Whether a function holds the lock for as long as its harness lives. The guard must be bound to
/// a local (`let _gpu = crate::gpu();`, or `let _gpu = flag.then(crate::gpu);` when the rendering
/// is gated by the same flag) as a statement of the function's own block, before its harness
/// (`let mut h`, `let (mut h, c)`). `let _ = gpu()` and `drop(gpu())` release it at once; a guard
/// inside an `if` or a loop, or one declared after the harness, is dropped first while the
/// harness still owns the device it destroys later. A function whose signature mentions
/// `Harness` borrows, takes or returns one that outlives its guard, so its lock covers nothing.
/// `builder.wgpu()` is not a lock.
fn locks(body: &str) -> bool {
    let signature = body.split('{').next().unwrap_or_default();
    if signature.contains("Harness") {
        return false;
    }
    let mut code = Code::default();
    let mut depth = 0usize;
    for line in body.lines() {
        let trimmed = line.trim_start();
        if depth == 1 {
            if let Some((binding, value)) = trimmed.strip_prefix("let ").and_then(|rest| rest.split_once('=')) {
                let binding = binding.trim().trim_start_matches("mut ").trim();
                let value = value.split("//").next().unwrap_or_default();
                let guard = calls(value, "gpu") || value.contains("then(gpu)") || value.contains("then(crate::gpu)");
                if guard && binding != "_" {
                    return true;
                }
            }
            if ["let mut h ", "let h ", "let (mut h,", "let (h,"].iter().any(|p| trimmed.starts_with(p)) {
                return false;
            }
        }
        let (open, close) = code.braces(line);
        depth = (depth + open).saturating_sub(close);
    }
    false
}

/// Counts the braces of Rust code line by line, skipping string and char literals and `//`
/// comments, so `"{not json"` in a test does not end a function's body somewhere else. A string
/// left open at the end of a line (a multi-line literal) carries over to the next.
#[derive(Default)]
struct Code {
    string: bool,
    raw: Option<usize>,
}

impl Code {
    fn braces(&mut self, line: &str) -> (usize, usize) {
        let chars: Vec<char> = line.chars().collect();
        let (mut open, mut close, mut i) = (0, 0, 0);
        while let Some(&c) = chars.get(i) {
            if let Some(hashes) = self.raw {
                if c == '"' && (1..=hashes).all(|k| chars.get(i + k) == Some(&'#')) {
                    self.raw = None;
                    i += hashes;
                }
            } else if self.string {
                match c {
                    '\\' => i += 1,
                    '"' => self.string = false,
                    _ => {}
                }
            } else {
                let prev = i.checked_sub(1).and_then(|j| chars.get(j)).copied();
                let starts_word = !matches!(prev, Some(p) if (p.is_alphanumeric() || p == '_') && p != 'b');
                match c {
                    '/' if chars.get(i + 1) == Some(&'/') => break,
                    '"' => self.string = true,
                    'r' if starts_word => {
                        let hashes = chars[i + 1..].iter().take_while(|&&h| h == '#').count();
                        if chars.get(i + 1 + hashes) == Some(&'"') {
                            self.raw = Some(hashes);
                            i += 1 + hashes;
                        }
                    }
                    // 'x' and '\x': a char literal, not a lifetime.
                    '\'' if chars.get(i + 2) == Some(&'\'') => i += 2,
                    '\'' if chars.get(i + 1) == Some(&'\\') => {
                        i += 2 + chars[i + 2..].iter().take_while(|&&q| q != '\'').count();
                    }
                    '{' => open += 1,
                    '}' => close += 1,
                    _ => {}
                }
            }
            i += 1;
        }
        (open, close)
    }
}

struct Function {
    name: String,
    is_test: bool,
    body: String,
}

/// Splits a file into its functions at any depth (a helper nested in a test is its own entry,
/// and its text is also part of the test's body).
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
        let mut code = Code::default();
        let mut depth = 0usize;
        let mut opened = false;
        let mut body = String::new();
        for l in &lines[i..] {
            body.push_str(l);
            body.push('\n');
            let (open, close) = code.braces(l);
            opened |= open > 0;
            depth = (depth + open).saturating_sub(close);
            if opened && depth == 0 {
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
fn shot(h: &mut Harness<'static, App>) {
    h.render().unwrap();
}

fn locked_helper(h: &mut Harness<'static, App>) {
    let _gpu = crate::gpu();
    h.render().unwrap();
}

fn locked_run(kind: u8) {
    let _gpu = crate::gpu();
    let mut h = harness();
    h.render().unwrap();
}

fn eager(pages: usize) -> Harness<'static, App> {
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
fn helper_locks_a_borrowed_harness() {
    let mut h = harness();
    locked_helper(&mut h);
}

#[test]
fn helper_owns_its_harness() {
    locked_run(0);
}

#[test]
fn gated_lock() {
    let shots = std::env::var_os("SHOTS").is_some();
    let _gpu = shots.then(crate::gpu);
    let mut h = harness();
    if shots { h.render().unwrap(); }
}

#[test]
fn braces_in_strings_and_chars() {
    let mut app = App::new();
    app.restore("{not json");
    assert_eq!('{', '{');
}

#[test]
fn lock_only_around_the_shot() {
    let mut h = harness();
    if let Ok(dir) = std::env::var("SHOTS") {
        let _gpu = crate::gpu();
        h.render().unwrap();
    }
}

#[test]
fn lock_after_the_harness() {
    let mut h = harness();
    let _gpu = crate::gpu();
    h.render().unwrap();
}

#[test]
fn lock_dropped_at_once() {
    drop(crate::gpu());
    let _ = crate::gpu();
    let mut h = harness();
    h.render().unwrap();
}

#[test]
fn lock_commented_out() {
    // let _gpu = crate::gpu();
    let mut h = harness();
    h.render().unwrap();
}

#[test]
fn no_rendering() {
    let mut h = harness();
    h.run_steps(2);
    h.snapshot_tool();
}
"#;
    assert_eq!(
        unlocked(source),
        [
            "eager_renderer",
            "direct",
            "through_a_helper",
            "screenshot_over_the_channel",
            "helper_locks_a_borrowed_harness",
            "lock_only_around_the_shot",
            "lock_after_the_harness",
            "lock_dropped_at_once",
            "lock_commented_out",
        ]
    );
}
