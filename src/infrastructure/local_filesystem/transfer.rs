use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{
    ArrivedBelow, FailureDetail, MergedArrivals, NativeCopyOutcome, TransferDest, UnfinishedItem,
    UnfinishedKind,
};
use crate::domain::job_ui::{ConflictResolver, UnattendedPolicy};
use crate::infrastructure::local_filesystem::display_names;
use crate::infrastructure::local_filesystem::progress_sink::{ProgressSink, TransferCapture};
use crate::infrastructure::local_filesystem::total_bytes;
use crate::infrastructure::local_filesystem::validation;
use crate::infrastructure::local_filesystem::win32_error_codes;
use crate::infrastructure::local_filesystem::win32_error_codes::PostItemVerdict;
use crate::infrastructure::local_filesystem::write_denied::is_access_denied;
use crate::infrastructure::process_launch::to_wide;
use crate::infrastructure::restart_manager;
use crate::infrastructure::win32_path;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::GetLongPathNameW;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOCONFIRMMKDIR, FOF_NOERRORUI,
    FOF_RENAMEONCOLLISION, FOF_SILENT, FOFX_KEEPNEWERFILE, FileOperation, IFileOperation,
    IFileOperationProgressSink, IShellItem, SHCreateItemFromParsingName,
};
use windows::Win32::UI::WindowsAndMessaging::CharLowerBuffW;
use windows::core::PCWSTR;

mod collisions;

/// Normalizes a path into a collation key (long form, lowercase).
///
/// The shell's `SIGDN_FILESYSPATH` always returns a long-form path, but `tempfile` and the like
/// may return a path containing an 8.3 short name (e.g. `RUNNER~1`). Before checking, the path is
/// aligned to the long form with `GetLongPathNameW` and lowercased to match Windows's case
/// insensitivity. When the path does not exist or the call fails, it falls back to the lowercased
/// input (a captured path is already in long form, so it matches).
///
/// The reason the key stays UTF-16 instead of becoming a `String` is that **the key is the
/// identity judgment itself** (#1563). Going through `String` would crush every name that is not
/// valid UTF-16 into U+FFFD, and when several items that differ only in an unpaired surrogate are
/// copied/moved/deleted at once, the capture result of the first item would also be taken for the
/// second — mixing up the destination of Undo and the path in the Recycle Bin.
///
/// **It cannot tell apart two items whose names differ only in case**, which coexist in a
/// case-sensitive folder. To match the results of an operation with the submitted items, use
/// [`PairKey`] and [`pair_by_spelling`] instead (#3387).
///
/// Lowercasing is done with `CharLowerBuffW` (which maps a UTF-16 buffer in place). The surrogate
/// range is not touched, so an unpaired surrogate remains as it is.
///
/// The path is passed to `GetLongPathNameW` with `\\?\` (so that it does not fail beyond
/// `MAX_PATH`; #1327), but it is **always stripped from the key**. The counterpart to match is
/// the ordinary-form path the shell returns with `SIGDN_FILESYSPATH`, and if only one side has the
/// prefix, not a single one matches — a long-path copy/move/delete would miss the destination of
/// Undo and the path in the Recycle Bin altogether.
///
/// The same reason is behind the fact that the fallback on failure **rereads `path`** instead of
/// using `wide` (after conversion). Reusing the converted one would leave the prefix only in the
/// key of a long path for which `GetLongPathNameW` failed.
pub(crate) fn match_key(path: &Path) -> Vec<u16> {
    fold_case(long_form(path))
}

/// The long form of `path`, in the spelling `GetLongPathNameW` returns (the unfolded half of
/// [`match_key`]; the reasons for the prefix and the fallback are written there).
fn long_form(path: &Path) -> Vec<u16> {
    let wide = win32_path::file_api_wide(path);
    // SAFETY: wide is already null-terminated. The first call gets the required length and
    // allocates, and the second call writes.
    let key = unsafe {
        let len = GetLongPathNameW(PCWSTR(wide.as_ptr()), None);
        if len == 0 {
            None
        } else {
            let mut buf = vec![0u16; len as usize];
            let written = GetLongPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf));
            if written == 0 || written as usize >= buf.len() {
                None
            } else {
                buf.truncate(written as usize);
                Some(win32_path::strip_verbatim_prefix(&buf))
            }
        }
    };
    key.unwrap_or_else(|| path.as_os_str().encode_wide().collect())
}

/// Lowercases a UTF-16 path (see [`match_key`]). The length does not change.
fn fold_case(mut key: Vec<u16>) -> Vec<u16> {
    // SAFETY: `key` is a mutable slice under borrow, and CharLowerBuffW rewrites in place only as
    // much as its length.
    unsafe { CharLowerBuffW(&mut key) };
    key
}

/// The key for matching the results of an operation with the submitted items (#3387).
///
/// [`match_key`] alone is not enough: `a.txt` and `A.txt` are two items in a case-sensitive folder
/// but fold to one key, and both would take the result of whichever was reported first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PairKey {
    /// The same value as [`match_key`].
    folded: Vec<u16>,
    /// The long form before folding.
    spelled: Vec<u16>,
}

impl PairKey {
    /// Like [`match_key`], make it **before** the operation for a path the operation removes.
    pub(crate) fn of(path: &Path) -> Self {
        Self::from_long_form(long_form(path))
    }

    pub(crate) fn from_long_form(spelled: Vec<u16>) -> Self {
        Self {
            folded: fold_case(spelled.clone()),
            spelled,
        }
    }

    /// The length of the folded key, which tells how deep a path is among keys that are folded
    /// prefixes of one another (#3400).
    pub(crate) fn folded_len(&self) -> usize {
        self.folded.len()
    }

    /// What follows `self` in `other`'s folded key when `self` is `other` or a folder above it,
    /// starting at the separator (empty for `other` itself). Only a separator position counts,
    /// so that `box` does not pick up `box2\a.txt`.
    pub(crate) fn folded_rest<'k>(&self, other: &'k Self) -> Option<&'k [u16]> {
        let rest = other.folded.strip_prefix(self.folded.as_slice())?;
        (rest.first().is_none_or(|&c| c == u16::from(b'\\'))).then_some(rest)
    }

    /// Whether the long forms are spelled identically.
    pub(crate) fn same_spelling(&self, other: &Self) -> bool {
        self.spelled == other.spelled
    }

    /// The number of components spelled identically. Only meaningful between keys whose folded
    /// forms are equal (folding keeps the length, so the components line up).
    fn closeness(&self, other: &Self) -> usize {
        let is_sep = |c: &u16| *c == u16::from(b'\\');
        self.spelled
            .split(is_sep)
            .zip(other.spelled.split(is_sep))
            .filter(|(a, b)| a == b)
            .count()
    }

    /// For each component of `self` from the last one up, whether `other` spells it the same way
    /// (#3399). `self` is a folded prefix of `other` (folding keeps the length, so the components
    /// line up). Compared as a whole, the closest name to the item wins over shared parents.
    fn spelled_from_the_end(&self, other: &Self) -> Vec<bool> {
        let is_sep = |c: &u16| *c == u16::from(b'\\');
        let mut same: Vec<bool> = self
            .spelled
            .split(is_sep)
            .zip(other.spelled.split(is_sep))
            .map(|(a, b)| a == b)
            .collect();
        same.reverse();
        same
    }
}

/// Which result [`pair_by_spelling`] keeps when several equally close ones belong to one item.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Keep {
    First,
    Last,
}

/// For each of `wanted` (the submitted items), the index of the `reported` result that belongs to
/// it (#3387). `None` if there is none.
///
/// **Each result looks for its owner, not the other way round.** The owner is the item with the
/// same folded key whose spelling is the closest, so
///
/// - a single item is found whatever the case or the 8.3 form it was submitted in
/// - `a.txt` and `A.txt` each get their own result, also when the folder above them was submitted
///   in another case (an exact comparison alone would match neither)
/// - when both were submitted and only `a.txt` was processed, `A.txt` gets nothing. If an item
///   looked up its result and fell back to the folded key, it would pick up the one of `a.txt` and
///   be recorded as done
///
/// Every element is keyed only once by the caller and looked up in an index, because keying is a
/// system call (`GetLongPathNameW`; #2042).
pub(crate) fn pair_by_spelling<'a>(
    wanted: impl IntoIterator<Item = &'a PairKey>,
    reported: impl IntoIterator<Item = PairKey>,
    keep: Keep,
) -> Vec<Option<usize>> {
    let wanted: Vec<&PairKey> = wanted.into_iter().collect();
    let mut by_folded: std::collections::HashMap<&[u16], Vec<usize>> =
        std::collections::HashMap::new();
    for (at, key) in wanted.iter().enumerate() {
        by_folded.entry(&key.folded).or_default().push(at);
    }
    // (closeness, index in `reported`) per wanted item.
    let mut found: Vec<Option<(usize, usize)>> = vec![None; wanted.len()];
    for (index, key) in reported.into_iter().enumerate() {
        let Some(candidates) = by_folded.get(key.folded.as_slice()) else {
            continue;
        };
        let scored = candidates
            .iter()
            .map(|&at| (wanted[at].closeness(&key), at));
        let closest = scored.clone().map(|(score, _)| score).max();
        // The same path submitted twice ties, and both get the result.
        for (score, at) in scored.filter(|(score, _)| Some(*score) == closest) {
            let replaces = found[at]
                .is_none_or(|(kept, _)| score > kept || (score == kept && keep == Keep::Last));
            if replaces {
                found[at] = Some((score, index));
            }
        }
    }
    found
        .into_iter()
        .map(|found| found.map(|(_, index)| index))
        .collect()
}

/// Information on one top-level item, snapshotted before execution (#560).
struct IntendedItem {
    /// The original src path (used as it is for `TransferDest.src`).
    src: PathBuf,
    /// The collation key matched against the captured src (computed before execution = made long
    /// form before it disappears in a move).
    src_key: PairKey,
    /// The fallback destination when a capture is missed (`dest_dir/src name`).
    intended_dest: PathBuf,
    /// The destination folder into which this item is queued. Usually the transfer destination
    /// itself, but when merging into an existing folder with the unattended-mode "skip" (#1448),
    /// it points at the folder beneath it.
    dest_dir: PathBuf,
    /// The collation key of the expected destination (for the overwrite judgment). If it existed
    /// beforehand, the long form can be obtained.
    dest_key: Vec<u16>,
    /// Whether the expected destination already existed before execution (the premise of the
    /// overwrite judgment).
    pre_existed: bool,
    /// The name it goes by at the destination (flatten copy / flatten move #1479). `None` = the
    /// source's name as it is. Passed as it is to the `pszCopyName` of `CopyItem` / `MoveItem`.
    ///
    /// **A child at the place [`expand_colliding_folders`] descended to is always `None`.** Only
    /// the top-level item is renamed, and the names of the contents of an opened folder do not
    /// change ([`intended_dest`](Self::intended_dest) already points at the new name, so the
    /// children go under it with their names unchanged).
    copy_name: Option<String>,
}

/// One item to transfer, and the **name it goes by at the destination** (#1479). `None` = the
/// source's name as it is.
///
/// They are held as a pair because the `partition` that removes abnormal names splits the list —
/// if looked up by index, the moment one is removed the names would shift by one and **an item
/// would be placed under another item's name**.
type NamedSrc = (PathBuf, Option<String>);

#[derive(Clone, Copy, PartialEq, Eq)]
enum TransferMode {
    Copy,
    Move,
}

/// The instruction on how to leave collisions to the shell (#940 / #1448).
///
/// A local-to-local transfer is handed over wholesale to `IFileOperation`, so
/// [`ConflictResolver`]'s `resolve()` is never called — **translating the policy into flags and
/// passing them is the only way to convey it**. The reason it reduces the resolver to this value
/// instead of passing the resolver itself around is to keep the flag mapping in a form that can be
/// unit-tested without COM ([`native_flags`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConflictHandling {
    /// Whether to overwrite was presented to the user before execution and approval was obtained
    /// (folder sync #940).
    pub preapproved: bool,
    /// The default action of unattended mode (#1448). `None` is the current behavior that leaves it
    /// to the OS confirmation dialog.
    pub unattended: Option<UnattendedPolicy>,
}

impl ConflictHandling {
    /// The current behavior that suppresses nothing (leaves it to the OS confirmation dialog).
    pub const ASK: Self = Self {
        preapproved: false,
        unattended: None,
    };

    /// Overwriting is approved before execution (folder sync #940).
    pub const PREAPPROVED: Self = Self {
        preapproved: true,
        unattended: None,
    };

    /// Holds only the unattended-mode policy (#1448).
    pub const fn unattended(policy: UnattendedPolicy) -> Self {
        Self {
            preapproved: false,
            unattended: Some(policy),
        }
    }

    /// Derives it from the resolver. If the caller read the two getters separately, forgetting to
    /// pass just one of them would still type-check.
    pub fn of(conflict: &ConflictResolver<'_>) -> Self {
        Self {
            preapproved: conflict.is_preapproved(),
            unattended: conflict.unattended(),
        }
    }
}

/// Maps [`ConflictHandling`] onto the flags of `IFileOperation`.
///
/// `FOF_SILENT` is always set (#1021. It suppresses the shell's standard progress dialog. It is a
/// flag independent of the confirmation UI, so this alone does not remove the overwrite
/// confirmation). `FOF_ALLOWUNDO` is also always set — a local transfer can be undone because of
/// the record via the shell's Recycle Bin, which has nothing to do with whether it is unattended.
///
/// # There is no flag that corresponds to skip
///
/// `FOF_*` / `FOFX_*` has no "do not write on collision". Instead, [`expand_colliding_folders`]
/// removes the colliding items **before handing them to the shell**.
///
/// # "Keep both" does not merge folders
///
/// `FOF_RENAMEONCOLLISION` creates a colliding folder wholesale under another name and adds not a
/// single item to the existing folder (confirmed on a real file system). Dropping down to
/// file-by-file renaming is also the job of [`expand_colliding_folders`]. The spelling of the
/// other name given is decided by the OS and the locale, so **we do not promise a spelling** —
/// the measurement on Japanese Windows was `dup - コピー.txt`, which differed even from the
/// `dup (2).txt` that the OS confirmation dialog in the same environment uses.
fn native_flags(handling: ConflictHandling) -> FILEOPERATION_FLAGS {
    let mut flags = FOF_ALLOWUNDO | FOF_SILENT;
    // Sync (#940) and unattended mode (#1448) are **looked at separately**. If it were arranged
    // so that removing one still leaves the other suppressing the confirmation, it could not be
    // measured that either gate works on its own.
    if handling.preapproved {
        flags |= FOF_NOCONFIRMATION | FOF_NOCONFIRMMKDIR;
    }
    if let Some(policy) = handling.unattended {
        // The folder-creation confirmation is never shown under any policy (it is a question
        // unrelated to the policy).
        flags |= FOF_NOCONFIRMMKDIR;
        // **The error UI is not shown either** (#1904). Without this, a single failed item makes
        // the shell's modal appear and unattended operation stops there (measurement: copying
        // while the destination was held open exclusively showed the `使用中のフォルダー` ("Folder
        // In Use") dialog; `transfer_outcome_probe`). Rather than silencing failures, it leans
        // toward **capturing the outcomes and showing them in the list at completion** — the error
        // UI stops on every single item, so it is incompatible with the public contract "does not
        // stop on confirmations" in a mass transfer.
        //
        // It is set **only in unattended mode**. The default (`unattended` is `None`) shows the
        // OS error UI as now — that route presumes the user is attached to it, and being able to
        // choose retry on the spot is faster.
        flags |= FOF_NOERRORUI;
        // **The suppression of the overwrite confirmation is not set only for skip.**
        //
        // The other 3 policies leave "do this on collision" to the shell, so without suppressing
        // it the entrusted decision would turn into a dialog. Skip **does not hand over** the
        // colliding items, so normally no confirmation appears even without suppression — if one
        // did, it would be only the real race in which another process created the same name
        // between the existence check of [`expand_colliding_folders`] and `PerformOperations`,
        // and if it were suppressed there, `Skip` would **overwrite the existing item without
        // confirmation** (the exact opposite of the public contract).
        //
        // If a confirmation appears in the race, unattended operation stops, but **stopping is
        // better than breaking**. Since the items are queued in one batch and then executed, the
        // window for a race theoretically always opens.
        if policy != UnattendedPolicy::Skip {
            flags |= FOF_NOCONFIRMATION;
        }
        match policy {
            UnattendedPolicy::Overwrite | UnattendedPolicy::Skip => {}
            // The shell's automatic renaming. The spelling given is decided by the OS and the
            // locale (measurement: Japanese Windows gives `dup - コピー.txt`), so it matches
            // neither the `foo~1.txt` of other file systems (#801) nor the `dup (2).txt` that the
            // OS confirmation dialog in the same environment uses. **The spelling is written
            // nowhere.** What is lacking because folder collisions are not merged is opened by
            // `expand_colliding_folders`.
            UnattendedPolicy::KeepBoth => flags |= FOF_RENAMEONCOLLISION,
            UnattendedPolicy::KeepNewer => flags |= FOFX_KEEPNEWERFILE,
        }
    }
    flags
}

