//! Shows the items that a transfer did not carry together when it completes, and resubmits the
//! ones the user picked (#1904).
//!
//! Unattended mode (#1448) does not stop for confirmation, and it becomes practical only when
//! paired with **a means of checking afterward what was not carried**. The [`TransferReport`]
//! gathered by the job is matched against the identity of the transfer noted at submission time
//! ([`PendingTransferReport`]), shown in a list, and the retry is built from it.
//!
//! # Why the identity is noted at submission time
//!
//! What the completion notification's report carries is **what happened** — the rows that were
//! not carried and the source FS of each row (#2648. The source FS is also part of what
//! happened: "where it could not be carried from"), and it does not say where the transfer was
//! heading. Resubmission needs the destination, the destination FS and the verb, so they are
//! noted on the UI side in the same form as `pending_folder_sync` / `pending_file_verify`.
//!
//! # A retry is submitted in confirmation mode
//!
//! The items chosen from the list are submitted **without the unattended-mode policy**. Even if
//! an item that was skipped according to the policy is submitted again under the same policy, it
//! is only skipped again for the same reason — the point of the user choosing to retry is "this
//! time I want to decide individually", and handling that silently by the settings' policy would
//! turn the list into "a button that does nothing when pressed".
//!
//! **Only unattended mode is removed.** The pre-operation confirmation (#1484.
//! `[confirmations] before_copy` / `before_move`) goes through as in an ordinary transfer —
//! choosing rows in the list specifies "what to retry", not "no need to confirm". A user who
//! enabled the setting is saying exactly "I want to be asked before a transfer starts" (the
//! second P2 of the PR#1915 review).

use crate::application::job_manager::TransferReport;
use crate::domain::file_system::{
    Descend, FailureDetail, FileSystem, TransferSource, UnfinishedItem, UnfinishedKind,
    is_same_filesystem,
};
use crate::domain::virtual_path::VirtualPath;
use std::path::Path;
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

/// The identity of a transfer, noted at submission time (#1904). It holds "where the transfer was
/// heading", which the completion notification does not carry.
pub struct PendingTransferReport {
    /// Whether it is a move (copy if false). The same verb is used for the resubmission.
    pub is_move: bool,
    /// The submitted items. **Top level only** — what appears in the list can also be a leaf
    /// below them, so the material for a retry is derived from this by [`retry_sources`].
    pub sources: Vec<TransferSource>,
    /// The destination. The resubmission heads to the same place.
    pub dest: VirtualPath,
    pub dest_fs: Arc<dyn FileSystem>,
    /// Whether the original transfer came with post-copy verification (#1387). It is carried over
    /// to the retry — a verification attached just that once in the destination input dialog does
    /// not come back when resolved again from the settings, so a retry meant to fix a "verification
    /// mismatch" would end in success without being verified.
    pub verify: bool,
}

/// One row shown in the list (#1904).
///
/// So that the order and the wording can be measured without building Win32 controls,
/// [`report_rows`] builds it as a pure function (the same shape as `sync_preview_dialog` /
/// `file_verify_dialog`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportRow {
    /// The name of the item (the end of the path).
    pub name: String,
    /// The source. **Shows the parent folder** — the list can hold several leaves with the same
    /// name, so the name alone does not settle which one is meant.
    pub location: String,
    /// The reason's heading (the kind).
    pub reason: String,
    /// The reason's detail (empty if there is none).
    pub detail: String,
    // The source path is not held (#2648). Rows with the same path but different source FSs can
    // sit side by side, so the chosen rows are mapped back to the report's rows by the index the
    // dialog returns (`chosen_rows`).
}

/// Whether the list has even one post-copy verification (#1387) row. If it does, the heading and
/// the summary switch from "Items Not Copied" to "Items with copy or verification problems" (the
/// former does not fit a row that was carried but does not match).
pub fn has_verify_rows(unfinished: &[UnfinishedItem]) -> bool {
    unfinished.iter().any(|item| {
        matches!(
            item.kind,
            UnfinishedKind::VerifyMismatch
                | UnfinishedKind::VerifyUnreadable { .. }
                | UnfinishedKind::NotVerified
        )
    })
}

