//! Verifies that COM initialization/release is confined to the single place [`ComScope`] (#1592).
//!
//! As of #1592, the same thing was written in 4 divergent ways.
//!
//! | Form | Release condition | Result |
//! | --- | --- | --- |
//! | `ComScope` | `is_ok()` (`S_OK` / `S_FALSE`) | Correct |
//! | Own `ComGuard` (3 places) | Unconditional | Also releases on failure = **over-release** |
//! | Folder picker of dialogs (5 places) | Only `hr == S_OK` | No release on `S_FALSE` = **leak** |
//! | Test's own `with_com` (2 places) | `is_ok()` | Same contract, duplicated implementation |
//!
//! The contract itself is guarded by the tests on the `ComScope` side
//! (`src/infrastructure/com_scope.rs`) by measuring the initialization count. What is guarded
//! here is that **there is only one contract** — once `CoInitializeEx` starts to be called
//! somewhere else, a second contract is born at that moment. The 4 forms above all crept in as
//! by-products of separate pieces of work, and review did not notice them.
//!
//! **`OleInitialize` / `OleUninitialize` are out of scope.** They are a different API pair used
//! by the main window (UI thread) and also a precondition of `RegisterDragDrop` for D&D, so
//! `ComScope` cannot express them. `main_window.rs` decides with `is_ok()` there and releases
//! symmetrically.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Names of the initialization APIs.
///
/// The old API without `Ex` is blocked as well. It is fixed to STA and its return value means the
/// same, so an own guard written with it can have **the same 2 kinds of bugs**. A line containing
/// the long name also contains the short name, but the mark looks as far as the opening
/// parenthesis right after the name, so it is not counted twice (on the long one, `Ex` follows the
/// name).
///
/// **The call mark (name + opening parenthesis) is assembled at run time instead of being written
/// in the source.** Writing it would make this check's own file get caught as a call site and
/// require an exclusion to protect itself. It was confirmed once that the way of assembling the
/// mark works, by letting the check detect itself in this form.
const INIT_NAMES: [&str; 2] = ["CoInitializeEx", "CoInitialize"];

/// Names of the release APIs.
const UNINIT_NAMES: [&str; 1] = ["CoUninitialize"];

/// The only file allowed to hold COM initialization/release (relative to the repository root,
/// separated by `/`).
const OWNER: &str = "src/infrastructure/com_scope.rs";

/// Directories to scan. `build.rs` is a single file, so it is added separately.
const SCAN_DIRS: [&str; 2] = ["src", "tests"];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The occurrences in one file.
#[derive(Default, Debug, PartialEq)]
struct Occurrences {
    /// Initialization calls (lines where the name is directly followed by an opening parenthesis).
    init_calls: usize,
    /// Release calls (same as above).
    uninit_calls: usize,
    /// Lines where the name appears but not in the form of a call (mentions in doc comments,
    /// imports, the constants of this check).
    mentions: usize,
}

impl Occurrences {
    fn calls(&self) -> usize {
        self.init_calls + self.uninit_calls
    }

    fn is_empty(&self) -> bool {
        self.calls() == 0 && self.mentions == 0
    }
}

/// The scan result. The key is the path relative to the repository root (separated by `/`).
fn scan() -> BTreeMap<String, Occurrences> {
    let root = repo_root();
    let mut files = Vec::new();
    for dir in SCAN_DIRS {
        collect_rs_files(&root.join(dir), &mut files);
    }
    let build_rs = root.join("build.rs");
    if build_rs.is_file() {
        files.push(build_rs);
    }

    // The scan is not a no-op. If the path construction is wrong, "calls are only in OWNER" holds
    // even with 0 files.
    assert!(
        files.len() > 100,
        "the scan found only {} files. Building the scan targets may have failed",
        files.len()
    );

    let init_calls: Vec<String> = INIT_NAMES.iter().map(|name| format!("{name}(")).collect();
    let uninit_calls: Vec<String> = UNINIT_NAMES.iter().map(|name| format!("{name}(")).collect();
    let any_name = |line: &str| {
        INIT_NAMES
            .iter()
            .chain(UNINIT_NAMES.iter())
            .any(|name| line.contains(name))
    };

    let mut found = BTreeMap::new();
    for path in files {
        let text = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        if !any_name(&text) {
            continue;
        }
        let mut occurrences = Occurrences::default();
        for line in text.lines() {
            let is_init_call = init_calls.iter().any(|needle| line.contains(needle));
            let is_uninit_call = uninit_calls.iter().any(|needle| line.contains(needle));
            if is_init_call {
                occurrences.init_calls += 1;
            }
            if is_uninit_call {
                occurrences.uninit_calls += 1;
            }
            // Occurrences that are not calls are counted too. Counting them instead of dropping
            // them lets a person tell "a call or a mention" apart on failure.
            if !is_init_call && !is_uninit_call && any_name(line) {
                occurrences.mentions += 1;
            }
        }
        if !occurrences.is_empty() {
            found.insert(relative(&root, &path), occurrences);
        }
    }
    found
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// Only [`OWNER`] **calls** COM initialization / release.
///
/// If this fails, do not write an own guard on the spot; use
/// `crate::infrastructure::com_scope::ComScope` (`let _com = ComScope::new();`).
#[test]
fn com_initialization_is_confined_to_com_scope() {
    let found = scan();
    let offenders: Vec<String> = found
        .iter()
        .filter(|(path, occurrences)| path.as_str() != OWNER && occurrences.calls() > 0)
        .map(|(path, occurrences)| {
            format!(
                "  {path}: initialization {} times / release {} times",
                occurrences.init_calls, occurrences.uninit_calls
            )
        })
        .collect();

    assert!(
        offenders.is_empty(),
        "COM initialization/release is consolidated in `ComScope` of {OWNER} (#1592).\n\
         The following places call it directly:\n{}\n\
         Replace them with `let _com = ComScope::new();`.",
        offenders.join("\n")
    );
}

/// There are actual calls on the [`OWNER`] side.
///
/// The check above says only "there are no calls outside OWNER", so when `com_scope.rs` is moved,
/// renamed or becomes a no-op, it **stays green while protecting nothing**. That the consolidation
/// target is alive is confirmed separately.
#[test]
fn com_scope_still_owns_the_initialization() {
    let found = scan();
    let owner = found.get(OWNER).unwrap_or_else(|| {
        panic!("no COM initialization/release found in {OWNER}; update OWNER if the target moved")
    });
    assert!(
        owner.init_calls > 0 && owner.uninit_calls > 0,
        "{OWNER} should have both initialization and release calls: {owner:?}"
    );
}