/// Whether it is a **folder that may be descended into** as a source. A reparse point (junction /
/// symbolic link) is false — a junction pointing at its own ancestor makes the scan endlessly
/// deep (the same convention as #1516).
fn is_plain_dir(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    std::fs::symlink_metadata(path)
        .is_ok_and(|m| m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
}

/// Descends into colliding folders and reassembles the items to hand to the shell (#1448).
///
/// `intended` is a pre-transfer snapshot, so `pre_existed` directly means "collides".
///
/// # Why it descends
///
/// For a folder that already exists at the destination, the meaning of copy / move is to **merge
/// what is beneath**, and the policy takes effect on the **individual colliding files**. It aligns
/// to the same granularity as the cross-file-system streaming route, which merges with
/// `create_dir` and resolves per file — if not aligned, the same setting and the same operation
/// would be different things depending on the kind of destination.
///
/// # Which policies need it
///
/// Policies for which the merge works on the shell's side are left alone:
///
/// - **Overwrite** (`FOF_NOCONFIRMATION`) and **"Keep the newer one"** (`FOFX_KEEPNEWERFILE`) take
///   effect per file inside the merge (confirmed on a real file system). Only a collision of a file
///   with a folder is looked for under them (see below).
/// - **Skip** has no corresponding flag, so the colliding leaves are dropped here. If the
///   top-level folder were dropped as a whole without descending, merely because a same-named
///   folder exists at the destination, the 900 items beneath it would not be carried at all and
///   yet it would **return as a success**.
/// - **Keep both** (`FOF_RENAMEONCOLLISION`) **does not merge the folder and creates it wholesale
///   under another name** (confirmed on a real file system. If `box` exists, `box - コピー` is
///   made, and not a single item is added to the existing `box`). So only the colliding folders
///   are opened here, and the leaves are handed to the shell to **rename only the files**.
///
/// It descends **only when there are folders on both sides**, so this function never creates a
/// destination folder (the parent of the place it descended to always exists). It does not
/// descend into a source reparse point (the same convention as #1516. A junction pointing at its
/// own ancestor makes it endlessly deep).
///
/// # Return value
///
/// 1. The items to queue to the shell.
/// 2. Items that **were meant to be carried but could not be handed over** — a folder whose
///    enumeration failed, and children with names the shell cannot address (the same selection
///    that the beginning of [`transfer_items`] makes for the top level). These are the target of
///    `ItemsNotTransferred` (#1720) and are **counted apart from items skipped according to the
///    policy**.
/// 3. **The source folders descended into.** In a move only the children are queued as
///    `MoveItem`, and nothing is issued for the opened source folder itself, so an empty shell
///    remains even after everything is carried (= although it was moved, it looks like a copy).
///    The caller disposes of them after the transfer with [`remove_emptied_sources`].
/// 4. **Items dropped according to the policy** (#1904). Returned apart from 2 — not put into
///    `ItemsNotTransferred`, but put into the list at completion. Settling this with only a
///    `log::info!` was the origin of "the 900 skipped items remain nowhere".
///
/// # A file and a folder with the same name are not handed over (#3409)
///
/// With `FOF_NOCONFIRMATION` (overwrite, and the approved overwrites of sync) the shell **deletes
/// a file that is in the way of a folder and then fails to create the folder** — the file is gone
/// and not in the Recycle Bin (measured). The owner decided that both are left as they are and the
/// item is listed ([`Expansion::other_kind`]). "Keep the newer one" is treated the same so that the
/// list gives the same reason.
///
/// Inside a folder that is merged, only **the branches that lead to such a collision** are opened
/// (the owner's decision): a merge without one is handed to the shell whole, as before, so that
/// the ordinary overwrite does not change. Finding them reads the merged folders once more and
/// looks up each of their items at the destination, before the transfer starts — so it stops when
/// the transfer is cancelled (`cancel`; the only failure, [`AppError::OperationCancelled`]).
fn expand_colliding_folders(
    handling: ConflictHandling,
    intended: Vec<IntendedItem>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Expansion, AppError> {
    // What happens at the place reached at the bottom (a collision that is not two folders).
    let leaves = match handling.unattended {
        Some(UnattendedPolicy::Skip) => Leaves::Drop,
        Some(UnattendedPolicy::KeepBoth) => Leaves::Hand,
        // The shell overwrites (or compares the dates) per file inside the merge; only the items of
        // the other kind must not reach it.
        Some(UnattendedPolicy::Overwrite | UnattendedPolicy::KeepNewer) => Leaves::GuardKinds,
        None if handling.preapproved => Leaves::GuardKinds,
        // The default asks: the shell offers no replacement for an item of the other kind
        // (Try Again / Skip / Cancel; measured in #3409).
        None => {
            return Ok(Expansion {
                kept: intended,
                ..Expansion::default()
            });
        }
    };
    // The merges, as `(source, destination)`, whose subtree has a collision of the other kind.
    // Only these are opened under `GuardKinds`. Keyed by both: one transfer can carry a folder and
    // one inside it to two places, and only the merge with the collision is taken apart.
    let mut branches: HashSet<(PathBuf, PathBuf)> = HashSet::new();
    if leaves == Leaves::GuardKinds {
        for item in &intended {
            if item.pre_existed && is_plain_dir(&item.src) && item.intended_dest.is_dir() {
                branches.extend(other_kind_branches(&item.src, &item.intended_dest, cancel)?);
            }
        }
    }
    let mut out = Expansion::default();
    let Expansion {
        kept,
        unresolved,
        opened,
        skipped,
        other_kind,
    } = &mut out;
    // Descend with an explicit stack. With recursion, the call depth would become the depth of
    // the hierarchy.
    let mut stack = intended;
    stack.reverse();
    // Cancellation is checked per item, while reading a folder and while preparing its children
    // too: a wide merge on a share is slow to take apart (PR#3425 review P2). Nothing has been
    // written yet, so stopping here leaves nothing behind.
    while let Some(item) = stack.pop() {
        if is_cancelled(cancel) {
            return Err(AppError::OperationCancelled);
        }
        if !item.pre_existed {
            kept.push(item);
            continue;
        }
        if leaves == Leaves::GuardKinds {
            if is_other_kind(&item.src, &item.intended_dest) {
                log::info!(
                    "not transferred because an item of the other kind has its name: {:?} -> {:?}",
                    item.src,
                    item.intended_dest
                );
                other_kind.push(item.src);
                continue;
            }
            if !branches.contains(&(item.src.clone(), item.intended_dest.clone())) {
                // No collision of the other kind below: the shell merges it as before.
                kept.push(item);
                continue;
            }
        } else if !(is_plain_dir(&item.src) && item.intended_dest.is_dir()) {
            // A collision that cannot be descended into. Skip drops it, and keep-both hands it to
            // the shell to be renamed.
            if leaves == Leaves::Drop {
                log::info!(
                    "not transferred because of unattended mode (skip): {:?}",
                    item.src
                );
                // The dropped item is **returned to the caller** (#1904). If it were left only in
                // the log, the list would show "0 skipped" and read as "everything was carried".
                skipped.push(item.src);
            } else {
                kept.push(item);
            }
            continue;
        }
        // From here on it is settled that we "descend". Noted for the cleanup of a move.
        opened.push(item.src.clone());
        let mut children = Vec::new();
        match std::fs::read_dir(&item.src) {
            Ok(entries) => {
                let mut unreadable = 0usize;
                for entry in entries {
                    if is_cancelled(cancel) {
                        return Err(AppError::OperationCancelled);
                    }
                    match entry {
                        Ok(entry) => children.push(entry.path()),
                        Err(_) => unreadable += 1,
                    }
                }
                if unreadable > 0 {
                    log::warn!(
                        "cannot read {unreadable} children while merging: {:?}",
                        item.src
                    );
                    unresolved.push(item.src.clone());
                }
            }
            Err(e) => {
                log::warn!("cannot enumerate for the merge: {:?} ({e})", item.src);
                unresolved.push(item.src);
                continue;
            }
        }
        for child in children {
            if is_cancelled(cancel) {
                return Err(AppError::OperationCancelled);
            }
            // Names the shell cannot address are removed, the same as for the top level (handing
            // them over would grab a neighboring item; #1720).
            if win32_path::has_shell_unaddressable_component(&child) {
                unresolved.push(child);
                continue;
            }
            let child_dest = match child.file_name() {
                Some(name) => item.intended_dest.join(name),
                // A path `read_dir` returns always has a name. Dropped just in case.
                None => continue,
            };
            stack.push(IntendedItem {
                src_key: PairKey::of(&child),
                dest_key: match_key(&child_dest),
                dest_dir: item.intended_dest.clone(),
                pre_existed: child_dest.exists(),
                src: child,
                intended_dest: child_dest,
                // A child at the place we descended to is not renamed (#1479; see
                // `IntendedItem::copy_name`).
                copy_name: None,
            });
        }
    }
    Ok(out)
}

/// What [`expand_colliding_folders`] does at a collision that is not two folders.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Leaves {
    /// Drops it (skip).
    Drop,
    /// Hands it to the shell (keep both: the shell renames it).
    Hand,
    /// Hands it to the shell unless one side is a file and the other a folder, and opens only the
    /// merged folders that lead to such a collision (#3409).
    GuardKinds,
}

/// The items [`expand_colliding_folders`] hands to the shell, and the ones it does not.
#[derive(Default)]
struct Expansion {
    /// The items to queue to the shell.
    kept: Vec<IntendedItem>,
    /// Meant to be carried but could not be handed over (`ItemsNotTransferred`, #1720).
    unresolved: Vec<PathBuf>,
    /// The source folders descended into (the cleanup of a move, [`remove_emptied_sources`]).
    opened: Vec<PathBuf>,
    /// Dropped according to the policy (skip; #1904).
    skipped: Vec<PathBuf>,
    /// Not handed over because an item of the other kind has the name at the destination (#3409).
    other_kind: Vec<PathBuf>,
}

/// One of `src` and `dest` is a folder and the other is not (#3409). Links are followed: what the
/// shell would carry, or write over, is what they point at.
fn is_other_kind(src: &Path, dest: &Path) -> bool {
    match (std::fs::metadata(src), std::fs::metadata(dest)) {
        (Ok(src), Ok(dest)) => src.is_dir() != dest.is_dir(),
        // Whatever cannot be read is left to the shell, as before.
        _ => false,
    }
}

/// The merges below `src` → `dest` (itself included), as `(source, destination)`, that lead to an
/// item of the other kind with the same name, when the source folder `src` is merged into the
/// existing folder `dest` (#3409).
///
/// Only folders on both sides are descended into, the same as [`expand_colliding_folders`]; a
/// source reparse point is not. A folder that cannot be read is skipped here — it is handed to the
/// shell as before, which reports what it cannot read.
fn other_kind_branches(
    src: &Path,
    dest: &Path,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<HashSet<(PathBuf, PathBuf)>, AppError> {
    let mut branches = HashSet::new();
    let mut stack = vec![(src.to_path_buf(), dest.to_path_buf())];
    while let Some((src_dir, dest_dir)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&src_dir) else {
            log::debug!("cannot look into {src_dir:?} for items of the other kind");
            continue;
        };
        for child in entries.flatten().map(|entry| entry.path()) {
            // Per item: a wide folder on a share is slow to look through.
            if is_cancelled(cancel) {
                return Err(AppError::OperationCancelled);
            }
            let Some(name) = child.file_name() else {
                continue;
            };
            let child_dest = dest_dir.join(name);
            if !child_dest.exists() {
                continue;
            }
            if is_other_kind(&child, &child_dest) {
                // Every merge from here up to `src` has to be opened to leave this one out.
                for (above, above_dest) in src_dir.ancestors().zip(dest_dir.ancestors()) {
                    if !branches.insert((above.to_path_buf(), above_dest.to_path_buf()))
                        || above == src
                    {
                        break;
                    }
                }
            } else if is_plain_dir(&child) && child_dest.is_dir() {
                stack.push((child, child_dest));
            }
        }
    }
    Ok(branches)
}

/// Whether the transfer has been cancelled.
fn is_cancelled(cancel: Option<&std::sync::atomic::AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
}

/// The reason in the list for a file too large for the destination's file system (#3375).
fn too_large_detail() -> FailureDetail {
    FailureDetail::Localized {
        key: "transfer-report-detail-too-large",
        args: Vec::new(),
    }
}

/// Deletes, among the source folders [`expand_colliding_folders`] opened, **only those that became
/// empty** (the cleanup of a move; P2 of PR#1909).
///
/// The children at the place descended to are queued individually as `MoveItem`, so the opened
/// folder itself is not moved. Even after everything is carried, an empty shell remains at the
/// source, and to the user it looks like "it was only copied although it was moved".
///
/// **Delete from the deepest first** — trying the parent first fails because child folders still
/// remain. A non-empty folder (with skipped or uncarried children left) makes `remove_dir` fail,
/// so "only when empty" holds without writing an additional judgment. **`remove_dir_all` is not
/// used** (it would delete even the remaining children).
///
/// The deletion itself is delegated to the convention of crud::remove_empty_dir (#2029) — the
/// judgment that excludes reparse points is also in that single place.
///
/// Returns whether one was removed.
fn remove_emptied_sources(opened: Vec<PathBuf>) -> bool {
    let mut removed = false;
    let mut opened = opened;
    // Deepest first. Compared by the number of `components()` (by string length, `aaaaaa\b` with 8
    // characters and 2 levels would be taken before `a\b\c` with 5 characters and 3 levels).
    opened.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for dir in opened {
        match super::crud::remove_empty_dir(&dir) {
            Ok(()) => {
                removed = true;
                log::info!("deleted the source folder that became empty: {dir:?}");
            }
            // It fails if not empty. That is the correct behavior, so it is not a warning.
            Err(e) => log::debug!("keeping the non-empty source folder: {dir:?} ({e})"),
        }
    }
    removed
}

/// Copies and returns the actual destinations of the top-level items and whether they were
/// overwritten (the Undo foundation, #560).
///
/// **If you need the results of what was already transferred, call [`copy_items_partial`] rather
/// than this** — even a transfer that became `Err` can have had part of it transferred (#1720).
/// This function discards the results on failure.
///
/// `handling` is how collisions are left to the shell (#940 / #1448). For details see the
/// documentation of [`transfer_items`].
///
/// **It cannot rename the item at the destination** (#1479). A caller that needs flatten copy /
/// flatten move calls [`copy_items_partial`]. It deliberately has no way to pass the names so as
/// not to create a route that receives `dest_names` and silently discards them.
pub fn copy_items(
    srcs: &[PathBuf],
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    handling: ConflictHandling,
) -> Result<Vec<TransferDest>, AppError> {
    let (outcome, result) = copy_items_partial(
        srcs,
        None,
        dest,
        owner,
        progress_callback,
        cancellation_token,
        handling,
        false,
    );
    result.map(|()| outcome.dests)
}

/// Moves and returns the actual destinations of the top-level items and whether they were
/// overwritten (the Undo foundation, #560).
///
/// The caution when the results are needed is the same as [`copy_items`] (use
/// [`move_items_partial`]). It also cannot rename at the destination, the same as there (#1479).
pub fn move_items(
    srcs: &[PathBuf],
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    handling: ConflictHandling,
) -> Result<Vec<TransferDest>, AppError> {
    let (outcome, result) = move_items_partial(
        srcs,
        None,
        dest,
        owner,
        progress_callback,
        cancellation_token,
        handling,
    );
    result.map(|()| outcome.dests)
}

/// The "**return the results of what was transferred even on failure**" version of copy (#1720).
///
/// Even with a miss, the other items were actually transferred, so discarding the results leaves
/// nothing in the history and the Undo right after undoes the unrelated operation before it. For
/// details see
/// [`WritableFileSystem::copy_items_partial`](crate::domain::file_system::WritableFileSystem::copy_items_partial).
#[allow(clippy::too_many_arguments)]
pub fn copy_items_partial(
    srcs: &[PathBuf],
    dest_names: Option<&[Option<String>]>,
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    handling: ConflictHandling,
    collect_verify_pairs: bool,
) -> (NativeCopyOutcome, Result<(), AppError>) {
    transfer_items(
        srcs,
        dest_names,
        dest,
        owner,
        progress_callback,
        cancellation_token,
        TransferMode::Copy,
        handling,
        collect_verify_pairs,
    )
}

/// The "return the results of what was transferred even on failure" version of move (#1720). The
/// meaning is the same as [`copy_items_partial`].
pub fn move_items_partial(
    srcs: &[PathBuf],
    dest_names: Option<&[Option<String>]>,
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    handling: ConflictHandling,
) -> (NativeCopyOutcome, Result<(), AppError>) {
    transfer_items(
        srcs,
        dest_names,
        dest,
        owner,
        progress_callback,
        cancellation_token,
        TransferMode::Move,
        handling,
        false,
    )
}

/// The common implementation of copy/move. The ProgressSink captures the actual destinations of the
/// top-level items, and they are matched against the pre-existence snapshot to return a
/// `Vec<TransferDest>` (the Undo foundation, #560).
///
/// By default a collision (a same-named destination) is left to the OS's native confirmation
/// dialog (replace/skip/compare) and folder merging (`FOF_NOCONFIRMATION` is not set). This gives
/// the same overwrite behavior as Explorer (#576). An overwritten item loses its old contents under
/// the reverse operation, so it is excluded from Undo.
///
/// Only when `handling.preapproved` is `true` are `FOF_NOCONFIRMATION | FOF_NOCONFIRMMKDIR` added
/// to suppress the confirmation. Folder sync (#940) executes after showing "what will be
/// overwritten" in a list and obtaining approval, so asking once more here would be a double
/// confirmation and the operation would stop with no response (an OS dialog would keep waiting
/// after the preview was approved). The caller's expression of intent is carried by
/// [`ConflictResolver::is_preapproved`](crate::domain::job_ui::ConflictResolver::is_preapproved).
/// An ordinary copy/move shows the confirmation as before.
///
/// `handling.unattended` is the default action of unattended mode (#1448). The translation is held
/// by [`native_flags`] (the 3 policies that can be mapped to flags) and
/// [`expand_colliding_folders`] (skip, which cannot be mapped, and "keep both", which does not
/// merge folders).
///
/// Meanwhile `FOF_SILENT` is always specified, and the shell's standard progress dialog is
/// suppressed (#1021). Progress display and cancel are handled by the app's own progress dialog
/// via the `ProgressSink` above, and showing the shell's would make a double display. `FOF_SILENT`
/// is a flag independent of the confirmation UI and the error UI, so this alone does not remove
/// the overwrite confirmation.
///
/// # A src that could not be transferred is not silently dropped (#1720)
///
/// The shell's transfer queues all items into one `IFileOperation`, so **if even one item could
/// be queued, `PerformOperations()` succeeds**. Discarding a src that could not be queued would
/// silently produce "it was copied but is not at the destination", so they are collected and
/// returned as [`AppError::ItemsNotTransferred`].
///
/// # Names the shell cannot address are removed **before handing over**
///
/// Passing an abnormal name (trailing period / space, a bare reserved device name) to
/// `SHCreateItemFromParsingName` does not necessarily fail — the normal namespace drops the tail
/// and resolves, so if `dot` exists in the same parent, a request for `dot.` grabs **the neighbor
/// `dot`**. In the measurement (2026-08-16), copy duplicated the neighbor, and move **moved the
/// neighbor the user had not chosen**. What can be told from the form of the name is removed
/// before handing over (the same stance as [`crud::run_delete`]. The judgment is
/// [`win32_path::has_shell_unaddressable_component`]).
///
/// Rescuing the removed items by a non-shell route (`CopyFileExW` etc.) is out of scope for #1720
/// — it would mean rebuilding the overwrite confirmation (#576), progress, shell notifications and
/// the Undo capture by ourselves, so misses are first made visible.
///
/// [`crud::run_delete`]: crate::infrastructure::local_filesystem::crud
#[allow(clippy::too_many_arguments)]
fn transfer_items(
    srcs: &[PathBuf],
    dest_names: Option<&[Option<String>]>,
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    mode: TransferMode,
    handling: ConflictHandling,
    collect_verify_pairs: bool,
) -> (NativeCopyOutcome, Result<(), AppError>) {
    let srcs: Vec<PathBuf> = srcs
        .iter()
        .map(|p| crate::domain::virtual_path::normalize_path_buf(p))
        .collect();
    let dest = crate::domain::virtual_path::normalize_path_buf(dest);

    // **Pair the name it goes by at the destination (#1479) with the path at this point.** The
    // `partition` below splits the list, so if looked up by index afterwards, the names would
    // shift by one the moment abnormal names are removed.
    let named_srcs: Vec<NamedSrc> = srcs
        .iter()
        .enumerate()
        .map(|(i, p)| {
            (
                p.clone(),
                dest_names.and_then(|names| names.get(i)).cloned().flatten(),
            )
        })
        .collect();

    // **The top-level items at submission time** (#1904). After `expand_colliding_folders`
    // descends, `intended` has been replaced by leaves, so which top level an item of the list is
    // tied to is derived from the original list noted here ([`attribute_to_top_level`]). Abnormal
    // names that could not be handed over are included too — the user chose that item, so it is
    // also the unit of retry.
    //
    // The name it goes by at the destination is also noted **as a pair** (#2246). The placement of
    // the rows beneath starts from the name the container goes by at the destination, so if the
    // items beneath a folder carried under another name were queued under its real name, the retry
    // would land in a different place.
    let top_levels = TopLevels::new(named_srcs.clone());

    // Names the shell cannot address are removed **before handing over** (handing them over would
    // grab a neighboring item; see the documentation of the function).
    let (addressable, unaddressable): (Vec<NamedSrc>, Vec<NamedSrc>) = named_srcs
        .into_iter()
        .partition(|(p, _)| !win32_path::has_shell_unaddressable_component(p));
    let unaddressable: Vec<PathBuf> = unaddressable.into_iter().map(|(p, _)| p).collect();

    // The src that could not be transferred. Those recognizable from the form of the name are in
    // from the start.
    let mut unresolved: Vec<PathBuf> = unaddressable;
    // Whether even one item could be queued to the shell. If none could, `PerformOperations()` is
    // not called.
    let mut queued = 0usize;

    // Snapshot the collation keys, expected destinations and pre-existence of the top-level items
    // before execution. src_key is made long form before the source disappears in a move (the
    // captured src is also long form, so they match).
    let intended: Vec<IntendedItem> = addressable
        .iter()
        .map(|(src, copy_name)| {
            // The expected destination is built with the **name after renaming** (#1479). If this
            // stayed the source's name, the overwrite judgment, the fallback for a missed capture
            // and the matching key would all point at a different item together.
            let intended_dest = match copy_name {
                Some(name) => dest.join(name),
                None => match src.file_name() {
                    Some(name) => dest.join(name),
                    None => dest.clone(),
                },
            };
            let pre_existed = intended_dest.exists();
            IntendedItem {
                src_key: PairKey::of(src),
                dest_key: match_key(&intended_dest),
                src: src.clone(),
                intended_dest,
                dest_dir: dest.clone(),
                pre_existed,
                copy_name: copy_name.clone(),
            }
        })
        .collect();

    // Colliding folders are opened here (#1448; only for the policies where the shell does not
    // merge. See [`expand_colliding_folders`]).
    // **Items dropped according to the policy do not go into `unresolved`** — they were not
    // transferred just as the user chose, and are not a target of `ItemsNotTransferred` (#1720),
    // which reports "it is not at the destination". Only what was meant to be carried but could
    // not be handed over is returned as the second return value.
    //
    // Before that, the items of this transfer that would land on each other (#3388).
    let mut settled = match collisions::settle(handling, mode, &dest, intended, cancellation_token)
    {
        Ok(settled) => settled,
        Err(e) => return (NativeCopyOutcome::default(), Err(e)),
    };
    let Expansion {
        kept: intended,
        unresolved: undeliverable,
        opened: mut opened_sources,
        skipped: policy_skipped,
        other_kind,
    } = match expand_colliding_folders(
        handling,
        std::mem::take(&mut settled.kept),
        cancellation_token,
    ) {
        Ok(expansion) => expansion,
        // Cancelled before anything was written (`settle` writes nothing either).
        Err(e) => return (NativeCopyOutcome::default(), Err(e)),
    };
    unresolved.extend(undeliverable);
    // Asked now, while the folders are there: a move removes the emptied ones (#3401).
    let mut exact_opened: Vec<PathBuf> = opened_sources
        .iter()
        .chain(&settled.opened)
        .filter(|dir| {
            super::query::directory_name_equivalence(dir, &[])
                == crate::domain::file_system::NameEquivalence::Exact
        })
        .cloned()
        .collect();
    // The src handed to the shell is derived from `intended`. If the two lists were made
    // separately, narrowing only one of them would silently shift the matching (`build_outcomes`).
    let shell_srcs: Vec<PathBuf> = intended.iter().map(|item| item.src.clone()).collect();

    let captured: Rc<RefCell<Vec<(PathBuf, PathBuf)>>> = Rc::new(RefCell::new(Vec::new()));
    // The outcomes of items that did not arrive (#1904). In arrival order, with duplicates —
    // `fold_verdicts` does the folding.
    let verdicts: Rc<RefCell<Vec<(PathBuf, PostItemVerdict, u32)>>> =
        Rc::new(RefCell::new(Vec::new()));

    // The folders that the shell merges in a move, asked during the move for the same reason (#3446).
    let exact_merged: Rc<RefCell<Vec<PathBuf>>> = Rc::default();

    // Failures decided **after** execution (a `PerformOperations` failure, a cancel, an abort). An
    // early return here would discard the results of what was already transferred, so the exit is
    // made single and returned together with the capture result (#1720). Failures decided before
    // execution (COM, validation of the destination, creating the destination) have transferred
    // nothing, so an early return is fine.
    let mut failure: Option<AppError> = None;
    // Whether `PerformOperations` succeeded but only the abort mark was raised (#578 / #1904). The
    // meaning cannot be decided until it is matched against the outcomes of the items, so only the
    // fact is held here.
    let mut aborted_without_error = false;

    // If there is nothing at all to hand to the shell, no `IFileOperation` is assembled. Calling
    // `PerformOperations()` empty gives `E_UNEXPECTED`(0x8000FFFF) = "Catastrophic failure" (the
    // Japanese OS message `致命的なエラーです。`), and the user gets only an error whose reason is
    // unclear (measurement; the same as `crud::run_delete`). Merged folders without any content
    // still have to be created (#3388), and `queued` guards the call there.
    if !shell_srcs.is_empty() || !settled.create.is_empty() {
        let transfer_capture = Some(TransferCapture {
            captured: captured.clone(),
            verdicts: verdicts.clone(),
        });
        // The denominator of the transfer speed and remaining time (#904 / #1234). When folders are
        // mixed in, another thread scans, and until it is settled it shows "calculating". The scan
        // continues only while the guard is held, and is stopped at the point this function exits
        // (whether by success, failure or cancel). What is scanned is **only what is handed to the
        // shell** — counting the removed items would leave bytes that are never transferred in the
        // denominator and progress would never reach 100%.
        let total_bytes_scan = total_bytes::ScanGuard::start(&shell_srcs);

        let owner_hwnd = owner
            .map(|h| HWND(h as *mut _))
            .unwrap_or(HWND(std::ptr::null_mut()));
        let file_op: IFileOperation =
            match unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) } {
                Ok(op) => op,
                Err(e) => return (NativeCopyOutcome::default(), Err(AppError::Io(e.into()))),
            };

        unsafe {
            if !owner_hwnd.0.is_null() {
                let _ = file_op.SetOwnerWindow(owner_hwnd);
            }
            if let Err(e) = file_op.SetOperationFlags(native_flags(handling)) {
                return (NativeCopyOutcome::default(), Err(AppError::Io(e.into())));
            }

            let cancel_ptr = cancellation_token.map(|t| t as *const _);
            let cb_ptr = progress_callback.map(|cb| {
                let p: *const (dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync) = cb;
                std::mem::transmute(p)
            });
            let mut sink = ProgressSink::with_capture(
                cancel_ptr,
                cb_ptr,
                transfer_capture,
                Some(total_bytes_scan.handle()),
            )
            .keeping_sparse();
            if mode == TransferMode::Move {
                sink = sink.noting_exact_folders(exact_merged.clone());
            }
            let sink: IFileOperationProgressSink = sink.into();
            let cookie = file_op.Advise(&sink).unwrap_or(0);

            // Validation of the destination directory. **This check also stops a transfer mix-up**
            // — without it, a transfer into `dotdir.` lands in the neighbor `dotdir` and returns
            // `Ok` (measurement;
            // `transfer_into_an_abnormal_destination_does_not_land_in_the_neighbour` of #1720). If
            // the judgment were split into 2 places, removing one would still be green, so this
            // stays the sole gatekeeper.
            if let Some(name) = dest.file_name()
                && let Err(e) = validation::validate_new_file_name(&name.to_string_lossy())
            {
                return (NativeCopyOutcome::default(), Err(e));
            }

            // **The destination goes through the same resolution** (#1720). If an ancestor is an
            // abnormal name, the normal namespace drops the tail, and a transfer into `dotdir.\sub`
            // **lands in the neighbor `dotdir\sub` and returns `Ok`** (measurement. Since #1719
            // made it possible to enter a folder with a trailing period, it is reachable from the
            // UI).
            //
            // The `validate_new_file_name` above looks only at the **leaf** of the destination, so
            // its coverage does not overlap with this check (if the leaf is an abnormal name, that
            // one stops it with `InvalidFileName`). They are not a double gatekeeper; each works
            // only for a different input.
            //
            // What is named is **the destination's folder name** (not the transfer source's name).
            // If the wording were the same as the source's, the user would look at a perfectly
            // ordinary file name and repeat the same operation.
            //
            // **Place it before the `create_dir_all` below** (review P2 of PR#1729). Both
            // `dest.exists()` and `create_dir_all` resolve in the normal form, so when the neighbor
            // does not exist yet, it would judge "no destination" and return the error **after
            // creating the neighbor `dotdir\sub`** — touching the neighbor although nothing is
            // transferred.
            if let Some(bad) = win32_path::first_shell_unaddressable_component(&dest) {
                log::warn!(
                    "not transferring because the shell cannot address the destination: {dest:?}"
                );
                return (
                    NativeCopyOutcome::default(),
                    Err(AppError::UnaddressableDestination(
                        bad.to_string_lossy().into_owned(),
                    )),
                );
            }

            if !dest.exists()
                && let Err(e) = std::fs::create_dir_all(&dest)
            {
                log::error!("Failed to create destination directory {:?}: {:?}", dest, e);
                return (NativeCopyOutcome::default(), Err(AppError::Io(e)));
            }
            // The folders whose children are queued one by one (#3388).
            settled.create_folders();

            // The `IShellItem` of the destination folder. **It can differ per item** — when merging
            // into an existing folder with the unattended-mode "skip" (#1448), the items beneath
            // are queued directly into that folder. The resolved results are made lookable by path
            // (the same destination is not resolved many times).
            let mut dst_items: std::collections::HashMap<PathBuf, IShellItem> =
                std::collections::HashMap::new();

            // **Skipped src are counted and brought back** (#1720). If even one item could be
            // queued, `PerformOperations()` succeeds, so discarding the items dropped here would
            // make "it was copied but is not at the destination" silent. The same goes for a
            // failure of `CopyItem` / `MoveItem`.
            for item in &intended {
                let src = &item.src;
                let dst_item = match dst_items.get(&item.dest_dir) {
                    Some(resolved) => Ok(resolved.clone()),
                    None => {
                        let wide = to_wide(item.dest_dir.as_os_str());
                        SHCreateItemFromParsingName::<
                            PCWSTR,
                            Option<&windows::Win32::System::Com::IBindCtx>,
                            IShellItem,
                        >(PCWSTR(wide.as_ptr()), None)
                        .inspect(|resolved| {
                            dst_items.insert(item.dest_dir.clone(), resolved.clone());
                        })
                    }
                };
                // If the transfer destination itself cannot be resolved, not a single item can be
                // carried — it is right after `create_dir_all`, and a failure here is an anomaly on
                // the COM side. As before, return immediately.
                let dst_item = match dst_item {
                    Ok(resolved) => resolved,
                    Err(e) if item.dest_dir == dest => {
                        let outcome = NativeCopyOutcome {
                            changed_folders: settled.created_any,
                            ..NativeCopyOutcome::default()
                        };
                        return (outcome, Err(AppError::Io(e.into())));
                    }
                    // Being unable to resolve the merge destination (an existing folder) is a
                    // problem of that branch only, so the other items are carried.
                    Err(e) => {
                        log::warn!(
                            "skipping because the merge destination cannot be resolved: {:?} ({e})",
                            item.dest_dir
                        );
                        unresolved.push(src.clone());
                        continue;
                    }
                };
                let src_wide = to_wide(src.as_os_str());
                let failure = match SHCreateItemFromParsingName::<
                    PCWSTR,
                    Option<&windows::Win32::System::Com::IBindCtx>,
                    IShellItem,
                >(PCWSTR(src_wide.as_ptr()), None)
                {
                    // What can be rejected by the form of the name was separated above, so what
                    // comes here is a runtime reason such as the entity having disappeared before
                    // the transfer.
                    Err(e) => Some(("cannot be resolved", e.code())),
                    Ok(src_item) => {
                        // The name it goes by at the destination (#1479). For `None`,
                        // `PCWSTR::null()` = placed under the source's name (the shell's default).
                        // **The buffer must outlive this call** — passing the pointer of a
                        // temporary would read freed memory.
                        let copy_name_wide = item
                            .copy_name
                            .as_deref()
                            .map(|name| to_wide(std::ffi::OsStr::new(name)));
                        let copy_name = copy_name_wide
                            .as_ref()
                            .map(|w| PCWSTR(w.as_ptr()))
                            .unwrap_or_else(PCWSTR::null);
                        let queue_result = match mode {
                            TransferMode::Copy => {
                                file_op.CopyItem(&src_item, &dst_item, copy_name, None)
                            }
                            TransferMode::Move => {
                                file_op.MoveItem(&src_item, &dst_item, copy_name, None)
                            }
                        };
                        match queue_result {
                            Ok(()) => {
                                queued += 1;
                                None
                            }
                            Err(e) => Some(("cannot be queued", e.code())),
                        }
                    }
                };
                if let Some((reason, code)) = failure {
                    log::warn!(
                        "skipping the transfer source because it {reason}: {src:?} ({code:?})"
                    );
                    unresolved.push(src.clone());
                }
            }

            if queued > 0 {
                let op_result = file_op.PerformOperations();
                if cookie != 0 {
                    let _ = file_op.Unadvise(cookie);
                }
                failure = match op_result {
                    Err(e) => {
                        let code = e.code().0 as u32;
                        if win32_error_codes::is_cancelled(code) {
                            Some(AppError::OperationCancelled)
                        } else {
                            Some(AppError::Io(e.into()))
                        }
                    }
                    // PerformOperations can return a success code (S_OK) even when the user
                    // cancels/aborts in the OS's native conflict dialog. An abort is detected with
                    // GetAnyOperationsAborted, and OperationCancelled is returned so that the
                    // history does not get an Opaque record treated as a success that blocks the
                    // older Undo (#578).
                    //
                    // **However, an "abort" is not necessarily a "cancel"** (#1904).
                    // `GetAnyOperationsAborted()` becomes true **even when the user stopped
                    // nothing**. Measurement (`transfer_outcome_probe`; Japanese Windows 11):
                    //
                    // | What happened | `PerformOperations` | Abort | hr of the item |
                    // | --- | --- | --- | --- |
                    // | The destination is exclusively locked (error UI suppressed) | `Ok` | **true** | `COPYENGINE_E_SHARING_VIOLATION_DEST` |
                    // | The user pressed [Skip] in the error UI | `Ok` | **true** | `COPYENGINE_S_USER_IGNORED` |
                    // | The user pressed [Cancel] in the error UI | `Err` | true | `COPYENGINE_E_USER_CANCELLED` |
                    // | The user pressed [Cancel] in the overwrite confirmation | **`Err`** | true | `COPYENGINE_E_USER_CANCELLED` |
                    //
                    // Because this was uniformly made `OperationCancelled`, **even a transfer in
                    // which the user themselves chose [Skip] became "Operation canceled."**
                    // (although the other items were carried). A single exclusively locked item
                    // gave the same result.
                    //
                    // The handling of an abort is decided by [`abort_verdict`] below. **The
                    // judgment is put out into a function** because this is the boundary between
                    // the protection of
                    // #578 (do not turn an unexplained abort into a success) and the fix of #1904 (do
                    // not kill even an explainable abort), and we want both sides to be measurable
                    // in isolation.
                    Ok(()) => {
                        aborted_without_error = file_op
                            .GetAnyOperationsAborted()
                            .map(|b| b.as_bool())
                            .unwrap_or(false);
                        None
                    }
                };
            } else if cookie != 0 {
                let _ = file_op.Unadvise(cookie);
            }
        }
    }

    unresolved.extend(settled.unresolved);
    opened_sources.extend(settled.opened);

    // After transferring what could be transferred, **return the misses by name** (#1720). If this
    // were `Ok`, the caller would treat everything as transferred, and the user would be left with
    // only "it is not at the destination".
    //
    // Deletion (`crud::run_delete`) narrows what it reports by "does it still exist", but a
    // transfer does not — in a deletion, if the entity is gone the state the user wanted already
    // holds, whereas in a transfer **the state the user wanted does not hold as long as it was not
    // transferred** (even if the src is gone, it is not at the destination).
    //
    // The shell's own failures (`PerformOperations`, a cancel) take priority because they can
    // explain what happened (the same as `crud::run_delete` returning `shell_failure` first).
    //
    // The items that did not arrive (#1904) are bundled into one from 5 sources. **The meaning
    // differs by source:**
    //
    // - `unresolved`: meant to be carried but **could not be handed to the shell** (abnormal name,
    //   entity gone, queue failure)
    // - `policy_skipped`: **intentionally removed** by the unattended-mode skip
    // - `settled.displaced`: left at the source because another item of this transfer took the name
    // - `other_kind`: left because an item of the other kind has the name at the destination (#3409)
    // - the sink's outcomes: the shell **tried to transfer** and skipped / failed
    //
    // **Fold only once.** `PairKey::of` calls `GetLongPathNameW` for every item, so building it
    // twice in a transfer that skipped 900 items would add that many round trips.
    let (folded, folded_keys) = fold_verdicts_keyed(&verdicts.borrow());
    let sink_unfinished = unfinished_from_verdicts(&folded, &top_levels, &dest);
    // The placement is derived from **the destination the shell actually created** (#2257;
    // [`ShellPlacements`]).
    let captured = captured.borrow();
    let placements = ShellPlacements::new(&dest, &captured);
    // The local file system uses real paths, so both the name and the relation to the top level at
    // submission can be derived from the path ([`attribute_to_top_level`]). The flat-id kinds do
    // not go through this route.
    let mut unfinished: Vec<UnfinishedItem> = unresolved
        .iter()
        .map(|src| {
            attribute_to_top_level(
                &top_levels,
                &placements,
                src.clone(),
                UnfinishedKind::Failed {
                    // **Do not leave the reason empty.** An item that comes here is either "a name
                    // the shell cannot address" or "failed to resolve / queue", and both can be
                    // explained.
                    detail: FailureDetail::Localized {
                        key: "transfer-report-detail-not-queued",
                        args: Vec::new(),
                    },
                },
            )
        })
        .chain(policy_skipped.into_iter().map(|src| {
            attribute_to_top_level(&top_levels, &placements, src, UnfinishedKind::Skipped)
        }))
        .chain(settled.displaced.into_iter().map(|src| {
            attribute_to_top_level(
                &top_levels,
                &placements,
                src,
                UnfinishedKind::SameNameInTransfer,
            )
        }))
        // Left with what is at the destination, which is of the other kind (#3409). A failure,
        // like the one the shell reports for it under "Keep the newer one": what the user asked
        // for did not happen.
        .chain(other_kind.into_iter().map(|src| {
            attribute_to_top_level(
                &top_levels,
                &placements,
                src,
                UnfinishedKind::Failed {
                    detail: FailureDetail::other_kind(),
                },
            )
        }))
        .collect();
    unfinished.extend(
        sink_unfinished
            .into_iter()
            .map(|item| attribute_to_top_level(&top_levels, &placements, item.src, item.kind)),
    );

    let failure = failure
        // **An unexplained abort is treated as a cancel as before** (the protection of #578;
        // [`abort_verdict`]).
        .or_else(|| abort_verdict(aborted_without_error, &folded))
        .or_else(|| {
            (!unresolved.is_empty())
                .then(|| AppError::ItemsNotTransferred(display_names(&unresolved)))
        })
        // **Items that failed inside the shell are also returned by name** (#1904).
        // `PerformOperations` can return `Ok` even when one item failed (measurement), so without
        // adding this it would end in "success" with only "it is not at the destination" left.
        // Skips are excluded — they are the result the user chose, so they must not be reported
        // as a miss (`ItemsNotTransferred`).
        .or_else(|| {
            // By the row's name (the real one): the `src` of a submitted item's own row keeps the
            // submitted spelling, which can be an 8.3 short name (#3399).
            let failed: Vec<PathBuf> = unfinished
                .iter()
                .filter(|u| matches!(u.kind, UnfinishedKind::Failed { .. }))
                .map(|u| PathBuf::from(&u.name))
                .collect();
            (!failed.is_empty()).then(|| AppError::ItemsNotTransferred(display_names(&failed)))
        });

    // A cancelled transfer may have put nothing into a folder that was there before.
    if matches!(failure, Some(AppError::OperationCancelled)) {
        settled.merged.retain(|merged| !merged.overwrote);
    }

    // Match the captured actual destinations against the pre-existence snapshot to build the
    // TransferDest. **Return the results even on failure** (#1720) — discarding the items already
    // transferred would leave nothing in the history, and the Undo right after would undo the
    // unrelated operation before it. However, a missed capture on failure is treated as
    // [`Uncaptured::Drop`] = "not transferred" (the safe-side inference on success holds only
    // because it is known that all items could be queued).
    // The cleanup of the opened source folders (P2 of PR#1909). **Only for move** — in a copy it is
    // right that the source remains. **It runs even on failure** (some may have become empty
    // thanks to the children that could be carried, and leaving them would pile up shells that
    // look like "it was only copied although it was moved"). A non-empty folder remains.
    let removed_any = mode == TransferMode::Move && remove_emptied_sources(opened_sources);

    // The material for verification after a copy (#1387). All the pairs actually written, captured
    // through Post events (beneath and folders included; narrowing down to files is the
    // verification side's job). They can appear in the list, so the material for retry is decided
    // by the same [`attribute_to_top_level`] as the unfinished rows — if built with `from_paths`,
    // the retry of a file beneath would place it again directly under the destination.
    // Built only when requested — so that the attribution calculation for all the captured items
    // (the linear scan of `owner_of`, `match_key` on a NAS) is not paid by transfers that do not
    // verify (a copy with the setting off, every move).
    let verify_pairs: Option<Vec<crate::domain::file_system::VerifyPair>> = collect_verify_pairs
        .then(|| {
            captured
                .iter()
                .map(|(src, placed)| {
                    let item = attribute_to_top_level(
                        &top_levels,
                        &placements,
                        src.clone(),
                        UnfinishedKind::Unknown,
                    );
                    let dest_name = placed
                        .file_name()
                        .unwrap_or(placed.as_os_str())
                        .to_string_lossy()
                        .into_owned();
                    crate::domain::file_system::VerifyPair {
                        src: item.src,
                        dest: placed.clone(),
                        name: item.name,
                        dest_name,
                        top_src: item.top_src,
                        rel_dir: item.rel_dir,
                    }
                })
                .collect()
        });

    // Kept for `arrivals_below_merged`, because `intended` is consumed here.
    let sent: Vec<SentItem> = intended.iter().map(SentItem::of).collect();
    let mut assumed: Vec<PathBuf> = Vec::new();
    let (dests, result) = match failure {
        Some(e) => (
            build_outcomes(intended, &captured, Uncaptured::Drop),
            Err(e),
        ),
        None => {
            // Remove the **items that declared they did not arrive** from the inference on success
            // (#2502). The keys are those from when they were folded.
            let not_arrived = not_arrived_keys(&folded, &folded_keys);
            let (dests, assumed_srcs) = build_outcomes_keyed(
                intended,
                &captured,
                Uncaptured::AssumeTransferred(&not_arrived),
                PairKey::of,
            );
            assumed = assumed_srcs;
            (dests, Ok(()))
        }
    };
    let whole: HashSet<&Path> = folded
        .iter()
        .filter(|(_, verdict, hr)| {
            *verdict == PostItemVerdict::Transferred && win32_error_codes::carried_in_one_piece(*hr)
        })
        .map(|(src, _, _)| src.as_path())
        .collect();
    let merged_arrivals = arrivals_below_merged(sent, &dests, &captured, &whole);
    exact_opened.append(&mut exact_merged.borrow_mut());

    // An item inferred as "carried" because of a missed capture has no written pair, so it cannot
    // be verified. It is not silently skipped but made a "not verified" row (#1387). **Add this
    // after `failure` is decided** — the failure judgment looks only at `Failed`, but the order
    // keeps them from mixing just in case.
    if collect_verify_pairs {
        unfinished.extend(assumed.into_iter().map(|src| {
            attribute_to_top_level(&top_levels, &placements, src, UnfinishedKind::NotVerified)
        }));
    }
    (
        NativeCopyOutcome {
            dests,
            // A shell transfer does not reproduce the hierarchy (the OS creates the containers).
            // Writing the times back is done by the job layer from the list of relative segments
            // taken **before** the transfer (the convention of #1854).
            reproduced_dir_times: Vec::new(),
            unfinished,
            verify_pairs,
            server_copied: None,
            merged_folders: settled.merged,
            changed_folders: settled.created_any || removed_any,
            exact_opened,
            merged_arrivals,
        },
        result,
    )
}

