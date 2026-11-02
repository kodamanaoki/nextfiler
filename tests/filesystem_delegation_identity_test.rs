//! Constrain, on the writing side, that a file system that delegates capabilities to a base file
//! system **also names the base in the identity judgment** (#1763).
//!
//! `is_same_filesystem` answers by instance identity (`std::ptr::eq`). That is an intentional
//! convention to prevent a server-side copy across different accounts, but for a wrapper that
//! **forwards `as_writable` / `as_shell_actionable` / `as_web_openable` / `as_exportable` wholesale
//! to another file system instance** — the `SearchFileSystem` of search results — the base file
//! system is what actually does the reading, writing and OS shell operations. Yet it answered with
//! the wrapper's own address, so even when the base was exactly the same local file system it was
//! always "a different file system", and the redundancy (no-op) guard, the rejection of a move
//! onto itself or a descendant, the default move of D&D and the dispatch of native transfers all
//! stopped working across the board as soon as the source was a search result.
//!
//! This is the second accident of this kind. #1278 plugged **only the shell-delegation part** of
//! the same leak with `is_same_shell_backend`, and everything else came out as #1763. Even if the
//! next person who adds a delegating wrapper forgets to write `delegation_base`, the symptom
//! appears in a hard-to-notice form, "only transfers from search results behave differently" — so
//! it is required not by naming places but from **the fact of delegating itself**.
//!
//! # Why a real Rust parser is used
//!
//! The first implementation was line-based. It counted only **the same 1 line** that starts with
//! `impl` and contains `FileSystem for `, and the regular-expression version dropped generics
//! (`impl<P: CloudProvider> FileSystem for …`) and path qualification
//! (`impl crate::domain::FileSystem for …`). Switching to a line judgment got past those, but
//! **in a form where the header is broken across lines, the side that counts and the side that
//! takes the body both come up empty together** — both share the same line predicate, so even the
//! count-match test passes straight through, staying green (PR#1767 review P2). Instead of
//! enumerating the variations in how it can be written, the `syn` AST is walked. A syntax error
//! also fails through the same route.
//!
//! Only the delegation layer is stripped; that the existing convention applies as is between the
//! bases left after stripping (different bases mean different file systems) is measured by the
//! unit tests of `src/domain/file_system.rs` and `src/infrastructure/search_filesystem.rs`.

use std::fs;
use std::path::{Path, PathBuf};
use syn::visit::Visit;

/// The check target. Every `impl FileSystem for …` is under this.
const SRC_DIR: &str = "src";

/// The capability accessors regarded as delegating. Only **the entry points through which
/// transfer and execution actually pass** are listed.
///
/// `as_compressible` is not included. `SearchFileSystem` **deliberately does not delegate** it
/// (the default destination of compression would become a search URL, which has no real entity),
/// so it is no material for telling whether something delegates.
const DELEGATED_CAPABILITIES: [&str; 4] = [
    "as_writable",
    "as_shell_actionable",
    "as_web_openable",
    "as_exportable",
];

/// The hook by which a delegating wrapper names its base (`FileSystem::delegation_base`).
const IDENTITY_HOOK: &str = "delegation_base";

#[test]
fn every_delegating_filesystem_declares_its_identity_base() {
    let mut offenders = Vec::new();
    for (file, blocks) in collect_impl_blocks() {
        for block in blocks {
            let Some(capability) = block.delegated else {
                continue;
            };
            if !block.declares_identity_base {
                offenders.push(format!(
                    "{}: `impl FileSystem for {}` delegates `{}` to the base file system but does \
                     not implement `{}`",
                    file.display(),
                    block.type_name,
                    capability,
                    IDENTITY_HOOK
                ));
            }
        }
    }

    assert!(
        offenders.is_empty(),
        "a file system that delegates capabilities to a base file system must also name the base \
         in the identity judgment (#1763).\n\
         Implement `fn delegation_base(&self) -> Option<&dyn FileSystem> {{ \
         Some(self.<base>.as_ref()) }}`.\n{}",
        offenders.join("\n")
    );
}

/// Confirms that a delegating wrapper really exists. With 0, the test above looks at nothing (the
/// counterpart that keeps the "always true" of #1663 from being made).
#[test]
fn at_least_one_delegating_filesystem_exists_to_be_checked() {
    let found: Vec<String> = collect_impl_blocks()
        .into_iter()
        .flat_map(|(_, blocks)| blocks)
        .filter(|b| b.delegated.is_some())
        .map(|b| b.type_name)
        .collect();

    assert!(
        !found.is_empty(),
        "not a single delegating wrapper was found. The criterion ({DELEGATED_CAPABILITIES:?}) is off from how the implementation is written"
    );
}

