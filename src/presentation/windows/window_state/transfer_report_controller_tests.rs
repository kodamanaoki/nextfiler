//! Unit tests for building the list rows and for making the material for a retry (#1904).
//!
//! Both are split out as pure functions that can be measured without building Win32 controls or
//! jobs.

use super::*;
use crate::domain::file_system::SubtreeFilter;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use std::path::PathBuf;

fn fs() -> Arc<dyn FileSystem> {
    Arc::new(LocalFileSystem::new())
}

fn top(path: &str) -> TransferSource {
    let path = PathBuf::from(path);
    TransferSource {
        dest_name: None,
        descend: None,
        subtree: None,
        name: path.file_name().unwrap().to_string_lossy().into_owned(),
        path,
        fs: fs(),
        rel_dir: Vec::new(),
    }
}

fn labels() -> ReportLabels<'static> {
    ReportLabels {
        skipped: "スキップ",
        failed: "失敗",
        unknown: "不明",
        not_attempted: "未試行",
        mismatch: "不一致",
        unreadable: "検証できず",
        not_verified: "未検証",
    }
}

/// A mark showing that it went through the resolver. **Do not use a message key as an expected
/// value** — `fl!` returns the key only when the loader is uninitialized, so an expectation that
/// hard-codes the key fails if a test that calls `i18n::init` runs first in the same binary
/// (`i18n_key_expectation_test` forbids it).
const RESOLVED: &str = "<解決器を通った>";

/// Resolution of the detail for tests. The translated text itself is not looked at — all that is
/// wanted is "whether `Localized` is handed to the resolver or turned into a string".
fn detail_of(detail: &FailureDetail) -> String {
    match detail {
        FailureDetail::Raw(text) => text.clone(),
        FailureDetail::Localized { .. } => RESOLVED.to_string(),
    }
}

fn rows_of(unfinished: &[UnfinishedItem]) -> Vec<ReportRow> {
    report_rows(unfinished, &labels(), &detail_of)
}

fn skipped(path: &str) -> UnfinishedItem {
    UnfinishedItem::from_path(PathBuf::from(path), UnfinishedKind::Skipped)
}

fn failed(path: &str, detail: &str) -> UnfinishedItem {
    UnfinishedItem::from_path(
        PathBuf::from(path),
        UnfinishedKind::Failed {
            detail: FailureDetail::Raw(detail.to_string()),
        },
    )
}

/// Each of the 3 verification kinds is a "verification row", and is the ground for switching the
/// heading. With only the miss kinds (`Skipped` / `Failed` / `Unknown`), the heading stays the
/// conventional one.
///
/// Fails when: one of the 3 kinds is left uncounted, or a miss kind is counted as a verification
/// row.
#[test]
fn has_verify_rows_is_true_for_each_verify_kind_only() {
    let item = |kind| UnfinishedItem::from_path(PathBuf::from("C:\\a.txt"), kind);
    for kind in [
        UnfinishedKind::VerifyMismatch,
        UnfinishedKind::VerifyUnreadable {
            detail: FailureDetail::Raw("x".to_string()),
        },
        UnfinishedKind::NotVerified,
    ] {
        assert!(has_verify_rows(&[skipped("C:\\b.txt"), item(kind)]));
    }
    assert!(!has_verify_rows(&[
        skipped("C:\\a.txt"),
        failed("C:\\b.txt", "d"),
        item(UnfinishedKind::Unknown),
    ]));
    assert!(!has_verify_rows(&[]));
}

// ─── Building the rows ───────────────────────────────────────────────────

/// The name and **the source's parent folder** appear in separate columns. With the name alone,
/// when several leaves with the same name line up, it does not settle which one is meant
/// (`a\readme.txt` and `b\readme.txt` look like the same row).
#[test]
fn rows_carry_the_parent_folder_so_same_named_leaves_stay_distinct() {
    let rows = rows_of(&[
        skipped(r"C:\src\a\readme.txt"),
        skipped(r"C:\src\b\readme.txt"),
    ]);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].name, "readme.txt");
    assert_eq!(rows[1].name, "readme.txt");
    assert_ne!(
        rows[0].location, rows[1].location,
        "leaves with the same name can be told apart by the source"
    );
    assert_eq!(rows[0].location, r"C:\src\a");
}

