//! Selective Undo (#1463) — undoes a step in the middle of the history while leaving the newer
//! steps in place.
//!
//! `Z` from the top reverts only "the previous operation", so it never breaks the premise of a
//! later operation. That breaks when a step in the middle is pulled out — if `b` was moved after
//! an `a → b` rename, reverting only the rename leaves no `b` anymore. Here, **only a step whose
//! later operations have not changed the same item** can be undone on its own, and when the later
//! operations that did change it (the blockers) are selected together with it, they are reverted
//! in order from the newest.
//!
//! The check is made by the overlap of the "changed paths" (the same path, or an ancestor /
//! descendant). Paths that were merely read (a copy's source, a link's target) are not included —
//! the Undo of a copy only deletes the destination, and it does not matter if the source changed
//! later. A record that cannot be undone (`Opaque`) has no targets, so it **blocks all older
//! steps** (an operation whose changes are unknown is not jumped over; this extends the pillar of
//! #541 to the case that cannot be determined).

use super::{
    HistoryDirection, HistoryEntry, OperationRecord, UndoController, WindowState, file_op,
    targets_present,
};
use std::collections::HashSet;
use std::path::Path;
use windows::Win32::Foundation::HWND;

impl OperationRecord {
    /// The operation kind of this record (`file_op::*`). Used to look up the name for the
    /// "Operation" column of the history list from `FileOperationLogic::get_operation_name`.
    pub fn op_type(&self) -> usize {
        match self {
            OperationRecord::Rename { .. } => file_op::RENAME,
            OperationRecord::Create { kind, .. } => match kind {
                super::CreateKind::Dir { .. } => file_op::CREATE_DIR,
                super::CreateKind::File { .. } => file_op::CREATE_FILE,
                super::CreateKind::FromTemplate { .. } => file_op::CREATE_FROM_TEMPLATE,
            },
            OperationRecord::Delete { .. } => file_op::DELETE_ITEMS,
            OperationRecord::Copy { .. } => file_op::COPY_ITEMS,
            OperationRecord::Move { .. } => file_op::MOVE_ITEMS,
            OperationRecord::Duplicate { .. } => file_op::DUPLICATE_ITEM,
            OperationRecord::CreateDirs { .. } => file_op::CREATE_DIRS,
            OperationRecord::CreateFiles { .. } => file_op::CREATE_FILES_FROM_TEMPLATE,
            OperationRecord::Shortcut { .. } => file_op::CREATE_SHORTCUTS,
            OperationRecord::Link { .. } => file_op::CREATE_LINKS,
            OperationRecord::BatchRename { .. } => file_op::BATCH_RENAME,
            OperationRecord::SetAttributes { .. } => file_op::CHANGE_ATTRIBUTES,
            OperationRecord::UpdateTimestamps { .. } => file_op::UPDATE_TIMESTAMPS,
            OperationRecord::RotateImages { .. } => file_op::ROTATE_IMAGES,
            OperationRecord::Opaque { op_type } => *op_type,
        }
    }

    /// The paths this operation **changed** (items it created, deleted, renamed, or whose content
    /// or attributes it changed). `None` = unknown (`Opaque`).
    ///
    /// Paths where a source was merely read (a copy's source, a duplicate's source, a link's
    /// target, a shortcut's target) are not included. The Recycle Bin path of a deletion is not
    /// included either — it is outside the user's namespace, and no other operation touches it.
    pub fn mutated_paths(&self) -> Option<Vec<&Path>> {
        let paths: Vec<&Path> = match self {
            OperationRecord::Rename {
                old_path, new_path, ..
            } => vec![old_path, new_path],
            OperationRecord::Create { created, .. } => vec![created],
            OperationRecord::Delete { paths, .. } => paths.iter().map(|p| p.as_path()).collect(),
            OperationRecord::Copy { items, .. } => {
                items.iter().map(|(_, dest)| dest.as_path()).collect()
            }
            OperationRecord::Move { items, .. } => items
                .iter()
                .flat_map(|(src, dest)| [src.as_path(), dest.as_path()])
                .collect(),
            OperationRecord::Duplicate { items, .. } => {
                items.iter().map(|i| i.created.as_path()).collect()
            }
            OperationRecord::CreateDirs { created_roots, .. } => {
                created_roots.iter().map(|p| p.as_path()).collect()
            }
            OperationRecord::CreateFiles { created, .. } => {
                created.iter().map(|p| p.as_path()).collect()
            }
            OperationRecord::Shortcut { items, .. } => {
                items.iter().map(|(_, lnk)| lnk.as_path()).collect()
            }
            OperationRecord::Link { items, .. } => items.iter().map(|i| i.link.as_path()).collect(),
            OperationRecord::BatchRename { undo, .. } => undo
                .entries
                .iter()
                .flat_map(|e| [e.old_path.as_path(), e.new_path.as_path()])
                .collect(),
            OperationRecord::SetAttributes { items, .. } => {
                items.iter().map(|i| i.path.as_path()).collect()
            }
            OperationRecord::UpdateTimestamps { items, .. } => {
                items.iter().map(|i| i.path.as_path()).collect()
            }
            // Rotating an image (#2016) changed the content of the file that was rotated.
            OperationRecord::RotateImages { items, .. } => {
                items.iter().map(|p| p.as_path()).collect()
            }
            OperationRecord::Opaque { .. } => return None,
        };
        Some(paths)
    }
}

