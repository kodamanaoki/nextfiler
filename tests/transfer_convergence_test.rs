//! Counts the **places that submit** a transfer job, and pins down the list of routes that bypass
//! the merge point (#1916).
//!
//! The pre-operation confirmation of copy / move (#1484) and the completion list (#1904) are placed
//! in the merge point of transfers, `FileOperationController::submit_transfer_with_policy`. This
//! shape avoids "if it is placed per entrance, a miss recurs every time an entrance is added"
//! (#1672), and the menu / keys, internal / external D&D, paste, bookmarks, #1412 and the retry of
//! #1904 all merge there.
//!
//! **The "entrance" and the "submission" of the merge point are separate functions** (#1957). The
//! pre-operation confirmation is a `MessageBoxW`, which can no longer be shown while holding
//! `&mut WindowState` (`tests/modal_dialog_borrow_test.rs`), so it was switched to posting. The
//! gatekeeper stays at the entrance (`submit_transfer_with_policy`) and the submission is on the
//! approved side (`submit_confirmed_transfer`) — the list below counts the **submission points**,
//! so the name of the latter is the one listed.
//!
//! **Even within the same "merge point", the place differs from gatekeeper to gatekeeper.** So that
//! whoever adds the next gatekeeper does not look in the wrong place, here is the current state,
//! confirmed by reading the implementation:
//!
//! - **#1448 (unattended mode) is on the side of the thin wrapper `submit_transfer`**. It resolves
//!   the setting there and passes the policy as an argument, so the retry that swaps the policy
//!   (#1904) **deliberately drops unattended mode** and calls `submit_transfer_with_policy`
//!   directly. There is a route that passes #1484 but not #1448.
//! - **#1319 (tag following) is a merge point per verb** (`submit_transfer` / `submit_delete` /
//!   `submit_single_rename` / `submit_batch_rename` / the submission of a duplicate). It is not
//!   only the merge point of transfers, so among the exceptions below the duplicate **already has
//!   its handling** (`docs/dev/specs/ui/tags.md`).
//!
//! **And "there is one merge point for transfers" turned out to be false.** #1484 wrote in the docs
//! that synchronization (#940) does not pass and left it at that, but when #1916 recounted the
//! submission points there were **3 routes that do not pass**, and the duplicate among them was not
//! written in the docs either (→ #1924 added the pre-operation confirmation to the submission
//! source). If someone who adds the next gatekeeper to the merge point does so without looking at
//! those 3 routes, the same setting has a different meaning route by route.
//!
//! **Being an exception does not mean no gatekeeper is needed.** The duplicate (#1924) still does
//! not pass the merge point, but only the pre-operation confirmation (#1484) was added to the
//! approval function of its submission source (`FileOperationController::confirm_duplicate`). What
//! this list pins down is only "where the submission points are", so **whether each gatekeeper is
//! needed or not is still decided by a person** — the comment on each line below records the result
//! of that decision.
//!
//! That is why this file **pins down the set of exceptions itself**. The test turns red when a
//! fourth one sprouts, so it does not pass until it is decided whether to "add it to the list" or
//! "move it to the merge point". The reason for the decision is in the comment at the top of the
//! body of `submit_transfer_with_policy` (the list) and at the submission point of each exception.
//!
//! # Why use a real Rust parser
//!
//! `grep` would also count the `request_copy_items` inside a doc comment, and conversely, for a
//! call wrapped over several lines, "the line that has the function name" and "the line of the
//! call" drift apart. The enclosing function must also be known — the exceptions are decided at the
//! granularity of "this function", not "this file", and a direct call from another function in the
//! same file should turn it red. With the AST of `syn`, both are obtained at once (the same
//! judgment as #1763, where the line-based one whiffed on a multi-line header).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use syn::visit::Visit;

/// The scan target. Every place that calls a `request_*` of `JobManager` is under it.
const SRC_DIR: &str = "src";

