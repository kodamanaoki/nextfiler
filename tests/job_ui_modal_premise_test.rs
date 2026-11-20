//! Pins down the set of types that open a job-originated modal (#1475).
//!
//! # What this protects
//!
//! `Win32JobUiDelegate` (`src/presentation/windows/job_ui_delegate.rs`) is a deliberate exception
//! that **runs a modal loop on a worker thread** (#1958), and its module doc lists the grounds on
//! which this is safe. One of them, "two job-originated modals never appear at the same time",
//! holds because the gate of this type (`modal_gate`) serializes the two methods of
//! `JobUiDelegate`. The gate covers every route because every type that calls `JobContext::ui`
//! reaches the same single instance through `Arc<dyn JobUiDelegate>`, and the doc names six such
//! types. This file pins that set down, so that when a seventh appears the list in the doc has to
//! be brought in line.
//!
//! # History (the premise before #1475)
//!
//! The ground at the time the Issue was filed was different — **the 4 types of that time (`CopyJob`
//! / `MoveJob` / `ExtractJob` / `SyncApplyJob`) all implemented no `lane()`, i.e. they had the
//! default `JobLane::Exclusive` (at that time serialized execution on a single worker)**. This
//! check first came in as a form that pins down that premise
//! (`documented_ctx_ui_users_do_not_implement_lane`); once the Exclusive lane started to run jobs
//! with disjoint keys in parallel, the ground of the exclusion moved to the gate, so that one test
//! was retired. **Whether `lane()` is implemented no longer has anything to do with safety**, and
//! keeping it pinned would leave a false rule behind: "why must only these 4 types never change
//! their lane?". The behavior of the gate itself is pinned by
//! `a_second_job_modal_waits_for_the_first_to_close` in `job_ui_delegate.rs`, with a mock that has
//! a gate.
//!
//! # The form of the pin
//!
//! This walks the production code of `src/` with `syn`, picks up the references to `ctx.ui` on an
//! argument `ctx` of type `JobContext`, and collects the Self types of the `impl`s that enclose
//! them.
//!
//! 1. The set **equals** [`DOCUMENTED_USERS`] (red whether it grows or shrinks)
//! 2. A lower bound on the number found (positive control, #1411) — even if every file falls to
//!    "out of scope", `assert!(offenders.is_empty())` stays green, so the count itself is pinned
//!    too
//!
//! # What the scanner has to see
//!
//! **Inherent impls.** The `ctx.ui` of `SyncApplyJob` is in an `impl SyncApplyJob` (inherent)
//! **outside** `impl FileJob for SyncApplyJob`. A scanner that looks only at the `impl FileJob`
//! blocks misses just this one of the 4 (the same shape as "the range a check pins down is only the
//! range the scanner can see" in #1940). [`the_scanner_sees_inherent_impls`] pins down this miss.
//!
//! `mod tests` is dropped, so that only the production side is counted (#1980). `syn` is used for
//! the same reason as in `tests/unsafe_send_sync_test.rs` (#2044) — `grep` also counts the `ctx.ui`
//! inside doc comments, and has no way to know the enclosing `impl`.

mod common;
use common::{rel, rust_files};

use std::collections::BTreeSet;
use std::fs;
use syn::visit::Visit;

/// The job types documented as calling `JobContext::ui`. The module doc of `Win32JobUiDelegate` and
/// `docs/dev/architecture/job_queue_visibility.md` (premise 3) list the same six (the fifth,
/// `CreateLinksJob`, is #1342: it handles a name collision at the destination with the same
/// `ConflictResolver` as copy. The sixth, `DiffFetchJob`, is #1382: its fetch for handing over to
/// the diff tool asks for the key of an encrypted archive).
const DOCUMENTED_USERS: [&str; 6] = [
    "CopyJob",
    "MoveJob",
    "ExtractJob",
    "SyncApplyJob",
    "CreateLinksJob",
    "DiffFetchJob",
];

