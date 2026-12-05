//! Every test that makes a wgpu device holds `crate::gpu()` for its whole run.
//!
//! On Linux without a GPU, wgpu runs on Mesa's lavapipe through the Vulkan loader. In debug
//! builds wgpu names its objects (`vkSetDebugUtilsObjectNameEXT`), and the loader answers that
//! by walking its global list of instances, drivers and devices. Another thread creating or
//! dropping an instance or device at the same moment changes that list under it, and the test
//! binary dies with SIGSEGV inside `libvulkan.so.1`. A test that renders without the lock is
//! enough to bring down all 1900 tests, so this scan names it instead.
//!
//! The scan parses each file with `syn`, so comments and strings that merely mention rendering
//! don't count. A test needs the lock when it, or a function it calls (in its own file or in the
//! shared `support` module), renders: `h.render()`, `set_render_every_step` or the builder's
//! `with_render_every_step` (every later step renders), a renderer built with `.wgpu()` or
//! `.wgpu_setup()`, or a `"ui.screenshot"` request over the control channel (the harness renders
//! to answer it). The lock counts when it is held for the function's whole run: see
//! [`holds_lock`].

use std::collections::BTreeSet;
use std::path::Path;

use syn::visit::Visit;

/// Methods of the harness or its builder that create or use a wgpu device, and how many
/// arguments they take (`PageRenderer::render(request)` is the CPU renderer and
/// `PdfCraftApp::snapshot(view, page, area)` the app's snapshot tool, not these).
const RENDER_METHODS: [(&str, usize); 10] = [
    ("render", 0),
    ("set_render_every_step", 1),
    ("with_render_every_step", 1),
    ("wgpu", 0),
    ("wgpu_setup", 1),
    ("snapshot", 1),
    ("try_snapshot", 1),
    ("snapshot_options", 2),
    ("try_snapshot_options", 2),
    ("debug_open_snapshot", 0),
];

struct Function {
    /// `support` for the shared helpers in `tests/it/support`, else the file's own path.
    scope: String,
    name: String,
    is_test: bool,
    renders: bool,
    /// Calls `gpu()` anywhere, held right or not: a test that reaches one must move it, not add
    /// a second (the mutex is not reentrant).
    takes_lock: bool,
    /// How many times its body calls `gpu()`: a function that holds the lock and calls it again
    /// hangs.
    lock_calls: usize,
    calls: BTreeSet<Call>,
    locked: bool,
}

/// A function named in a body, by its last name; `support` when its path goes through it. Both
/// calls and functions handed on as callbacks (`step_until(&mut h, ready)`) count.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Call {
    support: bool,
    name: String,
}

/// What a function body does: whether it renders, whether it takes the lock, and which plain
/// functions it calls.
#[derive(Default)]
struct Body {
    renders: bool,
    takes_lock: bool,
    lock_calls: usize,
    calls: BTreeSet<Call>,
}

impl<'ast> Visit<'ast> for Body {
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if RENDER_METHODS.iter().any(|(m, args)| call.method == *m && call.args.len() == *args) {
            self.renders = true;
        }
        syn::visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        self.lock_calls += usize::from(is_gpu_call(&syn::Expr::Call(call.clone())));
        syn::visit::visit_expr_call(self, call);
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        // `shot(…)`, `helpers::shot(…)`, `crate::support::shot(…)`, or `shot` handed on as a
        // callback; local variables resolve to no function and drop out.
        if let Some(name) = path.path.segments.last() {
            let support = path.path.segments.iter().any(|s| s.ident == "support");
            self.calls.insert(Call { support, name: name.ident.to_string() });
            // `gpu()` and `flag.then(crate::gpu)` both name it.
            self.takes_lock |= name.ident == "gpu";
        }
        syn::visit::visit_expr_path(self, path);
    }

    fn visit_lit_str(&mut self, text: &'ast syn::LitStr) {
        if text.value() == "ui.screenshot" {
            self.renders = true;
        }
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        // syn keeps a macro's arguments as tokens. Where they are expressions (`assert!`,
        // `format!`), read them, so `assert!(h.render().is_ok())` counts.
        let parser = syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated;
        if let Ok(args) = mac.parse_body_with(parser) {
            for arg in &args {
                self.visit_expr(arg);
            }
        } else {
            // Not expressions (`json!({ … })`): look at its tokens, where comments are gone.
            let tokens: String = mac.tokens.to_string().split_whitespace().collect();
            self.renders |= tokens.contains("\"ui.screenshot\"") || tokens.contains(".render()");
        }
    }
}