/// The methods of `JobManager` regarded as "submitting a transfer".
///
/// Only **what carries an existing real entity to another place the user chose** is listed. What is
/// listed and what is not is exactly the range the merge-point claim covers, so together with
/// [`NON_TRANSFER_REQUESTS`] it covers the whole.
const TRANSFER_REQUESTS: [&str; 7] = [
    "request_copy_items",
    // A copy, or its Redo, that also asks the job about the sources of its tagged files (#3461, #3466).
    "request_copy_items_probing",
    "request_move_items",
    // The same for a move (#3471) and its Undo / Redo (#3467).
    "request_move_items_probing",
    "request_duplicate_items",
    // The same for a duplicate (#3465, #3466).
    "request_duplicate_items_probing",
    "request_sync_apply",
];

/// The `request_*`s that are not transfers. **All of them are listed, each with its reason.**
///
/// Together with [`TRANSFER_REQUESTS`] it covers the `request_*`s that `JobManager` has in a form
/// callable from outside, and [`every_job_request_is_classified`] checks it against the
/// implementation. **Whoever adds a new `request_*` does not get through without classifying it
/// into one of the two** — with only 4 hard-coded spellings, the check of the submission points
/// would silently pass a new transfer-type job when it sprouts (and then the claim of this check,
/// "it turns red when a fourth one sprouts", would be a lie).
const NON_TRANSFER_REQUESTS: [&str; 55] = [
    // Only read or resolve, and create nothing.
    "request_cancel",
    "request_list_directory",
    "request_tree_expansion",
    "request_tree_expansion_custom",
    "request_role_resolve",
    // A full scan to sort by a metadata column (#1385). Only reads properties and carries nothing.
    "request_metadata_scan",
    "request_sort",
    "request_apply_view_props",
    "request_preview",
    // Reading the metadata of the Details tab (#1507). Only reads properties and carries nothing.
    "request_info_metadata",
    // Reading where a link points and the names of a hard link (#3373). Read-only.
    "request_info_links",
    "request_file_hashes",
    // Verify with a checksum file (#1391). Only reads the file the checksums are written in.
    "request_verify_checksums",
    "request_folder_size",
    "request_duplicate_scan",
    // The pre-confirmation scan of a conditional delete (#2240). Read-only, carries nothing.
    "request_filtered_delete_scan",
    "request_resolve_shortcut",
    "request_resolve_duplicate_name",
    "request_sync_scan",
    // Create in place, or change a name or attributes. There is no destination to carry to.
    "request_create_dir",
    // Batch folder creation (#1365). Only creates and has no destination to carry to (the plural
    // version of `request_create_dir`).
    "request_create_dirs",
    "request_create_file",
    "request_create_from_template",
    // Batch file creation (#2678). Only creates in place and has no destination to carry to.
    "request_create_files_from_template",
    "request_rename",
    "request_rename_probing",
    "request_batch_rename",
    "request_batch_rename_probing",
    "request_change_attributes",
    "request_update_timestamps",
    // Only removes `Zone.Identifier` (#1373). Like an attribute change, it rewrites the target
    // itself and has no destination to carry to.
    "request_unblock_items",
    // Deletion. Has no destination, and the confirmation is handled by the gatekeeper on the
    // `submit_delete` side (the 2 kinds of deletion of #1484).
    "request_delete_items",
    "request_delete_items_permanently",
    // The normal deletion the user chose (#1434). On a storage without a Recycle Bin it carries to
    // the set-aside folder, but that destination is the set-aside folder the app decides, and there
    // is no destination the user chooses (the deletion confirmation is the same gatekeeper).
    "request_delete_items_to_virtual_trash",
    // Undo of link creation (#2369). Only sends the created link to the Recycle Bin, and like a
    // deletion it has no destination and carries nothing.
    "request_undo_create_links",
    // Restore from the Recycle Bin. The destination is "where it was", and there is no new
    // destination the user chooses.
    "request_restore_items",
    "request_restore_all_items",
    // Revert from the Virtual Trash (the Undo of a deletion, #1434). It copies internally, but the
    // destination is the recorded "where it was", and there is no new destination the user chooses
    // (the same as the 2 above).
    "request_restore_virtual_trash",
    // Permanent deletion of the set-aside items of the Virtual Trash (#2714). Only removes what is
    // inside the set-aside folder and carries nothing.
    "request_discard_virtual_trash",
    // Only creates a reference (`.lnk`) without carrying the real entity. The source neither grows
    // nor shrinks.
    "request_create_shortcuts",
    // Same as above. A link (symbolic / hard / junction, #1342) also only creates a reference that
    // points at the source, and the source neither grows nor shrinks. A name collision at the
    // destination is handled by the same `ConflictResolver` as copy, but that is not "carrying"
    // (outside the target of the pre-transfer confirmation #1484).
    "request_create_links",
    // Redo of link creation. The same job as `request_create_links`, differing only in the Undo
    // guidance on failure (#2365). The reason it carries nothing is the same.
    "request_redo_create_links",
    // The output destination is the current folder, and before it runs an input dialog for the
    // name / output always appears and doubles as the approval (the same reason that
    // `configuration.md` 1.19 puts no dedicated toggle on compress / extract).
    "request_compress_items",
    "request_extract_items",
    "request_split_file",
    "request_join_files",
    // Creating a checksum file (#1391). Only reads the selected files and creates a new checksum
    // file at the current location — does not carry the real entity to another place (the same
    // judgment as split / join).
    "request_create_checksum",
    // Analysis and conversion of the character encoding and line endings of a text (#1369).
    // Analysis only reads, and conversion rewrites the selected file in place (the original is kept
    // as `.bak`) — neither carries the real entity to another place.
    "request_analyze_text",
    "request_convert_text",
    // Rotating an image file (#2016). Rotates the selected image in place and writes it back (an
    // atomic replacement) — does not carry the real entity to another place.
    "request_rotate_images",
    // The output destination is explicitly chosen by the user in a save dialog, which doubles as
    // the input before running (#1366). The scan target is an existing real entity, but all that is
    // written out is one new file, and the selected real entity itself is not carried to another
    // place (the same judgment as compress / extract).
    "request_export_list",
    // Copying a folder structure (#1365). Only collects the names of the folders underneath and
    // puts them on the clipboard — read-only, and does not carry the real entity.
    "request_copy_dir_tree",
    // Content comparison of the folder comparison marks (#1349). Read-only; only checks whether the
    // contents of a group match — the result only feeds the mark judgment, and no real entity is
    // carried.
    "request_content_compare",
    // Fetch for the diff tool (#1382). Reads a remote file and only writes it into a temporary
    // folder the app decides — the user does not choose a destination, and the original real entity
    // neither grows nor shrinks (a copy for viewing).
    "request_diff_fetch",
    // Fetch for editing (#1458). The same fetch as `request_diff_fetch`, only writing into a
    // temporary folder the app decides — the original real entity neither grows nor shrinks.
    "request_edit_fetch",
    // Fetch for opening (#2880). The same fetch as `request_diff_fetch`, only writing a read-only
    // copy into a temporary folder the app decides — the original real entity neither grows nor
    // shrinks.
    "request_open_fetch",
    // Write-back of an edit (#1458). Overwrites **the edited item itself** (the path / ID used for
    // the fetch) with the copy of the temporary copy. It does not carry a real entity to another
    // place the user chose; it only replaces the contents of the one item that was open, and
    // looking up the destination again by name would itself be wrong (it would break a different
    // real entity with a file of the same name on Google Drive, review P1 of PR#2568). The
    // confirmation belongs to the dedicated write-back dialog.
    "request_edit_write_back",
];