impl OperationRecord {
    /// Whether any of [`mutated_paths`](Self::mutated_paths) is on a file system other than a local
    /// one (an FS the shell can handle). Parent/child relations cannot be derived from paths
    /// there, so this is used to make the dependency check fall to the conservative side
    /// ([`undo_blockers`]). For a transfer it looks at the FS on the side that was changed — for a
    /// copy the destination, for a move the source and the destination.
    fn touches_non_local(&self) -> bool {
        let remote =
            |fs: &std::sync::Arc<dyn crate::domain::FileSystem>| fs.as_shell_actionable().is_none();
        match self {
            OperationRecord::Copy { dest_fs, .. } => remote(dest_fs),
            OperationRecord::Move {
                src_fs, dest_fs, ..
            } => remote(src_fs) || remote(dest_fs),
            OperationRecord::Rename { fs, .. }
            | OperationRecord::Create { fs, .. }
            | OperationRecord::Delete { fs, .. }
            | OperationRecord::Duplicate { fs, .. }
            | OperationRecord::CreateDirs { fs, .. }
            | OperationRecord::CreateFiles { fs, .. }
            | OperationRecord::Shortcut { fs, .. }
            | OperationRecord::Link { fs, .. }
            | OperationRecord::BatchRename { fs, .. }
            | OperationRecord::SetAttributes { fs, .. }
            | OperationRecord::UpdateTimestamps { fs, .. }
            | OperationRecord::RotateImages { fs, .. } => remote(fs),
            // A step whose changes are unknown is blocked separately, because `mutated_paths`
            // returns `None`.
            OperationRecord::Opaque { .. } => true,
        }
    }
}

/// The comparison key of a path. Local paths are case-insensitive, so it is lowercased, the
/// separators are unified to `\`, and the trailing separator is dropped. Other file systems
/// (cloud ID paths, etc.) are folded by the same rule — falling to the side of folding and
/// blocking extra rather than distinguishing and missing something.
fn path_key(path: &Path) -> String {
    let mut key = path.to_string_lossy().to_lowercase().replace('/', "\\");
    while key.ends_with('\\') && key.len() > 1 {
        key.pop();
    }
    key
}

/// The set of comparison keys of the paths one step changed (sorted, without duplicates).
///
/// A form that avoids comparing every combination to check for overlap. A delete or copy of a
/// select-all holds tens of thousands of paths in one step, and with just two such steps side by
/// side a brute-force comparison exceeds 10^8 — and it runs on the UI thread every time the list
/// is opened and before each step of the Undo is submitted, so stalling here freezes the screen.
struct KeySet(Vec<String>);

impl KeySet {
    fn new(paths: Vec<&Path>) -> Self {
        let mut keys: Vec<String> = paths.into_iter().map(path_key).collect();
        keys.sort_unstable();
        keys.dedup();
        Self(keys)
    }

    fn contains(&self, key: &str) -> bool {
        self.0.binary_search_by(|k| k.as_str().cmp(key)).is_ok()
    }

    /// Whether it contains `key` itself or anything under it. A descendant is a key that starts
    /// with `key\`, and in sorted order they lie in a contiguous range at or after `key\` (other
    /// names such as `key ` can sit between `key` and `key\…`, so the lookup starts from the
    /// position of `key\`, not from the position of `key`).
    fn has_self_or_descendant(&self, key: &str) -> bool {
        if self.contains(key) {
            return true;
        }
        let prefix = format!("{key}\\");
        let at = self.0.partition_point(|k| k.as_str() < prefix.as_str());
        self.0.get(at).is_some_and(|k| k.starts_with(&prefix))
    }

