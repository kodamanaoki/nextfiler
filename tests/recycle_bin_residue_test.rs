//! An item the tests sent to the **real Recycle Bin** is sent only in a form that can be
//! recovered (#1786).
//!
//! # Why hold it down mechanically
//!
//! Sending to the Recycle Bin can only be confirmed with the real API, so tests use the developer's
//! real Recycle Bin. If the items sent are not put back, one is left behind every run. In fact 9
//! places did not put them back, and by the time of cleanup 9 kinds × 10 items had piled up — a
//! monotonic increase of 9 items per `cargo test` run.
//!
//! **This defect does not turn a test red.** No number of green runs can detect it, so it keeps
//! progressing until a person looks into the real Recycle Bin. That is why the check is not "no
//! leftovers have appeared" but **"there is no way of writing that produces leftovers"** (the same
//! shape as #1708).
//!
//! # The form of the pin
//!
//! **Do not call a plain `delete_items` / `delete_items_partial` on a real `LocalFileSystem`.**
//! Go through `Recycled` of `nextfiler::tests::recycle_bin` instead — the cleanup runs in `Drop`,
//! so it is tidied up even when an `assert!` in the middle fails or the test returns early.
//!
//! The discrimination is placed on **the receiver of the call** (a name bound to a real FS / a form
//! in which the same statement as the call touches the type name). At first it was written as "does
//! the file create a real FS", but then the 2 SFTP deletions of `sftp_filesystem::server_test`,
//! which merely create a real FS in a different test, and even the **function name** `fn
//! test_delete_items()` were listed as violations. **If a gatekeeper gives false positives, change
//! the place where the discrimination target is put before making the check smarter** (#1682) —
//! looked at by the receiver, both disappear structurally.
//!
//! The `delete_items` of a mock FS (each file of `job_manager_test`) has no name bound to a real
//! FS, so in this form no exclusion is needed to tell them apart.
//!
//! # What is followed is the type name, not the construction forms
//!
//! The mark for collecting receivers is **the type name `LocalFileSystem` itself**, and
//! construction forms such as `new()` / `default()` are not enumerated. Enumerating was tried once
//! and left a hole — the public entrances also include `with_zip_encoding(...)` and
//! `with_zip_code_page(...)`, and the doc of the latter says "a shortcut for tests". **Writing an
//! allowlist in the shape of names lets things through** (#1663). If the type name is followed, the
//! binding is tied even when the construction forms grow and even when the type name does not
//! appear in the construction expression, as in `let fs: LocalFileSystem = Default::default();`.
//!
//! # The sweep cannot be chosen (#1929)
//!
//! What the rule above can pin down is only "a Recycle Bin send the test wrote itself", and it does
//! not reach a Recycle Bin send that happens **inside the code under test** (the source deletion of
//! a move across file systems). That is the job of the sweep of `recycle_bin::temp_dir`, but #1920
//! made it **opt-in through a separate function** — a test that chose a plain temporary directory
//! was not swept, and the leftovers increased monotonically with neither the scan nor
//! [`the_sanctioned_guard_is_alive`] below reacting. #1920 itself had advanced to 149 in that form.
//!
//! The consolidation target now hands out one entrance, and what it returns is always a type that
//! sweeps. **Keeping that state mechanically** is the second half of
//! [`the_sanctioned_guard_is_alive`], which checks that the consolidation target does not expose a
//! "temporary directory that does not sweep". Instead of counting by name one by one, it **collects
//! every entrance that can be chosen from outside** and checks the spelling of the return value, so
//! it turns red both when `temp_dir` is changed back to a plain type and when a second one
//! returning a plain type is added. Visibility is looked at in the AST of `syn` — the form that
//! searched `pub fn` lexically let a second `pub(crate)` one through (a hole #1916 stepped into for
//! the same reason). Type aliases are also followed, but **the key of the map needs the module
//! path**: with only the identifier as the key, the same names in different scopes overwrite each
//! other, and the `type D = SweptTempDir;` of `mod tests` erases the top-level `type D =
//! tempfile::TempDir;` so that the gatekeeper goes green (measured; both are findings of the review
//! of PR#1931).
//!
//! **What is pinned down is only the entrances that the consolidation target hands out.** A route
//! that calls a plain `tempfile::tempdir()` is not reached ("The hole that remains" in
//! `src/tests/recycle_bin.rs`).
//!
//! # Where it does not reach
//!
//! Since it looks only lexically, **it cannot follow the receiver's type from the return value of a
//! function** — preparing `fn make_fs() -> LocalFileSystem` and writing `make_fs().delete_items(…)`
//! slips through. Closing that far needs type resolution. **This check exists to stop "wrote it
//! plain by accident"**, not to prevent a bypass. Whoever builds a bypass route should be aware of
//! this rule by then.
//!
//! # The exclusion is only the one consolidation target
//!
//! "This does not go into the Recycle Bin, so plain is fine" is not allowed. The test of an
//! abnormal name (`trashing_an_abnormal_name_fails_instead_of_deleting_permanently`) currently has
//! its send to the Recycle Bin rejected, so it creates no leftovers, but **if the implementation
//! changes to "send without rejecting", it becomes the side that creates leftovers**. Placing an
//! exception would make the check silent about that change.
//!
//! # What is not targeted
//!
//! - **Permanent deletion** (`delete_items_permanently` / `..._permanently_partial`). It does not
//!   go through the Recycle Bin, so it creates no leftovers. The mark includes the opening
//!   parenthesis, so it does not overlap with `delete_items(`.
//! - **Comments and string literals.** They are blanked out by lexical analysis
//!   (`tests/common/mod.rs`). Without that, **the forbidden form could not be explained in prose**
//!   — including the doc comment of this check itself.

mod common;
use common::{lex, line_of, rel, rust_files};
use std::collections::{BTreeMap, BTreeSet};
use syn::visit::Visit;

/// The consolidation target. Only this has the plain calls (without them it could do nothing).
const OWNER: &str = "src/tests/recycle_bin.rs";