/// The whole of `(file, enclosing function, method)` that may submit a transfer.
///
/// The first 2 lines are the **merge point**, and the rest are the **exceptions that bypass the
/// merge point**. The reasons are written in the comment at each submission point, so they are not
/// put here (writing them in 2 places would let only one go stale).
const ALLOWED_SUBMISSIONS: [(&str, &str, &str); 8] = [
    // The merge point (#1484). Every copy / move the user triggers comes to
    // `submit_transfer_with_policy`. **Only the submission is in `submit_confirmed_transfer`** —
    // the pre-operation confirmation is a `MessageBoxW` and became something opened by posting
    // (#1957), so "before asking" and "approved" were separated. The gatekeeper stays on the
    // `submit_transfer_with_policy` side, and the approved side has none (the same shape as the
    // duplicate #1942 having only the submission in `submit_duplicate`).
    (
        "src/presentation/windows/window_state/file_operation_controller/operations.rs",
        "submit_confirmed_transfer",
        "request_copy_items_probing",
    ),
    (
        "src/presentation/windows/window_state/file_operation_controller/operations.rs",
        "submit_confirmed_transfer",
        "request_move_items_probing",
    ),
    // An exception (duplicate #1427). A separate command whose destination is fixed to the current
    // folder, and what it carries is not `(sources, dest)` but a new name per item. Only the
    // pre-operation confirmation was added to the submission source (#1924). The name input dialog
    // is opened by posting, so the submission is in `submit_duplicate`, called from the delivery
    // destination (#1942).
    (
        "src/presentation/windows/window_state/file_operation_controller/operations.rs",
        "submit_duplicate",
        "request_duplicate_items_probing",
    ),
    // An exception (folder synchronization #940). Decided to be a permanent exception (#1916). The
    // preview is opened by posting, so the submission is in `open_preview` of the delivery
    // destination (#1942).
    (
        "src/presentation/windows/window_state/folder_sync_controller.rs",
        "open_preview",
        "request_sync_apply",
    ),
    // An exception (Undo / Redo #560). The rollback of an operation the user has already answered
    // once.
    (
        "src/presentation/windows/window_state/undo_controller.rs",
        "submit_reverse",
        "request_move_items_probing",
    ),
    (
        "src/presentation/windows/window_state/undo_controller.rs",
        "submit_forward",
        "request_copy_items_probing",
    ),
    (
        "src/presentation/windows/window_state/undo_controller.rs",
        "submit_forward",
        "request_duplicate_items_probing",
    ),
    (
        "src/presentation/windows/window_state/undo_controller.rs",
        "submit_forward",
        "request_move_items_probing",
    ),
];

