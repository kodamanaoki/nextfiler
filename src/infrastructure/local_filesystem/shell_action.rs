use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{DeleteOutcome, RestoreOutcome};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{HANDLE, HWND, PROPERTYKEY};
use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::PropertiesSystem::{
    GPS_FASTPROPERTIESONLY, IPropertyStore, PSGetPropertyKeyFromName,
};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, BHID_SFUIObject, CMF_NORMAL, CMINVOKECOMMANDINFO, IContextMenu,
    IEnumShellItems, ILFree, IShellItem, IShellItem2, SEE_MASK_FLAG_NO_UI, SEE_MASK_INVOKEIDLIST,
    SEE_MASK_NOCLOSEPROCESS, SHCreateItemFromParsingName, SHCreateShellItemArrayFromIDLists,
    SHELLEXECUTEINFOW, SHEmptyRecycleBinW, SHGetIDListFromObject, SHParseDisplayName, SIGDN,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, SW_SHOW, SW_SHOWNORMAL,
};
use windows::core::{BSTR, Interface, Owned, PCSTR, PCWSTR, w};

use crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME;

/// The canonical verb for "Restore" (#563). Held as null-terminated ASCII to pass to
/// `InvokeCommand`.
const UNDELETE_VERB: &[u8] = b"undelete\0";
/// The canonical verb for "Delete permanently" (#1600).
///
/// `live_shell_tests` confirms with the real API that these two exist on Recycle Bin items.
/// **A verb name is a string, so a mistake still compiles and only returns `E_INVALIDARG` at
/// runtime.** The tests and the implementation look at the same constant, so that only one of them
/// can be fixed.
const DELETE_VERB: &[u8] = b"delete\0";

/// Opens `path` with its default action.
///
/// **It goes through `ShellExecuteExW`, not `ShellExecuteW`, to tell a cancel apart (#2904).** A
/// file carrying the Mark of the Web of the Internet zone (a program or a script) shows the
/// "Open File - Security Warning" first. When the user presses Cancel there, `ShellExecuteW`
/// returns 5 (`SE_ERR_ACCESSDENIED`), the same value as a real access denial, and the user saw an
/// error for a file they chose not to run. `ShellExecuteExW` returns `ERROR_CANCELLED` (1223) as
/// its last error, which [`execute_error`] maps to [`AppError::OperationCancelled`].
///
/// **`SEE_MASK_FLAG_NO_UI` is required, not cosmetic.** Measured on 2026-10-31: without it, a
/// missing file makes the shell show its own error box, and closing that box also returns 1223 —
/// a real failure would be read as the user's cancel. With it, a missing file returns 2 with no
/// box (what `ShellExecuteW` did), and the security warning still appears (it is a consent prompt,
/// not an error UI) and returns 1223 on Cancel — for a marked `.bat` and a marked `.exe` alike.
/// An extension with no association behaves as with `ShellExecuteW` too: the call succeeds and
/// the "How do you want to open this file?" chooser opens (measured the same day on both routes).
pub(crate) fn execute(path: &Path, window: Option<isize>) -> Result<(), AppError> {
    let path_wide = crate::infrastructure::process_launch::to_wide(path.as_os_str());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        // The parent window owns the security warning and the association-choice UI.
        hwnd: window.map_or(HWND::default(), |w| HWND(w as *mut _)),
        lpFile: PCWSTR(path_wide.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };

    // SAFETY: `info` is a valid `SHELLEXECUTEINFOW` with `cbSize` filled in. `lpFile` is
    //         NUL-terminated and stays alive for the duration of the call; `lpVerb` is null (the
    //         default verb).
    unsafe { ShellExecuteExW(&mut info) }
        .map_err(|error| execute_error((error.code().0 as u32) & 0xFFFF, info.hInstApp.0 as usize))
}

/// Folds a failure of [`execute`] from the last error (`win32`) and the old-style code carried by
/// `hInstApp` (`instance`). A pure function, so the mapping is verified by code values alone
/// (calling the shell would depend on the machine's zone policy and registry).
///
/// Only `ERROR_CANCELLED` is given a kind of its own; everything else keeps the text it had when
/// this went through `ShellExecuteW` (the `hInstApp` code), with the last error appended.
fn execute_error(win32: u32, instance: usize) -> AppError {
    /// The user cancelled a prompt the shell showed before running (the security warning).
    const ERROR_CANCELLED: u32 = 1223;

    if win32 == ERROR_CANCELLED {
        AppError::OperationCancelled
    } else {
        AppError::Io(
            ErrorDetail::with_diagnostic(
                "error-detail-shell-failed",
                format!("ShellExecuteExW failed with error code: {instance} (last error: {win32})"),
            )
            .into_io(std::io::ErrorKind::Other),
        )
    }
}

/// Restores items in the Recycle Bin to their original paths (the `undelete` verb of
/// IContextMenu, #563).
///
/// `trash_paths` are the **real paths of the files inside the Recycle Bin**
/// (`C:\$Recycle.Bin\<SID>\$R…`) captured at deletion. The `undelete` verb exists only on items of
/// the Recycle Bin **shell namespace**, so it cannot be run on a plain file item obtained by
/// parsing the real path directly with `SHCreateItemFromParsingName` (`E_INVALIDARG`). So this
/// enumerates the Recycle Bin folder, identifies the targets by matching the real path of each
/// namespace item against the captured `$R` paths, initializes the menu (verb map) with
/// `QueryContextMenu`, and then runs `undelete`. It is shared by the local FS and the shell
/// namespace FS.
///
/// **Returns the results ([`RestoreOutcome`]) separately from the `Result`** (#1784). This route
/// runs synchronously without raising a job and has no completion notification, so only the
/// results returned here decide whether to push to the history. The results look only at **the
/// items that were matched** — an item that was not found was not moved by this call.
///
/// # A single failure does not cut it off (#1935)
///
/// What goes into [`AppError::RestoreFailed`] is "the number that failed + the number not found by
/// the matching" — both are the same outcome, **did not come back**, so they are added into one
/// count for the user. How to count is in [`apply_to_all`].
pub(crate) fn restore_items(
    trash_paths: &[PathBuf],
    window: Option<isize>,
) -> (RestoreOutcome, Result<(), AppError>) {
    if trash_paths.is_empty() {
        return (RestoreOutcome::none(), Ok(()));
    }
    let hwnd = window
        .map(|w| HWND(w as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));

    let (matched, missing) = match match_recycle_bin_items(trash_paths) {
        Ok(v) => v,
        Err(e) => return (RestoreOutcome::none(), Err(e)),
    };
    // **A single failure does not cut it off** (#1935). Only here did a form that bails out with
    // `?` remain — an item whose original location is lost cannot be restored even by Explorer, so
    // cutting off there **drags down the restorable items after it**. To the user it looks like
    // "only the first few of the selection came back", and to the test cleanup (`Recycled`) the
    // leftovers stay in the Recycle Bin as they are.
    let failed = apply_to_all(&matched.items, |child| {
        invoke_undelete(child, hwnd).inspect_err(|e| {
            log::warn!(
                "restore_items: failed to restore ({}): {e}",
                display_name(child, SIGDN_NORMALDISPLAY)
            );
        })
    });
    let unrecovered = failed + missing;
    let result = if unrecovered > 0 {
        Err(AppError::RestoreFailed(unrecovered))
    } else {
        Ok(())
    };

    // **Measure the results by the real item, not by the return value** (same reason as the
    // permanent deletion in #1765). `undelete` returns `Ok` even when the conflict dialog is
    // canceled, so the return value cannot tell "restored" from "passed over". Even when it fails
    // partway and cuts off, what came back up to that point is picked up here.
    let outcome = probe_restore_outcome(&matched.paths);
    (outcome, result)
}

/// Applies `run` to every item and returns the number of failures, **without cutting off at a
/// single failure** (#1935).
///
/// Every bulk operation on the Recycle Bin runs by this rule. But the rule was written in three
/// places **separately**, and only [`restore_items`] was left in the form that cuts off with `?` —
/// only the other two say "does not cut off" in their docs, and the reason written there (do not
/// drag down the restorable items after it) is the same in all three. **If the same rule is
/// written in three ways, one of them will eventually drift**, so the way of counting was moved
/// into this function so that everyone goes through it.
///
/// The failure report (`log::warn!`) is done inside `run`. How an item is named differs per call
/// (display name / original location), so lifting it here would make one of them thinner.
///
/// It is a pure part that does not raise the shell, so "does not cut off" can be pinned by a unit
/// test (same reason as [`match_position`]).
fn apply_to_all<T>(items: &[T], mut run: impl FnMut(&T) -> Result<(), AppError>) -> usize {
    let mut failed = 0usize;
    for item in items {
        if run(item).is_err() {
            failed += 1;
        }
    }
    failed
}

/// **Actually confirms** that items came back and builds the results of the restore (#1784).
///
/// An item that came back to its original location disappears from the Recycle Bin, so the absence
/// of the given `$R` path is itself the results. **Cuts off as soon as one is confirmed** — all the
/// record needs is "did even one come back", and this is a route that can loop as many times as
/// there are items (a selection restore runs synchronously on the UI thread).
///
/// # Presence is decided by the spelling that was passed
///
/// What this looks at is the existence of the `$R` path, so it depends on **the passed spelling
/// being the same as the real item**. The paths of the Recycle Bin view's rows are now built
/// losslessly as `OsString` by the upstream (`ShellFileSystem`) (#1789), so even a name that is not
/// valid UTF-16 (#1563) points at the real item as is. If a collapsed spelling were passed it
/// would always answer "absent" = "gone", but the policy is to **fall to the side of setting the
/// mark assertively**, so a canceled run may get pushed, but a run that restored never fails to be
/// pushed. [`probe_delete_outcome`] uses the same material, so the nature is common.
///
/// **Every item is checked** (#3030), the same cost as [`probe_delete_outcome`]: besides the mark,
/// the operation log needs to know whether some item did not come back (`unconfirmed`), or a
/// restore with one item passed over in the conflict dialog would be logged as a success.
fn probe_restore_outcome(trash_paths: &[PathBuf]) -> RestoreOutcome {
    let mut outcome = RestoreOutcome::none();
    for path in trash_paths {
        let gone = vanished(path, "restore");
        // `None` (the check itself failed) is also counted in the results. **Set the mark
        // assertively** — folding "may have come back" into "nothing happened" makes the next `Z`
        // undo the unrelated operation before it (#1764).
        if gone != Some(false) {
            outcome.restored_any = true;
        }
        // For the log the same `None` is **not** a confirmation: only "certainly gone from the
        // Recycle Bin" counts, as `deleted` of a permanent deletion does.
        if gone != Some(true) {
            outcome.unconfirmed = true;
        }
    }
    outcome
}

/// The **real path** (`C:\$Recycle.Bin\…\$R…`) of a Recycle Bin namespace item. `None` if it
/// cannot be obtained.
///
/// **Looks at both `SIGDN`s** — a Recycle Bin item returns the real path from either
/// `SIGDN_FILESYSPATH` or `SIGDN_DESKTOPABSOLUTEPARSING` (same reason that the matching
/// [`match_recycle_bin_items`] looks at the same two). With only one of them, an item that answers
/// only with the other falls into "could not measure".
fn item_real_path(item: &IShellItem) -> Option<PathBuf> {
    display_name_os(item, SIGDN_FILESYSPATH)
        .or_else(|| display_name_os(item, SIGDN_DESKTOPABSOLUTEPARSING))
        .map(PathBuf::from)
}

/// Whether this one **vanished from the Recycle Bin**. `None` if the check itself failed (#1765 /
/// #1784).
///
/// The meaning differs between permanent deletion (vanished = lost) and restore (vanished = came
/// back), but **what is looked at is the same**, so the rule is kept in one place. `what` is used
/// only for the log text.
fn vanished(path: &Path, what: &str) -> Option<bool> {
    match path.try_exists() {
        Ok(exists) => Some(!exists),
        Err(e) => {
            log::warn!(
                "could not confirm the results of {what} ({}): {e}",
                path.display()
            );
            None
        }
    }
}

/// Permanently deletes the selected items in the Recycle Bin (the `delete` verb of IContextMenu,
/// #1600).
///
/// `trash_paths` are the same **real paths of the files inside the Recycle Bin** as for
/// [`restore_items`]. The rows of both the list and the search results have this form (the shell's
/// `SIGDN_DESKTOPABSOLUTEPARSING` returns the absolute path).
///
/// **The matched items are gathered into one `InvokeCommand`.** Calling it per item would show the
/// shell's confirmation dialog as many times as there are selected items (this verb's confirmation
/// cannot be suppressed even by `CMIC_MASK_FLAG_NO_UI`). Passing them together needs just one
/// confirmation with the count, as in Explorer, and "Do this for all items" also works.
pub(crate) fn delete_recycle_bin_items(
    trash_paths: &[PathBuf],
    window: Option<isize>,
) -> (DeleteOutcome, Result<(), AppError>) {
    if trash_paths.is_empty() {
        return (DeleteOutcome::none(), Ok(()));
    }
    let hwnd = window
        .map(|w| HWND(w as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));

    let (matched, missing) = match match_recycle_bin_items(trash_paths) {
        Ok(v) => v,
        Err(e) => return (DeleteOutcome::none(), Err(e)),
    };
    let mut result = Ok(());
    if !matched.is_empty() {
        result = invoke_delete(&matched.items, hwnd);
    }

    // **Measure the results by the real item, not by the return value** (#1765). Even when "No" is
    // chosen in the shell's confirmation, `InvokeCommand` returns `Ok`, so a cancel cannot be
    // told from a success by the return value (measured). We look at **only the matched
    // items** — an item that was not found was not removed by this call, so counting its absence in
    // the results would turn "another app had already removed it" into our own results.
    //
    // We do `paths.len()` existence checks instead of re-enumerating because enumerating the
    // Recycle Bin took hundreds of ms to seconds at a measured 8170 items (#1571). This is a
    // synchronous route on the UI thread.
    let outcome = probe_delete_outcome(&matched.paths);

    // Only the items that were not found are returned as a failure. A failure of the verb itself
    // takes precedence.
    if result.is_ok() && missing > 0 {
        result = Err(AppError::RecycleBinDeleteFailed(missing));
    }
    (outcome, result)
}