/// The job trait. Used by the positive control to count that "the impl of every documented type is
/// visible".
const JOB_TRAIT: &str = "FileJob";

/// The **number** of `ctx.ui` references in the production code (positive control, #1411). Pinned
/// separately from the set of types.
///
/// It is not one per type — `CopyJob` / `MoveJob` have two each: `ConflictResolver` (overwrite
/// confirmation) and `JobArchivePassword` (the source of the key when carrying out of an archive,
/// #2187), and `CopyJob` has one more `JobArchivePassword` for re-reading the source archive in the
/// post-copy verification (#1387) (3 in total). `SyncApplyJob` has three: `ConflictResolver` for an
/// unexpected conflict, and the two contexts it builds to set the mirror's deletions aside to the
/// Virtual Trash (#3072) and to copy the replaced versions into it (#3088); both reach the same
/// delegate. `ExtractJob` / `CreateLinksJob` / `DiffFetchJob` have one each.
const KNOWN_USE_COUNT: usize = 11;

/// One `ctx.ui` reference.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct UiUse {
    file: String,
    line: usize,
    /// The Self type of the enclosing `impl`. `<free fn name>` outside an `impl` (a free function).
    owner: String,
    /// Whether the enclosing `impl` is an inherent impl (not a trait impl).
    inherent: bool,
}

/// One `impl FileJob for <type>`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct JobImpl {
    file: String,
    ty: String,
}

#[derive(Default)]
struct Scan {
    ui_uses: Vec<UiUse>,
    job_impls: Vec<JobImpl>,
}

/// Information about the enclosing `impl`. It does not change across nested functions (closures,
/// inner functions).
#[derive(Clone)]
struct ImplFrame {
    self_ty: String,
    trait_name: Option<String>,
}

struct Visitor<'a> {
    file: &'a str,
    out: Scan,
    impls: Vec<ImplFrame>,
    /// Among the functions being walked now, the names of the arguments received as `JobContext`.
    /// Stacked with the nesting of functions.
    ctx_params: Vec<BTreeSet<String>>,
    /// The names of free functions (to show the owner when `ctx.ui` is hit outside an `impl`).
    free_fns: Vec<String>,
}

fn is_cfg_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("cfg")
            && a.meta
                .require_list()
                .is_ok_and(|l| l.tokens.to_string() == "test")
    })
}

/// Whether the type is `JobContext` (including with a reference, lifetime or generics).
fn is_job_context(ty: &syn::Type) -> bool {
    match ty {
        syn::Type::Reference(r) => is_job_context(&r.elem),
        syn::Type::Path(p) => p
            .path
            .segments
            .last()
            .is_some_and(|s| s.ident == "JobContext"),
        _ => false,
    }
}

