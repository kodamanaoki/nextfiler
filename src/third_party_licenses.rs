//! The third-party license notices bundled with the release artifacts (#1513).
//!
//! **The app itself does not use it.** The release packaging (`packaging/package_release.ps1`)
//! calls it through [`gen_third_party_licenses`] and writes out `THIRD-PARTY-LICENSES.md` and,
//! from the same [`Collection`], the CycloneDX SBOM `SBOM.cdx.json` ([`render_cyclonedx`], #3209).
//! It is placed in the library because `tests/publishing_test.rs` (the copyleft check of #1837)
//! and `tests/third_party_licenses_test.rs` (the coverage of the texts) call the same decisions —
//! **if the SPDX reading and the allow list were kept in 2 places, loosening one would let the
//! other silently pass** (the same form as #1625).
//!
//! [`gen_third_party_licenses`]: ../../src/bin/gen_third_party_licenses.rs
//!
//! # Why the notices are needed
//!
//! MIT / BSD / ISC / Zlib all require "including the copyright notice and the permission notice
//! in copies". This has nothing to do with whether the source is published, and it becomes **the
//! obligation of whoever distributes the binary**. Those with their own terms (UnRAR) and those
//! that need the full text reproduced are handled by hand in [`THIRD-PARTY-NOTICES.md`], and
//! **the copyright notice of each crate is machine-generated here**.
//!
//! [`THIRD-PARTY-NOTICES.md`]: ../../THIRD-PARTY-NOTICES.md
//!
//! # Where the texts are taken from
//!
//! It reads the `LICENSE*` / `COPYING*` / `NOTICE*` placed in the crate's source (next to the
//! `manifest_path` of `cargo metadata`). **As of 2026-08-24, 25 of 437 crates do not ship a
//! license file**, so just those are filled in with the SPDX canonical text ([`SPDX_TEXTS`]),
//! and the fact that they were filled in is put at the top of the list — filling in silently would
//! hide from everyone that "it was distributed without knowing who the copyright holder is".

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

// ---------------------------------------------------------------------------
// Reading SPDX
// ---------------------------------------------------------------------------

/// The SPDX identifiers judged **not to propagate copyleft to the whole distribution** even when
/// the binary is distributed.
///
/// # Why an allow list (and not a deny list)
///
/// With the form "list the spellings of copyleft and let everything else through", **an
/// identifier that is not in the table passes silently** — even if a strong copyleft such as
/// `CECILL-2.1` were pulled in, it would stay green. Omissions from the table are bound to
/// happen, so the form is chosen by which way it falls when one is omitted. **What is not known
/// falls to the failing side** (the lesson of #1544).
///
/// When an unknown identifier is met, decide what it is and add it to this table (or pass on the
/// dependency without adding it). That **a person made the decision remains in the diff** is the
/// other aim of this form.
///
/// `MPL-2.0` is included as a deliberate acceptance. It is a file-level copyleft, and unless the
/// file itself is modified it does not propagate to an artifact that merely links it
/// (`option-ext` is the case, and it is noticed in [`THIRD-PARTY-NOTICES.md`]). **`EPL` / `CDDL`,
/// for which the same reasoning might hold, are deliberately not included** — a person can decide
/// when one is actually pulled in, and letting them through in advance would erase the property
/// that "the decision remains in the diff".
///
/// [`THIRD-PARTY-NOTICES.md`]: ../../THIRD-PARTY-NOTICES.md
pub const PERMISSIVE_LICENSES: &[&str] = &[
    // Those that actually appear in the runtime dependencies.
    "0BSD",
    "Apache-2.0",
    "BSD-1-Clause",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "BSL-1.0",
    "CC0-1.0",
    "CDLA-Permissive-2.0",
    "ISC",
    "MIT",
    "MIT-0",
    "Unicode-3.0",
    "Unlicense",
    "Zlib",
    "bzip2-1.0.6",
    // File-level copyleft. Deliberately accepted, as the doc comment above says.
    "MPL-2.0",
];

/// Which one to choose when there is a choice with `OR`. The earlier, the higher the priority.
///
/// "For crates that offer a choice of licenses …, the choice is always MIT or Apache-2.0" in
/// [`THIRD-PARTY-NOTICES.md`] is the wording of this. **MIT is placed first** because the text
/// of MIT differs per copyright holder, so choosing it lines the copyright holders up in the
/// list — choosing Apache-2.0 folds the text into one, but in exchange whose work it is
/// disappears from the list.
///
/// `MIT-0` is included because [`THIRD-PARTY-NOTICES.md`] writes "MIT-0 is chosen" about
/// `ppmd-rust` (`CC0-1.0 OR MIT-0`). **If that table and this disagree, the notice document and
/// the notice itself say different things.**
///
/// [`THIRD-PARTY-NOTICES.md`]: ../../THIRD-PARTY-NOTICES.md
pub const PREFERRED_LICENSES: &[&str] = &["MIT", "MIT-0", "Apache-2.0"];

/// The upper limit that guards against the choices exploding combinatorially.
///
/// `AND` is a Cartesian product, so in theory it grows exponentially with the length of the
/// expression. The expressions that exist have at most 4 alternatives
/// (`Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` and the like), so beyond this the
/// expression is the anomaly — failing is better than silently entering a heavy computation.
const MAX_ALTERNATIVES: usize = 64;

/// An element that appears in an SPDX license expression.
#[derive(Debug, PartialEq)]
enum Token {
    Or,
    And,
    /// `<license> WITH <exception>`. The exception side does not change whether it propagates, so
    /// it is discarded in a later stage.
    With,
    Open,
    Close,
    Id(String),
}

/// Splits an SPDX expression into tokens. `/` is the OR of the old notation (`MIT/Apache-2.0`
/// appears 17 times in the tree).
fn tokenize(expression: &str) -> Result<Vec<Token>, String> {
    let mut tokens = Vec::new();
    let mut word = String::new();

    fn flush(word: &mut String, tokens: &mut Vec<Token>) {
        if word.is_empty() {
            return;
        }
        let taken = std::mem::take(word);
        match taken.to_ascii_uppercase().as_str() {
            "OR" => tokens.push(Token::Or),
            "AND" => tokens.push(Token::And),
            "WITH" => tokens.push(Token::With),
            _ => tokens.push(Token::Id(taken)),
        }
    }

    for ch in expression.chars() {
        match ch {
            '(' => {
                flush(&mut word, &mut tokens);
                tokens.push(Token::Open);
            }
            ')' => {
                flush(&mut word, &mut tokens);
                tokens.push(Token::Close);
            }
            '/' => {
                flush(&mut word, &mut tokens);
                tokens.push(Token::Or);
            }
            c if c.is_whitespace() => flush(&mut word, &mut tokens),
            c if c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '+' => word.push(c),
            other => return Err(format!("unreadable character `{other}`")),
        }
    }
    flush(&mut word, &mut tokens);

    // Fold `WITH <exception>`. `GPL-2.0 WITH Classpath-exception-2.0` stays copyleft even with the
    // exception attached, so the exception side is dropped and only the left side is kept (the
    // safe side).
    let mut folded = Vec::with_capacity(tokens.len());
    let mut rest = tokens.into_iter();
    while let Some(token) = rest.next() {
        if token == Token::With {
            match rest.next() {
                Some(Token::Id(_)) => continue,
                _ => return Err("no exception name after `WITH`".to_string()),
            }
        }
        folded.push(token);
    }
    Ok(folded)
}

/// If one SPDX identifier is on the allow list, returns **the spelling in the table**.
///
/// Case is ignored (`Unlicense` and `UNLICENSE` are not made different things). The `+` of the old
/// "or later" notation such as `GPL-2.0+` is dropped for the comparison — if it were not dropped,
/// it would not be in the table, and only the ones with `+` would be listed as unknown. The allow
/// list has no `GPL` family anyway, so the decision does not change.
///
/// What is returned is the spelling in the table because the later stage (the assignment of the
/// texts) matches by identifier. If `mit` and `MIT` became different keys, the text of the same
/// license would split into 2.
fn permissive_spelling(id: &str) -> Option<&'static str> {
    let id = id.strip_suffix('+').unwrap_or(id);
    PERMISSIVE_LICENSES
        .iter()
        .copied()
        .find(|known| known.eq_ignore_ascii_case(id))
}

/// The result of reading an SPDX expression.
pub struct LicenseVerdict {
    /// Among the choices that the allow list alone can satisfy, the one given the highest priority
    /// by [`PREFERRED_LICENSES`]. The spellings are aligned to those of [`PERMISSIVE_LICENSES`].
    /// `None` if there is none.
    pub chosen: Option<Vec<&'static str>>,
    /// Identifiers that appeared in the expression and are not on the allow list. They can be
    /// included even if `chosen` exists (`MIT OR CECILL-2.1` passes because MIT can be chosen,
    /// but the unfamiliar spelling is recorded).
    pub unknown: Vec<String>,
    /// Whether the expression expanded to more than one alternative (any `OR`, even `MIT OR MIT`).
    /// Without a choice, every text the crate ships belongs to what it follows, so the assignment
    /// keeps the files whose name does not tell (rule 2 of [`texts_for`]).
    pub choice_offered: bool,
}