/// Every function in a file at any depth, in source order. A helper nested in a test is its own
/// entry, and what it does also counts for the test around it.
struct Functions {
    scope: String,
    found: Vec<Function>,
}

impl<'ast> Visit<'ast> for Functions {
    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        let mut body = Body::default();
        body.visit_block(&f.block);
        self.found.push(Function {
            scope: self.scope.clone(),
            name: f.sig.ident.to_string(),
            is_test: f.attrs.iter().any(|a| a.path().is_ident("test")),
            renders: body.renders,
            takes_lock: body.takes_lock,
            lock_calls: body.lock_calls,
            calls: body.calls,
            locked: holds_lock(f),
        });
        syn::visit::visit_item_fn(self, f);
    }
}

/// Whether a signature names `Harness`: one borrowed, taken or returned outlives the guard.
struct MentionsHarness(bool);

impl<'ast> Visit<'ast> for MentionsHarness {
    fn visit_path_segment(&mut self, segment: &'ast syn::PathSegment) {
        self.0 |= segment.ident == "Harness";
        syn::visit::visit_path_segment(self, segment);
    }
}

/// Whether `f` holds the lock for its whole run: its first statement (after `use` items) is
/// `let _gpu = crate::gpu();` (or `gpu()`), bound to a name, and the guard is not used again
/// (so not dropped, moved or handed anywhere) and stays in scope to the end. Anything before the guard may already have made a device (`Harness::builder().wgpu()`)
/// or a harness that outlives it. Not enough: `let _ = gpu()` or `drop(gpu())`, which release it
/// at once; a guard inside an `if` or a loop; a guard taken only under a condition, which leaves
/// every other way to a render unguarded; and a guard in a function whose signature names
/// `Harness`, because that harness outlives it.
fn holds_lock(f: &syn::ItemFn) -> bool {
    let mut harness = MentionsHarness(false);
    harness.visit_signature(&f.sig);
    if harness.0 {
        return false;
    }
    let Some(syn::Stmt::Local(local)) = f.block.stmts.iter().find(|s| !matches!(s, syn::Stmt::Item(syn::Item::Use(_)))) else {
        return false;
    };
    let syn::Pat::Ident(guard) = strip_type(&local.pat) else {
        return false;
    };
    if !local.init.as_ref().is_some_and(|init| is_gpu_call(&init.expr)) {
        return false;
    }
    let mut uses = GuardUses { guard: guard.ident.to_string(), found: false };
    uses.visit_block(&f.block);
    !uses.found
}

/// Whether a block names the guard after binding it: `drop(guard)`, `let moved = guard;` and
/// anything else that could end it early. Holding it needs no use at all.
struct GuardUses {
    guard: String,
    found: bool,
}

impl<'ast> Visit<'ast> for GuardUses {
    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        self.found |= path.path.is_ident(self.guard.as_str());
        syn::visit::visit_expr_path(self, path);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        // `dbg!(guard)` moves it too: any macro that names it counts.
        let tokens = mac.tokens.to_string();
        self.found |= tokens.split(|c: char| !(c.is_alphanumeric() || c == '_')).any(|t| t == self.guard);
    }
}

fn strip_type(pat: &syn::Pat) -> &syn::Pat {
    match pat {
        syn::Pat::Type(typed) => strip_type(&typed.pat),
        other => other,
    }
}

/// `gpu()` or `crate::gpu()`, called with nothing and not wrapped in anything.
fn is_gpu_call(expr: &syn::Expr) -> bool {
    let syn::Expr::Call(call) = expr else {
        return false;
    };
    call.args.is_empty() && matches!(&*call.func, syn::Expr::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "gpu"))
}