/// The **type name** of the real FS.
///
/// **The construction forms are not enumerated.** Once, the 2 of `new()` / `default()` were lined
/// up, but the public entrances were not only those — there are `with_zip_encoding(...)` and
/// `with_zip_code_page(...)`, and the doc of the latter says "a shortcut for tests". **Writing an
/// allowlist in the shape of names lets things through** (the same failure as #1663). The check
/// would go silent every time an entrance is added, so what is followed is the type name itself.
///
/// **The mark is assembled at run time, not written in the source.** If it were written, the file
/// of this check itself would be listed as a violation, and an exclusion to protect itself would be
/// needed (the same reason as `tests/temp_file_ownership_test.rs`).
fn real_fs_type() -> String {
    format!("{}{}", "Local", "FileSystem")
}

/// The mark of the forbidden calls. It includes the opening parenthesis, so it does not overlap
/// with `_permanently(`.
fn banned_calls() -> [String; 2] {
    [
        format!("{}{}", "delete_items", "("),
        format!("{}{}", "delete_items_partial", "("),
    ]
}

/// The positions where `word` appears in `hay` as an **independent word**.
///
/// If an identifier character comes before or after, it is a different word (`LocalFileSystemMock`
/// is not read as a real FS). What follows `::` is the start of a word, so
/// `local_filesystem::LocalFileSystem` is picked up.
fn word_positions(hay: &str, word: &str) -> Vec<usize> {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    hay.match_indices(word)
        .filter(|(at, _)| {
            let before_ok = hay[..*at].chars().next_back().is_none_or(|c| !ident(c));
            let after_ok = hay[at + word.len()..]
                .chars()
                .next()
                .is_none_or(|c| !ident(c));
            before_ok && after_ok
        })
        .map(|(at, _)| at)
        .collect()
}

/// Collects the names that point at a real FS.
///
/// **The discrimination is placed not on "does the file create a real FS" but on "is the receiver
/// of the call a real FS".** Per file, even the SFTP deletions of `sftp_filesystem::server_test`,
/// which merely create a real FS in a different test, would be listed as violations (2 measured;
/// unrelated to the Recycle Bin). Looked at by the receiver, that mix-up cannot happen
/// structurally — and a **function name** such as `fn test_delete_items()` is no longer dragged in
/// either.
///
/// Two forms are picked up:
///
/// - `let NAME … LocalFileSystem …` (regardless of the construction form, `mut`, a type annotation
///   or an `Arc::new` wrapper)
/// - `fn f(NAME: &LocalFileSystem)` (the consolidation target has this form; a real FS received as
///   an argument is still a real FS)
///
/// **Neither is looked at by line.** A form where `let fs =` and the construction expression are
/// split over separate lines (which happens normally with formatting) would be missed, and adding a
/// plain Recycle Bin send would still go through green (review P2).
fn real_fs_names(masked: &str) -> Vec<String> {
    let ty = real_fs_type();
    let mut names = Vec::new();
    for at in word_positions(masked, &ty) {
        if let Some(name) = binding_name_before(masked, at) {
            names.push(name);
        }
        if let Some(name) = param_name_before(masked, at) {
            names.push(name);
        }
    }
    names.sort();
    names.dedup();
    names
}

/// The name bound by the `let` that receives the type name at `at`. **Looked at by statement, not
/// by line.**
///
/// If there is a `;` between the preceding `let` and the type name, that `let` belongs to **another
/// statement** — in `let other = 1;\nsend(LocalFileSystem::new());`, `other` is not mistaken for a
/// real FS.
fn binding_name_before(masked: &str, at: usize) -> Option<String> {
    let head = &masked[..at];
    let let_at = head.rfind("let ")?;
    if head[let_at..].contains(';') {
        return None;
    }
    binding_name(&head[let_at..])
}

/// The `NAME` of `let [mut] NAME[: T] = …`. It may span line breaks.
fn binding_name(src: &str) -> Option<String> {
    let at = src.find("let ")?;
    let rest = src[at + 4..].trim_start();
    let rest = rest.strip_prefix("mut ").unwrap_or(rest).trim_start();
    let name: String = rest
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    (!name.is_empty()).then_some(name)
}

/// If the type name at `at` is the type annotation of a parameter, that parameter name
/// (`NAME: [&][mut ]LocalFileSystem`).
///
/// A path name ending in `::` (`local_filesystem::LocalFileSystem`) is not an identifier even after
/// the `:` is stripped, so it drops out.
fn param_name_before(masked: &str, at: usize) -> Option<String> {
    let head = masked[..at].trim_end();
    let head = head.strip_suffix("mut").map(str::trim_end).unwrap_or(head);
    let head = head.strip_suffix('&').map(str::trim_end).unwrap_or(head);
    let head = head.strip_suffix(':')?;
    ident_before(head, head.len())
}

/// The identifier right before `at`.
fn ident_before(src: &str, at: usize) -> Option<String> {
    let head = &src[..at];
    let mut name: Vec<char> = head
        .chars()
        .rev()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    name.reverse();
    (!name.is_empty()).then(|| name.into_iter().collect())
}

/// The text of the statement containing `at` (from the preceding `;` / `{` / `}` to `at`).
fn statement_before(masked: &str, at: usize) -> &str {
    let head = &masked[..at];
    let start = head.rfind([';', '{', '}']).map_or(0, |i| i + 1);
    &head[start..]
}

/// After lexical analysis, returns the line numbers where a Recycle Bin send to a real FS appears.
///
/// There are 2 conditions for a violation (either is enough):
///
/// 1. The name of the receiver points at a real FS (`fs.delete_items(`)
/// 2. **The same statement** as the call touches the type name
///    (`LocalFileSystem::new().delete_items(` or
///    `Arc::new(LocalFileSystem::with_zip_code_page(cp)).delete_items(`)
///
/// 2 is not judged by "does a `.` come right after the construction expression" because the
/// arguments of the construction can contain a `.` (`with_zip_encoding(enc.clone())`). Looked at by
/// statement, there is no need to count matching parentheses.
fn offending_lines(src: &str) -> Vec<usize> {
    let masked = lex(src).masked;
    let names = real_fs_names(&masked);
    let ty = real_fs_type();
    let mut lines = Vec::new();

    for call in banned_calls() {
        let needle = format!(".{call}");
        for (dot, _) in masked.match_indices(needle.as_str()) {
            // The name of the receiver is taken **skipping whitespace**. Formatting splits a long
            // chain into the form `configured\n    .delete_items(…)`, so looking only right before
            // the `.` would miss it.
            let head = masked[..dot].trim_end();
            let by_name = ident_before(head, head.len()).is_some_and(|n| names.contains(&n));
            let by_statement = !word_positions(statement_before(&masked, dot), &ty).is_empty();
            if by_name || by_statement {
                lines.push(line_of(&masked, dot));
            }
        }
    }

    lines.sort_unstable();
    lines.dedup();
    lines
}

