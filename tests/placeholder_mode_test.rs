//! The switching of the compatibility mode that exposes cloud placeholders is confined to the
//! per-thread RAII of `sync_status.rs` (#2397).
//!
//! # Why a machine enforces this
//!
//! This app's process default is `PHCM_DISGUISE_PLACEHOLDER`, under which cldflt hides
//! `FILE_ATTRIBUTE_REPARSE_POINT` and the reparse tag from Cloud Files (OneDrive / iCloud)
//! placeholders (a folder looks like `0x10`, and a file looks like the `0x20` family regardless of
//! the hydration state; measured with the app's `list_directory` on 2026-10-03). Recursive scans
//! such as copy, sync, export, flat view and search uniformly "do not descend / skip" via
//! `FileItem::is_reparse_point()`, and the reason this does not miss the contents of OneDrive is
//! **this disguise**.
//!
//! In expose mode (`PHCM_EXPOSE_PLACEHOLDERS`) the same items all look like reparse points (a
//! file as `FileType::Symlink`), and the scans above **silently drop** the contents of OneDrive.
//! Whether someone sets the whole process to expose, or enumerates on another thread left in
//! expose, the tests stay green (CI has no OneDrive) and files go missing from the user's copy.
//! It is a gate that does nothing even when broken, so the shape is restricted at the exit.
//!
//! # The shape of the restriction
//!
//! - `RtlSetProcessPlaceholderCompatibilityMode` is not written anywhere in `src/`.
//! - `RtlSetThreadPlaceholderCompatibilityMode` is written only in
//!   `src/infrastructure/sync_status.rs` (`ExposePlaceholders`, which makes only one attribute
//!   query expose and then restores). If it disappears from there, it turns red — so that the
//!   allowlist row does not remain vacuous.
//!
//! The restriction is per file, and does not look into how `sync_status.rs` uses
//! `ExposePlaceholders`. Comments and strings are masked with [`common::lex`] before looking
//! (writing the function name in an explanation is not made a violation).

mod common;

const PROCESS_MODE_SETTER: &str = "RtlSetProcessPlaceholderCompatibilityMode";
const THREAD_MODE_SETTER: &str = "RtlSetThreadPlaceholderCompatibilityMode";
const THREAD_MODE_ALLOWED: &str = "src/infrastructure/sync_status.rs";

/// The violation lines of the source `src` at `rel` (repository-relative, `/`-separated), and
/// whether the thread version was seen in the allowed file.
fn scan(rel: &str, src: &str) -> (Vec<String>, bool) {
    let code = common::lex(src).masked;
    let mut violations = Vec::new();
    let mut allowed_seen = false;
    for (byte, _) in code.match_indices(PROCESS_MODE_SETTER) {
        violations.push(format!(
            "{rel}:{}: {PROCESS_MODE_SETTER} (changes the compatibility mode of the whole process)",
            common::line_of(src, byte)
        ));
    }
    for (byte, _) in code.match_indices(THREAD_MODE_SETTER) {
        if rel == THREAD_MODE_ALLOWED {
            allowed_seen = true;
        } else {
            violations.push(format!(
                "{rel}:{}: {THREAD_MODE_SETTER} (outside {THREAD_MODE_ALLOWED})",
                common::line_of(src, byte)
            ));
        }
    }
    (violations, allowed_seen)
}

#[test]
fn placeholder_expose_is_confined_to_sync_status() {
    let mut violations = Vec::new();
    let mut allowed_seen = false;
    for path in common::rust_files() {
        let rel = common::rel(&path);
        if !rel.starts_with("src/") {
            continue;
        }
        let src = std::fs::read_to_string(&path).expect("read source");
        let (found, seen) = scan(&rel, &src);
        violations.extend(found);
        allowed_seen |= seen;
    }
    assert!(
        violations.is_empty(),
        "there are places that change the compatibility mode of placeholders. With expose, the\n\
         items of OneDrive / iCloud look like reparse points, and the recursive scans that stop at \
         is_reparse_point() silently drop the contents\n\
         (#2397):\n{}",
        violations.join("\n")
    );
    assert!(
        allowed_seen,
        "{THREAD_MODE_SETTER} is gone from {THREAD_MODE_ALLOWED}. Remove the allowlist row"
    );
}

/// Positive and negative cases of the decision itself. Fails when: a forbidden call is missed /
/// a name inside a comment or string is made a violation / the thread version in the allowed file
/// is made a violation.
#[test]
fn scan_flags_calls_but_not_comments_or_strings() {
    let calls = "fn f() {\n    unsafe { RtlSetProcessPlaceholderCompatibilityMode(2) };\n    \
                 unsafe { RtlSetThreadPlaceholderCompatibilityMode(2) };\n}\n";
    let (v, seen) = scan("src/domain/x.rs", calls);
    assert_eq!(v.len(), 2, "{v:?}");
    assert!(v[0].contains(":2:") && v[0].contains(PROCESS_MODE_SETTER));
    assert!(v[1].contains(":3:") && v[1].contains(THREAD_MODE_SETTER));
    assert!(!seen);

    let mentions = "// RtlSetProcessPlaceholderCompatibilityMode\n\
                    /// RtlSetThreadPlaceholderCompatibilityMode\n\
                    const S: &str = \"RtlSetProcessPlaceholderCompatibilityMode\";\n";
    assert_eq!(scan("src/domain/x.rs", mentions), (vec![], false));

    let thread = "fn g() { unsafe { RtlSetThreadPlaceholderCompatibilityMode(2) }; }\n";
    assert_eq!(scan(THREAD_MODE_ALLOWED, thread), (vec![], true));
}