/// **The display name is taken from `UnfinishedItem::name`.** With flat-id kinds
/// (`gdrive://{id}`) `file_name()` returns the id, so deriving it from the path would line up ids
/// in the list's name column.
#[test]
fn the_name_comes_from_the_item_not_from_the_path() {
    let item = UnfinishedItem {
        src: PathBuf::from("gdrive://1A2b3C4d5E"),
        name: "見積書.xlsx".to_string(),
        top_src: PathBuf::from("gdrive://1A2b3C4d5E"),
        rel_dir: Vec::new(),
        kind: UnfinishedKind::Skipped,
        landed_name: None,
    };
    let rows = rows_of(&[item]);
    assert_eq!(
        rows[0].name, "見積書.xlsx",
        "show the name the enumeration returned, not the id"
    );
}

/// **The "Location" of a flat-id kind is left empty.** The parent is also an id, so showing it
/// would only give an unreadable fragment like `gdrive:/`, which does not help tell items with
/// the same name apart.
#[test]
fn a_flat_id_source_has_no_meaningful_location() {
    let item = UnfinishedItem {
        src: PathBuf::from("gdrive://1A2b3C4d5E"),
        name: "見積書.xlsx".to_string(),
        top_src: PathBuf::from("gdrive://1A2b3C4d5E"),
        rel_dir: Vec::new(),
        kind: UnfinishedKind::Skipped,
        landed_name: None,
    };
    let rows = rows_of(&[item]);
    assert_eq!(
        rows[0].location, "",
        "do not show the remnant of the scheme as the location: {:?}",
        rows[0].location
    );
}

/// **A drive root keeps its "Location".** `C:\` properly says "where it was", so it must not be
/// left empty as a flat-id kind is.
#[test]
fn a_drive_root_keeps_its_location() {
    let rows = rows_of(&[skipped(r"C:\stray.txt")]);
    assert_eq!(rows[0].location, r"C:\");
}

/// **Skipped and failed do not share one wording.** If they were folded together, a result that
/// is just what the user chose (skipped) and a problem that should be fixed (failed) could no
/// longer be told apart in the list.
#[test]
fn skipped_and_failed_do_not_share_a_label() {
    let rows = rows_of(&[
        skipped(r"C:\src\kept.txt"),
        failed(r"C:\src\locked.txt", "プロセスが使用中です"),
    ]);
    assert_eq!(rows[0].reason, "スキップ");
    assert_eq!(rows[1].reason, "失敗");
    assert_ne!(rows[0].reason, rows[1].reason);
}

/// The detail of a failure stays on the row. **A skip gets no detail** — its reason is the policy
/// itself, and there is no additional explanation like an OS error message.
#[test]
fn only_failures_carry_a_detail() {
    let rows = rows_of(&[
        skipped(r"C:\src\kept.txt"),
        failed(r"C:\src\locked.txt", "プロセスが使用中です"),
    ]);
    assert!(rows[0].detail.is_empty());
    assert_eq!(rows[1].detail, "プロセスが使用中です");
}

/// An item left because of another one in the same transfer (#3388) is a skip with an explanation.
///
/// Fails when: the row looks like an ordinary skip, which the user may not have chosen.
#[test]
fn an_item_with_the_name_of_another_one_explains_the_skip() {
    let rows = rows_of(&[UnfinishedItem::from_path(
        PathBuf::from(r"C:\src\a.txt"),
        UnfinishedKind::SameNameInTransfer,
    )]);
    assert_eq!(rows[0].reason, "スキップ");
    assert_eq!(rows[0].detail, RESOLVED);
}

/// **A reason that can be translated goes through the resolver.** If it were collapsed with
/// `to_string()` here, the `Display` of `AppError` (a developer-facing string fixed in English)
/// would appear as it is on the ja screen (#1652).
#[test]
fn a_localizable_reason_goes_through_the_resolver() {
    let error = crate::domain::error::AppError::OperationCancelled;
    let item = UnfinishedItem::from_path(
        PathBuf::from(r"C:\src\denied.txt"),
        UnfinishedKind::Failed {
            detail: FailureDetail::of(&error),
        },
    );
    let rows = rows_of(&[item]);
    assert_eq!(
        rows[0].detail, RESOLVED,
        "it was turned into a string without being handed to the resolver"
    );
    assert_ne!(
        rows[0].detail,
        error.to_string(),
        "`Display` (fixed in English) is shown as it is"
    );
}

/// The key that [`FailureDetail::of`] carries is `AppError`'s own mapping. This confirms that
/// **the mapping is not enumerated again**, and the expected value is taken from `message_key()`
/// rather than hard-coding the key.
#[test]
fn a_failure_detail_carries_the_errors_own_key() {
    let error = crate::domain::error::AppError::OperationCancelled;
    match FailureDetail::of(&error) {
        FailureDetail::Localized { key, .. } => assert_eq!(key, error.message_key()),
        other => panic!("a translatable reason must be built from `AppError`: {other:?}"),
    }
}

/// "Unknown" has its own heading. **It is not folded into skipped** — unlike a skip, which can be
/// said for sure not to have been carried, here it is not known whether it was carried
/// (existing != arriving).
#[test]
fn unknown_is_not_folded_into_skipped() {
    let rows = rows_of(&[UnfinishedItem::from_path(
        PathBuf::from(r"C:\src\pending.txt"),
        UnfinishedKind::Unknown,
    )]);
    assert_eq!(rows[0].reason, "不明");
}

/// "Not attempted" (#2632) has its own heading. Folding it into "Failed" would make it look as if
/// this item itself had a problem, and folding it into "Unknown" would make it look as if it
/// could not be asserted although it is certain that it was not carried.
#[test]
fn not_attempted_has_its_own_label() {
    let rows = rows_of(&[UnfinishedItem::from_path(
        PathBuf::from(r"C:\src\dir\a.txt"),
        UnfinishedKind::NotAttempted,
    )]);
    assert_eq!(rows[0].reason, "未試行");
    assert_eq!(rows[0].detail, "");
}

/// The order stays as received. If it were sorted, it would become impossible to follow what
/// happened where in the transfer.
#[test]
fn rows_keep_the_order_they_arrived_in() {
    let rows = rows_of(&[
        skipped(r"C:\src\z.txt"),
        failed(r"C:\src\a.txt", ""),
        skipped(r"C:\src\m.txt"),
    ]);
    let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, vec!["z.txt", "a.txt", "m.txt"]);
}