    /// Whether it contains an ancestor of `key` (a prefix up to a separator).
    fn has_ancestor(&self, key: &str) -> bool {
        key.match_indices('\\')
            .map(|(at, _)| &key[..at])
            .filter(|prefix| !prefix.is_empty())
            .any(|prefix| self.contains(prefix))
    }

    /// Whether the two sets have a pair that is the same item or an ancestor / descendant. It
    /// iterates the smaller one and looks up in the larger one.
    fn overlaps(&self, other: &KeySet) -> bool {
        let (small, big) = if self.0.len() <= other.0.len() {
            (self, other)
        } else {
            (other, self)
        };
        small
            .0
            .iter()
            .any(|k| big.has_self_or_descendant(k) || big.has_ancestor(k))
    }
}

/// The blockers of each step (#1463). Returns, in oldest-first order, **the indices of the newer
/// steps** that must be undone together with `stack[i]` in order to undo it on its own (`stack`
/// is in the same oldest-first order as `undo_stack`).
///
/// A blocker is "a step whose changed paths overlap those of `stack[i]`" or "a step whose
/// changes are unknown (`Opaque`)". If `stack[i]` itself is a step whose changes are unknown,
/// the overlap cannot be determined, but it cannot be undone anyway (`is_undoable` is false), so
/// it is left empty.
///
/// **Steps that changed a non-local FS are regarded as overlapping regardless of their paths**
/// (PR#2699 review P2). Only local paths can express parent/child by prefix match; Google Drive /
/// Box have flat ID paths, so a child's path does not appear under its parent. If a local folder
/// is moved to Google Drive, a file is created inside it, and then only the move is reverted, the
/// destination and the child's path do not overlap, and the folder is carried back together with
/// the file that was created. The FS has no means of answering parent/child, so a pair that cannot
/// be determined falls to the blocking side (SFTP and others that express hierarchy by path are
/// blocked along with them, but blocking extra is better than missing something).
pub fn undo_blockers(stack: &[HistoryEntry]) -> Vec<Vec<usize>> {
    let keys: Vec<Option<(KeySet, bool)>> = stack
        .iter()
        .map(|e| {
            e.record
                .mutated_paths()
                .map(|paths| (KeySet::new(paths), e.record.touches_non_local()))
        })
        .collect();
    (0..stack.len())
        .map(|i| {
            let Some((mine, mine_remote)) = &keys[i] else {
                return Vec::new();
            };
            (i + 1..stack.len())
                .filter(|&j| {
                    keys[j].as_ref().is_none_or(|(theirs, theirs_remote)| {
                        (*mine_remote && *theirs_remote) || mine.overlaps(theirs)
                    })
                })
                .collect()
        })
        .collect()
}

/// The reason a selective Undo cannot be started (#1463).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectiveBlock {
    /// A selected step is not in the history (it was undone or discarded after the dialog was
    /// opened).
    Missing,
    /// A selected step is a record that cannot be undone.
    NotReversible { id: u64 },
    /// A step `by`, newer than the selected step `id`, changed the same item, and `by` is not
    /// selected.
    BlockedBy { id: u64, by: u64 },
}

/// Decides the order in which to undo the selected steps (`ids`) (#1463). Returns them ordered
/// from the newest step.
///
/// `Ok` only when all blockers of the selected steps are selected and all the selected steps can
/// be undone. If a blocker is a step that cannot be undone, selecting it still stops with
/// [`SelectiveBlock::NotReversible`].
pub fn plan_selective_undo(
    stack: &[HistoryEntry],
    ids: &[u64],
) -> Result<Vec<u64>, SelectiveBlock> {
    let mut indices = Vec::with_capacity(ids.len());
    for id in ids {
        let i = stack
            .iter()
            .position(|e| e.meta.id == *id)
            .ok_or(SelectiveBlock::Missing)?;
        indices.push(i);
    }
    if indices.is_empty() {
        return Err(SelectiveBlock::Missing);
    }
    let chosen: HashSet<usize> = indices.iter().copied().collect();
    for &i in &indices {
        if !stack[i].is_undoable() {
            return Err(SelectiveBlock::NotReversible {
                id: stack[i].meta.id,
            });
        }
    }
    let blockers = undo_blockers(stack);
    // Look from the oldest step — when the same selection has several stalls, what is shown to the
    // user need not be the oldest step's blocker (where it would stop if resolved from the
    // newest); a fixed single one is enough.
    let mut order: Vec<usize> = chosen.iter().copied().collect();
    order.sort_unstable();
    for &i in &order {
        if let Some(&j) = blockers[i].iter().find(|j| !chosen.contains(j)) {
            return Err(SelectiveBlock::BlockedBy {
                id: stack[i].meta.id,
                by: stack[j].meta.id,
            });
        }
    }
    Ok(order.into_iter().rev().map(|i| stack[i].meta.id).collect())
}

