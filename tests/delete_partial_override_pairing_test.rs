//! Restricts, on the side of how code is written, that a file system able to return partial
//! results returns them for **both the move to the Recycle Bin and permanent deletion** (#1764).
//!
//! `WritableFileSystem::delete_items_partial` /
//! `delete_items_permanently_partial` are the versions that "return results even on failure", and
//! the job layer calls only these. Both have a default implementation, and the default is
//! **delegation to the non-partial version** — that is, the results are empty at the moment it
//! becomes `Err`.
//!
//! There is a trap here. If only one of them (the move to the Recycle Bin) is overridden, it
//! becomes **lopsided**: `Delete` returns partial results but `Shift+Delete` does not. And the
//! symptom is silent: permanent deletion progressed part of the way, yet nothing is recorded in
//! the history, and the following `Z` undoes the unrelated previous operation (#1758 / #1764).
//! **Only the irreversible side fails**, so one notices only after the loss.
//!
//! It is blocked as a pair (#1727's "count the pair, not the entrance"). That fixing one does not
//! leave the other behind is demanded from the way the implementation is written itself.
//!
//! # Why not settle it by "moving the default"
//!
//! If the default of `delete_items_permanently_partial` delegated to `delete_items_partial`, the
//! pair problem would disappear — but that **breaks the local file system**. The local one has a
//! separate implementation only for permanent deletion (dropping `FOF_ALLOWUNDO`), so delegating
//! to `delete_items_partial` would turn it into a move to the Recycle Bin. The default stays on
//! the safe side (delegating to the non-partial version), and the pair of overrides is guarded by
//! the gatekeeper.
//!
//! # Why use a real Rust parser
//!
//! Counting `fn delete_items_partial` by lines or regular expressions wobbles on legitimate
//! writing where the arguments are folded across lines, and on path-qualified or generic headers
//! (the same reason as #1763 / PR#1767 review P2). Walking the `syn` AST works regardless of the
//! way of writing, and a syntax error also fails through the same route.

use std::fs;
use std::path::{Path, PathBuf};
use syn::visit::Visit;

/// The check target. Every `impl WritableFileSystem for …` is under this.
const SRC_DIR: &str = "src";

/// The version of the move to the Recycle Bin that "returns results even on failure".
const TRASH_PARTIAL: &str = "delete_items_partial";
/// The version of permanent deletion that "returns results even on failure".
const PERMANENT_PARTIAL: &str = "delete_items_permanently_partial";

#[test]
fn a_filesystem_that_returns_partial_delete_results_returns_them_for_permanent_delete_too() {
    let mut offenders = Vec::new();
    for (file, blocks) in collect_impl_blocks() {
        for block in blocks {
            if block.overrides_trash_partial && !block.overrides_permanent_partial {
                offenders.push(format!(
                    "{}: `impl WritableFileSystem for {}` implements `{}` but not `{}`",
                    file.display(),
                    block.type_name,
                    TRASH_PARTIAL,
                    PERMANENT_PARTIAL
                ));
            }
        }
    }

    assert!(
        offenders.is_empty(),
        "A file system that can return partial results must return them for permanent deletion \
         too (#1764). The default implementation delegates to the non-partial version,\n\
         so with only one of them, even if `Shift+Delete` progresses part of the way it is not \
         recorded in the history, and the following `Z` undoes\n\
         the unrelated previous operation.\n{}",
        offenders.join("\n")
    );
}

/// Confirms that the target file system really exists. With 0, the test above looks at nothing
/// (the counterpart for not creating the "always true" of #1663).
#[test]
fn at_least_one_filesystem_overrides_the_partial_delete_to_be_checked() {
    let found: Vec<String> = collect_impl_blocks()
        .into_iter()
        .flat_map(|(_, blocks)| blocks)
        .filter(|b| b.overrides_trash_partial)
        .map(|b| b.type_name)
        .collect();

    assert!(
        !found.is_empty(),
        "no file system implementing `{TRASH_PARTIAL}` was found; the discriminating condition is out of step with how the implementation is written"
    );
}

/// Measures directly, with a sample lining up the ways of writing, that **it does not miss
/// anything because of variation in how code is written**.
///
/// Even if the real tree has no such form now, it is pinned here so as not to drop the next one
/// added.
#[test]
fn the_parser_handles_every_header_shape() {
    const SAMPLE: &str = r#"
        struct A; struct B; struct C; struct D<P>(P); struct E;

        impl WritableFileSystem for A {
            fn delete_items_partial(&self) {}
        }

        impl crate::domain::file_system::WritableFileSystem for B {
            fn delete_items_partial(&self) {}
        }

        impl<P: CloudProvider> WritableFileSystem for C<P> {
            fn delete_items_partial(&self) {}
        }

        impl<P>
            WritableFileSystem for D<P>
        where
            P: CloudProvider + Send + Sync,
        {
            fn delete_items_partial(&self) {}
            fn delete_items_permanently_partial(&self) {}
        }

        // A method of the same name on a different trait is out of scope.
        impl SomethingElse for E {
            fn delete_items_partial(&self) {}
        }
    "#;

    let blocks = parse_impl_blocks(SAMPLE, Path::new("<sample>"));
    let overriding: Vec<&str> = blocks
        .iter()
        .filter(|b| b.overrides_trash_partial)
        .map(|b| b.type_name.as_str())
        .collect();

    assert_eq!(
        overriding,
        vec!["A", "B", "C", "D"],
        "pick up all 4 forms: one line, path-qualified, generic, multi-line header"
    );
    let paired: Vec<&str> = blocks
        .iter()
        .filter(|b| b.overrides_permanent_partial)
        .map(|b| b.type_name.as_str())
        .collect();
    assert_eq!(
        paired,
        vec!["D"],
        "only D implements the pair (material for the side the gatekeeper reacts to)"
    );
}

/// One `impl … WritableFileSystem for <type> { … }`.
struct ImplBlock {
    type_name: String,
    overrides_trash_partial: bool,
    overrides_permanent_partial: bool,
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

/// Picks up the implementations of the `WritableFileSystem` trait from the `syn` AST.
///
/// **A syntax error is not silently skipped.** If an unreadable file is skipped, the
/// implementations in that file vanish from the check target and it stays green.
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
        // Nested `mod`s and `impl`s inside functions are walked too, so run the default traversal
        // first.
        syn::visit::visit_item_impl(self, node);

        let (Some((path, _)), None) = (&node.trait_, &node.modifiers.polarity) else {
            return;
        };
        let is_writable = path
            .segments
            .last()
            .is_some_and(|seg| seg.ident == "WritableFileSystem");
        if !is_writable {
            return;
        }

        let has = |name: &str| {
            node.items.iter().any(|item| match item {
                syn::ImplItem::Fn(f) => f.sig.ident == name,
                _ => false,
            })
        };
        self.blocks.push(ImplBlock {
            type_name: type_name(&node.self_ty),
            overrides_trash_partial: has(TRASH_PARTIAL),
            overrides_permanent_partial: has(PERMANENT_PARTIAL),
        });
    }
}

/// The type name being implemented (for messages). Generic arguments are dropped, leaving only
/// the trailing identifier.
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

/// Collects all `.rs` files under `dir`.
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