// ─── Material for a retry ────────────────────────────────────────────────

/// As in production, builds the retry as rows **whose source FS is known**. The row's FS is the
/// FS of the owner whose path matches (for a row whose owner is not found, an unrelated FS) — so
/// that every test goes through the `Some` side of the lookup. The FS-unknown (`None`) side is
/// covered by `retry_without_fs` and the ambiguity test.
fn retry(submitted: &[TransferSource], selected: &[UnfinishedItem]) -> Vec<TransferSource> {
    let stranger = fs();
    let rows: Vec<ChosenRow<'_>> = selected
        .iter()
        .map(|item| ChosenRow {
            item,
            src_fs: Some(
                submitted
                    .iter()
                    .find(|s| s.path == item.top_src)
                    .map_or(stranger.as_ref(), |s| s.fs.as_ref()),
            ),
        })
        .collect();
    retry_sources(submitted, &rows)
}

/// Builds the retry as rows with no source FS (FS unknown; when the report's columns disagreed).
fn retry_without_fs(
    submitted: &[TransferSource],
    selected: &[UnfinishedItem],
) -> Vec<TransferSource> {
    let rows: Vec<ChosenRow<'_>> = selected
        .iter()
        .map(|item| ChosenRow { item, src_fs: None })
        .collect();
    retry_sources(submitted, &rows)
}

/// One leaf row below. **The relation (the owner and the placement) is brought by the row**, so
/// the test states it explicitly too.
fn descendant(top_src: &str, rel: &[&str], src: &str) -> UnfinishedItem {
    let src = PathBuf::from(src);
    UnfinishedItem {
        name: src
            .file_name()
            .unwrap_or(src.as_os_str())
            .to_string_lossy()
            .into_owned(),
        top_src: PathBuf::from(top_src),
        rel_dir: rel.iter().map(|s| (*s).to_string()).collect(),
        src,
        kind: UnfinishedKind::Skipped,
        landed_name: None,
    }
}

/// If the top-level item itself is chosen, it comes back in the same form as the original
/// transfer (the relative hierarchy is empty).
#[test]
fn a_top_level_item_retries_with_no_relative_dir() {
    let submitted = vec![top(r"C:\src\file.txt")];
    let out = retry(&submitted, &[skipped(r"C:\src\file.txt")]);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].path, PathBuf::from(r"C:\src\file.txt"));
    assert_eq!(out[0].name, "file.txt");
    assert!(
        out[0].rel_dir.is_empty(),
        "a top-level item goes back directly under the destination (rel_dir empty): {:?}",
        out[0].rel_dir
    );
}

