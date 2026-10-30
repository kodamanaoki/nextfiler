//! Drop eligibility judgment.
//!
//! Provides pure judgment logic for "may a transfer be submitted to the destination", reusable for
//! both drag & drop (#585) and copy/move via menus. It is independent of Win32 and unit-testable.
//! The actual job submission and UI reflection are done by the caller.

use super::file_system::{FileSystem, TransferSource, is_same_store, physical_path_contains};
use super::fs_boundary_path::join_child;
use std::path::{Path, PathBuf};

/// The judgment result of whether a copy/move may be submitted to the destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropEligibility {
    /// It may be submitted.
    Eligible,
    /// Because the FS is the same and the parents of all sources match the destination, effectively
    /// nothing happens (a no-op).
    Redundant,
    /// The destination FS is not writable (read-only, such as an archive).
    DestReadOnly,
    /// Although it is a move, the source FS is not writable (an archive, etc.), so the source cannot
    /// be deleted.
    SrcReadOnly,
    /// In a move, the destination is itself or one of its own descendant folders.
    IntoSelfOrChild,
}

/// `true` if all sources are on the same FS as the destination (#1644).
///
/// The selection of a synthetic list (`pinned://`) may mix FSes, so a single representative cannot
/// answer. It is the premise of the "move if on the same volume" default (`default_is_move`) and of
/// the redundancy judgment, and **if even one different FS is mixed in, it is false** — if a mix
/// were lumped together and regarded as "the same FS", the self/descendant judgment would be made on
/// the path containment alone for items of a different FS.
///
/// An empty selection is true (there is no target of judgment, so "nothing is mixed"). The caller
/// rejects an empty one first.
///
/// **A different instance of the same physical archive is also the same** (#1477). The archive FS is
/// a separate instance per pane, so with an instance comparison alone the self-transfer guard would
/// not work when the same archive is opened in both panes ([`is_same_store`]).
pub fn all_same_filesystem(sources: &[TransferSource], dest_fs: &dyn FileSystem) -> bool {
    sources
        .iter()
        .all(|s| is_same_store(s.fs.as_ref(), dest_fs))
}

/// `true` if all sources are on the same FS as the destination and the parent directories of all
/// sources match the **effective destination** (submitting would be pointless).
///
/// It is exactly equivalent to the early-exit guard before `submit_transfer`.
///
/// **What it looks at is the effective destination, not `target_dir`** ([`effective_dest`], #1645).
/// With hierarchy-preserving copy, an item goes into `target_dir/rel_dir`, so comparing with
/// `target_dir` goes wrong in two directions —
///
/// - If `rel_dir` is ignored, an operation that **carries to a different place**, `dest/rel/name`,
///   is judged a no-op and silently discarded (the early return shows no message).
/// - Conversely, if "whenever there is a `rel_dir` it is never a no-op", the self-transfer **when
///   the search origin itself is chosen as the destination** slips through. If the search result
///   `C:\src\a\x.txt` of `C:\src` (`rel_dir = ["a"]`) is reproduced hierarchically into `C:\src`,
///   the effective destination is `C:\src\a` = the original parent, and the self-transfer
///   (duplication, overwrite confirmation, failure) that this guard prevents in normal transfers
///   recurs only with hierarchy-preserving copy.
///
/// If `rel_dir` is empty, the effective destination is `target_dir` itself, so the judgment stays
/// equivalent to the conventional one.
///
/// **An item whose name is folded (flatten copy / flatten move, #1479) is also not a
/// no-op.** The effective destination remains `target_dir`, but the name it is placed under
/// differs — flatten-copying the search result `C:\src\a\x.txt` into `C:\src\a` makes
/// `C:\src\a\src_a_x.txt` (for a move it becomes a rename in the same place). A judgment that looks
/// only at `rel_dir` reads this as a no-op and **silently discards it** (the early return shows no
/// message). The same shape as the first error above occurs on the name side instead of the
/// subfolder.
///
/// The effective destination is a **composition of paths**, so it has no meaning for ID-based FSes
/// (`gdrive://{id}`) — but that is the same for the conventional judgment that looks at
/// `s.path.parent()`, and together with requiring [`all_same_filesystem`] first, it does not fall
/// to the dangerous side (misjudging as a no-op and discarding).
///
/// **An item that descends into its contents (#1984) is never redundant.** A flatten copy /
/// flatten move that takes the parent of a marked folder as the destination as it is an
/// operation that lifts the files under it up one level, and yet when looked at only as "the
/// source's parent == the destination" it looks redundant and silently nothing happens. The folder
/// itself does not move, so `renames_on_arrival` does not catch it either. **A lift (#1439) is the
/// same** — the source's parent is the destination itself, but it is a meaningful operation that
/// carries the direct children to the parent.
pub fn is_redundant_transfer(
    sources: &[TransferSource],
    target_dir: &Path,
    dest_fs: &dyn FileSystem,
) -> bool {
    all_same_filesystem(sources, dest_fs)
        && sources.iter().all(|s| {
            s.descend.is_none()
                && !renames_on_arrival(s)
                && s.path.parent() == Some(effective_dest(target_dir, &s.rel_dir).as_path())
        })
}