impl LicenseVerdict {
    /// Whether there is at least one choice that the allow list alone can satisfy.
    pub fn permissive(&self) -> bool {
        self.chosen.is_some()
    }
}

/// One choice (a set of identifiers joined by `AND`).
///
/// If even one `None` is mixed in, that choice cannot be satisfied by the allow list alone.
type Alternative = Vec<Option<&'static str>>;

/// Reads an SPDX expression and decides **which choice to follow**.
///
/// `OR` can be chosen, so if one side is permissive no obligation arises (`self_cell`'s
/// `Apache-2.0 OR GPL-2.0-only` is this). `AND` requires following both, so it is not an escape.
/// An expression that cannot be interpreted returns `Err` — **if what could not be read were
/// passed silently, the check would fall to the dangerous side**.
pub fn read_license(expression: &str) -> Result<LicenseVerdict, String> {
    let tokens = tokenize(expression)?;
    let mut position = 0;
    let mut unknown = Vec::new();
    let alternatives = parse_or(&tokens, &mut position, &mut unknown)?;
    if position != tokens.len() {
        return Err(format!("leftover tokens after position {position}"));
    }
    Ok(LicenseVerdict {
        chosen: choose(&alternatives),
        unknown,
        choice_offered: alternatives.len() > 1,
    })
}

/// Among the permissive choices, picks the one given the highest priority by
/// [`PREFERRED_LICENSES`].
///
/// When the priorities tie, it is decided by **the order of appearance in the expression**. If
/// the order wobbled when either would do, merely adding a dependency would swap the texts of
/// unrelated crates.
fn choose(alternatives: &[Alternative]) -> Option<Vec<&'static str>> {
    alternatives
        .iter()
        .enumerate()
        .filter_map(|(index, alternative)| {
            let ids: Option<Vec<&'static str>> = alternative.iter().copied().collect();
            ids.map(|ids| (rank(&ids), index, ids))
        })
        .min_by_key(|(rank, index, _)| (*rank, *index))
        .map(|(_, _, ids)| ids)
}