/// The headings of the reasons in the list (#1904). The caller resolves the wording and passes it.
pub struct ReportLabels<'a> {
    pub skipped: &'a str,
    pub failed: &'a str,
    pub unknown: &'a str,
    /// The transfer stopped because of the failure of a previous item, and this one was not tried
    /// (#2632).
    pub not_attempted: &'a str,
    /// The content did not match in the post-copy verification (#1387).
    pub mismatch: &'a str,
    /// It could not be read in the post-copy verification, so it could not be compared.
    pub unreadable: &'a str,
    /// A transfer whose landing cannot be named (a server-side copy), which was not verified.
    pub not_verified: &'a str,
}

/// The headings of the 3 kinds of verification reasons (#1387 / #2621). In the order
/// `(mismatch, could not verify, not verified)`.
///
/// For a move, it uses the move version of the wording, which also says that the source remains
/// (it stopped before deleting). `fl!` can look up only a literal key, so the selection is held in
/// this one place.
pub fn verify_reason_labels(is_move: bool) -> (String, String, String) {
    if is_move {
        (
            crate::fl!("transfer-report-reason-verify-mismatch-move"),
            crate::fl!("transfer-report-reason-verify-unreadable-move"),
            crate::fl!("transfer-report-reason-not-verified-move"),
        )
    } else {
        (
            crate::fl!("transfer-report-reason-verify-mismatch"),
            crate::fl!("transfer-report-reason-verify-unreadable"),
            crate::fl!("transfer-report-reason-not-verified"),
        )
    }
}

/// Lowers a sequence of [`UnfinishedItem`] into rows of the list (#1904).
///
/// The order stays as received — unless the rows are seen in the order of the transfer, it is
/// impossible to follow what happened where.
///
/// **The wording is resolved by the arguments** (looking up `i18n` inside a pure function would
/// make the tests depend on the order of `i18n::init`. #1663). `detail_of` is received as a
/// closure for the same reason — a failure's reason needs locale resolution when it is
/// [`FailureDetail::Localized`], so the resolution itself is left to the caller.
pub fn report_rows(
    unfinished: &[UnfinishedItem],
    labels: &ReportLabels<'_>,
    detail_of: &dyn Fn(&FailureDetail) -> String,
) -> Vec<ReportRow> {
    unfinished
        .iter()
        .map(|item| {
            let (reason, detail) = match &item.kind {
                UnfinishedKind::Skipped => (labels.skipped.to_string(), String::new()),
                UnfinishedKind::SameNameInTransfer => (
                    labels.skipped.to_string(),
                    detail_of(&FailureDetail::Localized {
                        key: "transfer-report-detail-same-name",
                        args: Vec::new(),
                    }),
                ),
                UnfinishedKind::Failed { detail } => (labels.failed.to_string(), detail_of(detail)),
                UnfinishedKind::Unknown => (labels.unknown.to_string(), String::new()),
                UnfinishedKind::NotAttempted => (labels.not_attempted.to_string(), String::new()),
                UnfinishedKind::VerifyMismatch => (labels.mismatch.to_string(), String::new()),
                UnfinishedKind::VerifyUnreadable { detail } => {
                    (labels.unreadable.to_string(), detail_of(detail))
                }
                UnfinishedKind::NotVerified => (labels.not_verified.to_string(), String::new()),
            };
            ReportRow {
                // **The name is not derived from the path** (the convention of
                // `UnfinishedItem::name`). With flat-id kinds `file_name()` returns the id, and
                // `1A2b3C…` would line up in the list.
                name: item.name.clone(),
                location: location_of(&item.src),
                reason,
                detail,
            }
        })
        .collect()
}