/// Whether the item goes by a different name at the destination (#1479).
///
/// What it compares against is [`TransferSource::name`], not `path.file_name()` — in a flat-id FS
/// (`gdrive://{id}`) the end of the path is the id and does not match the name. `dest_name` was
/// also built from the same `name`, so this is the only correct counterpart.
fn renames_on_arrival(source: &TransferSource) -> bool {
    source
        .dest_name
        .as_deref()
        .is_some_and(|dest_name| dest_name != source.name)
}

/// The place the item actually goes into = the destination directory with the relative hierarchy
/// appended (#1645).
///
/// The way of appending is [`join_child`], the same as `ensure_dest_subdir` on the job side. For an
/// empty `rel_dir` it returns `target_dir` as is.
fn effective_dest(target_dir: &Path, rel_dir: &[String]) -> PathBuf {
    rel_dir
        .iter()
        .fold(target_dir.to_path_buf(), |dir, segment| {
            join_child(&dir, segment)
        })
}

/// Judges drop eligibility. `sources` are the transfer targets (each item has its source FS), and
/// `target_dir` is the destination directory.
///
/// The judgment order is "read-only destination → move from a read-only source → redundant (no-op)
/// → move into itself/a descendant → eligible".
///
/// The rules when the sources span multiple FSes (synthetic list, #1644):
///
/// - `SrcReadOnly` is returned if **even one** is not writable. A move involves deleting the
///   source, so if even one item that cannot be deleted is mixed in, the selection as a whole does
///   not hold.
/// - Self/descendant (`IntoSelfOrChild`) is checked **only for items on the same FS as the
///   destination**. The containment relation between a path of a different FS and the destination
///   path has no meaning (`gdrive://abc` and `C:\work`), and checking it would reject an unrelated
///   transfer by an accidental prefix match.
pub fn evaluate_drop(
    is_move: bool,
    sources: &[TransferSource],
    target_dir: &Path,
    dest_fs: &dyn FileSystem,
) -> DropEligibility {
    // If the destination is not writable (an archive, etc.), it cannot be submitted.
    if dest_fs.as_writable().is_none() {
        return DropEligibility::DestReadOnly;
    }

    // A move deletes the source after the copy. If the source FS is not writable (an archive,
    // etc.), it cannot delete and gives an I/O error, so a move is prohibited (a copy is allowed).
    if is_move && sources.iter().any(|s| s.fs.as_writable().is_none()) {
        return DropEligibility::SrcReadOnly;
    }

    if is_redundant_transfer(sources, target_dir, dest_fs) {
        return DropEligibility::Redundant;
    }

    // If a move puts the archive file itself (or a folder containing it) into that archive, then
    // after writing the archive as an entry the source (= the physical archive) is deleted, and the
    // archive is lost along with it (#1477). The source and the destination are on different FSes
    // (local and archive), so the same-FS-premised judgment below does not catch it. A copy only
    // leaves an old copy inside the archive and no data is lost, so it is allowed.
    if is_move
        && let Some(archive) = dest_fs.backing_file()
        && sources
            .iter()
            .any(|s| physical_path_contains(&s.path, archive))
    {
        return DropEligibility::IntoSelfOrChild;
    }

    // A move cannot take itself/a descendant folder as the destination. This can be judged only by
    // path containment, so it is evaluated only for items on the same FS as the destination
    // (`starts_with` also covers the case destination = the source itself).
    //
    // **An item with a narrowing under it (include mask #2229 / exclude patterns #1406) gets the
    // same restriction even for a copy** (the judgment is shared by [`masked_into_self`]). A copy
    // without narrowing carries "the folder itself", so the shell/FS side rejects "the destination
    // is a subfolder of the source" (it would create descendants endlessly). A narrowed one breaks
    // the folder apart into files and carries them without creating the folder, so that protection
    // does not work and it silently creates `A\A\…` — allowing only the narrowed transfer to itself
    // as a special case would be a broken shape, so an item with `subtree` is aligned to be treated
    // the same as `is_move`.
    if sources.iter().any(|s| {
        is_same_store(s.fs.as_ref(), dest_fs)
            && target_dir.starts_with(&s.path)
            && (is_move || s.subtree.is_some())
    }) {
        return DropEligibility::IntoSelfOrChild;
    }

    DropEligibility::Eligible
}