/// Folds a sequence of Post events into **the last one per item** (#1904).
///
/// **Several events arrive for the same item.** The real result follows
/// `COPYENGINE_S_PENDING` (while the error UI is shown) — in the measurement, two arrived in the
/// order `COPYENGINE_S_PENDING` → `COPYENGINE_E_USER_CANCELLED`. If it were settled on the first
/// event, it would appear in the list as "skipped" while still pending.
///
/// The order keeps **the order of first appearance**. If the row order of the list does not match
/// the order of the transfer, one cannot follow what happened where.
///
/// Events are of the same item when the **long forms are spelled identically**. The shell reports
/// every event of an item in the same spelling, and folding the case here would merge `a.txt` and
/// `A.txt` of a case-sensitive folder: the success of one would erase the failure of the other
/// (#3387).
pub(super) fn fold_verdicts(
    raw: &[(PathBuf, PostItemVerdict, u32)],
) -> Vec<(PathBuf, PostItemVerdict, u32)> {
    fold_verdicts_keyed(raw).0
}

/// One folded outcome `(source, outcome, hr)`.
type FoldedVerdict = (PathBuf, PostItemVerdict, u32);

/// The body of [`fold_verdicts`]. It also returns the **collation keys in the same order and
/// number** as the folded list — keying calls `GetLongPathNameW` for every item, so the later stage
/// ([`not_arrived_keys`]) reuses them without rebuilding (#2502).
fn fold_verdicts_keyed(
    raw: &[(PathBuf, PostItemVerdict, u32)],
) -> (Vec<FoldedVerdict>, Vec<PairKey>) {
    let mut order: Vec<(PathBuf, PostItemVerdict, u32)> = Vec::new();
    let mut keys: Vec<PairKey> = Vec::new();
    let mut index: std::collections::HashMap<Vec<u16>, usize> = std::collections::HashMap::new();
    for (src, verdict, hr) in raw {
        let key = PairKey::of(src);
        match index.get(&key.spelled) {
            // **Overwrite** with the event that arrives later (the last is the real result).
            Some(&at) => order[at] = (src.clone(), *verdict, *hr),
            None => {
                index.insert(key.spelled.clone(), order.len());
                order.push((src.clone(), *verdict, *hr));
                keys.push(key);
            }
        }
    }
    (order, keys)
}

/// Attaches **the relation to the top level at submission** to an item that did not arrive
/// (#1904).
///
/// The local file system uses real paths, so it can be derived from containment — if
/// `C:\src\box` was carried and `C:\src\box\inner\b.txt` is left, then
/// `(top_src = C:\src\box, rel_dir = ["box","inner"])`. Retry decides the landing point by looking
/// at only these two ([`retry_sources`] does no path arithmetic).
///
/// **The head of `rel_dir` is the name the container goes by at the destination** (#2246; the
/// convention of [`UnfinishedItem::rel_dir`]). If `box` was carried under the other name
/// `renamed`, it is `["renamed","inner"]` — if the real name were queued, the retry would create
/// and land in a nonexistent `dest\box\` instead of the `dest\renamed\` created under the other
/// name.
///
/// **But if the shell created the container under another name, that name wins** (#2257). For a
/// collision that cannot be descended into under unattended-mode "keep both" (a source folder ×
/// a destination file, a source that is a junction), `FOF_RENAMEONCOLLISION` creates the whole
/// container as `box - コピー`. If the requested name were queued, the retry would try to dig
/// under the destination's file and fail, or **silently mix into the user's existing
/// `dest\box\`**. The actual name is known by `placements` (the captured actual destinations) —
/// [`ShellPlacements::placed_dir`]. A container without a capture (descended into for a merge, or
/// dropped before being handed to the shell) exists at the destination under the requested name,
/// so the conventional [`relative_dir_segments`] suffices.
///
/// **Attach it to the deepest top-level item.** In a nested selection (`box` and `box\inner`
/// carried together) both can be ancestors, but attaching to the shallower one makes the relative
/// hierarchy deep, and it would land in a place different from the original transfer.
///
/// An item that belongs to none is treated as its own top level (directly under the destination).
/// This does not actually happen — every item that comes here descended from the submitted list —
/// but placing it directly under the destination under its own name does less harm than putting
/// it under someone else's items by guesswork.
///
/// [`retry_sources`]:
///     crate::presentation::windows::window_state::transfer_report_controller::retry_sources
fn attribute_to_top_level(
    top_levels: &TopLevels,
    placements: &ShellPlacements,
    src: PathBuf,
    kind: UnfinishedKind,
) -> UnfinishedItem {
    let Some(((top, dest_name), depth)) = top_levels.owner_of(&src) else {
        return UnfinishedItem::from_path(src, kind);
    };
    let rel_dir = placements
        .placed_dir(&src, depth)
        .unwrap_or_else(|| relative_dir_segments(&src, depth, dest_name.as_deref()));
    let name = src
        .file_name()
        .unwrap_or(src.as_os_str())
        .to_string_lossy()
        .into_owned();
    // **The row of a submitted item itself is spelled as it was submitted** (#3399). The shell
    // reports the real spelling (`src\A.txt` for a submitted `SRC\A.txt`), and the retry tells
    // "the item itself" by `src == top_src` — the item would keep its place but lose the name it
    // was planned to go by (`dest_name`). The name stays the real one; the list shows this row's
    // place as submitted (an 8.3 short name if it was submitted so), and the rows below it as the
    // shell reports them.
    let src = if depth == 1 { top.clone() } else { src };
    UnfinishedItem {
        name,
        top_src: top.clone(),
        rel_dir,
        src,
        kind,
        landed_name: None,
    }
}

/// The list of top-level items at submission (#1904), and their collation keys.
///
/// **The owner is looked up by identity, not by spelling** (review of PR#2259). The `src` of a row
/// that arrives from the shell is `SIGDN_FILESYSPATH` (long form, actual case), but the items at
/// submission keep the spelling the user passed (8.3 short names and case differences are
/// possible). Looking up by literal containment alone would fail to find the owner and fall to
/// `from_path`, `top_src` would disagree with the submitted item, and **the retry would discard
/// the row**. The difference is absorbed with [`PairKey`]: the folded key finds the candidates, and
/// the spelling tells apart two items whose names differ only in case (#3399).
struct TopLevels {
    items: Vec<NamedSrc>,
    /// The collation keys in the same order as `items`. If the spellings agree they need not be
    /// looked up, so they are not made until needed (each calls `GetLongPathNameW`; #2042).
    keys: std::cell::OnceCell<Vec<PairKey>>,
}

impl TopLevels {
    fn new(items: Vec<NamedSrc>) -> Self {
        Self {
            items,
            keys: std::cell::OnceCell::new(),
        }
    }

    /// The owner of `src` (the **deepest** top-level item), and how many levels `src` is counted
    /// from the owner's parent (1 for the owner itself).
    ///
    /// It returns the number of levels so that even when the spellings of `src` and the owner
    /// differ, the placement can be built from the trailing names of `src` — the names remain the
    /// long form and actual spelling the shell reported.
    ///
    /// **Even when there is a candidate that matched literally, deeper items are compared by key**
    /// (review of PR#2259). If `C:\src\box` and `C:\SRC\BOX\inner` are submitted in a nested
    /// selection and the row arrives as `C:\src\box\inner\b.txt`, only the shallower `box`
    /// matches literally. Stopping there would make the owner `box`, and the retry would land in
    /// `dest\box\inner\` instead of `dest\inner\`. If there is no deeper item at all (every
    /// single selection), the keys are not made.
    fn owner_of(&self, src: &Path) -> Option<(&NamedSrc, usize)> {
        // If the spellings agree, literal containment suffices (no system call).
        let literal = self
            .items
            .iter()
            .filter(|(top, _)| src.starts_with(top))
            .max_by_key(|(top, _)| top.components().count());
        let literal_depth = literal.map_or(0, |(top, _)| top.components().count());
        let deeper_unmatched = self
            .items
            .iter()
            .any(|(top, _)| top.components().count() > literal_depth);
        let literal = literal.and_then(|top| {
            let below = src.strip_prefix(&top.0).ok()?.components().count();
            Some((top, below + 1))
        });
        if !deeper_unmatched {
            return literal;
        }
        self.owner_by_key(src).or(literal)
    }

    /// The side of [`Self::owner_of`] that absorbs spelling differences. An item that matches
    /// literally also matches by key (they align to the same long form), so "the deepest" is
    /// decided by this alone.
    ///
    /// **Items with the same key are told apart by spelling** (#3399). `a.txt` and `A.txt` in a
    /// case-sensitive folder fold to one key, and the owner is the one spelled closest to `src`
    /// ([`PairKey::spelled_from_the_end`]) — taking the last would give the row of `A.txt` the
    /// name planned for `a.txt`. This also holds when the folder above them was submitted in another
    /// case, where neither is spelled exactly like `src`.
    ///
    /// The components are compared **from the owner's own name upward**, not counted as in
    /// [`pair_by_spelling`]: `C:\S\Box` and `C:\s\box` (two items submitted with their parent in
    /// different spellings) both share two components with `C:\s\Box\f.txt`, and only the name
    /// tells which one it belongs to.
    ///
    /// **A deeper item that is spelled differently is taken only if it is not shown to be another
    /// file** (review of PR#3427). The deepest wins before the spelling is compared, so that a
    /// nested item typed in another case (`C:\SRC\BOX\inner`) still owns `C:\src\box\inner\b.txt`.
    /// But in a case-sensitive folder, `C:\src\box\f.txt` submitted next to `C:\src\Box` is
    /// another file than `C:\src\Box\f.txt`, and taking it would make the retry carry it instead
    /// of the one that failed. The two are compared by file identity (volume and file ID; see
    /// [`another_file`]), and only a proven difference passes the candidate over (`None`
    /// proves nothing; #3387).
    fn owner_by_key(&self, src: &Path) -> Option<(&NamedSrc, usize)> {
        let keys = self
            .keys
            .get_or_init(|| self.items.iter().map(|(top, _)| PairKey::of(top)).collect());
        let tops: Vec<&Path> = self.items.iter().map(|(top, _)| top.as_path()).collect();
        let keys: Vec<&PairKey> = keys.iter().collect();
        owner_among(&tops, &keys, src, &PairKey::of(src))
            .map(|(at, levels)| (&self.items[at], levels))
    }
}