/// A test that would crash or hang over the lock.
#[derive(Debug, PartialEq)]
struct Finding {
    file: String,
    test: String,
    kind: Kind,
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum Kind {
    /// Renders and nothing on its way takes the lock.
    Missing,
    /// Renders, and it or a function it calls takes the lock, just not where it covers the device.
    Misplaced,
    /// Holds the lock and calls a function that takes it again: the mutex is not reentrant, so
    /// the test hangs.
    Relock,
}

/// The tests in `files` (path in `tests/it`, source) that render without holding the lock. Calls
/// resolve to a function of the same name in the caller's file, else in `support`.
fn unlocked(files: &[(String, String)]) -> syn::Result<Vec<Finding>> {
    let mut all = Vec::new();
    for (path, source) in files {
        let scope = if path.starts_with("support/") { "support".to_owned() } else { path.clone() };
        let mut functions = Functions { scope, found: Vec::new() };
        functions.visit_file(&syn::parse_file(source)?);
        all.extend(functions.found);
    }
    let defined: BTreeSet<(String, String)> = all.iter().map(|f| (f.scope.clone(), f.name.clone())).collect();
    let resolve = |from: &Function, call: &Call| -> Option<(String, String)> {
        let local = (from.scope.clone(), call.name.clone());
        let shared = ("support".to_owned(), call.name.clone());
        if !call.support && defined.contains(&local) { Some(local) } else { defined.contains(&shared).then_some(shared) }
    };
    let key = |f: &Function| (f.scope.clone(), f.name.clone());
    // Functions that render and leave the lock to their caller, grown until nothing changes.
    let mut needs: BTreeSet<(String, String)> = all.iter().filter(|f| !f.locked && f.renders).map(key).collect();
    loop {
        let more: Vec<(String, String)> = all
            .iter()
            .filter(|f| !f.locked && !needs.contains(&key(f)))
            .filter(|f| f.calls.iter().filter_map(|c| resolve(f, c)).any(|k| k != key(f) && needs.contains(&k)))
            .map(key)
            .collect();
        if more.is_empty() {
            break;
        }
        needs.extend(more);
    }
    // Whether anything reached from `todo` calls `gpu()` at all.
    let reaches_lock = |mut todo: Vec<(String, String)>| {
        let mut seen = BTreeSet::new();
        while let Some(k) = todo.pop() {
            if !seen.insert(k.clone()) {
                continue;
            }
            for f in all.iter().filter(|f| key(f) == k) {
                if f.takes_lock {
                    return true;
                }
                todo.extend(f.calls.iter().filter_map(|c| resolve(f, c)));
            }
        }
        false
    };
    let callees = |f: &Function| f.calls.iter().filter_map(|c| resolve(f, c)).filter(|k| *k != key(f)).collect::<Vec<_>>();
    let mut out: Vec<Finding> = all
        .iter()
        .filter(|f| f.is_test)
        .filter_map(|f| {
            let kind = if needs.contains(&key(f)) {
                if reaches_lock(vec![key(f)]) { Kind::Misplaced } else { Kind::Missing }
            } else if f.locked && (f.lock_calls > 1 || reaches_lock(callees(f))) {
                Kind::Relock
            } else {
                return None;
            };
            Some(Finding { file: f.scope.clone(), test: f.name.clone(), kind })
        })
        .collect();
    out.dedup();
    Ok(out)
}

/// The `.rs` files under `dir`, as (path relative to `root`, source).
fn sources(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(root, &path, out);
        } else if path.extension().is_some_and(|e| e == "rs") && path.file_name().is_none_or(|n| n != "gpu_lock.rs") {
            let relative = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            out.push((relative, std::fs::read_to_string(&path).unwrap()));
        }
    }
}