/// Collects the names of the `JobContext` arguments from a function signature.
fn job_context_params(sig: &syn::Signature) -> BTreeSet<String> {
    sig.inputs
        .iter()
        .filter_map(|arg| match arg {
            syn::FnArg::Typed(pat) if is_job_context(&pat.ty) => match &*pat.pat {
                syn::Pat::Ident(id) => Some(id.ident.to_string()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

fn type_name(ty: &syn::Type) -> String {
    match ty {
        syn::Type::Path(p) => p
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .unwrap_or_else(|| "<type>".into()),
        _ => "<type>".into(),
    }
}

impl<'ast> Visit<'ast> for Visitor<'_> {
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        // Count only the production side (#1980).
        if is_cfg_test(&node.attrs) {
            return;
        }
        syn::visit::visit_item_mod(self, node);
    }

    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        let trait_name = node
            .trait_
            .as_ref()
            .and_then(|(path, _)| path.segments.last().map(|s| s.ident.to_string()));
        let self_ty = type_name(&node.self_ty);
        if trait_name.as_deref() == Some(JOB_TRAIT) {
            self.out.job_impls.push(JobImpl {
                file: self.file.to_string(),
                ty: self_ty.clone(),
            });
        }
        self.impls.push(ImplFrame {
            self_ty,
            trait_name,
        });
        syn::visit::visit_item_impl(self, node);
        self.impls.pop();
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        self.ctx_params.push(job_context_params(&node.sig));
        syn::visit::visit_impl_item_fn(self, node);
        self.ctx_params.pop();
    }

    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        if is_cfg_test(&node.attrs) {
            return;
        }
        self.ctx_params.push(job_context_params(&node.sig));
        self.free_fns.push(node.sig.ident.to_string());
        syn::visit::visit_item_fn(self, node);
        self.free_fns.pop();
        self.ctx_params.pop();
    }

    fn visit_expr_field(&mut self, node: &'ast syn::ExprField) {
        syn::visit::visit_expr_field(self, node);

        let syn::Member::Named(member) = &node.member else {
            return;
        };
        if member != "ui" {
            return;
        }
        let syn::Expr::Path(base) = &*node.base else {
            return;
        };
        let Some(base_ident) = base.path.get_ident().map(|i| i.to_string()) else {
            return;
        };
        // Count only the `JobContext` arguments visible from the signature of the innermost
        // function. A closure is inside a function, so the arguments of the enclosing function are
        // visible as they are.
        let in_scope = self
            .ctx_params
            .iter()
            .rev()
            .any(|params| params.contains(&base_ident));
        if !in_scope {
            return;
        }
        let (owner, inherent) = match self.impls.last() {
            Some(frame) => (frame.self_ty.clone(), frame.trait_name.is_none()),
            None => (
                format!(
                    "<free fn {}>",
                    self.free_fns.last().cloned().unwrap_or_default()
                ),
                false,
            ),
        };
        self.out.ui_uses.push(UiUse {
            file: self.file.to_string(),
            line: member.span().start().line,
            owner,
            inherent,
        });
    }
}

fn scan_source(file: &str, src: &str) -> Scan {
    let ast =
        syn::parse_file(src).unwrap_or_else(|e| panic!("{file} cannot be parsed as Rust: {e}"));
    let mut visitor = Visitor {
        file,
        out: Scan::default(),
        impls: Vec::new(),
        ctx_params: Vec::new(),
        free_fns: Vec::new(),
    };
    visitor.visit_file(&ast);
    visitor.out
}

fn scan_repo() -> Scan {
    let mut out = Scan::default();
    let mut scanned = 0usize;
    for path in rust_files() {
        let r = rel(&path);
        if !r.starts_with("src/") {
            continue;
        }
        let src = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        // A file that does not spell `JobContext` has neither `ctx.ui` nor `impl FileJob` (a
        // necessary condition).
        if !src.contains("JobContext") && !src.contains(JOB_TRAIT) {
            continue;
        }
        scanned += 1;
        let part = scan_source(&r, &src);
        out.ui_uses.extend(part.ui_uses);
        out.job_impls.extend(part.job_impls);
    }
    assert!(
        scanned >= 2,
        "only {scanned} files scanned; `jobs.rs` and `job_manager.rs` alone make 2"
    );
    out.ui_uses.sort();
    out.job_impls.sort();
    out
}

#[test]
fn ctx_ui_users_are_exactly_the_documented_ones() {
    let scan = scan_repo();
    let found: BTreeSet<String> = scan.ui_uses.iter().map(|u| u.owner.clone()).collect();
    let documented: BTreeSet<String> = DOCUMENTED_USERS.iter().map(|s| s.to_string()).collect();
    assert_eq!(
        found,
        documented,
        "The set of types that call `JobContext::ui` disagrees with the module doc of \
         `Win32JobUiDelegate`.\nMeasured:\n{}\n\
         If you added one, bring the doc (job_ui_delegate.rs / job_queue_visibility.md) and this \
         list in line.",
        scan.ui_uses
            .iter()
            .map(|u| format!(
                "  {}:{} {}{}",
                u.file,
                u.line,
                u.owner,
                if u.inherent { " (inherent impl)" } else { "" }
            ))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// Positive control. If the scan whiffs, the two above can go green as "out of scope".
#[test]
fn the_scan_finds_the_known_uses() {
    let scan = scan_repo();
    assert_eq!(
        scan.ui_uses.len(),
        KNOWN_USE_COUNT,
        "there should be {KNOWN_USE_COUNT} references to `ctx.ui`: {:?}",
        scan.ui_uses
    );
    // The references are only in `jobs.rs` and in `diff_fetch.rs` (#1382), where the job was split
    // out into its own file. If one is found anywhere else, the scanner is looking at something
    // other than jobs.
    assert!(
        scan.ui_uses.iter().all(|u| matches!(
            u.file.as_str(),
            "src/application/job_manager/jobs.rs" | "src/application/job_manager/diff_fetch.rs"
        )),
        "the references should be only in `jobs.rs` and `diff_fetch.rs`: {:?}",
        scan.ui_uses
    );
    assert_eq!(
        scan.ui_uses
            .iter()
            .filter(|u| u.file == "src/application/job_manager/diff_fetch.rs")
            .count(),
        1,
        "there should be 1 reference from `DiffFetchJob` (the source of the key): {:?}",
        scan.ui_uses
    );
    // The reference of `SyncApplyJob` is in an inherent impl. If it is picked up here as a trait
    // impl, the scanner is looking at a different place.
    let sync = scan
        .ui_uses
        .iter()
        .find(|u| u.owner == "SyncApplyJob")
        .expect("the reference of SyncApplyJob");
    assert!(
        sync.inherent,
        "the `ctx.ui` of SyncApplyJob is inside an inherent impl"
    );
    // Also pin down that the `impl FileJob` of every documented type is visible (the match of the
    // set is decided on the `ctx.ui` side alone, so a whiff of the impl scan would go unnoticed).
    for ty in DOCUMENTED_USERS {
        assert!(
            scan.job_impls.iter().any(|i| i.ty == ty),
            "`impl {JOB_TRAIT} for {ty}` not found: {:?}",
            scan.job_impls
        );
    }
}

/// Pins down the scanner: an inherent impl, a trait impl, a free function, across a closure,
/// dropping `mod tests`, and a `.ui` of something other than `JobContext`.
#[test]
fn the_scanner_sees_inherent_impls() {
    let src = r#"
        struct A; struct B; struct C;
        impl FileJob for A {
            fn execute(&self, ctx: &JobContext) -> R { helper(ctx.ui) }
            fn lane(&self) -> JobLane { JobLane::Concurrent }
        }
        impl B {
            fn inner(&self, ctx: &JobContext<'_>) { let f = || use_it(ctx.ui); f() }
        }
        impl FileJob for B {
            fn execute(&self, ctx: &JobContext) -> R { self.inner(ctx) }
        }
        impl FileJob for C {
            // `state` is not a JobContext, so it is not counted.
            fn execute(&self, ctx: &JobContext, state: &State) -> R { state.ui.beep() }
        }
        fn free(ctx: &JobContext) { touch(ctx.ui) }
        #[cfg(test)]
        mod tests {
            impl FileJob for Hidden { fn execute(&self, ctx: &JobContext) -> R { ctx.ui } }
        }
    "#;
    let scan = scan_source("fixture.rs", src);
    let owners: Vec<(String, bool)> = scan
        .ui_uses
        .iter()
        .map(|u| (u.owner.clone(), u.inherent))
        .collect();
    assert_eq!(
        owners,
        vec![
            ("A".to_string(), false),
            ("B".to_string(), true),
            ("<free fn free>".to_string(), false),
        ]
    );
    let impls: Vec<String> = scan.job_impls.iter().map(|i| i.ty.clone()).collect();
    assert_eq!(
        impls,
        vec!["A".to_string(), "B".to_string(), "C".to_string()]
    );
}
