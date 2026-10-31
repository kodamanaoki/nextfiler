//! Unique-name resolution of generated items (#541 / #774 / #1079 / #1087).
//!
//! It holds the rule "if there is a same name, move on to `New File (2)`, `New File (3)` ..." (new
//! creation, [`resolve_unique_name`]), the rule "a duplicate moves on from `foo.txt` to
//! `foo~1.txt`, `foo~2.txt` ..." ([`resolve_duplicate_name`]), and the check they need, "does the
//! name already exist directly under the folder" ([`name_exists`]).
//!
//! **It must not be called from the UI thread** (#1079). [`name_exists`] ends up calling
//! [`FileSystem::exists`] / [`WritableFileSystem::resolve_existing`], which on a cloud FS becomes
//! HTTP made synchronous with `block_on_async`. For SharePoint a single check takes several round
//! trips including site/drive resolution, and it loops as the number of same names grows, so
//! running it on the UI thread freezes it for hundreds of ms to several seconds. For that reason
//! new file creation ([`CreateFileJob`]) resolves this on a worker thread and **returns the path
//! that was actually created to the UI in the completion notification** (the undo record is settled
//! by looking at it). Duplication (#1087) uses the resolved name as the initial value of the
//! dialog, so it cannot take the same form; only the resolution is sent to
//! [`DuplicateNameResolveJob`] (the Concurrent lane), and the input dialog is opened after the
//! completion notification is received (the same form as resolving the target of a `.lnk`, #1054).
//! The generated name is submitted after the user confirms it, so the undo record is built at
//! submission time as before.
//!
//! The paths dedicated to local physical paths (`.lnk` creation #882 / template creation #884) have
//! a local syscall for `exists`, so they can stay resolved on the UI thread before submission.
//!
//! [`CreateFileJob`]: crate::application::job_manager::CreateFileJob [`DuplicateNameResolveJob`]:
//! crate::application::job_manager::DuplicateNameResolveJob [`FileSystem::exists`]:
//! crate::domain::file_system::FileSystem::exists [`WritableFileSystem::resolve_existing`]:
//! crate::domain::file_system::WritableFileSystem::resolve_existing

use crate::domain::file_system::{FileSystem, NameEquivalence};
use crate::domain::fs_boundary_path::join_child;
use std::path::Path;

/// The base name of a new file. On a collision it moves on to `New File (2)`, `New File (3)` ...
pub const NEW_FILE_BASE_NAME: &str = "New File";

/// Based on `base`, returns the first name for which `exists` is false, in the order `base`, `base
/// (2)`, `base (3)` ...
///
/// `exists(name)` must return `true` if that name already exists directly under the folder in
/// question (for the check that depends on FS capabilities, see [`name_exists`]).
pub fn resolve_unique_name<F>(base: &str, exists: F) -> String
where
    F: Fn(&str) -> bool,
{
    let mut name = base.to_string();
    let mut counter = 2;
    while exists(&name) {
        name = format!("{} ({})", base, counter);
        counter += 1;
    }
    name
}