/// The submission points of transfer jobs are only the merge point and the **written-out
/// exceptions**.
#[test]
fn every_transfer_submission_is_the_convergence_point_or_a_written_exception() {
    let found = collect_submissions();
    let allowed: BTreeSet<Submission> = ALLOWED_SUBMISSIONS
        .iter()
        .map(|(file, function, method)| Submission {
            file: (*file).into(),
            function: (*function).into(),
            method: (*method).into(),
        })
        .collect();

    let unexpected: Vec<String> = found.difference(&allowed).map(Submission::render).collect();
    let missing: Vec<String> = allowed.difference(&found).map(Submission::render).collect();

    assert!(
        unexpected.is_empty(),
        "The routes that submit a transfer job directly have increased (#1916).\n\
         Move them to the merge point `submit_transfer_with_policy`, or if they cannot be moved,\n\
         (1) write the reason at that submission point, (2) add them to the list at the top of the \
         body of `submit_transfer_with_policy`,\n\
         and (3) add them to `ALLOWED_SUBMISSIONS`. **Routes where the gatekeepers placed at the \
         merge point do not apply increase**,\n\
         so also decide whether each existing gatekeeper (pre-operation confirmation #1484 / \
         unattended mode #1448 / tag following #1319 / completion list #1904)\n\
         is needed.\n{}",
        unexpected.join("\n")
    );
    assert!(
        missing.is_empty(),
        "A submission point listed in `ALLOWED_SUBMISSIONS` was not found (#1916).\n\
         If you renamed a function or folded a route, also fix the list at the top of the body of \
         `submit_transfer_with_policy`\n\
         and the comment at the submission point — **if only the list goes stale, the next person \
         who adds a gatekeeper\n\
         counts a route that does not exist**.\n{}",
        missing.join("\n")
    );
}