/// The retry of a row that had a verification problem (#1387) is aimed at the name it actually
/// goes by at the destination.
///
/// Resubmitting a file that landed as `a~1.txt` through "Keep both" under the original name
/// `a.txt` overwrites the existing `a.txt` that was kept. It fails under a mutation that ignores
/// `landed_name`. A row with `None` specifies no name as before
/// (`a_top_level_item_retries_with_no_relative_dir` and others guard that).
#[test]
fn retry_targets_the_landed_name_of_a_verify_row() {
    let submitted = vec![top(r"C:\src\a.txt")];
    let mut landed = UnfinishedItem::from_path(
        PathBuf::from(r"C:\src\a.txt"),
        UnfinishedKind::VerifyMismatch,
    );
    landed.landed_name = Some("a~1.txt".to_string());
    let plain = UnfinishedItem::from_path(
        PathBuf::from(r"C:\src\a.txt"),
        UnfinishedKind::VerifyMismatch,
    );

    let out = retry(&submitted, &[landed, plain]);

    assert_eq!(out.len(), 2);
    assert_eq!(out[0].dest_name.as_deref(), Some("a~1.txt"));
    assert_eq!(out[1].dest_name, None);
}

/// **The retry's name is also taken from the list's row.** Deriving it from the path would create
/// a file named `1A2b3C…` at the destination with flat-id kinds.
#[test]
fn the_retry_name_comes_from_the_item_not_from_the_path() {
    let mut submitted_top = top(r"C:\src\file.txt");
    submitted_top.path = PathBuf::from("gdrive://PARENT");
    let item = UnfinishedItem {
        src: PathBuf::from("gdrive://PARENT"),
        name: "見積書.xlsx".to_string(),
        top_src: PathBuf::from("gdrive://PARENT"),
        rel_dir: Vec::new(),
        kind: UnfinishedKind::Skipped,
        landed_name: None,
    };
    let out = retry(&[submitted_top], &[item]);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].name, "見積書.xlsx");
}

/// A leaf below goes back to its original hierarchy by **the `rel_dir` that the row brought**. If
/// `box` was carried and `box\inner\b.txt` remains, the landing is `dest\box\inner\b.txt`.
#[test]
fn a_descendant_leaf_retries_into_its_own_subtree() {
    let submitted = vec![top(r"C:\src\box")];
    let item = descendant(r"C:\src\box", &["box", "inner"], r"C:\src\box\inner\b.txt");
    let out = retry(&submitted, &[item]);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].name, "b.txt");
    assert_eq!(out[0].rel_dir, vec!["box".to_string(), "inner".to_string()]);
}

/// In a cross-FS transfer, **a row where a folder below failed** (#2632) also goes back to its
/// original hierarchy as a leaf.
///
/// If `box\inner` could not be enumerated in a transfer that placed the container `box` as
/// `2024_box` by a flatten copy, the row comes with `rel_dir = ["2024_box"]` (the name the
/// container goes by at the destination). The retry carries that folder with everything below it
/// to `dest\2024_box\inner` — attaching the container's folded name to `dest_name` as well would
/// double it up like `dest\2024_box\2024_box`, and dropping `rel_dir` would land it directly under
/// the destination.
#[test]
fn a_failed_descendant_folder_retries_under_the_placed_container() {
    let mut owner = top(r"C:\src\box");
    owner.dest_name = Some("2024_box".to_string());
    let mut item = descendant(r"C:\src\box", &["2024_box"], r"C:\src\box\inner");
    item.kind = UnfinishedKind::Failed {
        detail: FailureDetail::Raw("access denied".to_string()),
    };

    let out = retry(&[owner], &[item]);

    assert_eq!(out.len(), 1);
    assert_eq!(out[0].path, PathBuf::from(r"C:\src\box\inner"));
    assert_eq!(out[0].name, "inner");
    assert_eq!(out[0].rel_dir, vec!["2024_box".to_string()]);
    assert_eq!(out[0].dest_name, None);
}