/// A test that uses a real FS has not a single plain Recycle Bin send.
#[test]
fn tests_never_send_to_the_real_recycle_bin_without_a_guard() {
    let mut offenders = Vec::new();
    for path in rust_files() {
        if rel(&path) == OWNER {
            continue;
        }
        let src = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        for line in offending_lines(&src) {
            offenders.push(format!("  {}:{line}", rel(&path)));
        }
    }

    assert!(
        offenders.is_empty(),
        "Sent to the real Recycle Bin in a form that cannot be recovered (#1786):\n{}\n\
         Use `Recycled::send` / `send_partial` of `nextfiler::tests::recycle_bin`.\n\
         If the cleanup is placed on the side of the return value, the run that failed at an \
         assert in the middle keeps its leftovers in the real Recycle Bin.",
        offenders.join("\n")
    );
}

/// The type name of the temporary directory that has a sweep.
const SWEPT_TYPE: &str = "SweptTempDir";

/// The mark that declares a temporary directory type. `SWEPT_TYPE` contains it too.
const TEMP_DIR_TYPE: &str = "TempDir";

/// The spelling of the identifiers appearing in a type joined with `::` (`tempfile::TempDir` →
/// `tempfile::TempDir`).
///
/// The `printing` of `syn` requires `quote`, so **only the identifiers are picked up and
/// reassembled**. A form wrapped in a reference or generics has its spelling broken, but the only
/// ones that break are those already on the violation side.
fn type_spelling(ty: &syn::Type) -> String {
    struct Idents(Vec<String>);
    impl<'ast> Visit<'ast> for Idents {
        fn visit_ident(&mut self, node: &'ast syn::Ident) {
            self.0.push(node.to_string());
        }
    }
    let mut idents = Idents(Vec::new());
    idents.visit_type(ty);
    idents.0.join("::")
}

/// The path of a module. Empty directly under the file.
type Scope = Vec<String>;

/// Lines up, in order of likelihood, the modules that the path `segments` written by code in
/// `scope` can point at.
///
/// **A path is written relative to the current position** (review P2). Looking up `super::D` as
/// `["super"]` from the root misses, and a public entrance that does not sweep gets past the
/// gatekeeper.
///
/// - `crate::…` — **the scan sees only one file**, so a path from the crate root passes outside
///   this file (`crate::tests::recycle_bin::inner::D`). Truncating from the front one by one, it
///   looks for the longest one that hits a module inside this file
/// - `self::…` — under the current position
/// - `super::…` — under the position reached by going out as many levels as the number of `super`.
///   No candidate once it goes past the root
/// - anything else — from under the current position outward one level at a time, and finally from
///   the root. It is picked up by the same single route whether `mod inner` is under itself or at
///   a sibling position
fn relative_scopes(scope: &[String], segments: &[String]) -> Vec<Scope> {
    match segments.first().map(String::as_str) {
        Some("crate") => {
            let rest = &segments[1..];
            (0..=rest.len()).map(|skip| rest[skip..].to_vec()).collect()
        }
        Some("self") => {
            let mut at = scope.to_vec();
            at.extend_from_slice(&segments[1..]);
            vec![at]
        }
        Some("super") => {
            let ups = segments.iter().take_while(|s| *s == "super").count();
            if ups > scope.len() {
                return Vec::new();
            }
            let mut at = scope[..scope.len() - ups].to_vec();
            at.extend_from_slice(&segments[ups..]);
            vec![at]
        }
        _ => {
            let mut candidates = Vec::new();
            let mut base = scope.to_vec();
            loop {
                let mut candidate = base.clone();
                candidate.extend_from_slice(segments);
                candidates.push(candidate);
                if base.is_empty() {
                    break;
                }
                base.pop();
            }
            candidates
        }
    }
}

/// The aliases attached to types ((module path, alias) → the spelling resolved one step).
///
/// **Interposing an alias lets the spelling check through.** Writing an allowlist in the shape of
/// names goes silent every time an entrance is added (#1663), so aliases are followed and turned
/// into **the spelling after resolution**. The reverse direction (`type X = SweptTempDir;`) is
/// resolved by the same route, so a legitimate alias is not listed as a violation either.
///
/// # Three kinds are collected, with no narrowing
///
/// - `type PlainDir = tempfile::TempDir;` (`ItemType`)
/// - `use tempfile::TempDir as PlainDir;` (the `Rename` of `ItemUse`. **It cannot be picked up as
///   an `ItemType`**)
/// - `use inner::D;` (`Name`. It makes no alias, but it **brings in an alias defined in another
///   module**, so it is noted with its path)
///
/// **It must not be narrowed to "only what points at a temporary directory".** If narrowed, the
/// second step of a multi-step alias (`type Plain = tempfile::TempDir; type Indirect = Plain;`)
/// does not enter the map, and the entrance that returns `Indirect` vanishes entirely (review P2 of
/// PR#1931).
///
/// # The key needs the module path
///
/// With only the identifier as the key, **the same names in different scopes overwrite each
/// other**. If the `type D = SweptTempDir;` of `mod tests` replaces the top-level
/// `type D = tempfile::TempDir;`, the public entrance that returns `D` is mistaken as "returns a
/// type that sweeps" and the gatekeeper goes green (also review P2). **"An error on the side of
/// picking up more only turns red" does not hold for a map that has flattened the scopes** — the
/// moment they are flattened, there is a route that falls to the side of picking up less.
///
/// [Resolution](TypeAliases::resolve) goes from the same scope as the entrance outward.
#[derive(Default)]
struct TypeAliases {
    by_scope: BTreeMap<(Scope, String), String>,
    /// The position during collection.
    scope: Scope,
}