/// Every `request_*` of `JobManager` is **classified, without exception**.
///
/// Without this, the check above reacts only to the 4 hard-coded spellings — if a new transfer-type
/// job is added as a `request_*`, it stays green even when a fourth route bypassing the merge point
/// appears. If the whole set is mirrored here, adding a single `request_*` does not pass the test
/// until it is decided "is this a transfer?".
#[test]
fn every_job_request_is_classified() {
    const JOB_MANAGER: &str = "src/application/job_manager.rs";

    let text = fs::read_to_string(JOB_MANAGER).expect("job_manager.rs should be readable");
    let ast = syn::parse_file(&text).expect("job_manager.rs should be parseable as Rust");
    let mut declared = DeclaredRequests {
        names: BTreeSet::new(),
        in_trait_impl: false,
    };
    declared.visit_file(&ast);

    let classified: BTreeSet<String> = TRANSFER_REQUESTS
        .iter()
        .chain(NON_TRANSFER_REQUESTS.iter())
        .map(|s| (*s).to_string())
        .collect();

    assert_eq!(
        classified.len(),
        TRANSFER_REQUESTS.len() + NON_TRANSFER_REQUESTS.len(),
        "the same spelling is duplicated in the 2 classification tables"
    );

    // **Print only the difference.** Lining up two sets of 34 does not show which one increased.
    let unclassified: Vec<&String> = declared.names.difference(&classified).collect();
    let stale: Vec<&String> = classified.difference(&declared.names).collect();

    assert!(
        unclassified.is_empty(),
        "`JobManager` has a `request_*` that is not classified (#1916): {unclassified:?}\n\
         Put it into either `TRANSFER_REQUESTS` (carries an existing real entity to another place \
         the user chose)\n\
         or `NON_TRANSFER_REQUESTS` (anything else; add the reason).\n\
         For a transfer, `ALLOWED_SUBMISSIONS` will also have to answer whether its submission \
         point\n\
         passes the merge point `submit_transfer_with_policy`."
    );
    assert!(
        stale.is_empty(),
        "The classification tables still have a `request_*` that the implementation does not have \
         (#1916): {stale:?}\n\
         If it was removed or renamed, take it out of the tables too."
    );
}

/// The scan looks at **production code only**.
///
/// If a separate `#[cfg(test)]` file is left in, `ALLOWED_SUBMISSIONS` turns red just because a
/// test calls `request_*` directly, and fixing it as instructed puts a line of test code in the
/// exception list. The exclusion relies on the spelling of file names, so it is **pinned with
/// real files** — if the way names are given changes, this fails and we notice.
#[test]
fn the_scan_covers_production_code_only() {
    let files: BTreeSet<String> = rust_sources(Path::new(SRC_DIR))
        .into_iter()
        .map(|p| p.display().to_string().replace('\\', "/"))
        .collect();

    for included in [
        "src/presentation/windows/window_state/folder_sync_controller.rs",
        "src/presentation/windows/window_state/transfer_report_controller.rs",
        "src/application/job_manager.rs",
    ] {
        assert!(
            files.contains(included),
            "production code dropped out of the scan: {included}"
        );
    }
    // One for each of the 3 ways of placing them (`<module>/tests.rs` / `*_tests.rs` / a `*_test/`
    // directory).
    for excluded in [
        "src/domain/virtual_path/tests.rs",
        "src/presentation/windows/window_state/transfer_report_controller_tests.rs",
        "src/application/job_manager_test/folder_sync_tests.rs",
    ] {
        assert!(
            !files.contains(excluded),
            "a separate `#[cfg(test)]` file is in the scan: {excluded}"
        );
    }
}

/// The merge point **really exists in the real tree, exactly one** (the counterpart that keeps the
/// "always true" of #1663 from being produced).
///
/// The test above looks only at the equality of sets, so even when the collection picks up nothing
/// it turns red as "`ALLOWED_SUBMISSIONS` is all missing", which **looks as if the routes
/// vanished**. This test takes charge of that distinction, and if nothing is picked up, `left: {}`
/// is printed.
///
/// A misspelled method name makes the sample test below (which feeds a fixed sample) fail directly
/// — by measurement, when all 4 of `TRANSFER_REQUESTS` were misspelled, the sample failed with
/// `left: []`. This test turns red by itself when the sample passes but the real tree is **missed**
/// (when the exclusion conditions of `rust_sources` or the path normalization leave out the real
/// code), which the sample cannot measure.
#[test]
fn the_convergence_point_is_the_only_place_that_submits_a_plain_transfer() {
    let submitters: BTreeSet<String> = collect_submissions()
        .into_iter()
        .filter(|s| {
            [
                "request_copy_items",
                "request_copy_items_probing",
                "request_move_items",
                "request_move_items_probing",
            ]
            .contains(&s.method.as_str())
        })
        .filter(|s| !s.file.ends_with("undo_controller.rs"))
        .map(|s| s.function)
        .collect();

    // Each verb is looked at by itself: with only one of them picked up, the set of functions would
    // be the same (#3466).
    let at_merge_point: BTreeSet<String> = collect_submissions()
        .into_iter()
        .filter(|s| s.function == "submit_confirmed_transfer")
        .map(|s| s.method)
        .collect();
    assert_eq!(
        at_merge_point,
        BTreeSet::from([
            "request_copy_items_probing".to_string(),
            "request_move_items_probing".to_string()
        ]),
    );
    assert_eq!(
        submitters,
        BTreeSet::from(["submit_confirmed_transfer".to_string()]),
        "Only the one merge point submits a plain copy / move (except the return transfer of an \
         Undo). The entrance of the merge point is `submit_transfer_with_policy`, and only the \
         submission is on the approved side (#1957)"
    );
}