/// **Actually confirms** that items vanished and builds the results of the deletion (#1765).
///
/// The rule of [`DeleteOutcome::from_progress`] that "`Ok` means all items of that group" does not
/// hold here — because the shell returns `Ok` even on a cancel. The meaning of the three slots is
/// as in [`DeleteOutcome`], and `trashed` (the material for restoring) is always empty because
/// this is permanent deletion:
///
/// - `deleted` … what can **definitely be said to have vanished**. Only items whose existence
///   check answered "absent" are put in.
/// - `deleted_any` … the **mark of a real change**. If any item's check itself failed, it is set
///   even though nothing can be named (folding something that may have vanished into "nothing
///   happened" makes the next Undo undo the unrelated operation before it).
fn probe_delete_outcome(paths: &[PathBuf]) -> DeleteOutcome {
    let mut deleted = Vec::new();
    let mut unknown = false;
    for path in paths {
        match vanished(path, "delete") {
            Some(true) => deleted.push(path.clone()),
            Some(false) => {}
            None => unknown = true,
        }
    }
    DeleteOutcome {
        trashed: Vec::new(),
        deleted_any: unknown || !deleted.is_empty(),
        deleted,
        nothing_to_delete: false,
    }
}

/// Collects the **Recycle Bin namespace items** that correspond to a set of real paths (shared by
/// restore #1326 and permanent deletion #1600).
///
/// Returns `(the items found, the number not found)`. The `undelete` verb exists only on items of
/// the Recycle Bin namespace, so it cannot be run on a plain file item obtained by parsing the
/// real path directly with `SHCreateItemFromParsingName` (`E_INVALIDARG`). The same is true of the
/// `delete` verb, and removing it as a plain file leaves behind the paired `$I…` (the original path
/// and the deletion time). So **both go through this matching**.
///
/// The enumeration is finished for all items first (#1326). It used to stop calling `Next` once
/// the targets were complete, but `undelete` rewrites the contents of the Recycle Bin being
/// enumerated, so it was restoring while advancing the enumerator. The heavy `GetDisplayName` is
/// inside this loop, so an early cut-off effectively still works as before.
///
/// # The keys are **raw UTF-16 on both sides** (#1785)
///
/// Only here did the key used to be built with `display_name` (the strict conversion of
/// `PWSTR::to_string()`). For a name that is not valid UTF-16 (#1563) the conversion fails and
/// folds to an **empty string** via `unwrap_or_default()`, so it does not match the `trash_paths`
/// side that is captured as raw UTF-16 — both restore and permanent deletion fail with "not found
/// in the Recycle Bin". In measurement too, a file with a lone surrogate in its extension (the
/// `$R` name inherits **only the extension** from the original name) gave `missing == 1`.
fn match_recycle_bin_items(
    trash_paths: &[PathBuf],
) -> Result<(MatchedRecycleBinItems, usize), AppError> {
    // The remaining targets (collation key, original path). Removed when matched with a namespace
    // item. The key is built only once outside the enumeration — this is a synchronous route on
    // the UI thread that loops as many times as there are items (8170 measured), so re-folding per
    // child would be a string conversion of selection count × item count.
    let mut remaining: Vec<(MatchKey, PathBuf)> = trash_paths
        .iter()
        .map(|p| (MatchKey::of_path(p), p.clone()))
        .collect();

    let mut matched = MatchedRecycleBinItems::with_capacity(trash_paths.len());
    for child in enumerate_recycle_bin()? {
        if remaining.is_empty() {
            break;
        }
        // Match the real path of the namespace item against the captured $R paths. A Recycle Bin
        // item returns the real path from either FILESYSPATH or DESKTOPABSOLUTEPARSING, so look at
        // both.
        let names = [
            display_name_os(&child, SIGDN_FILESYSPATH),
            display_name_os(&child, SIGDN_DESKTOPABSOLUTEPARSING),
        ];
        if let Some(pos) = match_position(&remaining, &names) {
            matched.items.push(child);
            matched.paths.push(remaining.swap_remove(pos).1);
        }
    }
    Ok((matched, remaining.len()))
}

/// Which remaining target a namespace item's set of display names points at (#1785). A pure part
/// that does not raise the shell.
///
/// # The check is **raw UTF-16 only** (#1789)
///
/// On both sides being matched, the spelling is raw UTF-16.
///
/// - Undo (the `$R` path captured at deletion) is **kept as raw UTF-16** (#1563).
/// - The rows of the Recycle Bin view and its search results are also **raw UTF-16**.
///   `ShellFileSystem` now builds the parsing name as an `OsString` (#1789). This is the entry
///   point of restore and permanent deletion that users go through (`handle_restore_items` /
///   deletion both pass the paths of the selected rows).
///
/// The comparison is done with [`path_identity::same_wide`] (case-insensitive
/// `CompareStringOrdinal`) **as a sequence of code units**. Two items that differ only in a lone
/// surrogate are not confused.
///
/// # Why there is no second stage that folds to lossy
///
/// In #1785 there was a stage "if that fails, fold both sides to lossy and check again", to pick up
/// what the upstream (`ShellFileSystem`) was collapsing in the row paths. It became unnecessary
/// when the upstream stopped collapsing in #1789 — but **it is not merely unnecessary; keeping it
/// is harmful.** With the folded key, two items that differ only in a lone surrogate get the same
/// key, and `position` returns the **first match**. That is, it answers "found" while confusing
/// them, and **permanently deletes an unrelated item**.
///
/// Even if an entry point that still passes a collapsed spelling remained, the folding stage would
/// not make it **correct** — it would only silently match a different item. If nothing matches
/// here, `missing` is set and the user gets "not found in the Recycle Bin". **Not finding is
/// better than confusing.**
///
/// # An item whose name could not be obtained **matches nothing**
///
/// A failure of `GetDisplayName` (`None`) and a length of 0 both mean "this item could not be
/// named", not "the name is empty". If empty ones matched each other, **items that could not be
/// named would be tied together and permanently delete an unrelated item**. Today an empty capture
/// is dropped in `build_trashed_items`, so no empty one enters the remaining targets, but that
/// circumstance lies outside here, so this function closes it itself.
///
/// [`path_identity::same_wide`]: crate::infrastructure::path_identity::same_wide
fn match_position(
    remaining: &[(MatchKey, PathBuf)],
    names: &[Option<std::ffi::OsString>],
) -> Option<usize> {
    let keys: Vec<MatchKey> = names
        .iter()
        .flatten()
        .map(|n| MatchKey::of_path(Path::new(n)))
        .filter(|k| !k.is_unnamed())
        .collect();
    if keys.is_empty() {
        return None;
    }

    remaining
        .iter()
        .position(|(t, _)| !t.is_unnamed() && keys.iter().any(|k| t.same_raw(k)))
}

/// The key for one match (#1785). A **raw UTF-16 code-unit sequence** (#1789).
///
/// So that it need not be rebuilt inside the enumeration — a loop that runs as many times as the
/// Recycle Bin has items — the keys for the remaining targets are built once outside the loop.
struct MatchKey {
    raw: Vec<u16>,
}

impl MatchKey {
    fn of_path(path: &Path) -> Self {
        Self {
            raw: crate::infrastructure::path_identity::wide(path),
        }
    }

    /// Could not be named (length 0). A check so that empty ones do not match each other.
    fn is_unnamed(&self) -> bool {
        self.raw.is_empty()
    }

    fn same_raw(&self, other: &Self) -> bool {
        crate::infrastructure::path_identity::same_wide(&self.raw, &other.raw)
    }
}

/// The Recycle Bin namespace items found by the matching, and **the real paths that correspond to
/// them**.
///
/// The paths are held together to measure the results of the permanent deletion by whether the
/// real item exists (#1765). A namespace item (`IShellItem`) cannot be asked whether it vanished —
/// `GetDisplayName` after deletion can still succeed, and the real path used for the matching
/// directly expresses "did it vanish".
struct MatchedRecycleBinItems {
    items: Vec<IShellItem>,
    /// The real paths (`C:\$Recycle.Bin\…\$R…`) in the **same order and with the same length** as
    /// `items`.
    paths: Vec<PathBuf>,
}