/// **Items below a flat-id kind can be retried too** (the regression of P2 of the PR#1915
/// review).
///
/// The child of `gdrive://PARENT` is `gdrive://CHILD`, and there is no path containment. When the
/// owner was searched for by path prefix match, none was found, and **"Retry" was a button that
/// did nothing**.
#[test]
fn a_flat_id_descendant_still_finds_its_owner() {
    let mut submitted_top = top(r"C:\src\box");
    submitted_top.path = PathBuf::from("gdrive://PARENT");
    let item = UnfinishedItem {
        src: PathBuf::from("gdrive://CHILD"),
        name: "見積書.xlsx".to_string(),
        // **There is no containment relation with `src` at all** — that is the point.
        top_src: PathBuf::from("gdrive://PARENT"),
        rel_dir: vec!["box".to_string()],
        kind: UnfinishedKind::Skipped,
        landed_name: None,
    };
    let out = retry(&[submitted_top], &[item]);
    assert_eq!(
        out.len(),
        1,
        "the owner is lost on an FS with no path containment (the retry does nothing)"
    );
    assert_eq!(out[0].path, PathBuf::from("gdrive://CHILD"));
    assert_eq!(out[0].name, "見積書.xlsx");
    assert_eq!(out[0].rel_dir, vec!["box".to_string()]);
}

/// The submitted `rel_dir` (hierarchy-preserving copy, #1645) is **carried over**. If it were
/// dropped, only the retry would land in a different hierarchy.
#[test]
fn the_submitted_relative_dir_is_carried_over() {
    let mut src = top(r"C:\src\box");
    src.rel_dir = vec!["group".to_string()];
    let item = descendant(r"C:\src\box", &["box"], r"C:\src\box\a.txt");
    let out = retry(&[src], &[item]);
    assert_eq!(out[0].rel_dir, vec!["group".to_string(), "box".to_string()]);
}

/// The mask of the held filter (#2229) is carried over when retrying a row that failed below a
/// container. If it were dropped, only the retry would be an expansion with no mask, and even
/// the files that had been excluded would be carried.
///
/// Fails when: the default branch of `retry_sources` builds `mask: None`.
#[test]
fn retry_keeps_the_mask() {
    let mut src = top(r"C:\src\box");
    src.subtree = Some(SubtreeFilter::Include("*.jpg".to_string()));
    let item = descendant(r"C:\src\box", &["box"], r"C:\src\box\broken.jpg");
    let out = retry(&[src], &[item]);
    assert_eq!(out.len(), 1);
    assert_eq!(
        out[0].include_mask(),
        Some("*.jpg"),
        "the container's mask must be carried over to the retry's row"
    );
}

/// Even when a row that came out of a container with an exclude pattern (#1406) (a branch whose
/// enumeration failed) is retried, the exclusion remains.
///
/// Fails when: the retry carries over only the include mask and drops the exclusion (retrying a
/// branch that could not be read carries `node_modules` along too).
#[test]
fn retry_inherits_exclude() {
    let patterns = crate::domain::exclude_patterns::ExcludePatterns::parse("node_modules/")
        .unwrap()
        .unwrap();
    let mut src = top(r"C:\src\box");
    src.subtree = Some(SubtreeFilter::Exclude(patterns.clone()));
    let item = descendant(r"C:\src\box", &["box"], r"C:\src\box\locked");
    let out = retry(&[src], &[item]);
    assert_eq!(out.len(), 1);
    match &out[0].subtree {
        Some(SubtreeFilter::Exclude(p)) => assert_eq!(p, &patterns),
        other => panic!("the exclusion must be carried over to the retry's row: {other:?}"),
    }
}

/// When the enumeration failure of the masked top-level folder **itself** (`rel_dir` empty,
/// `src == top_src`) is retried, the landing is under the same container as at submission time
/// (`rel_dir` stays `owner.rel_dir`).
///
/// Fails when: the retry of the origin's own failure row stacks the container's name as a prefix,
/// and together with the re-expansion of `expand_masked` the container's name appears twice in the
/// destination hierarchy (paired with
/// `flatten_descend::masked_root_listing_failure_is_recorded_without_a_prefix`).
#[test]
fn retrying_a_masked_top_folder_does_not_double_its_name() {
    let mut src = top(r"C:\src\A");
    src.subtree = Some(SubtreeFilter::Include("*.jpg".to_string()));
    let item = UnfinishedItem {
        src: PathBuf::from(r"C:\src\A"),
        name: "A".to_string(),
        top_src: PathBuf::from(r"C:\src\A"),
        rel_dir: Vec::new(),
        kind: UnfinishedKind::Skipped,
        landed_name: None,
    };
    let out = retry(&[src], &[item]);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].path, PathBuf::from(r"C:\src\A"));
    assert!(
        out[0].rel_dir.is_empty(),
        "the retry of the origin itself must not stack the container's name as a prefix: {:?}",
        out[0].rel_dir
    );
    assert_eq!(
        out[0].include_mask(),
        Some("*.jpg"),
        "the container's mask must be carried over"
    );
}

