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
//! don't count. A test needs the lock when it, or a function in the same file that it calls,
//! renders: `h.render()`, `set_render_every_step` (every later step renders), a renderer built
//! with `.wgpu()` or `.wgpu_setup()`, or a `"ui.screenshot"` request over the control channel
//! (the harness renders to answer it). The lock counts when it is held for as long as the
//! harness lives: see [`holds_lock`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use syn::visit::Visit;

/// Methods of the harness or its builder that create or use a wgpu device, and how many
/// arguments they take (`PageRenderer::render(request)` is the CPU renderer, not this).
const RENDER_METHODS: [(&str, usize); 4] = [("render", 0), ("set_render_every_step", 1), ("wgpu", 0), ("wgpu_setup", 1)];

struct Function {
    name: String,
    is_test: bool,
    renders: bool,
    calls: BTreeSet<String>,
    locked: bool,
}

/// What a function body does: whether it renders, and which plain functions it calls.
#[derive(Default)]
struct Body {
    renders: bool,
    calls: BTreeSet<String>,
}

impl<'ast> Visit<'ast> for Body {
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if RENDER_METHODS.iter().any(|(m, args)| call.method == *m && call.args.len() == *args) {
            self.renders = true;
        }
        syn::visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(path) = &*call.func
            && let Some(name) = path.path.get_ident()
        {
            self.calls.insert(name.to_string());
        }
        syn::visit::visit_expr_call(self, call);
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
        }
    }
}

/// Every function in a file at any depth, in source order. A helper nested in a test is its own
/// entry, and what it does also counts for the test around it.
#[derive(Default)]
struct Functions(Vec<Function>);

impl<'ast> Visit<'ast> for Functions {
    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        let mut body = Body::default();
        body.visit_block(&f.block);
        self.0.push(Function {
            name: f.sig.ident.to_string(),
            is_test: f.attrs.iter().any(|a| a.path().is_ident("test")),
            renders: body.renders,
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

/// Whether `f` holds the lock for as long as its harness lives: a statement of its own block,
/// `let _gpu = crate::gpu();` (or `gpu()`), bound to a name and before the harness (`let mut h`,
/// `let (mut h, c)`). Not enough: `let _ = gpu()` or `drop(gpu())`, which release it at once; a
/// guard inside an `if` or a loop, or one declared after the harness, which is dropped while the
/// harness still owns the device it destroys later; a guard taken only under a condition, which
/// leaves every other way to a render unguarded; and a guard in a function whose signature names
/// `Harness`, because that harness outlives it.
fn holds_lock(f: &syn::ItemFn) -> bool {
    let mut harness = MentionsHarness(false);
    harness.visit_signature(&f.sig);
    if harness.0 {
        return false;
    }
    for stmt in &f.block.stmts {
        let syn::Stmt::Local(local) = stmt else {
            continue;
        };
        if binds_harness(&local.pat) {
            return false;
        }
        if local.init.as_ref().is_some_and(|init| is_gpu_call(&init.expr)) && !is_wild(&local.pat) {
            return true;
        }
    }
    false
}

/// `gpu()` or `crate::gpu()`, called with nothing and not wrapped in anything.
fn is_gpu_call(expr: &syn::Expr) -> bool {
    let syn::Expr::Call(call) = expr else {
        return false;
    };
    call.args.is_empty() && matches!(&*call.func, syn::Expr::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "gpu"))
}

fn binds_harness(pat: &syn::Pat) -> bool {
    match pat {
        syn::Pat::Ident(binding) => binding.ident == "h",
        syn::Pat::Tuple(tuple) => tuple.elems.iter().any(binds_harness),
        syn::Pat::Type(typed) => binds_harness(&typed.pat),
        _ => false,
    }
}

fn is_wild(pat: &syn::Pat) -> bool {
    match pat {
        syn::Pat::Wild(_) => true,
        syn::Pat::Type(typed) => is_wild(&typed.pat),
        _ => false,
    }
}

/// The tests in `source` that render without holding the lock.
fn unlocked(source: &str) -> syn::Result<Vec<String>> {
    let mut functions = Functions::default();
    functions.visit_file(&syn::parse_file(source)?);
    let all = functions.0;
    // Functions that render and leave the lock to their caller, grown until nothing changes.
    let mut needs: BTreeSet<String> = all.iter().filter(|f| !f.locked && f.renders).map(|f| f.name.clone()).collect();
    loop {
        let more: Vec<String> = all
            .iter()
            .filter(|f| !f.locked && !needs.contains(&f.name) && f.calls.iter().any(|c| *c != f.name && needs.contains(c)))
            .map(|f| f.name.clone())
            .collect();
        if more.is_empty() {
            break;
        }
        needs.extend(more);
    }
    let mut out: Vec<String> = all.iter().filter(|f| f.is_test && needs.contains(&f.name)).map(|f| f.name.clone()).collect();
    out.dedup();
    Ok(out)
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
        let tests = unlocked(&source).unwrap_or_else(|e| panic!("{} parses: {e}", path.display()));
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
fn only_a_comment_mentions_rendering() {
    // Do not call h.render() here, and no "wgpu()" either.
    let mut h = harness();
    h.run_steps(1);
    h.state_mut().snapshot(0, 0, [0.0; 4]);
}
"#;
    assert_eq!(
        unlocked(source).unwrap(),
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
        ]
    );
}