/// Directly measures, with a sample that lines up the ways of writing, that **variations in how
/// it is written are not overlooked** (PR#1767 review P2).
///
/// Even if the actual tree has no such form right now, it is pinned here so as not to miss the
/// next one that gets added. A naive "look at one line" implementation would fail here on at
/// least the one with a multi-line header.
#[test]
fn the_parser_handles_every_header_shape() {
    const SAMPLE: &str = r#"
        struct A; struct B; struct C; struct D<P>(P);

        impl FileSystem for A {
            fn as_writable(&self) -> Option<&dyn WritableFileSystem> { self.base.as_writable() }
        }

        impl crate::domain::FileSystem for B {
            fn as_writable(&self) -> Option<&dyn WritableFileSystem> { self.base.as_writable() }
        }

        impl<P: CloudProvider> FileSystem for C<P> {
            fn as_shell_actionable(&self) -> Option<&dyn ShellActionFileSystem> { self.0.as_shell_actionable() }
        }

        impl<P>
            FileSystem for D<P>
        where
            P: CloudProvider + Send + Sync,
        {
            fn as_web_openable(&self) -> Option<&dyn WebOpenableFileSystem> { self.inner.as_web_openable() }
        }

        // Another trait, and an implementation that does not delegate, are out of scope.
        impl WritableFileSystem for A {
            fn as_writable(&self) -> Option<&dyn WritableFileSystem> { self.base.as_writable() }
        }
        impl FileSystem for B {
            fn as_writable(&self) -> Option<&dyn WritableFileSystem> { Some(self) }
        }
    "#;

    let blocks = parse_impl_blocks(SAMPLE, Path::new("<sample>"));
    let delegating: Vec<&str> = blocks
        .iter()
        .filter(|b| b.delegated.is_some())
        .map(|b| b.type_name.as_str())
        .collect();

    assert_eq!(
        delegating,
        vec!["A", "B", "C", "D"],
        "all 4 forms — one line, path-qualified, generic and multi-line header — must be picked up as delegating wrappers"
    );
    assert!(
        blocks.iter().all(|b| !b.declares_identity_base),
        "none of the samples has `delegation_base` (material for the side the gatekeeper reacts to)"
    );
}

/// One `impl … FileSystem for <type> { … }`.
struct ImplBlock {
    type_name: String,
    /// The capability accessor that delegates to the base file system (`None` if none).
    delegated: Option<&'static str>,
    declares_identity_base: bool,
}

fn collect_impl_blocks() -> Vec<(PathBuf, Vec<ImplBlock>)> {
    rust_sources(Path::new(SRC_DIR))
        .into_iter()
        .map(|file| {
            let text = fs::read_to_string(&file).expect("the source must be readable");
            let blocks = parse_impl_blocks(&text, &file);
            (file, blocks)
        })
        .collect()
}

/// Picks up implementations of the `FileSystem` trait from the `syn` AST.
///
/// **A syntax error is not silently skipped.** If a file that cannot be read were skipped, the
/// delegating wrapper in that file would vanish from the check target and it would stay green.
fn parse_impl_blocks(text: &str, file: &Path) -> Vec<ImplBlock> {
    let ast = syn::parse_file(text)
        .unwrap_or_else(|e| panic!("cannot parse {} as Rust: {e}", file.display()));
    let mut visitor = ImplVisitor { blocks: Vec::new() };
    visitor.visit_file(&ast);
    visitor.blocks
}

struct ImplVisitor {
    blocks: Vec<ImplBlock>,
}

impl<'ast> Visit<'ast> for ImplVisitor {
    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        // Nested `mod`s and `impl`s inside functions are also visited, so run the default
        // traversal first.
        syn::visit::visit_item_impl(self, node);

        let (Some((path, _)), None) = (&node.trait_, &node.modifiers.polarity) else {
            return;
        };
        let is_filesystem = path
            .segments
            .last()
            .is_some_and(|seg| seg.ident == "FileSystem");
        if !is_filesystem {
            return;
        }

        let declares_identity_base = node.items.iter().any(|item| match item {
            syn::ImplItem::Fn(f) => f.sig.ident == IDENTITY_HOOK,
            _ => false,
        });
        let mut calls = DelegationVisitor { found: None };
        for item in &node.items {
            calls.visit_impl_item(item);
        }
        self.blocks.push(ImplBlock {
            type_name: type_name(&node.self_ty),
            delegated: calls.found,
            declares_identity_base,
        });
    }
}

/// Looks for calls of `self.<field>.<capability>()`.
///
/// The receiver is limited to a field of `self` — the job here is to separate an ordinary file
/// system that returns `Some(self)` (itself a `WritableFileSystem`) from a wrapper that hands
/// everything off to another instance.
struct DelegationVisitor {
    found: Option<&'static str>,
}

impl<'ast> Visit<'ast> for DelegationVisitor {
    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        syn::visit::visit_expr_method_call(self, node);

        if self.found.is_some() {
            return;
        }
        let Some(cap) = DELEGATED_CAPABILITIES
            .iter()
            .copied()
            .find(|cap| node.method == cap)
        else {
            return;
        };
        // Whether the receiver is `self.<field>` (named or tuple alike).
        if let syn::Expr::Field(field) = node.receiver.as_ref()
            && let syn::Expr::Path(base) = field.base.as_ref()
            && base.path.is_ident("self")
        {
            self.found = Some(cap);
        }
    }
}

/// The type name that is the target of the implementation (for messages). Generic arguments are
/// dropped, leaving only the trailing identifier.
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

/// Collects every `.rs` under `dir`.
fn rust_sources(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let entries =
        fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            out.extend(rust_sources(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    out
}