/// Returns the candidate names of a duplicate in the order `foo.txt` -> `foo~1.txt`, `foo~2.txt`
/// ... (#1087).
///
/// `exists(name)` must return `true` if that name already exists directly under the folder in
/// question (for the check that depends on FS capabilities, see [`name_exists`]). **It must not be
/// called from the UI thread** -- as the module documentation says, the check becomes synchronous
/// HTTP on a cloud FS.
///
/// When a name that already has a number such as `foo~3.txt` is duplicated, the number is carried
/// over and the search starts at `foo~4.txt` (it does not stack to `foo~3~1.txt`). The extension is
/// kept at the end. This was moved from `presentation`, and the generation rule is the same as
/// before.
pub fn resolve_duplicate_name<F>(display_name: &str, exists: F) -> String
where
    F: Fn(&str) -> bool,
{
    // `Path` is used to split the name, but only to cut out "stem + extension"; it is not treated
    // as a path at the FS boundary (`display_name` is always a real name of a single segment).
    let as_path = Path::new(display_name);
    let mut base_name = display_name.to_string();
    let mut extension = String::new();
    if let Some(stem) = as_path.file_stem() {
        base_name = stem.to_string_lossy().to_string();
        if let Some(ext) = as_path.extension() {
            extension = format!(".{}", ext.to_string_lossy());
        }
    }

    // The number is counted in `u64`. The reading side goes only up to `u32`, so adding to a
    // carried-over number cannot overflow -- in numbered duplicates (#2677), a name the user typed
    // (`a~4294967295.txt`) becomes the base as is.
    let mut counter: u64 = 1;
    if let Some(tilde_pos) = base_name.rfind('~') {
        let suffix = &base_name[tilde_pos + 1..];
        if let Ok(existing_num) = suffix.parse::<u32>() {
            base_name = base_name[..tilde_pos].to_string();
            counter = u64::from(existing_num) + 1;
        }
    }

    let mut unique_name = format!("{}~{}{}", base_name, counter, extension);
    while exists(&unique_name) {
        counter += 1;
        unique_name = format!("{}~{}{}", base_name, counter, extension);
    }
    unique_name
}

/// Resolves the duplicate names of multiple items together (#1427). Returns them in the same order
/// and count as `display_names`.
///
/// Merely calling [`resolve_duplicate_name`] one by one makes **names collide within a batch**. The
/// check runs for all items before generation, so duplicating `foo.txt` and `foo~1.txt` together
/// (`foo~1.txt` exists) makes the former `foo~2.txt` and the latter also carry the number over and
/// become `foo~2.txt`, so the same name would be submitted twice. This is closed by stacking the
/// names returned here onto a claimed set and folding it into the `exists` of the next item.
///
/// **The claimed set is matched folded by `equivalence`** (PR#1744 review P2). Comparing raw
/// strings would diverge from how the check of existing names ([`name_exists`] -> the lookup on the
/// FS side) follows [`NameEquivalence`]. If `foo.txt` and `FOO~1.txt` are selected together on Box
/// (`IgnoreCaseAndAccents`), the former avoids the existing `FOO~1.txt` and becomes `foo~2.txt`,
/// while the latter overlooks the claimed `foo~2.txt` and returns `FOO~2.txt` -- they are the same
/// name on Box, so the one created later fails. Folding duplicates within a batch by key is the
/// same convention as bulk rename ([`build_plan`]) and split ([`split_plan`]).
///
/// The claimed set is looked at first for short-circuiting -- `exists` becomes synchronous HTTP on
/// a cloud FS (module documentation). **It must not be called from the UI thread**, the same as the
/// singular version.
///
/// [`build_plan`]: crate::application::batch_rename::build_plan
/// [`split_plan`]: crate::application::file_split::split_plan
pub fn resolve_duplicate_names<F>(
    display_names: &[String],
    equivalence: NameEquivalence,
    exists: F,
) -> Vec<String>
where
    F: Fn(&str) -> bool,
{
    let mut reserved: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut resolved = Vec::with_capacity(display_names.len());
    for display_name in display_names {
        let name = resolve_duplicate_name(display_name, |n| {
            reserved.contains(&equivalence.name_key(n)) || exists(n)
        });
        reserved.insert(equivalence.name_key(&name));
        resolved.push(name);
    }
    resolved
}