/// The priority of a choice. The smaller, the higher the priority.
fn rank(ids: &[&'static str]) -> usize {
    ids.iter()
        .filter_map(|id| PREFERRED_LICENSES.iter().position(|p| p == id))
        .min()
        .unwrap_or(PREFERRED_LICENSES.len())
}

fn parse_or(
    tokens: &[Token],
    position: &mut usize,
    unknown: &mut Vec<String>,
) -> Result<Vec<Alternative>, String> {
    let mut value = parse_and(tokens, position, unknown)?;
    while tokens.get(*position) == Some(&Token::Or) {
        *position += 1;
        // Always read the right side too — short-circuiting would fail to record the unknown
        // identifiers on the right side.
        let right = parse_and(tokens, position, unknown)?;
        value.extend(right);
        limit(&value)?;
    }
    Ok(value)
}

fn parse_and(
    tokens: &[Token],
    position: &mut usize,
    unknown: &mut Vec<String>,
) -> Result<Vec<Alternative>, String> {
    let mut value = parse_atom(tokens, position, unknown)?;
    while tokens.get(*position) == Some(&Token::And) {
        *position += 1;
        let right = parse_atom(tokens, position, unknown)?;
        // `AND` is a Cartesian product. `(A OR B) AND C` becomes the 2 alternatives `A AND C` /
        // `B AND C`.
        value = value
            .iter()
            .flat_map(|left| {
                right.iter().map(move |extra| {
                    let mut combined = left.clone();
                    combined.extend(extra.iter().copied());
                    combined
                })
            })
            .collect();
        limit(&value)?;
    }
    Ok(value)
}

fn parse_atom(
    tokens: &[Token],
    position: &mut usize,
    unknown: &mut Vec<String>,
) -> Result<Vec<Alternative>, String> {
    match tokens.get(*position) {
        Some(Token::Open) => {
            *position += 1;
            let value = parse_or(tokens, position, unknown)?;
            if tokens.get(*position) != Some(&Token::Close) {
                return Err("no closing parenthesis".to_string());
            }
            *position += 1;
            Ok(value)
        }
        Some(Token::Id(id)) => {
            let known = permissive_spelling(id);
            if known.is_none() {
                unknown.push(id.clone());
            }
            *position += 1;
            Ok(vec![vec![known]])
        }
        Some(other) => Err(format!("{other:?} is where a license name should be")),
        None => Err("the expression ends midway".to_string()),
    }
}

fn limit(alternatives: &[Alternative]) -> Result<(), String> {
    if alternatives.len() > MAX_ALTERNATIVES {
        return Err(format!(
            "there are {} alternatives (the limit is {MAX_ALTERNATIVES})",
            alternatives.len()
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Enumerating the runtime dependencies
// ---------------------------------------------------------------------------

/// One runtime dependency.
#[derive(Clone)]
pub struct RuntimeCrate {
    pub name: String,
    pub version: String,
    /// The `license` of `Cargo.toml`. One without it is **not let through**
    /// (`tests/publishing_test.rs`).
    pub license: Option<String>,
    /// The `authors` of `Cargo.toml`. For a crate that does not ship a license file, it is the
    /// only clue shown in place of the copyright holder.
    pub authors: Vec<String>,
    pub repository: Option<String>,
    /// The directory that has `Cargo.toml`. The license files are directly under it.
    pub source_dir: PathBuf,
    /// The `source` of `cargo metadata` (`registry+https://github.com/rust-lang/crates.io-index`
    /// for crates.io). The SBOM writes a `pkg:cargo` purl, which names a crates.io crate, so a
    /// crate from anywhere else is refused there (#3209).
    pub source: Option<String>,
    /// The [`bom_ref`]s of the crates this one depends on as a normal dependency, sorted. They
    /// become the `dependencies` of the SBOM (#3209).
    pub dependencies: Vec<String>,
}

/// The runtime dependencies together with the edges from the application itself.
pub struct RuntimeGraph {
    /// The package name and version of the workspace root (the application).
    pub root_name: String,
    pub root_version: String,
    /// The [`bom_ref`]s of the direct normal dependencies of the workspace root, sorted.
    pub root_dependencies: Vec<String>,
    /// Every runtime dependency, sorted by name and version.
    pub crates: Vec<RuntimeCrate>,
}

impl RuntimeGraph {
    fn root_is(&self, name: &str, version: &str) -> bool {
        self.root_name == name && self.root_version == version
    }
}

/// The identifier of a crate inside the SBOM (`<name>@<version>`). It is unique because
/// `cargo metadata` resolves each name and version once (all crates come from crates.io).
pub fn bom_ref(name: &str, version: &str) -> String {
    format!("{name}@{version}")
}

/// Launches `cargo metadata` and returns the runtime dependencies (the reachable set excluding
/// `dev-dependencies` and `build-dependencies`).
///
/// It is [`runtime_graph`] without the edges of the root.
pub fn runtime_dependencies(repo_root: &Path) -> Result<Vec<RuntimeCrate>, String> {
    Ok(runtime_graph(repo_root)?.crates)
}

/// Returns the runtime dependencies with their normal-dependency edges: the graph of
/// `cargo metadata` ([`metadata_graph`]), narrowed to the packages that `cargo tree -e normal`
/// says a build of the application compiles ([`built_packages`], [`keep_built`]).
///
/// # Why `cargo metadata` alone over-counts
///
/// The `resolve` of `cargo metadata` comes from the dependency resolver, which **does not apply
/// the feature resolver of resolver 2**: a feature that only a dev-dependency turns on still shows
/// as a normal edge (`jsonschema` → `hashbrown/allocator-api2`, `mockito` → `hyper/http2` → `h2`),
/// and an optional dependency behind a weak feature can show although nothing turns it on
/// (`ssh-cipher` → `des`). Measured on 2026-11-28, 11 of 447 crates were such, none of them in
/// the executable. Listing them would put crates the release does not contain into the notice and
/// the SBOM (#3209).
///
/// The same holds for the edges: an edge to an optional dependency whose feature is off stays in
/// the `resolve` even when both ends are built (`url` → `serde`; 19 edges measured), so the edges
/// are narrowed to those of `cargo tree` too.
///
/// `cargo tree -e normal` resolves features as a build of the package does (dev units off), so its
/// set is what is actually compiled; `--target all` keeps the target-specific dependencies of
/// every platform, as the walk of `cargo metadata` does. `cargo metadata` stays the source of
/// everything else (license, authors, source directory), because `cargo tree` has no stable
/// machine-readable output.
pub fn runtime_graph(repo_root: &Path) -> Result<RuntimeGraph, String> {
    runtime_graph_for(repo_root, ALL_TARGETS)
}

/// The `--target` of `cargo tree` that keeps the dependencies of every platform.
pub const ALL_TARGETS: &str = "all";

/// [`runtime_graph`] for one build target: [`ALL_TARGETS`], or a target triple such as
/// `x86_64-pc-windows-msvc`.
///
/// # Which target is used where
///
/// The checks run when a dependency is added (`tests/publishing_test.rs`: the license allowlist
/// and the count in `THIRD-PARTY-NOTICES.md`) use [`ALL_TARGETS`], so a copyleft crate cannot slip
/// in through a platform nobody builds today. The notice and the SBOM shipped in a zip use the
/// target that zip's executable was built for (#3209 review): `--target all` also keeps
/// `wasm-bindgen`, `jni`, `core-foundation` and the like, 59 crates on 2026-11-28 that the
/// Windows x64 executable does not contain. For `x86_64-pc-windows-msvc` the set matched the
/// normal dependencies a release build compiled, exactly.
pub fn runtime_graph_for(repo_root: &Path, target: &str) -> Result<RuntimeGraph, String> {
    let graph = metadata_graph(repo_root)?;
    let built = built_tree(repo_root, target)?;
    keep_built(graph, &built)
}

/// The target triple the toolchain builds for by default (the `host:` line of `rustc -vV`). The
/// release build passes no `--target`, so this is the target of its executable.
pub fn host_target() -> Result<String, String> {
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let output = Command::new(&rustc)
        .arg("-vV")
        .output()
        .map_err(|why| format!("cannot launch rustc -vV: {why}"))?;
    if !output.status.success() {
        return Err(format!("rustc -vV failed ({})", output.status));
    }
    host_from_rustc_version(&String::from_utf8_lossy(&output.stdout))
}

/// Reads the `host:` line of `rustc -vV`. Its absence fails: guessing a target would make the
/// notice describe another executable.
fn host_from_rustc_version(output: &str) -> Result<String, String> {
    let host = output
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .map(str::trim)
        .ok_or("rustc -vV printed no `host:` line")?;
    if !is_target_spelling(host) {
        return Err(format!("cannot read the host target `{host}` of rustc -vV"));
    }
    Ok(host.to_string())
}

/// Whether `target` reads as a target triple (letters, digits, `_`, `-`, `.`) or [`ALL_TARGETS`].
fn is_target_spelling(target: &str) -> bool {
    !target.is_empty()
        && !target.starts_with('-')
        && target
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// What `cargo tree -e normal --target all` says a build compiles.
#[derive(Debug, Default)]
struct BuiltTree {
    /// `(name, version)` of every package, the workspace root included.
    packages: HashSet<(String, String)>,
    /// `(from, to)` as [`bom_ref`]s, for every normal-dependency edge.
    edges: HashSet<(String, String)>,
}

/// Launches `cargo tree -e normal --target <target>` and reads the packages and edges it prints.
fn built_tree(repo_root: &Path, target: &str) -> Result<BuiltTree, String> {
    if !is_target_spelling(target) {
        return Err(format!("`{target}` is not a target triple"));
    }
    let cargo = option_env!("CARGO").unwrap_or("cargo");
    let output = Command::new(cargo)
        .args([
            "tree", "--edges", "normal", "--target", target, "--prefix", "depth", "--format",
            "{p}", "--locked",
        ])
        .current_dir(repo_root)
        .output()
        .map_err(|why| format!("cannot launch cargo tree: {why}"))?;
    if !output.status.success() {
        return Err(format!(
            "cargo tree failed ({}):\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    parse_cargo_tree(&String::from_utf8_lossy(&output.stdout))
}

/// Reads the output of `cargo tree --prefix depth --format {p}`: per line the depth, then
/// `<name> v<version>`, optionally followed by `(<path or url>)`, `(proc-macro)` and `(*)` (a
/// package already expanded above). The parent of a line is the nearest line above it one level
/// shallower; that pair is an edge.
///
/// **A line of any other shape fails the generation.** The text form of `cargo tree` is not a
/// stable interface, and silently skipping a line it no longer reads would drop a crate from the
/// notice — the direction that breaks the license obligation.
fn parse_cargo_tree(output: &str) -> Result<BuiltTree, String> {
    let mut built = BuiltTree::default();
    // The bom-ref of the latest line at each depth.
    let mut path: Vec<String> = Vec::new();
    for line in output.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let unreadable = || format!("cannot read a line of cargo tree: `{line}`");
        let digits = line.chars().take_while(char::is_ascii_digit).count();
        let depth: usize = line[..digits].parse().map_err(|_| unreadable())?;
        if depth > path.len() || (depth == 0 && !path.is_empty()) {
            return Err(unreadable());
        }
        let line_body = &line[digits..];
        let (name, rest) = line_body.split_once(' ').ok_or_else(unreadable)?;
        let (version, notes) = rest.split_once(' ').unwrap_or((rest, ""));
        let version = version.strip_prefix('v').ok_or_else(unreadable)?;
        let name_ok = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        let version_ok = version.starts_with(|c: char| c.is_ascii_digit())
            && version
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
        if !name_ok || !version_ok {
            return Err(unreadable());
        }
        // The fixed markers come last; what remains is at most one source note, read to the end
        // of the line so that a path with `)` in it (`C:\work (x86)\…`) still reads.
        let mut notes = notes.trim();
        loop {
            if let Some(rest) = notes.strip_suffix("(*)") {
                notes = rest.trim_end();
            } else if let Some(rest) = notes.strip_suffix("(proc-macro)") {
                notes = rest.trim_end();
            } else {
                break;
            }
        }
        if !notes.is_empty() && !(notes.starts_with('(') && notes.ends_with(')')) {
            return Err(unreadable());
        }

        let reference = bom_ref(name, version);
        path.truncate(depth);
        if let Some(parent) = path.last() {
            built.edges.insert((parent.clone(), reference.clone()));
        }
        path.push(reference);
        built
            .packages
            .insert((name.to_string(), version.to_string()));
    }
    if built.packages.is_empty() {
        return Err("cargo tree printed no package".to_string());
    }
    Ok(built)
}

/// Drops from `graph` the crates that a build does not compile, and every edge that a build does
/// not have (to a dropped crate, or to an optional dependency whose feature is off).
///
/// It fails when `built` has a crate or an edge the graph does not: the walk of `cargo metadata` is
/// meant to be the wider of the two, so something only `cargo tree` sees means the two disagree in
/// the direction that would leave a compiled crate without its notice (or the SBOM without an
/// edge the executable has).
fn keep_built(graph: RuntimeGraph, built: &BuiltTree) -> Result<RuntimeGraph, String> {
    let listed: HashSet<(&str, &str)> = graph
        .crates
        .iter()
        .map(|c| (c.name.as_str(), c.version.as_str()))
        .collect();
    let mut missing: Vec<String> = built
        .packages
        .iter()
        .filter(|(name, version)| {
            !listed.contains(&(name.as_str(), version.as_str())) && !graph.root_is(name, version)
        })
        .map(|(name, version)| format!("{name} {version}"))
        .collect();
    if !missing.is_empty() {
        missing.sort();
        return Err(format!(
            "cargo tree compiles crates that cargo metadata does not list as runtime dependencies: {}",
            missing.join(", ")
        ));
    }

    let root_ref = bom_ref(&graph.root_name, &graph.root_version);
    let mut metadata_edges: HashSet<(&str, &str)> = graph
        .root_dependencies
        .iter()
        .map(|to| (root_ref.as_str(), to.as_str()))
        .collect();
    let crate_refs: Vec<String> = graph
        .crates
        .iter()
        .map(|c| bom_ref(&c.name, &c.version))
        .collect();
    for (from, package) in crate_refs.iter().zip(&graph.crates) {
        metadata_edges.extend(
            package
                .dependencies
                .iter()
                .map(|to| (from.as_str(), to.as_str())),
        );
    }
    let mut unknown_edges: Vec<String> = built
        .edges
        .iter()
        .filter(|(from, to)| !metadata_edges.contains(&(from.as_str(), to.as_str())))
        .map(|(from, to)| format!("{from} -> {to}"))
        .collect();
    if !unknown_edges.is_empty() {
        unknown_edges.sort();
        return Err(format!(
            "cargo tree has edges that cargo metadata does not: {}",
            unknown_edges.join(", ")
        ));
    }

    let has_edge = |from: &str, to: &str| built.edges.contains(&(from.to_string(), to.to_string()));
    let crates = graph
        .crates
        .into_iter()
        .filter(|c| {
            built
                .packages
                .contains(&(c.name.clone(), c.version.clone()))
        })
        .map(|mut c| {
            let from = bom_ref(&c.name, &c.version);
            c.dependencies.retain(|to| has_edge(&from, to));
            c
        })
        .collect();
    let mut root_dependencies = graph.root_dependencies;
    root_dependencies.retain(|to| has_edge(&root_ref, to));
    Ok(RuntimeGraph {
        root_name: graph.root_name,
        root_version: graph.root_version,
        root_dependencies,
        crates,
    })
}

/// Launches `cargo metadata` and returns the runtime dependencies with their normal-dependency
/// edges, as the dependency resolver reports them (a superset of what is built; see
/// [`runtime_graph`]).
///
/// # Why `Cargo.lock` is not read directly
///
/// `Cargo.lock` **does not contain the kind of the dependency**. Counting with dev / build mixed
/// in would turn red over the license of a crate that does not go into the distribution (such as
/// `mockito`). Only `resolve.nodes[].deps[].dep_kinds` of `cargo metadata` has the kind. If even
/// one entry has a `kind` of `null`, it is a normal dependency — a target-specific normal
/// dependency also falls in here.
///
/// It is a nested `cargo` launch, but `cargo metadata` involves no build and does not contend for
/// the lock (measured 265ms). `--locked` is attached so that this call does not rewrite
/// `Cargo.lock`.
fn metadata_graph(repo_root: &Path) -> Result<RuntimeGraph, String> {
    // `CARGO` is set only when cargo compiled this crate. The generator is always built through
    // cargo, so in practice it is always set, but it works with the cargo on the PATH even if it
    // is not.
    let cargo = option_env!("CARGO").unwrap_or("cargo");
    let output = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--locked"])
        .current_dir(repo_root)
        .output()
        .map_err(|why| format!("cannot launch cargo metadata: {why}"))?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata failed ({}):\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|why| format!("cannot interpret the output of cargo metadata: {why}"))?;

    let packages: HashMap<&str, &serde_json::Value> = metadata["packages"]
        .as_array()
        .ok_or("packages is not an array")?
        .iter()
        .map(|package| (package["id"].as_str().unwrap_or_default(), package))
        .collect();
    let nodes: HashMap<&str, &serde_json::Value> = metadata["resolve"]["nodes"]
        .as_array()
        .ok_or("resolve.nodes is not an array")?
        .iter()
        .map(|node| (node["id"].as_str().unwrap_or_default(), node))
        .collect();
    let root = metadata["resolve"]["root"]
        .as_str()
        .ok_or("resolve.root is missing (cannot get the workspace root)")?;

    let ref_of = |id: &str| -> Result<String, String> {
        let package = packages
            .get(id)
            .ok_or_else(|| format!("{id} is in resolve but not in packages"))?;
        Ok(bom_ref(
            package["name"].as_str().unwrap_or(id),
            package["version"].as_str().unwrap_or_default(),
        ))
    };

    // The normal-dependency edges of every reached node, keyed by its id. The walk and the edges
    // come from the same `dep_kinds` test, so an edge never points outside the reached set.
    let mut edges: HashMap<&str, Vec<String>> = HashMap::new();
    let mut stack = vec![root];
    while let Some(current) = stack.pop() {
        if edges.contains_key(current) {
            continue;
        }
        let node = nodes
            .get(current)
            .ok_or("there is an id not in resolve.nodes")?;
        let mut targets = Vec::new();
        for dep in node["deps"].as_array().ok_or("deps is not an array")? {
            let normal = dep["dep_kinds"]
                .as_array()
                .ok_or("dep_kinds is not an array")?
                .iter()
                .any(|kind| kind["kind"].is_null());
            if normal {
                let pkg = dep["pkg"].as_str().ok_or("pkg is missing")?;
                targets.push(ref_of(pkg)?);
                stack.push(pkg);
            }
        }
        targets.sort();
        targets.dedup();
        edges.insert(current, targets);
    }
    let root_dependencies = edges.remove(root).unwrap_or_default();
    let root_package = packages
        .get(root)
        .ok_or("the workspace root is not in packages")?;
    let root_name = root_package["name"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let root_version = root_package["version"]
        .as_str()
        .unwrap_or_default()
        .to_string();

    let mut crates: Vec<RuntimeCrate> = edges
        .into_iter()
        .map(|(id, dependencies)| {
            let package = packages[id];
            RuntimeCrate {
                name: package["name"].as_str().unwrap_or(id).to_string(),
                version: package["version"].as_str().unwrap_or_default().to_string(),
                license: package["license"].as_str().map(str::to_string),
                authors: package["authors"]
                    .as_array()
                    .map(|authors| {
                        authors
                            .iter()
                            .filter_map(|a| a.as_str())
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
                repository: package["repository"].as_str().map(str::to_string),
                source_dir: PathBuf::from(package["manifest_path"].as_str().unwrap_or_default())
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default(),
                source: package["source"].as_str().map(str::to_string),
                dependencies,
            }
        })
        .collect();
    crates.sort_by(|a, b| (&a.name, &a.version).cmp(&(&b.name, &b.version)));
    Ok(RuntimeGraph {
        root_name,
        root_version,
        root_dependencies,
        crates,
    })
}

// ---------------------------------------------------------------------------
// Assigning the license texts
// ---------------------------------------------------------------------------

/// The names of the files where the license text is placed (looked at ignoring case and
/// separators).
const LICENSE_FILE_PREFIXES: &[&str] = &["LICENCE", "LICENSE", "COPYING", "NOTICE", "UNLICENSE"];

/// The license identifiers that can be read from file names. **Longer spellings are placed
/// first.**
///
/// Unless `MIT0` is placed before `MIT` and `0BSD` / `BSD3` before `BSD`, the shorter one matches
/// first and is counted as a different license. Names not listed here (`LICENSE` /
/// `LICENSE-WHATWG` and the like) are treated as "the name does not tell which license the text is
/// of", and are included rather than thrown away.
///
/// The copyleft spellings (`GPL` / `LGPL`) are held so as **not to drop them into the "files
/// whose name does not tell"**. `self_cell` ships `LICENSE-APACHE` and `LICENSE-GPLv2`, and now
/// the former matches the choice, so the latter is not used. But if `LICENSE-APACHE` is renamed
/// to `LICENSE` in the future, no file matches the chosen Apache-2.0, and [`texts_for`] turns to
/// the side that includes all the "files whose name does not tell" — if the full text of the GPL
/// gets mixed in there, it becomes unreadable what the distribution follows.
///
/// Whether this line is effective is measured directly by `license_ids_are_read_from_file_names`
/// in `tests/third_party_licenses_test.rs` (in the current tree,
/// `no_copyleft_text_reaches_the_output` stays green even if it is deleted).
const FILE_NAME_LICENSES: &[(&str, &str)] = &[
    ("APACHE", "Apache-2.0"),
    ("MIT0", "MIT-0"),
    ("MIT", "MIT"),
    ("LGPL", "LGPL"),
    ("GPL", "GPL"),
    ("ISC", "ISC"),
    ("ZLIB", "Zlib"),
    ("UNICODE", "Unicode-3.0"),
    ("MPL", "MPL-2.0"),
    ("MOZILLA", "MPL-2.0"),
    ("0BSD", "0BSD"),
    // The numbered BSD spellings must be read as the exact identifier, or a crate that ships
    // `LICENSE.BSD-3-Clause` for a chosen `BSD-3-Clause` never matches by name (#3125: zstd-sys
    // ships `LICENSE.BSD-3-Clause` / `LICENSE.BSD-2-Clause`, and both were dropped as the generic
    // `BSD`). The squashed stem of `BSD-3-Clause` is `BSD3CLAUSE`, so the prefix is enough.
    ("BSD3", "BSD-3-Clause"),
    ("BSD2", "BSD-2-Clause"),
    ("BSD1", "BSD-1-Clause"),
    // The bare `BSD` (`zerocopy`'s `LICENSE-BSD`) does not say which clause count it is, so it
    // stays a label no chosen identifier equals — it is still kept out of the "files whose name
    // does not tell", which would otherwise ship it next to the chosen MIT.
    ("BSD", "BSD"),
    ("CC0", "CC0-1.0"),
    // `Unlicense` is not needed here. The file name is `UNLICENSE` itself, and the remainder is
    // empty after the "erase the prefix and then search" below, so this table does not match it —
    // listing something that does not match silently increases the lines that are supposed to be
    // effective. A crate that chose `Unlicense` picks up the text as a "file whose name does not
    // tell".
    ("BSL", "BSL-1.0"),
    ("BOOST", "BSL-1.0"),
    ("BZIP2", "bzip2-1.0.6"),
    ("CDLA", "CDLA-Permissive-2.0"),
];

/// The SPDX canonical texts held for crates that ship no license file at all.
///
/// **If an identifier not here becomes necessary, the generation fails.** Stopping the release
/// and adding the canonical text is better than silently distributing without the text.
const SPDX_TEXTS: &[(&str, &str)] = &[
    ("MIT", include_str!("../packaging/spdx/MIT.txt")),
    (
        "Apache-2.0",
        include_str!("../packaging/spdx/Apache-2.0.txt"),
    ),
];

/// The replacement target in the `MIT` of [`SPDX_TEXTS`]. This is replaced with the copyright
/// holder.
const MIT_COPYRIGHT_PLACEHOLDER: &str = "Copyright (c) [year] [fullname]";

/// One license text.
#[derive(Clone, PartialEq, Eq)]
pub struct LicenseText {
    /// The origin (a file name, or an SPDX identifier).
    pub label: String,
    pub body: String,
    /// Whether it is not a text the crate shipped but one filled in with [`SPDX_TEXTS`].
    pub synthesized: bool,
}

/// The notice for one crate.
pub struct CrateNotice {
    pub package: RuntimeCrate,
    /// Among the declared SPDX expression, the identifiers actually followed.
    pub chosen: Vec<&'static str>,
    pub texts: Vec<LicenseText>,
}

impl CrateNotice {
    /// Whether the crate did not ship the text and it was filled in with the SPDX canonical text.
    pub fn synthesized(&self) -> bool {
        self.texts.iter().any(|text| text.synthesized)
    }
}

/// Whether the file name is that of a license text.
fn is_license_file_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    LICENSE_FILE_PREFIXES
        .iter()
        .any(|prefix| upper.starts_with(prefix))
}

/// The license identifier that can be read from a file name. `None` if it cannot be read.
pub fn license_id_from_file_name(name: &str) -> Option<&'static str> {
    let squashed: String = name
        .to_ascii_uppercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    // Erase the prefix itself (`LICENSE` / `COPYING`) before searching. If it were not erased,
    // adding a spelling that could match a subsequence such as the `IS` of `LICENSE` would
    // silently fall to a wrong decision.
    let stem = LICENSE_FILE_PREFIXES
        .iter()
        .find(|prefix| squashed.starts_with(*prefix))
        .map(|prefix| &squashed[prefix.len()..])
        .unwrap_or(&squashed);
    FILE_NAME_LICENSES
        .iter()
        .find(|(needle, _)| stem.contains(needle))
        .map(|(_, id)| *id)
}

/// Collects the license files placed in the crate's source, in name order.
///
/// A directory such as `LICENSES/` is descended into by only one level (`crc-catalog` places
/// `LICENSES/MIT.txt` in the REUSE way).
fn license_files(source_dir: &Path) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(source_dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !is_license_file_name(&name) {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            if let Ok(inner) = fs::read_dir(&path) {
                for child in inner.flatten() {
                    if child.path().is_file() {
                        let child_name = child.file_name().to_string_lossy().to_string();
                        found.push((format!("{name}/{child_name}"), child.path()));
                    }
                }
            }
        } else {
            found.push((name, path));
        }
    }
    found.sort();
    found
}

/// Decides the texts for one crate.
///
/// # Assignment rules
///
/// 1. If there is a file whose **name matches** a chosen identifier, use it.
/// 2. If even one identifier whose name does not match remains, **or the expression offered no
///    choice**, add all the files **whose name does not tell which license they are** (`LICENSE` /
///    `LICENSE-WHATWG` and the like). `ring`'s `LICENSE` / `LICENSE-BoringSSL` /
///    `LICENSE-other-bits` are this, and all 3 are needed.
/// 3. If there are no files whose name does not tell either, fill in with [`SPDX_TEXTS`] (25
///    crates fall under this).
///
/// **The decision is made by "whether an identifier remains".** If it were cut by "whether even
/// one text was obtained", the rest would silently drop when only one side of an `AND` matched by
/// name — for `encoding_rs` (`(Apache-2.0 OR MIT) AND BSD-3-Clause`), `LICENSE-WHATWG` (the text
/// of BSD-3-Clause) had vanished as soon as `LICENSE-MIT` matched.
///
/// **The files of identifiers that were not chosen are dropped.** Distributing `self_cell`'s
/// `LICENSE-GPLv2` would make the decision that Apache-2.0 was chosen unreadable.
///
/// # Why "no choice" keeps the unnamed files (#3125)
///
/// When a choice was made, the unnamed files are dropped once every chosen identifier is covered
/// by name, because there they are pointers (`aho-corasick`'s `COPYING`: "dual-licensed under the
/// Unlicense and MIT") or the text of what was not chosen (`UNLICENSE`). Without a choice there is
/// nothing that was not chosen, and an unnamed file is a notice the crate is bound by — `zstd-sys`
/// (`BSD-3-Clause AND BSD-2-Clause`) ships its author's notice as `LICENSE` and the vendored zstd's
/// as `LICENSE.BSD-3-Clause` / `LICENSE.BSD-2-Clause`. Dropping `LICENSE` once both identifiers
/// matched by name would trade the author's copyright for Meta's. The files whose **name** says an
/// identifier that was not chosen are still dropped either way.
fn texts_for(
    package: &RuntimeCrate,
    chosen: &[&'static str],
    choice_offered: bool,
) -> Result<Vec<LicenseText>, String> {
    let files = license_files(&package.source_dir);
    let mut texts = Vec::new();
    let mut uncovered: Vec<&'static str> = Vec::new();

    for id in chosen {
        let mut matched = false;
        for (name, path) in &files {
            if license_id_from_file_name(name) == Some(*id) {
                texts.push(LicenseText {
                    label: name.clone(),
                    body: read_text(path)?,
                    synthesized: false,
                });
                matched = true;
            }
        }
        if !matched {
            uncovered.push(id);
        }
    }

    if !uncovered.is_empty() || !choice_offered {
        let unlabeled: Vec<&(String, PathBuf)> = files
            .iter()
            .filter(|(name, _)| license_id_from_file_name(name).is_none())
            .collect();
        if unlabeled.is_empty() {
            for id in &uncovered {
                let text = SPDX_TEXTS
                    .iter()
                    .find(|(known, _)| known == id)
                    .map(|(_, text)| *text)
                    .ok_or_else(|| {
                        format!(
                            "{} {} does not ship the text of `{id}` and there is no SPDX canonical \
                             text for it. Add `packaging/spdx/{id}.txt` and register it in \
                             SPDX_TEXTS",
                            package.name, package.version
                        )
                    })?;
                texts.push(LicenseText {
                    label: (*id).to_string(),
                    body: fill_copyright(id, text, package)?,
                    synthesized: true,
                });
            }
        } else {
            for (name, path) in unlabeled {
                texts.push(LicenseText {
                    label: name.clone(),
                    body: read_text(path)?,
                    synthesized: false,
                });
            }
        }
    }

    if texts.is_empty() {
        return Err(format!(
            "no text was decided for {} {} (chosen: {})",
            package.name,
            package.version,
            chosen.join(" AND ")
        ));
    }
    Ok(texts)
}

/// Fills the copyright notice placeholder in the SPDX canonical text with the crate's `authors`.
///
/// It returns after checking that it was filled — if the spelling of the placeholder changed, a
/// text with `[year] [fullname]` left as it is would be distributed.
fn fill_copyright(id: &str, text: &str, package: &RuntimeCrate) -> Result<String, String> {
    if id != "MIT" {
        return Ok(text.to_string());
    }
    if !text.contains(MIT_COPYRIGHT_PLACEHOLDER) {
        return Err(format!(
            "packaging/spdx/MIT.txt does not contain `{MIT_COPYRIGHT_PLACEHOLDER}`. \
             The copyright notice cannot be filled in"
        ));
    }
    // The place it is inserted into is an English permission clause, so the filling side is also
    // made English. There are 5 crates that do not even have `authors`, and there it is written
    // as it is that "the copyright holder is unknown" — if distributed with a blank, it cannot be
    // read whether there is no copyright notice or it was forgotten to be filled in.
    let holder = if package.authors.is_empty() {
        format!(
            "the authors of {} (the crate declares no copyright holder)",
            package.name
        )
    } else {
        package.authors.join(", ")
    };
    Ok(text.replace(
        MIT_COPYRIGHT_PLACEHOLDER,
        &format!("Copyright (c) {holder}"),
    ))
}

fn read_text(path: &Path) -> Result<String, String> {
    let raw = fs::read(path).map_err(|why| format!("cannot read {}: {why}", path.display()))?;
    // License texts are basically ASCII, but the name of a copyright holder may contain non-ASCII.
    // Replacing the unreadable bytes and including the text is more correct as a notice than
    // stopping at them.
    Ok(String::from_utf8_lossy(&raw).replace("\r\n", "\n"))
}

/// The notices for all the runtime dependencies, with the edges of the application itself.
///
/// The license notice and the SBOM are both built from one of these, so the two can never list
/// different crates (#3209).
pub struct Collection {
    /// The [`bom_ref`]s of the direct normal dependencies of the application.
    pub root_dependencies: Vec<String>,
    pub notices: Vec<CrateNotice>,
}

/// Builds the notices for all the runtime dependencies.
pub fn collect(repo_root: &Path) -> Result<Vec<CrateNotice>, String> {
    Ok(collect_graph(repo_root)?.notices)
}

/// Builds the notices for all the runtime dependencies of every platform, keeping the dependency
/// edges.
pub fn collect_graph(repo_root: &Path) -> Result<Collection, String> {
    collect_graph_for(repo_root, ALL_TARGETS)
}

/// Builds the notices for the runtime dependencies of one build target (see
/// [`runtime_graph_for`]), keeping the dependency edges. The generator uses the target of the
/// executable it describes.
pub fn collect_graph_for(repo_root: &Path, target: &str) -> Result<Collection, String> {
    let graph = runtime_graph_for(repo_root, target)?;
    let mut notices = Vec::new();
    for package in graph.crates {
        let expression = package.license.clone().ok_or_else(|| {
            format!(
                "{} {} does not declare `license`. Check the bundled files by eye",
                package.name, package.version
            )
        })?;
        let verdict = read_license(&expression).map_err(|why| {
            format!(
                "cannot interpret the license expression of {} {} ({expression}): {why}",
                package.name, package.version
            )
        })?;
        let chosen = verdict.chosen.ok_or_else(|| {
            format!(
                "{} {} :: {expression} has no permissive alternative (#1837)",
                package.name, package.version
            )
        })?;
        let texts = texts_for(&package, &chosen, verdict.choice_offered)?;
        notices.push(CrateNotice {
            package,
            chosen,
            texts,
        });
    }
    Ok(Collection {
        root_dependencies: graph.root_dependencies,
        notices,
    })
}

// ---------------------------------------------------------------------------
// Output
// ---------------------------------------------------------------------------

/// The fence that surrounds a text. It is 4 backticks so that it does not break even if ```
/// appears in a license text.
const FENCE: &str = "````";

/// Builds the notices into Markdown.
///
/// Texts with **the same content are folded into one**. 263 crates ship the same 11 KB text for
/// Apache-2.0, so without folding the output reaches 4 MB.
pub fn render(notices: &[CrateNotice], product: &str, version: &str) -> Result<String, String> {
    // Text -> the crates that use it. To keep the insertion order, the key is the serial number of
    // the text. The lookup finds the text itself by hash — scanning linearly would be a full-text
    // comparison of 437 crates x 239 kinds, which grows quadratically as the input increases.
    let mut order: BTreeMap<usize, (LicenseText, BTreeSet<String>)> = BTreeMap::new();
    let mut index_of: HashMap<String, usize> = HashMap::new();

    let mut assign = |text: &LicenseText, who: &str| -> usize {
        let next = index_of.len() + 1;
        let index = *index_of.entry(text.body.clone()).or_insert(next);
        if index == next {
            order.insert(index, (text.clone(), BTreeSet::new()));
        }
        order
            .get_mut(&index)
            .expect("the item just inserted is missing")
            .1
            .insert(who.to_string());
        index
    };

    let mut rows = String::new();
    let mut synthesized_rows = String::new();
    let mut synthesized_count = 0usize;
    for notice in notices {
        let who = format!("{} {}", notice.package.name, notice.package.version);
        let mut links = Vec::new();
        for text in &notice.texts {
            let index = assign(text, &who);
            links.push(format!("[{index}](#text-{index})"));
        }
        writeln!(
            rows,
            "| `{}` | {} | {} | {} | {} |",
            notice.package.name,
            notice.package.version,
            escape_cell(notice.package.license.as_deref().unwrap_or("")),
            escape_cell(&notice.chosen.join(" AND ")),
            links.join(" / ")
        )
        .map_err(|why| why.to_string())?;

        if notice.synthesized() {
            synthesized_count += 1;
            writeln!(
                synthesized_rows,
                "| `{}` | {} | {} | {} |",
                notice.package.name,
                notice.package.version,
                escape_cell(&notice.chosen.join(" AND ")),
                escape_cell(&notice.package.authors.join(", "))
            )
            .map_err(|why| why.to_string())?;
        }
    }

    let mut out = String::new();
    writeln!(out, "# {product} {version} Third-Party Licenses").map_err(|why| why.to_string())?;
    writeln!(out).map_err(|why| why.to_string())?;
    writeln!(
        out,
        "The {product} executable contains the following {} third-party crates. Their copyright\n\
         notices and license terms are reproduced below. This document is generated from the\n\
         runtime dependencies that a build of this executable compiles (`cargo metadata`,\n\
         narrowed by `cargo tree` to the build target).",
        notices.len()
    )
    .map_err(|why| why.to_string())?;
    writeln!(out).map_err(|why| why.to_string())?;
    writeln!(
        out,
        "Components with terms of their own (UnRAR) and those whose full text must be reproduced\n\
         are covered in `THIRD-PARTY-NOTICES.md`. Where a crate offers a choice of licenses\n\
         (`OR`), MIT or Apache-2.0 is chosen."
    )
    .map_err(|why| why.to_string())?;
    writeln!(out).map_err(|why| why.to_string())?;

    writeln!(out, "## Crates that do not ship a license text").map_err(|why| why.to_string())?;
    writeln!(out).map_err(|why| why.to_string())?;
    if synthesized_count == 0 {
        writeln!(out, "None.").map_err(|why| why.to_string())?;
    } else {
        writeln!(
            out,
            "The following {synthesized_count} crates do not include a license file in their\n\
             published source. The canonical text of the declared SPDX identifier is reproduced,\n\
             and the copyright holders are taken from `authors` in `Cargo.toml`."
        )
        .map_err(|why| why.to_string())?;
        writeln!(out).map_err(|why| why.to_string())?;
        writeln!(out, "| Crate | Version | Applied | authors |").map_err(|why| why.to_string())?;
        writeln!(out, "| --- | --- | --- | --- |").map_err(|why| why.to_string())?;
        out.push_str(&synthesized_rows);
    }
    writeln!(out).map_err(|why| why.to_string())?;

    writeln!(out, "## Crates").map_err(|why| why.to_string())?;
    writeln!(out).map_err(|why| why.to_string())?;
    writeln!(out, "| Crate | Version | Declared | Applied | Text |")
        .map_err(|why| why.to_string())?;
    writeln!(out, "| --- | --- | --- | --- | --- |").map_err(|why| why.to_string())?;
    out.push_str(&rows);
    writeln!(out).map_err(|why| why.to_string())?;

    writeln!(out, "## License texts").map_err(|why| why.to_string())?;
    writeln!(out).map_err(|why| why.to_string())?;
    for (index, (text, users)) in &order {
        writeln!(out, "### Text {index}").map_err(|why| why.to_string())?;
        writeln!(out).map_err(|why| why.to_string())?;
        writeln!(
            out,
            "Source: {}{}",
            text.label,
            if text.synthesized {
                " (canonical SPDX text)"
            } else {
                ""
            }
        )
        .map_err(|why| why.to_string())?;
        writeln!(out).map_err(|why| why.to_string())?;
        writeln!(
            out,
            "Used by: {}",
            users
                .iter()
                .map(|who| format!("`{who}`"))
                .collect::<Vec<_>>()
                .join(" / ")
        )
        .map_err(|why| why.to_string())?;
        writeln!(out).map_err(|why| why.to_string())?;
        if text.body.contains(FENCE) {
            return Err(format!(
                "text {index} ({}) contains ````. The fence cannot be closed",
                text.label
            ));
        }
        writeln!(out, "{FENCE}text").map_err(|why| why.to_string())?;
        writeln!(out, "{}", text.body.trim_end()).map_err(|why| why.to_string())?;
        writeln!(out, "{FENCE}").map_err(|why| why.to_string())?;
        writeln!(out).map_err(|why| why.to_string())?;
    }

    Ok(out)
}

/// A string to put into a table cell. A `|` in it splits the column.
fn escape_cell(value: &str) -> String {
    value.replace('|', "\\|")
}

// ---------------------------------------------------------------------------
// SBOM (CycloneDX, #3209)
// ---------------------------------------------------------------------------

/// The CycloneDX version the SBOM declares. `tests/third_party_licenses_test.rs` validates the
/// output against the official schema of this version (`tests/fixtures/cyclonedx/`), so raising it
/// means replacing those schema files as well.
pub const CYCLONEDX_SPEC_VERSION: &str = "1.6";

/// The `source` spellings of crates.io in `cargo metadata` (the git index and the sparse index).
/// A `pkg:cargo` purl names a crate on crates.io; for a crate from anywhere else it would point
/// at a different crate of the same name, so such a crate is refused instead.
const CRATES_IO_SOURCES: &[&str] = &[
    "registry+https://github.com/rust-lang/crates.io-index",
    "sparse+https://index.crates.io/",
];

/// What the SBOM says about the application itself and about how the SBOM was made.
pub struct SbomMetadata<'a> {
    /// The product name shown to users (`NextFiler`).
    pub product: &'a str,
    pub version: &'a str,
    /// The SPDX expression of the application's own license (`license` of `Cargo.toml`).
    pub license: &'a str,
    pub repository: Option<&'a str>,
    /// The tool that wrote the SBOM (`gen_third_party_licenses`) and its version.
    pub tool: &'a str,
    pub tool_version: &'a str,
    /// The generation time, RFC 3339 in UTC. Taken as an argument so tests can fix it.
    pub timestamp: &'a str,
    /// `urn:uuid:<version 4 UUID>`. Taken as an argument so tests can fix it.
    pub serial_number: &'a str,
}

/// Rewrites a declared license expression into SPDX syntax. Cargo still accepts the old `/` for
/// OR (`MIT/Apache-2.0`, 17 crates in the tree), but a CycloneDX `expression` must be SPDX.
/// [`tokenize`] reads `/` as OR as well, so the meaning does not change.
pub fn spdx_expression(declared: &str) -> String {
    declared
        .replace('/', " OR ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Percent-encodes one purl segment (everything except the unreserved characters of RFC 3986).
/// Crate names never need it, but a version with build metadata (`1.0.0+abc`) does.
fn purl_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// A fresh `serialNumber`: `urn:uuid:` and a random version 4 UUID (RFC 9562), in the lowercase
/// form the CycloneDX schema's pattern requires.
pub fn new_serial_number() -> String {
    let mut bytes: [u8; 16] = rand::random();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// The CycloneDX `licenses` of one declared expression.
fn sbom_licenses(expression: &str) -> serde_json::Value {
    serde_json::json!([{
        "expression": spdx_expression(expression),
        "acknowledgement": "declared",
    }])
}

/// Builds the SBOM (CycloneDX JSON) from the same collection as the license notice.
///
/// Every crate is a `library` component with its `pkg:cargo` purl and its **declared** license
/// expression (not the alternative chosen for the notice). The application is
/// `metadata.component`, and `dependencies` holds the normal-dependency edges of every component.
pub fn render_cyclonedx(collection: &Collection, meta: &SbomMetadata) -> Result<String, String> {
    let root_ref = bom_ref(meta.product, meta.version);

    let mut refs = HashSet::new();
    refs.insert(root_ref.clone());
    let mut components = Vec::with_capacity(collection.notices.len());
    let mut dependencies = vec![serde_json::json!({
        "ref": root_ref,
        "dependsOn": collection.root_dependencies,
    })];
    for notice in &collection.notices {
        let package = &notice.package;
        let source = package.source.as_deref().unwrap_or("(none)");
        if !CRATES_IO_SOURCES.contains(&source) {
            return Err(format!(
                "{} {} does not come from crates.io (source: {source}); a pkg:cargo purl would \
                 name a different crate",
                package.name, package.version
            ));
        }
        let reference = bom_ref(&package.name, &package.version);
        if !refs.insert(reference.clone()) {
            return Err(format!("the bom-ref {reference} appears twice"));
        }
        let expression = package.license.as_deref().ok_or_else(|| {
            format!(
                "{} {} does not declare `license`",
                package.name, package.version
            )
        })?;

        let mut component = serde_json::json!({
            "type": "library",
            "bom-ref": reference,
            "name": package.name,
            "version": package.version,
            "purl": format!(
                "pkg:cargo/{}@{}",
                purl_segment(&package.name),
                purl_segment(&package.version)
            ),
            "licenses": sbom_licenses(expression),
        });
        if let Some(repository) = &package.repository {
            component["externalReferences"] = serde_json::json!([{
                "type": "vcs",
                "url": repository,
            }]);
        }
        components.push(component);
        dependencies.push(serde_json::json!({
            "ref": reference,
            "dependsOn": package.dependencies,
        }));
    }

    let mut root = serde_json::json!({
        "type": "application",
        "bom-ref": root_ref,
        "name": meta.product,
        "version": meta.version,
        "licenses": sbom_licenses(meta.license),
    });
    if let Some(repository) = meta.repository {
        root["externalReferences"] = serde_json::json!([{
            "type": "vcs",
            "url": repository,
        }]);
    }

    let bom = serde_json::json!({
        "$schema": format!("http://cyclonedx.org/schema/bom-{CYCLONEDX_SPEC_VERSION}.schema.json"),
        "bomFormat": "CycloneDX",
        "specVersion": CYCLONEDX_SPEC_VERSION,
        "serialNumber": meta.serial_number,
        "version": 1,
        "metadata": {
            "timestamp": meta.timestamp,
            "tools": {
                "components": [{
                    "type": "application",
                    "name": meta.tool,
                    "version": meta.tool_version,
                }],
            },
            "component": root,
        },
        "components": components,
        "dependencies": dependencies,
    });
    let mut out = serde_json::to_string_pretty(&bom).map_err(|why| why.to_string())?;
    out.push('\n');
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A crate whose source directory holds the given license files.
    fn crate_with(files: &[&str]) -> (tempfile::TempDir, RuntimeCrate) {
        let dir = tempfile::tempdir().expect("cannot create a temporary directory");
        for name in files {
            fs::write(dir.path().join(name), format!("the text of {name}"))
                .expect("cannot write a license file");
        }
        let package = RuntimeCrate {
            name: "fixture".to_string(),
            version: "1.0.0".to_string(),
            license: None,
            authors: vec!["Someone".to_string()],
            repository: None,
            source_dir: dir.path().to_path_buf(),
            source: None,
            dependencies: Vec::new(),
        };
        (dir, package)
    }

    const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";

    /// A notice for a crate that needs no files on disk (the SBOM never reads them).
    fn sbom_notice(name: &str, version: &str, license: &str, source: &str) -> CrateNotice {
        CrateNotice {
            package: RuntimeCrate {
                name: name.to_string(),
                version: version.to_string(),
                license: Some(license.to_string()),
                authors: Vec::new(),
                repository: Some(format!("https://example.invalid/{name}")),
                source_dir: PathBuf::new(),
                source: Some(source.to_string()),
                dependencies: Vec::new(),
            },
            chosen: Vec::new(),
            texts: Vec::new(),
        }
    }

    fn sbom_meta() -> SbomMetadata<'static> {
        SbomMetadata {
            product: "NextFiler",
            version: "9.9.9",
            license: "MIT",
            repository: None,
            tool: "gen_third_party_licenses",
            tool_version: "9.9.9",
            timestamp: "2026-01-01T00:00:00Z",
            serial_number: "urn:uuid:00000000-0000-4000-8000-000000000000",
        }
    }

    /// Cargo's old `/` is rewritten into SPDX `OR`. It goes red if the declared expression is
    /// copied verbatim, which a CycloneDX consumer reads as a malformed expression.
    #[test]
    fn legacy_slash_becomes_spdx_or() {
        assert_eq!(spdx_expression("MIT/Apache-2.0"), "MIT OR Apache-2.0");
        assert_eq!(spdx_expression("MIT / Apache-2.0"), "MIT OR Apache-2.0");
        assert_eq!(
            spdx_expression("(MIT/Apache-2.0) AND Unicode-3.0"),
            "(MIT OR Apache-2.0) AND Unicode-3.0"
        );
        assert_eq!(
            spdx_expression("Apache-2.0 WITH LLVM-exception"),
            "Apache-2.0 WITH LLVM-exception"
        );
    }

    /// One component carries the `pkg:cargo` purl (with a `+` encoded), the declared expression
    /// (not the chosen alternative) marked `declared`, and its repository. It goes red if any of
    /// those fields is dropped or spelled differently.
    #[test]
    fn sbom_component_has_cargo_purl_and_declared_expression() {
        let mut notice = sbom_notice("foo", "1.2.3+build.4", "MIT/Apache-2.0", CRATES_IO);
        notice.chosen = vec!["MIT"];
        notice.package.dependencies = vec!["bar@0.1.0".to_string()];
        let collection = Collection {
            root_dependencies: vec!["foo@1.2.3+build.4".to_string()],
            notices: vec![notice, sbom_notice("bar", "0.1.0", "MIT", CRATES_IO)],
        };
        let rendered = render_cyclonedx(&collection, &sbom_meta()).expect("the SBOM should build");
        let bom: serde_json::Value = serde_json::from_str(&rendered).expect("the SBOM is JSON");

        let foo = &bom["components"][0];
        assert_eq!(foo["purl"], "pkg:cargo/foo@1.2.3%2Bbuild.4");
        assert_eq!(foo["bom-ref"], "foo@1.2.3+build.4");
        assert_eq!(foo["licenses"][0]["expression"], "MIT OR Apache-2.0");
        assert_eq!(foo["licenses"][0]["acknowledgement"], "declared");
        assert_eq!(
            foo["externalReferences"][0]["url"],
            "https://example.invalid/foo"
        );
        assert_eq!(bom["metadata"]["component"]["bom-ref"], "NextFiler@9.9.9");
        assert_eq!(bom["dependencies"][0]["dependsOn"][0], "foo@1.2.3+build.4");
        assert_eq!(bom["dependencies"][1]["ref"], "foo@1.2.3+build.4");
        assert_eq!(bom["dependencies"][1]["dependsOn"][0], "bar@0.1.0");
    }

    /// A crate from a git or path source is refused: `pkg:cargo/<name>@<version>` would name the
    /// crates.io crate of that name instead. It goes red if the source is not checked.
    #[test]
    fn sbom_rejects_a_crate_not_from_crates_io() {
        let collection = Collection {
            root_dependencies: Vec::new(),
            notices: vec![sbom_notice(
                "foo",
                "1.0.0",
                "MIT",
                "git+https://example.invalid/foo?rev=abc#abc",
            )],
        };
        let why =
            render_cyclonedx(&collection, &sbom_meta()).expect_err("a git crate should be refused");
        assert!(why.contains("does not come from crates.io"), "{why}");
    }

    /// The shapes `cargo tree --prefix depth --format {p}` prints are read: packages folded, and
    /// each line paired with the nearest shallower line above it. It goes red if a note such as
    /// `(*)`, `(proc-macro)` or a path with `)` in it makes a line unreadable, or if a parent is
    /// taken from the wrong line.
    #[test]
    fn cargo_tree_lines_are_read() {
        let built = parse_cargo_tree(
            "0nextfiler v0.1.1 (C:\\work (x86)\\nextfiler)\n\
             1aes v0.9.4\n\
             2cipher v0.5.2\n\
             1serde_derive v1.0.229 (proc-macro)\n\
             2cipher v0.5.2 (*)\n\
             1foo v1.0.0-rc.1+build.2 (https://example.invalid/foo#abc) (*)\n\
             \n",
        )
        .expect("the lines should be readable");
        let mut packages: Vec<_> = built.packages.into_iter().collect();
        packages.sort();
        assert_eq!(
            packages,
            [
                ("aes", "0.9.4"),
                ("cipher", "0.5.2"),
                ("foo", "1.0.0-rc.1+build.2"),
                ("nextfiler", "0.1.1"),
                ("serde_derive", "1.0.229"),
            ]
            .map(|(n, v)| (n.to_string(), v.to_string()))
        );
        let mut edges: Vec<_> = built.edges.into_iter().collect();
        edges.sort();
        assert_eq!(
            edges,
            [
                ("aes@0.9.4", "cipher@0.5.2"),
                ("nextfiler@0.1.1", "aes@0.9.4"),
                ("nextfiler@0.1.1", "foo@1.0.0-rc.1+build.2"),
                ("nextfiler@0.1.1", "serde_derive@1.0.229"),
                ("serde_derive@1.0.229", "cipher@0.5.2"),
            ]
            .map(|(f, t)| (f.to_string(), t.to_string()))
        );
    }

    /// A line of another shape, or no package at all, fails instead of being skipped. It goes red
    /// if an unread line is let through, which would drop a compiled crate from the notice.
    #[test]
    fn an_unreadable_cargo_tree_line_fails() {
        for output in [
            "0aes 0.9.4\n",
            "0aes v0.9.4 [build-dependencies]\n",
            "├── aes v0.9.4\n",
            "aes v0.9.4\n",
            "0aes v0.9.4 (unclosed\n",
            "0app v0.1.0\n2aes v0.9.4\n",
            "0app v0.1.0\n0other v0.1.0\n",
            "warning: something\n",
            "",
        ] {
            assert!(
                parse_cargo_tree(output).is_err(),
                "`{output}` should not be readable"
            );
        }
    }

    fn graph_crate(name: &str, dependencies: &[&str]) -> RuntimeCrate {
        let mut package = sbom_notice(name, "1.0.0", "MIT", CRATES_IO).package;
        package.dependencies = dependencies.iter().map(|d| d.to_string()).collect();
        package
    }

    /// The resolver's view: `dev-only` is reached only through a dev-dependency's feature, and
    /// `a -> c` is an optional dependency whose feature is off although both ends are built.
    fn sample_graph() -> RuntimeGraph {
        RuntimeGraph {
            root_name: "app".to_string(),
            root_version: "0.1.0".to_string(),
            root_dependencies: vec![
                "a@1.0.0".to_string(),
                "c@1.0.0".to_string(),
                "dev-only@1.0.0".to_string(),
            ],
            crates: vec![
                graph_crate("a", &["b@1.0.0", "c@1.0.0", "dev-only@1.0.0"]),
                graph_crate("b", &[]),
                graph_crate("c", &[]),
                graph_crate("dev-only", &["b@1.0.0"]),
            ],
        }
    }

    /// What a build compiles for [`sample_graph`].
    const SAMPLE_TREE: &str = "0app v0.1.0 (C:\\work\\app)\n1a v1.0.0\n2b v1.0.0\n1c v1.0.0\n";

    /// A crate only the dependency resolver reports is dropped together with every edge to it,
    /// and an edge a build does not have is dropped even when both ends stay. It goes red if the
    /// crate stays, or if the SBOM keeps an edge the executable does not have (`a -> c`).
    #[test]
    fn crates_and_edges_a_build_does_not_have_are_dropped() {
        let built = parse_cargo_tree(SAMPLE_TREE).expect("the sample tree reads");
        let kept = keep_built(sample_graph(), &built).expect("the graph should narrow");
        let names: Vec<&str> = kept.crates.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["a", "b", "c"]);
        assert_eq!(kept.root_dependencies, ["a@1.0.0", "c@1.0.0"]);
        assert_eq!(kept.crates[0].dependencies, ["b@1.0.0"]);
    }

    /// A crate or an edge that is compiled but missing from the walk of `cargo metadata` fails the
    /// generation. It goes red if such a crate is ignored, which would ship it without a notice.
    #[test]
    fn a_compiled_crate_or_edge_missing_from_metadata_fails() {
        let unlisted =
            parse_cargo_tree(&format!("{SAMPLE_TREE}1unlisted v1.0.0\n")).expect("reads");
        let Err(why) = keep_built(sample_graph(), &unlisted) else {
            panic!("an unlisted compiled crate should fail");
        };
        assert!(why.contains("unlisted 1.0.0"), "{why}");

        let extra_edge = parse_cargo_tree(&format!("{SAMPLE_TREE}2b v1.0.0 (*)\n")).expect("reads");
        let Err(why) = keep_built(sample_graph(), &extra_edge) else {
            panic!("an edge cargo metadata does not have should fail");
        };
        assert!(why.contains("c@1.0.0 -> b@1.0.0"), "{why}");
    }

    /// The host target is the `host:` line of `rustc -vV`; without one, or with an unreadable
    /// one, it fails instead of guessing. It goes red if another line is taken or a guess is made.
    #[test]
    fn the_host_target_is_read_from_rustc() {
        let output = "rustc 1.95.0 (abc 2026-01-01)\nbinary: rustc\nhost: x86_64-pc-windows-msvc\n\
                      release: 1.95.0\n";
        assert_eq!(
            host_from_rustc_version(output).as_deref(),
            Ok("x86_64-pc-windows-msvc")
        );
        assert!(host_from_rustc_version("rustc 1.95.0\nrelease: 1.95.0\n").is_err());
        assert!(host_from_rustc_version("host: --all\n").is_err());
        assert!(host_from_rustc_version("host: x86 64\n").is_err());
    }

    /// The serial number fits the pattern of the CycloneDX schema (lowercase, version 4, RFC
    /// variant). It goes red if the version or variant bits are not set.
    #[test]
    fn the_serial_number_is_a_version_4_uuid_urn() {
        for _ in 0..32 {
            let serial = new_serial_number();
            let uuid = serial.strip_prefix("urn:uuid:").expect("urn:uuid: prefix");
            let groups: Vec<&str> = uuid.split('-').collect();
            assert_eq!(
                groups.iter().map(|g| g.len()).collect::<Vec<_>>(),
                vec![8, 4, 4, 4, 12],
                "{serial}"
            );
            assert!(
                uuid.chars()
                    .all(|c| c == '-' || c.is_ascii_digit() || ('a'..='f').contains(&c)),
                "{serial}"
            );
            assert!(groups[2].starts_with('4'), "{serial}");
            assert!(matches!(&groups[3][..1], "8" | "9" | "a" | "b"), "{serial}");
        }
    }

    /// The labels of the texts decided for `expression`, in name order.
    fn labels_for(files: &[&str], expression: &str) -> Vec<String> {
        let (_dir, package) = crate_with(files);
        let verdict = read_license(expression).expect("the expression should be readable");
        let choice_offered = verdict.choice_offered;
        let chosen = verdict
            .chosen
            .expect("a permissive alternative should exist");
        let mut labels: Vec<String> = texts_for(&package, &chosen, choice_offered)
            .expect("texts should be decided")
            .into_iter()
            .map(|text| text.label)
            .collect();
        labels.sort();
        labels
    }

    /// Whether a choice was offered is settled per expression. Rule 2 of `texts_for` branches on it,
    /// so a rewrite of the parser that turned `AND` into anything but a Cartesian product would
    /// otherwise change which unnamed files ship without a single test noticing the cause.
    #[test]
    fn a_choice_is_offered_only_by_an_or() {
        for (expression, want) in [
            ("MIT", false),
            ("BSD-3-Clause AND BSD-2-Clause", false), // zstd-sys
            ("Apache-2.0 AND ISC", false),            // ring
            ("MIT OR Apache-2.0", true),
            ("MIT/Apache-2.0", true),
            ("(Apache-2.0 OR MIT) AND BSD-3-Clause", true), // encoding_rs
            ("MIT OR MIT", true),
        ] {
            let verdict = read_license(expression).expect("the expression should be readable");
            assert_eq!(
                verdict.choice_offered, want,
                "whether `{expression}` offers a choice has changed"
            );
        }
    }

    /// Without a choice, the unnamed `LICENSE` (the crate author's notice) is kept next to the
    /// files matched by name (#3125, the layout of `zstd-sys` 2.1.3).
    ///
    /// It goes red both when the numbered BSD spellings stop matching (the 2 named files drop) and
    /// when rule 2 drops the unnamed file once every identifier is covered (`LICENSE` drops).
    #[test]
    fn an_unlabeled_notice_is_kept_when_there_is_no_choice() {
        assert_eq!(
            labels_for(
                &["LICENSE", "LICENSE.BSD-3-Clause", "LICENSE.BSD-2-Clause"],
                "BSD-3-Clause AND BSD-2-Clause",
            ),
            vec!["LICENSE", "LICENSE.BSD-2-Clause", "LICENSE.BSD-3-Clause"]
        );
    }

    /// When a choice was made and the chosen identifier matched by name, the unnamed files are
    /// pointers or the text of what was not chosen, and are dropped (`aho-corasick`'s layout).
    ///
    /// It goes red if the unnamed files are kept regardless of the choice.
    #[test]
    fn an_unlabeled_pointer_is_dropped_when_a_choice_was_made() {
        assert_eq!(
            labels_for(&["COPYING", "LICENSE-MIT", "UNLICENSE"], "Unlicense OR MIT"),
            vec!["LICENSE-MIT"]
        );
    }

    /// A file whose name says an identifier that was not chosen is dropped even without a choice.
    ///
    /// It goes red if "no choice" is widened to "keep every license file".
    #[test]
    fn an_unchosen_labeled_file_is_dropped_even_without_a_choice() {
        assert_eq!(
            labels_for(&["LICENSE-APACHE", "LICENSE-MIT"], "MIT"),
            vec!["LICENSE-MIT"]
        );
        assert_eq!(
            labels_for(&["LICENSE", "LICENSE-GPLv2"], "MIT"),
            vec!["LICENSE"]
        );
    }
}