impl MatchedRecycleBinItems {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            items: Vec::with_capacity(capacity),
            paths: Vec::with_capacity(capacity),
        }
    }

    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Restores all items in the Recycle Bin to their original paths (#1326).
///
/// Unlike [`restore_items`] there are no targets to match, so `undelete` is run on every
/// enumerated item. **A single failure does not cut it off** — an item whose original location is
/// lost (e.g. the folder it was deleted from is gone too) cannot be restored even by Explorer, and
/// stopping there drags down the restorable items after it. Only the failure count is collected
/// and returned all at once at the end.
///
/// **Returns the results ([`RestoreOutcome`]) separately from the `Result`** (#1784). Unlike
/// [`restore_items`] this route goes through a job, but it is the same that the `Result` does not
/// express a real change — this command **can run even on an empty Recycle Bin**
/// (`needs_recycle_bin`), so substituting success would push to the history even with no items.
pub(crate) fn restore_all_items(window: Option<isize>) -> (RestoreOutcome, Result<(), AppError>) {
    let hwnd = window
        .map(|w| HWND(w as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));

    let children = match enumerate_recycle_bin() {
        Ok(v) => v,
        Err(e) => return (RestoreOutcome::none(), Err(e)),
    };

    let mut outcome = RestoreOutcome::none();
    // **A single failure does not cut it off** (how to count is in [`apply_to_all`]).
    let failed = apply_to_all(&children, |child| {
        // Take the material for measuring the results **before `undelete`**. An item that came back
        // vanishes from the Recycle Bin, so re-resolving the namespace item afterwards cannot get
        // the real path. Once even one is known to have come back, stop taking it for the rest —
        // `GetDisplayName` costs as much as the number of items (8170 measured).
        let probe = (!outcome.restored_any)
            .then(|| item_real_path(child))
            .flatten();
        invoke_undelete(child, hwnd).inspect_err(|e| {
            log::warn!(
                "restore_all_items: failed to restore ({}): {}",
                display_name(child, SIGDN_NORMALDISPLAY),
                e
            );
        })?;
        if !outcome.restored_any {
            // Measure by the real item (#1765). Only for an item whose real path could not be
            // taken is `Ok` substituted — being unable to measure is not folded into "nothing
            // happened" (same rule as #1764).
            outcome.restored_any = probe.is_none_or(|p| vanished(&p, "restore") != Some(false));
        }
        Ok(())
    });

    if failed > 0 {
        return (outcome, Err(AppError::RestoreFailed(failed)));
    }
    (outcome, Ok(()))
}

/// What [`items_deleted_under`] brings back.
///
/// The sweep needs more than "the items that hit" — it also needs the population
/// ([`on_volume`](Self::on_volume)) for the caller to judge **whether there are items that did not
/// appear in the enumeration** (#1953).
pub(crate) struct DeletedUnder {
    /// The real paths (`$R…`) of the items whose "original location" was under `root`.
    pub(crate) paths: Vec<PathBuf>,
    /// The number whose real path could not be resolved.
    pub(crate) unresolved: usize,
    /// Of the items the enumeration returned, the number that are **in the Recycle Bin of
    /// `volume`** (#1953).
    ///
    /// The caller counts the same directory with a plain `read_dir` and checks it against this
    /// value.
    pub(crate) on_volume: usize,
}

/// **Collects the real paths (`$R…`)** of the Recycle Bin items whose "original location" is under
/// `root` (#1920 / #1922. **Only for the test sweep**).
///
/// `volume` is the root of the volume where `root` lives (`C:\` etc.). It is not used for the hit
/// test and is needed only to count [`DeletedUnder::on_volume`] — **unless it is the same volume
/// as the one the caller counts with a plain `read_dir`, the check does not work**, so the caller
/// decides which volume it is and passes it (#1953. Deriving it again from `root` here would make
/// two places that derive it).
///
/// # It only collects and does not delete here (#1922)
///
/// It used to call [`invoke_undelete`] here and restore to the original location. But **running a
/// shell verb registers with the progress aggregation (class `OperationStatusWindow`)** — there is
/// no way to suppress it (all three of `CMIC_MASK_FLAG_NO_UI` / `CMIC_MASK_NOASYNC` /
/// `CMINVOKECOMMANDINFOEX` + `CMIC_MASK_UNICODE` were measured to have no effect), and "N actions
/// in progress" appeared on the developer's screen during `cargo test`. A route that uses
/// `IFileOperation` directly (copy/move/delete) can be suppressed with `FOF_SILENT`, but **a verb
/// has no flag that corresponds to it**.
///
/// The sweep deletes the restored item right after, so **the restoring step itself is not
/// needed**. Here it only selects, and deleting the `$I` paired with `$R` with plain `std::fs` is
/// done by the caller ([`crate::tests::recycle_bin`]) — to put the decision to touch the Recycle
/// Bin directly, and its safety valve, with the owner of the sweep.
///
/// # Why select by the "original location" and not by the `$R` path
///
/// [`restore_items`] matches by the `$R` path captured at deletion. That is enough for what a test
/// sent itself (`Recycled` of #1786), but a **Recycle Bin send that happens inside a job** — the
/// source deletion of a cross-FS move (`jobs.rs`) — throws away the capture results, so nothing
/// reaches the test. The only material that reaches it is that "the source was under its own
/// temporary directory", so the matching is moved to that.
///
/// The marker is a temporary directory name containing `TEMP_DIR_PREFIX` and the PID (#1786), so
/// the side that passes `root` has no room to drag in other people's items. **A broad path must
/// not be passed as `root`** — this function selects the passed range unconditionally (deleting is
/// the caller's job).
///
/// # The enumeration is done once
///
/// Writing "select by the original location → pass the `$R` paths to [`restore_items`]" would
/// **enumerate the Recycle Bin twice**, when selecting and when matching. Enumerating the Recycle
/// Bin is proportional to its contents (hundreds of ms to seconds at a measured 8170 items; #1571),
/// so here the real path is taken on the spot at the time of selecting.
///
/// # The original location is `System.Recycle.DeletedFrom`
///
/// windows-rs has no PKEY constant, so it is looked up from the name with
/// [`PSGetPropertyKeyFromName`]. Copying the GUID into the source would **quietly give 0 items
/// even if the spelling is wrong** (i.e. green while the sweep does not work), but looking it up
/// by name makes the failure appear as `Err`.
pub(crate) fn items_deleted_under(root: &Path, volume: &Path) -> Result<DeletedUnder, AppError> {
    let key = deleted_from_key()?;
    let children = enumerate_recycle_bin()?;

    let mut trash = Vec::new();
    let mut unresolved = 0usize;
    let mut on_volume = 0usize;
    for child in &children {
        // SAFETY: `child` is a valid IShellItem returned by the enumeration. COM is already
        // initialized by the caller.
        let Some(from) = (unsafe { deleted_from(child, &key) }) else {
            // For an item whose "original location" cannot be read, **decide where it lives by the
            // real path** (#1953). This is the only place that pulls `GetDisplayName`, but items
            // that cannot be read are rare, so it does not take the form of "scanning the whole
            // Recycle Bin" (the section below).
            //
            // If the real path cannot be taken either, fall to the side of **adding** to the
            // population — falling to the short side would make a machine with even one such item
            // read "there are items that could not be looked into" every time, and the sweep would
            // never drop its marker (i.e. leftovers increase monotonically in `%TEMP%`, a
            // regression to #1708). The only cost of the adding direction is that it may overlook
            // that item.
            if item_real_path(child).is_none_or(|real| is_under(&real, volume)) {
                on_volume += 1;
            }
            continue;
        };
        // `$R` goes into the Recycle Bin of the **same volume** as the original location, so the
        // volume of the "original location" directly says where it lives (taking the real path
        // would make `GetDisplayName` cost as much as the number of items; the section below).
        if is_under(&from, volume) {
            on_volume += 1;
        }
        if !is_under(&from, root) {
            continue;
        }
        // The real path is taken for **only the items that hit**, so it does not become a
        // `GetDisplayName` that scans the whole Recycle Bin (8170 items measured in the
        // enumeration; #1571).
        match item_real_path(child) {
            Some(path) => trash.push(path),
            // **Do not throw away the count that could not be resolved.** If thrown away, leftovers
            // that cannot be swept quietly pass wearing the same face as a sweep of 0 items — fall
            // to the side that does not fold "could not measure" into "fine".
            None => {
                unresolved += 1;
                log::warn!(
                    "sweep: could not resolve the real path of a Recycle Bin item ({})",
                    from.display()
                );
            }
        }
    }
    Ok(DeletedUnder {
        paths: trash,
        unresolved,
        on_volume,
    })
}

/// The [`PROPERTYKEY`] of `System.Recycle.DeletedFrom`.
///
/// **Requires COM initialization** (`CO_E_NOTINITIALIZED` if uninitialized; measured). The side
/// that uses the sweep looks this up **at construction**, to turn a run that forgot to set up COM
/// red on the spot ([`temp_dir`](crate::tests::recycle_bin::temp_dir)) — noticing inside `Drop`
/// can report only with `eprintln!`, and it falls to the side where leftovers quietly increase.
pub(crate) fn deleted_from_key() -> Result<PROPERTYKEY, AppError> {
    let mut key = PROPERTYKEY::default();
    // SAFETY: The name is static null-terminated UTF-16. `key` is a valid write destination.
    unsafe { PSGetPropertyKeyFromName(w!("System.Recycle.DeletedFrom"), &mut key) }.map_err(
        |e| {
            AppError::Io(
                ErrorDetail::key_with(
                    "error-detail-recycle-bin-failed",
                    vec![("message", e.to_string())],
                )
                .into_io(std::io::ErrorKind::Other),
            )
        },
    )?;
    Ok(key)
}

/// The "original location" of a Recycle Bin item (the **parent folder** before deletion). `None` if
/// it cannot be obtained.
///
/// The spelling is taken **losslessly as an `OsString`** (#1789). Folding a path that contains a
/// name that is not valid UTF-16 (#1563) to lossy turns the under-`root` test into the test of a
/// different path.
///
/// The read uses [`GPS_FASTPROPERTIESONLY`]. For an item with no value, `GPS_DEFAULT` **goes to
/// query the real item**, so one unreachable drive blocks for 513ms (measured in
/// `shell_filesystem`). It is inside a loop that runs as many times as the Recycle Bin has items,
/// so it must not step on a slow handler here.
///
/// # Safety
/// `item` must be a valid `IShellItem`, and COM must be initialized.
unsafe fn deleted_from(item: &IShellItem, key: &PROPERTYKEY) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    // SAFETY: By the caller's contract `item` is valid and COM is initialized. `cast` /
    //         `GetPropertyStore` / `GetValue` return failures as a `Result`, so even an item that
    //         lacks this property just falls to `None`. `PROPVARIANT` and `BSTR` are both released
    //         by RAII.
    unsafe {
        let item2 = item.cast::<IShellItem2>().ok()?;
        let store = item2
            .GetPropertyStore::<IPropertyStore>(GPS_FASTPROPERTIESONLY)
            .ok()?;
        let value = store.GetValue(key).ok().filter(|v| !v.is_empty())?;
        // Via `PropVariantToBSTR`. A value stored as `VT_LPWSTR` also comes to a string here.
        let text = BSTR::try_from(&value).ok()?;
        // `BSTR` derefs to `[u16]`. **Do not convert to `String`** — `to_string()` collapses a
        // spelling that is not valid UTF-16 (the same trap as #1789).
        let os = std::ffi::OsString::from_wide(&text);
        (!os.is_empty()).then(|| PathBuf::from(os))
    }
}

/// Whether `path` is the same as `root` or under it.
///
/// The test compares the ancestors one level at a time with [`same_path`]. Looking at a string
/// prefix would make `…\nextfiler_test_1_a` look like it is under `…\nextfiler_test_1_ab`, and
/// even in a form that appends a separator we would end up writing the case-insensitivity
/// ourselves.
///
/// [`same_path`]: crate::infrastructure::path_identity::same_path
fn is_under(path: &Path, root: &Path) -> bool {
    path.ancestors()
        .any(|a| crate::infrastructure::path_identity::same_path(a, root))
}

/// Empties the Recycle Bin (#1326).
///
/// The confirmation dialog, the progress display and the completion sound are all left to the
/// shell (the `SHERB_*` flags are not set). If the app also showed a confirmation for permanent
/// deletion, together with the shell's dialog with the count the same question would appear twice.
///
/// Passing `None` as `pszrootpath` targets the Recycle Bin of **all drives**. This is the same
/// behavior as Explorer's "Empty Recycle Bin", and there is no UI that empties it per drive.
///
/// **Returns the results ([`DeleteOutcome`]) separately from the `Result`** (#1765). Only these
/// results decide whether to push to the history, so the material for the judgment is extracted
/// before it is folded into success.
///
/// **The return value cannot tell a cancel.** In Windows 11 measurements, `S_OK` is returned even
/// when "No" is chosen in the confirmation dialog (the `HRESULT_FROM_WIN32(ERROR_CANCELLED)`
/// recorded in #1326 is not returned by the current shell. On a real machine too, judging by the
/// return value **blocked `Z` just from canceling**). So the results are measured by the real
/// item — before the call, note the **first 1 item** of the Recycle Bin as a sample, and after the
/// call see whether it vanished ([`sample_recycle_bin`]).
///
/// - The sample vanished → something was lost (record it)
/// - The sample remains → canceled (do not record)
/// - Empty from the start → nothing to lose (do not record)
///
/// Only [`DeleteOutcome::deleted_any`] goes into the results. This API does not return what it
/// deleted, so there is nothing that can be named (`deleted`) — putting the one sample there would
/// read as "only that was deleted".
pub(crate) fn empty_recycle_bin(window: Option<isize>) -> (DeleteOutcome, Result<(), AppError>) {
    let hwnd = window.map(|w| HWND(w as *mut _));

    // Note the sample before the call. A failure is not fatal (fall to the assertive side below).
    let sample = sample_recycle_bin();
    if let Err(e) = &sample {
        log::warn!("could not take a sample of the Recycle Bin: {e}");
    }

    // SAFETY: `hwnd` is the caller's window or None. Passing PCWSTR::null() as `pszrootpath` is the
    //         proper specification meaning "all drives" (as documented). This API runs
    //         synchronously and shows the confirmation dialog itself, so it is called from the UI
    //         thread.
    let result = match unsafe { SHEmptyRecycleBinW(hwnd, PCWSTR::null(), 0) } {
        Ok(()) => Ok(()),
        // "No" was merely chosen in the confirmation dialog. **It is not a failure**, so there is
        // no notification either (passing it through here would show an "I/O error" modal every
        // time the user cancels). The current shell does not return this, but an environment that
        // does return it is still treated as success.
        Err(e) if e.code() == HRESULT_FROM_WIN32_ERROR_CANCELLED => Ok(()),
        Err(e) => Err(AppError::Io(
            ErrorDetail::key_with(
                "error-detail-recycle-bin-failed",
                vec![("message", e.to_string())],
            )
            .into_io(std::io::ErrorKind::Other),
        )),
    };

    // The sample after the run is taken **only when it could not be named** (always taking it would
    // add a wasted enumeration to the normal route).
    let after_is_empty = match &sample {
        Ok(RecycleBinSample::Unnamed) | Err(_) => sample_recycle_bin()
            .map(|s| matches!(s, RecycleBinSample::Empty))
            .ok(),
        _ => None,
    };
    let deleted_any = empty_deleted_any(&sample, after_is_empty, result.is_ok());

    (
        DeleteOutcome {
            deleted_any,
            // Told apart from a cancel by the sample before the call (#3047).
            nothing_to_delete: matches!(sample, Ok(RecycleBinSample::Empty)),
            ..DeleteOutcome::none()
        },
        result,
    )
}

/// Whether the **real items were lost** by "Empty Recycle Bin" (#1765). The judging rule is kept in
/// this one place.
///
/// `sample` is the first 1 item of the Recycle Bin noted **before** the call
/// ([`sample_recycle_bin`]), and `api_ok` is whether `SHEmptyRecycleBin` returned success.
///
/// `api_ok` is not the main material because **`S_OK` is returned even on a cancel** (measured on
/// Windows 11). It is used only when the sample could not be taken, and there it **falls to the
/// assertive side** — the real items can be lost even if they merely cannot be named, and folding
/// that into "nothing happened" makes the next Undo undo the unrelated operation before it (the
/// rule on the "mark" side of #1764).
fn empty_deleted_any(
    before: &Result<RecycleBinSample, AppError>,
    after_is_empty: Option<bool>,
    api_ok: bool,
) -> bool {
    match before {
        // If the sample vanished, something was lost. If it remains, it was canceled.
        Ok(RecycleBinSample::Path(path)) => {
            probe_delete_outcome(std::slice::from_ref(path)).deleted_any
        }
        // If it was empty from the start, there is nothing to lose.
        Ok(RecycleBinSample::Empty) => false,
        // When it cannot be named / the sample could not be taken at all, **measure once more
        // after the run**. Escaping to `api_ok` here would push on a no-op, since success is
        // returned even on a cancel (review P2).
        Ok(RecycleBinSample::Unnamed) | Err(_) => match after_is_empty {
            Some(is_empty) => is_empty,
            // Rely on the return value only when neither before nor after could be measured (the
            // "mark" of #1764 is a slot on the assertive side). The last safety net so that an
            // irreversible deletion is not dropped from the history in a situation where the
            // shell namespace could not be read both times.
            None => api_ok,
        },
    }
}