/// Resolves the numbered names when one item is duplicated into `count` copies (#2677).
///
/// The first copy uses `first` (the name settled in the dialog) as is. **It does no existence
/// check** -- as with the current N=1, if it already exists the duplication fails. From the second
/// on, the next free one is taken with [`resolve_duplicate_name`] (the `~N` rule) based on **the
/// name decided just before**. With `first=a~1.txt` and existing `a~2.txt` it is `[a~1.txt,
/// a~3.txt, a~4.txt]`, and with `first=b.txt` it is `[b.txt, b~1.txt, b~2.txt]`.
///
/// **Counting from the previous name is so that `exists` is needed only once per candidate** (PR
/// self-review). Recounting from `first` every time would query the existing numbers again on each
/// round -- `exists` is synchronous HTTP on a cloud FS (an enumeration of children for flat IDs),
/// so for 999 copies the round trips would be count times the number of existing items. The number
/// increases monotonically, so there is no need to revisit numbers smaller than the previous one.
///
/// The claimed set is folded by the `name_key` of `equivalence`, as in [`resolve_duplicate_names`]
/// (since it counts from the previous one it normally does not hit, but it is a safeguard for when
/// `first` is a name without `~N` and has a spelling equivalent to `first~1`). `count == 0` is
/// empty and `count == 1` is `[first]`. **It must not be called from the UI thread**, the same as
/// above.
pub fn resolve_series_duplicate_names<F>(
    first: &str,
    count: usize,
    equivalence: NameEquivalence,
    exists: F,
) -> Vec<String>
where
    F: Fn(&str) -> bool,
{
    let mut reserved: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut resolved = Vec::with_capacity(count);
    if count == 0 {
        return resolved;
    }
    reserved.insert(equivalence.name_key(first));
    resolved.push(first.to_string());
    while resolved.len() < count {
        let previous = resolved.last().expect("the first one has been put in");
        let name = resolve_duplicate_name(previous, |n| {
            reserved.contains(&equivalence.name_key(n)) || exists(n)
        });
        reserved.insert(equivalence.name_key(&name));
        resolved.push(name);
    }
    resolved
}

/// The upper limit of the number of copies one duplication can make (#2677). A safeguard so that a
/// typo (`10000` when `1000` was meant, and so on) does not create output that is off by orders of
/// magnitude; resolving the numbering also makes that many round trips.
pub const MAX_DUPLICATE_COUNT: usize = 999;

/// Reads the string of the duplicate-count field as a count (#2677). Surrounding whitespace is
/// ignored, and only integers in `1..=MAX_DUPLICATE_COUNT` are accepted (empty, 0, over the limit
/// and non-digits give `None`). The field is `ES_NUMBER`, but pasting gets through, so this is the
/// only validation.
pub fn parse_duplicate_count(text: &str) -> Option<usize> {
    text.trim()
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=MAX_DUPLICATE_COUNT).contains(n))
}

