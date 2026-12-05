//! Every test in `tests/it` that makes a wgpu device holds `crate::gpu()` for its whole run.
//!
//! The rule: a test that renders takes `let _gpu = crate::gpu();` as its first statement.
//!
//! This scan is a guard, not a proof. It recognises the harness idioms this repository uses and
//! catches a lock that is missing, misplaced or taken twice in them. Known blind spots, which no
//! test here uses:
//! - a module imported under another name (`use crate::support as helpers;`, then
//!   `helpers::shot(…)`);
//! - two nested helpers with the same name in one module (calls to that name reach both);
//! - a renderer built directly (`.renderer(WgpuTestRenderer::new())`) instead of `.wgpu()`;
//! - a type alias for `Harness` or `HarnessBuilder` in a helper's signature.
//!
//! Code written in one of those shapes needs the lock by the rule above, whether or not the scan
//! notices.
//!
//! This is its own test binary, so `cargo test` runs it, and stops on its failure, before the
//! `it` binary whose tests it checks: an unlocked test there can kill that binary before any
//! check inside it reports a name.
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

use std::collections::{BTreeMap, BTreeSet};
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
    /// The file, relative to `tests/it`, for messages.
    file: String,
    /// Its module path in the test crate: `viewer`, `support`, `editing::helpers`.
    module: Vec<String>,
    name: String,
    /// An associated function (`impl Case { fn capture() }`): reached only by a path through its
    /// type, `Case::capture` or `Self::capture`, never by a plain name.
    assoc: bool,
    is_test: bool,
    renders: bool,
    /// Calls `gpu()` anywhere, held right or not: a test that reaches one must move it, not add
    /// a second (the mutex is not reentrant).
    takes_lock: bool,
    /// How many times its body names `gpu`, called or handed on (`flag.then(crate::gpu)`): a
    /// function that holds the lock and takes it again hangs.
    lock_calls: usize,
    calls: BTreeSet<Call>,
    locked: bool,
}

/// A function named in a body: the modules its path names (`crate`, `self` and `super` left out)
/// and its name. Both calls and functions handed on as callbacks (`step_until(&mut h, ready)`)
/// count.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Call {
    path: Vec<String>,
    name: String,
}

/// What a function body does: whether it renders, whether it takes the lock, and which plain
/// functions it calls.
#[derive(Default)]
struct Body {
    /// The names imported in scope (`use crate::gpu as lock;`), so `lock()` counts as `gpu()`.
    renames: BTreeMap<String, Call>,
    /// The type of the `impl` around it, which `Self::` names.
    self_ty: Option<String>,
    renders: bool,
    takes_lock: bool,
    lock_calls: usize,
    calls: BTreeSet<Call>,
}