/// The sample taken from the first 1 item of the Recycle Bin (#1765).
///
/// **Do not put the three in the same slot** (review P2). Folding them is bound to be a lie in one
/// direction or the other:
///
/// - Folding [`Empty`](Self::Empty) and [`Unnamed`](Self::Unnamed) → the case where there is an
///   item that cannot be named turns into "empty", and **no record is pushed although it was
///   really emptied** (the next `Z` undoes the operation before it).
/// - Folding [`Unnamed`](Self::Unnamed) into "cannot measure = substitute the API's success" →
///   `SHEmptyRecycleBin` returns success even on a cancel, so **a record is pushed just from
///   canceling**.
///
/// So an item that cannot be named is held as `Unnamed`, and after the run the sample is taken
/// once more and **measured by "did it become empty"** ([`empty_deleted_any`]).
#[derive(Debug)]
pub(crate) enum RecycleBinSample {
    /// The Recycle Bin was empty (nothing to lose).
    Empty,
    /// The real path of the first 1 item. The results are measured by whether this vanished.
    Path(PathBuf),
    /// There is an item but its name could not be obtained (`GetDisplayName` failed for both).
    Unnamed,
}

/// `HRESULT_FROM_WIN32(ERROR_CANCELLED)`. Returned when the user chooses "No" in the confirmation
/// dialog of `SHEmptyRecycleBin` (#1326).
const HRESULT_FROM_WIN32_ERROR_CANCELLED: windows::core::HRESULT =
    windows::core::HRESULT(0x800704C7u32 as i32);

/// Takes the **first 1 item** of the Recycle Bin as a sample (#1765). [`RecycleBinSample::Empty`]
/// if it is empty.
///
/// A sample for measuring whether "Empty Recycle Bin" actually deleted anything. It advances the
/// enumerator by just one item, so unlike [`enumerate_recycle_bin`] that gathers all items and
/// unlike `SHQueryRecycleBin` (375–530ms at a measured 8170 items), it costs a constant that does
/// not depend on the count (measured at 8367 items: 32.9ms the first time, under 0.2ms after).
///
/// It is measured by **"did this one item vanish" and not by the count** because
/// `SHEmptyRecycleBin` returns `S_OK` even on a cancel (measured on Windows 11. #1326's "a cancel
/// is `ERROR_CANCELLED`" does not hold in the current shell). Comparing the counts before and after
/// is too heavy for the UI thread.
///
/// **`Err` when an item was obtained but its real path could not be derived.** Folding it into
/// `Empty` makes it indistinguishable from "it was empty", and it falls to the side where no
/// record is pushed although the real items were lost (review P2).
pub(crate) fn sample_recycle_bin() -> Result<RecycleBinSample, AppError> {
    let bin_wide: Vec<u16> = RECYCLE_BIN_PARSING_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `bin_wide` is null-terminated UTF-16. Called from a COM-initialized thread.
    let bin: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(bin_wide.as_ptr()), None) }
        .map_err(|e| {
        AppError::Io(
            ErrorDetail::key_with(
                "error-detail-recycle-bin-failed",
                vec![("message", e.to_string())],
            )
            .into_io(std::io::ErrorKind::Other),
        )
    })?;
    // SAFETY: `bin` is a valid IShellItem. BHID_EnumItems is the correct BHID of the enumeration
    // handler.
    let enum_items: IEnumShellItems =
        unsafe { bin.BindToHandler(None, &BHID_EnumItems) }.map_err(|e| {
            AppError::Io(
                ErrorDetail::key_with(
                    "error-detail-recycle-bin-failed",
                    vec![("message", e.to_string())],
                )
                .into_io(std::io::ErrorKind::Other),
            )
        })?;
    let mut child: [Option<IShellItem>; 1] = [None];
    let mut fetched = 0u32;
    // SAFETY: `enum_items` is valid. Requests just one item. When fetched==1, child[0]=Some.
    unsafe { enum_items.Next(&mut child, Some(&mut fetched)) }.map_err(|e| {
        AppError::Io(
            ErrorDetail::key_with(
                "error-detail-recycle-bin-failed",
                vec![("message", e.to_string())],
            )
            .into_io(std::io::ErrorKind::Other),
        )
    })?;
    // **Whether it is empty is decided by `fetched` alone.** By the contract of `Next`, fetched ==
    // 0 when there are no items.
    let Some(item) = child[0].take().filter(|_| fetched == 1) else {
        return Ok(RecycleBinSample::Empty);
    };
    // A Recycle Bin item returns the real path from either FILESYSPATH or
    // DESKTOPABSOLUTEPARSING (the same rule as the matching [`match_recycle_bin_items`]). It is
    // taken **as raw UTF-16**, so even a name containing an invalid surrogate (#1563) becomes a
    // sample.
    Ok(sample_from_names(&[
        display_name_os(&item, SIGDN_FILESYSPATH),
        display_name_os(&item, SIGDN_DESKTOPABSOLUTEPARSING),
    ]))
}

/// Builds a sample from the display names of an already fetched item (#1765).
///
/// **This function does not return [`RecycleBinSample::Empty`].** Only `Next`'s `fetched` decides
/// whether it is empty — folding the case where there is an item that cannot be named into `Empty`
/// falls to the side where no record is pushed although it was really emptied (review P2). If not
/// even one name could be obtained it becomes [`RecycleBinSample::Unnamed`], which is passed on to
/// the re-measurement after the run.
fn sample_from_names(names: &[Option<std::ffi::OsString>]) -> RecycleBinSample {
    for name in names.iter().flatten() {
        if !name.is_empty() {
            return RecycleBinSample::Path(PathBuf::from(name));
        }
    }
    RecycleBinSample::Unnamed
}

/// Enumerates the Recycle Bin shell namespace and collects all items (#1326).
///
/// Running `undelete` while enumerating would advance `IEnumShellItems` while the contents of the
/// Recycle Bin are changing. By **collecting all items first** and then moving on to the restore,
/// the state of the enumerator and the actual contents do not drift apart.
fn enumerate_recycle_bin() -> Result<Vec<IShellItem>, AppError> {
    let bin_wide: Vec<u16> = RECYCLE_BIN_PARSING_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `bin_wide` is null-terminated UTF-16. The Shell APIs (SHCreateItemFromParsingName /
    //         BindToHandler / Next) must be called on a COM-initialized thread, and this app's
    //         main thread is initialized at startup and the job worker threads by `ComScope`.
    let bin: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(bin_wide.as_ptr()), None) }
        .map_err(|e| {
        AppError::Io(
            ErrorDetail::key_with(
                "error-detail-recycle-bin-failed",
                vec![("message", e.to_string())],
            )
            .into_io(std::io::ErrorKind::Other),
        )
    })?;
    // SAFETY: `bin` is a valid IShellItem. BHID_EnumItems is the correct BHID of the enumeration
    // handler.
    let enum_items: IEnumShellItems =
        unsafe { bin.BindToHandler(None, &BHID_EnumItems) }.map_err(|e| {
            AppError::Io(
                ErrorDetail::key_with(
                    "error-detail-recycle-bin-failed",
                    vec![("message", e.to_string())],
                )
                .into_io(std::io::ErrorKind::Other),
            )
        })?;

    let mut items = Vec::new();
    loop {
        let mut child_arr: [Option<IShellItem>; 1] = [None];
        let mut fetched = 0u32;
        // SAFETY: `enum_items` is valid. Next fills child_arr/fetched, and when fetched==1,
        //         child_arr[0]=Some.
        //
        // **Do not make `is_ok()` the loop condition** (a review finding on PR#1585). Besides the
        // terminal `S_FALSE` (`Ok` + `fetched == 0`), `Next` also returns an enumeration failure.
        // Bundling both into the "exit condition" would return the prefix up to a mid-way failure
        // as if it were all items — `restore_all_items` completes with success at `failed == 0`
        // without touching the rest, so **it becomes "restored everything" with items still left in
        // the Recycle Bin**. Only the terminal is treated as normal.
        unsafe { enum_items.Next(&mut child_arr, Some(&mut fetched)) }.map_err(|e| {
            AppError::Io(
                ErrorDetail::key_with(
                    "error-detail-recycle-bin-failed",
                    vec![("message", e.to_string())],
                )
                .into_io(std::io::ErrorKind::Other),
            )
        })?;
        if fetched != 1 {
            break;
        }
        let Some(child) = child_arr[0].take() else {
            break;
        };
        items.push(child);
    }
    Ok(items)
}

/// Runs the `undelete` (Restore) verb on a Recycle Bin namespace item (#563).
fn invoke_undelete(item: &IShellItem, hwnd: HWND) -> Result<(), AppError> {
    // SAFETY: `item` is a valid IShellItem. BHID_SFUIObject is the BHID of the UI object
    // (IContextMenu).
    let ctx_menu: IContextMenu =
        unsafe { item.BindToHandler(None, &BHID_SFUIObject) }.map_err(|e| {
            AppError::Io(
                ErrorDetail::with_diagnostic(
                    "error-detail-shell-failed",
                    format!("Failed to get IContextMenu: {}", e),
                )
                .into_io(std::io::ErrorKind::Other),
            )
        })?;
    invoke_verb(&ctx_menu, hwnd, UNDELETE_VERB)
}

/// Runs a named verb on an `IContextMenu` (#563 / #1600).
///
/// It is necessary to run `InvokeCommand` **after initializing the handler's menu (verb map)** with
/// `QueryContextMenu` (#563). `verb` is a static null-terminated ASCII byte string.
fn invoke_verb(ctx_menu: &IContextMenu, hwnd: HWND, verb: &'static [u8]) -> Result<(), AppError> {
    // SAFETY: CreatePopupMenu returns a valid HMENU. Err on failure.
    let menu = unsafe { CreatePopupMenu() }.map_err(|e| {
        AppError::Io(
            ErrorDetail::with_diagnostic(
                "error-detail-shell-failed",
                format!("Failed to create menu: {}", e),
            )
            .into_io(std::io::ErrorKind::Other),
        )
    })?;

    // SAFETY: `ctx_menu`/`menu` are valid. QueryContextMenu builds the handler's verb map. The
    //         success HRESULT carries the item count but this code does not use it. `verb` is a
    //         static null-terminated byte string, so the pointer is valid for the duration of the
    //         call.
    let res = unsafe {
        let _ = ctx_menu.QueryContextMenu(menu, 0, 1, 0x7FFF, CMF_NORMAL);
        let invoke_info = CMINVOKECOMMANDINFO {
            cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
            hwnd,
            lpVerb: PCSTR(verb.as_ptr()),
            nShow: 1, // SW_SHOWNORMAL
            ..Default::default()
        };
        ctx_menu.InvokeCommand(&invoke_info).map_err(|e| {
            AppError::Io(
                ErrorDetail::with_diagnostic(
                    "error-detail-shell-failed",
                    format!(
                        "Failed to invoke the '{}' verb: {}",
                        String::from_utf8_lossy(&verb[..verb.len().saturating_sub(1)]),
                        e
                    ),
                )
                .into_io(std::io::ErrorKind::Other),
            )
        })
    };
    // SAFETY: `menu` is a valid handle obtained from CreatePopupMenu. Destroy it to release it.
    unsafe {
        let _ = DestroyMenu(menu);
    }
    res
}

/// Runs the `delete` (Delete permanently) verb on a **group** of Recycle Bin namespace items
/// (#1600).
///
/// Unlike [`invoke_undelete`] the items are gathered into one `IContextMenu`. The shell's
/// confirmation dialog cannot be suppressed for this verb (it appears even with
/// `CMIC_MASK_FLAG_NO_UI` set; measured), so calling it per item would show the confirmation as
/// many times as there are items. The UI object for multiple items is obtained via
/// `IShellItemArray` — `IShellItem::BindToHandler` can create it for only one item.
fn invoke_delete(items: &[IShellItem], hwnd: HWND) -> Result<(), AppError> {
    // Collect the absolute PIDLs. If even one cannot be made, release them all and give up (a
    // partial deletion would look to the user like "only some of the selection was deleted").
    let mut pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(items.len());
    let mut failure = None;
    for item in items {
        // SAFETY: `item` is a valid IShellItem obtained by the enumeration. On success an absolute
        //         PIDL allocated with CoTaskMemAlloc is returned, so ILFree it below.
        match unsafe { SHGetIDListFromObject(item) } {
            Ok(pidl) if !pidl.is_null() => pidls.push(pidl),
            Ok(_) => {
                failure = Some("SHGetIDListFromObject returned a null PIDL".to_string());
                break;
            }
            Err(e) => {
                failure = Some(format!("SHGetIDListFromObject failed: {e}"));
                break;
            }
        }
    }

    let result = match failure {
        Some(message) => Err(AppError::Io(std::io::Error::other(message))),
        None => {
            let apidl: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| *p as *const _).collect();
            // SAFETY: `apidl` is the array of valid absolute PIDLs collected above, and it stays
            //         alive for the duration of this call. BHID_SFUIObject is the BHID of the UI
            //         object (IContextMenu).
            unsafe {
                SHCreateShellItemArrayFromIDLists(&apidl)
                    .and_then(|array| {
                        array.BindToHandler::<Option<&IBindCtx>, IContextMenu>(
                            None,
                            &BHID_SFUIObject,
                        )
                    })
                    .map_err(|e| {
                        AppError::Io(
                            ErrorDetail::with_diagnostic(
                                "error-detail-shell-failed",
                                format!(
                                    "Failed to get IContextMenu for {} item(s): {}",
                                    apidl.len(),
                                    e
                                ),
                            )
                            .into_io(std::io::ErrorKind::Other),
                        )
                    })
                    .and_then(|ctx_menu| invoke_verb(&ctx_menu, hwnd, DELETE_VERB))
            }
        }
    };

    for pidl in pidls {
        // SAFETY: `pidl` is a valid PIDL allocated by SHGetIDListFromObject. The call above has
        //         finished synchronously, so it is fine to release it here.
        unsafe { ILFree(Some(pidl as *const _)) };
    }
    result
}