impl TypeAliases {
    /// Turns `spelled`, as seen from `scope`, into the spelling after following the aliases to the
    /// end.
    ///
    /// **It stops even when it steps into a cycle** (`type A = B; type B = A;`). It remembers the
    /// spellings visited and gets out on the second time.
    fn resolve(&self, scope: &[String], spelled: &str) -> String {
        self.resolve_guarded(scope, spelled, &mut BTreeSet::new())
    }

    /// The body of [`resolve`](TypeAliases::resolve).
    ///
    /// `visiting` is the names that [the last resort](TypeAliases::any_temp_dir) is resolving right
    /// now. **It comes back here from inside that move**, so re-entry has to be stopped, but **it
    /// must not be stopped uniformly** — if the middle of a multi-step alias comes from a glob,
    /// resolution stops there and the candidate of the plain type drops out (review P2). Only
    /// re-entry **to the same name** is stopped.
    fn resolve_guarded(
        &self,
        scope: &[String],
        spelled: &str,
        visiting: &mut BTreeSet<String>,
    ) -> String {
        let mut current = spelled.to_string();
        let mut seen = BTreeSet::new();
        while seen.insert(current.clone()) {
            match self.lookup_guarded(scope, &current, visiting) {
                Some(next) => current = next,
                None => break,
            }
        }
        current
    }

    /// What `name` visible from `scope` refers to.
    ///
    /// **A name without a path** is followed from its own scope outward one level at a time (the
    /// closest to how Rust sees it). **A name with a path** is looked up after [normalizing it from
    /// the current position](relative_scopes).
    ///
    /// Only when both miss, as the last resort, it falls to "the one that points at a temporary
    /// directory among the same names in any scope". This is for forms whose path cannot be decided
    /// from the spelling, such as `use inner::*;`, and for `crate::…` pointing outside this file,
    /// and it **falls to the side that turns red** (all that happens is being told to return a
    /// type that sweeps). A run that is resolved by scope never gets this far, so the same names in
    /// different scopes are not mixed up (review P2).
    fn lookup_guarded(
        &self,
        scope: &[String],
        name: &str,
        visiting: &mut BTreeSet<String>,
    ) -> Option<String> {
        let Some((path, ident)) = name.rsplit_once("::") else {
            let mut at = scope.to_vec();
            loop {
                if let Some(found) = self.by_scope.get(&(at.clone(), name.to_string())) {
                    return Some(found.clone());
                }
                if at.is_empty() {
                    break;
                }
                at.pop();
            }
            return self.any_temp_dir(name, visiting);
        };

        let segments: Scope = path.split("::").map(str::to_string).collect();
        for candidate in relative_scopes(scope, &segments) {
            if let Some(found) = self.by_scope.get(&(candidate, ident.to_string())) {
                return Some(found.clone());
            }
        }
        self.any_temp_dir(ident, visiting)
    }

    /// Among the aliases that go by `name` in any scope, the one that points at a temporary
    /// directory.
    ///
    /// **The candidates are looked at after being followed to the end "from the scope where that
    /// alias was written".** Narrowing by the spelling of the right-hand side alone drops a
    /// multi-step alias from the candidates — the `D` of `mod b { type Plain = tempfile::TempDir;
    /// type D = Plain; }` has `Plain` on the right-hand side and so does not contain `TempDir`;
    /// only the same-named `mod a { type D = SweptTempDir; }` is left and the entrance is mistaken
    /// for safe (review P2).
    ///
    /// **If there is a candidate that does not sweep, that one is returned.** If it were enough to
    /// take the first one found, when a type that sweeps and a plain type are lined up under the
    /// same name, the safe one would be picked in the order of the `BTreeMap`. **"The last resort
    /// falls to the side that turns red" does not hold the moment only one candidate is chosen**
    /// (also review P2).
    ///
    /// **Re-entry is stopped only "to the same name".** It comes back here from the resolution of a
    /// candidate, so it has to be stopped, but with a uniform invalidation such as `last_resort`,
    /// resolution stops when the middle of a multi-step alias comes from a glob, and the candidate
    /// of the plain type drops out again (review P2). Names are pushed onto `visiting`, and only
    /// that name is left out.
    fn any_temp_dir(&self, name: &str, visiting: &mut BTreeSet<String>) -> Option<String> {
        if !visiting.insert(name.to_string()) {
            return None;
        }
        // Take a copy first, so as not to enter resolution while `self` is borrowed during the
        // iteration.
        let entries: Vec<(Scope, String)> = self
            .by_scope
            .iter()
            .filter(|((_, key), _)| key == name)
            .map(|((scope, _), value)| (scope.clone(), value.clone()))
            .collect();
        let candidates: Vec<String> = entries
            .into_iter()
            .map(|(scope, value)| self.resolve_guarded(&scope, &value, visiting))
            .filter(|resolved| resolved.contains(TEMP_DIR_TYPE))
            .collect();
        visiting.remove(name);

        candidates
            .iter()
            .find(|resolved| !resolved.contains(SWEPT_TYPE))
            .or(candidates.first())
            .cloned()
    }

    /// Walks the tree of a `use`. `prefix` is the path so far.
    fn collect_use(&mut self, tree: &syn::UseTree, prefix: &[String]) {
        match tree {
            syn::UseTree::Path(path) => {
                let mut next = prefix.to_vec();
                next.push(path.ident.to_string());
                self.collect_use(&path.tree, &next);
            }
            syn::UseTree::Group(group) => {
                for item in &group.items {
                    self.collect_use(item, prefix);
                }
            }
            syn::UseTree::Rename(rename) => {
                let mut full = prefix.to_vec();
                full.push(rename.ident.to_string());
                self.record(rename.rename.to_string(), full.join("::"));
            }
            syn::UseTree::Name(name) => {
                let mut full = prefix.to_vec();
                full.push(name.ident.to_string());
                self.record(name.ident.to_string(), full.join("::"));
            }
            // What comes in through a `*` cannot be decided from the spelling. The third step of
            // `lookup` takes charge of it.
            syn::UseTree::Glob(_) => {}
        }
    }