/// It is **not missed because of how it is written**, measured directly with samples that line up
/// the ways of writing.
///
/// Even if the real tree has no such form now, this pins it down so that the next one added is not
/// dropped. A line-based implementation would fail on at least one of a call wrapped over several
/// lines and the false positive of a doc comment.
#[test]
fn the_parser_finds_calls_regardless_of_how_they_are_written() {
    const SAMPLE: &str = r#"
        impl C {
            /// `jm.request_copy_items(...)` inside a doc is not a call.
            fn one_liner(&self) {
                jm.request_copy_items(a, b, c, d, e);
            }

            fn wrapped(&self) {
                // A call wrapped across several lines.
                self.jobs()
                    .request_move_items(
                        a,
                        b,
                    );
            }

            fn inside_a_closure(&self) {
                // Even in a closure, it counts under the name of the enclosing **function**.
                with_jm(|jm| jm.request_sync_apply(plan));
            }

            fn nested_fn(&self) {
                fn inner(jm: &J) {
                    jm.request_duplicate_items(items);
                }
            }

            fn ufcs(&self) {
                // Fully qualified. It becomes an `ExprCall`, not a method call.
                JobManager::request_copy_items(&jm, a, b);
            }

            fn ufcs_fully_qualified(&self) {
                <JobManager>::request_move_items(&jm, a);
                crate::application::job_manager::JobManager::request_sync_apply(&jm, plan);
            }

            fn not_a_transfer(&self) {
                jm.request_restore_items(paths);
                // Not counted either (a different method whose name is merely similar).
                jm.request_copy_items_later(a);
            }
        }
    "#;

    let found: Vec<String> = parse_submissions(SAMPLE, Path::new("sample.rs"))
        .into_iter()
        .map(|s| format!("{}:{}", s.function, s.method))
        .collect();

    assert_eq!(
        found,
        vec![
            "inner:request_duplicate_items",
            "inside_a_closure:request_sync_apply",
            "one_liner:request_copy_items",
            "ufcs:request_copy_items",
            "ufcs_fully_qualified:request_move_items",
            "ufcs_fully_qualified:request_sync_apply",
            "wrapped:request_move_items",
        ],
        "it should pick up a one-liner, several lines, one inside a closure, a nested function and \
         fully qualified calls (3 forms), and should not pick up a doc comment or a different name"
    );
}

/// A `request_*` callable from outside enters the classification **regardless of how its
/// visibility is written and what kind of impl it is in**. Only a private one in an inherent impl
/// is dropped.
///
/// Looking at `Visibility::Public` alone misses the `pub(crate)` family, and treating `Inherited`
/// uniformly as private misses the methods of a trait impl. Both are forms in which "adding a new
/// transfer in that form silently loosens the check". The real tree has no such form now, so it is
/// pinned with a sample.
#[test]
fn requests_are_declared_regardless_of_how_they_are_exposed() {
    const SAMPLE: &str = r#"
        impl JobManager {
            pub fn request_public(&self) {}
            pub(crate) fn request_crate(&self) {}
            pub(super) fn request_super(&self) {}
            pub(in crate::application) fn request_in_path(&self) {}
            fn request_private(&self) {}
            pub fn submit_something(&self) {}
        }

        // A method of a trait impl cannot be given a visibility (the syntax does not allow it, so
        // it is always `Inherited`), but it can be called from wherever the trait is visible.
        impl JobRequests for JobManager {
            fn request_via_trait(&self) {}
        }
    "#;

    let ast = syn::parse_file(SAMPLE).expect("the sample should be parseable");
    let mut declared = DeclaredRequests {
        names: BTreeSet::new(),
        in_trait_impl: false,
    };
    declared.visit_file(&ast);

    assert_eq!(
        declared
            .names
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec![
            "request_crate",
            "request_in_path",
            "request_public",
            "request_super",
            "request_via_trait",
        ],
        "it should drop only a private one in an inherent impl, and put restricted-public ones and \
         trait impls into the classification"
    );
}