/// The top-level item that `src` (a path an operation reported) belongs to, and how many levels
/// `src` is counted from that item's parent (1 for the item itself). `keys` are the [`PairKey`]s
/// of `tops` in the same order, and `src_key` the one of `src`. The rules are written on
/// [`TopLevels::owner_by_key`] (#3399); deletion uses the same ones to tell which item a denied
/// outcome belongs to (#3400).
pub(crate) fn owner_among(
    tops: &[&Path],
    keys: &[&PairKey],
    src: &Path,
    src_key: &PairKey,
) -> Option<(usize, usize)> {
    const SEP: u16 = b'\\' as u16;
    let mut candidates: Vec<_> = tops
        .iter()
        .zip(keys)
        .enumerate()
        .filter_map(|(at, (top, key))| {
            let rest = key.folded_rest(src_key)?;
            let below = rest.split(|&c| c == SEP).filter(|s| !s.is_empty()).count();
            let rank = (key.folded.len(), key.spelled_from_the_end(src_key));
            let spelled_alike = src_key.spelled.starts_with(&key.spelled);
            Some((at, *top, rank, below, spelled_alike))
        })
        .collect();
    // The best first; among equals the one submitted last, as before.
    candidates.reverse();
    candidates.sort_by(|(_, _, a, ..), (_, _, b, ..)| b.cmp(a));
    candidates
        .into_iter()
        .find(|(_, top, _, below, spelled_alike)| {
            *spelled_alike || !another_file(top, src.ancestors().nth(*below))
        })
        .map(|(at, _, _, below, _)| (at, below + 1))
}

/// Whether `top` and `at` (the place in the row's path that its key matched) are shown to be two
/// files.
///
/// Where an identity cannot be read on both sides, the folders above them are compared, level by
/// level, until one can: in a move, `box\f.txt` is gone by the time a skipped `Box\f.txt` is
/// attributed, but `box` and `Box` remain (the second review of PR#3427). The walk stops at the
/// first level spelled alike, which is one place.
fn another_file(top: &Path, at: Option<&Path>) -> bool {
    use crate::infrastructure::local_filesystem::query::file_identity;
    let Some(at) = at else {
        return false;
    };
    for (top, at) in top.ancestors().zip(at.ancestors()) {
        if top == at {
            return false;
        }
        if let (Some(a), Some(b)) = (file_identity(top), file_identity(at)) {
            return a != b;
        }
    }
    false
}

/// The names of the last `depth` levels of `src` (from the owner's name to `src`'s own name).
fn tail_names(src: &Path, depth: usize) -> Vec<String> {
    let mut names: Vec<String> = src
        .components()
        .rev()
        .take(depth)
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    names.reverse();
    names
}

/// Builds, from the top-level items at submission, the path where `src` should be created at the
/// transfer destination (#1348).
///
/// # Why it needs to be built
///
/// The Post events of `IFileOperationProgressSink` always carry only the **transfer source**
/// (`src`) (measurement; it looks at the same outcome buffer as the caller of [`hresult_detail`]).
/// But the lock that `COPYENGINE_E_SHARING_VIOLATION_DEST` / `COPYENGINE_E_ACCESS_DENIED_DEST`
/// holds is on the **destination** side, so querying the Restart Manager with `src` finds
/// nothing. The destination can be reconstructed mechanically from information that is decided
/// before handing over to the shell (the top-level items at submission and their destination
/// folder), so it is built here.
///
/// It finds the owner by the same identity judgment as [`TopLevels::owner_of`] (spelling
/// differences absorbed by [`match_key`]), adds the name directly under the destination (the
/// specified name if the owner has one (`copy_name`; the same rule as [`intended_dest`]),
/// otherwise the **real name** on the `src` side (the long form the shell notified)) under
/// `dest_dir`, and stacks the intermediate segments from the owner to `src` as they are.
///
/// If `src` belongs to no top-level item at submission, [`None`] (this should not happen, but if
/// it does, not querying anything is chosen over pointing at someone else's items by guesswork).
fn expected_dest(top_levels: &TopLevels, dest_dir: &Path, src: &Path) -> Option<PathBuf> {
    let (top, depth) = top_levels.owner_of(src)?;
    let mut names = tail_names(src, depth).into_iter();
    // The owner's name is taken from the `src` side (the real name in the long form the shell
    // notified). `top.0` keeps the spelling at selection time, which can be an 8.3 short name
    // (`LONGFI~1.TXT`) or differ in case — building from that would query a path different from
    // the destination the shell actually handles (review finding P2 of PR#2286).
    let real_top_name = names.next()?;
    let top_name = top.1.clone().unwrap_or(real_top_name);
    let mut dest = dest_dir.join(top_name);
    for seg in names {
        dest = dest.join(seg);
    }
    Some(dest)
}

/// The placement of `src` **as seen from the owner's parent** (without `src`'s own name). `depth`
/// is the number of levels of [`TopLevels::owner_of`].
///
/// Empty for the owner itself (`depth == 1`). For `top = C:\src\box` and
/// `src = C:\src\box\inner\b.txt` it is `["box", "inner"]` — `box` is included because what is
/// created at the destination is `dest\box\…`. For the same reason, if `top` was carried under
/// another name (`dest_name`), the head is that name (what is created at the destination is
/// `dest\<alias>\…`; #2246).
fn relative_dir_segments(src: &Path, depth: usize, dest_name: Option<&str>) -> Vec<String> {
    let mut segments = tail_names(src, depth);
    // The tail is the item's own name, so drop it (leaving it would put it inside a folder of its
    // own name).
    segments.pop();
    // The head is the real name of `top` itself. If the container goes by a different name at the
    // destination, replace it with that.
    if let (Some(head), Some(name)) = (segments.first_mut(), dest_name) {
        *head = name.to_string();
    }
    segments
}

/// An index of the destinations the shell **actually created** (#2257). The `(source, actual
/// destination)` pairs of the capture (`captured`) made lookable by source.
///
/// The capture contains not only the top level but also **the events beneath** (measurement).
/// Thanks to that, not only the top-level container but also a container to which the shell gave
/// another name at an intermediate level (a junction `sub` inside a merged `box` becoming
/// `sub - コピー`, etc.) can be picked up by the same single mechanism.
struct ShellPlacements<'a> {
    /// The transfer's destination folder. The actual destinations are converted into relative
    /// segments from here.
    dest: &'a Path,
    /// Source → actual destination. The same source appears multiple times in a nested selection
    /// (carrying `box` and `box\inner` together maps `inner` to two places, `dest\box\inner` and
    /// `dest\inner`).
    by_src: std::collections::HashMap<&'a Path, Vec<&'a Path>>,
    /// The collation key of `dest` ([`match_key`]). If the spellings agree it need not be looked
    /// up, so it is not made until needed (each call invokes `GetLongPathNameW`; #2042).
    dest_key: std::cell::OnceCell<Vec<u16>>,
}

impl<'a> ShellPlacements<'a> {
    fn new(dest: &'a Path, captured: &'a [(PathBuf, PathBuf)]) -> Self {
        let mut by_src: std::collections::HashMap<&Path, Vec<&Path>> =
            std::collections::HashMap::new();
        for (src, placed) in captured {
            by_src
                .entry(src.as_path())
                .or_default()
                .push(placed.as_path());
        }
        Self {
            dest,
            by_src,
            dest_key: std::cell::OnceCell::new(),
        }
    }

    /// If the actual destination `placed` is `depth` levels below the destination folder, the names
    /// of those `depth` levels.
    ///
    /// **A match with the destination folder is checked with [`match_key`].** The shell reports in
    /// the long form and actual case, but `dest` keeps the spelling the user passed (8.3 short
    /// names and case differences are possible; the doc of `match_key`). A `strip_prefix` by
    /// spelling would miss and fall to the requested name, and the "mixes into the existing
    /// `dest\box\`" that was supposed to be fixed would silently come back (the PR's
    /// self-review). The name itself is taken from the tail of `placed`, so it remains the
    /// spelling the shell used.
    fn segments_below_dest(&self, placed: &Path, depth: usize) -> Option<Vec<String>> {
        let mut segments: Vec<String> = placed
            .components()
            .rev()
            .take(depth)
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if segments.len() != depth {
            return None;
        }
        segments.reverse();
        let parent = placed.ancestors().nth(depth)?;
        let same = parent == self.dest
            || match_key(parent) == *self.dest_key.get_or_init(|| match_key(self.dest));
        same.then_some(segments)
    }

    /// Builds the placement of a `src` carried with `top` as its container from the actual
    /// destination of **the deepest captured ancestor of `src`** (without `src`'s own name; the
    /// same shape as [`relative_dir_segments`]).
    ///
    /// What lies outside `top` (ancestors shallower than `top`) is not looked at — the convention
    /// of [`UnfinishedItem::rel_dir`] is that the placement is built starting from `top`, and the
    /// mapping of a shallower ancestor is a matter inside another container.
    ///
    /// **A mapping whose depth does not match is not taken.** A rename changes only the name and
    /// not the number of levels, so the actual destination of the correct mapping has the same
    /// number of levels as the source seen from `top`'s parent. When `dest\box\inner` and
    /// `dest\inner` appear side by side in a nested selection, the row with `top = box\inner`
    /// takes only the latter, with 1 level.
    ///
    /// It is also not taken when the captured actual destination is not below the destination
    /// folder (spelling differences are absorbed by [`Self::segments_below_dest`]). In both cases
    /// it returns `None`, and the caller falls to the requested name.
    ///
    /// `depth` is the number of levels of [`TopLevels::owner_of`]. Ancestors are walked in the
    /// spelling of the `src` side — the source of a capture is also the spelling the shell
    /// reported, so it matches literally the row that arrived from the shell. The spellings fail
    /// to agree only for rows removed before execution (`unresolved` / skips according to the
    /// policy), whose ancestors are folders that were descended into and so **were not handed to
    /// the shell**, and thus are not in the capture to begin with.
    fn placed_dir(&self, src: &Path, depth: usize) -> Option<Vec<String>> {
        let rel = tail_names(src, depth);
        if rel.len() != depth {
            return None;
        }
        // Walk the ancestors from the deepest to the owner. `src` itself is skipped because it does
        // not affect the placement.
        for (depth_from_src, ancestor) in src.ancestors().enumerate().take(depth).skip(1) {
            let depth = depth - depth_from_src;
            let Some(placed) = self.by_src.get(ancestor).and_then(|placed| {
                placed
                    .iter()
                    .rev()
                    .find_map(|p| self.segments_below_dest(p, depth))
            }) else {
                continue;
            };
            let mut segments = placed;
            // Below the ancestor, the source's names are kept (the shell did not rename there — if
            // it had, the mapping of a deeper ancestor would have been found first). The tail is
            // `src`'s own name, so drop it.
            segments.extend(rel[depth..rel.len() - 1].iter().cloned());
            return Some(segments);
        }
        None
    }
}

/// The i18n key used when the holders could be named for a failure with an in-use code (#1348).
///
/// The tests also compare through this constant — writing a raw key string directly in the
/// expected value of `assert_eq!` trips the i18n scanning guard (`i18n_key_expectation_test`)
/// (`fl!` returns the key only when the loader is uninitialized, so the convention is to take
/// the expected value from the same source as the producing side).
pub(crate) const TRANSFER_REPORT_DETAIL_IN_USE_KEY: &str = "transfer-report-detail-in-use";

/// The upper limit of paths queried to the Restart Manager in one transfer (#1348).
///
/// The same idea as the limit of [`restart_manager::holders_for_failures`] — a bulk transfer can
/// reach hundreds of items, but what can be shown to the user is a few that fit in a phrase, and
/// the query itself is a fairly heavy call that involves process enumeration. Here up to 2 paths
/// (src and the expected destination) can be queried per item, so the limit is counted in the
/// total number of paths (not the number of items).
const MAX_LOCK_QUERIES: usize = 10;

/// Builds the list of items that did not arrive from the folded outcomes (#1904 / #1348).
///
/// **[`PostItemVerdict::Transferred`] is dropped here.** The sink also puts carried items into
/// the outcome buffer — otherwise `COPYENGINE_S_PENDING` (while the confirmation UI is shown)
/// would remain as the last event, and **carried items would line up in the list with the reason
/// "unknown"** (discovered in the in-app verification of PR#1915). The exclusion means something
/// only "after settling on the last event".
///
/// # In-use codes name the holders with the Restart Manager (#1348)
///
/// Only for failures whose `hr` matches [`restart_manager::is_in_use_code`], the query target is
/// chosen in the following order:
///
/// - `COPYENGINE_E_*_DEST` (the destination is exclusively locked / access denied): **only** the
///   expected destination built with [`expected_dest`]. The Post event carries only `src`, but
///   what is held is on the destination side.
/// - `COPYENGINE_E_*_SRC` (the transfer source is exclusively locked / access denied): only `src`.
/// - Anything else (raw Win32 codes 32/33/5 and their HRESULT forms): it is unknown which side
///   holds it, so query `src` and then the expected destination in that order, and take the one
///   for which the holders could be obtained first.
///
/// If not a single holder could be obtained (the query failed, the code is not applicable, the
/// owner cannot be identified, nobody holds it), it falls to [`FailureDetail::Raw`] (the raw
/// HRESULT wording) as before.
fn unfinished_from_verdicts(
    folded: &[(PathBuf, PostItemVerdict, u32)],
    top_levels: &TopLevels,
    dest_dir: &Path,
) -> Vec<UnfinishedItem> {
    use crate::infrastructure::local_filesystem::win32_error_codes::{
        COPYENGINE_E_ACCESS_DENIED_DEST, COPYENGINE_E_ACCESS_DENIED_SRC,
        COPYENGINE_E_FILE_IS_FLD_DEST, COPYENGINE_E_FILE_TOO_LARGE, COPYENGINE_E_FLD_IS_FILE_DEST,
        COPYENGINE_E_SHARING_VIOLATION_DEST, COPYENGINE_E_SHARING_VIOLATION_SRC,
    };

    let mut queries_left = MAX_LOCK_QUERIES;
    folded
        .iter()
        .filter_map(|(src, verdict, hr)| {
            let kind = match verdict {
                PostItemVerdict::Transferred => return None,
                PostItemVerdict::Skipped => UnfinishedKind::Skipped,
                // An item of the other kind with the same name is at the destination (#3409). It
                // reaches the shell with "Keep the newer one" and with the confirmation; the reason
                // is ours, because the one Windows gives for these numbers is unrelated.
                PostItemVerdict::Failed
                    if *hr == COPYENGINE_E_FLD_IS_FILE_DEST
                        || *hr == COPYENGINE_E_FILE_IS_FLD_DEST =>
                {
                    UnfinishedKind::Failed {
                        detail: FailureDetail::other_kind(),
                    }
                }
                // The copy engine does not say which file system (#3375).
                PostItemVerdict::Failed if *hr == COPYENGINE_E_FILE_TOO_LARGE => {
                    UnfinishedKind::Failed {
                        detail: too_large_detail(),
                    }
                }
                PostItemVerdict::Failed => {
                    let holders = if restart_manager::is_in_use_code(*hr) {
                        let dest_only = *hr == COPYENGINE_E_SHARING_VIOLATION_DEST
                            || *hr == COPYENGINE_E_ACCESS_DENIED_DEST;
                        let src_only = *hr == COPYENGINE_E_SHARING_VIOLATION_SRC
                            || *hr == COPYENGINE_E_ACCESS_DENIED_SRC;
                        let mut candidates: Vec<PathBuf> = Vec::new();
                        if !dest_only {
                            candidates.push(src.clone());
                        }
                        if dest_only || !src_only {
                            candidates.extend(expected_dest(top_levels, dest_dir, src));
                        }
                        query_lock_holders(&mut queries_left, &candidates)
                    } else {
                        Vec::new()
                    };
                    let detail = if holders.is_empty() {
                        // The wording the OS used is shown as it is (it cannot be translated).
                        FailureDetail::Raw(hresult_detail(*hr))
                    } else {
                        FailureDetail::Localized {
                            key: TRANSFER_REPORT_DETAIL_IN_USE_KEY,
                            args: vec![
                                ("reason", hresult_detail(*hr).into()),
                                (
                                    "apps",
                                    crate::domain::file_system::format_lock_holders(&holders)
                                        .into(),
                                ),
                            ],
                        }
                    };
                    UnfinishedKind::Failed { detail }
                }
                // An item for which no result arrived and that stays pending. **Do not fall to
                // "carried"** — existing ≠ arriving (the same convention as #1659).
                PostItemVerdict::Pending => UnfinishedKind::Unknown,
            };
            Some(UnfinishedItem::from_path(src.clone(), kind))
        })
        .collect()
}

/// Queries `candidates` to the Restart Manager in order, and returns the first for which the
/// holders could be obtained.
///
/// `queries_left` is the remaining number of queries held by the caller ([`MAX_LOCK_QUERIES`]),
/// decremented each time one path is queried. When it runs out, nothing is queried from then on
/// and an empty list is returned — it is a limit that spans several failed items, so the caller
/// reuses the same counter.
fn query_lock_holders(
    queries_left: &mut usize,
    candidates: &[PathBuf],
) -> Vec<crate::domain::file_system::LockHolder> {
    for path in candidates {
        if *queries_left == 0 {
            break;
        }
        *queries_left -= 1;
        let holders = restart_manager::locking_processes(path);
        if !holders.is_empty() {
            return holders;
        }
    }
    Vec::new()
}

/// How to report the case where `PerformOperations` succeeded but only the abort mark was raised
/// (#578 / #1904).
///
/// # Where two requirements collide
///
/// - #578: **an unexplained abort must not be made a success**. If it were recorded in the
///   history as a success, the Undo right after would undo the unrelated operation
///   before it.
/// - #1904: **even an explainable abort must not be made a failure**. The abort mark is raised
///   even when just one item is skipped / failed, so treating it uniformly as a cancel makes
///   **even a transfer in which the user themselves chose [Skip] become "Operation canceled."**
///   (measurement).
///
/// So it is divided by "is there, on the item side, an outcome that can explain the abort":
///
/// 1. `COPYENGINE_E_USER_CANCELLED` arrived for an item → **the user's cancel** (the strongest
///    evidence)
/// 2. There is no outcome at all → **nobody explains the abort**. The protection of #578 is left
///    as it is
/// 3. There is a skip / failure → that is the reason for the abort. Here `None` is returned; the
///    caller names the failures with `ItemsNotTransferred`, and the skips are put into the list
///    while staying a success
///
/// # Why 2 is kept
///
/// The two cancel routes we could measure (the error UI and the overwrite confirmation) **both
/// make `PerformOperations` return `Err`**, so this function should not be reached. Even so,
/// "no outcomes means abort = cancel" is kept because, as long as #578 writes that "it can abort
/// even with S_OK", we should assume there are routes we have not measured — **do not say
/// something "does not happen" when it has not been measured**. The safe side is to not declare
/// success.
fn abort_verdict(
    aborted_without_error: bool,
    folded: &[(PathBuf, PostItemVerdict, u32)],
) -> Option<AppError> {
    if !aborted_without_error {
        return None;
    }
    let cancelled = folded.iter().any(|(_, verdict, hr)| {
        *verdict == PostItemVerdict::Failed && win32_error_codes::is_cancelled(*hr)
    });
    let explained = folded.iter().any(|(_, verdict, _)| {
        matches!(verdict, PostItemVerdict::Skipped | PostItemVerdict::Failed)
    });
    (cancelled || !explained).then_some(AppError::OperationCancelled)
}

/// Reduces a failure HRESULT to a short spelling that can be shown to the user (#1904).
///
/// For codes to which the OS gives wording, that is used. For those without wording, like
/// `COPYENGINE_E_*`, **the raw HRESULT is shown rather than hidden** — leaving a searchable value
/// is better than writing only "cause unknown" (this is the opposite direction from the case in
/// #1673 where the raw HRESULT appeared as is in a modal; there, extracting the Win32 code was
/// done wrongly and **a cause that could have been explained** was discarded).
///
/// **The numbers of the copy engine are not looked up** (#3409): Windows has no text for them,
/// and the one it finds belongs to another component that shares the range
/// ([`win32_error_codes::is_copy_engine_code`]).
fn hresult_detail(hr: u32) -> String {
    if win32_error_codes::is_copy_engine_code(hr) {
        return format!("0x{hr:08X}");
    }
    let message = windows::core::Error::from_hresult(windows::core::HRESULT(hr as i32))
        .message()
        .trim()
        .to_string();
    if message.is_empty() {
        format!("0x{hr:08X}")
    } else {
        message
    }
}

/// Builds the `TransferDest` per top-level item from `intended` (the pre-execution snapshot) and
/// `captured` (the src and actual destination of all Post events).
///
/// The check is done with [`pair_by_spelling`], absorbing short name ↔ long form and case
/// differences while keeping apart two items that differ only in case. Items beneath are naturally
/// excluded because they match no intended `src_key`. Overwrite judgment = it pre-existed and the
/// actual destination matches the expected destination (on an automatic rename it is a different
/// path, so it is not an overwrite). Apart from keying `captured`, it is pure logic.
///
/// The handling of a missed capture is decided by the caller ([`Uncaptured`]).
///
/// Each capture is keyed only once (#2042) — see [`build_outcomes_keyed`].
fn build_outcomes(
    intended: Vec<IntendedItem>,
    captured: &[(PathBuf, PathBuf)],
    uncaptured: Uncaptured<'_>,
) -> Vec<TransferDest> {
    build_outcomes_keyed(intended, captured, uncaptured, PairKey::of).0
}

/// The body of [`build_outcomes`]. `key` is taken as an argument for the test that counts the
/// number of keying calls to show that the indexing is effective (#2042).
fn build_outcomes_keyed(
    intended: Vec<IntendedItem>,
    captured: &[(PathBuf, PathBuf)],
    uncaptured: Uncaptured<'_>,
    key: impl Fn(&Path) -> PairKey,
) -> (Vec<TransferDest>, Vec<PathBuf>) {
    let src_keys = || intended.iter().map(|item| &item.src_key);
    let found = pair_by_spelling(
        src_keys(),
        captured.iter().map(|(s, _)| key(s)),
        Keep::First,
    );
    let not_arrived = match uncaptured {
        Uncaptured::AssumeTransferred(keys) => {
            pair_by_spelling(src_keys(), keys.iter().cloned(), Keep::First)
        }
        Uncaptured::Drop => vec![None; intended.len()],
    };
    // The sources of items inferred as "carried" because of a missed capture. The inference rule is
    // in this one place only — the caller does not copy the same judgment but receives it from
    // here (#1387; the material for reporting items that cannot be verified as "not verified").
    let mut assumed: Vec<PathBuf> = Vec::new();
    let dests = intended
        .into_iter()
        .zip(found)
        .zip(not_arrived)
        .filter_map(|((item, found), not_arrived)| match found {
            Some(at) => {
                let actual_dest = &captured[at].1;
                let overwrote = item.pre_existed && key(actual_dest).folded == item.dest_key;
                Some(TransferDest {
                    src: item.src,
                    dest: actual_dest.clone(),
                    overwrote,
                })
            }
            None => match uncaptured {
                Uncaptured::AssumeTransferred(_) if not_arrived.is_none() => {
                    assumed.push(item.src.clone());
                    Some(TransferDest {
                        src: item.src,
                        dest: item.intended_dest,
                        overwrote: true,
                    })
                }
                Uncaptured::AssumeTransferred(_) | Uncaptured::Drop => None,
            },
        })
        .collect();
    (dests, assumed)
}

/// One item handed to the shell, for [`arrivals_below_merged`].
struct SentItem {
    src: PathBuf,
    src_key: PairKey,
    /// Where it was to land (folded). One that landed under another name merged with nothing.
    dest_key: Vec<u16>,
    /// Its place in the results, when it landed on something that was there before.
    merged: Option<usize>,
}

impl SentItem {
    fn of(item: &IntendedItem) -> Self {
        Self {
            src: item.src.clone(),
            src_key: item.src_key.clone(),
            dest_key: item.dest_key.clone(),
            merged: None,
        }
    }
}