// ─── Retry of a descent aggregation (#1984) ──────────────────────────────

/// One folder carrying a descent instruction (the shape `apply_placement` builds with `Flatten`).
fn marked_folder(path: &str, dest_name: Option<&str>) -> TransferSource {
    let mut src = top(path);
    src.dest_name = dest_name.map(str::to_string);
    src.descend = Some(Descend::Flatten { separator: '_' });
    src
}

/// Retrying **the origin itself** that could not be descended into comes back with the descent
/// instruction.
///
/// The origin row's `rel_dir` is empty (whether `get_item` or the enumeration failed; the
/// producer-side counterpart is
/// `flatten_descend_tests::flatten_root_listing_failure_is_recorded_without_a_prefix`). If it
/// brought `[img]`, it would be folded with its own name into `img_img` (#2233).
///
/// Fails when: `descend` is dropped — only the retry carries the folder with its hierarchy. The
/// user asked for flattening, so this takes the form "the wrong behavior that was just avoided
/// remains in the retry" (the re-review of PR#2027).
#[test]
fn a_descending_origin_retries_with_the_descent_intact() {
    let submitted = vec![marked_folder(r"C:\src\img", None)];
    let out = retry(&submitted, &[failed(r"C:\src\img", "boom")]);
    assert_eq!(out.len(), 1);
    assert_eq!(
        out[0].descend,
        Some(Descend::Flatten { separator: '_' }),
        "it must come back with the descent instruction"
    );
    assert!(
        out[0].rel_dir.is_empty(),
        "a flatten copy does not cut subfolders: {:?}",
        out[0].rel_dir
    );
    assert_eq!(
        out[0].dest_name, None,
        "the origin's destination name stays as at submission time"
    );
}

/// For an origin whose list carried the location (from search results), the folded container's
/// name comes back too.
#[test]
fn a_descending_origin_keeps_the_folded_container_name() {
    let submitted = vec![marked_folder(r"C:\src\img", Some("proj_img"))];
    let out = retry(&submitted, &[failed(r"C:\src\img", "boom")]);
    assert_eq!(out[0].dest_name.as_deref(), Some("proj_img"));
    assert_eq!(out[0].descend, Some(Descend::Flatten { separator: '_' }));
}

/// **A branch that was descended into keeps the folded prefix up to that point.**
///
/// If retrying `img/broken` gave `broken_x.png`, this feature could not prevent a collision with
/// a same-named file from another folder. `rel_dir` is a sequence of the folded prefix
/// (`folded_prefix`), so it is read not as subfolders but **folded into the head of the name**.
///
/// Fails when: `rel_dir` is read as subfolders (creating `img/` at the destination) / the prefix
/// is dropped.
#[test]
fn a_descended_branch_keeps_its_folded_prefix() {
    let submitted = vec![marked_folder(r"C:\src\img", None)];
    let item = descendant(r"C:\src\img", &["img", "a"], r"C:\src\img\a\broken");
    let out = retry(&submitted, &[item]);
    assert_eq!(
        out[0].dest_name.as_deref(),
        Some("img_a_broken"),
        "fold the prefix (container name -> locations on the way) into the name head"
    );
    assert!(
        out[0].rel_dir.is_empty(),
        "no folder may be created at the destination: {:?}",
        out[0].rel_dir
    );
    assert_eq!(
        out[0].descend,
        Some(Descend::Flatten { separator: '_' }),
        "it descends further inside the branch"
    );
}