    fn record(&mut self, name: String, spelled: String) {
        // A form that resolves to itself (the `TempDir` of `use tempfile::TempDir;`) only makes a
        // cycle, so it is not put in. `resolve` stops even on a cycle, but there is no point in
        // putting it in the map.
        if name != spelled {
            self.by_scope.insert((self.scope.clone(), name), spelled);
        }
    }
}

impl<'ast> Visit<'ast> for TypeAliases {
    fn visit_item_type(&mut self, node: &'ast syn::ItemType) {
        self.record(node.ident.to_string(), type_spelling(&node.ty));
    }

    fn visit_item_use(&mut self, node: &'ast syn::ItemUse) {
        self.collect_use(&node.tree, &[]);
    }

    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        // Collect inside a private module too. It is merely not counted as an entrance, and **an
        // alias there has to be kept apart as the same name in a different scope** (if not kept
        // apart, they overwrite each other).
        self.scope.push(node.ident.to_string());
        syn::visit::visit_item_mod(self, node);
        self.scope.pop();
    }

    fn visit_block(&mut self, _node: &'ast syn::Block) {
        // A `type` / `use` inside a function cannot be used from a signature. Picking it up would
        // only overwrite an alias of the same module.
    }
}

/// The spelling of the return values of the temporary directories that the consolidation target
/// hands out **in a form that can be chosen from outside**.
///
/// **Do not count by name one by one.** Looking only at "`temp_dir` returns a type that sweeps"
/// goes silent the run a second entrance returning a plain type is added — that is the form in
/// which the opt-in removed in #1929 comes straight back. If every entrance it hands out is
/// collected and the spelling is checked, both ways of returning are picked up by the same single
/// route.
///
/// # The judgment of "can be chosen from outside" (the same 2 traps as #1916)
///
/// The form that searches `pub fn` lexically is too narrow. **An error on the side of picking up
/// less silently loosens**, so it is looked at by the visibility in the real AST:
///
/// - With `Visibility::Public` alone, `pub(crate)` / `pub(super)` / `pub(in …)` slip through. The
///   calls of `temp_dir()` are, except for one place, inside the same crate, so a second
///   `pub(crate)` one becomes **a complete opt-in entrance that nearly every caller can choose
///   normally**.
/// - Treating `Visibility::Inherited` uniformly as private, **the methods of a trait impl slip
///   through**. A visibility qualifier cannot be written on a trait impl syntactically and is
///   always `Inherited`, but if it implements a public trait, it can be called from wherever the
///   trait is visible.
///
/// It does not walk into a private module. It cannot be chosen from a file outside, so it is not an
/// entrance (the `#[cfg(test)] mod tests` of the consolidation target is this case).
fn public_temp_dir_returns(code: &str) -> Vec<String> {
    let ast = syn::parse_file(code).expect("the consolidation target should be parseable as Rust");
    let mut aliases = TypeAliases::default();
    aliases.visit_file(&ast);
    let mut factories = TempDirFactories {
        aliases,
        returns: Vec::new(),
        in_trait_impl: false,
        scope: Scope::new(),
    };
    factories.visit_file(&ast);
    factories.returns
}

struct TempDirFactories {
    /// The aliases of types appearing in this file.
    aliases: TypeAliases,
    returns: Vec<String>,
    /// Whether the `impl` being walked now is a trait impl.
    in_trait_impl: bool,
    /// The path of the module being walked now. Aliases are resolved **from this position**.
    scope: Scope,
}

impl TempDirFactories {
    /// If the return value is a temporary directory, record the spelling **after the aliases have
    /// been followed to the end**.
    fn record(&mut self, output: &syn::ReturnType) {
        let syn::ReturnType::Type(_, ty) = output else {
            return;
        };
        let resolved = self.aliases.resolve(&self.scope, &type_spelling(ty));
        if resolved.contains(TEMP_DIR_TYPE) {
            self.returns.push(resolved);
        }
    }
}

impl<'ast> Visit<'ast> for TempDirFactories {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        syn::visit::visit_item_fn(self, node);
        if matches!(node.vis, syn::Visibility::Inherited) {
            return;
        }
        self.record(&node.sig.output);
    }

    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        // Set it aside and restore it, so that we can return from a nested `impl` (such as inside a
        // function body).
        let outer = self.in_trait_impl;
        self.in_trait_impl = node.trait_.is_some();
        syn::visit::visit_item_impl(self, node);
        self.in_trait_impl = outer;
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        syn::visit::visit_impl_item_fn(self, node);
        if matches!(node.vis, syn::Visibility::Inherited) && !self.in_trait_impl {
            return;
        }
        self.record(&node.sig.output);
    }

    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        if matches!(node.vis, syn::Visibility::Inherited) {
            return;
        }
        self.scope.push(node.ident.to_string());
        syn::visit::visit_item_mod(self, node);
        self.scope.pop();
    }
}