/// The string shown in the "Location" column.
///
/// For real-path kinds (local, UNC) it is the path of the parent folder. **For flat-id kinds
/// (`gdrive://{id}`) it is left empty** — the parent is also an id, so showing it would only give
/// an unreadable fragment like `gdrive:/`, which does not help tell items with the same name
/// apart. It is simply left blank, as a situation where only the name column can be relied on.
fn location_of(src: &Path) -> String {
    let Some(parent) = src.parent() else {
        return String::new();
    };
    let text = parent.to_string_lossy().into_owned();
    // The parent of a flat-id kind is nothing but the remnant of the scheme. `Path` folds the `//`
    // of `gdrive://{id}` as a separator, so the parent is not `gdrive:/` but **`gdrive:`**
    // (measured).
    //
    // **A drive root (`C:\`) is kept** — it ends in `\`, so it does not hit this branch, and it
    // properly says "where it was".
    if text.ends_with(':') || text.ends_with(":/") {
        return String::new();
    }
    text
}

/// Rebuilds the chosen rows into [`TransferSource`]s for resubmission (#1904).
///
/// # No path arithmetic
///
/// What appears in the list is not necessarily top level, so a leaf below it must be put back
/// into its original hierarchy (if `box` was carried and `box/inner/b.txt` remains, the landing
/// is `destination/box/inner/b.txt`). That relation is **brought by the row**
/// ([`UnfinishedItem::top_src`] and [`UnfinishedItem::rel_dir`]), so it is not derived here from
/// path containment.
///
/// **Because there are file systems for which it cannot be derived.** With flat-id kinds (Google
/// Drive / Box) the child of the folder `gdrive://PARENT` is `gdrive://CHILD`, and `starts_with`
/// cannot find the parent — searching by containment would find no owner at all, and **"Retry"
/// would become a button that does nothing** (P2 of the PR#1915 review).
///
/// # A source that is not found is dropped
///
/// A row that is not tied to any top-level item of the submission has no settled place at the
/// destination. **It is not guessed and placed directly under the destination** — that would
/// create something in a place the user did not choose.
///
/// # A descent aggregation row goes back to "the head of the name", not to "a subfolder" (#1984)
///
/// In a transfer where folders were marked for a flatten copy / flatten move,
/// [`UnfinishedItem::rel_dir`] is recorded as **a sequence of the folded prefix**
/// (`flatten_descend::folded_prefix`). Reading the same sequence as subfolders would create a
/// hierarchy like `img/broken/` at the destination, which is exactly the shape this feature
/// avoids. The branch for that reinterpretation is held by `owner.descend` — it extends as it is
/// the convention from #1645 / #1479 that **the submitted item, not the row, decides the
/// placement**.
///
/// Along with that, **`descend` is carried over**. If it were dropped, a retried folder would be
/// carried with its hierarchy without descending — the user asked for flattening, but only the
/// retry would do the opposite (the re-review of PR#2027).
///
/// # A row whose lift (#1439) container itself could not be read
///
/// For a row whose container (`item.src == item.top_src`) could not be read, the container is
/// resubmitted as [`Descend::Lift`] again — the container should still be a folder, so its
/// direct children are expanded once more. For a row whose child under the container could not
/// be read individually (`item.src != item.top_src`), that file / folder itself should simply be
/// carried as it is, so it falls to the same route as before (`None`).
///
/// # The owner is looked up per source FS (#2648)
///
/// A row brings its own source FS in [`ChosenRow::src_fs`]. In a cross-FS aggregated listing
/// (`tag://{id}` / `pinned://`) the same in-server path (`/home/u/a.txt`) of different SFTP
/// connections is mixed into one transfer, so looking up by the path alone would **carry again a
/// file of a different connection**.
pub fn retry_sources(
    submitted: &[TransferSource],
    selected: &[ChosenRow<'_>],
) -> Vec<TransferSource> {
    selected
        .iter()
        .filter_map(|row| {
            let item = row.item;
            let mut source = retry_source(submitted, item, row.src_fs)?;
            // A row that had a verification problem (#1387) is rewritten to the name it actually
            // goes by at the destination. Resubmitting under the original name could overwrite the
            // existing one that was kept by "Keep both". It is done here in one place, not per
            // branch, so that it applies to an item built by any branch.
            if let Some(landed) = &item.landed_name {
                source.dest_name = Some(landed.clone());
            }
            Some(source)
        })
        .collect()
}

/// One row chosen in the list, with its source FS (#2648).
#[derive(Clone, Copy)]
pub struct ChosenRow<'a> {
    pub item: &'a UnfinishedItem,
    /// The row's source FS. `None` only when the report's rows and its FS column disagreed (a bug
    /// in how the report was loaded).
    pub src_fs: Option<&'a dyn FileSystem>,
}