impl<'ast> Visit<'ast> for Body {
    // A function or impl nested in the body is its own entry, reached through its calls: what it
    // does is not this function's.
    fn visit_item_fn(&mut self, _: &'ast syn::ItemFn) {}

    fn visit_item_impl(&mut self, _: &'ast syn::ItemImpl) {}

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if RENDER_METHODS.iter().any(|(m, args)| call.method == *m && call.args.len() == *args) {
            self.renders = true;
        }
        syn::visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        let segments: Vec<&syn::PathSegment> = path.path.segments.iter().collect();
        // `Harness::render(&mut h)` or `.map(Harness::render)`: the method named through its type.
        if let [.., ty, method] = segments[..]
            && (ty.ident == "Harness" || ty.ident == "HarnessBuilder")
            && RENDER_METHODS.iter().any(|(m, _)| method.ident == *m)
        {
            self.renders = true;
        }
        // `shot(…)`, `helpers::shot(…)`, `crate::support::shot(…)`, or `shot` handed on as a
        // callback; local variables resolve to no function and drop out.
        if let Some((name, modules)) = segments.split_last() {
            let path = modules
                .iter()
                .map(|s| s.ident.to_string())
                .map(|m| if m == "Self" { self.self_ty.clone().unwrap_or(m) } else { m })
                .filter(|m| !matches!(m.as_str(), "crate" | "self" | "super"));
            let mut call = Call { path: path.collect(), name: name.ident.to_string() };
            if let Some(imported) = imported(&self.renames, &call) {
                call = imported;
            }
            // `gpu()` and `flag.then(crate::gpu)` both name it.
            self.takes_lock |= call.name == "gpu";
            self.lock_calls += usize::from(call.name == "gpu");
            self.calls.insert(call);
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

/// Every function in a file at any depth, in source order, associated functions included. A
/// helper nested in a test is its own entry, reached from the test through its calls.
struct Functions {
    file: String,
    module: Vec<String>,
    found: Vec<Function>,
    /// The names imported in scope, innermost last: `use crate::support::shot as capture;` makes
    /// `capture` name `shot` in its module or block.
    renames: Vec<BTreeMap<String, Call>>,
    /// The type of the `impl` being read.
    self_ty: Option<String>,
}

/// The names the `use` items of one module or block bring in (not those of nested items).
fn scope_renames<'a>(items: impl Iterator<Item = &'a syn::Item>) -> BTreeMap<String, Call> {
    let mut out = BTreeMap::new();
    for item in items {
        if let syn::Item::Use(u) = item {
            renames(&u.tree, &mut Vec::new(), &mut out);
        }
    }
    out
}

/// Records the names a `use` tree brings in (plain or `as`), under the modules before them.
fn renames(tree: &syn::UseTree, prefix: &mut Vec<String>, out: &mut BTreeMap<String, Call>) {
    match tree {
        syn::UseTree::Path(p) => {
            prefix.push(p.ident.to_string());
            renames(&p.tree, prefix, out);
            prefix.pop();
        }
        syn::UseTree::Rename(r) => {
            let path = prefix.iter().filter(|m| !matches!(m.as_str(), "crate" | "self" | "super")).cloned().collect();
            out.insert(r.rename.to_string(), Call { path, name: r.ident.to_string() });
        }
        syn::UseTree::Group(g) => {
            for item in &g.items {
                renames(item, prefix, out);
            }
        }
        syn::UseTree::Name(n) if !prefix.is_empty() => {
            let path = prefix.iter().filter(|m| !matches!(m.as_str(), "crate" | "self" | "super")).cloned().collect();
            out.insert(n.ident.to_string(), Call { path, name: n.ident.to_string() });
        }
        syn::UseTree::Name(_) | syn::UseTree::Glob(_) => {}
    }
}

/// What a plain name means where it is imported: `capture` after `use crate::b::capture;` or
/// `use crate::b::shot as capture;` is `b::shot`. None for a path or a name not imported.
fn imported(names: &BTreeMap<String, Call>, call: &Call) -> Option<Call> {
    call.path.is_empty().then(|| names.get(&call.name).cloned()).flatten()
}

impl<'ast> Visit<'ast> for Functions {
    fn visit_file(&mut self, file: &'ast syn::File) {
        self.renames.push(scope_renames(file.items.iter()));
        syn::visit::visit_file(self, file);
        self.renames.pop();
    }

    fn visit_item_mod(&mut self, m: &'ast syn::ItemMod) {
        // A module sees its own `use` items, not its parent's.
        let items = m.content.iter().flat_map(|(_, items)| items.iter());
        self.renames.push(scope_renames(items));
        self.module.push(m.ident.to_string());
        syn::visit::visit_item_mod(self, m);
        self.module.pop();
        self.renames.pop();
    }

    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        let in_scope = self.add(&f.attrs, &f.sig, &f.block, false);
        self.renames.push(in_scope);
        syn::visit::visit_item_fn(self, f);
        self.renames.pop();
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let outer = self.self_ty.take();
        if let syn::Type::Path(ty) = &*item.self_ty {
            self.self_ty = ty.path.segments.last().map(|s| s.ident.to_string());
        }
        syn::visit::visit_item_impl(self, item);
        self.self_ty = outer;
    }

    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        let in_scope = self.add(&f.attrs, &f.sig, &f.block, true);
        self.renames.push(in_scope);
        syn::visit::visit_impl_item_fn(self, f);
        self.renames.pop();
    }
}

impl Functions {
    /// Records one function, and returns the names imported in its body's scope.
    fn add(&mut self, attrs: &[syn::Attribute], sig: &syn::Signature, block: &syn::Block, assoc: bool) -> BTreeMap<String, Call> {
        // Its body's `use` items over those around it.
        let mut in_scope = self.renames.last().cloned().unwrap_or_default();
        in_scope.extend(scope_renames(block.stmts.iter().filter_map(|s| match s {
            syn::Stmt::Item(item) => Some(item),
            _ => None,
        })));
        let self_ty = if assoc { self.self_ty.clone() } else { None };
        let mut body = Body { renames: in_scope.clone(), self_ty: self_ty.clone(), ..Body::default() };
        body.visit_block(block);
        let mut module = self.module.clone();
        module.extend(self_ty);
        self.found.push(Function {
            file: self.file.clone(),
            module,
            name: sig.ident.to_string(),
            assoc,
            is_test: !assoc && attrs.iter().any(|a| a.path().is_ident("test")),
            renders: body.renders,
            takes_lock: body.takes_lock,
            lock_calls: body.lock_calls,
            calls: body.calls,
            locked: holds_lock(sig, block, &in_scope),
        });
        in_scope
    }
}

/// Whether a signature names `Harness` or `HarnessBuilder`: one borrowed, taken or returned
/// outlives the guard (a builder made with `.wgpu()` already holds its device).
struct MentionsHarness(bool);

impl<'ast> Visit<'ast> for MentionsHarness {
    fn visit_path_segment(&mut self, segment: &'ast syn::PathSegment) {
        self.0 |= segment.ident == "Harness" || segment.ident == "HarnessBuilder";
        syn::visit::visit_path_segment(self, segment);
    }
}

/// Whether `f` holds the lock for its whole run: its first statement (after `use` items) is
/// `let _gpu = crate::gpu();` (or `gpu()`), bound to a name, and the guard is not used again
/// (so not dropped, moved or handed anywhere) and stays in scope to the end. Anything before the
/// guard may already have made a device (`Harness::builder().wgpu()`) or a harness that outlives
/// it. Not enough: `let _ = gpu()` or `drop(gpu())`, which release it
/// at once; a guard inside an `if` or a loop; a guard taken only under a condition, which leaves
/// every other way to a render unguarded; and a guard in a function whose signature names
/// `Harness`, because that harness outlives it.
fn holds_lock(sig: &syn::Signature, block: &syn::Block, names: &BTreeMap<String, Call>) -> bool {
    let mut harness = MentionsHarness(false);
    harness.visit_signature(sig);
    if harness.0 {
        return false;
    }
    let Some(syn::Stmt::Local(local)) = block.stmts.iter().find(|s| !matches!(s, syn::Stmt::Item(syn::Item::Use(_)))) else {
        return false;
    };
    // `#[cfg(…)] let _gpu = …` is gone on the other platforms, where the test still renders.
    if !local.attrs.is_empty() {
        return false;
    }
    let syn::Pat::Ident(guard) = strip_type(&local.pat) else {
        return false;
    };
    if !local.init.as_ref().is_some_and(|init| is_gpu_call(&init.expr, names)) {
        return false;
    }
    let mut uses = GuardUses { guard: guard.ident.to_string(), found: false };
    uses.visit_block(block);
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

/// `gpu()`, `crate::gpu()` or a name imported for it (`use crate::gpu as lock;`), called with
/// nothing and not wrapped in anything.
fn is_gpu_call(expr: &syn::Expr, names: &BTreeMap<String, Call>) -> bool {
    let syn::Expr::Call(call) = expr else {
        return false;
    };
    let syn::Expr::Path(p) = &*call.func else {
        return false;
    };
    let Some(last) = p.path.segments.last() else {
        return false;
    };
    let plain = Call { path: Vec::new(), name: last.ident.to_string() };
    let name = if p.path.segments.len() == 1 { imported(names, &plain).map_or(plain.name, |c| c.name) } else { plain.name };
    call.args.is_empty() && name == "gpu"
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
    /// Holds the lock and takes it again, itself or through a function it calls, or calls a
    /// helper that does: the mutex is not reentrant, so the test hangs.
    Relock,
}

/// A function's module path in the test crate, from its file: `viewer.rs` is `viewer`,
/// `support/mod.rs` is `support`, `main.rs` the root.
fn file_module(file: &str) -> Vec<String> {
    let mut parts: Vec<String> = file.trim_end_matches(".rs").split('/').map(str::to_owned).collect();
    if parts.last().is_some_and(|p| p == "mod" || p == "main") {
        parts.pop();
    }
    parts
}

/// The tests in `files` (path in `tests/it`, source) that don't hold the lock exactly once for
/// their whole run. A plain name resolves to a function in the caller's module, else in its file
/// (brought in by `use`), else in `support`; a path like `helpers::shot` or
/// `crate::support::shot` to every function whose module path ends with the modules it names.
fn unlocked(files: &[(String, String)]) -> syn::Result<Vec<Finding>> {
    let mut all = Vec::new();
    for (path, source) in files {
        let mut functions = Functions { file: path.clone(), module: file_module(path), found: Vec::new(), renames: Vec::new(), self_ty: None };
        functions.visit_file(&syn::parse_file(source)?);
        all.extend(functions.found);
    }
    // Functions are numbered by their place in `all`.
    let resolve = |from: &Function, call: &Call| -> Vec<usize> {
        let named = |pick: &dyn Fn(&Function) -> bool| -> Vec<usize> {
            all.iter().enumerate().filter(|(_, f)| f.name == call.name && pick(f)).map(|(i, _)| i).collect()
        };
        if call.path.is_empty() {
            // Its own module, else its file (brought in by `use`), else `support`; never an
            // associated function, which needs its type.
            let same_module = |f: &Function| !f.assoc && f.module == from.module;
            let same_file = |f: &Function| !f.assoc && f.file == from.file;
            let support = |f: &Function| !f.assoc && f.module.first().is_some_and(|m| m == "support");
            for pick in [&same_module as &dyn Fn(&Function) -> bool, &same_file, &support] {
                let found = named(pick);
                if !found.is_empty() {
                    return found;
                }
            }
            Vec::new()
        } else {
            named(&|f: &Function| f.module.ends_with(&call.path))
        }
    };
    let callees = |i: usize| -> Vec<usize> {
        let f = &all[i];
        f.calls.iter().flat_map(|c| resolve(f, c)).filter(|&k| k != i).collect()
    };
    // Functions that render and leave the lock to their caller, grown until nothing changes.
    let mut needs: BTreeSet<usize> = (0..all.len()).filter(|&i| !all[i].locked && all[i].renders).collect();
    loop {
        let more: Vec<usize> =
            (0..all.len()).filter(|&i| !all[i].locked && !needs.contains(&i)).filter(|&i| callees(i).iter().any(|k| needs.contains(k))).collect();
        if more.is_empty() {
            break;
        }
        needs.extend(more);
    }
    // Everything reached from `todo`, the start included.
    let reach = |mut todo: Vec<usize>| {
        let mut seen = BTreeSet::new();
        while let Some(i) = todo.pop() {
            if seen.insert(i) {
                todo.extend(callees(i));
            }
        }
        seen
    };
    let reaches_lock = |todo: Vec<usize>| reach(todo).iter().any(|&i| all[i].takes_lock);
    // Holds the lock and takes it again before letting go.
    let relocks = |i: usize| all[i].locked && (all[i].lock_calls > 1 || reaches_lock(callees(i)));
    let mut out: Vec<Finding> = (0..all.len())
        .filter(|&i| all[i].is_test)
        .filter_map(|i| {
            let kind = if needs.contains(&i) {
                if reaches_lock(vec![i]) { Kind::Misplaced } else { Kind::Missing }
            } else if reach(vec![i]).into_iter().any(relocks) {
                Kind::Relock
            } else {
                return None;
            };
            Some(Finding { file: all[i].file.clone(), test: all[i].name.clone(), kind })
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
        } else if path.extension().is_some_and(|e| e == "rs") {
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
         whole test binary in the Vulkan loader (see tests/gpu_lock.rs):\n{}",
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

fn locks_then_calls_a_locker() {
    let _gpu = crate::gpu();
    locked_run(2);
}

#[test]
fn helper_relocks() {
    locks_then_calls_a_locker();
}

mod quiet {
    pub fn shot(_h: &mut Harness<'static, App>) {}
}

#[test]
fn same_name_in_another_module() {
    let mut h = harness();
    quiet::shot(&mut h);
}

#[test]
fn render_through_its_type() {
    let mut h = harness();
    Harness::render(&mut h).unwrap();
}

#[test]
fn relocks_through_a_callback(shots: bool) {
    let _gpu = crate::gpu();
    let _again = shots.then(crate::gpu);
}

#[test]
fn through_a_renamed_import() {
    use crate::support::support_shot as capture;
    let mut h = harness();
    capture(&mut h);
}

#[test]
fn relocks_through_an_alias() {
    use crate::gpu as lock_gpu;
    let _gpu = crate::gpu();
    let _again = lock_gpu();
}

fn locked_builder() -> HarnessBuilder<App> {
    let _gpu = crate::gpu();
    Harness::builder().wgpu()
}

#[test]
fn builder_outlives_the_lock() {
    let _h = locked_builder().build_eframe(|_| App::default());
}

#[test]
fn alias_of_a_quiet_helper() {
    use quiet::shot as capture;
    let mut h = harness();
    capture(&mut h);
}

#[test]
fn alias_of_a_rendering_helper() {
    use crate::support::support_shot as capture;
    let mut h = harness();
    capture(&mut h);
}

#[test]
fn render_method_as_a_value() {
    let mut h = harness();
    let _ = Some(&mut h).map(Harness::render);
}

#[test]
fn guard_only_on_linux() {
    #[cfg(target_os = "linux")]
    let _gpu = crate::gpu();
    let mut h = harness();
    h.render().unwrap();
}

#[test]
fn through_a_plain_import() {
    use crate::support::support_shot;
    let mut h = harness();
    support_shot(&mut h);
}

struct Case;

impl Case {
    fn capture(h: &mut Harness<'static, App>) {
        h.render().unwrap();
    }

    fn capture_via_self(h: &mut Harness<'static, App>) {
        Self::capture(h);
    }
}

#[test]
fn through_an_associated_function() {
    let mut h = harness();
    Case::capture_via_self(&mut h);
}

#[test]
fn nested_helper_owns_its_harness() {
    fn run() {
        let _gpu = crate::gpu();
        let mut h = harness();
        h.render().unwrap();
    }
    run();
}

#[test]
fn guard_under_an_imported_name() {
    use crate::gpu as lock;
    let _gpu = lock();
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
            "helper_relocks",
            "render_through_its_type",
            "relocks_through_a_callback",
            "through_a_renamed_import",
            "relocks_through_an_alias",
            "builder_outlives_the_lock",
            "alias_of_a_rendering_helper",
            "render_method_as_a_value",
            "guard_only_on_linux",
            "through_a_plain_import",
            "through_an_associated_function",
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
            "builder_outlives_the_lock",
            "guard_only_on_linux",
        ]
    );
    let relock: Vec<&str> = findings.iter().filter(|f| f.kind == Kind::Relock).map(|f| f.test.as_str()).collect();
    assert_eq!(relock, ["locks_twice", "locks_twice_in_itself", "helper_relocks", "relocks_through_a_callback", "relocks_through_an_alias"]);
}