/// The consolidation target is alive.
///
/// The check above only says "the forbidden form is absent", so it goes green even if
/// `recycle_bin.rs` is deleted. So that it does not go **green while guarding nothing**, this
/// separately confirms that the substitute form exists.
///
/// The judgment is made on **the body with comments blanked out**. If the plain body were searched,
/// the doc comment explaining this section contains its own names, so it would stay green even with
/// the contents emptied.
#[test]
fn the_sanctioned_guard_is_alive() {
    let owner = rust_files()
        .into_iter()
        .find(|path| rel(path) == OWNER)
        .unwrap_or_else(|| panic!("{OWNER} is missing; if the target moved, update OWNER"));
    let src = std::fs::read_to_string(&owner).expect("cannot read the consolidation target");
    let code = lex(&src).masked;
    // The 3 of "the entrance that sends", "recover in drop" and "actually call the recovery" make a
    // mechanism only when all are present.
    //
    // The sweep (#1920) is looked at with the same 3. It deals with items **the test did not
    // send**, so even with its contents emptied, a check of the type "the items sent are not left"
    // does not catch it — the tests that hold a `SweptTempDir` stay green while leftovers come back
    // to the real Recycle Bin.
    //
    // The spelling of the third changed in #1922. The recovery is not the `undelete` verb
    // (`restore_items`) but direct deletion of `$R`/`$I`, and the sweep is split into the choosing
    // side (`items_deleted_under`) and the removing side (`purge_recycled`). **Both are named** —
    // an implementation that only chooses and does not remove does not slip past a check of the
    // type "the items sent are not left", but the sweep side goes through green.
    //
    // As the fourth, "the side that counts plain" (`paired_metadata_names`) is needed (#1953). The
    // enumeration of the shell **drops entirely** an item whose `$I` is held, so the choosing side
    // alone cannot tell it from "there was nothing to sweep", and removes even the temporary
    // directory of the mark — even then the 3 above stay in place, and every check up to here goes
    // green.
    //
    // The fifth is "the side that notes a `$I` that could not be removed and picks it up again"
    // (`purge_and_note` / `retry_noted_metadata`) (#1969). An orphaned `$I` **appears in no
    // enumeration**, so even if the noting side is dropped the above 4 stay in place — "an item
    // that cannot be restored even when opened" remains permanently in the Recycle Bin, and every
    // check goes green. **Both the writing side and the reading side are named** (with only one, an
    // implementation that writes but does not read, or reads but does not write, slips through).
    for name in [
        "struct Recycled",
        "impl Drop for Recycled",
        "purge_recycled(",
        "struct SweptTempDir",
        "impl Drop for SweptTempDir",
        "items_deleted_under(",
        "paired_metadata_names(",
        "purge_and_note(",
        "retry_noted_metadata(",
    ] {
        assert!(
            code.contains(name),
            "no `{name}` found in the implementation of {OWNER}. The consolidation target whiffs"
        );
    }

    // **The note cannot be bypassed** (#1969). An orphaned `$I` **appears in no enumeration**, so
    // if `purge_recycled` is called directly and the leftovers fail to be noted, they can never be
    // picked up again. Moreover, the call on the sweep side (`sweep_bin_complaint`) **cannot be
    // pinned down by a test** — when a `$I` is held the shell hides the whole item, so the only
    // route where a failure can be injected is that of `Recycled`. **Only that is pinned down by
    // count.**
    //
    // Only what is before `mod tests` is counted. The tests directly measure the contract of
    // `purge_recycled` (that the return value moves to `$I`), so the calls over there are in the
    // correct form.
    let production = &code[..code.find("mod tests {").unwrap_or(code.len())];
    for (name, want, why) in [
        (
            "purge_recycled(",
            2,
            "should be only the definition and 1 call from `purge_and_note`. If it increased, a route that bypasses the note has sprouted",
        ),
        (
            "purge_and_note(",
            3,
            "should be the definition and 2 places, `Recycled::drop` / `sweep_bin_complaint`. If it decreased, one of them no longer notes",
        ),
        // **The reaper's `Once` cannot be entered from outside the gate** (#1980). If even one
        // route appears that waits for `ENUM_GATE` while holding the `Once`, it deadlocks with the
        // side that holds `write` and waits for the `Once`, and every `temp_dir()` stops — it shows
        // up only when the leftovers of a failed run are in `%TEMP%`, so it normally goes through
        // green. That `once_behind_the_gate` runs it behind the gate is watched by
        // `the_reaper_runs_behind_the_shared_gate`, but **a route that bypasses that and calls
        // `call_once` directly** can only be pinned down by count.
        //
        // It is not added to the `contains` table above — that one looks as far as `mod tests`, so
        // a single call on the test side keeps the name alive (green even if it vanishes from the
        // production side). **Counting in the slice of the production side** pins down "it exists"
        // and "there is no bypass" at the same time.
        (
            "once_behind_the_gate(",
            2,
            "should be only the definition and 1 call from `reap_orphans_once`. If 0, the step that runs it behind the gate has vanished",
        ),
        (
            "call_once(",
            1,
            "should be only the 1 place in `once_behind_the_gate`. If it increased, a route entering the `Once` from outside the gate has sprouted",
        ),
    ] {
        assert_eq!(
            production.matches(name).count(),
            want,
            "the count of `{name}` in {OWNER} has changed ({why})"
        );
    }

    // **The sweep cannot be put back to opt-in** (#1929). Every temporary directory that the
    // consolidation target hands out must be a type that sweeps — if even one entrance returning a
    // plain type exists, the leftovers of the test that chose it are picked up by nobody, and every
    // check up to here goes through green.
    //
    // **This one is given the plain body, not `masked`.** `syn` handles comments and strings
    // itself, so giving it a body blanked out into spaces would break the parsing itself.
    let returns = public_temp_dir_returns(&src);
    assert!(
        !returns.is_empty(),
        "{OWNER} does not hand out temporary directories. If the entrance moved, update this check"
    );
    let plain: Vec<&String> = returns.iter().filter(|r| !r.contains(SWEPT_TYPE)).collect();
    assert!(
        plain.is_empty(),
        "{OWNER} exposes a temporary directory that does not sweep (the opt-in of #1929 is back): \
         {plain:?}\n\
         A Recycle Bin send that happens inside the code under test cannot be pinned down by the \
         scan, so if it is made choosable, a run that chose wrongly silently increases the \
         leftovers."
    );
}