/// Maps the row indices returned by the dialog ([`report_rows`] has the same order and count as
/// the report) back to pairs of the report's row and its source FS (#2648).
///
/// **It does not map back by path** — if rows with the same path but different source FSs
/// (a cross-FS aggregated listing) sit side by side, checking just one would select both. An
/// out-of-range index is discarded.
///
/// A report whose rows and FS column differ in length is a bug in how it was loaded, and which FS
/// belongs to a row cannot be settled. In that case all rows are returned as `None` (FS unknown),
/// and the lookup in [`retry_sources`] falls to the side that refuses ambiguity.
pub fn chosen_rows<'a>(report: &'a TransferReport, indices: &[usize]) -> Vec<ChosenRow<'a>> {
    let fs_known = report.unfinished_src_fs.len() == report.unfinished.len();
    if !fs_known {
        log::error!(
            "the rows and the source FSs of the transfer report differ in count (rows {} / FS {})",
            report.unfinished.len(),
            report.unfinished_src_fs.len()
        );
    }
    indices
        .iter()
        .filter_map(|&i| {
            let item = report.unfinished.get(i)?;
            let src_fs = fs_known.then(|| report.unfinished_src_fs[i].0.as_ref());
            Some(ChosenRow { item, src_fs })
        })
        .collect()
}

/// Looks up the owner of a row (the top-level item at submission time / after expansion) (#2648).
///
/// The matching is by **the top-level path being equal** (one rule that holds for both real-path
/// kinds and flat-id kinds) **and the identity of the source FS** ([`is_same_filesystem`]; the
/// same convention as the job's grouping).
///
/// A row whose source FS is unknown (`None`) is looked up by the path alone, but if there are two
/// or more owners with the same path and different FSs, it is **dropped without deciding** —
/// taking the first could carry again a file of a different connection.
fn find_owner<'a>(
    submitted: &'a [TransferSource],
    item: &UnfinishedItem,
    src_fs: Option<&dyn FileSystem>,
) -> Option<&'a TransferSource> {
    let mut candidates = submitted.iter().filter(|s| s.path == item.top_src);
    match src_fs {
        Some(fs) => candidates.find(|s| is_same_filesystem(s.fs.as_ref(), fs)),
        None => {
            let first = candidates.next()?;
            candidates
                .all(|s| is_same_filesystem(s.fs.as_ref(), first.fs.as_ref()))
                .then_some(first)
        }
    }
}