/// Decides, according to FS capabilities, whether the name `name` already exists directly under the
/// folder `dir`.
///
/// On flat-ID cloud storage (Box/GD), a synthesized path does not become a valid id and `exists`
/// always returns false, so an existing same name cannot be detected and new creation gets a 409
/// (#774). If the FS has write capability, the check uses `resolve_existing` (for flat IDs, it
/// enumerates the children and resolves the real id by name match); an FS that does not support it
/// (`None` and no pre-write create needed = hierarchical-path systems) or has no capability falls
/// back to `exists`.
///
/// The key point is using [`join_child`] to build the path in the fallback. `dir.join(name)`
/// inserts `\` on Windows, which breaks the FS-boundary convention for URLs / server-absolute paths
/// / ID chains (#1079).
pub fn name_exists(fs: &dyn FileSystem, dir: &Path, name: &str) -> bool {
    if let Some(w) = fs.as_writable() {
        match w.resolve_existing(dir, name) {
            Ok(Some(_)) => return true,
            Ok(None) if w.requires_create_before_write() => return false,
            _ => {}
        }
    }
    fs.exists(&join_child(dir, name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mocks::MockFileSystem;
    use std::path::PathBuf;

    #[test]
    fn resolve_unique_name_returns_base_when_free() {
        assert_eq!(
            resolve_unique_name(NEW_FILE_BASE_NAME, |_n| false),
            "New File"
        );
    }

    #[test]
    fn resolve_unique_name_skips_taken_names() {
        // "New File" and "New File (2)" exist -> "New File (3)"
        let existing: std::collections::HashSet<&str> =
            ["New File", "New File (2)"].into_iter().collect();
        let name = resolve_unique_name(NEW_FILE_BASE_NAME, |n| existing.contains(n));
        assert_eq!(name, "New File (3)");
    }

    #[test]
    fn resolve_duplicate_name_appends_first_free_number() {
        assert_eq!(resolve_duplicate_name("foo.txt", |_n| false), "foo~1.txt");
    }

    #[test]
    fn resolve_duplicate_name_finds_next_free_slot() {
        let existing: std::collections::HashSet<&str> =
            ["foo~1.txt", "foo~2.txt"].into_iter().collect();
        assert_eq!(
            resolve_duplicate_name("foo.txt", |n| existing.contains(n)),
            "foo~3.txt"
        );
    }

    #[test]
    fn resolve_duplicate_name_single_existing() {
        let existing: std::collections::HashSet<&str> = ["foo~1.txt"].into_iter().collect();
        assert_eq!(
            resolve_duplicate_name("foo.txt", |n| existing.contains(n)),
            "foo~2.txt"
        );
    }

    #[test]
    fn resolve_duplicate_name_input_already_has_tilde() {
        // If the input already has a tilde number (`foo~1.txt`), the search continues from the next
        // number, and goes further if those are taken.
        let existing: std::collections::HashSet<&str> = ["foo~2.txt"].into_iter().collect();
        assert_eq!(
            resolve_duplicate_name("foo~1.txt", |n| existing.contains(n)),
            "foo~3.txt"
        );
    }

    #[test]
    fn resolve_duplicate_name_keeps_dirless_name_intact() {
        // #1087: The name arrives as a real name of a single segment (a real name even on flat-ID
        // clouds). It must not break with no extension, or with a leading dot (part of the name
        // rather than an extension).
        assert_eq!(resolve_duplicate_name("README", |_n| false), "README~1");
        assert_eq!(
            resolve_duplicate_name(".gitignore", |_n| false),
            ".gitignore~1"
        );
    }

    /// #1427: Names must not collide among items duplicated at the same time.
    ///
    /// If `foo.txt` and `foo~1.txt` (both exist) are selected, calling the singular version twice
    /// makes **both `foo~2.txt`** (the check runs before generation, so the name claimed by the
    /// first is invisible to the second). Removing the claimed set turns this check red.
    #[test]
    fn resolve_duplicate_names_reserves_within_batch() {
        let existing: std::collections::HashSet<&str> =
            ["foo.txt", "foo~1.txt"].into_iter().collect();
        let names = vec!["foo.txt".to_string(), "foo~1.txt".to_string()];
        let resolved =
            resolve_duplicate_names(&names, NameEquivalence::Exact, |n| existing.contains(n));
        assert_eq!(resolved, vec!["foo~2.txt", "foo~3.txt"]);
    }

    /// #1427 (PR#1744 review P2): Claimed names must also be folded by the FS's name equivalence
    /// rule.
    ///
    /// The check of existing names follows the FS side (`find_existing` of Box folds by
    /// `name_key`), so comparing only the claimed set by raw strings makes the rules diverge. If
    /// `foo.txt` and `FOO~1.txt` are selected together on Box, the former avoids the existing
    /// `FOO~1.txt` and becomes `foo~2.txt`, while the latter **overlooks the claimed `foo~2.txt`**
    /// and returns `FOO~2.txt` -- they are the same name on Box, so the one created later fails.
    #[test]
    fn resolve_duplicate_names_folds_reservations_by_name_equivalence() {
        let equivalence = NameEquivalence::IgnoreCaseAndAccents;
        let existing: Vec<&str> = vec!["foo.txt", "FOO~1.txt"];
        let names = vec!["foo.txt".to_string(), "FOO~1.txt".to_string()];
        let resolved = resolve_duplicate_names(&names, equivalence, |n| {
            existing
                .iter()
                .any(|e| equivalence.name_key(e) == equivalence.name_key(n))
        });
        assert_eq!(resolved, vec!["foo~2.txt", "FOO~3.txt"]);
    }

    /// #2677: Avoids existing names, and the first stays `first`.
    #[test]
    fn resolve_series_duplicate_names_skips_existing() {
        let existing: std::collections::HashSet<&str> = ["a~2.txt"].into_iter().collect();
        let resolved = resolve_series_duplicate_names("a~1.txt", 3, NameEquivalence::Exact, |n| {
            existing.contains(n)
        });
        assert_eq!(resolved, vec!["a~1.txt", "a~3.txt", "a~4.txt"]);
    }

    /// #2677: When a name without a number is typed, it starts from `~1`.
    #[test]
    fn resolve_series_duplicate_names_numbers_from_a_typed_base() {
        let resolved =
            resolve_series_duplicate_names("b.txt", 3, NameEquivalence::Exact, |_n| false);
        assert_eq!(resolved, vec!["b.txt", "b~1.txt", "b~2.txt"]);
    }

    /// #2677: Both the matching of existing names and the claimed set are folded by `name_key`.
    /// Removing the claimed set makes the second and later the same name and fail.
    #[test]
    fn resolve_series_duplicate_names_folds_reservations_by_equivalence() {
        let equivalence = NameEquivalence::IgnoreCase;
        let resolved = resolve_series_duplicate_names("A~1.txt", 3, equivalence, |n| {
            equivalence.name_key(n) == "a~2.txt"
        });
        assert_eq!(resolved, vec!["A~1.txt", "A~3.txt", "A~4.txt"]);
        let keys: std::collections::HashSet<String> =
            resolved.iter().map(|n| equivalence.name_key(n)).collect();
        assert_eq!(keys.len(), resolved.len());
    }

    /// #2677: The query for existing names is made only once per candidate. Recounting from `first`
    /// every time would query the existing `a~2` to `a~11` again as many times as the count (a
    /// synchronous HTTP round trip on the cloud).
    #[test]
    fn resolve_series_duplicate_names_asks_each_candidate_once() {
        let existing: std::collections::HashSet<String> =
            (2..=11).map(|n| format!("a~{n}.txt")).collect();
        let asked = std::cell::RefCell::new(Vec::<String>::new());
        let resolved = resolve_series_duplicate_names("a~1.txt", 5, NameEquivalence::Exact, |n| {
            asked.borrow_mut().push(n.to_string());
            existing.contains(n)
        });
        assert_eq!(
            resolved,
            vec!["a~1.txt", "a~12.txt", "a~13.txt", "a~14.txt", "a~15.txt"]
        );
        let asked = asked.into_inner();
        let unique: std::collections::HashSet<&String> = asked.iter().collect();
        assert_eq!(
            unique.len(),
            asked.len(),
            "does not query the same name twice: {asked:?}"
        );
    }

    /// #2677: Does not overflow even when the typed number is the upper limit of `u32` (in numbered
    /// duplicates the user's input becomes the base).
    #[test]
    fn resolve_duplicate_name_does_not_overflow_at_the_largest_number() {
        assert_eq!(
            resolve_duplicate_name("a~4294967295.txt", |_n| false),
            "a~4294967296.txt"
        );
    }

    /// #2677: 0 copies is empty, and 1 copy is only `first` (no existence check either).
    #[test]
    fn resolve_series_duplicate_names_count_one_is_first_only() {
        assert!(
            resolve_series_duplicate_names("a.txt", 0, NameEquivalence::Exact, |_n| true)
                .is_empty()
        );
        assert_eq!(
            resolve_series_duplicate_names("a.txt", 1, NameEquivalence::Exact, |_n| true),
            vec!["a.txt"]
        );
    }

    /// #2677: The duplicate count is only an integer from 1 to the limit. Looks at both sides of
    /// the boundary, and at empty and non-digits.
    #[test]
    fn parse_duplicate_count_accepts_only_the_allowed_range() {
        assert_eq!(parse_duplicate_count("1"), Some(1));
        assert_eq!(parse_duplicate_count(" 3 "), Some(3));
        assert_eq!(parse_duplicate_count("999"), Some(MAX_DUPLICATE_COUNT));
        assert_eq!(parse_duplicate_count("1000"), None);
        assert_eq!(parse_duplicate_count("0"), None);
        assert_eq!(parse_duplicate_count(""), None);
        assert_eq!(parse_duplicate_count("-1"), None);
        assert_eq!(parse_duplicate_count("2a"), None);
    }

    /// Names that differ only in diacritics are also the same name on Box (`IgnoreCaseAndAccents`).
    #[test]
    fn resolve_duplicate_names_folds_reservations_by_accent() {
        let names = vec!["test.txt".to_string(), "tèst.txt".to_string()];
        let resolved =
            resolve_duplicate_names(&names, NameEquivalence::IgnoreCaseAndAccents, |_n| false);
        assert_eq!(resolved, vec!["test~1.txt", "tèst~2.txt"]);
    }

    /// It does not fold on an FS that distinguishes them (`Exact`: sftp / ftp / webdav / Google
    /// Drive) -- `readme.txt` and `README.TXT` can coexist, so folding would make a free name
    /// unusable.
    #[test]
    fn resolve_duplicate_names_keeps_case_apart_on_exact_filesystems() {
        let names = vec!["foo.txt".to_string(), "FOO.txt".to_string()];
        let resolved = resolve_duplicate_names(&names, NameEquivalence::Exact, |_n| false);
        assert_eq!(resolved, vec!["foo~1.txt", "FOO~1.txt"]);
    }

    /// Items with different base names do not affect each other (the claimed set is not taking
    /// effect excessively).
    #[test]
    fn resolve_duplicate_names_keeps_independent_bases_at_first_slot() {
        let names = vec!["a.txt".to_string(), "b.txt".to_string()];
        let resolved = resolve_duplicate_names(&names, NameEquivalence::Exact, |_n| false);
        assert_eq!(resolved, vec!["a~1.txt", "b~1.txt"]);
    }

    /// When only one item is passed, the result is the same as the singular version (the single
    /// duplicate path also rides on the same function).
    #[test]
    fn resolve_duplicate_names_matches_single_for_one_item() {
        let existing: std::collections::HashSet<&str> = ["foo~1.txt"].into_iter().collect();
        let names = vec!["foo.txt".to_string()];
        assert_eq!(
            resolve_duplicate_names(&names, NameEquivalence::IgnoreCase, |n| existing
                .contains(n)),
            vec![resolve_duplicate_name("foo.txt", |n| existing.contains(n))]
        );
    }

    #[test]
    fn name_exists_flat_id_cloud_detects_existing() {
        // #774: On flat-ID systems (Box/GD) `exists` cannot resolve the synthesized path and is
        // always false, but `resolve_existing` must detect an existing same name (the old
        // implementation missed the detection -> 409).
        let fs = MockFileSystem::new(vec![]).with_flat_id_children("box://0", vec!["New File"]);
        let dir = Path::new("box://0");
        assert!(name_exists(&fs, dir, "New File"));
        assert!(!name_exists(&fs, dir, "New File (2)"));
    }

    #[test]
    fn resolve_unique_name_numbers_flat_id_cloud() {
        // #774: On flat-ID systems, if "New File" exists, it must be numbered to "New File (2)".
        let fs = MockFileSystem::new(vec![]).with_flat_id_children("box://0", vec!["New File"]);
        let dir = PathBuf::from("box://0");
        let name = resolve_unique_name(NEW_FILE_BASE_NAME, |n| name_exists(&fs, &dir, n));
        assert_eq!(name, "New File (2)");
    }

    #[test]
    fn name_exists_hierarchical_fallback_to_exists() {
        // Hierarchical systems (local/Dropbox/SMB): `resolve_existing` is None by default and no
        // pre-write create is needed, so it must fall back to `exists` as before.
        let fs = MockFileSystem::new(vec!["C:/dir/New File"]);
        let dir = Path::new("C:/dir");
        assert!(name_exists(&fs, dir, "New File"));
        assert!(!name_exists(&fs, dir, "Other"));
    }

    /// #1079: The path passed to the fallback `exists` must be `/`-separated, following the
    /// FS-boundary convention. With `dir.join(name)` it becomes `.../Folder1\New File`, which
    /// breaks on an FS that does not normalize the separator.
    #[test]
    fn name_exists_builds_url_paths_with_slash() {
        let url = "https://example.sharepoint.com/Shared%20Documents/Folder1";
        let existing = format!("{url}/New File");
        let fs = MockFileSystem::new(vec![existing.as_str()]);
        assert!(name_exists(&fs, Path::new(url), "New File"));
    }
}