/// A pinning test of the scanner.
///
/// The scan body only claims "zero violations", so it stays green even if the way the mark is
/// built is broken (in #1662 a mutation of the word boundary actually went through the scan body
/// green). **Detecting the forbidden form** and **not detecting the allowed forms** are both pinned
/// with assembled inputs.
#[test]
fn the_scanner_separates_the_banned_form_from_the_allowed_ones() {
    let ty = real_fs_type();
    let [trash, partial] = banned_calls();
    let permanent = format!("{}{}", "delete_items_permanently", "(");
    // Line up **all** the public construction forms. If even one is dropped, the check goes silent
    // for that entrance alone.
    let new = format!("{ty}::new()");
    let default = format!("{ty}::default()");
    let with_encoding = format!("{ty}::with_zip_encoding(enc.clone())");
    let with_code_page = format!("{ty}::with_zip_code_page(65001)");

    let cases: [(&str, String, usize); 19] = [
        (
            "construction with `new()`",
            format!("let fs = {new};\nfs.{trash}&[p], None);"),
            1,
        ),
        (
            "construction with `default()`",
            format!("let fs = {default};\nfs.{trash}&[p], None);"),
            1,
        ),
        (
            "construction with `with_zip_encoding(...)` (raised again in the review)",
            format!("let fs = {with_encoding};\nfs.{trash}&[p], None);"),
            1,
        ),
        (
            "construction with `with_zip_code_page(...)` (raised again in the review)",
            format!("let configured = {with_code_page};\nconfigured.{trash}&[p], None);"),
            1,
        ),
        (
            "type name only in the annotation, not in the construction (`Default::default()`)",
            format!("let fs: {ty} = Default::default();\nfs.{trash}&[p], None);"),
            1,
        ),
        (
            "binding across lines (a form that formatting normally produces)",
            format!("let fs =\n    {new};\nfs.{trash}&[p], None);"),
            1,
        ),
        (
            "receiver split from the call by a line break (a form that formatting normally \
             produces)",
            format!("let configured = {with_code_page};\nconfigured\n    .{trash}&[p], None);"),
            1,
        ),
        (
            "partial deletion on a real FS",
            format!("let fs = {new};\nfs.{partial}&[p], None);"),
            1,
        ),
        (
            "binding with `mut` and a type annotation",
            format!("let mut fs: {ty} = {new};\nfs.{trash}&[p], None);"),
            1,
        ),
        (
            "chained on the next line without a binding",
            format!("let t = {new}\n    .{trash}&[p], None);"),
            1,
        ),
        (
            "chained after wrapping in `Arc::new`",
            format!("Arc::new({with_encoding}).{trash}&[p], None);"),
            1,
        ),
        (
            "real FS received as an argument (the same as the consolidation target)",
            format!("fn send(fs: &{ty}, p: &[PathBuf]) {{\n    fs.{trash}p, None);\n}}"),
            1,
        ),
        (
            "real FS received as an argument by value",
            format!("fn send(fs: {ty}, p: &[PathBuf]) {{\n    fs.{trash}p, None);\n}}"),
            1,
        ),
        (
            "a `let` of another statement is not mistaken for a real FS",
            format!("let other = 1;\nsend({new});\nother.{trash}&[p], None);"),
            0,
        ),
        (
            "another type that has the type name as a prefix (word boundary)",
            format!("let fs = {ty}Mock::new();\nfs.{trash}&[p], None);"),
            0,
        ),
        (
            "permanent deletion on a real FS",
            format!("let fs = {new};\nfs.{permanent}&[p], None);"),
            0,
        ),
        (
            "deletion on a different FS (not dragged in even if the same file creates a real FS)",
            format!("let fs = SftpFileSystem::new();\nlet local = {new};\nfs.{trash}&[p], None);"),
            0,
        ),
        (
            "mention in a comment",
            format!("let fs = {new};\n// fs.{trash});"),
            0,
        ),
        (
            "mention in a string literal",
            format!("let fs = {new};\nlet msg = \"fs.{trash})\";"),
            0,
        ),
    ];

    for (name, src, expected) in cases {
        assert_eq!(
            offending_lines(&src).len(),
            expected,
            "{name}: the scan result differs from the expectation (input: {src})"
        );
    }

    // If there are several in the same file, all are listed with line numbers (it does not cut off
    // at one).
    let two = format!("let fs = {new};\nfs.{trash}a);\nfs.{trash}b);\n");
    assert_eq!(offending_lines(&two), vec![2, 3]);
}