/// A selective Undo in progress (#1463).
///
/// It submits one step at a time and submits the next after receiving the completion
/// notification of that step (the same serialization of Undo / Redo in-flight as #561). Before
/// each step is submitted, the rest is re-checked with [`plan_selective_undo`], so if another
/// operation completes while it runs and creates a dependency, it stops at that step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectiveUndo {
    /// The steps not submitted yet (newest first).
    pub remaining: Vec<u64>,
    /// The number of selected steps (the N of "M of N" when it stops partway).
    pub total: usize,
    /// The step being submitted. `None` = the next step can be submitted.
    pub in_flight: Option<u64>,
}

impl SelectiveUndo {
    /// The number of steps already undone.
    fn done(&self) -> usize {
        self.total - self.remaining.len() - usize::from(self.in_flight.is_some())
    }
}

impl UndoController {
    /// Starts undoing the steps (`ids`) selected in the Undo history (#1463).
    ///
    /// The list is a copy from the moment the modal was opened, so **the check is redone here
    /// against the current history**. If a selected step has disappeared, a newer step overlaps,
    /// or an Undo / Redo is running, nothing is done except to tell the user — the Undo is not
    /// applied to a state different from what was seen.
    pub fn start_selective_undo(state: &mut WindowState, window: HWND, ids: Vec<u64>) {
        let undo = &state.ui.undo;
        // If an Undo / Redo is running, the history has not changed; it is waiting its turn. It is
        // reported with different wording so the reason is not mixed up (`Z` is silently ignored,
        // but this is the result of a button the user pressed).
        if undo.has_inflight_history_job() || undo.selective.is_some() {
            Self::toast_warning(state, crate::fl!("toast-undo-selective-busy"));
            return;
        }
        let Ok(order) = plan_selective_undo(&undo.undo_stack, &ids) else {
            Self::toast_warning(state, crate::fl!("toast-undo-selective-changed"));
            return;
        };
        state.ui.undo.selective = Some(SelectiveUndo {
            total: order.len(),
            remaining: order,
            in_flight: None,
        });
        Self::step_selective_undo(state, window);
    }

    /// Called at the end of a job's completion handling (#1463). If a selective Undo is running,
    /// it looks at the outcome of the step being submitted and either submits the next step or
    /// stops.
    ///
    /// It proceeds only when the step moved wholly to the Redo (`HistoryOutcome::Whole` /
    /// `Rewritten`). If the step went back to its original position (failure) or the remainder
    /// went back (partial failure), it stops — continuing would leave a step that did not revert
    /// in the middle of a history the user thought was "all reverted". If the step being
    /// submitted is still running, nothing is done (this is also called on the completion of other
    /// jobs).
    pub fn continue_selective_undo(state: &mut WindowState, window: HWND) {
        let undo = &state.ui.undo;
        let Some(run) = &undo.selective else {
            return;
        };
        if undo.has_inflight_history_job() {
            return;
        }
        let Some(id) = run.in_flight else {
            // Running with no step being submitted = the submission failed. `step` cleans that up,
            // so it does not come here.
            return;
        };
        let moved = undo.redo_stack.last().is_some_and(|e| e.meta.id == id)
            && !undo.undo_stack.iter().any(|e| e.meta.id == id);
        if !moved {
            Self::stop_selective_undo(state);
            return;
        }
        if let Some(run) = &mut state.ui.undo.selective {
            run.in_flight = None;
        }
        Self::step_selective_undo(state, window);
    }