/// Gets the display name of an IShellItem in the given SIGDN form as a `String` (an empty string on
/// failure). **For display only, such as logs** (#1785).
///
/// `PWSTR::to_string()` is a strict UTF-16 decode, so for a name that is not valid UTF-16 (#1563)
/// it fails and folds to an empty string here — indistinguishable from "the name could not be
/// obtained". Do not use it for purposes that measure identity (matching, capture); go through
/// [`display_name_os`].
fn display_name(item: &IShellItem, kind: SIGDN) -> String {
    // SAFETY: `item` is a valid IShellItem. On success GetDisplayName returns null-terminated
    //         UTF-16 allocated with CoTaskMemAlloc, so release it with CoTaskMemFree after
    //         converting it to a string.
    unsafe {
        match item.GetDisplayName(kind) {
            Ok(pwstr) if !pwstr.is_null() => {
                let s = pwstr.to_string().unwrap_or_default();
                CoTaskMemFree(Some(pwstr.as_ptr() as *const _));
                s
            }
            _ => String::new(),
        }
    }
}

/// Gets the display name **as raw UTF-16** as an `OsString` (the #1765 review).
///
/// [`display_name`] converts strictly to `String`, so **for a name containing an invalid surrogate
/// (#1563) the conversion fails and folds to an empty string** — indistinguishable from "the name
/// could not be obtained". In sampling that distinction decides the direction of the results, and
/// in the matching ([`match_position`]) **it is the identity itself**, so this one is made not to
/// drop on conversion.
///
/// `None` only when it could not be obtained (`GetDisplayName` itself failed / null).
fn display_name_os(item: &IShellItem, kind: SIGDN) -> Option<std::ffi::OsString> {
    use std::os::windows::ffi::OsStringExt;
    // SAFETY: `item` is a valid IShellItem. On success GetDisplayName returns null-terminated
    //         UTF-16 allocated with CoTaskMemAlloc. The borrow from `as_wide` is fully copied by
    //         `from_wide` before the release.
    unsafe {
        match item.GetDisplayName(kind) {
            Ok(pwstr) if !pwstr.is_null() => {
                let name = std::ffi::OsString::from_wide(pwstr.as_wide());
                CoTaskMemFree(Some(pwstr.as_ptr() as *const _));
                Some(name)
            }
            _ => None,
        }
    }
}

/// Opens with the `edit` verb (`E`, #1886).
///
/// **Besides a cancel, only the absence of an association is turned into a typed error.** Far
/// fewer extensions have an `edit` verb than an `open` verb, and this is the most frequent failure
/// here (an extension with no association fails with no modal and folds into
/// [`AppError::EditActionUnavailable`] — re-measured on 2026-11-15 through this `ShellExecuteExW`
/// route with `the_shell_returns_no_association_for_an_unregistered_extension`). Returning it
/// as a raw [`AppError::Io`] would make a toast that does not lead to the next action the user
/// can take (the same viewpoint as "do not erase the kind" in #1864). See [`edit_error`].
///
/// **It goes through `ShellExecuteExW` with `SEE_MASK_FLAG_NO_UI`, as [`execute`] does (#3077).**
/// The `edit` verb of a file with the Mark of the Web shows "Open File - Security Warning" too
/// (measured on 2026-11-15 for a marked `.bat` / `.vbs`), and `ShellExecuteW` returned 5 on its
/// Cancel — the same value as a real access denial, so the user who chose not to open the file was
/// shown an error. `ShellExecuteExW` returns `ERROR_CANCELLED` (1223) as its last error; the flag
/// is what makes 1223 mean the user's cancel (see [`execute`]).
pub(crate) fn edit(path: &Path, window: Option<isize>) -> Result<(), AppError> {
    let path_wide = crate::infrastructure::process_launch::to_wide(path.as_os_str());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        // The parent window owns the security warning and the association-choice UI.
        hwnd: window.map_or(HWND::default(), |w| HWND(w as *mut _)),
        lpVerb: w!("edit"),
        lpFile: PCWSTR(path_wide.as_ptr()),
        nShow: SW_SHOW.0,
        ..Default::default()
    };

    // SAFETY: `info` is a valid `SHELLEXECUTEINFOW` with `cbSize` filled in. `lpVerb` is a static
    //         NUL-terminated string, and `lpFile` is NUL-terminated and stays alive for the
    //         duration of the call.
    unsafe { ShellExecuteExW(&mut info) }
        .map_err(|error| edit_error((error.code().0 as u32) & 0xFFFF, info.hInstApp.0 as usize))
}

/// Opens `path` with the `edit` verb and **returns the handle of the process it started** (#1458).
///
/// Used in editing a remote file, to wait for the associated editor to exit. Adding
/// `SEE_MASK_NOCLOSEPROCESS` to `ShellExecuteExW` returns the process handle in `hProcess`.
///
/// - `Ok(None)`: `hProcess` is NULL. For a handover through DDE or a forward to an existing
///   instance, **there is no process to wait for** (not a failure). The caller does not follow the
///   exit and continues with save detection alone.
/// - Failures are folded by [`edit_error`] as in [`edit`]: a cancel of a prompt is
///   [`AppError::OperationCancelled`], no association is [`AppError::EditActionUnavailable`], and
///   anything else is [`AppError::Io`].
///
/// `SEE_MASK_FLAG_NO_UI` keeps the shell from showing its error dialog (we return failures as a
/// toast). The path is turned directly from `OsStr` into UTF-16, as in [`edit`].
pub fn shell_edit_tracked(
    path: &Path,
    window: Option<isize>,
) -> Result<Option<Owned<HANDLE>>, AppError> {
    let path_wide = crate::infrastructure::process_launch::to_wide(path.as_os_str());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI,
        // The parent window is passed as in [`edit`] (it owns the association-choice and elevation
        // UI).
        hwnd: window.map_or(HWND::default(), |w| HWND(w as *mut _)),
        lpVerb: w!("edit"),
        lpFile: PCWSTR(path_wide.as_ptr()),
        nShow: SW_SHOW.0,
        ..Default::default()
    };

    // SAFETY: `info` is a valid `SHELLEXECUTEINFOW` with `cbSize` filled in. `lpVerb` is a static
    //         NUL-terminated string, and `lpFile` is NUL-terminated and stays alive for the
    //         duration of the call.
    if let Err(error) = unsafe { ShellExecuteExW(&mut info) } {
        return Err(edit_error(
            (error.code().0 as u32) & 0xFFFF,
            info.hInstApp.0 as usize,
        ));
    }

    if info.hProcess.is_invalid() {
        Ok(None)
    } else {
        // SAFETY: A process handle returned by a successful call made with
        //         `SEE_MASK_NOCLOSEPROCESS`, which the caller is responsible for closing
        //         (ownership is held by `Owned` from here on).
        Ok(Some(unsafe { Owned::new(info.hProcess) }))
    }
}

/// Folds a failure of the `edit` verb ([`edit`] / [`shell_edit_tracked`]) from the last error
/// (`win32`) and the old-style code carried by `hInstApp` (`instance`). It is a **pure function
/// that does not raise the shell** so that the mapping can be verified by code values alone.
///
/// - `ERROR_CANCELLED` (1223) → [`AppError::OperationCancelled`]: the user declined the security
///   warning (#3077). Keyed on the last error only — `hInstApp` is 5 on a cancel, the same as a
///   real access denial.
/// - `ERROR_NO_ASSOCIATION` (1155) or `SE_ERR_NOASSOC` (31) → [`AppError::EditActionUnavailable`]
///   (#1886).
/// - Anything else → [`AppError::Io`] without folding. Rephrasing an access denial or a missing
///   file as "there is no association" would give failures with different causes the same text.
///
/// Verifying by actually calling the shell would **depend on the machine's registry state** —
/// Windows can register any extension, so "a spelling dedicated to the product is unregistered"
/// is not a guarantee. In an environment where it is registered, the launch succeeds, the test
/// fails, and the external app's window is left behind.
fn edit_error(win32: u32, instance: usize) -> AppError {
    /// The user cancelled a prompt the shell showed before running (the security warning).
    const ERROR_CANCELLED: u32 = 1223;
    /// The last error when no app answers to the verb.
    const ERROR_NO_ASSOCIATION: u32 = 1155;
    /// The old-style code with the same meaning.
    const SE_ERR_NOASSOC: usize = 31;

    if win32 == ERROR_CANCELLED {
        AppError::OperationCancelled
    } else if win32 == ERROR_NO_ASSOCIATION || instance == SE_ERR_NOASSOC {
        AppError::EditActionUnavailable
    } else {
        AppError::Io(
            ErrorDetail::with_diagnostic(
                "error-detail-shell-failed",
                format!(
                    "ShellExecuteExW(edit) failed with error code: {instance} (last error: {win32})"
                ),
            )
            .into_io(std::io::ErrorKind::Other),
        )
    }
}

/// Opens the OS property sheet (#1514). Shared by the local FS and the shell namespace FS.
///
/// The `properties` verb **cannot be started with `ShellExecuteW`**. In a measurement in the same
/// environment `ShellExecuteW(hwnd, "properties", …)` returned 31 (`SE_ERR_NOASSOC`), while
/// `ShellExecuteEx` + `SEE_MASK_INVOKEIDLIST` succeeded all the way to showing the property sheet.
/// This is due to a Win32 specification: the property sheet can be opened only via the context menu
/// handler (`IContextMenu`), and entering that route needs the item's IDList.
///
/// The item is specified not by the `lpFile` string but by **the PIDL resolved with
/// `SHParseDisplayName`** (`lpIDList`). This function receives not only local real paths but also
/// the shell's **parsing names** (`::{CLSID}\…` for the Recycle Bin etc.) held by
/// `ShellFileSystem`, so the specification does not depend on the path form and one route handles
/// both.
pub(crate) fn show_properties(path: &Path, window: Option<isize>) -> Result<(), AppError> {
    // Going through `String` would turn a name containing a lone surrogate, valid on Windows, into
    // U+FFFD and go resolve a path that does not exist. Go from `OsStr` directly to UTF-16.
    let path_wide = crate::infrastructure::process_launch::to_wide(path.as_os_str());
    let hwnd = window
        .map(|w| HWND(w as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));

    let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
    // SAFETY: `path_wide` is null-terminated UTF-16. `pidl` is an output argument that receives an
    //         ITEMIDLIST allocated with CoTaskMemAlloc on success (it is not overwritten on
    //         failure). SHParseDisplayName must be called on a COM-initialized thread, and this
    //         app's main thread is initialized with CoInitializeEx at startup.
    unsafe { SHParseDisplayName(PCWSTR(path_wide.as_ptr()), None, &mut pidl, 0, None) }.map_err(
        |e| {
            log::debug!("Failed to parse shell path for properties: {e}");
            AppError::PathNotFound(path.to_string_lossy().to_string())
        },
    )?;

    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        hwnd,
        lpVerb: windows::core::w!("properties"),
        lpIDList: pidl as *mut std::ffi::c_void,
        nShow: SW_SHOW.0,
        ..Default::default()
    };

    // SAFETY: `info` is a valid SHELLEXECUTEINFOW with the size filled in. `lpVerb` is a static
    //         null-terminated string, and `lpIDList` is the valid PIDL obtained just before, which
    //         stays alive for the duration of the call.
    let result = unsafe { ShellExecuteExW(&mut info) };
    // SAFETY: `pidl` was allocated by SHParseDisplayName with CoTaskMemAlloc. The call has finished
    //         synchronously (the property sheet itself is held by the shell on another thread), so
    //         it is fine to release it here.
    unsafe { CoTaskMemFree(Some(pidl as *const _)) };

    result.map_err(|e| {
        AppError::Io(
            ErrorDetail::with_diagnostic(
                "error-detail-shell-failed",
                format!(
                    "ShellExecuteExW(properties) failed: {} (hInstApp: {})",
                    e, info.hInstApp.0 as usize
                ),
            )
            .into_io(std::io::ErrorKind::Other),
        )
    })
}