/// The captured pairs below each of `dests` that landed on something that was there before
/// ([`NativeCopyOutcome::merged_arrivals`], #3429), with the source spelled under the item's `src`.
///
/// The shell reports long paths, so only the items themselves are resolved (`src_key`), not each of
/// the captured ones. An item that was submitted together with a folder above it is captured for both,
/// so the destination decides which one a pair belongs to. `Box` and `box` can be two items with the
/// same folded keys on both sides, so among those the one spelled like the captured source is taken.
/// That is decided among **all** the items `sent`, also one that was created or is not in the results:
/// otherwise its children would be given to the one that merged.
///
/// `whole` are the captured sources that were carried in one piece
/// ([`win32_error_codes::carried_in_one_piece`], #3446). An item that is only inferred to be carried
/// because its event was missed has nothing below it and is not `whole`: its tags stay where they were
/// rather than go to files that were there before.
fn arrivals_below_merged(
    sent: Vec<SentItem>,
    dests: &[TransferDest],
    captured: &[(PathBuf, PathBuf)],
    whole: &HashSet<&Path>,
) -> Vec<MergedArrivals> {
    const SEPARATOR: u16 = b'\\' as u16;
    if !dests.iter().any(|d| d.overwrote) {
        return Vec::new();
    }
    let spelled = |path: &Path| {
        let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        win32_path::strip_verbatim_prefix(&wide)
    };
    let landed: HashMap<&Path, usize> = dests
        .iter()
        .enumerate()
        .map(|(at, d)| (d.src.as_path(), at))
        .collect();
    let mut by_src: HashMap<Vec<u16>, Vec<SentItem>> = HashMap::new();
    for mut item in sent {
        if let Some(&at) = landed.get(item.src.as_path()) {
            item.merged = dests[at].overwrote.then_some(at);
        }
        by_src
            .entry(item.src_key.folded.clone())
            .or_default()
            .push(item);
    }
    let mut found: Vec<Vec<ArrivedBelow>> = vec![Vec::new(); dests.len()];
    let mut whole_items = vec![false; dests.len()];
    for (src, dest) in captured {
        let src_key = PairKey::from_long_form(spelled(src));
        let dest_key = fold_case(spelled(dest));
        let is_whole = whole.contains(src.as_path());
        let itself = by_src
            .get(&src_key.folded)
            .into_iter()
            .flatten()
            .filter(|item| item.dest_key == dest_key)
            .max_by_key(|item| item.src_key.spelled_from_the_end(&src_key));
        if let Some(at) = itself.and_then(|item| item.merged) {
            whole_items[at] = is_whole;
        }
        let owner = src_key
            .folded
            .iter()
            .enumerate()
            .filter(|(_, c)| **c == SEPARATOR)
            .filter_map(|(at, _)| by_src.get(&src_key.folded[..at]))
            .flatten()
            .filter(|item| {
                dest_key
                    .strip_prefix(item.dest_key.as_slice())
                    .is_some_and(|rest| rest.first() == Some(&SEPARATOR))
            })
            .max_by_key(|item| item.src_key.spelled_from_the_end(&src_key));
        let Some(at) = owner.and_then(|item| item.merged) else {
            continue;
        };
        // The destination is as deep below its item as the source is.
        let depth = dest.components().count() - dests[at].dest.components().count();
        let names: Vec<_> = src.components().rev().take(depth).collect();
        let below: PathBuf = names.into_iter().rev().collect();
        found[at].push(ArrivedBelow {
            src: dests[at].src.join(below),
            dest: dest.clone(),
            whole: is_whole,
        });
    }
    dests
        .iter()
        .zip(found)
        .zip(whole_items)
        .filter(|((d, _), _)| d.overwrote)
        .map(|((d, below), whole)| MergedArrivals {
            src: d.src.clone(),
            whole,
            below,
        })
        .collect()
}

/// The keys of the items, among the folded outcomes, whose **last event is not "carried"**
/// (#2502).
///
/// A skip ([Skip] of the error UI, `FOFX_KEEPNEWERFILE`) returns as a success, so it becomes a
/// target of the inference on success ([`Uncaptured::AssumeTransferred`]). This is the material
/// for removing them from it. Items that stayed pending with no result (`Pending`) are removed
/// too — existing ≠ arriving (the same convention as [`unfinished_from_verdicts`]).
///
/// `keys` are the collation keys in the same order and number as `folded`
/// ([`fold_verdicts_keyed`]). They are not keyed again here — in a transfer that skipped 900 items
/// the round trips of `GetLongPathNameW` would double.
fn not_arrived_keys(folded: &[(PathBuf, PostItemVerdict, u32)], keys: &[PairKey]) -> Vec<PairKey> {
    folded
        .iter()
        .zip(keys)
        .filter(|((_, verdict, _), _)| *verdict != PostItemVerdict::Transferred)
        .map(|(_, key)| key.clone())
        .collect()
}

/// How to treat top-level items that could not be captured (#560 / #1720).
///
/// A transfer itself may succeed and yet miss a Post event (`ProgressSink` depends on
/// notifications from the shell). **When it is known to have succeeded**, a miss is made to fall
/// to the "transferred" side, treated as an overwrite = irreversible, leaning to the safe side.
/// On the other hand, **on failure**, "not transferred" is closer to the reality — an item that
/// could not be queued shows up as a missed capture as it is, so treating it as transferred would
/// put a nonexistent destination into the target of Undo.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Uncaptured<'a> {
    /// Treat as transferred (the actual destination is the expected destination, treated as an
    /// overwrite). On success.
    ///
    /// **Only items that declared nothing are inferred** (#2502). Items with the keys held
    /// ([`not_arrived_keys`]) are dropped because the shell declared that they "did not arrive".
    /// A skip returns as a success, so if it were dragged into the inference here, an item that
    /// was [Skip]ped in the Undo / Redo of a move would be put into the results as "carried", and
    /// the record would move to the stack on the other side and be discarded on the next
    /// operation.
    AssumeTransferred(&'a [PairKey]),
    /// Drop from the results. On failure.
    ///
    /// A cancel is **the worst shape** that comes here (#2038) — the untransferred (n−k) items are
    /// not in the index, and the old implementation's `find` scanned **all** k captured items for
    /// each one. In a transfer stopped at 329 of 6000 items, the transfer stopped immediately but
    /// the completion notification came 552 seconds later (about 1.9 million `match_key`
    /// syscalls).
    Drop,
}

/// The shell flags passed to a duplicate — **`FOF_SILENT` only for calls without an owner
/// window** (#1922).
///
/// For a duplicate that has an owner = comes from the app's window, `FOF_SILENT` is not set (the
/// design decision of #1021; see the doc of [`duplicate_item`]). If left unset, even a headless
/// call without an owner — a duplicate test that goes all the way to the real shell — creates the
/// shell's progress aggregation (class `OperationStatusWindow`), and **the test process itself
/// displays `N 件の実行中のアクション`** ("N actions in progress") (measurement: running the
/// duplicate test 5 times gives 5 of them).
///
/// The judgment is **whether the HWND is null** rather than `is_none()` of `owner: Option<isize>`
/// because it uses the same material as the branching of `SetOwnerWindow` right below. A call that
/// arrives as `Some(0)` also means "there is no owner", and the two judgments are not made to
/// disagree.
fn duplicate_flags(owner_hwnd: HWND) -> FILEOPERATION_FLAGS {
    if owner_hwnd.0.is_null() {
        FOF_ALLOWUNDO | FOF_SILENT
    } else {
        FOF_ALLOWUNDO
    }
}

/// Copies a single item under another name into the same parent folder (duplicate).
///
/// Unlike copy/move, **`FOF_SILENT` is not set for a call that has an owner** (#1021; the
/// judgment is [`duplicate_flags`]). The [`ProgressSink`] this function `Advise`s **looks only at
/// the abort flag** (no progress callback), so notifications from the shell stop here and byte
/// progress never reaches the `DuplicateJob` above. The only material for showing the app's own
/// progress dialog is the item-count progress that `DuplicateJob` emits per item, and for a
/// duplicate of one item it does not reach the display condition (`processed_items > 0`) and the
/// dialog is not created (`docs/dev/specs/ui/dialogs/progress.md`). So if the shell's progress
/// were also erased here, the progress display would be gone during the duplicate of a large
/// file. Only a call without an owner (tests) suppresses it — there is nobody to show it to
/// (#1922).
///
/// # Abort has two entrances, the shell's window and the app's "abort", and the merge point is the abort of `PerformOperations` (#2066)
///
/// `cancellation_token` is the flag of `JobContext`, passed as it is by `DuplicateJob`. When the
/// flag is raised, each callback of the sink ([`ProgressSink::check_cancel`]) returns
/// `ERROR_CANCELLED`, and the shell aborts the operation. Previously the sink was not
/// `Advise`d, so "Cancel Job" in the job list **worked only between items**, and since the user
/// usually chooses a single item, even a 2 GB file and a folder of 20000 items ran to completion
/// (in-app verification of #2020). The [Cancel] of the shell's window had worked before that, and
/// both gather at the result of `PerformOperations`.
///
/// The way of reading the result is the same two stages as [`transfer_items`]. For `Err`, use the
/// code with [`win32_error_codes::is_cancelled`]; even for `Ok`, if `GetAnyOperationsAborted()`
/// is true, **it is not called a success** (#578). It is an operation of one item, so the "abort
/// explainable by a skip" that #1904 separated for transfers does not occur.
///
/// # The `.0` of the return value — returns only its own created item by a **temporary name** (review P1 of PR#2067)
///
/// If the duplicate of a folder is stopped midway, the shell does not delete the children it has
/// finished carrying (measurement: 89 of 20000 items remained. For a single file, the partial
/// file is deleted). Unless the remaining destination is put into the results, no history is
/// recorded and the next `Z` undoes the unrelated operation before it. But **it must not return
/// someone else's item** (Undo would send it to the Recycle Bin). The shell does not notify the
/// `PostCopyItem` of an aborted top level as a success, so the entity of the destination cannot be
/// found by the capture either.
///
/// So the copy is made under a **temporary name unique to this call** ([`duplicate_temp_name`]),
/// and on success it is renamed to the real name with a non-replacing `MoveFileExW`
/// ([`rename_no_replace`]). Whatever exists under the temporary name was created by this
/// operation, so a partial product left by an abort or a failure can be returned regardless of
/// ownership ([`settle_partial`]; if the real name is free it is moved there, and if not it is
/// returned under the temporary name). A form that compares "whether the destination exists
/// before and after the call" is not adopted — the name input dialog does not reject existing
/// names, so if the user types an existing name and chooses "Replace" in the shell's overwrite
/// confirmation, the item that was there before would be recorded as a created item, and in the
/// window where another process creates the same name at the same time, someone else's item would
/// be grabbed too.
///
/// **If the destination already exists before the call, it returns [`AppError::AlreadyExists`]
/// and does not call the shell.** A duplicate is an operation called after resolving a unique
/// name, and overwriting is not in the contract (the duplicates of S3 / WebDAV / Graph also
/// reject existing names). Even if another process takes the real name between this check and the
/// temporary name, the copy lands under the temporary name, only the rename fails with
/// `AlreadyExists`, and the completed duplicate is returned in `.0` under the temporary name (the
/// user can fix the name. No overwrite occurs).
///
/// Cost: the shell's progress window shows the temporary name (`name.nfdup-…`).
///
/// Where the mark of the web is a separate file next to the item (a WSL share), the rename leaves it
/// under the temporary name, so it is moved to the real name afterwards ([`carry_left_mark`],
/// #3389).
///
/// [`ProgressSink::check_cancel`]: crate::infrastructure::local_filesystem::progress_sink::ProgressSink
pub fn duplicate_item(
    src: &Path,
    new_name: &str,
    owner: Option<isize>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> (Option<PathBuf>, Result<(), AppError>) {
    if let Err(e) = validation::validate_new_file_name(new_name) {
        return (None, Err(e));
    }
    let src = crate::domain::virtual_path::normalize_path_buf(src);
    // A duplicate also goes through the same shell resolution as [`transfer_items`], so passing a
    // name with a trailing period / space **duplicates the neighboring item** (measurement
    // 2026-08-16: the duplicate of `dot.` returned `Ok`, and the contents of the resulting file
    // were those of the neighbor `dot`. Since it is not an error, it is harder to notice than a
    // transfer). It can be told from the form of the name, so it is returned before handing over
    // to the shell (#1720).
    if win32_path::has_shell_unaddressable_component(&src) {
        return (
            None,
            Err(AppError::ItemsNotTransferred(display_names(
                std::slice::from_ref(&src),
            ))),
        );
    }
    let owner_hwnd = owner
        .map(|h| HWND(h as *mut _))
        .unwrap_or(HWND(std::ptr::null_mut()));
    let file_op: IFileOperation =
        match unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) } {
            Ok(f) => f,
            Err(e) => return (None, Err(AppError::Io(e.into()))),
        };

    unsafe {
        if !owner_hwnd.0.is_null() {
            let _ = file_op.SetOwnerWindow(owner_hwnd);
        }
        if let Err(e) = file_op.SetOperationFlags(duplicate_flags(owner_hwnd)) {
            return (None, Err(AppError::Io(e.into())));
        }

        // A sink that looks only at the abort flag (#2066). No progress callback is passed, so the
        // shell's notifications stop here and do not touch the creation condition of the app's own
        // progress dialog (the progress notification). A failure of `Advise` (cookie 0) is ignored
        // — only the flag fails to reach, and the duplicate itself still works.
        let cancel_ptr = cancellation_token.map(|t| t as *const _);
        let sink: IFileOperationProgressSink =
            ProgressSink::new(cancel_ptr, None).keeping_sparse().into();
        let cookie = file_op.Advise(&sink).unwrap_or(0);

        let src_wide = to_wide(src.as_os_str());
        let src_item: IShellItem =
            match SHCreateItemFromParsingName(PCWSTR(src_wide.as_ptr()), None) {
                Ok(item) => item,
                Err(e) => return (None, Err(AppError::Io(e.into()))),
            };

        let Some(parent_path) = src.parent() else {
            return (
                None,
                Err(AppError::InvalidPath(ErrorDetail::key(
                    "error-detail-path-no-parent",
                ))),
            );
        };
        let parent_wide = to_wide(parent_path.as_os_str());
        let parent_item: IShellItem =
            match SHCreateItemFromParsingName(PCWSTR(parent_wide.as_ptr()), None) {
                Ok(item) => item,
                Err(e) => return (None, Err(AppError::Io(e.into()))),
            };
        // A duplicate does not overwrite (the section of the doc). If one exists, `AlreadyExists`
        // as with other file systems, and the shell is not called.
        let dest = parent_path.join(new_name);
        if dest.exists() {
            return (None, Err(AppError::AlreadyExists(new_name.to_string())));
        }
        // Let the shell create it under a temporary name, and rename to the real name after
        // success (the section of the doc).
        let temp_name = duplicate_temp_name(new_name);
        let temp_path = parent_path.join(&temp_name);
        let temp_name_wide: Vec<u16> = temp_name.encode_utf16().chain(std::iter::once(0)).collect();

        // Do not discard a queue failure (#1720). If discarded, only the `E_UNEXPECTED` =
        // "Catastrophic failure" (the Japanese OS message `致命的なエラーです。`) that an empty
        // `PerformOperations()` returns appears, and the reason does not reach the user.
        if let Err(e) = file_op.CopyItem(
            &src_item,
            &parent_item,
            PCWSTR(temp_name_wide.as_ptr()),
            None,
        ) {
            return (None, Err(AppError::Io(e.into())));
        }
        let op_res = file_op.PerformOperations();
        if cookie != 0 {
            let _ = file_op.Unadvise(cookie);
        }
        let failure = match op_res {
            Err(e) => {
                let code = e.code().0 as u32;
                if win32_error_codes::is_cancelled(code) {
                    Some(AppError::OperationCancelled)
                } else {
                    Some(AppError::Io(e.into()))
                }
            }
            // Even with `S_OK`, if the abort mark is raised it is not called a success (#578; the
            // way of reading is in the doc).
            Ok(()) => file_op
                .GetAnyOperationsAborted()
                .map(|b| b.as_bool())
                .unwrap_or(false)
                .then_some(AppError::OperationCancelled),
        };
        match failure {
            Some(e) => (settle_partial(&temp_path, &dest), Err(e)),
            None => match finish_duplicate_rename(&temp_path, &dest, owner_hwnd) {
                Ok(()) => {
                    carry_left_mark(&temp_path, &dest);
                    (Some(dest), Ok(()))
                }
                // The completed duplicate remains under the temporary name. It is still returned as
                // a result (it can be reverted with Undo).
                Err(e) => (Some(temp_path), Err(e)),
            },
        }
    }
}

/// The **temporary name unique to this call** that a duplicate has the shell create (the doc of
/// [`duplicate_item`]).
///
/// The real name is placed at the head so that a user who sees the progress window or an item
/// left midway can tell what it is a duplicate of. It is qualified with the process id and the
/// time, so duplicates of the same name running in parallel do not collide. The tail is
/// alphanumeric, so adding it to a `new_name` that passed [`validation::validate_new_file_name`]
/// does not make an abnormal name.
///
/// **It is made to fit within the component limit ([`MAX_NAME_UTF16_UNITS`] = 255)** (review P2
/// of PR#2067). `validate_new_file_name` does not look at the length, so adding the suffix to a
/// valid name of exactly 255 units would make only the temporary name exceed the limit and
/// `CopyItem` would refuse it, so **a name that could be duplicated before would no longer be
/// duplicable**. The original name side is truncated in UTF-16 units, and the identifying suffix
/// is always kept. If the cut position falls between a surrogate pair, the high surrogate is also
/// dropped — creating an unpaired surrogate cannot be turned back into a `String`.
///
/// [`MAX_NAME_UTF16_UNITS`]: crate::domain::file_name::MAX_NAME_UTF16_UNITS
fn duplicate_temp_name(new_name: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let suffix = format!(".nfdup-{:x}-{nanos:x}", std::process::id());
    let budget = crate::domain::file_name::MAX_NAME_UTF16_UNITS - suffix.encode_utf16().count();
    let mut stem: Vec<u16> = new_name.encode_utf16().take(budget).collect();
    if matches!(stem.last(), Some(u) if (0xD800..=0xDBFF).contains(u)) {
        stem.pop();
    }
    let mut name = String::from_utf16(&stem).expect("cut at a UTF-16 boundary");
    name.push_str(&suffix);
    name
}

/// The finishing rename of a duplicate (temporary name → real name).
///
/// Normally [`rename_no_replace`]. **Only on access denied, redo with the shell's `RenameItem`**
/// (#1450). In a place only an administrator can write to, the shell's copy can elevate with the
/// user's consent (UAC) and create up to the temporary name, but the following `MoveFileExW` is
/// refused with this process's privileges, and the completed duplicate remained under the
/// temporary name (measurement: `elevation_probe`). Via the shell, the rename can elevate too.
///
/// As a cost, **a second UAC appears** — elevation is per shell operation (`PerformOperations`),
/// and the elevation of the previous operation is not carried over (measurement).
///
/// **Let the shell judge whether elevation is needed** (`FOFX_REQUIREELEVATION` is not set;
/// self-review M2). Access denied from `MoveFileExW` is not limited to insufficient privileges; it
/// is also returned when renaming a folder that other processes (indexer, AV) have open beneath.
/// Going directly to UAC there would make a UAC with no reason suddenly appear in an unprotected
/// place. The shell shows the "Administrator permission is required" confirmation only for
/// insufficient privileges.
///
/// **If even the shell could not do it, return the original access denied as it is**
/// (self-review M3). If the result of the user declining the confirmation or UAC were made
/// `OperationCancelled`, `DuplicateJob` would silently stop the remaining items as with an abort,
/// and the duplicate under the temporary name would remain unexplained. With the original error
/// it is conveyed as a failure as before the fix, and the completed duplicate is returned as a
/// result under the temporary name (by the caller).
fn finish_duplicate_rename(temp: &Path, dest: &Path, owner_hwnd: HWND) -> Result<(), AppError> {
    match rename_no_replace(temp, dest) {
        Err(e) if is_access_denied(&e) => match rename_via_shell(temp, dest, owner_hwnd) {
            Ok(()) => Ok(()),
            Err(shell) => {
                log::warn!(
                    "could not redo the duplicate's rename with the shell: {temp:?} ({shell})"
                );
                Err(e)
            }
        },
        other => other,
    }
}

/// The flags of the rename redone with the shell ([`finish_duplicate_rename`]).
///
/// `FOF_RENAMEONCOLLISION` is not set — with it, a collision would land under another name and the
/// duplicate would not get the name the user chose. A collision is returned first by
/// [`rename_no_replace`] as `AlreadyExists`, so what comes here is only the race in which another
/// process created the same name afterwards, and then the shell's overwrite confirmation appears
/// (`FOF_NOCONFIRMATION` is also not set, so it does not replace silently).
/// `FOFX_REQUIREELEVATION` is also not set (the shell decides whether elevation is needed; the doc
/// of [`finish_duplicate_rename`]).
fn shell_rename_flags() -> FILEOPERATION_FLAGS {
    FOF_ALLOWUNDO | FOF_SILENT
}

/// Renames `temp` to the name of `dest` with the shell's `RenameItem`
/// ([`finish_duplicate_rename`]).
///
/// It is a failure if the abort mark is raised even with `S_OK`, or if `dest` does not exist after
/// the rename (the same way of reading as #578) — in that case the duplicate remains under the
/// temporary name, and the caller returns the temporary name as a result.
fn rename_via_shell(temp: &Path, dest: &Path, owner_hwnd: HWND) -> Result<(), AppError> {
    let new_name = dest
        .file_name()
        .ok_or_else(|| AppError::InvalidPath(ErrorDetail::key("error-detail-path-no-name")))?;
    let temp_wide = to_wide(temp.as_os_str());
    let name_wide = to_wide(new_name);
    // SAFETY: The wide strings passed are null-terminated and live for the duration of the call.
    // COM is already initialized by the caller (the same thread as `duplicate_item`).
    unsafe {
        let file_op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)
            .map_err(|e| AppError::Io(e.into()))?;
        if !owner_hwnd.0.is_null() {
            let _ = file_op.SetOwnerWindow(owner_hwnd);
        }
        file_op
            .SetOperationFlags(shell_rename_flags())
            .map_err(|e| AppError::Io(e.into()))?;
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(temp_wide.as_ptr()), None)
            .map_err(|e| AppError::Io(e.into()))?;
        file_op
            .RenameItem(&item, PCWSTR(name_wide.as_ptr()), None)
            .map_err(|e| AppError::Io(e.into()))?;
        match file_op.PerformOperations() {
            Err(e) if win32_error_codes::is_cancelled(e.code().0 as u32) => {
                return Err(AppError::OperationCancelled);
            }
            Err(e) => return Err(AppError::Io(e.into())),
            Ok(()) => {}
        }
        let aborted = file_op
            .GetAnyOperationsAborted()
            .map(|b| b.as_bool())
            .unwrap_or(false);
        if aborted || !dest.exists() {
            return Err(AppError::OperationCancelled);
        }
    }
    Ok(())
}

/// A non-replacing rename (`MoveFileExW`, flags 0). [`AppError::AlreadyExists`] if the destination
/// exists.
///
/// `std::fs::rename` is not used because on Windows it sets `MOVEFILE_REPLACE_EXISTING` — it would
/// erase an existing item of the same name without even leaving it in the Recycle Bin (the same
/// judgment as `crud::rename_without_shell`).
///
/// The paths go through the entry of [`win32_path`] (review P2 of PR#2067). Passing `to_wide`
/// directly would silently fail beyond `MAX_PATH`, and **the shell's copy would succeed but only
/// the final rename would fail**, leaving the user with a failed duplicate and a created item
/// under the temporary name. `from` is an existing item the app had created
/// ([`win32_path::existing_item_wide`]), and `to` is the name about to be created
/// ([`win32_path::file_api_wide`]).
fn rename_no_replace(from: &Path, to: &Path) -> Result<(), AppError> {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS};
    use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};

    let from_wide = win32_path::existing_item_wide(from);
    let to_wide_ = win32_path::file_api_wide(to);
    unsafe {
        MoveFileExW(
            PCWSTR(from_wide.as_ptr()),
            PCWSTR(to_wide_.as_ptr()),
            MOVE_FILE_FLAGS(0),
        )
    }
    .map_err(|e| match win32_error_codes::win32_code(&e) {
        Some(code) if code == ERROR_ALREADY_EXISTS.0 || code == ERROR_FILE_EXISTS.0 => {
            AppError::AlreadyExists(
                to.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            )
        }
        _ => AppError::Io(e.into()),
    })
}