    /// Submits the next step. Finishes if nothing remains.
    fn step_selective_undo(state: &mut WindowState, window: HWND) {
        let Some(run) = &state.ui.undo.selective else {
            return;
        };
        let Some(&id) = run.remaining.first() else {
            let count = run.total;
            state.ui.undo.selective = None;
            Self::toast_info(
                state,
                crate::fl!("toast-undo-selective-done", count = count),
            );
            return;
        };
        // Re-check the rest together. If another operation was stacked by the time the previous
        // step completed and it overlaps, stop.
        let stack = &state.ui.undo.undo_stack;
        if plan_selective_undo(stack, &run.remaining).is_err() {
            Self::stop_selective_undo(state);
            return;
        }
        let Some(index) = stack.iter().position(|e| e.meta.id == id) else {
            Self::stop_selective_undo(state);
            return;
        };
        // A step whose targets are gone is removed from the history and reported, the same as `Z`
        // (#561). It does not silently move on to an older step.
        if !targets_present(&stack[index].record, HistoryDirection::Undo) {
            state.ui.undo.undo_stack.remove(index);
            Self::toast_warning(state, crate::fl!("toast-undo-target-missing"));
            Self::stop_selective_undo(state);
            return;
        }
        let entry = state.ui.undo.undo_stack.remove(index);
        if let Some(run) = &mut state.ui.undo.selective {
            run.remaining.remove(0);
            run.in_flight = Some(id);
        }
        Self::submit_reverse(state, window, entry);
        // If the submission failed (there is no job manager), no continuation will come. Stop here
        // and report the number done (the in-flight mark is left in place, so it is not counted in
        // `done`).
        if !state.ui.undo.has_inflight_history_job() {
            Self::stop_selective_undo(state);
        }
    }