/// How the failure of the `edit` verb is folded (#1886). **It does not raise the shell.**
///
/// Verification gives code values directly to [`edit_error`]. A form that actually calls the
/// shell depends on the machine's registry state — see the doc of [`edit_error`] for the
/// details.
#[cfg(test)]
mod edit_verb_tests {
    use super::*;

    /// A code meaning there is no app that answers to `edit` is mapped to a typed error (not folded
    /// into a raw [`AppError::Io`]) — whether the last error or the `hInstApp` code says so.
    ///
    /// Left folded, the toast would be an I/O error with a code, which does not lead to the next
    /// action the user can take (setting up an association).
    #[test]
    fn edit_error_maps_a_missing_association_to_its_own_error() {
        for (win32, instance) in [(1155u32, 31usize), (1155, 42), (0, 31)] {
            assert!(
                matches!(edit_error(win32, instance), AppError::EditActionUnavailable),
                "({win32}, {instance}) should be the absence of an association"
            );
        }
    }

    /// A cancel of the security warning (`ERROR_CANCELLED`) is a cancel, not an I/O error (#3077).
    ///
    /// Through `ShellExecuteW` the user who pressed Cancel on the warning of a marked file was
    /// shown an access-denied error for a file they chose not to open.
    #[test]
    fn edit_error_maps_a_cancel_to_operation_cancelled() {
        assert!(
            matches!(edit_error(1223, 5), AppError::OperationCancelled),
            "ERROR_CANCELLED should be a cancel"
        );
    }

    /// **Other codes are not folded.** Rephrasing an access denial (5) or a missing file (2) as
    /// "there is no association" or as a cancel would give failures with different causes the same
    /// outcome — and `hInstApp` is 5 on a cancel too, so it must not decide the cancel.
    #[test]
    fn edit_error_leaves_other_failures_alone() {
        for (win32, instance) in [(2u32, 2usize), (5, 5), (8, 8), (3, 3)] {
            assert!(
                matches!(edit_error(win32, instance), AppError::Io(_)),
                "last error {win32} must stay an I/O error"
            );
        }
    }

    /// Pins the **environment fact** that "the code Win32 returns for an extension with no
    /// association is 31".
    ///
    /// It is not run by default (only with `--ignored`). Windows can register any extension, so "a
    /// spelling dedicated to this product is unregistered" is not a guarantee, and in an
    /// environment where it is registered this test **starts an external app** and fails. The two
    /// above pin the mapping itself, so CI does not depend on this fact.
    ///
    /// To run:
    /// `cargo test --lib edit_verb_tests::the_shell_returns_no_association -- --ignored`
    #[test]
    #[ignore = "depends on the real registry, and starts an external app if the extension is registered"]
    fn the_shell_returns_no_association_for_an_unregistered_extension() {
        use crate::tests::temp_files::TempFile;

        let file = TempFile::with_contents("probe.nfxyz1886", b"x");

        let result = edit(file.path(), None);

        assert!(
            matches!(result, Err(AppError::EditActionUnavailable)),
            "an unregistered extension should return SE_ERR_NOASSOC: {result:?}"
        );
    }
}

/// How a failure of the default action is folded (#2904). **It does not raise the shell**, except
/// for the ignored test at the end.
#[cfg(test)]
mod execute_tests {
    use super::*;

    /// A cancel of the security warning (`ERROR_CANCELLED`) is a cancel, not an I/O error.
    ///
    /// Folded into [`AppError::Io`], the user who pressed Cancel was shown
    /// "ShellExecuteW failed with error code: 5" for a file they chose not to run.
    #[test]
    fn execute_error_maps_a_cancel_to_operation_cancelled() {
        assert!(
            matches!(execute_error(1223, 5), AppError::OperationCancelled),
            "ERROR_CANCELLED should be a cancel"
        );
    }

    /// **Real failures are not read as a cancel.** `hInstApp` is 5 on a cancel too, so a mapping
    /// keyed on it would turn a real access denial (last error 5) into silence.
    #[test]
    fn execute_error_leaves_real_failures_alone() {
        for (win32, instance) in [(5u32, 5usize), (2, 2), (3, 3), (1155, 31)] {
            assert!(
                matches!(execute_error(win32, instance), AppError::Io(_)),
                "last error {win32} must stay an I/O error"
            );
        }
    }

    /// Pins the **environment fact** that a missing file fails with its own code and no shell UI
    /// under `SEE_MASK_FLAG_NO_UI` — without the flag the shell shows an error box, and closing it
    /// returns `ERROR_CANCELLED`, which would be read as the user's cancel (measured 2026-10-31).
    ///
    /// Ignored by default: should the flag be lost, the box waits for a person and the run hangs.
    /// To run: `cargo test --lib execute_tests::a_missing_file -- --ignored`
    #[test]
    #[ignore = "raises the real shell; a regression shows a modal box that waits for a person"]
    fn a_missing_file_is_a_failure_not_a_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing-2904.bat");

        let result = execute(&missing, None);

        assert!(
            matches!(result, Err(AppError::Io(_))),
            "a missing file should be an I/O error: {result:?}"
        );
    }
}

/// The rules for the matching keys (#1785). The part that can be pinned without raising the shell.
#[cfg(test)]
mod match_tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    /// A `$R` path that has the given lone surrogate in its **extension**. The `$R` name in the
    /// Recycle Bin inherits only the extension from the original name, so this is the form in which
    /// invalid UTF-16 gets in here (measured). Changing `lead` gives separate paths that an
    /// implementation going through `to_string_lossy()` would **collapse into the same `U+FFFD` and
    /// become indistinguishable**.
    fn lone_surrogate_trash_path(lead: u16) -> PathBuf {
        let mut wide: Vec<u16> = r"C:\$Recycle.Bin\S-1-5-21-1\$R056RJY."
            .encode_utf16()
            .collect();
        wide.push(lead);
        wide.extend("txt".encode_utf16());
        PathBuf::from(OsString::from_wide(&wide))
    }

    fn remaining_of(paths: &[PathBuf]) -> Vec<(MatchKey, PathBuf)> {
        paths
            .iter()
            .map(|p| (MatchKey::of_path(p), p.clone()))
            .collect()
    }

    fn name_of(path: &Path) -> Option<OsString> {
        Some(path.as_os_str().to_os_string())
    }

    /// The matching holds even for a name that is not valid UTF-16 (the core of this Issue, #1785).
    ///
    /// Before the fix this was folded into an empty string by `display_name`
    /// (`PWSTR::to_string()`), and on a real machine it became `RestoreFailed` /
    /// `RecycleBinDeleteFailed`.
    #[test]
    fn a_lone_surrogate_name_still_matches() {
        let path = lone_surrogate_trash_path(0xD83D);
        let remaining = remaining_of(std::slice::from_ref(&path));

        assert_eq!(match_position(&remaining, &[name_of(&path), None]), Some(0));
        assert_eq!(match_position(&remaining, &[None, name_of(&path)]), Some(0));
    }

    /// **Two items that differ only in a lone surrogate are not confused.**
    ///
    /// In an implementation that goes through `to_string_lossy()` both collapse into `U+FFFD` and
    /// get the same key. For a restore, a different item just comes back, but for a permanent
    /// deletion it **deletes a different item**.
    #[test]
    fn lone_surrogates_stay_distinct() {
        let a = lone_surrogate_trash_path(0xD800);
        let b = lone_surrogate_trash_path(0xD801);
        assert_eq!(
            a.to_string_lossy(),
            b.to_string_lossy(),
            "premise: two paths that the lossy conversion cannot tell apart"
        );
        let remaining = remaining_of(&[a.clone(), b.clone()]);

        assert_eq!(match_position(&remaining, &[name_of(&a), None]), Some(0));
        assert_eq!(match_position(&remaining, &[name_of(&b), None]), Some(1));
    }

    /// Variations in letter case are folded (Windows paths do not distinguish case).
    #[test]
    fn case_is_folded() {
        let stored = PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1\$R056RJY.TXT");
        let remaining = remaining_of(std::slice::from_ref(&stored));
        let seen = PathBuf::from(r"c:\$recycle.bin\s-1-5-21-1\$r056rjy.txt");

        assert_eq!(match_position(&remaining, &[name_of(&seen), None]), Some(0));
    }

    /// **Items that could not be named are not tied together.**
    ///
    /// Both `None` (a failure of `GetDisplayName`) and a length of 0 mean "the name could not be
    /// obtained", not "the name is empty". Making these match would restore or permanently delete
    /// an unrelated item.
    #[test]
    fn unnamed_items_match_nothing() {
        let real = PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1\$R056RJY.txt");
        let remaining = remaining_of(&[PathBuf::new(), real.clone()]);

        assert_eq!(
            match_position(&remaining, &[None, None]),
            None,
            "could not be obtained"
        );
        assert_eq!(
            match_position(&remaining, &[Some(OsString::new()), None]),
            None,
            "a length of 0 is not a name"
        );
        assert_eq!(
            match_position(&remaining, &[name_of(&real), None]),
            Some(1),
            "skips the empty remaining target and hits the intended item"
        );
    }

    /// **A collapsed spelling matches nothing** (pins the result of removing stage 2 in #1789).
    ///
    /// At the time of #1785 the upstream (`ShellFileSystem`) built the row paths with
    /// `String::from_utf16_lossy`, so a stage that picks up collapsed spellings was in place. In
    /// #1789 the upstream stopped collapsing, so this stage is not just "unnecessary" but
    /// **harmful** — with the folded key, two items that differ only in a lone surrogate get the
    /// same key, and `position` returns the first match. That is, it **permanently deletes a
    /// different item**. Having a folding stage does not make a collapsed entry point correct, so
    /// **not finding is better than confusing**.
    ///
    /// This test pins that policy with the equation "`None` for a collapsed spelling". It fails if
    /// the folding stage is brought back.
    #[test]
    fn a_folded_row_path_matches_nothing() {
        let raw = lone_surrogate_trash_path(0xD83D);
        let folded = PathBuf::from(raw.to_string_lossy().into_owned());
        assert!(
            folded.to_string_lossy().contains('\u{FFFD}'),
            "premise: a collapsed spelling could be built"
        );

        // The remaining target is the collapsed side; what the shell enumeration returns is the raw
        // side.
        let remaining = remaining_of(std::slice::from_ref(&folded));
        assert_eq!(
            match_position(&remaining, &[name_of(&raw), None]),
            None,
            "must not hit a collapsed spelling (it would confuse and permanently delete)"
        );
    }

    /// **Even with a collapsed spelling mixed in, the counterpart that can be named raw is taken
    /// correctly.**
    ///
    /// A collapsed row and a raw row can sit in the same remaining targets (when entry points are
    /// mixed). Even with the collapsed side placed first, only the raw side hits.
    #[test]
    fn an_exact_match_is_taken_past_a_folded_one() {
        let raw = lone_surrogate_trash_path(0xD83D);
        let folded = PathBuf::from(raw.to_string_lossy().into_owned());
        // Place the collapsed side first — 0 would be returned if the folding stage remained.
        let remaining = remaining_of(&[folded, raw.clone()]);

        assert_eq!(match_position(&remaining, &[name_of(&raw), None]), Some(1));
    }

    /// Returns nothing for a name that does not match (does not grab an unrelated item).
    #[test]
    fn a_different_path_does_not_match() {
        let stored = PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1\$R056RJY.txt");
        let other = PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1\$RZZZZZZZ.txt");
        let remaining = remaining_of(std::slice::from_ref(&stored));

        assert_eq!(match_position(&remaining, &[name_of(&other), None]), None);
    }
}

/// The rule of a bulk operation, "a single failure does not cut it off" (#1935).
#[cfg(test)]
mod apply_to_all_tests {
    use super::*;

    fn run_over(outcomes: &[bool]) -> (usize, Vec<usize>) {
        let mut seen = Vec::new();
        let failed = apply_to_all(outcomes, |ok| {
            seen.push(seen.len());
            if *ok {
                Ok(())
            } else {
                Err(AppError::RestoreFailed(1))
            }
        });
        (failed, seen)
    }

    /// If everything succeeds, there are 0 failures.
    #[test]
    fn nothing_fails_when_every_item_succeeds() {
        let (failed, seen) = run_over(&[true, true, true]);
        assert_eq!(failed, 0);
        assert_eq!(seen.len(), 3, "not applied to all items");
    }

    /// **A mid-way failure does not drag down what follows.**
    ///
    /// Looking at the count alone, even a cut-off adds up as "1 failure", so it also looks at **the
    /// number of times it was applied**.
    ///
    /// **Only [`apply_to_all`] is pinned.** The wiring on the caller side — the mutation where
    /// [`restore_items`] goes back to `for … { invoke_undelete(child, hwnd)?; }` — is not caught
    /// here (`seen.len()` stays 3). That is a route that raises the shell, and there is no way to
    /// produce a failure there. **What guarantees it is having made the rule live in one place, not
    /// the test.**
    #[test]
    fn a_failure_in_the_middle_does_not_stop_the_rest() {
        let (failed, seen) = run_over(&[true, false, true]);
        assert_eq!(failed, 1, "failure count");
        assert_eq!(
            seen.len(),
            3,
            "what follows the failure was not applied (it cut off)"
        );
    }