/// Whether, among the items with a narrowing under them (include mask #2229 / exclude patterns
/// #1406), there is one whose destination is itself or one of its own descendant folders. A
/// judgment for refusing before the transfer is submitted (before the confirmation) — it shares the
/// same rule as the self/descendant judgment of [`evaluate_drop`].
pub fn masked_into_self(
    sources: &[TransferSource],
    target_dir: &Path,
    dest_fs: &dyn FileSystem,
) -> bool {
    sources.iter().any(|s| {
        s.subtree.is_some()
            && is_same_store(s.fs.as_ref(), dest_fs)
            && target_dir.starts_with(&s.path)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::{RelativeLocation, is_same_filesystem};
    use crate::tests::mocks::{MockBackedFs, MockDelegatingFs, MockFileSystem, MockReadOnlyFs};
    use std::path::PathBuf;
    use std::sync::Arc;

    fn mock_fs() -> Arc<dyn FileSystem> {
        Arc::new(MockFileSystem::new(vec![]))
    }

    fn read_only_fs() -> Arc<dyn FileSystem> {
        Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])))
    }

    /// The location the listing carried (the separator of a local search is `\`).
    fn rel(joined: &str) -> RelativeLocation {
        RelativeLocation::from_joined(joined, '\\').expect("a non-empty location")
    }

    /// A source sequence in which all items are on the same FS.
    fn srcs(paths: &[&str], fs: &Arc<dyn FileSystem>) -> Vec<TransferSource> {
        TransferSource::all_from(paths.iter().map(PathBuf::from).collect(), Vec::new(), fs)
    }

    /// A mixed source sequence listing `(path, the FS of that item)` (synthetic list, #1644).
    fn mixed(items: &[(&str, &Arc<dyn FileSystem>)]) -> Vec<TransferSource> {
        items
            .iter()
            .map(|(path, fs)| TransferSource {
                dest_name: None,
                path: PathBuf::from(path),
                name: String::new(),
                fs: (*fs).clone(),
                rel_dir: Vec::new(),
                descend: None,
                subtree: None,
            })
            .collect()
    }

    fn backed_fs(archive: &str) -> Arc<dyn FileSystem> {
        Arc::new(MockBackedFs::new(archive))
    }

    /// A different instance of the same physical archive is the same store for the judgment of
    /// self-transfer and redundant transfer (#1477). A different archive is different (it may be
    /// submitted as before).
    #[test]
    fn two_instances_of_the_same_archive_are_the_same_store_for_redundancy() {
        let left = backed_fs("C:\\work\\a.zip");
        let right = backed_fs("c:/WORK/A.ZIP");
        let other = backed_fs("C:\\work\\b.zip");
        let sources = srcs(&["a.txt"], &left);

        assert!(!is_same_filesystem(left.as_ref(), right.as_ref()));
        assert!(is_redundant_transfer(
            &sources,
            Path::new(""),
            right.as_ref()
        ));
        assert_eq!(
            evaluate_drop(true, &sources, Path::new(""), right.as_ref()),
            DropEligibility::Redundant
        );
        assert!(!is_redundant_transfer(
            &sources,
            Path::new(""),
            other.as_ref()
        ));
        assert_eq!(
            evaluate_drop(true, &sources, Path::new(""), other.as_ref()),
            DropEligibility::Eligible
        );
    }

    #[test]
    fn moving_a_folder_into_its_own_child_across_archive_instances_is_refused() {
        let left = backed_fs("C:\\work\\a.zip");
        let right = backed_fs("C:\\work\\a.zip");
        let sources = srcs(&["dir"], &left);

        assert_eq!(
            evaluate_drop(true, &sources, Path::new("dir/sub"), right.as_ref()),
            DropEligibility::IntoSelfOrChild
        );
        let other = backed_fs("C:\\work\\b.zip");
        assert_eq!(
            evaluate_drop(true, &sources, Path::new("dir/sub"), other.as_ref()),
            DropEligibility::Eligible
        );
    }

    #[test]
    fn moving_an_archive_or_its_ancestor_into_that_archive_is_refused() {
        let archive = backed_fs("C:\\work\\a.zip");
        let local = mock_fs();
        for src in ["C:\\work\\a.zip", "C:\\work", "c:\\WORK\\A.ZIP"] {
            assert_eq!(
                evaluate_drop(true, &srcs(&[src], &local), Path::new(""), archive.as_ref()),
                DropEligibility::IntoSelfOrChild,
                "{src}"
            );
            assert_eq!(
                evaluate_drop(
                    false,
                    &srcs(&[src], &local),
                    Path::new(""),
                    archive.as_ref()
                ),
                DropEligibility::Eligible,
                "copy is allowed: {src}"
            );
        }
        assert_eq!(
            evaluate_drop(
                true,
                &srcs(&["C:\\workspace"], &local),
                Path::new(""),
                archive.as_ref()
            ),
            DropEligibility::Eligible
        );
    }

    #[test]
    fn redundant_when_same_fs_and_parents_match() {
        let fs = mock_fs();
        assert!(is_redundant_transfer(
            &srcs(&["C:\\foo\\a.txt", "C:\\foo\\b.txt"], &fs),
            Path::new("C:\\foo"),
            fs.as_ref()
        ));
    }

    #[test]
    fn not_redundant_when_parent_differs() {
        let fs = mock_fs();
        assert!(!is_redundant_transfer(
            &srcs(&["C:\\foo\\a.txt"], &fs),
            Path::new("C:\\bar"),
            fs.as_ref()
        ));
    }

    #[test]
    fn not_redundant_when_cross_fs() {
        let src = mock_fs();
        let dest = mock_fs();
        assert!(!is_redundant_transfer(
            &srcs(&["C:\\foo\\a.txt"], &src),
            Path::new("C:\\foo"),
            dest.as_ref()
        ));
    }

    /// A self-transfer whose source is a search result (`search://`) is redundant (a no-op)
    /// (#1763).
    ///
    /// The source FS is the `SearchFileSystem` that the pane holds = **a wrapper that delegates
    /// capabilities to the base FS**, and what actually reads and writes is the base itself. Because
    /// identity was answered by the address of the wrapper, `all_same_filesystem` fell at the first
    /// condition, and **a transfer that chose the search origin itself as the destination did not
    /// exit early and turned into an overwrite confirmation dialog onto itself**.
    #[test]
    fn redundant_when_the_source_is_a_search_over_the_dest_fs() {
        let base = mock_fs();
        let search: Arc<dyn FileSystem> = Arc::new(MockDelegatingFs::new(base.clone()));
        let sources = srcs(&["C:\\foo\\a.txt", "C:\\foo\\b.txt"], &search);

        assert!(
            all_same_filesystem(&sources, base.as_ref()),
            "the source of a search is the same FS as the base FS"
        );
        assert!(is_redundant_transfer(
            &sources,
            Path::new("C:\\foo"),
            base.as_ref()
        ));
    }

    /// The same applies when the search origin itself is chosen as the destination with hierarchy
    /// reproduction (#1645) (#1763).
    ///
    /// The effective destination is `destination + location` = the original parent, so the place
    /// carried to is the original place itself.
    #[test]
    fn redundant_when_a_search_result_keeps_folders_back_onto_its_own_base() {
        let base = mock_fs();
        let search: Arc<dyn FileSystem> = Arc::new(MockDelegatingFs::new(base.clone()));
        let sources: Vec<TransferSource> = srcs(&["C:\\src\\a\\x.txt"], &search)
            .into_iter()
            .map(|s| s.with_rel_dir(Some(&rel("a"))))
            .collect();

        assert!(is_redundant_transfer(
            &sources,
            Path::new("C:\\src"),
            base.as_ref()
        ));
    }

    /// What is peeled off is only the delegation layer, and **if the base differs it remains a
    /// different FS** (#1763).
    ///
    /// A search based at the Recycle Bin (#1586) is a case of this — the item path looks like a
    /// local physical path, `C:\$Recycle.Bin\…`, but the base is `ShellFileSystem`. If this is
    /// loosened, an unrelated transfer would be misjudged as a no-op and silently discarded on a
    /// path prefix match alone.
    #[test]
    fn not_redundant_when_the_search_base_is_a_different_fs() {
        let other_base = mock_fs();
        let dest = mock_fs();
        let search: Arc<dyn FileSystem> = Arc::new(MockDelegatingFs::new(other_base));

        assert!(!is_redundant_transfer(
            &srcs(&["C:\\foo\\a.txt"], &search),
            Path::new("C:\\foo"),
            dest.as_ref()
        ));
    }

    /// Even for a move whose source is a search result, a combination that takes itself/a
    /// descendant as the destination is rejected (#1763).
    ///
    /// The judgment looks **only at items on the same FS as the destination** (the containment
    /// relation of paths on a different FS has no meaning, #1644), so unless it was judged to be the
    /// same FS this gate was passed through.
    #[test]
    fn a_search_sourced_move_into_its_own_subtree_is_rejected() {
        let base = mock_fs();
        let search: Arc<dyn FileSystem> = Arc::new(MockDelegatingFs::new(base.clone()));

        assert_eq!(
            evaluate_drop(
                true,
                &srcs(&["C:\\src\\a"], &search),
                Path::new("C:\\src\\a\\b"),
                base.as_ref()
            ),
            DropEligibility::IntoSelfOrChild
        );
        // A copy holds even into its own descendant (as before).
        assert_eq!(
            evaluate_drop(
                false,
                &srcs(&["C:\\src\\a"], &search),
                Path::new("C:\\src\\a\\b"),
                base.as_ref()
            ),
            DropEligibility::Eligible
        );
    }

    /// Redundant (a no-op) only when **all items** are on the same FS as the destination. If even one
    /// different FS is mixed in, a transfer actually happens even when the path's parent matches the
    /// destination (#1644).
    #[test]
    fn not_redundant_when_only_some_sources_share_the_dest_fs() {
        let dest = mock_fs();
        let other = mock_fs();
        let sources = mixed(&[("C:\\foo\\a.txt", &dest), ("C:\\foo\\b.txt", &other)]);
        assert!(!is_redundant_transfer(
            &sources,
            Path::new("C:\\foo"),
            dest.as_ref()
        ));
        assert!(!all_same_filesystem(&sources, dest.as_ref()));
    }

    /// An item that cuts a subfolder under the destination is not a no-op even when its parent
    /// matches the destination (#1645). It is an operation that carries to a different place,
    /// `dest/rel/name`, so judging it redundant here would make hierarchy-preserving copy
    /// **silently do nothing** (the early return shows no message).
    #[test]
    fn not_redundant_when_the_item_gets_its_own_subfolder() {
        let fs = mock_fs();
        let sources: Vec<TransferSource> = srcs(&["C:\\foo\\a.txt"], &fs)
            .into_iter()
            .map(|s| s.with_rel_dir(Some(&rel("src\\a"))))
            .collect();
        assert_eq!(sources[0].rel_dir, vec!["src", "a"]);
        assert!(!is_redundant_transfer(
            &sources,
            Path::new("C:\\foo"),
            fs.as_ref()
        ));
    }

    /// An item whose name is folded is not a no-op even when its parent matches the destination
    /// (#1479).
    ///
    /// Flatten-copying the search result `C:\foo\a.txt` into `C:\foo` makes
    /// `C:\foo\src_a_a.txt` — a judgment that looks only at `rel_dir` reads this as a no-op and
    /// **silently discards it** (the early return shows no message). It pairs with the same error
    /// on the subfolder side.
    #[test]
    fn not_redundant_when_the_item_is_renamed_on_arrival() {
        let fs = mock_fs();
        let sources: Vec<TransferSource> =
            TransferSource::all_from(vec![PathBuf::from("C:\\foo\\a.txt")], Vec::new(), &fs)
                .into_iter()
                .map(|s| s.with_flattened_name(Some(&rel("src\\a")), "a.txt", '_'))
                .collect();
        assert_eq!(sources[0].dest_name.as_deref(), Some("src_a_a.txt"));
        assert!(!is_redundant_transfer(
            &sources,
            Path::new("C:\\foo"),
            fs.as_ref()
        ));
    }

    /// An item that descends into its contents (#1984) is not a no-op even when its parent matches
    /// the destination and its name is not folded.
    ///
    /// A flatten copy / flatten move that takes the parent of a marked folder as the
    /// destination as it is is a meaningful operation that lifts the files under it up one level —
    /// the folder itself does not move, so no `dest_name` is attached and `renames_on_arrival` does
    /// not catch it. If `descend` is overlooked, this combination would again be judged redundant on
    /// "the source's parent == the destination" alone and silently do nothing.
    #[test]
    fn a_descending_source_is_never_a_redundant_transfer() {
        let fs = mock_fs();
        let sources: Vec<TransferSource> = srcs(&["C:\\foo\\a"], &fs)
            .into_iter()
            .map(|s| {
                s.with_descend(Some(crate::domain::file_system::Descend::Flatten {
                    separator: '_',
                }))
            })
            .collect();
        assert!(!is_redundant_transfer(
            &sources,
            Path::new("C:\\foo"),
            fs.as_ref()
        ));
    }

    /// A lift (#1439) is the same — the source's parent is the destination itself, but it is a
    /// meaningful operation that carries the direct children to the parent, so it must not be
    /// judged redundant.
    #[test]
    fn a_lifting_source_is_never_a_redundant_transfer() {
        let fs = mock_fs();
        let sources: Vec<TransferSource> = srcs(&["C:\\foo\\a"], &fs)
            .into_iter()
            .map(|s| s.with_descend(Some(crate::domain::file_system::Descend::Lift)))
            .collect();
        assert!(!is_redundant_transfer(
            &sources,
            Path::new("C:\\foo"),
            fs.as_ref()
        ));
    }

    /// **If the search origin itself is chosen as the destination, hierarchy-preserving copy becomes
    /// a no-op that puts things back in the original place** (#1645 review).
    ///
    /// If the search result `C:\src\a\x.txt` of `C:\src` (`rel_dir = ["a"]`) is reproduced
    /// hierarchically into `C:\src`, the effective destination is `C:\src\a` = the original parent.
    /// An implementation that compares only with `target_dir` lets this through, and the
    /// self-transfer (duplication, overwrite confirmation, failure) that this guard prevents in
    /// normal transfers recurs only with hierarchy-preserving copy.
    #[test]
    fn redundant_when_the_subfolder_lands_back_on_the_original_parent() {
        let fs = mock_fs();
        let sources: Vec<TransferSource> = srcs(&["C:\\src\\a\\x.txt"], &fs)
            .into_iter()
            .map(|s| s.with_rel_dir(Some(&rel("a"))))
            .collect();
        assert!(is_redundant_transfer(
            &sources,
            Path::new("C:\\src"),
            fs.as_ref()
        ));
    }

    /// When items with a relative hierarchy and items without are mixed, it is a no-op **only when
    /// all of them match the effective destination**. If even one item actually moves, it is
    /// submitted.
    #[test]
    fn not_redundant_when_only_some_items_land_back_on_their_parent() {
        let fs = mock_fs();
        let mut sources: Vec<TransferSource> = srcs(&["C:\\src\\a\\x.txt"], &fs)
            .into_iter()
            .map(|s| s.with_rel_dir(Some(&rel("a"))))
            .collect();
        // An item directly under the origin goes directly under the destination, so this one
        // actually moves (its parent is `C:\src\b`).
        sources.extend(srcs(&["C:\\src\\b\\y.txt"], &fs));
        assert!(!is_redundant_transfer(
            &sources,
            Path::new("C:\\src"),
            fs.as_ref()
        ));
    }

    #[test]
    fn dest_read_only_is_rejected() {
        let src = mock_fs();
        let dest = read_only_fs();
        assert_eq!(
            evaluate_drop(
                false,
                &srcs(&["C:\\foo\\a.txt"], &src),
                Path::new("C:\\bar"),
                dest.as_ref()
            ),
            DropEligibility::DestReadOnly
        );
    }

    #[test]
    fn move_from_read_only_source_is_rejected() {
        // When the source is a read-only FS such as an archive, a move is prohibited (because the
        // source cannot be deleted).
        let src = read_only_fs();
        let dest = mock_fs();
        assert_eq!(
            evaluate_drop(
                true,
                &srcs(&["archive/sub/a.txt"], &src),
                Path::new("C:\\bar"),
                dest.as_ref()
            ),
            DropEligibility::SrcReadOnly
        );
    }

    /// In a mix, if **even one** is read-only, a move is not allowed (#1644). A move involves
    /// deleting the source, so a selection with an item that cannot be deleted does not hold as a
    /// whole. An implementation that looks at one representative (the first) passes through the
    /// moment a writable item comes first.
    #[test]
    fn move_is_rejected_when_any_source_is_read_only() {
        let writable = mock_fs();
        let read_only = read_only_fs();
        let dest = mock_fs();
        // Put the writable one first (an order that an implementation looking at one representative
        // passes through).
        let sources = mixed(&[
            ("C:\\foo\\a.txt", &writable),
            ("archive/sub/b.txt", &read_only),
        ]);
        assert_eq!(
            evaluate_drop(true, &sources, Path::new("C:\\bar"), dest.as_ref()),
            DropEligibility::SrcReadOnly
        );
        // A copy does not involve deleting the source, so the same selection is allowed.
        assert_eq!(
            evaluate_drop(false, &sources, Path::new("C:\\bar"), dest.as_ref()),
            DropEligibility::Eligible
        );
    }

    #[test]
    fn copy_from_read_only_source_is_eligible() {
        // A copy does not involve deleting the source, so it is allowed even from a read-only FS.
        let src = read_only_fs();
        let dest = mock_fs();
        assert_eq!(
            evaluate_drop(
                false,
                &srcs(&["archive/sub/a.txt"], &src),
                Path::new("C:\\bar"),
                dest.as_ref()
            ),
            DropEligibility::Eligible
        );
    }

    #[test]
    fn redundant_drop_onto_current_parent() {
        let fs = mock_fs();
        assert_eq!(
            evaluate_drop(
                false,
                &srcs(&["C:\\foo\\a.txt"], &fs),
                Path::new("C:\\foo"),
                fs.as_ref()
            ),
            DropEligibility::Redundant
        );
    }

    #[test]
    fn move_into_self_is_rejected() {
        let fs = mock_fs();
        assert_eq!(
            evaluate_drop(
                true,
                &srcs(&["C:\\foo\\sub"], &fs),
                Path::new("C:\\foo\\sub"),
                fs.as_ref()
            ),
            DropEligibility::IntoSelfOrChild
        );
    }

    #[test]
    fn move_into_child_is_rejected() {
        let fs = mock_fs();
        assert_eq!(
            evaluate_drop(
                true,
                &srcs(&["C:\\foo\\sub"], &fs),
                Path::new("C:\\foo\\sub\\deep"),
                fs.as_ref()
            ),
            DropEligibility::IntoSelfOrChild
        );
    }

    /// Self/descendant is checked **only for items on the same FS as the destination** (#1644). The
    /// containment relation of paths with an item of a different FS has no meaning, and checking it
    /// would reject a legitimate transfer by an accidental prefix match — here the item on the
    /// different FS has the spelling of an ancestor of the destination (`C:\foo\sub`), but the
    /// entity is in a different place.
    #[test]
    fn self_or_child_ignores_sources_on_another_fs() {
        let dest_fs = mock_fs();
        let other_fs = mock_fs();
        let sources = mixed(&[("C:\\foo\\sub", &other_fs), ("C:\\bar\\x.txt", &dest_fs)]);
        assert_eq!(
            evaluate_drop(
                true,
                &sources,
                Path::new("C:\\foo\\sub\\deep"),
                dest_fs.as_ref()
            ),
            DropEligibility::Eligible
        );
        // Even with the same path, if that item is on the same FS as the destination it is rejected
        // as before (control).
        let same_fs_sources = mixed(&[("C:\\foo\\sub", &dest_fs)]);
        assert_eq!(
            evaluate_drop(
                true,
                &same_fs_sources,
                Path::new("C:\\foo\\sub\\deep"),
                dest_fs.as_ref()
            ),
            DropEligibility::IntoSelfOrChild
        );
    }

    #[test]
    fn move_into_sibling_is_eligible() {
        let fs = mock_fs();
        assert_eq!(
            evaluate_drop(
                true,
                &srcs(&["C:\\foo\\sub"], &fs),
                Path::new("C:\\foo\\other"),
                fs.as_ref()
            ),
            DropEligibility::Eligible
        );
    }

    #[test]
    fn copy_into_self_is_eligible() {
        // The self/child restriction is for moves only. A copy tolerates copying into the folder.
        let fs = mock_fs();
        assert_eq!(
            evaluate_drop(
                false,
                &srcs(&["C:\\foo\\sub"], &fs),
                Path::new("C:\\foo\\sub\\deep"),
                fs.as_ref()
            ),
            DropEligibility::Eligible
        );
    }

    /// A copy with a mask (held filter, #2229), unlike `copy_into_self_is_eligible`, refuses a
    /// transfer to itself/a descendant — a copy without a mask has the shell/FS side reject "the
    /// destination is a subfolder of the source", but a masked one breaks the folder into files
    /// without creating the folder, so that protection does not work and it creates `A\A\…`.
    ///
    /// Fails when: a copy is unconditionally made `Eligible` even with a mask.
    #[test]
    fn masked_copy_into_self_is_rejected() {
        let fs = mock_fs();
        let mut sources = srcs(&["C:\\foo\\sub"], &fs);
        sources[0].subtree = Some(crate::domain::file_system::SubtreeFilter::Include(
            "*.jpg".to_string(),
        ));
        assert_eq!(
            evaluate_drop(
                false,
                &sources,
                Path::new("C:\\foo\\sub\\deep"),
                fs.as_ref()
            ),
            DropEligibility::IntoSelfOrChild
        );
    }

    /// A copy with exclude patterns (#1406) also refuses a transfer to itself/a descendant, for the
    /// same reason as the include mask — an exclusion also breaks the folder into files and carries
    /// them without creating the folder.
    ///
    /// Fails when: `SubtreeFilter::Exclude` is left out of the `s.subtree.is_some()` judgment and
    /// made unconditionally `Eligible`.
    #[test]
    fn excluded_into_self_is_refused() {
        let fs = mock_fs();
        let mut sources = srcs(&["C:\\foo\\sub"], &fs);
        sources[0].subtree = Some(crate::domain::file_system::SubtreeFilter::Exclude(
            crate::domain::exclude_patterns::ExcludePatterns::parse("*.tmp")
                .unwrap()
                .unwrap(),
        ));
        assert_eq!(
            evaluate_drop(
                false,
                &sources,
                Path::new("C:\\foo\\sub\\deep"),
                fs.as_ref()
            ),
            DropEligibility::IntoSelfOrChild
        );
        assert!(masked_into_self(
            &sources,
            Path::new("C:\\foo\\sub\\deep"),
            fs.as_ref()
        ));
    }
}