    /// Stops partway and reports how many were undone. If none was reverted, no count is given
    /// (the failure itself is conveyed by the job's error notification).
    fn stop_selective_undo(state: &mut WindowState) {
        let Some(run) = state.ui.undo.selective.take() else {
            return;
        };
        let done = run.done();
        if done > 0 {
            Self::toast_warning(
                state,
                crate::fl!(
                    "toast-undo-selective-stopped",
                    done = done,
                    total = run.total
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::undo_controller::EntryMeta;
    use crate::tests::mocks::file_system_mock::MockFileSystem;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn fs() -> Arc<dyn crate::domain::FileSystem> {
        Arc::new(MockFileSystem::new(vec![]).shell_actionable())
    }

    fn at(id: u64, record: OperationRecord) -> HistoryEntry {
        HistoryEntry {
            meta: EntryMeta {
                id,
                recorded_at: None,
            },
            ..HistoryEntry::from(record)
        }
    }

    fn rename(from: &str, to: &str) -> OperationRecord {
        OperationRecord::Rename {
            fs: fs(),
            old_path: PathBuf::from(from),
            old_name: Path::new(from)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into(),
            new_path: PathBuf::from(to),
            new_name: Path::new(to).file_name().unwrap().to_string_lossy().into(),
        }
    }

    fn mv(src: &str, dest: &str) -> OperationRecord {
        OperationRecord::Move {
            src_fs: fs(),
            dest_fs: fs(),
            dest_dir: PathBuf::from(dest).parent().unwrap().to_path_buf(),
            items: vec![(PathBuf::from(src), PathBuf::from(dest))],
            src_parent: PathBuf::from(src).parent().unwrap().to_path_buf(),
            placements: Default::default(),
            undo_placements: Default::default(),
            acl_snapshots: Vec::new(),
            verify: false,
            src_names: Default::default(),
            removed_dirs: Vec::new(),
        }
    }

    #[test]
    fn mutated_paths_overlap_by_ancestor_and_case() {
        let set = |paths: &[&str]| KeySet::new(paths.iter().map(Path::new).collect());
        let overlap = |a: &[&str], b: &[&str]| {
            let (a, b) = (set(a), set(b));
            // Independent of direction (the implementation iterates the smaller side, so both
            // directions must give the same answer).
            assert_eq!(a.overlaps(&b), b.overlaps(&a));
            a.overlaps(&b)
        };
        assert!(overlap(&[r"C:\A\b.txt"], &[r"c:\a\B.TXT"]));
        assert!(overlap(&[r"C:\A"], &[r"c:\a\b\c.txt"]));
        assert!(overlap(&[r"C:\A\b\c.txt"], &[r"C:\a\"]));
        assert!(overlap(&[r"C:/A/b"], &[r"c:\a\b\c"]));
        // A name that merely shares a prefix is not a descendant. The lookup works even with
        // `a\b c`, which sorts between `a\b` and `a\b\…`.
        assert!(!overlap(&[r"C:\A\b"], &[r"C:\A\bc"]));
        assert!(overlap(&[r"C:\A\b"], &[r"C:\A\b c", r"C:\A\b\d"]));
        assert!(!overlap(&[r"C:\A\b.txt"], &[r"C:\A\c.txt"]));
        // Sets of different sizes (the side that looks up in the larger one).
        let many: Vec<String> = (0..1000).map(|i| format!(r"C:\big\f{i}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(overlap(&[r"C:\big"], &many));
        assert!(overlap(&[r"C:\big\f999\x"], &many));
        assert!(!overlap(&[r"C:\other"], &many));
    }

    #[test]
    fn blockers_include_newer_overlap_and_opaque() {
        // 0: a→b, 1: an unrelated rename, 2: a move of b (blocks 0), 3: Opaque (blocks 0–2),
        // 4: unrelated.
        let stack = vec![
            at(1, rename(r"C:\w\a", r"C:\w\b")),
            at(2, rename(r"C:\w\x", r"C:\w\y")),
            at(3, mv(r"C:\w\b", r"C:\w\sub\b")),
            at(4, OperationRecord::Opaque { op_type: 0 }),
            at(5, rename(r"C:\w\p", r"C:\w\q")),
        ];
        let blockers = undo_blockers(&stack);
        assert_eq!(blockers[0], vec![2, 3]);
        assert_eq!(blockers[1], vec![3]);
        assert_eq!(blockers[2], vec![3]);
        assert!(blockers[3].is_empty(), "Opaque itself is not judged");
        assert!(blockers[4].is_empty());
    }

    /// On an ID-based FS a child's path does not appear under its parent, so steps that changed a
    /// non-local FS block each other even if their paths do not overlap (PR#2699 review P2).
    /// Local steps are not dragged in.
    #[test]
    fn blockers_treat_non_local_steps_as_overlapping() {
        let cloud: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        // 0: moves a local folder to the cloud (the destination is an ID path).
        let move_to_cloud = OperationRecord::Move {
            src_fs: fs(),
            dest_fs: cloud.clone(),
            dest_dir: PathBuf::from("gdrive://root"),
            items: vec![(PathBuf::from(r"C:\w\dir"), PathBuf::from("gdrive://idA"))],
            src_parent: PathBuf::from(r"C:\w"),
            placements: Default::default(),
            undo_placements: Default::default(),
            acl_snapshots: Vec::new(),
            verify: false,
            src_names: Default::default(),
            removed_dirs: Vec::new(),
        };
        // 1: an unrelated local rename. 2: creates a file inside the moved folder (the child has a
        // different ID).
        let create_in_cloud = OperationRecord::Create {
            fs: cloud,
            created: PathBuf::from("gdrive://idB"),
            name: "new.txt".into(),
            kind: super::super::CreateKind::File {
                parent: PathBuf::from("gdrive://idA"),
            },
        };
        let stack = vec![
            at(1, move_to_cloud),
            at(2, rename(r"C:\w\x", r"C:\w\y")),
            at(3, create_in_cloud),
        ];
        let blockers = undo_blockers(&stack);
        assert_eq!(
            blockers[0],
            vec![2],
            "the creation in the cloud blocks the move"
        );
        assert!(
            blockers[1].is_empty(),
            "a local step is not blocked by a cloud step"
        );
    }

    #[test]
    fn plan_requires_blockers_selected_and_orders_newest_first() {
        let stack = vec![
            at(1, rename(r"C:\w\a", r"C:\w\b")),
            at(2, rename(r"C:\w\x", r"C:\w\y")),
            at(3, mv(r"C:\w\b", r"C:\w\sub\b")),
        ];
        // An unrelated step in the middle can be undone on its own.
        assert_eq!(plan_selective_undo(&stack, &[2]), Ok(vec![2]));
        // The older step alone, without selecting its blocker, is not allowed.
        assert_eq!(
            plan_selective_undo(&stack, &[1]),
            Err(SelectiveBlock::BlockedBy { id: 1, by: 3 })
        );
        // If the blocker is selected too, they are ordered newest first.
        assert_eq!(plan_selective_undo(&stack, &[1, 3]), Ok(vec![3, 1]));
        assert_eq!(
            plan_selective_undo(&stack, &[9]),
            Err(SelectiveBlock::Missing)
        );
        assert_eq!(
            plan_selective_undo(&stack, &[]),
            Err(SelectiveBlock::Missing)
        );
    }

    #[test]
    fn plan_rejects_opaque_blocker_even_when_selected() {
        let stack = vec![
            at(1, rename(r"C:\w\a", r"C:\w\b")),
            at(2, OperationRecord::Opaque { op_type: 0 }),
        ];
        assert_eq!(
            plan_selective_undo(&stack, &[1]),
            Err(SelectiveBlock::BlockedBy { id: 1, by: 2 })
        );
        assert_eq!(
            plan_selective_undo(&stack, &[1, 2]),
            Err(SelectiveBlock::NotReversible { id: 2 })
        );
    }

    #[test]
    fn op_type_maps_every_record_kind() {
        // `get_operation_name` must return a kind that does not fall back to "Operation (n)".
        // Exhaustiveness is guaranteed at compile time by the `match` in `op_type`. Here we only
        // check that representative records return a known value.
        assert_eq!(rename(r"C:\a", r"C:\b").op_type(), file_op::RENAME);
        assert_eq!(mv(r"C:\a", r"C:\d\a").op_type(), file_op::MOVE_ITEMS);
        assert_eq!(OperationRecord::Opaque { op_type: 7 }.op_type(), 7);
    }

    // ─── Execution (`start_selective_undo` / `continue_selective_undo`) ─────────────

    use super::super::tests::{make_window_state, rename_info};
    use crate::application::job_manager::{JobId, JobManager};

    /// A state with 3 steps stacked (`a→b`, `x→y`, `p→q`; independent of each other).
    /// `targets_present` checks that the renamed names exist, so the FS holds them.
    fn three_renames() -> (
        WindowState,
        crate::tests::temp_files::TempConfig,
        Arc<MockFileSystem>,
    ) {
        three_renames_over(vec![r"C:\d\b", r"C:\d\y", r"C:\d\q", r"C:\d\c"])
    }

    /// A form of [`three_renames`] that specifies the paths placed in the FS (to make a step
    /// whose targets vanished externally).
    fn three_renames_over(
        existing: Vec<&str>,
    ) -> (
        WindowState,
        crate::tests::temp_files::TempConfig,
        Arc<MockFileSystem>,
    ) {
        let (mut state, cfg) = make_window_state();
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let local = Arc::new(MockFileSystem::new(existing).shell_actionable());
        for (from, to) in [
            (r"C:\d\a", r"C:\d\b"),
            (r"C:\d\x", r"C:\d\y"),
            (r"C:\d\p", r"C:\d\q"),
        ] {
            let record = OperationRecord::Rename {
                fs: local.clone(),
                old_path: PathBuf::from(from),
                old_name: Path::new(from)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into(),
                new_path: PathBuf::from(to),
                new_name: Path::new(to).file_name().unwrap().to_string_lossy().into(),
            };
            state.ui.undo.push_undo(record.into());
        }
        (state, cfg, local)
    }

    fn window() -> HWND {
        HWND(std::ptr::null_mut())
    }

    fn ids(stack: &[HistoryEntry]) -> Vec<u64> {
        stack.iter().map(|e| e.meta.id).collect()
    }

    /// The JobId of the Undo being submitted, and the id of the step it carries.
    fn in_flight(state: &WindowState) -> (JobId, u64) {
        let pending: Vec<_> = state
            .ui
            .undo
            .pending
            .iter()
            .filter_map(|(job, ctx)| match ctx {
                super::super::JobHistoryContext::Undo(e) => Some((*job, e.meta.id)),
                _ => None,
            })
            .collect();
        assert_eq!(pending.len(), 1, "the Undo is submitted one step at a time");
        pending[0]
    }

    /// Completes the step being submitted and calls the continuation, as the end of the
    /// completion handling does.
    fn finish(state: &mut WindowState, success: bool, from: &str, to: &str) {
        let (job, _) = in_flight(state);
        UndoController::handle_completion(
            state,
            job,
            file_op::RENAME,
            success,
            success.then(|| rename_info(from, to)),
        );
        UndoController::continue_selective_undo(state, window());
    }

    #[test]
    fn selective_undo_removes_middle_and_pushes_redo() {
        let (mut state, _cfg, _fs) = three_renames();
        UndoController::start_selective_undo(&mut state, window(), vec![2]);
        assert_eq!(in_flight(&state).1, 2);
        assert_eq!(
            ids(&state.ui.undo.undo_stack),
            vec![1, 3],
            "only the step in the middle is pulled out"
        );

        finish(&mut state, true, r"C:\d\y", r"C:\d\x");

        assert_eq!(ids(&state.ui.undo.undo_stack), vec![1, 3]);
        assert_eq!(ids(&state.ui.undo.redo_stack), vec![2]);
        assert!(
            state.ui.undo.selective.is_none(),
            "it ends once everything is done"
        );
        assert!(state.ui.undo.pending.is_empty());
    }

    #[test]
    fn selective_undo_runs_selected_steps_newest_first() {
        let (mut state, _cfg, _fs) = three_renames();
        UndoController::start_selective_undo(&mut state, window(), vec![1, 3]);
        assert_eq!(in_flight(&state).1, 3, "from the newest step");

        finish(&mut state, true, r"C:\d\q", r"C:\d\p");
        assert_eq!(
            in_flight(&state).1,
            1,
            "on completion the next step is submitted"
        );

        finish(&mut state, true, r"C:\d\b", r"C:\d\a");
        assert_eq!(ids(&state.ui.undo.undo_stack), vec![2]);
        assert_eq!(ids(&state.ui.undo.redo_stack), vec![3, 1]);
        assert!(state.ui.undo.selective.is_none());
    }

    /// If a step fails, the next is not submitted. The failed step goes back to its original
    /// position.
    #[test]
    fn selective_batch_stops_on_failed_step() {
        let (mut state, _cfg, _fs) = three_renames();
        UndoController::start_selective_undo(&mut state, window(), vec![3, 1]);

        finish(&mut state, false, "", "");

        assert!(state.ui.undo.selective.is_none());
        assert!(
            state.ui.undo.pending.is_empty(),
            "does not move on to an older step"
        );
        assert_eq!(ids(&state.ui.undo.undo_stack), vec![1, 2, 3]);
        assert!(state.ui.undo.redo_stack.is_empty());
    }

    /// If another operation completes during the run and changes the same item as a remaining
    /// step, it stops there.
    #[test]
    fn selective_batch_stops_when_new_blocker_lands() {
        let (mut state, _cfg, fs) = three_renames();
        UndoController::start_selective_undo(&mut state, window(), vec![3, 1]);
        // During the first step, a forward operation completes that renames the `b` created by
        // step 1 to `c`.
        state.ui.undo.push_undo(
            OperationRecord::Rename {
                fs: fs.clone(),
                old_path: PathBuf::from(r"C:\d\b"),
                old_name: "b".into(),
                new_path: PathBuf::from(r"C:\d\c"),
                new_name: "c".into(),
            }
            .into(),
        );

        finish(&mut state, true, r"C:\d\q", r"C:\d\p");

        assert!(state.ui.undo.selective.is_none());
        assert!(
            state.ui.undo.pending.is_empty(),
            "an overlapping step is not submitted"
        );
        assert_eq!(ids(&state.ui.undo.undo_stack), vec![1, 2, 4]);
        assert_eq!(ids(&state.ui.undo.redo_stack), vec![3]);
    }

    /// A step whose targets are gone is removed from the history — **only that step** — and it
    /// stops, the same as `Z`. It does not silently move on to an older step.
    #[test]
    fn selective_batch_drops_only_the_missing_step_and_stops() {
        // The state where the renamed `y` of step 2 (x→y) vanished externally.
        let (mut state, _cfg, _fs) = three_renames_over(vec![r"C:\d\b", r"C:\d\q"]);
        UndoController::start_selective_undo(&mut state, window(), vec![3, 2, 1]);
        assert_eq!(in_flight(&state).1, 3);

        finish(&mut state, true, r"C:\d\q", r"C:\d\p");

        assert!(state.ui.undo.selective.is_none());
        assert!(
            state.ui.undo.pending.is_empty(),
            "does not move on to step 1"
        );
        assert_eq!(
            ids(&state.ui.undo.undo_stack),
            vec![1],
            "only step 2 is removed"
        );
        assert_eq!(ids(&state.ui.undo.redo_stack), vec![3]);
    }

    /// While an Undo / Redo is running, nothing is submitted (serialization of the steps, #561).
    #[test]
    fn start_does_nothing_while_a_history_job_runs() {
        let (mut state, _cfg, _fs) = three_renames();
        UndoController::perform_undo(&mut state, window());
        let (_, running) = in_flight(&state);
        assert_eq!(running, 3);

        UndoController::start_selective_undo(&mut state, window(), vec![1]);

        assert!(state.ui.undo.selective.is_none());
        assert_eq!(in_flight(&state).1, 3, "only the running Undo remains");
        assert_eq!(ids(&state.ui.undo.undo_stack), vec![1, 2]);
    }

    /// If a step vanished while the dialog was open, nothing is submitted.
    #[test]
    fn start_rejects_vanished_id() {
        let (mut state, _cfg, _fs) = three_renames();
        UndoController::start_selective_undo(&mut state, window(), vec![2, 99]);
        assert!(state.ui.undo.pending.is_empty());
        assert!(state.ui.undo.selective.is_none());
        assert_eq!(ids(&state.ui.undo.undo_stack), vec![1, 2, 3]);
    }
}