/// A pinning test for the side that checks "there is no entrance that does not sweep" (#1929).
///
/// This check too only claims "zero violations", so it stays green even if the way of collecting is
/// broken. **Picking up the forms that should be picked up** and **not picking up the forms that
/// must not be picked up** are both pinned with assembled inputs. In particular, if an entrance
/// that is not `pub` were picked up, the plain `marked_temp_dir` used only inside the consolidation
/// target would turn into a violation, and the check would become unusable.
///
/// **The 3 forms of visibility and aliases are lined up.** It once searched `pub fn` lexically, but
/// that let a second `pub(crate)` one through (a finding of the PR review). **An error on the side
/// of picking up less silently loosens**, so the form that slipped through is put here and pinned
/// down.
#[test]
fn the_factory_check_separates_the_swept_type_from_the_plain_one() {
    let swept = SWEPT_TYPE.to_string();
    let plain = format!("{}{}", "tempfile::", "TempDir");

    let cases: [(&str, String, Vec<String>); 29] = [
        (
            "public entrance that returns the type that sweeps",
            format!("pub fn temp_dir() -> {swept} {{\n    todo!()\n}}"),
            vec![swept.clone()],
        ),
        (
            "public entrance changed back to the plain type (revival of the opt-in of #1929)",
            format!("pub fn temp_dir() -> {plain} {{\n    todo!()\n}}"),
            vec![plain.clone()],
        ),
        (
            "a second one returning the plain type added (missed if counted by name)",
            format!(
                "pub fn temp_dir() -> {swept} {{\n    todo!()\n}}\n\
                 pub fn plain_temp_dir() -> {plain} {{\n    todo!()\n}}"
            ),
            vec![swept.clone(), plain.clone()],
        ),
        (
            "second `pub(crate)` one (nearly all callers are inside the same crate)",
            format!("pub(crate) fn plain_temp_dir() -> {plain} {{\n    todo!()\n}}"),
            vec![plain.clone()],
        ),
        (
            "second `pub(super)` one",
            format!("pub(super) fn plain_temp_dir() -> {plain} {{\n    todo!()\n}}"),
            vec![plain.clone()],
        ),
        (
            "method of a trait impl (a visibility qualifier cannot be written, always Inherited)",
            format!(
                "impl MakeDir for Factory {{\n    fn make(&self) -> {plain} {{\n        todo!()\n    }}\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "private method of an inherent impl",
            format!(
                "impl Factory {{\n    fn make(&self) -> {plain} {{\n        todo!()\n    }}\n}}"
            ),
            Vec::new(),
        ),
        (
            "spelling hidden with a type alias",
            format!(
                "pub type PlainDir = {plain};\n\
                 pub fn plain_temp_dir() -> PlainDir {{\n    todo!()\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "spelling hidden with `use … as` (not picked up as an `ItemType`; review P2)",
            format!(
                "use {plain} as PlainDir;\n\
                 pub fn plain_temp_dir() -> PlainDir {{\n    todo!()\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "alias inside a `use` group",
            format!(
                "use tempfile::{{Builder, {} as PlainDir}};\n\
                 pub fn plain_temp_dir() -> PlainDir {{\n    todo!()\n}}",
                TEMP_DIR_TYPE
            ),
            vec![plain.clone()],
        ),
        (
            "multi-step alias (narrowing at the first step drops the second from the map; review \
             P2)",
            format!(
                "type Plain = {plain};\n\
                 type Indirect = Plain;\n\
                 pub fn plain_temp_dir() -> Indirect {{\n    todo!()\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "cyclic alias (resolution stops)",
            "type A = B;\ntype B = A;\npub fn f() -> A {\n    todo!()\n}".to_string(),
            Vec::new(),
        ),
        (
            "same-named alias in a private module does not overwrite the outer one (review P2)",
            format!(
                "type D = {plain};\n\
                 pub fn plain_temp_dir() -> D {{\n    todo!()\n}}\n\
                 mod tests {{\n    type D = {swept};\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "outer alias is visible from the inside too (the scope is followed outward)",
            format!(
                "type D = {plain};\n\
                 pub mod inner {{\n    pub fn plain_temp_dir() -> D {{\n        todo!()\n    }}\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "alias of another module brought in with `use` (looked up with its path)",
            format!(
                "mod inner {{\n    pub type D = {plain};\n}}\n\
                 use inner::D;\n\
                 pub fn plain_temp_dir() -> D {{\n    todo!()\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "`use inner::*;` (the path cannot be followed, so it falls to the side that turns red)",
            format!(
                "mod inner {{\n    pub type D = {plain};\n}}\n\
                 use inner::*;\n\
                 pub fn plain_temp_dir() -> D {{\n    todo!()\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "relative path with `super::` (looking it up as `[\"super\"]` from the root misses)",
            format!(
                "pub type D = {plain};\n\
                 pub mod inner {{\n    pub fn plain_temp_dir() -> super::D {{\n        todo!()\n    }}\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "two levels out with `super::super::`",
            format!(
                "pub type D = {plain};\n\
                 pub mod a {{\n    pub mod b {{\n        pub fn plain_temp_dir() -> super::super::D {{\n            todo!()\n        }}\n    }}\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "relative path with `self::`",
            format!(
                "pub type D = {plain};\n\
                 pub fn plain_temp_dir() -> self::D {{\n    todo!()\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "`crate::` path pointing outside this file (truncate the front and hit an inner \
             module)",
            format!(
                "pub type D = {swept};\n\
                 pub mod inner {{\n    pub type D = {plain};\n}}\n\
                 pub fn plain_temp_dir() -> crate::tests::recycle_bin::inner::D {{\n    todo!()\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "not resolved by scope, with a swept type and a plain type under the same name \
             (falls to the plain type)",
            format!(
                "mod a {{\n    pub type D = {swept};\n}}\n\
                 mod b {{\n    pub type D = {plain};\n}}\n\
                 use b::*;\n\
                 pub fn plain_temp_dir() -> D {{\n    todo!()\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "the same shape with the plain-type side a multi-step alias (candidates are also \
             followed to the end first)",
            format!(
                "mod a {{\n    pub type D = {swept};\n}}\n\
                 mod b {{\n    pub type Plain = {plain};\n    pub type D = Plain;\n}}\n\
                 use b::*;\n\
                 pub fn plain_temp_dir() -> D {{\n    todo!()\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "the same shape with the middle of the multi-step alias from a glob (stopping re-entry \
             uniformly drops the candidate)",
            format!(
                "mod a {{\n    pub type D = {swept};\n}}\n\
                 mod c {{\n    pub type Plain = {plain};\n}}\n\
                 mod b {{\n    use super::c::*;\n    pub type D = Plain;\n}}\n\
                 use b::*;\n\
                 pub fn plain_temp_dir() -> D {{\n    todo!()\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "an alias inside a function cannot be used from the signature, so it is not collected",
            format!(
                "type D = {swept};\n\
                 pub fn temp_dir() -> D {{\n    type D = {plain};\n    todo!()\n}}"
            ),
            vec![swept.clone()],
        ),
        (
            "alias of the swept type (a legitimate form is not listed as a violation)",
            format!(
                "pub type Swept = {swept};\n\
                 pub fn temp_dir() -> Swept {{\n    todo!()\n}}"
            ),
            vec![swept.clone()],
        ),
        (
            "entrance not exposed (a plain temporary directory used only inside the consolidation \
             target)",
            format!("fn marked_temp_dir() -> {plain} {{\n    todo!()\n}}"),
            Vec::new(),
        ),
        (
            "inside a private module (cannot be chosen from a file outside)",
            format!(
                "mod tests {{\n    pub fn plain_temp_dir() -> {plain} {{\n        todo!()\n    }}\n}}"
            ),
            Vec::new(),
        ),
        (
            "public function that does not return a temporary directory",
            "impl Factory {\n    pub fn path(&self) -> &Path {\n        self.temp.path()\n    }\n}"
                .to_string(),
            Vec::new(),
        ),
        (
            "mention in a comment or string literal (`syn` removes it as syntax)",
            format!(
                "// pub fn plain_temp_dir() -> {plain} {{}}\n\
                 pub fn describe() -> &'static str {{\n    \
                 \"pub fn plain_temp_dir() -> {plain}\"\n}}"
            ),
            Vec::new(),
        ),
    ];

    for (name, src, expected) in cases {
        assert_eq!(
            public_temp_dir_returns(&src),
            expected,
            "{name}: the collected return values differ from the expectation (input: {src})"
        );
    }
}