/// Builds one row into an item for resubmission (the body of the branches of `retry_sources`).
fn retry_source(
    submitted: &[TransferSource],
    item: &UnfinishedItem,
    src_fs: Option<&dyn FileSystem>,
) -> Option<TransferSource> {
    let owner = find_owner(submitted, item, src_fs)?;
    match owner.descend {
        Some(Descend::Flatten { separator }) => {
            return Some(descended_retry(item, owner, separator));
        }
        Some(Descend::Lift) if item.src == item.top_src => {
            return Some(TransferSource {
                path: item.src.clone(),
                name: item.name.clone(),
                fs: owner.fs.clone(),
                rel_dir: Vec::new(),
                dest_name: None,
                descend: Some(Descend::Lift),
                // A lift ignores the narrowing of what is below (#2229).
                subtree: None,
            });
        }
        _ => {}
    }
    let mut rel_dir = owner.rel_dir.clone();
    rel_dir.extend(item.rel_dir.iter().cloned());
    // The name folded by a flatten copy / flatten move (#1479) is carried over **only for the
    // retry of the top-level item itself**. An item below it keeps its own name, and the folded
    // container's name is already at the head of `item.rel_dir` (both `copy_one_item` and the
    // local native transfer's `attribute_to_top_level` queue the name the container goes by at the
    // destination. #2246) — folding the name here too would attach it twice.
    let dest_name = (item.src == item.top_src)
        .then(|| owner.dest_name.clone())
        .flatten();
    Some(TransferSource {
        path: item.src.clone(),
        name: item.name.clone(),
        fs: owner.fs.clone(),
        rel_dir,
        dest_name,
        descend: None,
        // The narrowing of what is below (#2229 / #1406). This is the route that resubmits the
        // row's container, so the condition attached to the container is carried over as it is —
        // dropping it would make only the retry an expansion with no narrowing.
        subtree: owner.subtree.clone(),
    })
}

/// Rebuilds a row that came out of the origin of a descent aggregation (#1984) into an item for
/// resubmission.
///
/// `item.rel_dir` is a sequence of the folded prefix, and its head is the container's destination
/// name. If it is empty, the row is **the origin itself** (a folder that could not be looked up
/// before descending), and in that case the container's destination name is taken from the one at
/// submission time — the prefix could not be made because the real entity could not be read, not
/// because the placement specification changed.
fn descended_retry(
    item: &UnfinishedItem,
    owner: &TransferSource,
    separator: char,
) -> TransferSource {
    let dest_name = match item.rel_dir.split_first() {
        Some((base, sub_dirs)) => crate::domain::file_system::descended_flatten_name(
            base, sub_dirs, &item.name, separator,
        ),
        None => owner.dest_name.clone(),
    };
    TransferSource {
        path: item.src.clone(),
        name: item.name.clone(),
        fs: owner.fs.clone(),
        // A flatten copy does not cut subfolders. The prefix was folded into `dest_name`.
        rel_dir: Vec::new(),
        dest_name,
        // A folder is descended into again. This is **an origin the user retried by naming it**,
        // so it is descended into once even if it is itself a reparse point (the same convention
        // as `top_src` in `copy_one_item`).
        descend: Some(Descend::Flatten { separator }),
        // The narrowing of what is below (#2229 / #1406). The container's condition is carried
        // over.
        subtree: owner.subtree.clone(),
    }
}

pub struct TransferReportController;