#[test]
fn every_test_that_renders_holds_the_gpu_lock() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/it");
    let mut files = Vec::new();
    sources(&root, &root, &mut files);
    assert!(files.len() > 50, "the scan reads the test files ({} found in {})", files.len(), root.display());
    assert!(files.iter().any(|(p, _)| p.starts_with("support/")), "the scan reads the shared support module");
    let findings = unlocked(&files).unwrap_or_else(|e| panic!("the test files parse: {e}"));
    let lines: Vec<String> = findings
        .iter()
        .map(|f| {
            let fix = match f.kind {
                Kind::Missing => "renders with no lock: make `let _gpu = crate::gpu();` its first statement",
                Kind::Misplaced => {
                    "renders, and takes the lock where it doesn't cover the device (a later statement, a branch, \
                     a guard used again, or a helper that borrows the harness): move that lock to the test's first \
                     statement; don't add a second one, the mutex is not reentrant"
                }
                Kind::Relock => "holds the lock and calls a function that takes it again, so it hangs: keep one of the two",
            };
            format!("{}::{} {fix}", f.file, f.test)
        })
        .collect();
    assert!(
        lines.is_empty(),
        "these tests don't hold the GPU lock exactly once for their whole run; without it they can crash the \
         whole test binary in the Vulkan loader (see tests/it/gpu_lock.rs):\n{}",
        lines.join("\n")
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
fn inside_a_macro() {
    let mut h = harness();
    assert!(h.render().is_ok());
}

#[test]
fn every_step_renders() {
    let mut h = harness();
    h.set_render_every_step(true);
    h.run_steps(2);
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
fn lock_only_under_a_condition() {
    let shots = std::env::var_os("SHOTS").is_some();
    let _gpu = shots.then(crate::gpu);
    let mut h = harness();
    if std::env::var_os("OTHER").is_some() { h.render().unwrap(); }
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
fn device_before_the_lock() {
    let builder = Harness::builder().wgpu();
    let _gpu = crate::gpu();
    let mut h = builder.build();
}

#[test]
fn guard_dropped_before_the_render() {
    let _gpu = crate::gpu();
    let mut h = harness();
    drop(_gpu);
    h.render().unwrap();
}

mod helpers {
    pub fn module_shot(h: &mut Harness<'static, App>) {
        h.render().unwrap();
    }
}

#[test]
fn through_a_module_path() {
    let mut h = harness();
    helpers::module_shot(&mut h);
}

#[test]
fn lock_after_a_use() {
    use std::fmt::Write;
    let _gpu = crate::gpu();
    let mut h = harness();
    h.render().unwrap();
}

#[test]
fn through_the_support_module() {
    let mut h = harness();
    crate::support::support_shot(&mut h);
}

#[test]
fn through_an_imported_support_helper() {
    let mut h = harness();
    support_shot(&mut h);
}

#[test]
fn builder_renders_every_step() {
    let mut h = Harness::builder().with_render_every_step(true).build();
    h.run_steps(1);
}

#[test]
fn screenshot_inside_json() {
    let (mut h, c) = harness();
    send(&c, json!({ "method": "ui.screenshot" }));
}

#[test]
fn snapshot_of_the_harness() {
    let mut h = harness();
    h.snapshot("current");
}

#[test]
fn locks_twice() {
    let _gpu = crate::gpu();
    locked_run(1);
}

#[test]
fn guard_moved_and_dropped() {
    let guard = crate::gpu();
    let mut h = harness();
    let moved = guard;
    drop(moved);
    h.render().unwrap();
}

#[test]
fn locks_twice_in_itself() {
    let _gpu = crate::gpu();
    let mut h = harness();
    let _again = crate::gpu();
    h.render().unwrap();
}

#[test]
fn guard_moved_by_a_macro() {
    let guard = crate::gpu();
    let mut h = harness();
    dbg!(guard);
    h.render().unwrap();
}

fn screenshot_is_ready(h: &mut Harness<'static, App>) -> bool {
    h.render().is_ok()
}

#[test]
fn rendering_callback() {
    let mut h = harness();
    step_until(&mut h, screenshot_is_ready);
}

#[test]
fn only_a_comment_mentions_rendering() {
    // Do not call h.render() here, and no "wgpu()" either.
    let mut h = harness();
    h.run_steps(1);
    h.state_mut().snapshot(0, 0, [0.0; 4]);
}
"#;
    let support = r#"
pub fn support_shot(h: &mut Harness<'static, App>) {
    h.render().unwrap();
}
"#;
    let files = [("a.rs".to_owned(), source.to_owned()), ("support/mod.rs".to_owned(), support.to_owned())];
    let findings = unlocked(&files).unwrap();
    let tests: Vec<&str> = findings.iter().map(|f| f.test.as_str()).collect();
    assert_eq!(
        tests,
        [
            "eager_renderer",
            "direct",
            "inside_a_macro",
            "every_step_renders",
            "through_a_helper",
            "screenshot_over_the_channel",
            "helper_locks_a_borrowed_harness",
            "lock_only_under_a_condition",
            "lock_only_around_the_shot",
            "lock_after_the_harness",
            "lock_dropped_at_once",
            "lock_commented_out",
            "device_before_the_lock",
            "guard_dropped_before_the_render",
            "through_a_module_path",
            "through_the_support_module",
            "through_an_imported_support_helper",
            "builder_renders_every_step",
            "screenshot_inside_json",
            "snapshot_of_the_harness",
            "locks_twice",
            "guard_moved_and_dropped",
            "locks_twice_in_itself",
            "guard_moved_by_a_macro",
            "rendering_callback",
        ]
    );
    // Where a lock exists but covers nothing, the fix is to move it: a second one would deadlock.
    let misplaced: Vec<&str> = findings.iter().filter(|f| f.kind == Kind::Misplaced).map(|f| f.test.as_str()).collect();
    assert_eq!(
        misplaced,
        [
            "helper_locks_a_borrowed_harness",
            "lock_only_under_a_condition",
            "lock_only_around_the_shot",
            "lock_after_the_harness",
            "lock_dropped_at_once",
            "device_before_the_lock",
            "guard_dropped_before_the_render",
            "guard_moved_and_dropped",
            "guard_moved_by_a_macro",
        ]
    );
    let relock: Vec<&str> = findings.iter().filter(|f| f.kind == Kind::Relock).map(|f| f.test.as_str()).collect();
    assert_eq!(relock, ["locks_twice", "locks_twice_in_itself"]);
}