/// One place that submits a transfer.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Submission {
    /// The path relative to the repository root (separated by `/`).
    file: String,
    /// The name of the enclosing function.
    function: String,
    /// The `request_*` that was called.
    method: String,
}

impl Submission {
    fn render(&self) -> String {
        format!(
            "  {}: `{}` calls `{}`",
            self.file, self.function, self.method
        )
    }
}

fn collect_submissions() -> BTreeSet<Submission> {
    let mut out = BTreeSet::new();
    for file in rust_sources(Path::new(SRC_DIR)) {
        let text = fs::read_to_string(&file).expect("the source should be readable");
        out.extend(parse_submissions(&text, &file));
    }
    out
}

/// Picks up, from the AST of `syn`, the method calls of `TRANSFER_REQUESTS` per enclosing function.
///
/// **A syntax error is not skipped silently.** If a file that cannot be read were skipped, a new
/// submission point that entered that file would vanish from the scan target and stay green.
fn parse_submissions(text: &str, file: &Path) -> Vec<Submission> {
    let ast = syn::parse_file(text)
        .unwrap_or_else(|e| panic!("{} cannot be parsed as Rust: {e}", file.display()));
    let mut visitor = SubmissionVisitor {
        file: file.display().to_string().replace('\\', "/"),
        stack: Vec::new(),
        found: Vec::new(),
    };
    visitor.visit_file(&ast);
    visitor.found.sort();
    visitor.found
}

struct SubmissionVisitor {
    file: String,
    /// The names of the enclosing functions (stacked as deep as the nesting goes).
    stack: Vec<String>,
    found: Vec<Submission>,
}

impl SubmissionVisitor {
    fn in_function<F: FnOnce(&mut Self)>(&mut self, name: String, body: F) {
        self.stack.push(name);
        body(self);
        self.stack.pop();
    }
}

impl<'ast> Visit<'ast> for SubmissionVisitor {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        let name = node.sig.ident.to_string();
        self.in_function(name, |v| syn::visit::visit_item_fn(v, node));
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        let name = node.sig.ident.to_string();
        self.in_function(name, |v| syn::visit::visit_impl_item_fn(v, node));
    }

    /// Does not walk into a `#[cfg(test)]` module. It is natural for tests to call `request_*`
    /// directly, and counting them would swell the exception list for the convenience of the tests.
    /// **Only the routes of production code are pinned down.**
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        if node.attrs.iter().any(is_cfg_test) {
            return;
        }
        syn::visit::visit_item_mod(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        syn::visit::visit_expr_method_call(self, node);
        self.note(&node.method.to_string());
    }

    /// **Fully qualified calls are picked up too.** `JobManager::request_copy_items(&jm, …)` /
    /// `<JobManager>::request_copy_items(…)` are an `ExprCall`, not a method call, so looking only
    /// at `ExprMethodCall` would stay green even if a fourth route bypassing the merge point were
    /// added (`tests/common/fn_scan.rs` stepped into the same hole in the mutation check of #1896).
    ///
    /// The check is on **only the last segment of the path**. The earlier segments vary with how it
    /// is written, such as `crate::…::JobManager`, so looking that far would fail on a variation in
    /// writing.
    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        syn::visit::visit_expr_call(self, node);

        if let syn::Expr::Path(path) = node.func.as_ref()
            && let Some(last) = path.path.segments.last()
        {
            self.note(&last.ident.to_string());
        }
    }
}