/// The row of a file after expansion is looked up with **the after-expansion item** as the owner
/// (#1984).
///
/// A descent aggregation expands a folder into the files below it at the job's entry, so the
/// `top_src` of a file below that was skipped because of a conflict **does not exist** in the
/// submitted item sequence. Unless the after-expansion sequence is passed, `retry_sources` drops
/// that row, and although it is shown in the list, "Retry" becomes a button that does nothing
/// (broken in the same way as P2 of PR#1915).
#[test]
fn an_expanded_file_row_retries_through_the_post_expansion_owner() {
    // The item the job actually treated as top level (the output of `expand_descended`).
    let mut expanded = top(r"C:\src\img\a\x.png");
    expanded.dest_name = Some("img_a_x.png".to_string());
    // The submitted items are only the marked folder — this row is not tied to that one.
    let submitted = vec![expanded, marked_folder(r"C:\src\img", None)];

    let out = retry(&submitted, &[skipped(r"C:\src\img\a\x.png")]);
    assert_eq!(out.len(), 1, "the row must not be dropped");
    assert_eq!(out[0].path, PathBuf::from(r"C:\src\img\a\x.png"));
    assert_eq!(
        out[0].dest_name.as_deref(),
        Some("img_a_x.png"),
        "it must be resubmitted with the folded name as it is"
    );
    assert_eq!(
        out[0].descend, None,
        "the after-expansion item is a file — no second descent happens"
    );
}

// ─── Retry of a lift (#1439) ─────────────────────────────────────────────

/// One folder carrying a lift instruction (the shape equivalent to `apply_placement`).
fn marked_lift(path: &str) -> TransferSource {
    let mut src = top(path);
    src.descend = Some(Descend::Lift);
    src
}

/// A row where the container itself (`item.src == item.top_src`) could not be read is resubmitted
/// carrying [`Descend::Lift`] over to `descend` — the container should still be a folder, so its
/// direct children are expanded once more. A row where a child under the container could not be
/// read individually (`item.src != item.top_src`) should simply carry that file / folder itself
/// as it is, so it falls to the same route as before (`None`).
///
/// Fails when: `descend` is not attached to the container's row either (the retry is carried
/// with its hierarchy) / `descend` is carried over even to the child's row (a self-transfer is
/// attempted).
#[test]
fn a_lift_container_that_could_not_be_read_is_retried_with_the_lift() {
    let submitted = vec![marked_lift(r"C:\src\sub")];
    let out = retry(
        &submitted,
        &[
            failed(r"C:\src\sub", "boom"),
            descendant(r"C:\src\sub", &[], r"C:\src\sub\x.txt"),
        ],
    );
    assert_eq!(out.len(), 2);

    let container = out
        .iter()
        .find(|s| s.path == Path::new(r"C:\src\sub"))
        .expect("the container's own row must come back");
    assert_eq!(
        container.descend,
        Some(Descend::Lift),
        "the container must be expanded again"
    );
    assert!(container.rel_dir.is_empty());
    assert_eq!(container.dest_name, None);

    let child = out
        .iter()
        .find(|s| s.path == Path::new(r"C:\src\sub\x.txt"))
        .expect("the child's row must come back");
    assert_eq!(
        child.descend, None,
        "the child can simply be carried as it is, so no second expansion happens"
    );
    assert!(child.rel_dir.is_empty());
    assert_eq!(child.dest_name, None);
}

/// **A row that is not tied to any top level of the submission is dropped.** Placing something
/// whose place at the destination is not settled directly under the destination by guessing would
/// create something in a place the user did not choose.
#[test]
fn a_row_without_a_submitted_owner_is_dropped() {
    let submitted = vec![top(r"C:\src\box")];
    let item = descendant(r"D:\elsewhere", &[], r"D:\elsewhere\x.txt");
    let out = retry(&submitted, &[item]);
    assert!(
        out.is_empty(),
        "do not guess and place it directly under the destination: {:?}",
        out.iter().map(|s| &s.path).collect::<Vec<_>>()
    );
}

// ─── Lookup per source FS (#2648) ────────────────────────────────────────

/// A top-level item of `path` that has `fs` as its source.
fn top_on(path: &str, fs: &Arc<dyn FileSystem>) -> TransferSource {
    TransferSource {
        fs: fs.clone(),
        ..top(path)
    }
}

/// A report with two rows of the same path and different FSs, and their source FSs (the shape
/// where `/home/u/a.txt` of two different SFTP connections was carried in a cross-FS aggregated
/// listing).
fn same_path_report(fs_a: &Arc<dyn FileSystem>, fs_b: &Arc<dyn FileSystem>) -> TransferReport {
    TransferReport {
        unfinished: vec![skipped("/home/u/a.txt"), skipped("/home/u/a.txt")],
        unfinished_src_fs: vec![
            crate::application::job_manager::SourceFs(fs_a.clone()),
            crate::application::job_manager::SourceFs(fs_b.clone()),
        ],
        sources: vec![],
        nothing_matched: false,
    }
}