    /// Even if everything fails, it is applied to every item, and the count is that total.
    #[test]
    fn every_failure_is_counted() {
        let (failed, seen) = run_over(&[false, false, false]);
        assert_eq!(failed, 3);
        assert_eq!(seen.len(), 3);
    }

    /// If empty, nothing is called and the count is 0 (the case where the Recycle Bin is empty).
    #[test]
    fn an_empty_batch_fails_nothing() {
        let (failed, seen) = run_over(&[]);
        assert_eq!(failed, 0);
        assert!(seen.is_empty());
    }
}

/// The range test of the sweep (#1920).
#[cfg(test)]
mod sweep_tests {
    use super::*;

    /// The range is two things, "the same" and "under". **A different thing whose name merely has a
    /// prefix is not read as under.**
    ///
    /// What is matched against is **any path in the Recycle Bin** — including the user's own
    /// items — so with a plain string prefix the sweep of `…\nextfiler_test_1_a` would also drag
    /// in items sent from `…\nextfiler_test_1_abc`.
    ///
    /// (**Siblings** made by [`temp_dir`](crate::tests::recycle_bin::temp_dir) do not take this
    /// form. The random part of `tempfile` is a fixed 6 characters, so the same prefix means the
    /// same name length. What is dangerous is only an arbitrary path outside the temporary
    /// directories.)
    #[test]
    fn the_scope_is_the_directory_itself_and_below_it_only() {
        let root = Path::new(r"C:\Temp\nextfiler_test_1_a");

        assert!(is_under(root, root), "itself is within the range");
        assert!(is_under(Path::new(r"C:\Temp\nextfiler_test_1_a\src"), root));
        assert!(is_under(
            Path::new(r"C:\Temp\nextfiler_test_1_a\src\deep"),
            root
        ));

        assert!(
            !is_under(Path::new(r"C:\Temp\nextfiler_test_1_ab"), root),
            "a sibling whose name is merely a prefix must not be read as under"
        );
        assert!(
            !is_under(Path::new(r"C:\Temp\nextfiler_test_1_ab\src"), root),
            "the same goes for what is under it"
        );
        assert!(
            !is_under(Path::new(r"C:\Temp"), root),
            "the parent is outside the range"
        );
        assert!(!is_under(Path::new(r"D:\Temp\nextfiler_test_1_a"), root));
    }

    /// Case is not distinguished (there is no guarantee that the spelling the shell returns and the
    /// spelling of `TempDir` agree).
    #[test]
    fn the_scope_ignores_case() {
        assert!(is_under(
            Path::new(r"C:\TEMP\NEXTFILER_TEST_1_A\SRC"),
            Path::new(r"C:\Temp\nextfiler_test_1_a")
        ));
    }

    /// The property name exists.
    ///
    /// Even a wrong name **still compiles** (it is a string). If the mistake goes unnoticed, the
    /// sweep always yields 0 items and nobody notices that leftovers came back — the same nature
    /// as the reason the `verb` names are shared as constants ([`UNDELETE_VERB`]).
    ///
    /// `PSGetPropertyKeyFromName` **requires COM initialization** (it returns
    /// `CO_E_NOTINITIALIZED` if uninitialized; measured). The same goes for the side that uses the
    /// sweep, so [`SweptTempDir`](crate::tests::recycle_bin::SweptTempDir) is used together with
    /// `ComScope`.
    #[test]
    fn the_deleted_from_property_name_resolves() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        deleted_from_key().expect("System.Recycle.DeletedFrom cannot be looked up");
    }
}

/// Tests of the rule that measures the results of a deletion by the real item (#1765). The part
/// that can be pinned without raising the shell.
#[cfg(test)]
mod probe_tests {
    use super::*;

    /// Only what vanished goes into `deleted`, and the mark is set if even one vanished.
    ///
    /// **An item that remains must not be put into `deleted`** — canceling the shell's confirmation
    /// leaves everything, so setting the mark there would block `Z` with "an operation that did
    /// nothing".
    #[test]
    fn only_the_vanished_paths_are_counted_as_deleted() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let gone = dir.path().join("$RGONE.txt");
        let left = dir.path().join("$RLEFT.txt");
        std::fs::write(&left, b"x").expect("write");

        let all_gone = probe_delete_outcome(std::slice::from_ref(&gone));
        assert_eq!(all_gone.deleted, vec![gone.clone()]);
        assert!(all_gone.deleted_any, "the mark is set if it vanished");
        assert!(
            all_gone.trashed.is_empty(),
            "a permanent deletion has no material for restoring"
        );

        let cancelled = probe_delete_outcome(std::slice::from_ref(&left));
        assert!(
            cancelled.deleted.is_empty() && !cancelled.deleted_any,
            "if everything remains there are no results (equivalent to a cancel)"
        );

        let partial = probe_delete_outcome(&[gone.clone(), left.clone()]);
        assert_eq!(
            partial.deleted,
            vec![gone],
            "an item that remained must not be counted as vanished"
        );
        assert!(partial.deleted_any, "the mark is set if even one vanished");
    }

    /// The results of a restore are also **measured by the real item** (#1784). If it vanished from
    /// the Recycle Bin, it came back.
    ///
    /// `undelete` returns `Ok` even when the conflict dialog is canceled, so the return value
    /// cannot tell "restored" from "passed over". A change that goes back to the return value here
    /// fails in the "everything remains" case.
    #[test]
    fn restoring_is_measured_by_the_items_leaving_the_bin() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let gone = dir.path().join("$RGONE.txt");
        let left = dir.path().join("$RLEFT.txt");
        std::fs::write(&left, b"x").expect("write");

        assert!(
            probe_restore_outcome(std::slice::from_ref(&gone)).restored_any,
            "if it vanished from the Recycle Bin it came back"
        );
        assert!(
            !probe_restore_outcome(std::slice::from_ref(&left)).restored_any,
            "everything remaining is a cancel — must not be pushed even if success was returned"
        );
        assert!(
            !probe_restore_outcome(&[]).restored_any,
            "if the matching found 0 items there are no results (this call moved nothing)"
        );
        assert!(
            probe_restore_outcome(&[left.clone(), gone.clone()]).restored_any,
            "the mark is set if even one came back"
        );

        // For the operation log (#3030): every item is checked, so an item left behind after one
        // that came back is still seen. An early return at the first vanished item fails here.
        assert!(
            !probe_restore_outcome(std::slice::from_ref(&gone)).unconfirmed,
            "everything came back"
        );
        let partial = probe_restore_outcome(&[gone, left]);
        assert!(
            partial.restored_any && partial.unconfirmed,
            "one came back and one was left behind: {partial:?}"
        );
    }

    /// The results of "Empty Recycle Bin" are decided by **whether the real item vanished** (not by
    /// the return value).
    ///
    /// `SHEmptyRecycleBin` returns `S_OK` even on a cancel (measured on Windows 11. On a real
    /// machine too, the version that judged by the return value blocked `Z` just from canceling). A
    /// change that goes back to the return value here fails in the "the sample remains" case.
    #[test]
    fn emptying_is_measured_by_the_sample_not_by_the_return_value() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let gone = dir.path().join("$RGONE.txt");
        let left = dir.path().join("$RLEFT.txt");
        std::fs::write(&left, b"x").expect("write");

        assert!(
            empty_deleted_any(&Ok(RecycleBinSample::Path(gone)), None, true),
            "if the sample vanished the real items were lost"
        );
        assert!(
            !empty_deleted_any(&Ok(RecycleBinSample::Path(left)), None, true),
            "the sample remaining is a cancel — must not be pushed even if success was returned"
        );
        assert!(
            !empty_deleted_any(&Ok(RecycleBinSample::Empty), None, true),
            "if it was empty from the start there is nothing to lose"
        );
    }

    /// A sample that cannot be named is decided by **measuring once more after the run** (the
    /// second round of review P2).
    ///
    /// Substituting `api_ok` here would, since `SHEmptyRecycleBin` returns success even on a
    /// cancel, **push a record just from canceling**. Conversely, making it a flat `false` would
    /// not push even though it was really emptied. Both are directions in which the behavior of
    /// `Z` goes wrong on a real machine, so both sides are pinned.
    #[test]
    fn an_unnamed_sample_is_decided_by_the_state_after_the_call() {
        let unnamed = || Ok(RecycleBinSample::Unnamed);
        let unreadable = || Err(AppError::Io(std::io::Error::other("probe failed")));

        for before in [unnamed(), unreadable()] {
            assert!(
                empty_deleted_any(&before, Some(true), true),
                "if it became empty the real items were lost ({before:?})"
            );
            assert!(
                !empty_deleted_any(&before, Some(false), true),
                "items still remaining is a cancel — not pushed even if success was returned ({before:?})"
            );
        }

        // Rely on the return value only when neither before nor after could be measured (the mark
        // goes to the assertive side).
        assert!(
            empty_deleted_any(&unreadable(), None, true),
            "if it could not be measured both times, fall to the assertive side"
        );
        assert!(
            !empty_deleted_any(&unreadable(), None, false),
            "if the API itself failed the real items were not lost"
        );
    }

    /// An item whose name could not be obtained is **`Unnamed`, not `Empty`** (review P2).
    ///
    /// Falling to `Empty` makes `empty_deleted_any` return `false`, and no record is pushed even
    /// though it was really emptied — the next `Z` undoes the unrelated operation before it.
    #[test]
    fn a_sampled_item_without_a_name_is_unnamed_not_empty() {
        use std::ffi::OsString;

        let named = sample_from_names(&[Some(OsString::from("C:\\$Recycle.Bin\\S-1\\$RAAA.txt"))]);
        assert!(matches!(named, RecycleBinSample::Path(_)));

        // Pick it up even when only one could be obtained (DESKTOPABSOLUTEPARSING returns even if
        // FILESYSPATH is empty).
        let fallback = sample_from_names(&[
            None,
            Some(OsString::from("C:\\$Recycle.Bin\\S-1\\$RBBB.txt")),
        ]);
        assert!(matches!(fallback, RecycleBinSample::Path(_)));

        // An empty string is "not a name", so it is not taken.
        assert!(matches!(
            sample_from_names(&[Some(OsString::new()), None]),
            RecycleBinSample::Unnamed
        ));
        assert!(matches!(
            sample_from_names(&[None, None]),
            RecycleBinSample::Unnamed
        ));
    }

    /// If the targets are empty (the matching found none), the results are empty too.
    #[test]
    fn nothing_matched_means_no_outcome() {
        let outcome = probe_delete_outcome(&[]);
        assert_eq!(outcome, DeleteOutcome::none());
    }
}

/// Tests that hit the real Recycle Bin namespace (#1600).
///
/// What is pinned here is the premise that **the verbs this module calls by name actually exist**.
/// A verb name is a string, so even if the spelling is wrong or the shell stops providing it, it
/// still compiles and only returns `E_INVALIDARG` at runtime. In #1564, #1572 and #1604 alike,
/// nobody could tell what was happening until the API was hit directly on a real machine.
#[cfg(test)]
mod live_shell_tests {
    use super::*;
    use crate::infrastructure::com_scope::ComScope;
    use crate::infrastructure::local_filesystem::LocalFileSystem;
    use crate::tests::recycle_bin::{self, Recycled};
    use windows::Win32::UI::Shell::GCS_VERBW;
    use windows::Win32::UI::WindowsAndMessaging::{GetMenuItemCount, GetMenuItemID};

    /// Collects the **canonical verbs** that the context menu of `item` exposes.
    ///
    /// It looks at `GCS_VERBW`, not the display name ("Delete(&D)" in the Japanese UI). The display
    /// name is locale-dependent, and what can be passed to `InvokeCommand` is the canonical verb.
    fn canonical_verbs(item: &IShellItem) -> Vec<String> {
        // SAFETY: `item` is a valid IShellItem obtained by the enumeration. BHID_SFUIObject is the
        // BHID of IContextMenu.
        let ctx: IContextMenu = unsafe { item.BindToHandler(None, &BHID_SFUIObject) }
            .expect("can get the IContextMenu of a Recycle Bin item");
        // SAFETY: CreatePopupMenu returns a valid HMENU.
        let menu = unsafe { CreatePopupMenu() }.expect("menu");
        let mut verbs = Vec::new();
        // SAFETY: `ctx` / `menu` are valid. QueryContextMenu builds the verb map, and the
        //         following GetMenuItemID / GetCommandString refer only to ids within that range.
        //         `buf` is a fixed-length buffer handed over only for the duration of the call,
        //         and its **element count** is passed as `cchMax` (the `cchMax` of `GCS_VERBW` is a
        //         character count, not a byte count. Passing `buf.len() * 2` would tell the handler
        //         that it can write 256 characters into a 128-element buffer).
        unsafe {
            let _ = ctx.QueryContextMenu(menu, 0, 1, 0x7FFF, CMF_NORMAL);
            for i in 0..GetMenuItemCount(Some(menu)) {
                let id = GetMenuItemID(menu, i);
                // Pass only the ids of real commands to `GetCommandString`. A submenu is
                // `u32::MAX` and a separator has no identifier (`0` is returned), so drop both —
                // letting `0` through would make the `id - 1` below underflow and panic in a debug
                // build.
                if id == 0 || id == u32::MAX {
                    continue;
                }
                let mut buf = [0u16; 128];
                // `idcmd` is an offset from the idCmdFirst passed to QueryContextMenu.
                if ctx
                    .GetCommandString(
                        (id - 1) as usize,
                        GCS_VERBW,
                        None,
                        windows::core::PSTR(buf.as_mut_ptr() as *mut u8),
                        buf.len() as u32,
                    )
                    .is_ok()
                {
                    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                    verbs.push(String::from_utf16_lossy(&buf[..end]));
                }
            }
            let _ = DestroyMenu(menu);
        }
        verbs
    }