impl SubmissionVisitor {
    /// If the called name is a submission of a transfer, record it together with the enclosing
    /// function.
    fn note(&mut self, method: &str) {
        if !TRANSFER_REQUESTS.contains(&method) {
            return;
        }
        // It does not appear in a top-level `const` initializer or the like, but outside a function
        // there is no way to count it, so it is dropped (if one is found, it appears in the list as
        // `<outside a function>` and turns red).
        let function = self
            .stack
            .last()
            .cloned()
            .unwrap_or_else(|| "<outside a function>".into());
        self.found.push(Submission {
            file: self.file.clone(),
            function,
            method: method.to_string(),
        });
    }
}

/// The spellings of the `request_*`s that `JobManager` has in a form callable from outside.
///
/// What is dropped is **only a private one in an inherent impl**. If this is looked at too
/// narrowly, a new transfer request added with that visibility does not enter `declared` — so
/// classification is not demanded either, and since it is not in `TRANSFER_REQUESTS` it does not
/// show up in the scan of calls — and the contract "a new `request_*` does not pass without being
/// classified" **slips through twice**. It was too narrow twice in the past:
///
/// - With `Visibility::Public` alone, `pub(crate)` / `pub(super)` / `pub(in …)` slip through.
///   The presentation layer is in the same crate, so it can submit even with `pub(crate)`.
/// - Treating `Visibility::Inherited` uniformly as private, **the methods of a trait impl slip
///   through**. A visibility qualifier cannot be written on a trait impl (it cannot be attached
///   syntactically) and is always `Inherited`, but if it implements a public trait, it can be
///   called from wherever the trait is visible.
///
/// So it follows `ItemImpl::trait_`, carries along whether it is an inherent impl or a trait impl,
/// and drops **only the `Inherited` of an inherent impl**. An error on the side of picking up more
/// only turns red with "classify it", while an error on the side of picking up less silently
/// loosens.
#[derive(Debug, PartialEq, Eq)]
struct DeclaredRequests {
    names: BTreeSet<String>,
    /// Whether the `impl` being walked now is a trait impl.
    in_trait_impl: bool,
}

impl<'ast> Visit<'ast> for DeclaredRequests {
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
        let name = node.sig.ident.to_string();
        if name.starts_with("request_") {
            self.names.insert(name);
        }
    }

    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        if node.attrs.iter().any(is_cfg_test) {
            return;
        }
        syn::visit::visit_item_mod(self, node);
    }
}

fn is_cfg_test(attr: &syn::Attribute) -> bool {
    if !attr.path().is_ident("cfg") {
        return false;
    }
    let mut found = false;
    let _ = attr.parse_nested_meta(|meta| {
        found |= meta.path.is_ident("test");
        Ok(())
    });
    found
}

/// Collects the **production-code** `.rs` files under `dir`.
///
/// The form in which `#[cfg(test)]` is placed in a **separate file** has the attribute on the
/// parent's `mod` declaration, so it cannot be dropped by [`SubmissionVisitor::visit_item_mod`]
/// above. The calls there are not submission points of production code, so **all 3 ways of placing
/// them actually used in this repository** are excluded by name (measured: 14 of
/// `<module>/tests.rs`, 14 of `*_tests.rs`, and 1 `*_test/` directory). If one is left in,
/// `ALLOWED_SUBMISSIONS` turns red just because a test calls `request_copy_items` directly, and
/// fixing it as instructed puts **a line of test code in the exception list** — exactly the state
/// this wanted to avoid, "the exception list swells for the convenience of the tests".
///
/// It is not shared with the scanner of `tests/common/fn_scan.rs`. That one is limited to
/// `src/presentation`, exists to build the closure of calls, and does no exclusion — merging two
/// things with different purposes into one would let the convenience of one (the test exclusion
/// here) silently narrow the scan range of the other.
fn rust_sources(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let entries =
        fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("a directory entry").path();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if path.is_dir() {
            if name.ends_with("_test") || name.ends_with("_tests") {
                continue;
            }
            out.extend(rust_sources(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            if name == "tests.rs" || name.ends_with("_tests.rs") || name.ends_with("_test.rs") {
                continue;
            }
            out.push(path);
        }
    }
    out
}