/// The settlement of the **partial product** left under the temporary name after an abort or a
/// failure (the doc of [`duplicate_item`]).
///
/// What exists under the temporary name was created by this operation, so it can be returned
/// regardless of ownership. If the real name is free, it is moved there (to the user it looks like
/// "a `docs~1` that was duplicated partway", the same appearance as when the temporary name was
/// not used). If not free, it is returned under the temporary name — no replacement is made.
/// `None` if nothing remains (on an abort of a single file the shell deletes the partial file).
fn settle_partial(temp_path: &Path, dest: &Path) -> Option<PathBuf> {
    if !temp_path.exists() {
        return None;
    }
    match rename_no_replace(temp_path, dest) {
        Ok(()) => {
            carry_left_mark(temp_path, dest);
            Some(dest.to_path_buf())
        }
        Err(_) => Some(temp_path.to_path_buf()),
    }
}

/// After a duplicate was renamed from its temporary name to `dest`, moves the Mark of the Web the
/// rename left under the temporary name (#3389).
///
/// On a WSL share the shell's copy writes the mark as a separate file named after the temporary
/// name, and the rename does not take it along, so `name.nfdup-…:Zone.Identifier` was left next to
/// the duplicate ([`zone_identifier::carry_detached`]). On NTFS the mark moved with the item and
/// nothing is done.
///
/// A failure is only logged: the duplicate itself is complete, and what remains is the state before
/// the fix (the mark under the temporary name).
///
/// [`zone_identifier::carry_detached`]: crate::infrastructure::zone_identifier::carry_detached
fn carry_left_mark(temp: &Path, dest: &Path) {
    if let Err(e) = crate::infrastructure::zone_identifier::carry_detached(temp, dest) {
        log::warn!(
            "could not move the mark left under the duplicate's temporary name {temp:?}: {e}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rename redone with the shell neither becomes another name on collision nor replaces
    /// silently, and leaves the need for elevation to the shell (#1450. `FOFX_REQUIREELEVATION`
    /// forces UAC even in an unprotected place; self-review M2).
    #[test]
    fn shell_rename_flags_neither_rename_on_collision_nor_overwrite_silently() {
        use windows::Win32::UI::Shell::FOFX_REQUIREELEVATION;
        let f = shell_rename_flags().0;
        assert_eq!(f & FOF_RENAMEONCOLLISION.0, 0);
        assert_eq!(f & FOF_NOCONFIRMATION.0, 0);
        assert_eq!(f & FOFX_REQUIREELEVATION.0, 0);
    }

    /// The temporary name starts with the real name, differs on every call, and does not become an
    /// abnormal name (#2066, review P1 of PR#2067).
    #[test]
    fn duplicate_temp_name_is_unique_and_keeps_the_intended_name_visible() {
        let a = duplicate_temp_name("docs~1");
        let b = duplicate_temp_name("docs~1");
        assert!(a.starts_with("docs~1.nfdup-"), "{a}");
        assert_ne!(
            a, b,
            "duplicates of the same name running in parallel do not collide"
        );
        validation::validate_new_file_name(&a)
            .expect("the temporary name must not be an abnormal name");
    }

    /// Even for a name right at the limit, the temporary name fits in 255 UTF-16 units and the
    /// suffix is always kept (review P2 of PR#2067). An implementation that does not truncate the
    /// original name side exceeds 255 and is red.
    #[test]
    fn duplicate_temp_name_stays_within_the_component_limit() {
        use crate::domain::file_name::MAX_NAME_UTF16_UNITS;
        for len in [240usize, 254, 255] {
            let name: String = std::iter::repeat_n('あ', len).collect();
            let temp = duplicate_temp_name(&name);
            let units = temp.encode_utf16().count();
            assert!(
                units <= MAX_NAME_UTF16_UNITS,
                "a name of {len} units → {units} units"
            );
            assert!(
                temp.contains(".nfdup-"),
                "the identifying suffix must remain"
            );
            assert!(
                temp.starts_with('あ'),
                "the head of the original name must remain"
            );
        }
    }

    /// Even if the cut position falls between a surrogate pair, an unpaired surrogate is not
    /// created (review P2 of PR#2067). An implementation that does not drop the high half of the
    /// pair panics in `String::from_utf16` and is red.
    #[test]
    fn duplicate_temp_name_does_not_split_a_surrogate_pair() {
        use crate::domain::file_name::MAX_NAME_UTF16_UNITS;
        // Measure the length of the suffix, and build a name in which the high half of the pair
        // comes right before the budget.
        let suffix_units = duplicate_temp_name("").encode_utf16().count();
        let budget = MAX_NAME_UTF16_UNITS - suffix_units;
        // After budget-1 units of 'a', U+1F600 (a surrogate pair = 2 units). The cut position is
        // between the pair.
        let mut name: String = std::iter::repeat_n('a', budget - 1).collect();
        name.push('\u{1F600}');
        name.push('z');
        let temp = duplicate_temp_name(&name);
        assert!(temp.encode_utf16().count() <= MAX_NAME_UTF16_UNITS);
        assert!(
            !temp.contains('\u{1F600}'),
            "if the pair does not fit entirely, drop the whole pair: {temp}"
        );
        assert!(temp.starts_with(&"a".repeat(budget - 1)));
    }

    /// The settlement of a partial product after an abort or a failure (#2066, review P1 of
    /// PR#2067). There is no way to deterministically cause "create partway and stop" with the real
    /// shell, so the container left under the temporary name is created here and measured.
    ///
    /// If the real name is free it is moved there, and if it has been taken, it is returned under
    /// the temporary name **without replacing**. If mutated into the form "return the destination
    /// that exists afterward", the second case returns someone else's `docs~1` and is red.
    #[test]
    fn settle_partial_moves_to_the_intended_name_only_when_it_is_free() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = dir.path().join("docs~1");

        // Nothing remains.
        assert_eq!(settle_partial(&dir.path().join("nothing"), &dest), None);

        // Free → to the real name.
        let temp = dir.path().join(duplicate_temp_name("docs~1"));
        std::fs::create_dir(&temp).expect("partial");
        std::fs::write(temp.join("a.bin"), b"x").expect("child");
        assert_eq!(settle_partial(&temp, &dest), Some(dest.clone()));
        assert!(dest.join("a.bin").exists() && !temp.exists());

        // Taken → stays under the temporary name. Someone else's `docs~1` is not touched.
        let temp2 = dir.path().join(duplicate_temp_name("docs~1"));
        std::fs::create_dir(&temp2).expect("partial 2");
        std::fs::write(temp2.join("b.bin"), b"y").expect("child 2");
        assert_eq!(settle_partial(&temp2, &dest), Some(temp2.clone()));
        assert!(
            dest.join("a.bin").exists(),
            "someone else's destination is intact"
        );
        assert!(!dest.join("b.bin").exists(), "neither replaces nor merges");
        assert!(temp2.join("b.bin").exists());
    }

    // The collation key of a synthetic (nonexistent) path becomes the fallback of `match_key`
    // (lowercasing). The capture side also goes through the same `match_key`, so they match.
    fn intended(src: &str, dest: &str, pre_existed: bool) -> IntendedItem {
        let src = PathBuf::from(src);
        let intended_dest = PathBuf::from(dest);
        IntendedItem {
            src_key: PairKey::of(&src),
            dest_key: match_key(&intended_dest),
            dest_dir: intended_dest
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default(),
            src,
            intended_dest,
            pre_existed,
            copy_name: None,
        }
    }

    /// Whether the bit is set in the flags (`FILEOPERATION_FLAGS` is a Copy newtype).
    fn has(flags: FILEOPERATION_FLAGS, bit: FILEOPERATION_FLAGS) -> bool {
        flags.0 & bit.0 == bit.0
    }

    /// By default (ask), the confirmation UI is **not suppressed** (#576; the same overwrite
    /// behavior as Explorer).
    ///
    /// If this falls to the suppressing side, the copies of users who have not touched the setting
    /// start silently overwriting.
    #[test]
    fn asking_never_suppresses_the_shell_confirmation() {
        let flags = native_flags(ConflictHandling::ASK);
        assert!(!has(flags, FOF_NOCONFIRMATION));
        assert!(!has(flags, FOF_RENAMEONCOLLISION));
        assert!(!has(flags, FOFX_KEEPNEWERFILE));
        // The suppression of the progress dialog (#1021) and Undo (#560) are always set,
        // regardless of the policy.
        assert!(has(flags, FOF_SILENT));
        assert!(has(flags, FOF_ALLOWUNDO));
        // **The error UI is not suppressed by default** (#1904). It is a route that presumes the
        // user is attached to it, and being able to choose [Retry] / [Skip] on the spot when it
        // fails is faster.
        assert!(!has(flags, FOF_NOERRORUI));
    }

    /// A duplicate suppresses progress **only for a call without an owner** (#1021 / #1922).
    ///
    /// **Both directions are checked.** A mutation in which `FOF_SILENT` is set with an owner
    /// breaks the design decision of #1021 (progress and the means of canceling vanish in the
    /// duplicate of a large file), and a mutation in which it is not set without an owner brings
    /// back #1922 (the test process itself displays the shell's progress window). With only one of
    /// them, either "always set" or "never set" passes green.
    ///
    /// `FOF_ALLOWUNDO` is always set regardless of whether there is an owner (#560).
    #[test]
    fn duplicate_suppresses_the_shell_progress_only_without_an_owner() {
        let headless = duplicate_flags(HWND(std::ptr::null_mut()));
        assert!(
            has(headless, FOF_SILENT),
            "a duplicate without an owner shows the shell's progress window (#1922)"
        );
        assert!(has(headless, FOF_ALLOWUNDO));

        // The only material for the judgment is whether it is null, and this HWND is **not
        // dereferenced** (it is not passed to `SetOwnerWindow`). So `dangling_mut`, which needs no
        // pointee, will do.
        let owned = duplicate_flags(HWND(std::ptr::dangling_mut()));
        assert!(
            !has(owned, FOF_SILENT),
            "a duplicate from the app loses both progress and the means of canceling (#1021)"
        );
        assert!(has(owned, FOF_ALLOWUNDO));
    }

    /// **The error UI is suppressed only in unattended mode** (#1904).
    ///
    /// Without it, a single failed item makes the shell's modal appear and **unattended operation
    /// stops there** (measurement: copying while the destination was held open exclusively showed
    /// the `使用中のフォルダー` ("Folder In Use") dialog;
    /// `transfer_outcome_probe::probe_error_ui_appears_without_noerrorui`).
    ///
    /// That it is **not set** for the default side (`ASK`) and pre-approval (`PREAPPROVED`) is
    /// checked in the same test — looking at only one side would let a mutation that falls to
    /// "always set" pass green. Pre-approval (folder sync #940) merely approved whether to
    /// overwrite, and **the handling of errors was not entrusted too**.
    #[test]
    fn only_unattended_suppresses_the_shell_error_ui() {
        for policy in [
            UnattendedPolicy::Overwrite,
            UnattendedPolicy::Skip,
            UnattendedPolicy::KeepBoth,
            UnattendedPolicy::KeepNewer,
        ] {
            assert!(
                has(
                    native_flags(ConflictHandling::unattended(policy)),
                    FOF_NOERRORUI
                ),
                "{policy:?} does not suppress the error UI (one failure stops unattended operation)"
            );
        }
        assert!(
            !has(native_flags(ConflictHandling::ASK), FOF_NOERRORUI),
            "suppressing the error UI by default hides failures on the spot"
        );
        assert!(
            !has(native_flags(ConflictHandling::PREAPPROVED), FOF_NOERRORUI),
            "what was approved is only whether to overwrite, not the handling of errors"
        );
    }

    /// Pre-approval (#940) suppresses the confirmation **independently of** unattended mode. If it
    /// were arranged so that removing one still leaves the other suppressing, it could not be
    /// measured that either gate works on its own.
    #[test]
    fn preapproval_suppresses_confirmation_on_its_own() {
        let flags = native_flags(ConflictHandling::PREAPPROVED);
        assert!(has(flags, FOF_NOCONFIRMATION));
        assert!(has(flags, FOF_NOCONFIRMMKDIR));
        assert!(!has(flags, FOF_RENAMEONCOLLISION), "sync does not rename");
        assert!(
            !has(flags, FOFX_KEEPNEWERFILE),
            "sync does not choose by date"
        );
    }

    /// The mapping per policy (#1448). **What happens if the policies are mixed up is not "no
    /// confirmation appears" but "a different action silently runs"**, so both the bits that are
    /// set and the bits that are not set are checked per policy.
    #[test]
    fn each_policy_maps_to_its_own_shell_flags() {
        let flags = |p| native_flags(ConflictHandling::unattended(p));

        // A question unrelated to the policy (folder creation) is never shown under any policy.
        for policy in [
            UnattendedPolicy::Overwrite,
            UnattendedPolicy::Skip,
            UnattendedPolicy::KeepBoth,
            UnattendedPolicy::KeepNewer,
        ] {
            assert!(has(flags(policy), FOF_NOCONFIRMMKDIR), "{policy:?}");
        }

        // The suppression of the overwrite confirmation is only for the 3 policies that left the
        // decision to the shell.
        for policy in [
            UnattendedPolicy::Overwrite,
            UnattendedPolicy::KeepBoth,
            UnattendedPolicy::KeepNewer,
        ] {
            assert!(has(flags(policy), FOF_NOCONFIRMATION), "{policy:?}");
        }
        // **It is not set for skip** (P1 of PR#1909). The colliding items are not handed over, so
        // normally no confirmation appears, and if one did it would be only the race in which
        // another process created the same name between the judgment and the execution. If
        // suppressed there, "skip = keep the existing item and do not write" would silently turn
        // into an overwrite.
        assert!(!has(flags(UnattendedPolicy::Skip), FOF_NOCONFIRMATION));

        // Overwrite is just "do not confirm" (= the shell's default action is replacement).
        let overwrite = flags(UnattendedPolicy::Overwrite);
        assert!(!has(overwrite, FOF_RENAMEONCOLLISION));
        assert!(!has(overwrite, FOFX_KEEPNEWERFILE));

        // Keep both is the shell's automatic renaming. It does not choose by date.
        let keep_both = flags(UnattendedPolicy::KeepBoth);
        assert!(has(keep_both, FOF_RENAMEONCOLLISION));
        assert!(!has(keep_both, FOFX_KEEPNEWERFILE));

        // "Keep the newer one" is the shell's date comparison. It does not rename (renaming would
        // keep both).
        let newer = flags(UnattendedPolicy::KeepNewer);
        assert!(has(newer, FOFX_KEEPNEWERFILE));
        assert!(!has(newer, FOF_RENAMEONCOLLISION));

        // There is no flag that maps to skip. **Renaming or date comparison must not be
        // substituted** (if substituted, an item that should have been skipped would appear at the
        // destination under another name or overwritten).
        let skip = flags(UnattendedPolicy::Skip);
        assert!(!has(skip, FOF_RENAMEONCOLLISION));
        assert!(!has(skip, FOFX_KEEPNEWERFILE));
    }

    /// Skip removes the colliding files **before handing them to the shell** (#1448).
    ///
    /// The paths do not exist, so `is_plain_dir` is false — it goes through the branch "drop a
    /// collision that is not a folder". Merging folders needs a real file system, so that is
    /// measured on the `tests.rs` side.
    #[test]
    fn skipping_drops_only_the_colliding_items() {
        let items = vec![
            intended("C:\\s\\hit.txt", "C:\\d\\hit.txt", true),
            intended("C:\\s\\new.txt", "C:\\d\\new.txt", false),
        ];
        let Expansion {
            kept,
            unresolved: undeliverable,
            opened,
            skipped,
            ..
        } = expand_colliding_folders(
            ConflictHandling::unattended(UnattendedPolicy::Skip),
            items,
            None,
        )
        .unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].src, PathBuf::from("C:\\s\\new.txt"));
        assert!(
            undeliverable.is_empty(),
            "items dropped according to the policy are counted as misses"
        );
        assert!(
            opened.is_empty(),
            "the source folder is noted although it was not descended into"
        );
        // **The dropped items are returned** (#1904). If this is empty, the list at completion
        // shows "0 skipped", and although 900 were removed it reads as "everything was carried".
        assert_eq!(
            skipped,
            vec![PathBuf::from("C:\\s\\hit.txt")],
            "the items dropped according to the policy must be returned by name"
        );
    }

    /// Policies other than skip, the default and pre-approval drop not a single item.
    ///
    /// If this narrowed unconditionally by `pre_existed`, **the transfer of a user who chose
    /// overwrite would not happen for a single item** (and would still return as a success).
    /// `pre_existed` was originally "the premise of the overwrite judgment", and this is also a
    /// gatekeeper to keep the meaning from doing double duty.
    #[test]
    fn every_other_policy_keeps_the_colliding_items() {
        let handlings = [
            ConflictHandling::ASK,
            ConflictHandling::PREAPPROVED,
            ConflictHandling::unattended(UnattendedPolicy::Overwrite),
            ConflictHandling::unattended(UnattendedPolicy::KeepBoth),
            ConflictHandling::unattended(UnattendedPolicy::KeepNewer),
        ];
        for handling in handlings {
            let items = vec![
                intended("C:\\s\\hit.txt", "C:\\d\\hit.txt", true),
                intended("C:\\s\\new.txt", "C:\\d\\new.txt", false),
            ];
            assert_eq!(
                expand_colliding_folders(handling, items, None)
                    .unwrap()
                    .kept
                    .len(),
                2,
                "{handling:?} dropped an item"
            );
        }
    }

    /// Fails when: under "Overwrite" a merged folder without a collision of the other kind is taken
    /// apart, or one with such a collision is not (#3409, the owner's decision: only the branches
    /// that lead to it are opened, so that the ordinary overwrite stays as it was).
    #[test]
    fn overwrite_opens_only_the_branches_that_lead_to_an_item_of_the_other_kind() {
        let root = tempfile::TempDir::new().expect("temp dir");
        let at = |rel: &str| root.path().join(rel);
        let put = |rel: &str| {
            let path = at(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        };
        put(r"s\plain\inner\a.txt");
        put(r"s\mixed\calm\b.txt");
        put(r"s\mixed\hot\x\c.txt");
        put(r"d\plain\inner\a.txt");
        put(r"d\mixed\calm\b.txt");
        put(r"d\mixed\hot\x");
        let items = || {
            vec![
                intended(
                    at(r"s\plain").to_str().unwrap(),
                    at(r"d\plain").to_str().unwrap(),
                    true,
                ),
                intended(
                    at(r"s\mixed").to_str().unwrap(),
                    at(r"d\mixed").to_str().unwrap(),
                    true,
                ),
            ]
        };

        let out = expand_colliding_folders(
            ConflictHandling::unattended(UnattendedPolicy::Overwrite),
            items(),
            None,
        )
        .unwrap();

        let mut kept: Vec<PathBuf> = out.kept.iter().map(|item| item.src.clone()).collect();
        kept.sort();
        let mut expected = vec![at(r"s\plain"), at(r"s\mixed\calm")];
        expected.sort();
        assert_eq!(kept, expected, "handed over whole where nothing collides");
        let mut opened = out.opened.clone();
        opened.sort();
        let mut expected_opened = vec![at(r"s\mixed"), at(r"s\mixed\hot")];
        expected_opened.sort();
        assert_eq!(opened, expected_opened);
        assert_eq!(out.other_kind, vec![at(r"s\mixed\hot\x")]);
        assert!(out.skipped.is_empty() && out.unresolved.is_empty());

        // The look into the merged folders stops when the transfer is cancelled.
        let cancelled = std::sync::atomic::AtomicBool::new(true);
        assert!(matches!(
            expand_colliding_folders(
                ConflictHandling::unattended(UnattendedPolicy::Overwrite),
                items(),
                Some(&cancelled),
            ),
            Err(AppError::OperationCancelled)
        ));
    }

    /// Fails when: taking a merge apart goes on after the transfer was cancelled (PR#3425 review
    /// P2). Under "Skip" nothing is looked for beforehand, so only the expansion can stop it.
    #[test]
    fn taking_a_merge_apart_stops_on_cancel() {
        let root = tempfile::TempDir::new().expect("temp dir");
        let at = |rel: &str| root.path().join(rel);
        for rel in [r"s\box\a.txt", r"d\box\a.txt"] {
            std::fs::create_dir_all(at(rel).parent().unwrap()).unwrap();
            std::fs::write(at(rel), "x").unwrap();
        }
        let items = || {
            vec![intended(
                at(r"s\box").to_str().unwrap(),
                at(r"d\box").to_str().unwrap(),
                true,
            )]
        };
        let cancelled = std::sync::atomic::AtomicBool::new(true);
        for policy in [UnattendedPolicy::Skip, UnattendedPolicy::KeepBoth] {
            assert!(
                matches!(
                    expand_colliding_folders(
                        ConflictHandling::unattended(policy),
                        items(),
                        Some(&cancelled)
                    ),
                    Err(AppError::OperationCancelled)
                ),
                "{policy:?}"
            );
        }
        // Not cancelled: it is taken apart.
        let out = expand_colliding_folders(
            ConflictHandling::unattended(UnattendedPolicy::Skip),
            items(),
            None,
        )
        .unwrap();
        assert_eq!(out.opened, vec![at(r"s\box")]);
    }

    /// Fails when: a folder that goes to two places is taken apart for a collision that is only at
    /// one of them (PR#3425 review P3). `s\parent` and `s\parent\child` are carried together, so
    /// `child` merges into `d\parent\child` and into `d\child`; only `d\child` has a file where
    /// `child` has a folder.
    #[test]
    fn a_merge_is_opened_only_for_a_collision_at_its_own_destination() {
        let root = tempfile::TempDir::new().expect("temp dir");
        let at = |rel: &str| root.path().join(rel);
        let put = |rel: &str| {
            let path = at(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        };
        put(r"s\parent\m\a.txt");
        put(r"s\parent\child\x\b.txt");
        put(r"d\parent\m");
        put(r"d\parent\child\x\b.txt");
        put(r"d\child\x");
        let item = |src: &str, dest: &str| {
            intended(at(src).to_str().unwrap(), at(dest).to_str().unwrap(), true)
        };
        let items = vec![
            item(r"s\parent", r"d\parent"),
            item(r"s\parent\child", r"d\child"),
        ];

        let out = expand_colliding_folders(
            ConflictHandling::unattended(UnattendedPolicy::Overwrite),
            items,
            None,
        )
        .unwrap();

        let kept: Vec<(PathBuf, PathBuf)> = out
            .kept
            .iter()
            .map(|item| (item.src.clone(), item.intended_dest.clone()))
            .collect();
        assert_eq!(
            kept,
            vec![(at(r"s\parent\child"), at(r"d\parent\child"))],
            "the clean merge into d\\parent\\child is handed over whole"
        );
        let mut other_kind = out.other_kind.clone();
        other_kind.sort();
        assert_eq!(other_kind, vec![at(r"s\parent\child\x"), at(r"s\parent\m")]);
    }

    /// Fails when: the text Windows finds for a number of the copy engine is shown (#3409). For
    /// `0x8027000B` (a folder onto a file) it is about "SoH packets", for `0x8027000C` about the
    /// "NapAgent service".
    #[test]
    fn copy_engine_codes_are_not_described_by_the_os() {
        for hr in [0x8027_000B_u32, 0x8027_000C, 0x8027_0028] {
            assert_eq!(hresult_detail(hr), format!("0x{hr:08X}"));
        }
        // Outside the range the text of Windows is still used (access denied has one).
        assert_ne!(hresult_detail(0x8007_0005), "0x80070005");
    }

    /// Fails when: the list gives the text of Windows instead of the reason for an item of the
    /// other kind that the shell reported (#3409; "Keep the newer one" reaches the shell with it).
    #[test]
    fn the_shell_reporting_an_item_of_the_other_kind_is_listed_with_that_reason() {
        let tops = unnamed(&["C:\\s\\box", "C:\\s\\note.txt"]);
        let folded = vec![
            (
                PathBuf::from("C:\\s\\box"),
                PostItemVerdict::Failed,
                win32_error_codes::COPYENGINE_E_FLD_IS_FILE_DEST,
            ),
            (
                PathBuf::from("C:\\s\\note.txt"),
                PostItemVerdict::Failed,
                win32_error_codes::COPYENGINE_E_FILE_IS_FLD_DEST,
            ),
        ];
        let rows = unfinished_from_verdicts(&folded, &tops, Path::new("C:\\d"));
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(
                row.kind,
                UnfinishedKind::Failed {
                    detail: FailureDetail::other_kind()
                },
                "{row:?}"
            );
        }
    }

    /// Fails when: the list shows the bare number for a file too large for the destination (#3375).
    #[test]
    fn the_shell_reporting_a_too_large_file_is_listed_with_that_reason() {
        let tops = unnamed(&["C:\\s\\big.bin"]);
        let folded = vec![(
            PathBuf::from("C:\\s\\big.bin"),
            PostItemVerdict::Failed,
            win32_error_codes::COPYENGINE_E_FILE_TOO_LARGE,
        )];
        let rows = unfinished_from_verdicts(&folded, &tops, Path::new("C:\\d"));
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].kind,
            UnfinishedKind::Failed {
                detail: too_large_detail()
            }
        );
    }

    // ─── Relating to the top level at submission (#1904) ──────────────────

    /// A list of top levels without another name (they go by the source's name at the destination).
    fn unnamed(paths: &[&str]) -> TopLevels {
        TopLevels::new(paths.iter().map(|p| (PathBuf::from(p), None)).collect())
    }

    /// Nothing captured (the shell did not create the container / created it under the requested
    /// name).
    fn nothing_captured() -> ShellPlacements<'static> {
        ShellPlacements::new(Path::new("C:\\dest"), &[])
    }

    /// A top-level item itself is its own owner, directly under the destination (the relative
    /// hierarchy is empty).
    #[test]
    fn a_top_level_item_owns_itself() {
        let tops = unnamed(&["C:\\src\\file.txt"]);
        let item = attribute_to_top_level(
            &tops,
            &nothing_captured(),
            PathBuf::from("C:\\src\\file.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(item.top_src, PathBuf::from("C:\\src\\file.txt"));
        assert_eq!(item.name, "file.txt");
        assert!(item.rel_dir.is_empty(), "{:?}", item.rel_dir);
    }

    // ─── Building the expected destination (#1348) ────────────────────────

    /// For the top-level item itself, the expected destination is its name directly under the
    /// destination folder.
    #[test]
    fn expected_dest_of_a_top_level_item_is_directly_under_dest() {
        let tops = unnamed(&["C:\\src\\file.txt"]);
        let dest = expected_dest(&tops, Path::new("C:\\dest"), Path::new("C:\\src\\file.txt"));
        assert_eq!(dest, Some(PathBuf::from("C:\\dest\\file.txt")));
    }

    /// Beneath a top-level item, it is the place with the top level's name inserted under the
    /// destination.
    #[test]
    fn expected_dest_of_a_descendant_is_under_the_top_level_name() {
        let tops = unnamed(&["C:\\src\\box"]);
        let dest = expected_dest(
            &tops,
            Path::new("C:\\dest"),
            Path::new("C:\\src\\box\\inner\\b.txt"),
        );
        assert_eq!(dest, Some(PathBuf::from("C:\\dest\\box\\inner\\b.txt")));
    }

    /// When there is no specified name, the name directly under the destination is taken from
    /// **the real name on the `src` side that the shell notified, not the spelling at selection
    /// time** (review finding P2 of PR#2286). The spelling at selection time can be an 8.3 short
    /// name or differ in case — here it differs in case, and building by that spelling would query
    /// a different path.
    #[test]
    fn expected_dest_takes_the_top_level_name_from_the_notified_src() {
        let tops = unnamed(&["C:\\src\\LONGFI~1.TXT"]);
        let dest = expected_dest(
            &tops,
            Path::new("C:\\dest"),
            Path::new("C:\\src\\longfi~1.txt"),
        );
        assert_eq!(dest, Some(PathBuf::from("C:\\dest\\longfi~1.txt")));
    }

    /// A `src` that belongs to no top-level item cannot be built. Not querying anything is chosen
    /// over pointing at someone else's items by guesswork.
    #[test]
    fn expected_dest_of_an_unrelated_path_is_none() {
        let tops = unnamed(&["C:\\src\\box"]);
        let dest = expected_dest(&tops, Path::new("C:\\dest"), Path::new("C:\\other\\a.txt"));
        assert_eq!(dest, None);
    }

    /// A top-level item carried with a specified name (`copy_name`; #1479) goes by that specified
    /// name directly under the destination — with the source's real name as is, the expected
    /// destination built for a transfer whose name changes at the destination (copy under another
    /// name, etc.) would disagree with the name the shell actually uses (#1348 self-review M1).
    #[test]
    fn expected_dest_uses_the_copy_name_when_given() {
        let tops = TopLevels::new(vec![(
            PathBuf::from("C:\\src\\a.txt"),
            Some("a_1.txt".to_string()),
        )]);
        let dest = expected_dest(&tops, Path::new("C:\\dest"), Path::new("C:\\src\\a.txt"));
        assert_eq!(dest, Some(PathBuf::from("C:\\dest\\a_1.txt")));
    }

    /// Beneath a top-level item that has a specified name is also the place with the specified name
    /// inserted.
    #[test]
    fn expected_dest_of_a_descendant_uses_the_copy_name_of_its_top_level() {
        let tops = TopLevels::new(vec![(
            PathBuf::from("C:\\src\\box"),
            Some("box_renamed".to_string()),
        )]);
        let dest = expected_dest(
            &tops,
            Path::new("C:\\dest"),
            Path::new("C:\\src\\box\\inner\\b.txt"),
        );
        assert_eq!(
            dest,
            Some(PathBuf::from("C:\\dest\\box_renamed\\inner\\b.txt"))
        );
    }

    /// A leaf beneath has its **placement as seen from the top level's parent** (without its own
    /// name). If this is empty, the retry falls directly under the destination and the hierarchy
    /// is flattened.
    #[test]
    fn a_descendant_gets_its_place_under_the_top_level() {
        let tops = unnamed(&["C:\\src\\box"]);
        let item = attribute_to_top_level(
            &tops,
            &nothing_captured(),
            PathBuf::from("C:\\src\\box\\inner\\b.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(item.top_src, PathBuf::from("C:\\src\\box"));
        assert_eq!(item.rel_dir, vec!["box".to_string(), "inner".to_string()]);
    }

    /// A file directly under the top level has only the top level's name in the hierarchy.
    #[test]
    fn a_direct_child_gets_only_the_top_level_name() {
        let tops = unnamed(&["C:\\src\\box"]);
        let item = attribute_to_top_level(
            &tops,
            &nothing_captured(),
            PathBuf::from("C:\\src\\box\\a.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(item.rel_dir, vec!["box".to_string()]);
    }

    /// **In a nested selection, it is attached to the deepest top-level item.** When `box` and
    /// `box\inner` are carried together, both are ancestors of the leaf, but `box\inner` is also
    /// carried as a top level to `dest\inner`. Choosing the shallower one would create a
    /// `dest\box\inner\` that does not exist at the destination.
    #[test]
    fn the_deepest_matching_top_level_item_wins() {
        let tops = unnamed(&["C:\\src\\box", "C:\\src\\box\\inner"]);
        let item = attribute_to_top_level(
            &tops,
            &nothing_captured(),
            PathBuf::from("C:\\src\\box\\inner\\b.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(item.top_src, PathBuf::from("C:\\src\\box\\inner"));
        assert_eq!(item.rel_dir, vec!["inner".to_string()]);
    }

    /// **A neighbor that merely shares a prefix is not a descendant.** `C:\s\box2` starts with
    /// `C:\s\box` but is a different folder, and picking it up by string prefix match would drag
    /// in the neighboring item (`Path::starts_with` works per segment so it does not pick it up —
    /// this pins down that we rely on that property).
    #[test]
    fn a_sibling_sharing_a_name_prefix_is_not_a_descendant() {
        let tops = unnamed(&["C:\\src\\box"]);
        let item = attribute_to_top_level(
            &tops,
            &nothing_captured(),
            PathBuf::from("C:\\src\\box2\\a.txt"),
            UnfinishedKind::Skipped,
        );
        assert_ne!(
            item.top_src,
            PathBuf::from("C:\\src\\box"),
            "the neighboring folder is picked up as a descendant"
        );
        assert_eq!(
            item.top_src,
            PathBuf::from("C:\\src\\box2\\a.txt"),
            "an item that belongs to none becomes its own owner"
        );
    }

    /// **The items beneath a container carried under another name start with the name the
    /// container goes by at the destination** (#2246). If `box` was carried as `renamed`, what
    /// exists at the destination is `dest\renamed\inner\` — if the real name `box` were queued,
    /// the retry would create and land in a nonexistent `dest\box\inner\`.
    #[test]
    fn a_renamed_top_level_heads_its_descendants_with_the_dest_name() {
        let tops = TopLevels::new(vec![(
            PathBuf::from("C:\\src\\box"),
            Some("renamed".to_string()),
        )]);
        let item = attribute_to_top_level(
            &tops,
            &nothing_captured(),
            PathBuf::from("C:\\src\\box\\inner\\b.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(item.top_src, PathBuf::from("C:\\src\\box"));
        assert_eq!(item.name, "b.txt", "the leaf keeps the source's name");
        assert_eq!(
            item.rel_dir,
            vec!["renamed".to_string(), "inner".to_string()]
        );
    }

    /// The row of a container carried under another name **itself** stays directly under the
    /// destination (empty). The other name is inherited by the retry from the owner's `dest_name`,
    /// so queueing it here would make `dest\renamed\renamed`.
    #[test]
    fn a_renamed_top_level_itself_keeps_an_empty_rel_dir() {
        let tops = TopLevels::new(vec![(
            PathBuf::from("C:\\src\\box"),
            Some("renamed".to_string()),
        )]);
        let item = attribute_to_top_level(
            &tops,
            &nothing_captured(),
            PathBuf::from("C:\\src\\box"),
            UnfinishedKind::Skipped,
        );
        assert!(item.rel_dir.is_empty(), "{:?}", item.rel_dir);
    }

    /// A shortcut to build a capture list of `(source, actual destination)`.
    fn caps(pairs: &[(&str, &str)]) -> Vec<(PathBuf, PathBuf)> {
        pairs
            .iter()
            .map(|(s, d)| (PathBuf::from(s), PathBuf::from(d)))
            .collect()
    }

    fn segs(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    /// **If the shell created the container under another name, the rows beneath start with that
    /// name** (#2257). If `FOF_RENAMEONCOLLISION` of "keep both" created `box` as `box - コピー`
    /// and `box` were queued anyway, the retry would mix into the user's existing `dest\box\`. It
    /// wins over the requested other name.
    #[test]
    fn a_top_level_the_shell_renamed_heads_its_descendants_with_the_real_name() {
        let tops = TopLevels::new(vec![(
            PathBuf::from("C:\\src\\box"),
            Some("renamed".to_string()),
        )]);
        let captured = caps(&[
            ("C:\\src\\box", "C:\\dest\\renamed - コピー"),
            ("C:\\src\\box\\inner", "C:\\dest\\renamed - コピー\\inner"),
        ]);
        let placements = ShellPlacements::new(Path::new("C:\\dest"), &captured);
        let item = attribute_to_top_level(
            &tops,
            &placements,
            PathBuf::from("C:\\src\\box\\inner\\b.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(item.top_src, PathBuf::from("C:\\src\\box"));
        assert_eq!(item.rel_dir, segs(&["renamed - コピー", "inner"]));
    }

    /// **A rename at an intermediate level is also picked up.** The shape in which, inside a `box`
    /// that was descended into for a merge (not captured), the shell created the junction `sub` as
    /// `sub - コピー`. The head stays the requested `box`, and only the renamed level becomes the
    /// real name.
    #[test]
    fn a_renamed_folder_below_a_merged_top_level_keeps_the_merged_head() {
        let tops = unnamed(&["C:\\src\\box"]);
        let captured = caps(&[("C:\\src\\box\\sub", "C:\\dest\\box\\sub - コピー")]);
        let placements = ShellPlacements::new(Path::new("C:\\dest"), &captured);
        let item = attribute_to_top_level(
            &tops,
            &placements,
            PathBuf::from("C:\\src\\box\\sub\\deep\\b.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(item.rel_dir, segs(&["box", "sub - コピー", "deep"]));
    }

    /// **In a nested selection, only the mapping whose depth matches is taken.** Carrying `box` and
    /// `box\inner` together maps `inner` to two places, `dest\box\inner` and `dest\inner`. The
    /// owner is the deeper `box\inner`, so the placement is `["inner"]` — taking the mapping inside
    /// `box` would give `["box","inner"]`, which disagrees with the owner (`inner` directly under
    /// the destination).
    #[test]
    fn a_copy_at_the_wrong_depth_is_not_taken() {
        let tops = unnamed(&["C:\\src\\box", "C:\\src\\box\\inner"]);
        // Put the mapping with the wrong depth last (to fail an implementation that picks the last
        // one).
        let captured = caps(&[
            ("C:\\src\\box\\inner", "C:\\dest\\inner - コピー"),
            ("C:\\src\\box\\inner", "C:\\dest\\box\\inner"),
        ]);
        let placements = ShellPlacements::new(Path::new("C:\\dest"), &captured);
        let item = attribute_to_top_level(
            &tops,
            &placements,
            PathBuf::from("C:\\src\\box\\inner\\b.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(item.top_src, PathBuf::from("C:\\src\\box\\inner"));
        assert_eq!(item.rel_dir, segs(&["inner - コピー"]));
    }

    /// **A spelling difference in the destination folder does not fall to the requested name.**
    /// Even if the destination the user passed (an 8.3 short name or a case difference) and the
    /// long form the shell reports disagree, they are seen as the same folder by [`match_key`].
    /// Comparing by spelling would silently go back to `["box", …]` and mix into the existing
    /// `dest\box\`. The name is taken in the spelling the shell used.
    #[test]
    fn a_differently_spelled_destination_still_matches_the_capture() {
        let tops = unnamed(&["C:\\src\\box"]);
        let captured = caps(&[("C:\\src\\box", "C:\\Dest\\box - コピー")]);
        let placements = ShellPlacements::new(Path::new("c:\\DEST"), &captured);
        let item = attribute_to_top_level(
            &tops,
            &placements,
            PathBuf::from("C:\\src\\box\\a.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(item.rel_dir, segs(&["box - コピー"]));
    }

    /// **The owner is found even with a spelling difference** (review of PR#2259). Even if the
    /// spelling of the submitted item (8.3 short name, case difference) and the spelling of the
    /// row the shell reports disagree, they are seen as the same item by [`match_key`]. With
    /// literal containment alone, it would fall to `from_path`, `top_src` would disagree with the
    /// submitted item, and the retry would discard the row. The name in the placement is taken
    /// from the row's `src` (the shell's spelling), and the rename of an ancestor that literally
    /// matches the capture's source is also picked up. A match at a non-separator position (`box`
    /// and `box2`) is not picked up.
    #[test]
    fn an_owner_spelled_differently_from_the_row_is_still_found() {
        let tops = unnamed(&["C:\\SRC\\Box", "C:\\SRC\\Box2x"]);
        let captured = caps(&[("C:\\src\\box\\sub", "C:\\dest\\Box\\sub - コピー")]);
        let placements = ShellPlacements::new(Path::new("C:\\dest"), &captured);
        let item = attribute_to_top_level(
            &tops,
            &placements,
            PathBuf::from("C:\\src\\box\\sub\\deep\\b.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(
            item.top_src,
            PathBuf::from("C:\\SRC\\Box"),
            "the owner is the submitted item"
        );
        assert_eq!(item.rel_dir, segs(&["Box", "sub - コピー", "deep"]));

        let plain = attribute_to_top_level(
            &tops,
            &nothing_captured(),
            PathBuf::from("C:\\src\\box\\a.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(plain.top_src, PathBuf::from("C:\\SRC\\Box"));
        assert_eq!(
            plain.rel_dir,
            segs(&["box"]),
            "the name is taken from the row's spelling"
        );

        let sibling = attribute_to_top_level(
            &tops,
            &nothing_captured(),
            PathBuf::from("C:\\src\\box2\\a.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(
            sibling.top_src,
            PathBuf::from("C:\\src\\box2\\a.txt"),
            "a sibling that merely shares a name prefix is regarded as a descendant"
        );
    }

    /// **In a nested selection, even if only the shallow item has the same spelling as the row,
    /// the deep item becomes the owner** (review of PR#2259). Stopping at the shallow `box` that
    /// matched literally would make the retry land in `dest\box\inner\` instead of `dest\inner\`.
    #[test]
    fn a_deeper_owner_spelled_differently_wins_over_a_literal_shallow_one() {
        let tops = unnamed(&["C:\\src\\box", "C:\\SRC\\BOX\\inner"]);
        let item = attribute_to_top_level(
            &tops,
            &nothing_captured(),
            PathBuf::from("C:\\src\\box\\inner\\b.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(item.top_src, PathBuf::from("C:\\SRC\\BOX\\inner"));
        assert_eq!(item.rel_dir, segs(&["inner"]));
    }

    /// Top levels carried under the names a flatten copy gives them (#3399).
    fn flattened(paths: &[&str]) -> TopLevels {
        TopLevels::new(
            paths
                .iter()
                .map(|p| {
                    let rel = p.split_once("\\s\\").map_or(*p, |(_, rel)| rel);
                    (PathBuf::from(p), Some(rel.replace('\\', "_")))
                })
                .collect(),
        )
    }

    /// The owner of each row, as `(top_src, src, name)`.
    fn owners(tops: &TopLevels, rows: &[&str]) -> Vec<(PathBuf, PathBuf, String)> {
        rows.iter()
            .map(|row| {
                let item = attribute_to_top_level(
                    tops,
                    &nothing_captured(),
                    PathBuf::from(row),
                    UnfinishedKind::Skipped,
                );
                (item.top_src, item.src, item.name)
            })
            .collect()
    }

    fn owned(triples: &[(&str, &str, &str)]) -> Vec<(PathBuf, PathBuf, String)> {
        triples
            .iter()
            .map(|(top, src, name)| (PathBuf::from(top), PathBuf::from(src), name.to_string()))
            .collect()
    }

    /// Fails when: two items whose names differ only in case share an owner — the last or the
    /// first one submitted — because a deeper item sends the lookup to the folded key.
    #[test]
    fn a_case_twin_owns_its_own_row_among_deeper_items() {
        let rows = ["C:\\s\\sub\\A.txt", "C:\\s\\sub\\a.txt"];
        let expected = owned(&[
            ("C:\\s\\sub\\A.txt", "C:\\s\\sub\\A.txt", "A.txt"),
            ("C:\\s\\sub\\a.txt", "C:\\s\\sub\\a.txt", "a.txt"),
        ]);
        for order in [
            [
                "C:\\s\\sub\\A.txt",
                "C:\\s\\sub\\a.txt",
                "C:\\s\\sub\\deep\\x.txt",
            ],
            [
                "C:\\s\\sub\\deep\\x.txt",
                "C:\\s\\sub\\a.txt",
                "C:\\s\\sub\\A.txt",
            ],
        ] {
            assert_eq!(owners(&flattened(&order), &rows), expected, "{order:?}");
        }
    }

    /// The folder was opened in another case than it is stored, and the shell reports the stored
    /// spelling. The row of the item itself is spelled as submitted, so the retry knows it is the
    /// item itself and keeps the name planned for it.
    ///
    /// Fails when: the owner is taken by the folded key alone, or the row keeps the shell's
    /// spelling (`src != top_src`).
    #[test]
    fn a_case_twin_owns_its_own_row_when_the_folder_was_typed_in_another_case() {
        let rows = ["C:\\s\\sub\\A.txt", "C:\\s\\sub\\a.txt"];
        let expected = owned(&[
            ("C:\\s\\SUB\\A.txt", "C:\\s\\SUB\\A.txt", "A.txt"),
            ("C:\\s\\SUB\\a.txt", "C:\\s\\SUB\\a.txt", "a.txt"),
        ]);
        for order in [
            ["C:\\s\\SUB\\A.txt", "C:\\s\\SUB\\a.txt"],
            ["C:\\s\\SUB\\a.txt", "C:\\s\\SUB\\A.txt"],
        ] {
            assert_eq!(owners(&flattened(&order), &rows), expected, "{order:?}");
        }
    }

    /// Two folders whose names differ only in case: a file below each belongs to its own folder,
    /// with a deeper item among the items and with the parent folder typed in another case.
    ///
    /// Fails when: the rows of both folders go to one of them.
    #[test]
    fn case_twin_folders_own_their_own_rows() {
        for tops in [
            unnamed(&["C:\\s\\Box", "C:\\s\\box", "C:\\s\\x\\deep"]),
            unnamed(&["C:\\S\\Box", "C:\\S\\box"]),
            unnamed(&["C:\\S\\box", "C:\\S\\Box"]),
            // The parents spelled differently: each shares two components with either row, and
            // only the name tells them apart.
            unnamed(&["C:\\S\\Box", "C:\\s\\box"]),
            unnamed(&["C:\\s\\box", "C:\\S\\Box"]),
        ] {
            for (row, name) in [("C:\\s\\Box\\f.txt", "Box"), ("C:\\s\\box\\f.txt", "box")] {
                let item = attribute_to_top_level(
                    &tops,
                    &nothing_captured(),
                    PathBuf::from(row),
                    UnfinishedKind::Skipped,
                );
                assert_eq!(
                    item.top_src.file_name().unwrap().to_string_lossy(),
                    name,
                    "{row}"
                );
                assert_eq!(item.rel_dir, segs(&[name]), "{row}");
                assert_eq!(
                    item.src,
                    PathBuf::from(row),
                    "a row below keeps its own path"
                );
            }
        }
    }

    /// Fails when: the destination expected for a locked file is built with the name planned for
    /// its case twin.
    #[test]
    fn expected_dest_of_a_case_twin_uses_its_own_name() {
        let tops = flattened(&[
            "C:\\s\\sub\\A.txt",
            "C:\\s\\sub\\a.txt",
            "C:\\s\\sub\\deep\\x.txt",
        ]);
        for (row, name) in [
            ("C:\\s\\sub\\A.txt", "sub_A.txt"),
            ("C:\\s\\sub\\a.txt", "sub_a.txt"),
        ] {
            let dest = expected_dest(&tops, Path::new("C:\\dest"), Path::new(row));
            assert_eq!(dest, Some(Path::new("C:\\dest").join(name)), "{row}");
        }
    }

    /// **A mapping outside the container is not looked at.** The row of the top-level item itself
    /// (`src == top`) stays empty even if there is a capture — the other name is inherited by the
    /// retry from the owner. A mapping that points outside the destination folder is also not
    /// taken, and it falls to the requested name.
    #[test]
    fn captures_outside_the_top_level_or_the_destination_are_ignored() {
        let tops = unnamed(&["C:\\src\\box"]);
        let captured = caps(&[
            ("C:\\src", "C:\\dest\\src"),
            ("C:\\src\\box", "D:\\elsewhere\\box - コピー"),
        ]);
        let placements = ShellPlacements::new(Path::new("C:\\dest"), &captured);
        let top_row = attribute_to_top_level(
            &tops,
            &placements,
            PathBuf::from("C:\\src\\box"),
            UnfinishedKind::Skipped,
        );
        assert!(top_row.rel_dir.is_empty(), "{:?}", top_row.rel_dir);
        let child = attribute_to_top_level(
            &tops,
            &placements,
            PathBuf::from("C:\\src\\box\\a.txt"),
            UnfinishedKind::Skipped,
        );
        assert_eq!(child.rel_dir, segs(&["box"]));
    }

    // ─── Folding Post events and interpreting an abort (#1904) ────────────

    /// A shortcut to build a `(path, outcome, hr)` tuple.
    fn ev(path: &str, verdict: PostItemVerdict, hr: u32) -> (PathBuf, PostItemVerdict, u32) {
        (PathBuf::from(path), verdict, hr)
    }

    /// **For the same item, the last event takes effect.** The shell first sends
    /// `COPYENGINE_S_PENDING` (while the error UI is shown) and then the real result
    /// (measurement). A mutation that keeps the first one makes [Skip] and [Cancel] look the same
    /// while pending.
    #[test]
    fn folding_keeps_the_last_event_for_an_item() {
        let raw = vec![
            ev("C:\\s\\a.txt", PostItemVerdict::Pending, 0x0027_000B),
            ev("C:\\s\\a.txt", PostItemVerdict::Failed, 0x8027_0000),
        ];
        let folded = fold_verdicts(&raw);
        assert_eq!(folded.len(), 1, "the same item must be folded into one row");
        assert_eq!(folded[0].1, PostItemVerdict::Failed);
        assert_eq!(folded[0].2, 0x8027_0000, "hr must also be the last one");
    }

    /// **An item that was carried after the overwrite confirmation is not listed** (regression of
    /// the hole found in the in-app verification of PR#1915).
    ///
    /// While the OS confirmation UI is shown, `COPYENGINE_S_PENDING` arrives, and when the user
    /// chooses [Copy and Replace], a success event follows. When successes were not put into the
    /// outcome buffer, `Pending` remained as the last one, and **an item that had actually been
    /// overwritten lined up in the list with the reason "unknown"**.
    #[test]
    fn an_item_that_succeeded_after_the_confirmation_is_not_listed() {
        let raw = vec![
            ev("C:\\s\\dup.txt", PostItemVerdict::Pending, 0x0027_000B),
            ev("C:\\s\\dup.txt", PostItemVerdict::Transferred, 0),
        ];
        let folded = fold_verdicts(&raw);
        assert_eq!(
            folded[0].1,
            PostItemVerdict::Transferred,
            "the last one is the result"
        );
        let tops = TopLevels::new(Vec::new());
        let dest = Path::new("C:\\dest");
        assert!(
            unfinished_from_verdicts(&folded, &tops, dest).is_empty(),
            "a carried item remains in the list: {:?}",
            unfinished_from_verdicts(&folded, &tops, dest)
        );
    }

    /// The order of the folded result is **the order of first appearance**. If reordered, one
    /// cannot follow what happened where in the transfer.
    #[test]
    fn folding_keeps_first_appearance_order() {
        let raw = vec![
            ev("C:\\s\\z.txt", PostItemVerdict::Skipped, 0x0027_0005),
            ev("C:\\s\\a.txt", PostItemVerdict::Skipped, 0x0027_0005),
            // The second event of z.txt. **The order does not move; only the contents are
            // replaced.**
            ev("C:\\s\\z.txt", PostItemVerdict::Failed, 0x8027_0028),
        ];
        let folded = fold_verdicts(&raw);
        let names: Vec<_> = folded.iter().map(|(p, _, _)| p.clone()).collect();
        assert_eq!(
            names,
            vec![PathBuf::from("C:\\s\\z.txt"), PathBuf::from("C:\\s\\a.txt")]
        );
        assert_eq!(folded[0].1, PostItemVerdict::Failed);
    }

    /// The mapping that turns folded outcomes into rows of the list. **An item that ended while
    /// pending is `Unknown`** — it is not known whether it was carried, so it falls neither to the
    /// "carried" side nor to the "skip" side.
    #[test]
    fn unfinished_items_carry_their_reason() {
        let folded = vec![
            ev("C:\\s\\skip.txt", PostItemVerdict::Skipped, 0x0027_0005),
            ev("C:\\s\\fail.txt", PostItemVerdict::Failed, 0x8027_0028),
            ev("C:\\s\\hang.txt", PostItemVerdict::Pending, 0x0027_000B),
            // A carried item does not come here (the sink routes it to `captured`), but the mapping
            // drops it too.
            ev("C:\\s\\ok.txt", PostItemVerdict::Transferred, 0),
        ];
        let tops = TopLevels::new(Vec::new());
        let out = unfinished_from_verdicts(&folded, &tops, Path::new("C:\\dest"));
        let kinds: Vec<_> = out
            .iter()
            .map(|u| (u.src.clone(), std::mem::discriminant(&u.kind)))
            .collect();
        assert_eq!(
            kinds.len(),
            3,
            "a carried item does not enter the list: {out:?}"
        );
        assert_eq!(out[0].src, PathBuf::from("C:\\s\\skip.txt"));
        assert!(matches!(out[0].kind, UnfinishedKind::Skipped));
        assert!(matches!(out[1].kind, UnfinishedKind::Failed { .. }));
        assert!(
            matches!(out[2].kind, UnfinishedKind::Unknown),
            "an item that ended while pending must not be folded into a skip: {:?}",
            out[2].kind
        );
    }

    /// If the abort mark is not raised, the report does not change whatever the outcomes are.
    #[test]
    fn no_abort_means_no_cancellation() {
        let folded = vec![ev("C:\\s\\a.txt", PostItemVerdict::Failed, 0x8027_0000)];
        assert!(abort_verdict(false, &folded).is_none());
    }

    /// **An unexplained abort stays a cancel as before** (the protection of #578). That is the
    /// state where there is no outcome at all and only the abort mark is raised; if this fell to
    /// success, a transfer that carried nothing would be recorded in the history as "completed".
    #[test]
    fn an_unexplained_abort_stays_a_cancellation() {
        assert!(matches!(
            abort_verdict(true, &[]),
            Some(AppError::OperationCancelled)
        ));
    }

    /// **If the user's cancel has reached an item, it is a cancel whatever else there is.** If it
    /// fell to success merely because a skip was mixed in, a transfer that was supposed to be
    /// stopped would be treated as completed.
    #[test]
    fn a_user_cancellation_among_the_items_wins() {
        let folded = vec![
            ev("C:\\s\\skipped.txt", PostItemVerdict::Skipped, 0x0027_0005),
            ev("C:\\s\\stopped.txt", PostItemVerdict::Failed, 0x8027_0000),
        ];
        assert!(matches!(
            abort_verdict(true, &folded),
            Some(AppError::OperationCancelled)
        ));
    }

    /// **If a skip explains the abort, it is not made a cancel** (the side fixed by #1904). If
    /// this goes back to `Some`, a transfer in which the user themselves chose [Skip] becomes
    /// "Operation canceled." — although the other items were carried.
    #[test]
    fn an_abort_explained_by_a_skip_is_not_a_cancellation() {
        let folded = vec![ev(
            "C:\\s\\skipped.txt",
            PostItemVerdict::Skipped,
            0x0027_0005,
        )];
        assert!(
            abort_verdict(true, &folded).is_none(),
            "a skip the user chose is reported as a cancel"
        );
    }

    /// The same holds when a failure explains the abort. As **a miss, not a cancel**, the caller
    /// names the item with `ItemsNotTransferred`.
    #[test]
    fn an_abort_explained_by_a_failure_is_not_a_cancellation() {
        let folded = vec![ev(
            "C:\\s\\locked.txt",
            PostItemVerdict::Failed,
            0x8027_0028, // COPYENGINE_E_SHARING_VIOLATION_DEST (not a cancel)
        )];
        assert!(abort_verdict(true, &folded).is_none());
    }

    /// **Carried items alone do not explain an abort.** A mutation that counts `Transferred` as an
    /// "explanation" makes an unexplained abort fall to success and removes the protection of
    /// #578.
    #[test]
    fn transferred_items_do_not_explain_an_abort() {
        let folded = vec![ev("C:\\s\\ok.txt", PostItemVerdict::Transferred, 0)];
        assert!(matches!(
            abort_verdict(true, &folded),
            Some(AppError::OperationCancelled)
        ));
    }

    #[test]
    fn build_outcomes_no_conflict_is_not_overwrite() {
        // Did not pre-exist and the actual destination is as expected → overwrote=false.
        let items = vec![intended("C:\\s\\a.txt", "C:\\d\\a.txt", false)];
        let captured = vec![(PathBuf::from("C:\\s\\a.txt"), PathBuf::from("C:\\d\\a.txt"))];
        let out = build_outcomes(items, &captured, Uncaptured::AssumeTransferred(&[]));
        assert_eq!(out.len(), 1);
        assert!(!out[0].overwrote);
        assert_eq!(out[0].dest, PathBuf::from("C:\\d\\a.txt"));
    }

    #[test]
    fn build_outcomes_existing_dest_is_overwrite() {
        // Pre-existed and the actual destination = the expected destination → overwrote=true (the
        // OS replaced it). Case differences are ignored.
        let items = vec![intended("C:\\s\\a.txt", "C:\\d\\a.txt", true)];
        let captured = vec![(PathBuf::from("c:\\s\\a.txt"), PathBuf::from("C:\\d\\a.txt"))];
        let out = build_outcomes(items, &captured, Uncaptured::AssumeTransferred(&[]));
        assert!(out[0].overwrote);
    }

    #[test]
    fn build_outcomes_auto_renamed_is_not_overwrite() {
        // Even if it pre-existed, if the OS renamed automatically (a different path) the existing
        // item was not lost → overwrote=false.
        let items = vec![intended("C:\\s\\a.txt", "C:\\d\\a.txt", true)];
        let captured = vec![(
            PathBuf::from("C:\\s\\a.txt"),
            PathBuf::from("C:\\d\\a (2).txt"),
        )];
        let out = build_outcomes(items, &captured, Uncaptured::AssumeTransferred(&[]));
        assert!(!out[0].overwrote);
        assert_eq!(out[0].dest, PathBuf::from("C:\\d\\a (2).txt"));
    }

    #[test]
    fn build_outcomes_missing_capture_is_unclean() {
        // A missed capture (succeeded but the Post callback did not arrive) is overwrote=true on
        // the safe side.
        let items = vec![intended("C:\\s\\a.txt", "C:\\d\\a.txt", false)];
        let out = build_outcomes(items, &[], Uncaptured::AssumeTransferred(&[]));
        assert!(out[0].overwrote);
    }

    /// #2502: The inference on success does not drag in **items that declared they did not
    /// arrive** (skip, pending). Only items that declared nothing are inferred as "carried
    /// (treated as an overwrite)" as before. If the exclusion from the inference is removed, the
    /// skipped `skip.txt` gets into the results and this fails — in the Undo / Redo of a move that
    /// item would move to the other side together with the record, and the record would be
    /// discarded by the pre-submission check of the next operation.
    #[test]
    fn assume_transferred_spares_items_that_reported_a_skip() {
        let items = vec![
            intended("C:\\s\\ok.txt", "C:\\d\\ok.txt", false),
            intended("C:\\s\\skip.txt", "C:\\d\\skip.txt", true),
            intended("C:\\s\\pending.txt", "C:\\d\\pending.txt", false),
            intended("C:\\s\\silent.txt", "C:\\d\\silent.txt", false),
        ];
        let captured = vec![(
            PathBuf::from("C:\\s\\ok.txt"),
            PathBuf::from("C:\\d\\ok.txt"),
        )];
        // Even if declared in a spelling with different case, it is removed as the same item (the
        // check is `match_key`). `skip.txt` gets its result after pending (judged by the last
        // event).
        let raw = vec![
            ev("C:\\s\\ok.txt", PostItemVerdict::Transferred, 0),
            ev("C:\\s\\skip.txt", PostItemVerdict::Pending, 0x0027_000B),
            ev("C:\\S\\SKIP.TXT", PostItemVerdict::Skipped, 0x0027_0005),
            ev("C:\\s\\pending.txt", PostItemVerdict::Pending, 0x0027_000B),
        ];
        let (folded, keys) = fold_verdicts_keyed(&raw);
        assert_eq!(
            folded.len(),
            keys.len(),
            "the keys must be as many as the folded list"
        );
        let not_arrived = not_arrived_keys(&folded, &keys);
        let out = build_outcomes(
            items,
            &captured,
            Uncaptured::AssumeTransferred(&not_arrived),
        );
        let srcs: Vec<&Path> = out.iter().map(|d| d.src.as_path()).collect();
        assert_eq!(
            srcs,
            vec![Path::new("C:\\s\\ok.txt"), Path::new("C:\\s\\silent.txt")],
            "items that declared skip or pending must not be in the results"
        );
        assert!(!out[0].overwrote);
        assert!(
            out[1].overwrote,
            "an item that declared nothing is inferred as before"
        );
    }

    /// Only items inferred as "carried" because of a missed capture are returned (#1387; the
    /// material for reporting items that cannot be verified as "not verified"). Captured items are
    /// excluded (they can be verified), items the shell declared as not arrived are also excluded
    /// (they were not inferred as carried), and only items that are neither are targeted.
    #[test]
    fn build_outcomes_reports_only_the_items_it_assumed() {
        let items = vec![
            intended("C:\\s\\captured.txt", "C:\\d\\captured.txt", false),
            intended("C:\\s\\skipped.txt", "C:\\d\\skipped.txt", false),
            intended("C:\\s\\silent.txt", "C:\\d\\silent.txt", false),
        ];
        let captured = vec![(
            PathBuf::from("C:\\s\\captured.txt"),
            PathBuf::from("C:\\d\\captured.txt"),
        )];
        let not_arrived = [PairKey::of(Path::new("C:\\s\\skipped.txt"))];
        let (dests, assumed) = build_outcomes_keyed(
            items,
            &captured,
            Uncaptured::AssumeTransferred(&not_arrived),
            PairKey::of,
        );
        assert_eq!(dests.len(), 2, "the captured part and the inferred part");
        assert_eq!(assumed, vec![PathBuf::from("C:\\s\\silent.txt")]);
    }

    /// On failure (`Uncaptured::Drop`) nothing is inferred, so the list of inferred items is also
    /// empty.
    #[test]
    fn build_outcomes_assumes_nothing_on_failure() {
        let items = vec![intended("C:\\s\\silent.txt", "C:\\d\\silent.txt", false)];
        let (dests, assumed) = build_outcomes_keyed(items, &[], Uncaptured::Drop, PairKey::of);
        assert!(dests.is_empty());
        assert!(assumed.is_empty());
    }

    /// A missed capture on failure is **dropped from the results** (#1720).
    ///
    /// The "treated as transferred on the safe side" on success holds only because it is known
    /// that all items could be queued. On failure, an item that could not be queued shows up as a
    /// missed capture as it is, so the same treatment would put a **nonexistent destination** into
    /// the target of Undo (the Undo of a copy sends dest to the Recycle Bin).
    #[test]
    fn build_outcomes_drops_uncaptured_items_on_failure() {
        let items = vec![
            intended("C:\\s\\ok.txt", "C:\\d\\ok.txt", false),
            intended("C:\\s\\dot.", "C:\\d\\dot.", false),
        ];
        let captured = vec![(
            PathBuf::from("C:\\s\\ok.txt"),
            PathBuf::from("C:\\d\\ok.txt"),
        )];
        let out = build_outcomes(items, &captured, Uncaptured::Drop);
        assert_eq!(
            out.len(),
            1,
            "only what was transferred must remain: {out:?}"
        );
        assert_eq!(out[0].src, PathBuf::from("C:\\s\\ok.txt"));
        assert!(!out[0].overwrote);
    }

    #[test]
    fn build_outcomes_descendant_events_are_ignored() {
        // The Post events of items beneath do not match the top-level src, so they are excluded.
        let items = vec![intended("C:\\s\\dir", "C:\\d\\dir", false)];
        let captured = vec![
            (PathBuf::from("C:\\s\\dir"), PathBuf::from("C:\\d\\dir")),
            (
                PathBuf::from("C:\\s\\dir\\child.txt"),
                PathBuf::from("C:\\d\\dir\\child.txt"),
            ),
        ];
        let out = build_outcomes(items, &captured, Uncaptured::AssumeTransferred(&[]));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].dest, PathBuf::from("C:\\d\\dir"));
    }

    fn pair(wanted: &[&str], reported: &[&str], keep: Keep) -> Vec<Option<usize>> {
        let key = |p: &&str| PairKey::of(Path::new(p));
        let wanted: Vec<PairKey> = wanted.iter().map(key).collect();
        pair_by_spelling(&wanted, reported.iter().map(key), keep)
    }

    /// If several results are equally close, `keep` decides (#2042 / #2353).
    #[test]
    fn pairing_keeps_the_first_or_the_last_result_of_an_item() {
        let reported = ["C:\\s\\a.txt", "C:\\s\\a.txt"];
        assert_eq!(pair(&["C:\\s\\a.txt"], &reported, Keep::First), [Some(0)]);
        assert_eq!(pair(&["C:\\s\\a.txt"], &reported, Keep::Last), [Some(1)]);
    }

    /// A single item is found in whatever case it was submitted.
    ///
    /// Fails when: the results are compared by the exact spelling only.
    #[test]
    fn pairing_absorbs_the_case_of_a_single_item() {
        assert_eq!(
            pair(&["c:\\S\\A.TXT"], &["C:\\s\\a.txt"], Keep::First),
            [Some(0)]
        );
    }

    /// Two items that differ only in case each get their own result (#3387), also when the folder
    /// above them was submitted in another case than the shell reports.
    ///
    /// Fails when: the keys are folded (both get the first result), or the folded key is the only
    /// fallback of an exact match (both get the first result in the second case).
    #[test]
    fn pairing_tells_case_variants_apart() {
        let reported = ["C:\\Work\\A.txt", "C:\\Work\\a.txt"];
        for folder in ["C:\\Work", "c:\\WORK"] {
            let wanted = [format!("{folder}\\a.txt"), format!("{folder}\\A.txt")];
            assert_eq!(
                pair(&[&wanted[0], &wanted[1]], &reported, Keep::First),
                [Some(1), Some(0)],
                "{folder}"
            );
        }
        // The folders themselves differ only in case.
        assert_eq!(
            pair(
                &["C:\\dir\\x.txt", "C:\\DIR\\x.txt"],
                &["C:\\DIR\\x.txt", "C:\\dir\\x.txt"],
                Keep::First
            ),
            [Some(1), Some(0)]
        );
    }

    /// An item that was not processed does not take the result of its case variant (#3387).
    ///
    /// Fails when: each item looks up its own result and falls back to the folded key.
    #[test]
    fn pairing_leaves_an_unprocessed_case_variant_without_a_result() {
        assert_eq!(
            pair(
                &["C:\\s\\a.txt", "C:\\s\\A.txt"],
                &["C:\\s\\a.txt"],
                Keep::First
            ),
            [Some(0), None]
        );
    }

    /// The declaration "did not arrive" belongs to one item only (#3387).
    ///
    /// Fails when: `A.txt` is skipped and `a.txt`, whose event was missed, is dropped with it.
    #[test]
    fn a_skip_does_not_cover_the_case_variant() {
        let items = vec![
            intended("C:\\s\\a.txt", "C:\\d\\a.txt", false),
            intended("C:\\s\\A.txt", "C:\\d\\A.txt", false),
        ];
        let (folded, keys) =
            fold_verdicts_keyed(&[ev("C:\\s\\A.txt", PostItemVerdict::Skipped, 0x0027_0005)]);
        let not_arrived = not_arrived_keys(&folded, &keys);
        let out = build_outcomes(items, &[], Uncaptured::AssumeTransferred(&not_arrived));
        let srcs: Vec<&Path> = out.iter().map(|d| d.src.as_path()).collect();
        assert_eq!(srcs, [Path::new("C:\\s\\a.txt")]);
    }

    /// The success of one item does not erase the failure of its case variant (#3387).
    ///
    /// Fails when: the events are folded by the lowercase key.
    #[test]
    fn folding_keeps_the_failure_of_a_case_variant() {
        let folded = fold_verdicts(&[
            ev("C:\\s\\a.txt", PostItemVerdict::Failed, 0x8027_0028),
            ev("C:\\s\\A.txt", PostItemVerdict::Transferred, 0),
        ]);
        let verdicts: Vec<PostItemVerdict> = folded.iter().map(|(_, v, _)| *v).collect();
        assert_eq!(
            verdicts,
            [PostItemVerdict::Failed, PostItemVerdict::Transferred]
        );
    }

    /// The index is built once and then looked up, so each element of captured is keyed **only
    /// once** (#2042). The old implementation (a `find` over n intended × n captured) would key
    /// 64·65/2 = 2080 times, so if it stayed that way this would fail with `calls == 64`.
    #[test]
    fn build_outcomes_keys_each_capture_once() {
        let n = 64usize;
        let items: Vec<IntendedItem> = (0..n)
            .map(|i| {
                intended(
                    &format!("C:\\s\\f{i}.txt"),
                    &format!("C:\\d\\f{i}.txt"),
                    false,
                )
            })
            .collect();
        let captured: Vec<(PathBuf, PathBuf)> = (0..n)
            .map(|i| {
                (
                    PathBuf::from(format!("C:\\s\\f{i}.txt")),
                    PathBuf::from(format!("C:\\d\\f{i}.txt")),
                )
            })
            .collect();

        let calls = std::cell::Cell::new(0usize);
        let counting_key = |p: &Path| {
            calls.set(calls.get() + 1);
            PairKey::of(p)
        };
        let (out, _) = build_outcomes_keyed(
            items,
            &captured,
            Uncaptured::AssumeTransferred(&[]),
            counting_key,
        );

        assert_eq!(
            calls.get(),
            n,
            "each element of captured must be keyed only once (not n²)"
        );
        assert_eq!(out.len(), n);
        for (i, dest) in out.iter().enumerate() {
            assert_eq!(dest.dest, PathBuf::from(format!("C:\\d\\f{i}.txt")));
        }
    }

    /// **Even for a transfer stopped midway (most items unmatched, `Drop`), keying must stay within
    /// the number of captured items (#2038).**
    ///
    /// The `build_outcomes_keys_each_capture_once` above pins only the shape where all items match.
    /// What actually hurt was a cancel — of the n intended items, the (n−k) with no match made the
    /// old implementation's `find` scan the k captured items **to the end every time**. In a
    /// transfer stopped at 329 of 6000 items, the completion notification was delayed by 552
    /// seconds (the transfer itself stopped immediately, so to the user it was "it stopped but the
    /// window does not close").
    ///
    /// The old implementation would key (64−8)×8 + 8·9/2 = 484 times, so this fails with
    /// `calls == 8`.
    #[test]
    fn a_cancelled_transfer_keys_each_capture_once_even_when_most_items_are_uncaptured() {
        let n = 64usize;
        let k = 8usize;
        let items: Vec<IntendedItem> = (0..n)
            .map(|i| {
                intended(
                    &format!("C:\\s\\f{i}.txt"),
                    &format!("C:\\d\\f{i}.txt"),
                    false,
                )
            })
            .collect();
        // The shape where it stopped after only the first k items were carried.
        let captured: Vec<(PathBuf, PathBuf)> = (0..k)
            .map(|i| {
                (
                    PathBuf::from(format!("C:\\s\\f{i}.txt")),
                    PathBuf::from(format!("C:\\d\\f{i}.txt")),
                )
            })
            .collect();

        let calls = std::cell::Cell::new(0usize);
        let counting_key = |p: &Path| {
            calls.set(calls.get() + 1);
            PairKey::of(p)
        };
        let (out, _) = build_outcomes_keyed(items, &captured, Uncaptured::Drop, counting_key);

        assert_eq!(
            calls.get(),
            k,
            "an unmatched intended rescans captured (the shape that becomes n·k on a cancel)"
        );
        assert_eq!(
            out.len(),
            k,
            "only what was carried must remain in the results (unmatched ones are dropped)"
        );
        for (i, dest) in out.iter().enumerate() {
            assert_eq!(dest.dest, PathBuf::from(format!("C:\\d\\f{i}.txt")));
        }
    }
}

/// Live checks on a WSL share (#3389). Not run in CI: the runner has no WSL.
#[cfg(test)]
mod wsl_tests {
    use super::*;
    use crate::infrastructure::com_scope::ComScope;
    use crate::infrastructure::zone_identifier;

    /// #3389: a duplicate on a WSL share leaves nothing named after its temporary name, and the
    /// mark the shell's copy wrote is under the real name (as with File Explorer's copy).
    ///
    /// `NEXTFILER_TEST_WSL_DIR` names a scratch folder on the share
    /// (`\\wsl.localhost\<distro>\home\<user>\scratch`); the test works in a new subfolder and
    /// removes it. Fails without [`carry_left_mark`]: `copy.txt.nfdup-…:Zone.Identifier` stays
    /// next to the duplicate and `copy.txt` has no mark.
    #[test]
    #[ignore = "needs a scratch folder on a WSL share in NEXTFILER_TEST_WSL_DIR"]
    fn duplicate_item_on_a_wsl_share_leaves_no_temp_named_mark() {
        let root = PathBuf::from(
            std::env::var_os("NEXTFILER_TEST_WSL_DIR").expect("NEXTFILER_TEST_WSL_DIR"),
        );
        let _com = ComScope::new();
        let dir = root.join(format!("nf3389-{:x}", std::process::id()));
        std::fs::create_dir(&dir).expect("create the work folder");
        let src = dir.join("original.txt");
        std::fs::write(&src, b"payload").expect("write the source");

        let (made, res) = duplicate_item(&src, "copy.txt", None, None);
        let names: Vec<String> = std::fs::read_dir(&dir)
            .expect("read_dir")
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        let mark = zone_identifier::read(&dir.join("copy.txt"));
        let _ = std::fs::remove_dir_all(&dir);

        res.expect("it can duplicate");
        assert_eq!(made, Some(dir.join("copy.txt")));
        assert!(
            names.iter().all(|n| !n.contains(".nfdup-")),
            "nothing named after the temporary name is left: {names:?}"
        );
        assert!(
            mark.is_some(),
            "the shell's mark is under the real name: {names:?}"
        );
    }
}