    /// An item in the Recycle Bin has `delete` and `undelete`, and does **not** have `rename`.
    ///
    /// - That `delete` exists is the premise of [`delete_recycle_bin_items`] (#1600).
    /// - That `rename` does not exist is the ground for opening only deletion with
    ///   `needs_deletable_target` of `command_registry` while leaving rename as
    ///   [`needs_writable_target`].
    ///
    /// It looks only at items it sent to the Recycle Bin itself. It does not depend on the contents
    /// of the user's Recycle Bin (if it quietly passed on an empty Recycle Bin, this equation would
    /// guard nothing). **It does not run `delete`** — this verb shows the shell's confirmation
    /// dialog (not suppressed even by `CMIC_MASK_FLAG_NO_UI`; measured), and an automatic run stops
    /// there.
    ///
    /// The cleanup is done by the `Drop` of [`Recycled`]. It used to call `restore_items` on the
    /// **last line** here, so a run that failed at an `assert!` midway was left in the real
    /// Recycle Bin (#1786).
    ///
    /// **It does not run `undelete` either** (#2683). Running a verb registers with the shell's
    /// progress aggregation (`OperationStatusWindow`), and there is no way to suppress it (the doc
    /// of [`items_deleted_under`]). That the real `undelete` works is confirmed by the manually
    /// run [`the_undelete_verb_restores_a_plain_and_a_lone_surrogate_row`].
    #[test]
    fn a_recycled_item_exposes_delete_but_not_rename() {
        let _com = ComScope::new();
        let dir = recycle_bin::temp_dir();
        let file = dir.path().join("nextfiler_verb_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        let (trash, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("can be sent to the Recycle Bin");
        let trash_paths: Vec<PathBuf> = trash.trash_paths();
        assert_eq!(
            trash_paths.len(),
            1,
            "failed to capture the path inside the Recycle Bin (if the capture of #563 breaks, this test loses its target)"
        );

        let (matched, missing) =
            match_recycle_bin_items(&trash_paths).expect("can enumerate the Recycle Bin");
        assert_eq!(
            missing, 0,
            "the item just sent is not found in the Recycle Bin"
        );
        let verbs = canonical_verbs(&matched.items[0]);

        // Check against **the very constants the implementation passes**. Rewriting string literals
        // here would leave the test green even if the implementation's spelling changed.
        for verb in [DELETE_VERB, UNDELETE_VERB] {
            let name = std::str::from_utf8(&verb[..verb.len() - 1]).expect("ASCII");
            assert!(
                verbs.iter().any(|v| v == name),
                "the Recycle Bin item has no {name} verb (what was obtained is {verbs:?})"
            );
        }
        assert!(
            !verbs.iter().any(|v| v == "rename"),
            "the Recycle Bin item has a rename verb — revisit the decision to open rename ({verbs:?})"
        );
    }

    /// The matching holds even for a Recycle Bin item whose name is not valid UTF-16 (#1785).
    ///
    /// **The `$R` name inherits only the extension from the original name**, so invalid UTF-16 gets
    /// into a path inside the Recycle Bin only when it is in the extension (this test pins that
    /// premise as well — if the way it is inherited changes, the assert on `has_lone_surrogate`
    /// fails and we notice).
    ///
    /// Before the fix this gave `missing == 1`, which users saw on a real machine as
    /// `RestoreFailed(1)`. It measures up to the matching and does not run `undelete` itself
    /// (#2683. The reason and the substitute check are in the doc of
    /// [`a_recycled_item_exposes_delete_but_not_rename`]).
    #[test]
    fn an_item_with_a_lone_surrogate_name_is_matched() {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};

        let _com = ComScope::new();
        let dir = recycle_bin::temp_dir();
        // A name with a lone surrogate in the extension (the only part inherited by the `$R` name).
        let mut wide: Vec<u16> = "nextfiler_surrogate_probe.".encode_utf16().collect();
        wide.push(0xD83D);
        wide.extend("txt".encode_utf16());
        let file = dir.path().join(std::ffi::OsString::from_wide(&wide));
        std::fs::write(&file, b"x").expect("write");

        let (trash, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("can be sent to the Recycle Bin");
        let trash_paths: Vec<PathBuf> = trash.trash_paths();
        assert_eq!(
            trash_paths.len(),
            1,
            "failed to capture the path inside the Recycle Bin (if the capture of #563 breaks, this test loses its target)"
        );
        let has_lone_surrogate = trash_paths[0]
            .as_os_str()
            .encode_wide()
            .any(|c| (0xD800..0xE000).contains(&c));
        assert!(
            has_lone_surrogate,
            "no lone surrogate remains in the path inside the Recycle Bin ({:?}) — \
             if the `$R` name no longer inherits the extension, this test is not measuring #1785",
            trash_paths[0]
        );

        let (matched, missing) =
            match_recycle_bin_items(&trash_paths).expect("can enumerate the Recycle Bin");
        assert_eq!(
            missing, 0,
            "the item with a name that is not valid UTF-16 is not found by the matching (#1785)"
        );
        assert_eq!(matched.items.len(), 1);
    }

    /// **The matching holds from the path of a row in the Recycle Bin view** (the entry point users
    /// go through, #1785).
    ///
    /// Both restore (`handle_restore_items`) and permanent deletion pass the path of the selected
    /// row. That row is built by `ShellFileSystem`. At the time of #1785 the parsing name went
    /// through `String::from_utf16_lossy` and the **lone surrogate collapsed into `U+FFFD`**, and
    /// this was worked around by placing a second stage on the matching side that folds to lossy.
    /// In #1789 the upstream began building it losslessly as an `OsString`, so this pins that **the
    /// row's path stays raw** and that **it matches with the raw-only check**.
    ///
    /// If the row collapses again, the assert on `U+FFFD` fails. The second stage no longer exists,
    /// so a collapsed row simply becomes `missing` — **not finding is better than confusing** (see
    /// the comment of [`match_position`]).
    #[test]
    fn a_lone_surrogate_row_from_the_recycle_bin_view_is_matched() {
        use crate::domain::file_system::collect_directory;
        use crate::infrastructure::shell_filesystem::ShellFileSystem;
        use std::os::windows::ffi::OsStringExt;

        let _com = ComScope::new();
        let dir = recycle_bin::temp_dir();
        let mut wide: Vec<u16> = "nextfiler_surrogate_row_probe.".encode_utf16().collect();
        wide.push(0xD83D);
        wide.extend("txt".encode_utf16());
        let file = dir.path().join(std::ffi::OsString::from_wide(&wide));
        std::fs::write(&file, b"x").expect("write");

        let (trash, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("can be sent to the Recycle Bin");
        let trash_paths: Vec<PathBuf> = trash.trash_paths();
        assert_eq!(
            trash_paths.len(),
            1,
            "failed to capture the path inside the Recycle Bin"
        );

        // Enumerate by the same route as the Recycle Bin view and pick up the row of the item just
        // sent. The tag part of the `$R` name is unique per deletion, so it does not depend on the
        // contents of the user's Recycle Bin.
        let tag: String = trash_paths[0]
            .file_stem()
            .expect("$R name")
            .to_string_lossy()
            .into_owned();
        let rows = collect_directory(&ShellFileSystem::new(), Path::new(RECYCLE_BIN_PARSING_NAME))
            .expect("can enumerate the Recycle Bin");
        let row = rows
            .iter()
            .find(|r| r.path.to_string_lossy().contains(&tag))
            .unwrap_or_else(|| panic!("row of the sent item not found (tag={tag})"));

        // Whether it collapsed is judged by the **code-unit sequence**. `to_string_lossy()` maps
        // even a lone surrogate that is still raw to `U+FFFD`, so judging by that would read a
        // correct row as "collapsed".
        assert!(
            !crate::infrastructure::path_identity::wide(&row.path).contains(&0xFFFD),
            "the row's path contains a replacement character (the upstream builds the parsing name lossily, #1789): {:?}",
            row.path
        );
        assert!(
            crate::infrastructure::path_identity::same_path(&row.path, &trash_paths[0]),
            "the row's path does not match the real item ({:?}) down to the spelling: {:?}",
            trash_paths[0],
            row.path
        );

        let (matched, missing) = match_recycle_bin_items(std::slice::from_ref(&row.path))
            .expect("can enumerate the Recycle Bin");
        assert_eq!(
            missing, 0,
            "cannot match from the view's row — the main route of restore / permanent deletion is not fixed (#1785)"
        );
        assert_eq!(matched.items.len(), 1);
    }

    /// **The real `undelete` verb can restore to the original location** — an item with an ordinary
    /// name and an item with a lone-surrogate name picked up from the Recycle Bin view's row, in
    /// one [`restore_items`] (moved here from the three above in #2683). It used to run the real
    /// `undelete` also for "lone surrogate × `$R` path", but that was left out — the matching
    /// ([`match_recycle_bin_items`]) remains in the default tests for all three forms, and the verb
    /// call after the matching is the same regardless of the form of the entry point's path.
    ///
    /// # Why it is manually run (`#[ignore]`)
    ///
    /// Running a verb registers with the shell's progress aggregation (class
    /// `OperationStatusWindow`), and there is no way to suppress it (the doc of
    /// [`items_deleted_under`]. Even when hit from a thread moved to another desktop, the window is
    /// created by the shell's own thread on the default desktop — measured in #2683). Putting it in
    /// the default `cargo test` would show a progress window on the developer's screen on every
    /// run. **Run it by hand when you change how `undelete` is called**:
    ///
    /// ```text
    /// cargo test --lib -- --ignored the_undelete_verb_restores_a_plain_and_a_lone_surrogate_row
    /// ```
    ///
    /// Adding a test that hits a verb without `#[ignore]` turns
    /// `tests/shell_verb_test_ignored_test.rs` red.
    #[test]
    #[ignore = "the shell's progress window (OperationStatusWindow) appears, so run manually (#2683)"]
    fn the_undelete_verb_restores_a_plain_and_a_lone_surrogate_row() {
        use crate::domain::file_system::collect_directory;
        use crate::infrastructure::shell_filesystem::ShellFileSystem;
        use std::os::windows::ffi::OsStringExt;

        let _com = ComScope::new();
        let dir = recycle_bin::temp_dir();
        let plain = dir.path().join("nextfiler_undelete_probe.txt");
        let mut wide: Vec<u16> = "nextfiler_undelete_surrogate_probe."
            .encode_utf16()
            .collect();
        wide.push(0xD83D);
        wide.extend("txt".encode_utf16());
        let surrogate = dir.path().join(std::ffi::OsString::from_wide(&wide));
        for file in [&plain, &surrogate] {
            std::fs::write(file, b"x").expect("write");
        }

        let (trash, result) =
            Recycled::send(&LocalFileSystem::new(), &[plain.clone(), surrogate.clone()]);
        result.expect("can be sent to the Recycle Bin");
        let trash_paths: Vec<PathBuf> = trash.trash_paths();
        assert_eq!(
            trash_paths.len(),
            2,
            "failed to capture the path inside the Recycle Bin"
        );
        // The `$R` name inherits the extension, so only the lone-surrogate side cannot be mapped to
        // UTF-8.
        let surrogate_trash = trash_paths
            .iter()
            .find(|p| p.to_str().is_none())
            .expect("there is a `$R` path with a lone surrogate")
            .clone();

        // For the lone-surrogate side, pass **the view's row path** (the same material that
        // `handle_restore_items` passes from the selected row).
        let tag: String = surrogate_trash
            .file_stem()
            .expect("$R name")
            .to_string_lossy()
            .into_owned();
        let rows = collect_directory(&ShellFileSystem::new(), Path::new(RECYCLE_BIN_PARSING_NAME))
            .expect("can enumerate the Recycle Bin");
        let row = rows
            .iter()
            .find(|r| r.path.to_string_lossy().contains(&tag))
            .unwrap_or_else(|| panic!("row of the sent item not found (tag={tag})"));
        let plain_trash = trash_paths
            .iter()
            .find(|p| p.to_str().is_some())
            .expect("there is a `$R` path with an ordinary name")
            .clone();

        let (outcome, result) = restore_items(&[plain_trash, row.path.clone()], None);
        result.expect("can be restored to the original place");
        assert!(
            plain.exists(),
            "the item with an ordinary name was not restored"
        );
        assert!(
            surrogate.exists(),
            "the item passed from the view's row was not restored"
        );
        // The results must be set (#1784). If they are not, nothing is pushed to the history, and
        // the next `Z` undoes the unrelated operation before it. **Measure it separately from
        // whether the real item came back** — `Ok` does not mean results.
        assert!(
            outcome.restored_any,
            "it came back but the results are not set (#1784)"
        );
    }
}