impl TransferReportController {
    /// Shows the list when the transfer completes (#1904).
    ///
    /// Called **after** the progress dialog is closed (for the same reason as `sync_preview` /
    /// `file_verify` — showing it first would overlap the transfer's progress dialog).
    ///
    /// **It does not open here but posts** (#1940). The caller (the completion handling of
    /// `FileOperationController`) holds `&mut WindowState`, and the dialog's modal loop would
    /// overlap that borrow — merely removing `&mut WindowState` from the arguments does not close
    /// it, so the place that opens it has been moved as a whole to [`Self::open_report`]. The
    /// content of the list (`report`) is settled at completion time, so it is taken along as it
    /// is.
    pub fn on_transfer_complete(
        window: HWND,
        pending: PendingTransferReport,
        report: TransferReport,
    ) {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, ModalDialogKind, post_app_message,
        };

        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::TransferReport {
                pending: Box::new(pending),
                report: Box::new(report),
            }),
        );
    }

    /// Opens the list of transfer results (the delivery target of
    /// [`ModalDialogKind::TransferReport`], #1940).
    ///
    /// The borrow has 3 stages (the same shape as `popup_host`):
    /// 1. **Before opening** — take only the font **by value**.
    /// 2. **During the modal** — zero borrows.
    /// 3. **After closing** — re-take it and submit the chosen sources as a retry.
    ///
    /// [`ModalDialogKind::TransferReport`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::TransferReport
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread.
    pub unsafe fn open_report(
        window: HWND,
        pending: PendingTransferReport,
        report: TransferReport,
    ) {
        use crate::presentation::windows::window_state::popup_host;

        // Stage 1.
        let Some(h_font) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.ui.theme_state.ui_font.unwrap_or_default())
        else {
            return;
        };
        // Stage 2.
        let selected = crate::presentation::dialogs::transfer_report_dialog::show(
            window,
            &report.unfinished,
            pending.is_move,
            h_font,
        );
        // Stage 3.
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if selected.is_empty() {
            return;
        }
        // What the dialog returns is the row index. The name and the source FS are held by the
        // report's rows, so look them up (the convention of `retry_sources`. Mapping back by path
        // would even select the row of another FS with the same path, #2648).
        let chosen = chosen_rows(&report, &selected);
        // **There are 2 sources to match against** (#1984). A descent aggregation expands a folder
        // into the files below it at the job's entry, so some rows exist in only one of the
        // top-level after expansion (`report.sources`) and the items at submission time
        // (`pending.sources`) — a file below a folder that was skipped because of a conflict is
        // only in the former, and a folder that could not be descended into or a reparse point
        // that was not descended into is only in the latter. Passing only one would silently drop
        // the retry of that row.
        //
        // The order is **the after-expansion one first**. Only an item that was not expanded (when
        // a file was marked) is in both, and in that case the same thing is in both, so the order
        // does not change the result.
        let submitted: Vec<TransferSource> = report
            .sources
            .iter()
            .chain(pending.sources.iter())
            .cloned()
            .collect();
        let sources = retry_sources(&submitted, &chosen);
        if sources.is_empty() {
            return;
        }
        // Submit **without unattended mode** (see the top of this module).
        let mut policy =
            crate::presentation::windows::window_state::file_operation_controller::transfer_policy(
                state,
            );
        policy.unattended = None;
        // Carry over the verification of the original transfer ([`PendingTransferReport::verify`]).
        // If it is on in the settings, it was already true. A move's retry applies to the move
        // side's flag (#2621).
        if pending.is_move {
            policy.verify_move = pending.verify || policy.verify_move;
        } else {
            policy.verify = pending.verify || policy.verify;
        }
        // `undo_src_dir` is not passed. A row of the list can also be a leaf below, so the
        // move's restore destination is **not necessarily that of the original transfer** —
        // carrying it over would make the Undo put things back in a place that was not chosen. If
        // it is not passed, that move is recorded as irreversible (`Opaque`) (the same treatment as
        // passing `None` for an external drop that includes multiple parents in #1644).
        //
        // For the same reason the tag source keys (#1319) do not carry over the table of the
        // original transfer (#2069) either, and are built from the paths of the retried rows
        // themselves — a leaf after descent expansion is not in the original table, and for a
        // local path the path itself is the canonical form. For connection file system / flat-ID
        // sources they cannot be restored from the boundary path, so tag following does not work
        // on a retry (recognized as a leftover of #2069, not yet filed as an Issue).
        let tag_keys = crate::application::tag_follow::source_keys_of(
            None,
            sources
                .iter()
                .map(|s| (&s.fs, s.path.as_path(), s.name.as_str())),
        );
        crate::presentation::windows::window_state::FileOperationController::submit_transfer_with_policy(
            state,
            pending.is_move,
            sources,
            pending.dest,
            pending.dest_fs,
            window,
            None,
            tag_keys,
            policy,
            crate::presentation::windows::window_state::file_operation_controller::PasteFollowUp::default(),
        );
    }
}

#[cfg(test)]
#[path = "transfer_report_controller_tests.rs"]
mod tests;