/// **The owner is looked up per the row's source FS.** When there are two owners with the same
/// path (different FSs), each row's retry is built with that row's FS.
///
/// Fails when: the owner is looked up by the path alone (both rows are built with the first
/// owner's FS, and a file of a different connection is carried again).
#[test]
fn retry_uses_the_owner_on_the_rows_own_fs() {
    let (fs_a, fs_b) = (fs(), fs());
    let submitted = vec![
        top_on("/home/u/a.txt", &fs_a),
        top_on("/home/u/a.txt", &fs_b),
    ];
    let report = same_path_report(&fs_a, &fs_b);

    // Check both with only the 2nd row and with only the 1st row (an implementation that takes the
    // first fails with only the 2nd row).
    let second = retry_sources(&submitted, &chosen_rows(&report, &[1]));
    assert_eq!(second.len(), 1);
    assert!(
        Arc::ptr_eq(&second[0].fs, &fs_b),
        "the 2nd row must be retried with its own FS"
    );
    let first = retry_sources(&submitted, &chosen_rows(&report, &[0]));
    assert_eq!(first.len(), 1);
    assert!(
        Arc::ptr_eq(&first[0].fs, &fs_a),
        "the 1st row must be retried with its own FS"
    );
}

/// **A row whose source FS is unknown is dropped if there are owners with the same path and
/// different FSs.**
///
/// Fails when: the first owner is taken for a row with an unknown FS (it could carry a file of a
/// different connection).
#[test]
fn an_ambiguous_owner_without_a_known_fs_is_dropped() {
    let (fs_a, fs_b) = (fs(), fs());
    let submitted = vec![
        top_on("/home/u/a.txt", &fs_a),
        top_on("/home/u/a.txt", &fs_b),
    ];
    let out = retry_without_fs(&submitted, &[skipped("/home/u/a.txt")]);
    assert!(out.is_empty(), "do not guess one of the connections");
}

/// Even for a row with an unknown FS, if the owners with the same path merely overlap on **the
/// same FS** (an item that is in both the after-expansion sequence and the submitted one), it is
/// looked up.
///
/// Fails when: the ambiguity check refuses by count rather than by FS (the conventional retry
/// fails).
#[test]
fn an_owner_repeated_on_the_same_fs_is_not_ambiguous() {
    let fs_a = fs();
    let submitted = vec![
        top_on("/home/u/a.txt", &fs_a),
        top_on("/home/u/a.txt", &fs_a),
    ];
    let out = retry_without_fs(&submitted, &[skipped("/home/u/a.txt")]);
    assert_eq!(out.len(), 1);
}

/// **The chosen rows are mapped back by index.** If only one of two rows with the same path is
/// chosen, only that one row is returned.
///
/// Fails when: rows are mapped back by path (checking one selects both with the same path).
#[test]
fn chosen_rows_picks_by_index_not_by_path() {
    let (fs_a, fs_b) = (fs(), fs());
    let report = same_path_report(&fs_a, &fs_b);
    let chosen = chosen_rows(&report, &[1]);
    assert_eq!(chosen.len(), 1);
    assert!(std::ptr::eq(chosen[0].item, &report.unfinished[1]));
    assert!(
        chosen[0]
            .src_fs
            .is_some_and(|f| is_same_filesystem(f, fs_b.as_ref()))
    );
    assert!(
        chosen_rows(&report, &[5]).is_empty(),
        "an out-of-range index is discarded"
    );
}

/// For a report whose rows and FS column differ in length (a bug in how it was loaded), the row's
/// FS is not guessed.
///
/// Fails when: FSs are paired despite the misalignment (a retry is built with another row's FS).
#[test]
fn chosen_rows_without_a_matching_fs_column_has_no_fs() {
    let (fs_a, fs_b) = (fs(), fs());
    let mut report = same_path_report(&fs_a, &fs_b);
    report.unfinished_src_fs.pop();
    let chosen = chosen_rows(&report, &[0, 1]);
    assert_eq!(chosen.len(), 2);
    assert!(chosen.iter().all(|row| row.src_fs.is_none()));
}
