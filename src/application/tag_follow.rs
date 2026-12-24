//! Tag following for file operations (#1319).
//!
//! The target of a tag assignment is a canonical URL (#1317), so moving the entity changes the key.
//! If it did not follow, it would become "I organized and all the tags came off", and the very
//! motivation for attaching tags would be lost.
//!
//! # Settled by the results
//!
//! Following is **built at submission and applied at completion after matching against the
//! results** ([`TagFollowPlan`]). It cannot be settled at submission because the destination's name
//! is decided on the worker side — resolving a unique name (`a (2).txt`) and partial failure both
//! happen there. Trusting the submitted list as it is would move a tag to a destination that was
//! never created (the same "settle by results" pattern as #1079 / #935 / #1427).
//!
//! # The reverse direction is not derived again
//!
//! The submission routes of Undo / Redo (`UndoController::submit_reverse` / `submit_forward`) **do
//! not pass** through the forward merge point (`submit_transfer` etc.). Writing the derivation of
//! the reverse direction once more there would recur missed cases as many times as there are
//! routes. Instead, the pair actually moved in the forward direction is carried as [`TagKeyChange`]
//! in one entry of the history (`HistoryEntry`), and Undo only applies [`TagKeyChange::revert`] —
//! applying the reverse needs no knowledge of the shape of the FS.
//!
//! # A folder moves together with what is under it
//!
//! Moving just one folder makes all the assignments under it the target. There is no need to
//! enumerate the entities; it is enough to scan the assignment table (the contents of `tags.toml` =
//! small) and pick by prefix.
//!
//! **Only flat-ID clouds (Google Drive / Box) cannot be picked by prefix** (#2531). The key is the
//! item's own ID (`gdrive://{id}`), and the key of a child is not under the parent's key. The key
//! is built per child from the landings of the descendants (`TransferUndoInfo::descendant_items`)
//! that the cross-FS transfer job recorded as it descended. When a child is recreated by a revert
//! transfer and the ID changes, it is re-pointed to the new ID with the same material
//! ([`descendant_flat_landings`]).
//!
//! **An item whose source remained is copied, moving neither the apex nor what is under it**
//! (#2543). Even for a move, an item that was converted on export (a Google Doc → `.docx`) and an
//! item that was not removed by the deletion of the source still have their entity at the source
//! (`TransferUndoInfo::retained_sources`. The key is a pair of the source FS and the boundary
//! path). If the job's "move" were made `Moved` as it is, the tag would be stripped from the entity
//! that remains and attach only to the copy at the destination. The decision is per item — an item
//! that was actually removed by the same move is moved (deciding by the job-wide
//! `move_source_retained` would leave the assignment of a removed item as a leftover of the old
//! key).
//!
//! # A transfer that expands rebuilds the source key from the placement
//!
//! Descent flattening (`Descend::Flatten`, #1984) and lift (`Descend::Lift`, #1439) expand the
//! selected items into the children under them before `group_transfer_items`, so the `src` of the
//! results (`outcome`) is not in the list at submission (`sources` of [`TagFollowPlan::Transfer`]).
//! If missed, the tags attached to a lifted child or a flattened file would remain at the old
//! location and become invisible after the move (PR#2070 review). The source key of the child is
//! built from the placement at expansion ([`DescendedPlacement::origin`] and
//! [`DescendedPlacement::top_src`]) and tied to the table at submission ([`descended_source_key`]).
//! An item whose `origin` is `None` (for example when the list carried the location, the "cannot be
//! derived" of #2033) is still out of scope here too.
//!
//! If the source is MEGA, the real names are not strung together (#2780). The segments of the key
//! are handles, and since the boundary path of a child is already a chain of handles, the segments
//! relative to the apex are strung onto the apex's key (like flat IDs, `origin` is not looked at).
//!
//! # The key of the source key is `(source FS, boundary path)` (#2073)
//!
//! If only the boundary path were the key, items could not be told apart when the cross-cutting
//! aggregate list (`tag://{id}` / `pinned://`) handles **the same path of different connection
//! destinations** (`sftp://host-a/home/a.txt` and `sftp://host-b/home/a.txt` are both
//! `/home/a.txt`) at the same time. [`TagSourceKeys`] keeps a separate table per FS, and looks up
//! by the source FS that the completion results (`TransferUndoInfo::item_src_fs` /
//! `deleted_src_fs`) carry. The identity of an FS is the same [`is_same_filesystem`] as the job's
//! grouping (the address of the `Arc`; delegating wrappers are stripped).

use crate::application::navigator::{
    flat_id_scheme, names_by_identity, natively_moved_identity_key, relanded_handle_key,
    renamed_identity_key, transferred_identity_key,
};
use crate::application::tag_manager::TagManager;
use crate::domain::file_system::{DescendedPlacement, FileSystem, is_same_filesystem};
use crate::domain::fs_boundary_path::boundary_name;
use crate::domain::tag::TagId;
use crate::domain::virtual_path::{VirtualPath, location_match_key, same_location};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// One change that one operation made to the tag assignments (#1319).
///
/// One entry of the history holds it **as a result**. Undo applies the one that was
/// [`revert`](Self::revert)ed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagKeyChange {
    /// Re-pointing (move / rename). The source's assignment disappears.
    Moved {
        from: String,
        to: String,
        tags: Vec<TagId>,
    },
    /// Copying (copy / duplicate). The source's assignment stays as it is.
    Copied { to: String, tags: Vec<TagId> },
    /// Erasure (permanent deletion / cleanup of leftovers).
    Forgotten { key: String, tags: Vec<TagId> },
}

impl TagKeyChange {
    /// The change that cancels this change.
    ///
    /// The point is that it is a **total function**, so the Undo side has no branch per kind. It
    /// remembers the pair that was moved as it is, so there is no need to derive the reverse key
    /// again.
    pub fn revert(&self) -> Self {
        match self {
            Self::Moved { from, to, tags } => Self::Moved {
                from: to.clone(),
                to: from.clone(),
                tags: tags.clone(),
            },
            Self::Copied { to, tags } => Self::Forgotten {
                key: to.clone(),
                tags: tags.clone(),
            },
            Self::Forgotten { key, tags } => Self::Copied {
                to: key.clone(),
                tags: tags.clone(),
            },
        }
    }

    /// Applies to the store. `true` if even one assignment changed (used for the caller's decision
    /// to save and redraw).
    ///
    /// A tag that disappeared from the definitions is silently skipped by
    /// [`TagManager::assign_all`]. This is the case where the tag itself was deleted between the
    /// operation and Undo, and it is correct that a deleted tag does not revive.
    pub fn apply(&self, store: &TagManager) -> bool {
        match self {
            Self::Moved { from, to, tags } => {
                let removed = store.unassign_all(from, tags);
                // Re-pointing is "remove and attach". Sometimes only the attaching side takes
                // effect (when the source's assignment had already disappeared by another route),
                // so the presence of change is judged by the OR of both.
                store.assign_all(to, tags) || removed
            }
            Self::Copied { to, tags } => store.assign_all(to, tags),
            Self::Forgotten { key, tags } => store.unassign_all(key, tags),
        }
    }
}

/// Applies a list of changes together. `true` if even one changed.
pub fn apply_all(store: &TagManager, changes: &[TagKeyChange]) -> bool {
    changes.iter().fold(false, |acc, c| c.apply(store) | acc)
}

/// Cancels a list of changes (Undo). Restores in the reverse of the order applied.
pub fn revert_all(store: &TagManager, changes: &[TagKeyChange]) -> bool {
    changes
        .iter()
        .rev()
        .fold(false, |acc, c| c.revert().apply(store) | acc)
}

/// The planned landing and the actual landing of one renamed item (#2353). It holds only the name
/// (the parent does not change).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandingRename {
    /// The name on the departure side (for Redo the name before the rename, for Undo the name after
    /// the rename).
    pub depart_name: String,
    /// The name of the planned landing.
    pub planned: String,
    /// The name of the actual landing (for local, it can become `b (2).txt` by collision
    /// avoidance).
    pub actual: String,
}

/// Fixes the re-pointing recorded by one entry of the history to the real name, **only for items
/// whose landing differed from the plan** (#2353).
///
/// The Undo / Redo of a rename only re-applies the recorded list of changes and does not look at
/// the completion results. If the revert or redo landed at `a (2).txt` by collision avoidance but
/// applied to `a.txt` as recorded, **the tag would be attached to the `a.txt` the user created in
/// between**, and would come off one's own file.
///
/// `landing_is_to` is whether the `to` side of the change is the landing. Redo applies the record
/// as it is so it is `true`, and Undo is a cancellation (returning to `from`) so it is `false`.
///
/// The apex of an item is **derived from the ancestors of the change's departure key (including
/// itself)**. There is not necessarily a change of the apex itself — a re-pointing is made only for
/// a key that has a tag, so in the normal case where the folder itself is untagged and only what is
/// under it has tags, what remains in the record is only the changes of what is under it (`…/a/x ->
/// …/b/x`) (PR#2355 review P2). Among the ancestors `Dp` of the departure key, the one whose "name
/// is `depart_name`" and for which re-pointing the departure key under the key `Lp` (`Dp` renamed
/// to the planned name) matches the landing key is the apex. An item whose apex is not found (an FS
/// where a key cannot be built from a name because it is ID-based, etc.) is not fixed.
pub fn retarget_landings(
    changes: &[TagKeyChange],
    renames: &[LandingRename],
    landing_is_to: bool,
) -> Vec<TagKeyChange> {
    let side = if landing_is_to {
        LandingSide::MovedTo
    } else {
        LandingSide::MovedFrom
    };
    let planned_tops = renamed_tops(changes, renames, side);
    // (the apex key of the planned landing, the apex key of the actual landing)
    let tops: Vec<(String, String)> = renames
        .iter()
        .filter(|r| r.planned != r.actual)
        .filter_map(|r| {
            let top = (*planned_tops.get(&(r.depart_name.clone(), r.planned.clone()))?)?;
            Some((top.to_string(), renamed_identity_key(top, &r.actual)?))
        })
        .collect();
    rebase_landing_side(changes, &tops, side)
}

/// The apex key of the planned landing for each `(departure name, planned name)` of those of `renames`
/// that landed elsewhere: from the first change that has one ([`retarget_landings`]). `None` where no
/// change does.
///
/// The changes are gone through once, not once for each item (#3497). Where the two keys of a change
/// end the same below an ancestor of each, the last names of those two ancestors are the only ones that
/// the item can have. (The names in a `shell://` location are separated otherwise, but it has no key:
/// `location_identity_key`.)
fn renamed_tops<'a>(
    changes: &'a [TagKeyChange],
    renames: &[LandingRename],
    side: LandingSide,
) -> HashMap<(String, String), Option<&'a str>> {
    let mut tops: HashMap<(String, String), Option<&str>> = renames
        .iter()
        .filter(|r| r.planned != r.actual)
        .map(|r| ((r.depart_name.clone(), r.planned.clone()), None))
        .collect();
    if tops.is_empty() {
        return tops;
    }
    for change in changes {
        let (Some(depart), Some(land)) = (side.sent_key(change), side.key(change)) else {
            continue;
        };
        for (dp, lp) in key_and_ancestors(depart)
            .zip(key_and_ancestors(land))
            .take_while(|(dp, lp)| depart[dp.len()..] == land[lp.len()..])
        {
            let names = (last_names(dp, 1).concat(), last_names(lp, 1).concat());
            if let Some(top @ None) = tops.get_mut(&names)
                && renamed_identity_key(dp, &names.0).as_deref() == Some(dp)
                && renamed_identity_key(dp, &names.1).as_deref() == Some(lp)
            {
                *top = Some(lp);
            }
        }
    }
    tops
}

/// The planned landing and the actual landing of one moved item (#2499). Both are FS boundary
/// paths. Also used for the landing of redoing a copy ([`retarget_copy_landings`]. #2514).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveLanding {
    /// The planned landing (the path on the side the record attaches to).
    pub planned: PathBuf,
    /// The actual landing (if the OS collision check's "Keep both" is chosen, it can become `a
    /// (2).txt`).
    pub actual: PathBuf,
    /// Where the item's own changes are in the list of changes (the per-item spans of the history,
    /// `HistoryEntry::tag_spans`), so that a renamed landing is looked up only among them (#3401):
    /// an untagged `a.txt` that landed under another name has no change, and the change of an
    /// `A.txt` beside it must not be taken for it. `None` when the spans are unknown (the whole list
    /// is searched), and for the landings of descendants, which are matched by ID.
    pub change_range: Option<std::ops::Range<usize>>,
}

/// Fixes the re-pointing recorded by the Undo / Redo of a move to the actual landing, **only for
/// items whose landing differed from the plan** (#2499). The move version of [`retarget_landings`].
///
/// A move changes the parent, so [`retarget_landings`], which derives the apex from the departure
/// side's name, cannot be used. The apex is identified as **the one among the ancestors of the
/// landing-side key (including itself) whose FS boundary path matches the planned landing** (a
/// physical path folds case) — searching by name alone would mix up nested same names (`a\a\f.txt`)
/// or ancestors of the same name. Even if the apex itself has no change (only what is under an
/// untagged folder has tags), it is found as an ancestor of a key under it.
///
/// It fixes only when the planned and actual parents are the same (a rename by collision
/// avoidance). An item whose apex is not found is not fixed (as recorded).
///
/// An item returned to a flat-ID cloud (Google Drive / Box) is treated separately (#2508). A revert
/// transfer recreates the entity, so the ID changes, and the key (= the ID) changes too. Returning
/// to the old ID's key would not attach to the new entity and the old key would become a leftover.
/// If the landing-side key matches the ID of the planned landing, it is re-pointed to the key of
/// the ID in the results ([`relanded_flat_id_key`]). What can be fixed is only the key of the
/// recorded item itself — with flat IDs the keys under it are not under the apex. In a move that
/// expanded (descent aggregation, lift), each child is a recorded item and has its own landing, so
/// each is re-pointed individually. For what is under a folder that was not expanded, adding the
/// landings of the descendants the job recorded to `landings` with [`descendant_flat_landings`]
/// re-points each child (#2531).
///
/// The same for an item recreated in MEGA (#2764). The key is a chain of handles, so it is
/// re-pointed to the key of the new handle in the results ([`relanded_handle_key`]). Even if the
/// apex is untagged, it is found from the ancestors of a key under it. What is under it is under
/// the apex's key, but replacing the prefix would give a key that does not exist, so the landings
/// of the descendants themselves ([`descendant_flat_landings`]) are added. Since the re-pointing
/// picks the landing whose planned apex key is longest, the landings of the descendants do not lose
/// to the apex's prefix replacement.
pub fn retarget_move_landings(
    changes: &[TagKeyChange],
    landings: &[MoveLanding],
    landing_is_to: bool,
) -> Vec<TagKeyChange> {
    let side = if landing_is_to {
        LandingSide::MovedTo
    } else {
        LandingSide::MovedFrom
    };
    rebase_landing_side(changes, &landing_tops(changes, landings, side), side)
}

/// Re-points the restore destination of a change that dropped a folder removed by the cleanup of a
/// move (#2029) (`Forgotten`) to the folder that the revert transfer of Undo recreated (#2784).
/// `landings` is, for each removed folder, `(the boundary path before removal, the recreated
/// boundary path)`.
///
/// For flat IDs (Box etc.) and MEGA, recreating changes the ID / handle, so applying the
/// cancellation (`Copied`) to the old key as recorded would leave the recreated folder untagged and
/// revive the old key as a leftover (PR#2793 review P2). For path types the path is the same even
/// when recreated, so it matches no landing and does not change. Anything other than `Forgotten` is
/// not touched.
///
/// The folders are looked up by their path before removal (#3497). No two have the same one: a folder is
/// removed once.
pub fn retarget_removed_folders(
    changes: &[TagKeyChange],
    landings: &[MoveLanding],
) -> Vec<TagKeyChange> {
    let mut by_planned: HashMap<&Path, usize> = HashMap::new();
    for (n, l) in landings.iter().enumerate() {
        by_planned.entry(l.planned.as_path()).or_insert(n);
    }
    let relanded = |key: &str| {
        let old = VirtualPath::from_string(key);
        let at = old.fs_boundary_path();
        // The recorded path of a flat ID is the bare ID or has the scheme before it.
        let with_scheme = flat_id_scheme(&old)
            .map(|scheme| PathBuf::from(format!("{scheme}{}", at.to_string_lossy())));
        [Some(at), with_scheme]
            .into_iter()
            .flatten()
            .filter_map(|at| by_planned.get(at.as_path()).copied())
            .filter_map(|n| {
                let l = &landings[n];
                let new = relanded_flat_id_key(key, &l.planned, &l.actual)
                    .or_else(|| relanded_handle_key(key, &l.planned, &l.actual))?;
                Some((n, new))
            })
            .min()
            .map(|(_, new)| new)
    };
    changes
        .iter()
        .map(|change| {
            let TagKeyChange::Forgotten { key, tags } = change else {
                return change.clone();
            };
            match relanded(key) {
                Some(key) => TagKeyChange::Forgotten {
                    key,
                    tags: tags.clone(),
                },
                None => change.clone(),
            }
        })
        .collect()
}

/// The landings of the **items under it** returned to a flat-ID cloud (#2531). Passed to
/// [`retarget_move_landings`] together with the landings of the recorded items.
///
/// A revert transfer recreates what is under it too, so the IDs of the children change as well. The
/// landing of a recorded item (the apex) appears in the results' `items`, but with flat IDs a child
/// is not under the apex's key and does not move with the apex's re-pointing. From the landings of
/// the descendants the job recorded as it descended (`TransferUndoInfo::descendant_items`), it
/// looks for a `Moved` whose departure-side key's boundary matches the child's source and whose
/// landing-side key is a flat ID, and makes it the landing `(old ID, new ID)`. After that, the
/// flat-ID branch of [`landing_tops`] re-points to the key of the new ID.
///
/// `exact_dirs` is `TransferUndoInfo::exact_sent_dirs`.
///
/// MEGA (#2764) is the same: recreating by revert or redo changes the handle, and even though the
/// keys under it are under the apex's key, replacing the apex's prefix gives a key that does not
/// exist. It also picks up changes whose landing-side key is MEGA, makes them landings per child,
/// and the MEGA branch of [`landing_tops`] re-points to the key of the new handle.
pub fn descendant_flat_landings<'a>(
    changes: &[TagKeyChange],
    descendants: impl IntoIterator<Item = &'a crate::application::job_manager::DescendantLanding>,
    landing_is_to: bool,
    exact_dirs: &HashSet<PathBuf>,
) -> Vec<MoveLanding> {
    let (depart, land) = if landing_is_to {
        (LandingSide::MovedFrom, LandingSide::MovedTo)
    } else {
        (LandingSide::MovedTo, LandingSide::MovedFrom)
    };
    // Make it so that changes whose landing side is a flat ID can be looked up only once by the
    // departure-side key. If the list of changes were scanned and parsed again per child, it would
    // be the number of descendants × the number of changes.
    //
    // There are two indexes. The same view as `landing_tops` matching in the two steps of
    // "`fs_boundary_path() == planned || same_location(...)`" — an exact match of the boundary path
    // first, and if none, look up by the matching key (absorbing differences in the case of a
    // physical path). The boundary path of a connection FS (`/home/Top/a.txt`) cannot restore the
    // connection destination with `boundary_url`, and the matching key alone does not match the
    // history's `sftp://host/home/Top/a.txt`.
    //
    // A change that some child matches exactly is left out of the second index (#3401): with an
    // untagged `a.txt` beside a tagged `A.txt`, the former would otherwise take the latter's change.
    // `A.txt` can also be missing altogether, so the second index does not bridge a difference in a
    // folder that tells names apart by case (`exact_dirs`).
    let mut by_boundary: HashMap<PathBuf, &String> = HashMap::new();
    for c in changes {
        if let (Some(from), Some(to)) = (depart.key(c), land.key(c))
            && (is_flat_id_key(to) || names_by_identity(&VirtualPath::from_string(to)))
        {
            by_boundary
                .entry(VirtualPath::from_string(from).fs_boundary_path())
                .or_insert(to);
        }
    }
    if by_boundary.is_empty() {
        return Vec::new();
    }
    let descendants: Vec<_> = descendants.into_iter().collect();
    let sent: HashSet<&Path> = descendants
        .iter()
        .map(|child| child.src.as_path())
        .collect();
    let mut by_match_key: HashMap<String, Vec<(PathBuf, &String)>> = HashMap::new();
    for c in changes {
        if let (Some(from), Some(to)) = (depart.key(c), land.key(c)) {
            let at = VirtualPath::from_string(from).fs_boundary_path();
            if by_boundary.contains_key(&at) && !sent.contains(at.as_path()) {
                by_match_key
                    .entry(location_match_key(from))
                    .or_default()
                    .push((at, to));
            }
        }
    }
    descendants
        .into_iter()
        .filter_map(|child| {
            let landed = by_boundary.get(&child.src).copied().or_else(|| {
                let exact = exact_components(&child.src, exact_dirs);
                by_match_key
                    .get(&location_match_key(&boundary_url(&child.src)))?
                    .iter()
                    .find(|(at, _)| spelled_like(at, &child.src, &exact))
                    .map(|(_, to)| *to)
            })?;
            Some(MoveLanding {
                planned: VirtualPath::from_string(landed).fs_boundary_path(),
                actual: child.dest.clone(),
                change_range: None,
            })
        })
        .collect()
}

/// Returns the landings of the **items under** a copy recreated in MEGA as pairs of the previous
/// landing and this landing (#2781). Passed to [`retarget_copy_landings`] together with the
/// landings of the recorded items.
///
/// [`descendant_flat_landings`] of a move looks up children by the `from` (departure-side key) of
/// `Moved { from, to }`, but a `Copied` of a copy has no departure-side key, and the old handle to
/// re-point from cannot be identified. So the previous landing the record kept (`previous`) and the
/// landing the job kept for this redo (`current`) are matched, under the key of the same top-level
/// item, by the child's source (`DescendantLanding::src`). Only children whose landing (`dest`)
/// differs become a pair `(previous dest, this dest)` — after that the MEGA branch of
/// [`landing_tops`] re-points the previous key to the key of this handle. Children that exist on
/// only one side and children with the same landing are not included (there is no material to fix,
/// and no need to fix).
pub fn relanded_copy_descendants(
    previous: &HashMap<PathBuf, Vec<crate::application::job_manager::DescendantLanding>>,
    current: &HashMap<PathBuf, Vec<crate::application::job_manager::DescendantLanding>>,
) -> Vec<MoveLanding> {
    let mut out = Vec::new();
    // Sort by the apex key. `rebase_landing_side` picks the landing that came first for planned
    // keys of the same length, so if left in the scan order of `HashMap` the result could change
    // from run to run.
    let mut tops: Vec<(&PathBuf, &Vec<_>)> = current.iter().collect();
    tops.sort_by(|a, b| a.0.cmp(b.0));
    for (top, now) in tops {
        let Some(before) = previous.get(top) else {
            continue;
        };
        // Make it so that lookup by the child's source happens only once (do not make it a
        // comparison of the square of the count).
        let by_src: HashMap<&Path, &PathBuf> =
            before.iter().map(|c| (c.src.as_path(), &c.dest)).collect();
        for child in now {
            if let Some(old) = by_src.get(child.src.as_path())
                && **old != child.dest
            {
                out.push(MoveLanding {
                    planned: (*old).clone(),
                    actual: child.dest.clone(),
                    change_range: None,
                });
            }
        }
    }
    out
}

/// The same as [`relanded_copy_descendants`] for an item whose pairs name only the children that
/// landed under another name (`TransferUndoInfo::renamed_below`, #3451): a child that is on one side
/// only landed under its own name on the other, below that run's top. So a child that only one of
/// the two runs renamed (the other file of the pair was gone, or came back) also gets its landing.
///
/// `tops` are `(source, previous top, current top)` of such items.
///
/// A child without a pair in the previous run is not known to have been copied then: it can be new
/// at the source. Its previous landing is taken only where a change of `changes` is spelled exactly
/// like it, or the change of another file whose name differs in case (`a.txt` for a new `A.txt`)
/// would be taken for it (PR#3456 review).
pub fn relanded_renamed_copy_descendants(
    changes: &[TagKeyChange],
    previous: &HashMap<PathBuf, Vec<crate::application::job_manager::DescendantLanding>>,
    current: &HashMap<PathBuf, Vec<crate::application::job_manager::DescendantLanding>>,
    tops: &[(&Path, &Path, &Path)],
) -> Vec<MoveLanding> {
    let recorded: HashSet<PathBuf> = changes
        .iter()
        .filter_map(|c| LandingSide::Copied.key(c))
        .map(|key| VirtualPath::from_string(key).fs_boundary_path())
        .collect();
    let none = Vec::new();
    let mut out = Vec::new();
    for (src, before_top, now_top) in tops {
        let (before, now) = (
            previous.get(*src).unwrap_or(&none),
            current.get(*src).unwrap_or(&none),
        );
        // By source, because all of thousands of children can have been renamed (#3497).
        let by_src = |pairs: &[crate::application::job_manager::DescendantLanding]| {
            let mut dests = HashMap::new();
            for c in pairs {
                dests.entry(c.src.clone()).or_insert_with(|| c.dest.clone());
            }
            dests
        };
        let (dests_before, dests_now) = (by_src(before), by_src(now));
        // Where a child landed in one run: its pair, else its own names below the top.
        let landing =
            |dests: &HashMap<PathBuf, PathBuf>,
             top: &Path,
             child: &crate::application::job_manager::DescendantLanding| {
                dests.get(&child.src).cloned().unwrap_or_else(|| {
                    names_of(&child.src, child.rel_dir.len())
                        .iter()
                        .fold(top.to_path_buf(), |at, name| at.join(name))
                })
            };
        let mut seen = HashSet::new();
        for child in before.iter().chain(now) {
            if !seen.insert(&child.src) {
                continue;
            }
            let (old, new) = (
                landing(&dests_before, before_top, child),
                landing(&dests_now, now_top, child),
            );
            let guessed = !dests_before.contains_key(&child.src);
            if old != new && (!guessed || recorded.contains(&old)) {
                out.push(MoveLanding {
                    planned: old,
                    actual: new,
                    change_range: None,
                });
            }
        }
    }
    out
}

/// Fixes the tags copied by a redo of a copy to the actual landing, **only for items whose landing
/// differed from the plan** (#2514). The copy version of [`retarget_move_landings`], with the same
/// identification of the apex and the same condition for fixing.
///
/// The landing-side keys are the copy's destination (`Copied::to`) and its cancellation
/// (`Forgotten::key`). If applied to the key as recorded, when it landed under another name (`a
/// (2).txt`) by collision avoidance, the tag would attach to the **user's file of the same name**
/// that sits at the planned destination.
pub fn retarget_copy_landings(
    changes: &[TagKeyChange],
    landings: &[MoveLanding],
) -> Vec<TagKeyChange> {
    let side = LandingSide::Copied;
    rebase_landing_side(changes, &landing_tops(changes, landings, side), side)
}

/// The changes of a duplicate whose Redo created the items at other places: `tops` are `(planned key,
/// actual key)` of those. No created item is in another one, so the longest top is the only one.
pub fn retarget_duplicates(
    changes: &[TagKeyChange],
    tops: &[(String, String)],
) -> Vec<TagKeyChange> {
    rebase_landing_side(changes, tops, LandingSide::Copied)
}

/// The changes of a copy whose Redo landed the items at `tops` and what arrived below them at `below`
/// ([`retarget_copy_landings`]), where `left` are the recorded landings of what did **not** arrive
/// this time (#3468).
///
/// Such a child has no landing now, so its key only goes along with its item: the landings below are
/// those of others. The caller moves its recorded pair in the same way, so that the two still agree in
/// the next Redo, which can bring the child.
///
/// A landing below was matched by the source of the child, so its key goes there also when the folder is
/// another one now ([`reparented_keys`]).
pub fn retarget_redone_copy(
    changes: &[TagKeyChange],
    tops: Vec<MoveLanding>,
    below: Vec<MoveLanding>,
    left: &[&Path],
) -> Vec<TagKeyChange> {
    let side = LandingSide::Copied;
    // First, because the first of two for one key counts: `landing_tops` takes a parent that differs in
    // case only for the same one and changes the last name alone.
    let mut landed = reparented_keys(changes, &below, side);
    landed.extend(landing_tops(
        changes,
        &[tops.as_slice(), &below].concat(),
        side,
    ));
    let arrived = rebase_landing_side(changes, &landed, side);
    if left.is_empty() {
        return arrived;
    }
    let with_item = retarget_copy_landings(changes, &tops);
    let keys: Vec<Option<(PathBuf, &String)>> = changes
        .iter()
        .map(|c| LandingSide::Copied.key(c))
        .map(|key| key.map(|k| (VirtualPath::from_string(k).fs_boundary_path(), k)))
        .collect();
    // As spelled first. Case is folded only for a landing that no change spells: `a~1.txt` and
    // `A~1.txt` can be two items (#3401).
    let exact: HashSet<&Path> = left.iter().copied().collect();
    let spelled: HashSet<&Path> = keys.iter().flatten().map(|(at, _)| at.as_path()).collect();
    let folded: HashSet<String> = left
        .iter()
        .filter(|at| !spelled.contains(**at))
        .map(|at| location_match_key(&boundary_url(at)))
        .collect();
    let is_left = |key: &Option<(PathBuf, &String)>| {
        key.as_ref().is_some_and(|(at, key)| {
            exact.contains(at.as_path())
                || (!folded.is_empty() && folded.contains(&location_match_key(key)))
        })
    };
    keys.iter()
        .zip(with_item.into_iter().zip(arrived))
        .map(|(key, (with_item, arrived))| if is_left(key) { with_item } else { arrived })
        .collect()
}

/// `(planned key, actual key)` of those of `landings` whose parent changed, where the keys go by names
/// (PR #3478 review): a file of an ID-based source can be in another folder when it comes back, and one
/// kept under another name can be in a folder that only one run renamed. [`landing_tops`] leaves them
/// out, because for an item of the record another parent means another place.
///
/// A parent that differs in case only counts too: the record notes the landing as it is spelled now, and
/// the next Redo looks the key up by that. Only a key spelled like the planned landing is taken. The part of it that both landings share stays as
/// it is spelled.
fn reparented_keys(
    changes: &[TagKeyChange],
    landings: &[MoveLanding],
    side: LandingSide,
) -> Vec<(String, String)> {
    let moved: Vec<&MoveLanding> = landings
        .iter()
        .filter(|l| l.planned.parent() != l.actual.parent())
        .collect();
    if moved.is_empty() {
        return Vec::new();
    }
    let keys: HashMap<PathBuf, &String> = changes
        .iter()
        .filter_map(|c| side.key(c))
        .filter(|key| !is_flat_id_key(key) && !names_by_identity(&VirtualPath::from_string(key)))
        .map(|key| (VirtualPath::from_string(key).fs_boundary_path(), key))
        .collect();
    moved
        .into_iter()
        .filter_map(|l| {
            let key = *keys.get(&l.planned)?;
            let (planned, actual) = (
                names_of(&l.planned, usize::MAX),
                names_of(&l.actual, usize::MAX),
            );
            let shared = planned
                .iter()
                .zip(&actual)
                .take_while(|(a, b)| a == b)
                .count();
            if shared == 0 {
                return None;
            }
            let (cut, _) = key
                .rmatch_indices('/')
                .nth((planned.len() - shared).checked_sub(1)?)?;
            let url = format!("{}/{}", &key[..cut], encoded(&actual[shared..]));
            Some((
                key.clone(),
                VirtualPath::from_string(&url).to_canonical_url(),
            ))
        })
        .collect()
}

/// `changes` of one copied item, only for the item itself (at `planned`) and what arrived below it:
/// the children of `previous`, the landings that the changes describe, whose source is in `arrived`
/// (#3468). For a destination where every arrival below is noted, so that a missing pair means that the
/// child did not arrive.
pub fn copies_of_noted_arrivals(
    changes: &[TagKeyChange],
    planned: &Path,
    previous: &[crate::application::job_manager::DescendantLanding],
    arrived: &[crate::application::job_manager::DescendantLanding],
) -> Vec<TagKeyChange> {
    let arrived: HashSet<&Path> = arrived.iter().map(|c| c.src.as_path()).collect();
    let places: HashSet<&Path> = previous
        .iter()
        .filter(|c| arrived.contains(c.src.as_path()))
        .map(|c| c.dest.as_path())
        .chain([planned])
        .collect();
    changes
        .iter()
        .filter(|c| {
            LandingSide::Copied.key(c).is_none_or(|key| {
                places.contains(VirtualPath::from_string(key).fs_boundary_path().as_path())
            })
        })
        .cloned()
        .collect()
}

/// One carried item whose descendants are known from pairs, for [`arrived_copies`] and
/// [`landed_moves`].
pub struct CarriedItem<'a> {
    /// The source of the item.
    pub sent: &'a Path,
    /// The landing that the changes describe.
    pub planned: &'a Path,
    /// The landing in the results.
    pub actual: &'a Path,
    /// What arrived below the item (`MergedArrival::descendants`).
    pub arrived: &'a [crate::application::job_manager::DescendantLanding],
    /// Where the changes of a copy have the children of `arrived`, by source. Only a place that the
    /// names of the source do not tell needs it (a name given by a conflict, an ID or a handle on either
    /// side). A change of a move holds its sending side, which is looked up instead.
    pub previous: &'a [crate::application::job_manager::DescendantLanding],
    /// `arrived` has only what landed under another name (`PartialArrival::paired` is false), or
    /// nothing, because the item was carried in one piece (`MergedArrival::whole`): a change that no
    /// pair stands for arrived under its own name, also if `previous` has another one for it.
    pub only_renamed: bool,
}

/// The changes of a copied item that landed on an existing one, **only for what arrived**, with the
/// keys pointed at where it did (#3429).
///
/// The folder was there before, so a file in it can be the user's own under the name that a change
/// describes: the copied one was skipped, was gone from the source, or landed as `a (2).txt`. The
/// rows that did not arrive name only the first of these, so a change is applied only when a pair
/// `(source, landing)` of the results stands for it. The pair of a folder that was carried in one
/// piece (`DescendantLanding::whole`) also stands for what is below it.
///
/// A folder that arrived only in part comes here too, also one that was not there before if its pairs
/// were noted (`PartialArrival::paired`, #3444). If only the renamed ones were, the caller leaves out
/// the changes of what did not arrive.
///
/// `exact_dirs` is `TransferUndoInfo::exact_sent_dirs`: in those folders, a change does not take the
/// pair of an item whose name differs in case.
pub fn arrived_copies(
    changes: &[TagKeyChange],
    item: &CarriedItem<'_>,
    exact_dirs: &HashSet<PathBuf>,
) -> Vec<TagKeyChange> {
    arrived_changes(changes, item, LandingSide::Copied, exact_dirs)
}

/// The body of [`arrived_copies`], also for a move (#3446). A change without a key on the landing
/// `side` (the tags of a folder that the move removed) is kept as it is.
///
/// The pair of a change of a move is found by its **sending side** ([`SentPairs`]): the names on the
/// landing side can be other ones, and whether two that differ in case are the same item is up to the
/// folder that sent them, not to the landing.
fn arrived_changes(
    changes: &[TagKeyChange],
    item: &CarriedItem<'_>,
    side: LandingSide,
    exact_dirs: &HashSet<PathBuf>,
) -> Vec<TagKeyChange> {
    let planned_url = boundary_url(item.planned);
    // The part of the key that is the item, for each change.
    let split = |key: &str| item_part(key, item.planned, &planned_url);
    let mut tops = Vec::new();
    let mut below = Vec::new();
    for change in changes {
        let Some(key) = side.key(change) else {
            tops.push(change.clone());
            continue;
        };
        match split(key) {
            Some(at) if at == key.len() => tops.push(change.clone()),
            Some(at) => below.push((change, at)),
            None => {}
        }
    }
    let landing = MoveLanding {
        planned: item.planned.to_path_buf(),
        actual: item.actual.to_path_buf(),
        change_range: None,
    };
    let mut out = rebase_landing_side(&tops, &landing_tops(&tops, &[landing], side), side);
    if below.is_empty() {
        return out;
    }

    // Looked up by the names below the item, so that the number of changes is not multiplied by that
    // of the arrived items.
    let previous: HashMap<&Path, &PathBuf> = item
        .previous
        .iter()
        .map(|c| (c.src.as_path(), &c.dest))
        .collect();
    let at_source = NamesAtSource::new(item.previous);
    let by_sent = SentPairs::new(item.arrived, exact_dirs);
    let mut by_names: HashMap<Vec<String>, &crate::application::job_manager::DescendantLanding> =
        HashMap::new();
    let mut by_folded: HashMap<String, Vec<Vec<String>>> = HashMap::new();
    // Those whose place is noted come first. A child that is not noted can have the name that another one
    // landed under (a new `a~1.txt`), and the changes there are of that other one, whether it arrived or
    // not (PR #3479 review). Only the folder that a noted one went into is there itself.
    let (noted, others): (Vec<_>, Vec<_>) = item
        .arrived
        .iter()
        .partition(|child| previous.contains_key(child.src.as_path()));
    for child in noted.into_iter().chain(others) {
        let before = previous.get(child.src.as_path());
        let place = before.map_or(child.src.as_path(), |dest| dest.as_path());
        let names = names_of(place, child.rel_dir.len());
        if before.is_none()
            && (by_names.contains_key(&names) || at_source.get(&names).is_some_and(|n| !n.joined))
        {
            continue;
        }
        by_folded
            .entry(location_match_key(&format!(
                "{planned_url}/{}",
                encoded(&names)
            )))
            .or_default()
            .push(names.clone());
        by_names.insert(names, child);
    }
    for (change, at) in below {
        let Some(key) = side.key(change) else {
            continue;
        };
        let names = last_names(key, key[at..].matches('/').count());
        // The pair of the item named `names`, whose key is `key`.
        let pair_of = |names: &[String], key: &str| {
            if let Some(child) = by_names.get(names) {
                return Some(*child);
            }
            by_folded
                .get(&location_match_key(key))?
                .iter()
                .find(|spelled| {
                    let Some(child) = by_names.get(*spelled) else {
                        return false;
                    };
                    let exact = exact_components(&child.src, exact_dirs);
                    let exact = exact.iter().skip(item.sent.components().count());
                    names
                        .iter()
                        .zip(spelled.iter())
                        .zip(exact)
                        .all(|((a, b), exact)| !exact || a == b)
                })
                .and_then(|spelled| by_names.get(spelled).copied())
        };
        // The nearest item with a pair, from the change's own place up to below the item, and how many
        // names the change is below it.
        let nearest = match side.sent_key(change) {
            Some(sent) => key_and_ancestors(sent)
                .take(names.len())
                .enumerate()
                .find_map(|(up, at)| Some((by_sent.get(at)?, up))),
            None => key_and_ancestors(key)
                .zip((1..=names.len()).rev())
                .find_map(|(key, depth)| {
                    Some((pair_of(&names[..depth], key)?, names.len() - depth))
                }),
        };
        let landed = match nearest {
            Some((child, up)) if up == 0 || child.whole => {
                let mut landed = names_of(&child.dest, child.rel_dir.len());
                landed.extend_from_slice(&names[names.len() - up..]);
                landed
            }
            _ if item.only_renamed => match at_source.get(&names) {
                Some(noted) => noted.names.clone(),
                None => names.clone(),
            },
            _ => continue,
        };
        let top = names_of(item.actual, 1);
        let same_top = last_names(&key[..at], 1) == top;
        if landed == names && same_top {
            out.push(change.clone());
            continue;
        }
        let top_key = match top.first() {
            Some(name) if !same_top => renamed_identity_key(&key[..at], name)
                // A key of handles (MEGA) has no names to rename.
                .or_else(|| relanded_handle_key(&key[..at], item.planned, item.actual)),
            _ => Some(key[..at].to_string()),
        };
        let Some(top_key) = top_key else {
            continue;
        };
        let rebuilt = landed
            .iter()
            .try_fold(VirtualPath::from_string(&top_key), |at, name| at.join(name));
        if let Some(rebuilt) = rebuilt {
            out.push(side.rebase(change, |_| rebuilt.to_canonical_url()));
        }
    }
    out
}

/// The names that the children noted by a previous copy have at the source, by those they landed under
/// (#3475), both below the item. Every child that has other names there is noted, also one in a folder
/// that landed elsewhere, so a place that is not noted has the names of the source.
///
/// Only a whole place is looked up, never a folder above it: where `Sub` and `sub` met, both are in the
/// one folder `Sub`, and what is below it can be from either.
struct NamesAtSource {
    by_place: HashMap<Vec<String>, NamedAtSource>,
}

struct NamedAtSource {
    names: Vec<String>,
    /// A folder that went into another one of the transfer, whose name differs in case only. Two files
    /// that meet do not end up like this in a record: one gets another name, or the copy that replaced
    /// one with the other cannot be undone. So it needs no look at what is in it: it can be empty.
    joined: bool,
}

impl NamesAtSource {
    fn new(previous: &[crate::application::job_manager::DescendantLanding]) -> Self {
        let by_place = previous
            .iter()
            .filter(|c| !c.rel_dir.is_empty())
            .map(|c| {
                let place = names_of(&c.dest, c.rel_dir.len());
                let names = names_of(&c.src, c.rel_dir.len());
                let joined = place.last() != names.last()
                    && place.last().map(|n| n.to_lowercase())
                        == names.last().map(|n| n.to_lowercase());
                (place, NamedAtSource { names, joined })
            })
            .collect();
        Self { by_place }
    }

    fn get(&self, place: &[String]) -> Option<&NamedAtSource> {
        self.by_place.get(place)
    }
}

/// How many bytes of `key` are the item landed at `planned`; `None` if the key is not at or below it.
fn item_part(key: &str, planned: &Path, planned_url: &str) -> Option<usize> {
    let is_item = |a: &str| {
        VirtualPath::from_string(a).fs_boundary_path() == planned || same_location(a, planned_url)
    };
    match key_and_ancestors(key).find(|a| is_item(a)) {
        Some(top) => Some(top.len()),
        // The boundary path of a flat ID has two forms (`landing_tops`), and nothing is below it.
        None => is_flat_id_key(key).then_some(key.len()),
    }
}

/// Whether the file or folder of a change of a copy arrived, by the rows of what did not
/// ([`arrival_by_rows`]).
enum Arrival {
    Arrived,
    /// The noted folder did not, but the one that it went into did.
    OnlyTheOther,
    Missing,
}

/// Looks `change` up in `rows` ([`UnarrivedRows::landed_under_each`]) by its names at the source, because the
/// rows name the items of the source (#3475).
fn arrival_by_rows(
    change: &TagKeyChange,
    planned: &Path,
    planned_url: &str,
    at_source: &NamesAtSource,
    rows: &UnarrivedRows,
) -> Arrival {
    if rows.is_empty() {
        return Arrival::Arrived;
    }
    let noted = LandingSide::Copied.key(change).and_then(|key| {
        let at = item_part(key, planned, planned_url)?;
        let place = last_names(key, key[at..].matches('/').count());
        let noted = at_source.get(&place)?;
        let own = noted
            .names
            .iter()
            .try_fold(VirtualPath::from_string(&key[..at]), |at, name| {
                at.join(name)
            })?;
        Some((noted, own.to_canonical_url()))
    });
    match noted {
        Some((noted, own)) if rows.covers(&own) => {
            if noted.joined && !rows.covers_copy(change) {
                Arrival::OnlyTheOther
            } else {
                Arrival::Missing
            }
        }
        None if rows.covers_copy(change) => Arrival::Missing,
        _ => Arrival::Arrived,
    }
}

/// The pairs of what arrived, looked up by the key of the sending side.
struct SentPairs<'a> {
    by_path: HashMap<&'a Path, &'a crate::application::job_manager::DescendantLanding>,
    by_folded: HashMap<String, Vec<&'a crate::application::job_manager::DescendantLanding>>,
    exact_dirs: &'a HashSet<PathBuf>,
}

impl<'a> SentPairs<'a> {
    fn new(
        arrived: impl IntoIterator<Item = &'a crate::application::job_manager::DescendantLanding>,
        exact_dirs: &'a HashSet<PathBuf>,
    ) -> Self {
        let mut by_path = HashMap::new();
        let mut by_folded = HashMap::<_, Vec<_>>::new();
        for child in arrived {
            #[cfg(test)]
            comparisons::count();
            by_path.insert(child.src.as_path(), child);
            by_folded
                .entry(location_match_key(&boundary_url(&child.src)))
                .or_default()
                .push(child);
        }
        Self {
            by_path,
            by_folded,
            exact_dirs,
        }
    }

    /// The pair of the item whose key is `key`: as spelled, or else with case folded, except in a folder
    /// that tells names apart by case.
    fn get(&self, key: &str) -> Option<&'a crate::application::job_manager::DescendantLanding> {
        let at = VirtualPath::from_string(key).fs_boundary_path();
        if let Some(child) = self.by_path.get(at.as_path()) {
            return Some(child);
        }
        // The path of an ID has two forms, and one is that of the key.
        [boundary_url(&at).as_str(), key]
            .iter()
            .filter_map(|url| self.by_folded.get(&location_match_key(url)))
            .flatten()
            .find(|c| spelled_like(&at, &c.src, &exact_components(&c.src, self.exact_dirs)))
            .copied()
    }
}

/// The changes of one item of a record that arrived only in part in the Undo / Redo of a move or the
/// Redo of a copy (`TransferUndoInfo::partly_arrived`, #3444), as copies of the tags of what arrived: a
/// move keeps the whole sending side then.
///
/// `changes` are those of the item, `planned` is the landing they describe, `previous` is what the
/// record of a copy noted below it, and `landing_is_to` is false for an Undo. `rows` are those that did
/// not arrive, under `planned` ([`UnarrivedRows::landed_under_each`]); none if all that arrived is
/// noted (`PartialArrival::paired`).
pub fn partly_arrived_copies(
    changes: &[TagKeyChange],
    partial: &crate::application::job_manager::PartialArrival,
    planned: &Path,
    previous: &[crate::application::job_manager::DescendantLanding],
    landing_is_to: bool,
    rows: &UnarrivedRows,
    exact_dirs: &HashSet<PathBuf>,
) -> Vec<TagKeyChange> {
    let side = if landing_is_to {
        LandingSide::MovedTo
    } else {
        LandingSide::MovedFrom
    };
    let as_copy = |change: &TagKeyChange| match change {
        TagKeyChange::Moved { tags, .. } => Some(TagKeyChange::Copied {
            to: side.key(change)?.clone(),
            tags: tags.clone(),
        }),
        TagKeyChange::Copied { .. } => Some(change.clone()),
        // A source folder that a move removed. This one removed nothing.
        TagKeyChange::Forgotten { .. } => None,
    };
    let landing = (planned, partial.dest.as_path());
    let arrived = partial.descendants.as_slice();
    if let Some(changes) = landed_by_identity(changes, landing, arrived, landing_is_to, exact_dirs)
    {
        return changes.iter().filter_map(as_copy).collect();
    }
    let at_source = NamesAtSource::new(previous);
    let planned_url = boundary_url(planned);
    // A change of a move is looked up by its sending side, so it becomes a copy only afterwards.
    let (mut moved, mut copied, mut of_the_other) = (Vec::new(), Vec::new(), Vec::new());
    for change in changes {
        let Some(copy) = as_copy(change) else {
            continue;
        };
        match arrival_by_rows(&copy, planned, &planned_url, &at_source, rows) {
            Arrival::Missing => {}
            Arrival::OnlyTheOther => of_the_other.push(copy),
            Arrival::Arrived if matches!(change, TagKeyChange::Moved { .. }) => {
                moved.push(change.clone());
            }
            Arrival::Arrived => copied.push(copy),
        }
    }
    let item = CarriedItem {
        sent: &partial.src,
        planned,
        actual: &partial.dest,
        arrived,
        previous,
        only_renamed: !partial.paired,
    };
    let mut out = arrived_changes(&moved, &item, side, exact_dirs);
    out.extend(arrived_copies(&copied, &item, exact_dirs));
    if !of_the_other.is_empty() {
        // The folder there is the other one, under its own name.
        let item = CarriedItem {
            previous: &[],
            ..item
        };
        out.extend(arrived_copies(&of_the_other, &item, exact_dirs));
    }
    out.iter().filter_map(as_copy).collect()
}

/// The changes of one item of a record that landed on an existing one in the Undo / Redo of a move,
/// **only for what arrived**, with the keys pointed at where it did (#3446): the move version of
/// [`arrived_copies`].
///
/// `merged` is what arrived below the item, `landing` is the landing that the changes describe and the
/// one in the results, and `landing_is_to` is false for an Undo.
pub fn landed_moves(
    changes: &[TagKeyChange],
    sent: &Path,
    (planned, actual): (&Path, &Path),
    merged: Option<&crate::application::job_manager::MergedArrival>,
    landing_is_to: bool,
    exact_dirs: &HashSet<PathBuf>,
) -> Vec<TagKeyChange> {
    let arrived = merged.map_or(&[][..], |m| &m.descendants);
    if let Some(changes) = landed_by_identity(
        changes,
        (planned, actual),
        arrived,
        landing_is_to,
        exact_dirs,
    ) {
        return changes;
    }
    let item = CarriedItem {
        sent,
        planned,
        actual,
        arrived,
        previous: &[],
        only_renamed: merged.is_some_and(|m| m.whole),
    };
    let side = if landing_is_to {
        LandingSide::MovedTo
    } else {
        LandingSide::MovedFrom
    };
    arrived_changes(changes, &item, side, exact_dirs)
}

/// The tops of the items of a move's record on one side, each by its path and by its location key: the
/// path of an item on a server (`/home/F`) has no URL of its own, and a key can spell a name in another
/// case.
#[derive(Default)]
struct TopPlaces<'a> {
    by_path: HashMap<&'a Path, usize>,
    by_location: HashMap<String, usize>,
}

/// One of [`TopPlaces`], as the number of the first item there.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum TopPlace {
    Path(usize),
    Location(usize),
}

impl<'a> TopPlaces<'a> {
    /// The two places of `top`, the top of the item `n`.
    fn insert(&mut self, top: &'a Path, n: usize) -> [TopPlace; 2] {
        let location = location_match_key(&boundary_url(top));
        [
            TopPlace::Path(*self.by_path.entry(top).or_insert(n)),
            TopPlace::Location(*self.by_location.entry(location).or_insert(n)),
        ]
    }

    /// The places that `key` is at.
    fn at(&self, key: &str) -> impl Iterator<Item = TopPlace> + Clone {
        let path = VirtualPath::from_string(key).fs_boundary_path();
        let by_path = self.by_path.get(path.as_path()).copied();
        let by_location = self.by_location.get(&location_match_key(key)).copied();
        by_path
            .map(TopPlace::Path)
            .into_iter()
            .chain(by_location.map(TopPlace::Location))
    }
}

/// The items of a move's record as `(sending top, planned landing top)`, looked up by both tops
/// together: a record can hold thousands of items and as many tag changes, and this runs on the UI
/// thread (#3495). Looked up by one of them, all items whose names differ only in case would be
/// candidates for each change (PR #3498 review).
#[derive(Default)]
struct ItemTops<'a> {
    sent: TopPlaces<'a>,
    planned: TopPlaces<'a>,
    /// The first item of the record with these two places.
    first: HashMap<(TopPlace, TopPlace), usize>,
}

impl<'a> ItemTops<'a> {
    fn new(items: impl IntoIterator<Item = (&'a Path, &'a Path)>) -> Self {
        let mut tops = Self::default();
        for (n, (sent, planned)) in items.into_iter().enumerate() {
            let planned = tops.planned.insert(planned, n);
            for sent in tops.sent.insert(sent, n) {
                for planned in planned {
                    tops.first.entry((sent, planned)).or_insert(n);
                }
            }
        }
        tops
    }

    /// The first item of the record that is above both keys of a change at the same depth, as the
    /// bytes of `land` that are its landing, and that depth.
    fn above(&self, sent: &str, land: &str) -> Option<(usize, usize)> {
        key_and_ancestors(sent)
            .zip(key_and_ancestors(land))
            .enumerate()
            .skip(1)
            .filter_map(|(depth, (sent, land))| {
                let mut sent = self.sent.at(sent).peekable();
                // Most folders above a change are no item, and reading a key takes the most time here.
                sent.peek()?;
                let planned = self.planned.at(land);
                let item = sent
                    .flat_map(|sent| planned.clone().map(move |planned| (sent, planned)))
                    .filter_map(|places| self.first.get(&places))
                    .min()?;
                Some((item, land.len(), depth))
            })
            .min()
            .map(|(_, land_part, depth)| (land_part, depth))
    }
}

/// Gives the changes of a move's record, for its Undo / Redo, the names below each item that the
/// transfer carries (#3451).
///
/// A transfer carries what is below an item under the names it has on the sending side. Those can
/// differ from the names on the landing side of a change: the forward move gave a child another name
/// where two of its children met (`a.txt` landed as `a~1.txt` in a new folder that ignores case), and
/// its record says `sftp/F/a.txt` ⇄ `C:\new\F\a~1.txt`. Its Undo brings `a~1.txt` back as it is, so
/// the tag goes to `sftp/F/a~1.txt`, not to an `a.txt` that is not there. Where this transfer itself
/// gave a child another name, its pair (`renamed`, `TransferUndoInfo::renamed_below`) tells it.
///
/// Built once for a completion, also where the items are asked about one by one.
pub struct CarriedNames<'a> {
    side: LandingSide,
    by_sent: SentPairs<'a>,
}

impl<'a> CarriedNames<'a> {
    pub fn new(
        renamed: impl IntoIterator<Item = &'a crate::application::job_manager::DescendantLanding>,
        landing_is_to: bool,
        exact_dirs: &'a HashSet<PathBuf>,
    ) -> Self {
        Self {
            side: if landing_is_to {
                LandingSide::MovedTo
            } else {
                LandingSide::MovedFrom
            },
            by_sent: SentPairs::new(renamed, exact_dirs),
        }
    }

    /// `changes` with the names below each item on the landing side made those that are carried. One
    /// change for each of `changes`, in the same order.
    ///
    /// `items` are `(sending top, planned landing top)` of the record's items. Only a `Moved` change
    /// below one of them is touched, and only where both keys name things by their names (not an ID or
    /// a handle) and the names differ beyond case: a key can keep the user's spelling of a name. The
    /// top itself is left to [`retarget_move_landings`], which re-points the prefix.
    pub fn below<'i>(
        &self,
        changes: &[TagKeyChange],
        items: impl IntoIterator<Item = (&'i Path, &'i Path)>,
    ) -> Vec<TagKeyChange> {
        let tops = ItemTops::new(items);
        changes
            .iter()
            .map(|change| {
                self.renamed(change, &tops)
                    .unwrap_or_else(|| change.clone())
            })
            .collect()
    }

    /// `change` with the carried names; `None` if it stays as it is.
    fn renamed(&self, change: &TagKeyChange, tops: &ItemTops) -> Option<TagKeyChange> {
        let (sent, land) = (self.side.sent_key(change)?, self.side.key(change)?);
        let by_name =
            |key: &str| !is_flat_id_key(key) && !names_by_identity(&VirtualPath::from_string(key));
        if !by_name(sent) || !by_name(land) {
            return None;
        }
        let (at, depth) = tops.above(sent, land)?;
        let names = match self.by_sent.get(sent) {
            Some(child) if child.rel_dir.len() == depth => names_of(&child.dest, depth),
            _ => last_names(sent, depth),
        };
        let folded =
            |names: &[String]| -> Vec<String> { names.iter().map(|n| n.to_lowercase()).collect() };
        if folded(&names) == folded(&last_names(land, depth)) {
            return None;
        }
        let rebuilt = names
            .iter()
            .try_fold(VirtualPath::from_string(&land[..at]), |at, name| {
                at.join(name)
            })?;
        Some(self.side.rebase(change, |_| rebuilt.to_canonical_url()))
    }
}

/// The changes of an item that went back to a place whose keys are IDs or handles, with the new keys of
/// what `arrived`: what did not has none. `None` for any other place. `landing` is the planned and the
/// actual one of the item.
fn landed_by_identity(
    changes: &[TagKeyChange],
    (planned, actual): (&Path, &Path),
    arrived: &[crate::application::job_manager::DescendantLanding],
    landing_is_to: bool,
    exact_dirs: &HashSet<PathBuf>,
) -> Option<Vec<TagKeyChange>> {
    let side = if landing_is_to {
        LandingSide::MovedTo
    } else {
        LandingSide::MovedFrom
    };
    let by_identity = |c: &TagKeyChange| {
        side.key(c).is_some_and(|key| {
            is_flat_id_key(key) || names_by_identity(&VirtualPath::from_string(key))
        })
    };
    if !changes.iter().any(by_identity) {
        return None;
    }
    let mut landings = descendant_flat_landings(changes, arrived, landing_is_to, exact_dirs);
    landings.push(MoveLanding {
        planned: planned.to_path_buf(),
        actual: actual.to_path_buf(),
        change_range: None,
    });
    let arrived: HashSet<String> = landings
        .iter()
        .map(|l| VirtualPath::from_string(&l.planned.to_string_lossy()).fs_boundary_path())
        .map(|planned| planned.to_string_lossy().into_owned())
        .collect();
    let changes = changes
        .iter()
        .zip(retarget_move_landings(changes, &landings, landing_is_to))
        .filter(|(old, _)| {
            side.key(old).is_none_or(|key| {
                let at = VirtualPath::from_string(key).fs_boundary_path();
                arrived.contains(at.to_string_lossy().as_ref())
            })
        })
        .map(|(_, new)| new)
        .collect();
    Some(changes)
}

/// The last `count` segments of a canonical URL, decoded.
fn last_names(url: &str, count: usize) -> Vec<String> {
    let mut names: Vec<String> = url
        .rsplit('/')
        .take(count)
        .map(|seg| urlencoding::decode(seg).map_or_else(|_| seg.to_string(), |s| s.into_owned()))
        .collect();
    names.reverse();
    names
}

/// The last `count` names of a boundary path. One on a server (`/home/F`) has no URL of its own, and
/// its names are not encoded.
pub(crate) fn names_of(path: &Path, count: usize) -> Vec<String> {
    let text = path.to_string_lossy();
    if text.contains("://") {
        return last_names(&boundary_url(path), count);
    }
    let names: Vec<&str> = text.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
    names[names.len().saturating_sub(count)..]
        .iter()
        .map(|name| name.to_string())
        .collect()
}

/// `names` as the end of a canonical URL (the reverse of [`last_names`]).
fn encoded(names: &[String]) -> String {
    let names: Vec<_> = names.iter().map(|name| urlencoding::encode(name)).collect();
    names.join("/")
}

/// Sorts the copy's copies (`Copied::to` / `Forgotten::key`) by which of `tops` (FS boundary paths)
/// the landing-side key is under (including itself) (#2521). The return value has the same order
/// and count as `tops`.
///
/// This is for when the redo of a copy descended into a same-named folder at the destination and
/// carried children, to divide the copies of the recorded item (folder) per carried child.
/// **Changes that are not under any of `tops` are discarded** — the folder descended into itself
/// and the destinations of copies of children that were not carried (skipped) are the user's
/// existing things, and applying would attach tags to the user's things. The matching of the apex
/// is the same view as [`landing_tops`] (an exact match first, and a physical path folds case only
/// when there is none, #3401). `tops` must not be nested within each other (the children of the
/// folder descended into are siblings, or under a different folder).
///
/// A change that matches a top only with case folded can still belong to another item that was not
/// carried (`A.txt` skipped beside a carried `a.txt`). `exact` holds, for each top in the same
/// order, one flag per component of its path: whether that component must be spelled the same
/// (`TransferUndoInfo::exact_sent_dirs`). Missing flags fold.
///
/// A change is returned with its key spelled as the item is now, because a tag is looked up by the
/// exact key: the sent file can have been given another spelling since, and an existing folder on the
/// way can have one of its own. `arrived` holds, for each top, the real names of the last folders above
/// it (`TransferUndoInfo::arrived_names`). The folders above those keep the recorded spelling.
pub fn partition_copies_under(
    changes: &[TagKeyChange],
    tops: &[PathBuf],
    exact: &[Vec<bool>],
    arrived: &[&[String]],
) -> Vec<Vec<TagKeyChange>> {
    partition_under(changes, tops, exact, arrived, LandingSide::Copied)
}

/// Sorts a move's re-pointing (`Moved`) by which of `tops` the landing-side key is under (including
/// itself) (#2527). The move version of [`partition_copies_under`], and what is discarded is the
/// same — if the re-pointing of the folder descended into and of children that were not carried
/// were applied, tags would attach to the user's existing folder. The landing side is `to` for redo
/// (`landing_is_to`) and `from` for revert.
pub fn partition_moves_under(
    changes: &[TagKeyChange],
    tops: &[PathBuf],
    exact: &[Vec<bool>],
    arrived: &[&[String]],
    landing_is_to: bool,
) -> Vec<Vec<TagKeyChange>> {
    let side = if landing_is_to {
        LandingSide::MovedTo
    } else {
        LandingSide::MovedFrom
    };
    partition_under(changes, tops, exact, arrived, side)
}

/// The body of [`partition_copies_under`] / [`partition_moves_under`].
fn partition_under(
    changes: &[TagKeyChange],
    tops: &[PathBuf],
    exact: &[Vec<bool>],
    arrived: &[&[String]],
    side: LandingSide,
) -> Vec<Vec<TagKeyChange>> {
    let urls: Vec<String> = tops.iter().map(|t| boundary_url(t)).collect();
    let mut out = vec![Vec::new(); tops.len()];
    for change in changes {
        let Some(key) = side.key(change) else {
            continue;
        };
        let spelled = key_and_ancestors(key).find_map(|a| {
            let at = VirtualPath::from_string(a).fs_boundary_path();
            let i = tops.iter().position(|top| at == *top)?;
            Some((i, a))
        });
        // (the matched top, the matched part of the key)
        let hit = spelled.or_else(|| {
            key_and_ancestors(key).find_map(|a| {
                let at = VirtualPath::from_string(a).fs_boundary_path();
                (0..tops.len())
                    .find(|&i| {
                        same_location(a, &urls[i])
                            && spelled_like(&at, &tops[i], exact.get(i).map_or(&[], Vec::as_slice))
                    })
                    .map(|i| (i, a))
            })
        });
        if let Some((i, a)) = hit {
            let top = respelled(a, &tops[i], arrived.get(i).copied().unwrap_or_default());
            out[i].push(side.rebase(change, |key| {
                top.as_deref()
                    .and_then(|top| rebase_identity_key(key, a, top))
                    .unwrap_or_else(|| key.clone())
            }));
        }
    }
    out
}

/// `key`, which is the location of `top` (with case folded, where needed), spelled as the item now is:
/// its name as in `top`, and the last folders above it as in `arrived`. `None` if it is already spelled
/// so, or the two paths have a different shape.
fn respelled(key: &str, top: &Path, arrived: &[String]) -> Option<String> {
    let at = VirtualPath::from_string(key).fs_boundary_path();
    let name = top.file_name()?;
    if at.components().count() != top.components().count() {
        return None;
    }
    let mut names: Vec<&std::ffi::OsStr> = at.components().map(|c| c.as_os_str()).collect();
    *names.last_mut()? = name;
    let above = names.iter_mut().rev().skip(1);
    for (old, new) in above.zip(arrived.iter().rev()) {
        *old = new.as_ref();
    }
    let path: PathBuf = names.into_iter().collect();
    (path != at).then(|| boundary_url(&path))
}

/// The items of a transfer that did not arrive (`TransferUndoInfo::unarrived`, #3403), ready to
/// be compared with many tag keys.
///
/// A row is the item's **boundary path** on its file system, and a key is a canonical URL; the two
/// have different shapes on a connection-type file system (`/home/F/A.txt` against
/// `sftp://host/home/F/A.txt`). A key's ancestor matches a row when its boundary path is the row
/// (the same test as [`partition_under`]), or when both point at the same location — a physical
/// path is compared with case folded, because the shell reports the rows in the entity's spelling
/// and a key keeps the spelling the item had when it was tagged. Where a folder on the row's path
/// tells names apart by case (`UnarrivedItem::exact_components`), the component it holds must also
/// be spelled the same: there `A.txt` and `a.txt` (or `Box\f.txt` and `box\f.txt`) are two items,
/// and skipping one must not hold back the other's tags.
///
/// The rows are looked up by hash, not one by one: thousands of files can be gone, and this runs on
/// the UI thread for every key (#3492).
#[derive(Default)]
pub struct UnarrivedRows {
    /// The boundary path of every row.
    paths: HashSet<PathBuf>,
    /// The rows by the `location_match_key` of their canonical URL. Those of one key can differ in
    /// case, so each is compared.
    by_location: HashMap<String, Vec<UnarrivedRow>>,
}

struct UnarrivedRow {
    path: PathBuf,
    /// Per component of `path` (`UnarrivedItem::exact_components`).
    exact: Vec<bool>,
}

impl UnarrivedRow {
    /// Whether `at`, a path with the same location key, is this row.
    fn is_at(&self, at: &Path) -> bool {
        #[cfg(test)]
        comparisons::count();
        spelled_like(at, &self.path, &self.exact)
    }
}

/// How many rows, items and keys were compared one by one on this thread, for the tests that hold
/// the work to a linear amount without a clock (#3492): a row with a key, an item with a row, and a key
/// with an item. Each walk up the ancestors of a key ([`key_and_ancestors`]) and each pair put into
/// [`SentPairs`] count too, so a search that does one of these for every item is seen (#3495). So does
/// each key tried against a landing ([`rebase_identity_key`], [`relanded_flat_id_key`], #3497). Lookups
/// elsewhere are not counted.
#[cfg(test)]
pub(crate) mod comparisons {
    thread_local! {
        static COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    pub(super) fn count() {
        COUNT.set(COUNT.get() + 1);
    }

    /// The comparisons that `run` makes, and its result.
    pub(crate) fn during<T>(run: impl FnOnce() -> T) -> (usize, T) {
        let before = COUNT.get();
        let result = run();
        (COUNT.get() - before, result)
    }
}

/// One flag per component of `path`: whether the folder holding it is in `exact_dirs`, the folders
/// that tell names apart by case (#3401).
pub fn exact_components(path: &Path, exact_dirs: &HashSet<PathBuf>) -> Vec<bool> {
    let mut dir = PathBuf::new();
    path.components()
        .map(|component| {
            let exact = exact_dirs.contains(&dir);
            dir.push(component);
            exact
        })
        .collect()
}

/// Whether `at` is spelled like `row` in every component that `exact` marks as exact. Paths of a
/// different shape are left to the location comparison.
fn spelled_like(at: &Path, row: &Path, exact: &[bool]) -> bool {
    let (at, row): (Vec<_>, Vec<_>) = (at.components().collect(), row.components().collect());
    at.len() != row.len()
        || at
            .iter()
            .zip(&row)
            .zip(exact.iter().copied().chain(std::iter::repeat(false)))
            .all(|((a, r), exact)| !exact || a == r)
}

impl UnarrivedRows {
    pub fn new<'a>(
        items: impl IntoIterator<Item = &'a crate::application::job_manager::UnarrivedItem>,
    ) -> Self {
        let mut rows = Self::default();
        for item in items {
            rows.insert(item.path.clone(), item.exact_components.clone());
        }
        rows
    }

    fn insert(&mut self, path: PathBuf, exact: Vec<bool>) {
        self.paths.insert(path.clone());
        self.by_location
            .entry(location_match_key(&boundary_url(&path)))
            .or_default()
            .push(UnarrivedRow { path, exact });
    }

    /// For each `(src, dest)` of `items`, the rows at or under `src`, as the places they would have
    /// had under `dest` (#3429).
    ///
    /// The change of a copy (`Copied`) holds only the arriving side, so the rows, which are on the
    /// sending side, are carried over by the item of the record that they are under. Only the part
    /// below the item is common to both paths: there the exactness of the components is kept, and
    /// above it case is folded.
    ///
    /// `applies` takes the numbers of a row and of an item that it is under, and tells whether the row
    /// counts for that item. The rows are gone through once, not once for each item (#3492).
    pub fn landed_under_each<'a>(
        rows: impl IntoIterator<Item = &'a crate::application::job_manager::UnarrivedItem>,
        items: &[(&Path, &Path)],
        applies: impl Fn(usize, usize) -> bool,
    ) -> Vec<Self> {
        let mut landed: Vec<Self> = items.iter().map(|_| Self::default()).collect();
        let mut rows = rows.into_iter().enumerate().peekable();
        if items.is_empty() || rows.peek().is_none() {
            return landed;
        }
        // By path as well as by location key: the path of a cloud item is a URL (`https://…`,
        // `gdrive://…`), and put together again from its components it is no longer one.
        let mut by_path: HashMap<&Path, Vec<usize>> = HashMap::new();
        let mut by_location: HashMap<String, Vec<usize>> = HashMap::new();
        let mut depths = HashSet::new();
        for (n, (src, _)) in items.iter().enumerate() {
            by_path.entry(src).or_default().push(n);
            by_location
                .entry(location_match_key(&boundary_url(src)))
                .or_default()
                .push(n);
            depths.insert(src.components().count());
        }
        for (row, item) in rows {
            let mut top = PathBuf::new();
            for (at, component) in item.path.components().enumerate() {
                top.push(component);
                let depth = at + 1;
                if !depths.contains(&depth) {
                    continue;
                }
                let same_path = by_path.get(top.as_path()).into_iter().flatten();
                let same_location = by_location
                    .get(&location_match_key(&boundary_url(&top)))
                    .into_iter()
                    .flatten()
                    .filter(|&&n| {
                        #[cfg(test)]
                        comparisons::count();
                        let src = items[n].0;
                        top != src
                            && src.components().count() == depth
                            && spelled_like(&top, src, &item.exact_components)
                    });
                for &n in same_path.chain(same_location) {
                    #[cfg(test)]
                    comparisons::count();
                    if !applies(row, n) {
                        continue;
                    }
                    let dest = items[n].1;
                    let path = dest
                        .components()
                        .chain(item.path.components().skip(depth))
                        .collect();
                    let mut exact = vec![false; dest.components().count()];
                    exact.extend(item.exact_components.iter().skip(depth));
                    landed[n].insert(path, exact);
                }
            }
        }
        landed
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    /// Whether the landing of the copied tags of `change` is at or under one of the rows
    /// ([`landed_under_each`](Self::landed_under_each)).
    pub fn covers_copy(&self, change: &TagKeyChange) -> bool {
        LandingSide::Copied
            .key(change)
            .is_some_and(|key| self.covers(key))
    }

    /// Whether `key` is at or under one of the rows.
    fn covers(&self, key: &str) -> bool {
        !self.is_empty()
            && key_and_ancestors(key).any(|a| {
                let at = VirtualPath::from_string(a).fs_boundary_path();
                self.paths.contains(&at)
                    || self
                        .by_location
                        .get(&location_match_key(a))
                        .is_some_and(|rows| rows.iter().any(|row| row.is_at(&at)))
            })
    }

    /// Leaves out the changes whose **sending-side** key is at or under one of the rows.
    ///
    /// When a folder is merged into an existing one, the shell reports the folder as one carried
    /// item, and the files it skipped or failed only appear as rows that did not arrive. Their tags
    /// stay with the file, which is still on the sending side — moving them would put them on the
    /// unrelated file of the same name on the arriving side. `sending_is_to` is true for an Undo
    /// (the record's `to` is what is sent back) and false for a Redo. Changes that do not describe
    /// a move are kept.
    pub fn drop_changes(
        &self,
        changes: Vec<TagKeyChange>,
        sending_is_to: bool,
    ) -> Vec<TagKeyChange> {
        if self.is_empty() {
            return changes;
        }
        let side = if sending_is_to {
            LandingSide::MovedTo
        } else {
            LandingSide::MovedFrom
        };
        changes
            .into_iter()
            .filter(|c| side.key(c).is_none_or(|key| !self.covers(key)))
            .collect()
    }
}

/// Which key of a change is the landing side ([`retarget_landings`] / [`retarget_move_landings`] /
/// [`retarget_copy_landings`]).
#[derive(Clone, Copy)]
enum LandingSide {
    /// The landing side of a move is `to` (redo).
    MovedTo,
    /// The landing side of a move is `from` (revert).
    MovedFrom,
    /// A copy's copy (`Copied::to` / `Forgotten::key`).
    Copied,
}

impl LandingSide {
    /// The landing-side key of `change`. `None` for a change that does not describe a landing in
    /// this direction.
    fn key(self, change: &TagKeyChange) -> Option<&String> {
        match (self, change) {
            (Self::MovedTo, TagKeyChange::Moved { to, .. }) => Some(to),
            (Self::MovedFrom, TagKeyChange::Moved { from, .. }) => Some(from),
            (Self::Copied, TagKeyChange::Copied { to, .. }) => Some(to),
            (Self::Copied, TagKeyChange::Forgotten { key, .. }) => Some(key),
            _ => None,
        }
    }

    /// The key of the other side of `change`, the sending one. A copy has none.
    fn sent_key(self, change: &TagKeyChange) -> Option<&String> {
        match (self, change) {
            (Self::MovedTo, TagKeyChange::Moved { from, .. }) => Some(from),
            (Self::MovedFrom, TagKeyChange::Moved { to, .. }) => Some(to),
            _ => None,
        }
    }

    /// The change with the landing-side key of `change` re-pointed by `retarget`.
    fn rebase(self, change: &TagKeyChange, retarget: impl Fn(&String) -> String) -> TagKeyChange {
        match (self, change) {
            (Self::MovedTo, TagKeyChange::Moved { from, to, tags }) => TagKeyChange::Moved {
                from: from.clone(),
                to: retarget(to),
                tags: tags.clone(),
            },
            (Self::MovedFrom, TagKeyChange::Moved { from, to, tags }) => TagKeyChange::Moved {
                from: retarget(from),
                to: to.clone(),
                tags: tags.clone(),
            },
            (Self::Copied, TagKeyChange::Copied { to, tags }) => TagKeyChange::Copied {
                to: retarget(to),
                tags: tags.clone(),
            },
            (Self::Copied, TagKeyChange::Forgotten { key, tags }) => TagKeyChange::Forgotten {
                key: retarget(key),
                tags: tags.clone(),
            },
            (_, other) => other.clone(),
        }
    }
}

/// The landing-side keys of a list of changes that name an item by its ID or handle, looked up by the
/// planned landing of an item (#3497). The first change with a key counts.
struct IdentityKeys<'a> {
    /// The flat-ID keys by scheme and ID, with the number of the change.
    flat: HashMap<&'static str, HashMap<String, (usize, &'a str)>>,
    /// The MEGA keys and their ancestors by boundary path.
    handles: HashMap<PathBuf, &'a str>,
}

impl<'a> IdentityKeys<'a> {
    fn new(changes: &'a [TagKeyChange], side: LandingSide) -> Self {
        let mut flat: HashMap<_, HashMap<_, _>> = HashMap::new();
        for (n, key) in changes.iter().filter_map(|c| side.key(c)).enumerate() {
            let at = VirtualPath::from_string(key);
            if let Some(scheme) = flat_id_scheme(&at) {
                let id = at.fs_boundary_path().to_string_lossy().into_owned();
                flat.entry(scheme)
                    .or_default()
                    .entry(id)
                    .or_insert((n, key.as_str()));
            }
        }
        let mut handles = HashMap::new();
        for key in distinct_ancestors(changes, side) {
            let at = VirtualPath::from_string(key);
            if names_by_identity(&at) {
                handles.entry(at.fs_boundary_path()).or_insert(key);
            }
        }
        Self { flat, handles }
    }

    /// The keys of the planned and the actual landing of an item that was recreated under another ID or
    /// handle; `None` if no key is that of the planned one.
    fn relanded(&self, l: &MoveLanding) -> Option<(String, String)> {
        // A landing recreated in a flat-ID cloud (#2508). The key is the item's own ID, so the old ID's
        // key itself is the apex, and it is re-pointed to the key of the new ID in the results. Neither
        // the comparison of parents nor the construction from a name works (the boundary form is the ID
        // alone). A bare ID does not tell the service, so each is asked.
        let planned = l.planned.to_string_lossy();
        let flat = self
            .flat
            .iter()
            .filter_map(|(scheme, ids)| {
                let &(n, key) = ids.get(planned.strip_prefix(scheme).unwrap_or(&planned))?;
                let actual = relanded_flat_id_key(key, &l.planned, &l.actual)?;
                Some((n, key, actual))
            })
            .min();
        if let Some((_, key, actual)) = flat {
            return Some((key.to_string(), actual));
        }
        // A landing recreated in MEGA (#2764). The key is a chain of handles, and even if the apex is
        // untagged, the old handle's key is found from the ancestors of a key under it and re-pointed
        // to the key of the new handle in the results. For what is under it, its own landing
        // (`descendant_flat_landings`) wins by the longest match. What is under it that has no own
        // landing of its own becomes a prefix replacement of the apex, and since the children are also
        // recreated, it stays a key that does not exist (leaving it at the old key is also a leftover,
        // and there is no material to fix). It does not proceed to the name's rename branch (a rename in
        // MEGA does not change the key).
        let key = *self.handles.get(&l.planned)?;
        let actual = relanded_handle_key(key, &l.planned, &l.actual)?;
        Some((key.to_string(), actual))
    }
}

/// The landing-side keys of a list of changes and their ancestors, looked up by the planned landing of
/// an item (#3497). The first change with a key counts, and of its ancestors the longest.
struct NamedKeys<'a> {
    by_path: HashMap<PathBuf, &'a str>,
    by_location: HashMap<String, &'a str>,
}

impl<'a> NamedKeys<'a> {
    fn new(changes: &'a [TagKeyChange], side: LandingSide) -> Self {
        let mut by_path = HashMap::new();
        let mut by_location = HashMap::new();
        for key in distinct_ancestors(changes, side) {
            by_path
                .entry(VirtualPath::from_string(key).fs_boundary_path())
                .or_insert(key);
            by_location.entry(location_match_key(key)).or_insert(key);
        }
        Self {
            by_path,
            by_location,
        }
    }

    /// The key of `planned`. A record that landed under another name becomes the entity's spelling on
    /// rebuild (`rebuild_move_landings`), but the key stays as the user's spelling from the previous
    /// re-pointing. So a physical path is matched with case folded, but only when no key is spelled like
    /// the plan: `a.txt` and `A.txt` can be two items (#3401).
    fn at(&self, planned: &Path) -> Option<&'a str> {
        self.by_path
            .get(planned)
            .or_else(|| {
                self.by_location
                    .get(&location_match_key(&boundary_url(planned)))
            })
            .copied()
    }
}

/// The landing-side keys of `changes` with the ancestors of each ([`key_and_ancestors`]), in this order,
/// every one only the first time.
fn distinct_ancestors(changes: &[TagKeyChange], side: LandingSide) -> Vec<&str> {
    let mut seen = HashSet::new();
    changes
        .iter()
        .filter_map(|c| side.key(c))
        // The ancestors of one that was there before were there too.
        .flat_map(|key| {
            key_and_ancestors(key)
                .take_while(|a| seen.insert(*a))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// `(the apex key of the planned landing, the apex key of the actual landing)` of items whose
/// landing differed from the plan (#2499 / #2514).
///
/// This runs on the UI thread, and all of thousands of items can have landed elsewhere, so the changes
/// are not gone through for each of them (#3497).
fn landing_tops(
    changes: &[TagKeyChange],
    landings: &[MoveLanding],
    side: LandingSide,
) -> Vec<(String, String)> {
    let mut elsewhere = landings.iter().filter(|l| l.planned != l.actual).peekable();
    if elsewhere.peek().is_none() {
        return Vec::new();
    }
    let by_identity = IdentityKeys::new(changes, side);
    let all_named = std::cell::OnceCell::new();
    elsewhere
        .filter_map(|l| {
            let relanded = by_identity.relanded(l);
            if relanded.is_some() {
                return relanded;
            }
            if !same_parent(&l.planned, &l.actual) {
                return None;
            }
            let name = l.actual.file_name()?.to_string_lossy().into_owned();
            // Only among the item's own changes where they are known: those of an `A.txt` beside an
            // untagged `a.txt` are not its (#3401).
            let own = l.change_range.clone().and_then(|range| changes.get(range));
            let top = match own {
                Some(own) => NamedKeys::new(own, side).at(&l.planned),
                None => all_named
                    .get_or_init(|| NamedKeys::new(changes, side))
                    .at(&l.planned),
            }?;
            let actual = renamed_identity_key(top, &name)?;
            Some((top.to_string(), actual))
        })
        .collect()
}

/// Whether the parents of two boundary paths are the same place. A physical path is compared with
/// case folded ([`same_location`]) — the actual landing is returned by the shell in the entity's
/// spelling (`C:\Work\a (2).txt`), and the record may be in the spelling the user opened
/// (`c:\work\a.txt`).
fn same_parent(a: &Path, b: &Path) -> bool {
    match (a.parent(), b.parent()) {
        (Some(x), Some(y)) => x == y || same_location(&boundary_url(x), &boundary_url(y)),
        (x, y) => x == y,
    }
}

/// A boundary path to a canonical URL (to compare with [`same_location`]).
fn boundary_url(p: &Path) -> String {
    VirtualPath::from_string(&p.to_string_lossy()).to_canonical_url()
}

/// Re-points the landing-side ([`LandingSide`]) keys of a list of changes, if they are under `tops`
/// (the planned apex key, the actual apex key), to under the actual apex. Each change is re-pointed
/// only once — even if the actual landing of an item is the same as the planned landing of another
/// item, the re-pointing does not chain.
fn rebase_landing_side(
    changes: &[TagKeyChange],
    tops: &[(String, String)],
    side: LandingSide,
) -> Vec<TagKeyChange> {
    if tops.is_empty() {
        return changes.to_vec();
    }
    // Of those that matched, pick the one with the longest planned apex key (the one that came
    // first for the same length). For MEGA (#2764), the keys under it are under the apex's key, so
    // the landing of what is under it (its own new handle, not `…/<new apex>/<old child>`) must not
    // lose to the apex's prefix replacement. The ancestors of a key come longest first (#3497).
    let mut by_planned: HashMap<&str, &str> = HashMap::new();
    for (planned, actual) in tops {
        by_planned.entry(planned).or_insert(actual);
    }
    let retarget = |key: &String| {
        key_and_ancestors(key)
            .find_map(|at| rebase_identity_key(key, at, by_planned.get(at)?))
            .unwrap_or_else(|| key.clone())
    };
    changes.iter().map(|c| side.rebase(c, retarget)).collect()
}

/// [`navigator::rebase_identity_key`](crate::application::navigator::rebase_identity_key), counted.
fn rebase_identity_key(key: &str, ancestor: &str, new_ancestor: &str) -> Option<String> {
    #[cfg(test)]
    comparisons::count();
    crate::application::navigator::rebase_identity_key(key, ancestor, new_ancestor)
}

/// [`navigator::relanded_flat_id_key`](crate::application::navigator::relanded_flat_id_key), counted.
fn relanded_flat_id_key(old_key: &str, planned: &Path, actual: &Path) -> Option<String> {
    #[cfg(test)]
    comparisons::count();
    crate::application::navigator::relanded_flat_id_key(old_key, planned, actual)
}

/// `key` itself, and its ancestor keys cut at the `/` separator (longest first). A canonical URL is
/// a form that strings segments with `/`, so prefixes cut at the separator are the ancestors (a
/// scheme part such as `file:` comes out extra, but is dropped by the caller's matching).
fn key_and_ancestors(key: &str) -> impl Iterator<Item = &str> {
    #[cfg(test)]
    comparisons::count();
    std::iter::once(key).chain(key.rmatch_indices('/').map(move |(i, _)| &key[..i]))
}

/// A table from a source item → the identity key of that item (#2069 / #2073). The key is a pair of
/// **(source FS, FS boundary path)**.
///
/// If only the boundary path were the key, the same path of different connection destinations in
/// the cross-cutting aggregate list (`sftp://host-a/home/a.txt` and `sftp://host-b/home/a.txt` are
/// both `/home/a.txt`) could not be told apart. The identity of an FS is the same
/// [`is_same_filesystem`] as the job's grouping (the address of the `Arc`). The completion results
/// carry the same FS with `TransferUndoInfo::item_src_fs` / `deleted_src_fs`.
#[derive(Clone, Default)]
pub struct TagSourceKeys {
    /// A table per FS. The number of FSes is the number of connection destinations that appeared in
    /// the selection (normally 1 to a few), so it is searched linearly.
    by_fs: Vec<(Arc<dyn FileSystem>, HashMap<PathBuf, String>)>,
}

impl TagSourceKeys {
    /// Records `path → key` in the table of `fs`. If an existing FS (`is_same_filesystem`) is
    /// found, in that one; otherwise a table for the new FS is added.
    pub fn insert(&mut self, fs: &Arc<dyn FileSystem>, path: PathBuf, key: String) {
        match self
            .by_fs
            .iter_mut()
            .find(|(f, _)| is_same_filesystem(f.as_ref(), fs.as_ref()))
        {
            Some((_, map)) => {
                map.insert(path, key);
            }
            None => {
                self.by_fs.push((fs.clone(), HashMap::from([(path, key)])));
            }
        }
    }

    /// Looks up the key of `path` in the table of `fs`.
    pub fn get(&self, fs: &dyn FileSystem, path: &Path) -> Option<&String> {
        self.by_fs
            .iter()
            .find(|(f, _)| is_same_filesystem(f.as_ref(), fs))
            .and_then(|(_, map)| map.get(path))
    }

    /// A single-FS table (a route where the source is known to be one FS, such as the clipboard's
    /// `CF_HDROP` / materializing paste / duplicate ).
    pub fn single_fs(fs: Arc<dyn FileSystem>, keys: HashMap<PathBuf, String>) -> Self {
        Self {
            by_fs: vec![(fs, keys)],
        }
    }

    /// Whether the tables of all the FSes together hold not a single entry.
    pub fn is_empty(&self) -> bool {
        self.by_fs.iter().all(|(_, map)| map.is_empty())
    }

    /// The total count of the tables of all the FSes.
    pub fn len(&self) -> usize {
        self.by_fs.iter().map(|(_, map)| map.len()).sum()
    }

    /// The `(FS, boundary path, identity key)` entries of the tables of all the FSes.
    fn entries(&self) -> impl Iterator<Item = (&dyn FileSystem, &PathBuf, &String)> {
        self.by_fs
            .iter()
            .flat_map(|(fs, map)| map.iter().map(|(path, key)| (fs.as_ref(), path, key)))
    }

    /// Lines up the values (identity keys) of the tables of all the FSes regardless of FS.
    pub fn values(&self) -> impl Iterator<Item = &String> {
        self.by_fs.iter().flat_map(|(_, map)| map.values())
    }
}

/// `Arc<dyn FileSystem>` does not have `Debug`, so it is expressed by pointer, like `SourceFs`
/// (#2073).
impl std::fmt::Debug for TagSourceKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map()
            .entries(
                self.by_fs
                    .iter()
                    .map(|(fs, map)| (Arc::as_ptr(fs).cast::<()>(), map)),
            )
            .finish()
    }
}

/// There is the same number of FSes, each FS matches one on the other side by
/// [`is_same_filesystem`], and its table is `==`.
impl PartialEq for TagSourceKeys {
    fn eq(&self, other: &Self) -> bool {
        self.by_fs.len() == other.by_fs.len()
            && self.by_fs.iter().all(|(fs, map)| {
                other.by_fs.iter().any(|(other_fs, other_map)| {
                    is_same_filesystem(fs.as_ref(), other_fs.as_ref()) && map == other_map
                })
            })
    }
}

/// A following plan built at submission and applied at completion after matching against the
/// results (#1319).
///
/// The source-side key can be derived **only at submission, from the value before dropping to the
/// boundary form** (without looking at the list's current location, a canonical URL such as
/// `sftp://host/...` cannot be built, and it cannot be restored from the FS boundary path that the
/// completion notification returns). The destination side, conversely, is **settled only at
/// completion**. The materials of the two ends are at different times, so they are bridged in the
/// form of a plan.
#[derive(Debug, Clone)]
pub enum TagFollowPlan {
    /// Copy / move. Builds the destination key from the pair `(source, destination)` of the
    /// results.
    Transfer {
        is_move: bool,
        /// The destination location. It holds the side **from which a canonical URL can be built**,
        /// not the FS boundary path.
        dest_dir: VirtualPath,
        /// The source's `(FS, boundary path)` → the identity key of that item. The results return
        /// with the source's source FS and boundary path, so this is the key for matching (#2073).
        sources: TagSourceKeys,
        /// The placement of hierarchy preservation (#1645). The source's boundary path → the list
        /// of segments cut under the destination. If it does not pass, **only the following
        /// silently flattens**.
        ///
        /// **Holds no FS** — hierarchy preservation (#1645) occurs only from a list of a single
        /// base FS (the delegation of `search://`), and the cross-cutting aggregate list always
        /// falls to `Flat` (`selection_sources_inner`), so the boundary paths do not overlap across
        /// FSes.
        rel_dirs: HashMap<PathBuf, Vec<String>>,
        /// The destination's FS. For distinguishing native landing (the same instance as the source
        /// FS, #2755) from streaming landing (a different instance, #2763). `None` can distinguish
        /// neither, so it does not follow to MEGA — the production entry point
        /// ([`TagFollowPlan::from_transfer_sources`]) always puts `Some` (the reason the argument
        /// is not made an `Option` is that passing `None` there would silently stop only the
        /// following to MEGA, and tests would not see it). `None` is only for plans that tests
        /// build directly. `Arc<dyn FileSystem>` does not have `Debug`, so it is held with the
        /// existing `SourceFs`, which displays an FS by address.
        dest_fs: Option<crate::application::job_manager::SourceFs>,
    },
    /// A single rename. Success is the condition, and if there are results, its real name is used
    /// (#2353). For local, the shell returns the actual destination (`b (2).txt`) it gave by
    /// collision avoidance as the results, so that is preferred over the `new_name` at submission.
    /// An FS that returns no results settles with `new_name` (as planned).
    Rename {
        /// The FS boundary path of the item, exactly as it is passed to the job: it names the owner
        /// of the source probes, and the job ignores a probe of an item it does not have (#3476).
        path: PathBuf,
        key: String,
        new_name: String,
    },
    /// Batch rename (#935). Of the results' `(old path, new path)` pairs, applies only those that
    /// appeared among the submitted items (the rest is not touched on cancellation partway or
    /// partial failure).
    BatchRename {
        /// The source's FS boundary path → the identity key of that item.
        sources: HashMap<PathBuf, String>,
    },
    /// Permanent deletion. Drops the assignments of **items that were actually removed** (#1764).
    /// Sending to the Recycle Bin does not come here — that is "setting aside", and tags should
    /// remain when restored (whether by Undo or from Explorer).
    ///
    /// If success alone were the condition, with partial failure **the tags of the removed side
    /// would remain**. Conversely, if everything were dropped even on partial failure, **the entity
    /// would exist but only the tag would silently vanish**. Success is the contract "everything
    /// submitted was removed", so all are dropped as they are, and only on failure it narrows by
    /// the results. The key for matching is the same as the results', `(source FS, FS boundary
    /// path)` (#2073).
    Forget {
        /// The removed item's `(FS, FS boundary path)` → the identity key of that item.
        sources: TagSourceKeys,
    },
    /// Duplicate (#1319 / #2261). Like copy, it builds the destination key from the results'
    /// `(source, product)` pair, but **the destination can differ per item**, which differs from
    /// [`Transfer`](Self::Transfer) — a duplicate from search results has a different parent folder
    /// per item. Hierarchy preservation (`rel_dir`) does not exist for duplicate.
    Duplicate {
        /// The source's `(FS, boundary path)` → the identity key of that item.
        sources: TagSourceKeys,
        /// The source's boundary path (`DuplicateItem::source`) → the duplicate destination
        /// location of that item.
        dest_dirs: HashMap<PathBuf, VirtualPath>,
    },
}

impl TagFollowPlan {
    /// Builds the transfer plan from **the same list of items as is passed to the job** (#1319).
    ///
    /// The source key and the placement (`rel_dir`) are derived only here. If the caller were made
    /// to assemble them, it would be derived twice from the same material and one of them would be
    /// forgotten to be updated (actually hit in #1645).
    ///
    /// `tag_keys` is the table settled before dropping to the boundary form
    /// (`TagController::transfer_tag_keys`). It must not be derived again from the boundary path
    /// (#2069).
    pub fn from_transfer_sources(
        is_move: bool,
        sources: &[crate::domain::file_system::TransferSource],
        dest_dir: VirtualPath,
        dest_fs: Arc<dyn FileSystem>,
        tag_keys: TagSourceKeys,
    ) -> Self {
        Self::Transfer {
            is_move,
            dest_dir,
            sources: tag_keys,
            rel_dirs: sources
                .iter()
                .filter(|s| !s.rel_dir.is_empty())
                .map(|s| (s.path.clone(), s.rel_dir.clone()))
                .collect(),
            dest_fs: Some(crate::application::job_manager::SourceFs(dest_fs)),
        }
    }

    /// The source paths of the tagged files below the items of a transfer, a duplicate or a rename, for
    /// the job to ask before the transfer which of them are gone (#3466, #3471, #3476;
    /// [`TransferUndoInfo::gone_sources`](crate::application::job_manager::TransferUndoInfo::gone_sources)).
    ///
    /// A file sent to the Recycle Bin, or deleted outside the app, keeps its key, and the keys below
    /// an item are picked up by prefix: without asking, the tag would go to a name with no file at
    /// the destination, and a move or a rename would also take it from the key that restoring the
    /// file brings back.
    ///
    /// An item whose keys go by identity (a flat ID, a MEGA handle) is left out, because below it
    /// only what arrived is followed. The exception is a move within one MEGA account: the handles
    /// stay, so there too the keys go by prefix. An item whose key does not point at the path that is
    /// sent is left out as well, because the path of a child could not be told from its key; its tags
    /// are followed as they are.
    pub fn source_probes(
        &self,
        store: &TagManager,
    ) -> Vec<crate::application::job_manager::SourceProbe> {
        let mut moved_within = None;
        let sources: Vec<(Option<&dyn FileSystem>, &PathBuf, &String)> = match self {
            Self::Transfer {
                is_move,
                sources,
                dest_fs,
                ..
            } => {
                moved_within = dest_fs.as_ref().filter(|_| *is_move);
                sources
                    .entries()
                    .map(|(fs, p, k)| (Some(fs), p, k))
                    .collect()
            }
            Self::Duplicate { sources, .. } => sources
                .entries()
                .map(|(fs, p, k)| (Some(fs), p, k))
                .collect(),
            // A rename within MEGA changes no handle, so no key follows and nothing is asked.
            Self::Rename { path, key, .. } => vec![(None, path, key)],
            Self::BatchRename { sources } => sources.iter().map(|(p, k)| (None, p, k)).collect(),
            Self::Forget { .. } => return Vec::new(),
        };
        // Each key looks its ancestors up here, rather than each item scanning all the keys, because
        // this runs on the UI thread. The same path of two connections has two keys.
        let items: HashMap<&str, &PathBuf> = sources
            .into_iter()
            .filter(|(fs, path, key)| {
                let top = VirtualPath::from_string(key);
                let keeps_handles = || {
                    fs.zip(moved_within)
                        .is_some_and(|(fs, dest)| is_same_filesystem(fs, dest.0.as_ref()))
                };
                !is_flat_id_key(key)
                    && (!names_by_identity(&top) || keeps_handles())
                    && (top.fs_boundary_path() == **path || same_location(key, &boundary_url(path)))
            })
            .map(|(_, path, key)| (key.as_str(), path))
            .collect();
        if items.is_empty() {
            return Vec::new();
        }
        store
            .assigned_keys()
            .iter()
            .flat_map(|key| {
                key_and_ancestors(key)
                    .skip(1)
                    .filter_map(|ancestor| items.get(ancestor))
                    .map(|item| crate::application::job_manager::SourceProbe {
                        item: (*item).clone(),
                        path: VirtualPath::from_string(key).fs_boundary_path(),
                    })
            })
            .collect()
    }

    /// Whether the plan has not a single target. If empty it is not registered (matching at
    /// completion would be wasted).
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Transfer { sources, .. }
            | Self::Forget { sources }
            | Self::Duplicate { sources, .. } => sources.is_empty(),
            Self::BatchRename { sources } => sources.is_empty(),
            Self::Rename { key, .. } => key.is_empty(),
        }
    }

    /// Whether it is an operation whose application is conditioned on success.
    ///
    /// An operation that has results (`TransferUndoInfo`) follows **only as much as the results**
    /// (regardless of success. Even with partial failure, what actually moved has moved). A single
    /// rename is settled by the success or failure of one item, so it applies **only when it
    /// succeeded**. Local returns the actual destination as results (#2353), but the condition
    /// stays success, and the results are used only for the name of the re-pointing destination.
    ///
    /// `Forget` is not included here (#1764) — permanent deletion now returns results (which were
    /// removed), so even with partial failure only the removed part can be dropped.
    fn needs_success(&self) -> bool {
        matches!(self, Self::Rename { .. })
    }

    /// Matches against the results of the completed operation and builds the list of changes that
    /// should actually be applied.
    ///
    /// `info` is the results that the completion notification carries. It does not touch items that
    /// did not appear there for an operation that has results — substituting the submitted list
    /// would move the tag to a destination that was never created and remove it from the one that
    /// exists. The same for deletion: dropping the assignment of an item that was not removed would
    /// make **the entity exist but only the tag silently vanish**.
    ///
    /// The matching on failure of `Transfer` / `Forget` presupposes that `info.item_src_fs` /
    /// `deleted_src_fs` have the **same count** as `items` / `deleted_paths` (#2073). Results whose
    /// lengths do not match because the job failed to fill them are not silently truncated with
    /// `zip` but **excluded as a whole** — falling to the default would break only from there down
    /// (the same pattern as #1947).
    ///
    /// **Test only** (#2358). Production goes through [`Self::resolve_with_spans`] — this one
    /// discards the per-item counts of batch rename, so using it in production would leave no
    /// boundaries in the history.
    #[cfg(test)]
    pub fn resolve(
        &self,
        store: &TagManager,
        success: bool,
        info: Option<&crate::application::job_manager::TransferUndoInfo>,
    ) -> Vec<TagKeyChange> {
        self.resolve_with_spans(store, success, info).0
    }

    /// In addition to the same list of changes as [`resolve`](Self::resolve), returns **the number
    /// of changes per item** only for `BatchRename` (#2358) and `Transfer` (#2496).
    ///
    /// The second element stacks, for each `(old path, new path)` of the results' `info.items`, the
    /// number of changes that item produced, as `(old path, count)` in **results order**. The list
    /// of changes is made by concatenating in item order, so each count is a contiguous span of the
    /// list of changes, and the total matches the length of the list of changes. Items not in
    /// `sources`, and items whose name or key cannot be built, are **stacked with count 0** (kept
    /// 1-to-1 with the results). `Transfer` stacks by the source (the left of `items`) instead of
    /// the old path. Otherwise `None`. Matching by key name cannot tell apart an item with tags
    /// only under it (no change of the apex) or a same name in search results, so the boundaries
    /// are left at the time of forward recording.
    pub fn resolve_with_spans(
        &self,
        store: &TagManager,
        success: bool,
        info: Option<&crate::application::job_manager::TransferUndoInfo>,
    ) -> (Vec<TagKeyChange>, Option<Vec<(PathBuf, usize)>>) {
        match self {
            Self::BatchRename { sources } => {
                let keys = AssignedKeys::of(store);
                let (changes, spans) = batch_rename_changes(store, &keys, sources, info);
                (changes, Some(spans))
            }
            // The partial failure of the Undo / Redo of a move also separates tags per item
            // (#2496).
            Self::Transfer { .. } => {
                let (changes, spans) = self.resolve_transfer(store, info);
                (changes, Some(spans))
            }
            _ => (self.resolve_changes(store, success, info), None),
        }
    }

    /// Changes that are applied but **not put in the record** (#2784). Among the folders removed by
    /// the cleanup of a move, those for which no item passes through what is under them (not
    /// recreated by Undo). If put in the record, Undo's cancellation would return tags to a key
    /// with no entity. Only a `Transfer` move has them.
    ///
    /// The same goes for a folder that arrived only in part (`TransferUndoInfo::partly_arrived`,
    /// #3444): it is in no record that can be undone, but what arrived is there to stay, so the tags
    /// of its source are copied. They are copied for a move too, because it keeps the whole source.
    ///
    /// Build it with the same store (before application) as
    /// [`resolve_with_spans`](Self::resolve_with_spans).
    pub fn unrecorded_changes(
        &self,
        store: &TagManager,
        info: Option<&crate::application::job_manager::TransferUndoInfo>,
    ) -> Vec<TagKeyChange> {
        let (
            Self::Transfer {
                is_move, sources, ..
            },
            Some(info),
        ) = (self, info)
        else {
            return Vec::new();
        };
        let mut changes = if *is_move {
            removed_source_forgets(store, info, sources).unanchored
        } else {
            Vec::new()
        };
        if !info.partly_arrived.is_empty() {
            let entries: Vec<ArrivedItem> = info
                .partly_arrived
                .iter()
                .map(|partial| ArrivedItem {
                    src: &partial.src,
                    dest: &partial.dest,
                    fs: partial.fs.0.as_ref(),
                    descendants: Some(&partial.descendants),
                    only_descendants: partial.merged,
                    has_renamed: !partial.paired && !partial.descendants.is_empty(),
                })
                .collect();
            let partial = self.transfer_changes(store, info, &entries, false);
            changes.extend(partial.into_iter().flatten());
        }
        changes
    }

    /// The changes of each of `entries`, items in the results of a [`Transfer`](Self::Transfer).
    fn transfer_changes(
        &self,
        store: &TagManager,
        info: &crate::application::job_manager::TransferUndoInfo,
        entries: &[ArrivedItem<'_>],
        is_move: bool,
    ) -> Vec<Vec<TagKeyChange>> {
        let Self::Transfer {
            dest_dir,
            sources,
            rel_dirs,
            dest_fs,
            ..
        } = self
        else {
            return Vec::new();
        };
        // The scan of the assignment table is once per operation. Looking up again per item would
        // be the number of items × the number of assignments.
        let keys = AssignedKeys::of(store);
        arrived_item_changes(
            store,
            &keys,
            info,
            entries,
            sources,
            is_move,
            |fs| {
                dest_fs
                    .as_ref()
                    .map(|d| is_same_filesystem(fs, d.0.as_ref()))
            },
            |src| {
                let rel = rel_dirs.get(src).map(Vec::as_slice).unwrap_or(&[]);
                Some((dest_dir, rel))
            },
        )
    }

    /// The list of changes and the per-item counts of [`Transfer`](Self::Transfer). Both empty if
    /// there are no results.
    fn resolve_transfer(
        &self,
        store: &TagManager,
        info: Option<&crate::application::job_manager::TransferUndoInfo>,
    ) -> (Vec<TagKeyChange>, Vec<(PathBuf, usize)>) {
        let (
            Self::Transfer {
                is_move, sources, ..
            },
            Some(info),
        ) = (self, info)
        else {
            return (Vec::new(), Vec::new());
        };
        with_removed_sources(store, info, sources, |entries| {
            self.transfer_changes(store, info, entries, *is_move)
        })
    }

    fn resolve_changes(
        &self,
        store: &TagManager,
        success: bool,
        info: Option<&crate::application::job_manager::TransferUndoInfo>,
    ) -> Vec<TagKeyChange> {
        if self.needs_success() && !success {
            return Vec::new();
        }
        // The scan of the assignment table is once per operation. Looking up again per item would
        // be the number of items × the number of assignments.
        let keys = AssignedKeys::of(store);
        match self {
            Self::Transfer { .. } => self.resolve_transfer(store, info).0,
            Self::Duplicate { sources, dest_dirs } => {
                let Some(info) = info else {
                    return Vec::new();
                };
                // A duplicate is a copy (`is_move: false`) and has no hierarchy preservation
                // (`rel_dir`). The destination is per item (`dest_dirs`) — a duplicate from search
                // results can have a different parent per item (#2261).
                with_removed_sources(store, info, sources, |entries| {
                    arrived_item_changes(
                        store,
                        &keys,
                        info,
                        entries,
                        sources,
                        false,
                        |_| None,
                        |src| dest_dirs.get(src).map(|dest_dir| (dest_dir, &[][..])),
                    )
                })
                .0
            }
            Self::Rename { key, new_name, .. } => {
                // If there is a real name given by collision avoidance, use it (#2353). If not, the
                // name at submission.
                let actual = info
                    .and_then(|i| i.items.first())
                    .map(|(_, new)| boundary_name(new))
                    .filter(|name| !name.is_empty());
                let new_name = actual.as_deref().unwrap_or(new_name);
                let Some(to) = renamed_identity_key(key, new_name) else {
                    return Vec::new();
                };
                let changes = subtree_changes(store, keys.under(key), key, &to, true);
                match info {
                    Some(info) => never_carried(info).drop_changes(changes, false),
                    None => changes,
                }
            }
            Self::BatchRename { sources } => batch_rename_changes(store, &keys, sources, info).0,
            Self::Forget { sources } => {
                // **`Ok` is the contract "everything submitted was removed"** (the same rule as
                // `DeleteOutcome::from_progress`). If the results were counted again on success,
                // the tags of items removed through a route that does not carry results would
                // remain. Only on failure is it narrowed to what can be said to have been removed.
                let targets: Vec<&String> = if success {
                    sources.values().collect()
                } else {
                    let Some(info) = info else {
                        return Vec::new();
                    };
                    if info.deleted_src_fs.len() != info.deleted_paths.len() {
                        log::error!(
                            "Tag following: the list of deleted source FSes in the results ({}) does not match the number of deleted items ({}), so it does not follow",
                            info.deleted_src_fs.len(),
                            info.deleted_paths.len()
                        );
                        return Vec::new();
                    }
                    info.deleted_paths
                        .iter()
                        .zip(&info.deleted_src_fs)
                        .filter_map(|(path, fs)| sources.get(fs.0.as_ref(), path))
                        .collect()
                };
                targets
                    .into_iter()
                    .flat_map(|target| forget_subtree(store, &keys, target))
                    .collect()
            }
        }
    }
}

/// The sources that were gone before a move or a rename and that none of its items holds all the same
/// (`TransferUndoInfo::gone_sources`, #3467, #3476). Each item is sent to one place only, so a source
/// that arrived with any of them, as it was restored in time, follows.
pub fn never_carried(info: &crate::application::job_manager::TransferUndoInfo) -> UnarrivedRows {
    UnarrivedRows::new(
        info.gone_sources
            .iter()
            .filter(|gone| gone.arrived_in.is_empty())
            .map(|gone| &gone.item),
    )
}

/// From the results' `(old path, new path)` of a batch rename, builds the list of changes and the
/// counts per item (#2358). The counts have the same order and count as the results, and are 0 for
/// items not in `sources`, etc. The files that were gone before the rename are left out (#3476).
fn batch_rename_changes(
    store: &TagManager,
    keys: &AssignedKeys,
    sources: &HashMap<PathBuf, String>,
    info: Option<&crate::application::job_manager::TransferUndoInfo>,
) -> (Vec<TagKeyChange>, Vec<(PathBuf, usize)>) {
    let outcome = info.map_or(&[][..], |i| i.items.as_slice());
    let gone = info.map(never_carried).unwrap_or_default();
    let mut changes = Vec::new();
    let mut spans = Vec::with_capacity(outcome.len());
    for (old, new) in outcome {
        let before = changes.len();
        if let Some(from) = sources.get(old)
            // The key encodes the name itself, so an encoded one must be decoded first (#3483).
            && let Some(to) = renamed_identity_key(from, &boundary_name(new))
        {
            let moved = subtree_changes(store, keys.under(from), from, &to, true);
            changes.extend(gone.drop_changes(moved, false));
        }
        spans.push((old.clone(), changes.len() - before));
    }
    (changes, spans)
}

/// One item of the results of a transfer, as [`arrived_item_changes`] takes it.
struct ArrivedItem<'a> {
    src: &'a PathBuf,
    dest: &'a Path,
    fs: &'a dyn FileSystem,
    /// What arrived below the item, if the job noted it.
    descendants: Option<&'a [crate::application::job_manager::DescendantLanding]>,
    /// Whether what is below the item counts as arrived only if it is in `descendants` (#3444): the
    /// item landed on an existing one, where the place of a file that did not arrive can hold an
    /// unrelated one.
    only_descendants: bool,
    /// Whether `descendants` has only what landed under another name (`PartialArrival::paired` is
    /// false); the rest arrived under its own.
    has_renamed: bool,
}

/// The loop shared by [`TagFollowPlan::Transfer`] / [`TagFollowPlan::Duplicate`] that builds the
/// changes that move / copy by building the destination key from the results' `(source, product)`
/// pairs (#2261).
///
/// The two differ **only in how the destination is looked up** — `Transfer` uses the same
/// `dest_dir` for all items, and `Duplicate` can have a different destination per item (source
/// boundary path). Before it was cut out here, the same loop was duplicated in two places, and
/// every time the length check of `item_src_fs`, the restoration of the source key of expansion
/// ([`descended_source_key`]) or the call of `transferred_identity_key` grew by one, it had to be
/// fixed twice.
///
/// `dest_dir_for` returns `(destination location, rel_dir segment list)` from the source's boundary
/// path. An item for which it returned `None` cannot derive a destination and is out of scope (such
/// as an item not in `dest_dirs` for a duplicate).
///
/// `landed_natively` returns, as seen from the source FS, whether the item's result destination is
/// the landing of a native transfer (`Some(true)`) or of a streaming transfer (`Some(false)`).
/// `None` if it cannot be distinguished (a plan or duplicate that does not hold a destination FS).
/// What is decided is **only whether the source FS and the destination FS are the same instance**,
/// and `supports_native_transfer` in the job's route selection (`use_native_transfer`) is not
/// looked at. The two coincide because this predicate takes effect only when the destination is
/// MEGA (which always has `supports_native_transfer = true`) — destinations other than MEGA are
/// built by the conventional rules, so the result does not change with the value of the predicate.
///
/// - Native and move (#2755): builds the destination key with [`natively_moved_identity_key`], and
///   moves what is under it by prefix (`m` does not change the handle).
/// - Streaming (#2763): the job records with the handle of the node that wrote the results
///   (`landed_identity`). Both the apex and what is under it are new handles, so they cannot be
///   built by prefix — [`streamed_into_handles_changes`].
///
/// One list per entry, in the same order; empty for an out-of-scope item.
#[allow(clippy::too_many_arguments)]
fn arrived_item_changes<'a>(
    store: &TagManager,
    keys: &AssignedKeys,
    info: &crate::application::job_manager::TransferUndoInfo,
    entries: &[ArrivedItem<'_>],
    sources: &TagSourceKeys,
    is_move: bool,
    landed_natively: impl Fn(&dyn FileSystem) -> Option<bool>,
    dest_dir_for: impl Fn(&Path) -> Option<(&'a VirtualPath, &'a [String])>,
) -> Vec<Vec<TagKeyChange>> {
    // The rows that did not arrive, per source file system (normally one). A source that was gone
    // before the transfer leaves no row, so the ones the job found by asking are added (#3466). One
    // that was restored in time for some of the items is looked at for each item.
    let (restored, gone): (Vec<_>, Vec<_>) = info
        .gone_sources
        .iter()
        .partition(|gone| !gone.arrived_in.is_empty());
    let restored: Vec<_> = restored
        .into_iter()
        .map(|gone| (gone, UnarrivedRows::new([&gone.item])))
        .collect();
    let mut unarrived: Vec<(
        &dyn FileSystem,
        Vec<&crate::application::job_manager::UnarrivedItem>,
    )> = Vec::new();
    for item in info
        .unarrived
        .iter()
        .chain(gone.into_iter().map(|gone| &gone.item))
    {
        match unarrived
            .iter_mut()
            .find(|(f, _)| is_same_filesystem(*f, item.fs.0.as_ref()))
        {
            Some((_, items)) => items.push(item),
            None => unarrived.push((item.fs.0.as_ref(), vec![item])),
        }
    }
    let unarrived: Vec<(&dyn FileSystem, UnarrivedRows)> = unarrived
        .into_iter()
        .map(|(fs, items)| (fs, UnarrivedRows::new(items)))
        .collect();
    let item_changes = |entry: &ArrivedItem<'_>| {
        let (src, dest, fs) = (entry.src, entry.dest, entry.fs);
        let from = match sources.get(fs, src) {
            Some(from) => from.clone(),
            // An item that was split into children by expansion (#1984 / #1439). The source key is
            // rebuilt from the placement. One that cannot be derived (the list carried the
            // location, etc.) is out of scope.
            None => descended_source_key(sources, fs, &info.descended_placements, src)?,
        };
        // An item whose destination cannot be derived (such as one not in `dest_dirs` for a
        // duplicate) is out of scope.
        let (dest_dir, rel) = dest_dir_for(src)?;
        // In a move where the source remains (this top-level item is in `retained_sources`: a
        // converted item, or one not removed by the deletion of the source), it is copied, moving
        // neither the apex nor what is under it (#2543). The entity is still at the source, so
        // moving would strip the tag from the entity that remains. Not decided by the job-wide flag
        // — an item actually removed by the same move would also become a copy, and the assignment
        // of the removed item would become a leftover of the old key. The matching is by the pair
        // `(source FS, boundary path)` — if the same path of different connection destinations is
        // moved at the same time in the cross-cutting aggregate list, the path alone would make
        // even the removed side remain (PR#2547 review).
        let item_is_move = is_move && !info.is_source_retained(fs, src);
        let native = landed_natively(fs);
        if names_by_identity(dest_dir) && native == Some(false) {
            return Some(streamed_into_handles_changes(
                store,
                &from,
                src,
                dest,
                dest_dir,
                entry.descendants,
                item_is_move,
            ));
        }
        // The destination's identity key cannot be derived (a flat-ID cloud). A native move within
        // the same FS returns the real destination as a handle (#2755), so it is built by a
        // dedicated rule.
        let to = if item_is_move && native == Some(true) {
            natively_moved_identity_key(dest_dir, rel, dest)?
        } else {
            transferred_identity_key(dest_dir, rel, dest)?
        };
        // For a MEGA source (#2764), the segments of a child's key are handles and cannot be
        // replaced by prefix with the segments of the destination's name (it would become a
        // nonexistent key `…/Top/<handle>`). Only the apex's key is moved, and children are built
        // from the recorded landings below. Routes where the destination is MEGA are handled by the
        // one above (streaming) and native move (the handle does not change so the prefix is
        // correct).
        let from_by_identity =
            names_by_identity(&VirtualPath::from_string(&from)) && !names_by_identity(dest_dir);
        let mut changes = if from_by_identity {
            subtree_changes(store, [&from], &from, &to, item_is_move)
        } else {
            // The items under this one that did not arrive keep their tags (#3403): a folder
            // merged into an existing one is reported as one carried item even when the user
            // skipped some of its files, and moving or copying their tags would put them on the
            // unrelated file of the same name at the destination.
            let mut skipped: Vec<&UnarrivedRows> = unarrived
                .iter()
                .filter(|(f, _)| is_same_filesystem(*f, fs))
                .map(|(_, rows)| rows)
                .collect();
            skipped.extend(
                restored
                    .iter()
                    .filter(|(gone, _)| {
                        gone.is_missing_in(dest) && is_same_filesystem(gone.item.fs.0.as_ref(), fs)
                    })
                    .map(|(_, row)| row),
            );
            let arrived = keys
                .under(&from)
                .filter(|key| !skipped.iter().any(|rows| rows.covers(key)));
            subtree_changes(store, arrived, &from, &to, item_is_move)
        };
        // With a flat-ID source, the keys of children are not under `from`, and the prefix above
        // does not pick them up (#2531). The key is built per child from the landings of the
        // descendants the job recorded as it descended. Children of a path-type source were already
        // picked up above, so adding them here would double.
        //
        // A flat-ID key has nothing under it, so a child looks only at the assignments of its own
        // key. If all keys of the assignment table were scanned per child, it would be the number
        // of descendants × the number of assignments.
        if is_flat_id_key(&from) || from_by_identity {
            for child in entry.descendants.into_iter().flatten() {
                let child_from = if from_by_identity {
                    match descendant_source_key(&from, src, &child.src) {
                        Some(key) => key,
                        None => continue,
                    }
                } else {
                    VirtualPath::from_string(&child.src.to_string_lossy()).to_canonical_url()
                };
                let tags = store.assigned_ids(&child_from);
                if tags.is_empty() {
                    continue;
                }
                let child_rel: Vec<String> = rel.iter().chain(&child.rel_dir).cloned().collect();
                let Some(child_to) = transferred_identity_key(dest_dir, &child_rel, &child.dest)
                else {
                    continue;
                };
                changes.push(if item_is_move {
                    TagKeyChange::Moved {
                        from: child_from,
                        to: child_to,
                        tags,
                    }
                } else {
                    TagKeyChange::Copied { to: child_to, tags }
                });
            }
        } else if entry.only_descendants || entry.has_renamed {
            // The folder was there before, so the place of a file that did not arrive can hold an
            // unrelated one; or a file met another one of the transfer and has a new name (#3444).
            let top = VirtualPath::from_string(&to).fs_boundary_path();
            let item = CarriedItem {
                sent: src,
                planned: &top,
                actual: &top,
                arrived: entry.descendants.unwrap_or_default(),
                previous: &[],
                only_renamed: !entry.only_descendants,
            };
            let side = if item_is_move {
                LandingSide::MovedTo
            } else {
                LandingSide::Copied
            };
            changes = arrived_changes(&changes, &item, side, &info.exact_sent_dirs);
        }
        Some(changes)
    };
    entries
        .iter()
        .map(|entry| item_changes(entry).unwrap_or_default())
        .collect()
}

/// The list of changes of the items in the results (`resolve` builds one list per item), with those
/// of the removed source folders ([`removed_source_forgets`]) added to the items they go with.
///
/// The second element is the number of changes per item `(source, count)` (#2496). The convention
/// is the same as [`batch_rename_changes`] — the same order and count as the results, and 0 for
/// out-of-scope items. Empty when the results' lists are broken and it does not follow.
fn with_removed_sources(
    store: &TagManager,
    info: &crate::application::job_manager::TransferUndoInfo,
    sources: &TagSourceKeys,
    resolve: impl FnOnce(&[ArrivedItem<'_>]) -> Vec<Vec<TagKeyChange>>,
) -> (Vec<TagKeyChange>, Vec<(PathBuf, usize)>) {
    if info.item_src_fs.len() != info.items.len() {
        log::error!(
            "Tag following: the list of source FSes in the results ({}) does not match the number of items ({}), so it does not follow",
            info.item_src_fs.len(),
            info.items.len()
        );
        return (Vec::new(), Vec::new());
    }
    let merged_index = info.merged_index();
    let entries: Vec<ArrivedItem> = info
        .items
        .iter()
        .zip(&info.item_src_fs)
        .map(|((src, dest), fs)| {
            let merged = merged_index.of(fs.0.as_ref(), src);
            // A folder created anew whose children met one another has only the renamed ones
            // noted (#3451).
            let renamed = info.renamed_below.get(src).filter(|_| merged.is_none());
            ArrivedItem {
                src,
                dest,
                fs: fs.0.as_ref(),
                descendants: merged
                    .map(|m| &m.descendants)
                    .or_else(|| info.descendant_items.get(src))
                    .or(renamed)
                    .map(Vec::as_slice),
                only_descendants: merged.is_some_and(|m| !m.whole),
                has_renamed: renamed.is_some_and(|r| !r.is_empty()),
            }
        })
        .collect();
    let mut removed = removed_source_forgets(store, info, sources).anchored;
    let mut changes = Vec::new();
    let mut spans = Vec::with_capacity(info.items.len());
    for (i, ((src, _), own)) in info.items.iter().zip(resolve(&entries)).enumerate() {
        let before = changes.len();
        changes.extend(own);
        if let Some(forgets) = removed.remove(&i) {
            changes.extend(forgets);
        }
        spans.push((src.clone(), changes.len() - before));
    }
    (changes, spans)
}

/// The result of [`removed_source_forgets`].
struct RemovedSourceForgets {
    /// The number of an item in the results → the changes to add to that item's span.
    anchored: HashMap<usize, Vec<TagKeyChange>>,
    /// Changes for folders that no item passes under. Not put in the record.
    unanchored: Vec<TagKeyChange>,
}

/// Builds, per **which item's span to add it to**, the changes that drop the assignments of the
/// source folders removed by the cleanup of a move (#2029) (#2784).
///
/// A folder is not a recorded item (what descent aggregation and lift carry is what is under it),
/// so unless dropped here, a key with no entity remains as a leftover. What is dropped is **exactly
/// the folder's key** — what is under it is already moved as items (`Moved`), or if it remained,
/// the cleanup fails and does not come here.
///
/// The spans (`tag_spans`, #2496) are 1-to-1 with the results' items, and if the total does not
/// match the length of the list of changes, the record loses its boundaries. So the same change is
/// added one at a time to the spans of **all items that were under that folder** — if **any one**
/// of what is under it returns by a partial Undo, the revert transfer recreates the folder
/// (`ensure_dest_subdir`), so the cancellation of that item's span returns the tag (if added to
/// only one item, when that item is "Skip"ped and only another child is returned, the tag would not
/// return to the recreated parent. PR#2793 review P2). Applying it repeatedly gives the same result
/// (both dropping and returning are idempotent). A folder that no item passes under (originally
/// empty, or the list carried the location and its place cannot be derived) is not recreated by
/// Undo, so if put in the record, the cancellation (`Copied`) would return tags to a key with no
/// entity and regenerate a leftover. Those are separated into `unanchored` and applied only in the
/// forward direction ([`TagFollowPlan::unrecorded_changes`]).
fn removed_source_forgets(
    store: &TagManager,
    info: &crate::application::job_manager::TransferUndoInfo,
    sources: &TagSourceKeys,
) -> RemovedSourceForgets {
    let mut out = RemovedSourceForgets {
        anchored: HashMap::new(),
        unanchored: Vec::new(),
    };
    if info.item_src_fs.len() != info.items.len() {
        return out; // The results' lists are broken (`with_removed_sources` does not follow).
    }
    for removed in &info.removed_sources {
        let Some(key) = removed_source_key(sources, removed) else {
            continue;
        };
        let tags = store.assigned_ids(&key);
        if tags.is_empty() {
            continue;
        }
        let change = TagKeyChange::Forgotten { key, tags };
        let under: Vec<usize> = info
            .items
            .iter()
            .zip(&info.item_src_fs)
            .enumerate()
            .filter(|(_, ((src, _), fs))| {
                is_same_filesystem(fs.0.as_ref(), removed.fs.0.as_ref())
                    && info
                        .descended_placements
                        .get(src)
                        .is_some_and(|p| placed_under(p, removed))
            })
            .map(|(i, _)| i)
            .collect();
        if under.is_empty() {
            out.unanchored.push(change);
            continue;
        }
        for i in under {
            out.anchored.entry(i).or_default().push(change.clone());
        }
    }
    out
}

/// Whether the placement `p` of an expanded item was under the removed folder `removed` (#2784).
///
/// If it is the starting point (`sub_dirs` is empty), it is under it merely by having been expanded
/// from the same top-level item. If it is a subfolder, its place at the source (the 2nd and later
/// of `origin.rel_dir`; the first is the starting point's own real name) begins with `sub_dirs` —
/// an item whose `origin` cannot be derived (the list carried the location, etc.) cannot be said to
/// be under it.
fn placed_under(
    p: &DescendedPlacement,
    removed: &crate::application::job_manager::RemovedSource,
) -> bool {
    if p.top_src != removed.top_src {
        return false;
    }
    if removed.sub_dirs.is_empty() {
        return true;
    }
    p.origin
        .as_ref()
        .and_then(|o| o.rel_dir.get(1..))
        .is_some_and(|rel| rel.starts_with(&removed.sub_dirs))
}

/// The identity key of a removed source folder (#2784). `None` if it cannot be derived.
///
/// The apex (`top_src`) key is looked up from the table at submission. How children are built
/// follows the same split as [`descended_source_key`] — for flat IDs it is that folder's own
/// boundary path, for MEGA the segments relative to the apex (handles), and for path types the real
/// names (`sub_dirs`) are strung onto the apex's key.
fn removed_source_key(
    sources: &TagSourceKeys,
    removed: &crate::application::job_manager::RemovedSource,
) -> Option<String> {
    let top_key = sources.get(removed.fs.0.as_ref(), &removed.top_src)?;
    if removed.sub_dirs.is_empty() {
        return Some(top_key.clone());
    }
    if is_flat_id_key(top_key) {
        return Some(VirtualPath::from_string(&removed.path.to_string_lossy()).to_canonical_url());
    }
    if names_by_identity(&VirtualPath::from_string(top_key)) {
        return descendant_source_key(top_key, &removed.top_src, &removed.path);
    }
    let mut target = VirtualPath::from_string(top_key);
    for seg in &removed.sub_dirs {
        target = target.join(seg)?;
    }
    Some(target.to_canonical_url())
}

/// The list of changes for one item carried by streaming from another FS to a destination whose
/// boundary-path segments are identity (MEGA) (#2763).
///
/// The job records the landings of the apex and what is under it by the boundary path of the node
/// that was written (`/<chain>/<new handle>`) (`landed_identity`). Both the apex and what is under
/// it are new handles, so the prefix replacement of [`subtree_changes`] (`…/<apex handle>/x.txt`)
/// would give a nonexistent key. The apex is built from the results' landing, and what is under it
/// from the recorded landings (`descendants`), one at a time.
///
/// The source key of what is under it is, for a flat-ID source, the child's boundary path itself
/// (#2531); otherwise the apex's key strung with the segments of the child's boundary path relative
/// to it ([`descendant_source_key`]). An item whose landing's end is not in the form of a handle
/// (could not be looked up again) is not followed.
fn streamed_into_handles_changes(
    store: &TagManager,
    from: &str,
    src: &Path,
    dest: &Path,
    dest_dir: &VirtualPath,
    descendants: Option<&[crate::application::job_manager::DescendantLanding]>,
    is_move: bool,
) -> Vec<TagKeyChange> {
    let mut changes = Vec::new();
    let mut push = |from_key: String, landed: &Path| {
        let Some(to) = natively_moved_identity_key(dest_dir, &[], landed) else {
            return;
        };
        let tags = store.assigned_ids(&from_key);
        if tags.is_empty() {
            return;
        }
        changes.push(if is_move {
            TagKeyChange::Moved {
                from: from_key,
                to,
                tags,
            }
        } else {
            TagKeyChange::Copied { to, tags }
        });
    };
    push(from.to_string(), dest);
    let flat = is_flat_id_key(from);
    for child in descendants.into_iter().flatten() {
        let child_from = if flat {
            VirtualPath::from_string(&child.src.to_string_lossy()).to_canonical_url()
        } else {
            match descendant_source_key(from, src, &child.src) {
                Some(key) => key,
                None => continue,
            }
        };
        push(child_from, &child.dest);
    }
    changes
}

/// The child's key made by stringing onto the apex's key `top_key` the segments of the child's
/// boundary path `child` relative to `top` (#2763). `None` if `child` is not under `top`.
///
/// For path-type FSes and MEGA sources, the segments of the boundary path become the segments of
/// the key as they are (names, handles). The encoding is left to the key construction
/// ([`VirtualPath::join`]).
fn descendant_source_key(top_key: &str, top: &Path, child: &Path) -> Option<String> {
    let segments = |p: &Path| -> Vec<String> {
        p.to_string_lossy()
            .split(['/', '\\'])
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    };
    let top = segments(top);
    let child = segments(child);
    let rest = child.strip_prefix(top.as_slice())?;
    if rest.is_empty() {
        return None;
    }
    let mut key = VirtualPath::from_string(top_key);
    for seg in rest {
        key = key.join(seg)?;
    }
    Some(key.to_canonical_url())
}

/// Builds the source key of an item that was split into children by expansion (`Descend::Flatten` /
/// `Descend::Lift`) from the table at submission (`sources`) and the placement at expansion
/// (`descended`) (PR#2070 review). `None` if it cannot be derived.
///
/// `src` is the source of the results (`outcome`) — not the submitted item itself, but the FS
/// boundary path of a child after expansion. Its placement is looked up in `descended` and tied to
/// the key at submission by [`DescendedPlacement::top_src`]. For a path-type source, the real names
/// of `origin` are strung onto the apex's key. For a flat-ID source it is the child's boundary path
/// itself, and for a MEGA source the segments of the child's boundary path relative to it (handles)
/// are strung onto the apex's key (#2780) — these two do not look at `origin`.
///
/// The key of `descended` is the child's boundary path, and children with the same path from
/// different connection destinations are overwritten into one. Even so, the key that is derived is
/// correct — the contents of `DescendedPlacement` (the list of real names of `origin`, `dest_name`
/// / `dest_rel_dir`, `top_src`) are decided only by the structure of the boundary path and the
/// container before expansion (the cross-cutting aggregate always uses `Flat`), so the same path
/// gives the same contents, and looking up `top_src` in the table by the source FS gives a per-host
/// child key (#2073).
fn descended_source_key(
    sources: &TagSourceKeys,
    fs: &dyn FileSystem,
    descended: &HashMap<PathBuf, DescendedPlacement>,
    src: &Path,
) -> Option<String> {
    let placement = descended.get(src)?;
    let top_key = sources.get(fs, &placement.top_src)?;
    if is_flat_id_key(top_key) {
        // For a flat-ID cloud, the child's own boundary path (the `gdrive://{id}` form) already
        // points to that item itself. There is no need to string ancestors (the same rule as
        // [`identity_key_of`]). **`origin` is not looked at** — Google Drive can put `/` in a name,
        // so there are children for which `origin_of` returns `None`, but the key is settled
        // regardless of the name (PR#2070 re-review).
        //
        // [`identity_key_of`]: crate::application::navigator::identity_key_of
        return Some(VirtualPath::from_string(&src.to_string_lossy()).to_canonical_url());
    }
    if names_by_identity(&VirtualPath::from_string(top_key)) {
        // For MEGA (#2780), the segments of the key are handles, and stringing the real names of
        // `origin` would give a nonexistent key (`…/<apex>/S/b.txt`). The child's boundary path is
        // already a chain of handles, so the segments relative to the apex are strung onto the
        // apex's key. It is settled regardless of the name, so `origin` is not looked at.
        return descendant_source_key(top_key, &placement.top_src, src);
    }
    let origin = placement.origin.as_ref()?;
    // The first of `origin.rel_dir` is the real name of the top-level item itself — `top_key`
    // already points to that item, so skip it and continue with the 2nd and later segments and
    // `origin.name`.
    let mut target = VirtualPath::from_string(top_key);
    for seg in origin.rel_dir.iter().skip(1) {
        target = target.join(seg)?;
    }
    Some(target.join(&origin.name)?.to_canonical_url())
}

/// Whether `key` is the key of a flat-ID cloud (Google Drive / Box / pCloud). The key is the item's
/// own ID, and the key of a child is not under the parent's key.
fn is_flat_id_key(key: &str) -> bool {
    flat_id_scheme(&VirtualPath::from_string(key)).is_some()
}

/// All the keys of the assignment table, sorted, so that those of one item are found without going
/// through the others: 10,000 items and 10,000 keys would be 100,000,000 comparisons on the UI thread
/// (#3492).
struct AssignedKeys(Vec<String>);

impl AssignedKeys {
    fn of(store: &TagManager) -> Self {
        let mut keys = store.assigned_keys();
        keys.sort_unstable();
        Self(keys)
    }

    /// The keys at or under `top` (the same as `is_key_at_or_under`). `top` itself is apart from
    /// those under it: `top-2` and `top.txt` sort between them.
    fn under(&self, top: &str) -> impl Iterator<Item = &String> {
        let own = self.0.binary_search_by(|key| key.as_str().cmp(top)).ok();
        let below = format!("{top}/");
        let start = self.0.partition_point(|key| *key < below);
        own.map(|at| &self.0[at]).into_iter().chain(
            self.0[start..]
                .iter()
                .take_while(move |key| key.starts_with(&below)),
        )
    }
}

/// Builds the changes that move (`is_move`) / copy the assignments of `from` and what is under it
/// to under `to`.
///
/// `keys` are those at or under `from` ([`AssignedKeys::under`]). Empty if neither `from` nor what is
/// under it has assignments.
fn subtree_changes<'a>(
    store: &TagManager,
    keys: impl IntoIterator<Item = &'a String>,
    from: &str,
    to: &str,
    is_move: bool,
) -> Vec<TagKeyChange> {
    if from == to {
        return Vec::new(); // A transfer to the same place (the name does not change either). There is nothing to move.
    }
    keys.into_iter()
        .filter_map(|key| {
            let dest = rebase_identity_key(key, from, to)?;
            let tags = store.assigned_ids(key);
            if tags.is_empty() {
                return None;
            }
            Some(if is_move {
                TagKeyChange::Moved {
                    from: key.clone(),
                    to: dest,
                    tags,
                }
            } else {
                TagKeyChange::Copied { to: dest, tags }
            })
        })
        .collect()
}

/// Builds the changes that drop the assignments of `target` and what is under it.
fn forget_subtree(store: &TagManager, keys: &AssignedKeys, target: &str) -> Vec<TagKeyChange> {
    keys.under(target)
        .filter_map(|key| {
            let tags = store.assigned_ids(key);
            (!tags.is_empty()).then(|| TagKeyChange::Forgotten {
                key: key.clone(),
                tags,
            })
        })
        .collect()
}

/// Builds a table of "FS boundary path → identity key" from the list of source items (#1319).
///
/// It can be used only for **lists whose row values have not dropped to the boundary form**
/// (extraction from an archive, duplicate, single/batch rename) and `None` = an external local path
/// (external drop, `CF_HDROP`, retry from the completion list). **Routes that drop to the boundary
/// form** (a transfer / deletion that goes through `selection_transfer_sources`, a tree-derived
/// clipboard / bookmark transfer) do not use this but use `TagController::transfer_tag_keys` — it
/// cannot be restored from the dropped value (#2069).
///
/// `entries` is `(FS boundary path, display name)`. Build it from **the same list of items as is
/// passed to the job** — looking up the list's `FileItem` separately would derive twice from the
/// same material and only one of them would go stale (#1645). Items whose key cannot be derived
/// (under a section heading, etc.) are dropped.
///
/// `current` is `None` for sources that do not go through the app's list (external drop, the
/// clipboard's `CF_HDROP`). The item path itself is interpreted as the location — these are local
/// physical paths, so it gives the same key as when going through a list.
pub fn source_keys<'a>(
    current: Option<&VirtualPath>,
    entries: impl IntoIterator<Item = (&'a Path, &'a str)>,
) -> HashMap<PathBuf, String> {
    entries
        .into_iter()
        .filter_map(|(path, name)| Some((path.to_path_buf(), source_key(current, name, path)?)))
        .collect()
}

/// Builds a table of `(source FS, boundary path) → identity key` from the list of source items
/// (#2073). The same derivation as [`source_keys`], a version that attaches the FS as the key.
///
/// It is used where [`source_keys`] is, lists whose row values have not dropped to the boundary
/// form (external drop, extraction from an archive, etc.). Routes that drop to the boundary form
/// use `TagController::transfer_tag_keys`.
pub fn source_keys_of<'a>(
    current: Option<&VirtualPath>,
    entries: impl IntoIterator<Item = (&'a Arc<dyn FileSystem>, &'a Path, &'a str)>,
) -> TagSourceKeys {
    let mut table = TagSourceKeys::default();
    for (fs, path, name) in entries {
        if let Some(key) = source_key(current, name, path) {
            table.insert(fs, path.to_path_buf(), key);
        }
    }
    table
}

/// The identity key of one source item. The derivation shared by [`source_keys`] /
/// [`source_keys_of`] (#2073).
///
/// `current` is `None` for sources that do not go through the app's list (external drop, the
/// clipboard's `CF_HDROP`). The item path itself is interpreted as the location — these are local
/// physical paths, so it gives the same key as when going through a list.
fn source_key(current: Option<&VirtualPath>, name: &str, path: &Path) -> Option<String> {
    match current {
        Some(listing) => crate::application::navigator::identity_key_of(listing, name, path),
        None => Some(VirtualPath::from_string(&path.to_string_lossy()).to_canonical_url()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::job_manager::{SourceFs, TransferUndoInfo};
    use crate::domain::tag::TagColor;

    fn physical(p: &str) -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(p))
    }

    fn url(p: &str) -> String {
        physical(p).to_canonical_url()
    }

    /// A mock FS for one source. It is identified by the address of the `Arc`, so create a new one
    /// for each test and each FS (only places that reuse the same variable become "the same FS").
    fn mock_fs() -> Arc<dyn FileSystem> {
        Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]))
    }

    /// A store with 2 tags defined and the first tag attached to each key of `assignments`.
    fn store_with(assigned: &[&str]) -> (TagManager, TagId, TagId) {
        let store = TagManager::new();
        let red = store.create("作業中", TagColor::Red).id;
        let blue = store.create("あとで読む", TagColor::Blue).id;
        for key in assigned {
            store.assign_all(key, std::slice::from_ref(&red));
        }
        (store, red, blue)
    }

    /// A transfer plan for a single FS (most tests are fine with this. Cases that cross FSes are
    /// built directly).
    fn transfer(
        fs: &Arc<dyn FileSystem>,
        is_move: bool,
        dest: &str,
        srcs: &[(&str, &str)],
    ) -> TagFollowPlan {
        TagFollowPlan::Transfer {
            dest_fs: None,
            is_move,
            dest_dir: physical(dest),
            sources: TagSourceKeys::single_fs(
                fs.clone(),
                srcs.iter()
                    .map(|(path, key)| (PathBuf::from(*path), (*key).to_string()))
                    .collect(),
            ),
            rel_dirs: HashMap::new(),
        }
    }

    /// Builds a plan for permanent deletion. `entries` is `(FS boundary path, identity key)`, a
    /// single FS.
    fn forget(fs: &Arc<dyn FileSystem>, entries: &[(&str, &str)]) -> TagFollowPlan {
        TagFollowPlan::Forget {
            sources: TagSourceKeys::single_fs(
                fs.clone(),
                entries
                    .iter()
                    .map(|(path, key)| (PathBuf::from(*path), (*key).to_string()))
                    .collect(),
            ),
        }
    }

    /// The skeleton of `TransferUndoInfo`. Pass only the fields the tests care about (`items` /
    /// `item_src_fs` / `deleted_paths` / `deleted_src_fs` / `descended_placements`) and leave the
    /// others at their defaults (`clean: true`; the other things that do not depend on success are
    /// `false` / empty).
    fn info(
        items: Vec<(PathBuf, PathBuf)>,
        item_src_fs: Vec<SourceFs>,
        deleted: Vec<PathBuf>,
        deleted_src_fs: Vec<SourceFs>,
        descended: HashMap<PathBuf, DescendedPlacement>,
    ) -> TransferUndoInfo {
        TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items,
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            acl_snapshots: Vec::new(),
            descended_placements: descended,
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs,
            deleted_src_fs,
            deleted_paths: deleted,
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        }
    }

    /// Results of a transfer with a single FS and a single item. Many tests have this shape.
    fn transfer_info(fs: &Arc<dyn FileSystem>, src: &str, dest: &str) -> TransferUndoInfo {
        info(
            vec![(PathBuf::from(src), PathBuf::from(dest))],
            vec![SourceFs(fs.clone())],
            Vec::new(),
            Vec::new(),
            HashMap::new(),
        )
    }

    /// A transfer plan to MEGA. Passing `dest_fs` makes it follow native landings (#2755).
    fn mega_transfer(
        src_fs: &Arc<dyn FileSystem>,
        dest_fs: Option<&Arc<dyn FileSystem>>,
        is_move: bool,
        src_key: &str,
    ) -> TagFollowPlan {
        TagFollowPlan::Transfer {
            is_move,
            dest_dir: VirtualPath::from_string("mega://me@example.com/DIRB0002"),
            sources: TagSourceKeys::single_fs(
                src_fs.clone(),
                [(PathBuf::from("/DIRA0001/SUBC0003"), src_key.to_string())].into(),
            ),
            rel_dirs: HashMap::new(),
            dest_fs: dest_fs.map(|d| SourceFs(d.clone())),
        }
    }

    const MEGA_SUB: &str = "mega://me@example.com/DIRA0001/SUBC0003";

    /// A MEGA move within the same FS moves the tags of the apex and what is under it to the actual
    /// destination whose handle does not change (#2755).
    #[test]
    fn a_native_mega_move_moves_the_tag_and_its_descendants() {
        let child = format!("{MEGA_SUB}/FILE0002");
        let (store, red, _) = store_with(&[MEGA_SUB, &child]);
        let fs = mock_fs();
        let plan = mega_transfer(&fs, Some(&fs), true, MEGA_SUB);
        let info = transfer_info(&fs, "/DIRA0001/SUBC0003", "/DIRB0002/SUBC0003");

        let changes = plan.resolve(&store, true, Some(&info));

        let new_sub = "mega://me@example.com/DIRB0002/SUBC0003";
        assert_eq!(changes.len(), 2, "{changes:?}");
        assert!(changes.contains(&TagKeyChange::Moved {
            from: MEGA_SUB.to_string(),
            to: new_sub.to_string(),
            tags: vec![red.clone()],
        }));
        assert!(changes.contains(&TagKeyChange::Moved {
            from: child,
            to: format!("{new_sub}/FILE0002"),
            tags: vec![red],
        }));
    }

    /// #3471: a file below a folder moved within MEGA that is in the Rubbish Bin keeps its tag at the
    /// source, where the application restores it once the folder is back; the folder and the file that
    /// is there take theirs along. Fails when: the gone file is moved by prefix with the rest.
    #[test]
    fn a_native_mega_move_leaves_the_tag_of_a_gone_file() {
        let (there, gone) = (
            format!("{MEGA_SUB}/FILE0002"),
            format!("{MEGA_SUB}/FILE0009"),
        );
        let (store, red, _) = store_with(&[MEGA_SUB, &there, &gone]);
        let fs = mock_fs();
        let plan = mega_transfer(&fs, Some(&fs), true, MEGA_SUB);
        let mut info = transfer_info(&fs, "/DIRA0001/SUBC0003", "/DIRB0002/SUBC0003");
        info.gone_sources = vec![crate::application::job_manager::GoneSource {
            item: unarrived_item(&fs, "/DIRA0001/SUBC0003/FILE0009", true),
            arrived_in: Vec::new(),
        }];

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert_eq!(store.assigned_ids(&gone), vec![red.clone()]);
        assert!(store.assigned_ids(&there).is_empty());
        let mut keys = store.assigned_keys();
        keys.sort();
        let mut want = vec![
            gone,
            format!("{MEGA_DEST}/SUBC0003"),
            format!("{MEGA_DEST}/SUBC0003/FILE0002"),
        ];
        want.sort();
        assert_eq!(keys, want);
    }

    /// The results of a streaming landing are the handle of the node written (#2763). Results that
    /// could not be looked up again and whose end stayed in the form of a name are not followed —
    /// `/<chain>/report.txt` would be a nonexistent key.
    #[test]
    fn a_streamed_landing_left_as_a_name_is_not_followed() {
        let (store, _, _) = store_with(&[MEGA_SUB]);
        let src_fs = mock_fs();
        let dest_fs = mock_fs();
        let plan = mega_transfer(&src_fs, Some(&dest_fs), true, MEGA_SUB);
        let info = transfer_info(&src_fs, "/DIRA0001/SUBC0003", "/DIRB0002/report.txt");

        assert!(plan.resolve(&store, true, Some(&info)).is_empty());
    }

    const MEGA_DEST: &str = "mega://me@example.com/DIRB0002";

    /// A transfer plan from an arbitrary source (`src_path` → `src_key`) to MEGA's `DIRB0002`
    /// (#2763).
    fn into_mega(
        src_fs: &Arc<dyn FileSystem>,
        dest_fs: &Arc<dyn FileSystem>,
        is_move: bool,
        src_path: &str,
        src_key: &str,
    ) -> TagFollowPlan {
        TagFollowPlan::Transfer {
            is_move,
            dest_dir: VirtualPath::from_string(MEGA_DEST),
            sources: TagSourceKeys::single_fs(
                src_fs.clone(),
                [(PathBuf::from(src_path), src_key.to_string())].into(),
            ),
            rel_dirs: HashMap::new(),
            dest_fs: Some(SourceFs(dest_fs.clone())),
        }
    }

    /// #3468: a copy to a flat-ID cloud follows no tag, so its record has none for a Redo to put on a
    /// file that is gone. MEGA is the only destination that goes by identity and follows. Fails when: a
    /// flat-ID destination begins to follow; its Redo has to be looked at then.
    #[test]
    fn a_copy_to_a_flat_id_cloud_records_no_tag() {
        let top = url(r"C:\work\dir");
        let child = url(r"C:\work\dir\a.txt");
        let (store, _, _) = store_with(&[&top, &child]);
        for (dir, top_id, child_id, followed) in [
            (
                "gdrive://root:Drive/parent:P",
                "gdrive://newtop",
                "gdrive://newfile",
                0,
            ),
            ("box://0:Box/11:P", "box://22", "box://33", 0),
            ("pcloud://0:pCloud/d11:P", "pcloud://d22", "pcloud://f33", 0),
            (
                MEGA_DEST,
                "/DIRB0002/NEWDIR01",
                "/DIRB0002/NEWDIR01/NEWFIL01",
                2,
            ),
        ] {
            let (src_fs, dest_fs) = (mock_fs(), mock_fs());
            let mut plan = into_mega(&src_fs, &dest_fs, false, r"C:\work\dir", &top);
            if let TagFollowPlan::Transfer { dest_dir, .. } = &mut plan {
                *dest_dir = VirtualPath::from_string(dir);
            }
            let mut info = transfer_info(&src_fs, r"C:\work\dir", top_id);
            info.descendant_items = HashMap::from([(
                PathBuf::from(r"C:\work\dir"),
                vec![descendant(r"C:\work\dir\a.txt", child_id, &["dir"])],
            )]);
            let changes = plan.resolve(&store, true, Some(&info));
            assert_eq!(changes.len(), followed, "{dir}: {changes:?}");
        }
    }

    /// An item carried from MEGA of a different FS instance moves both the apex and what is under
    /// it to the landings the job recorded (new handles) (#2763). What is under it is built from
    /// the recorded landings, not by prefix replacement. Fails when: it does not follow the apex /
    /// it moves what is under it to a nonexistent key `<new apex>/<old handle>`.
    #[test]
    fn a_mega_move_from_another_fs_instance_follows_the_landed_handles() {
        let child = format!("{MEGA_SUB}/FILE0002");
        let (store, red, _) = store_with(&[MEGA_SUB, &child]);
        let src_fs = mock_fs();
        let dest_fs = mock_fs();
        let plan = mega_transfer(&src_fs, Some(&dest_fs), true, MEGA_SUB);
        let mut info = transfer_info(&src_fs, "/DIRA0001/SUBC0003", "/DIRB0002/NEWTOP01");
        info.descendant_items = HashMap::from([(
            PathBuf::from("/DIRA0001/SUBC0003"),
            vec![descendant(
                "/DIRA0001/SUBC0003/FILE0002",
                "/DIRB0002/NEWTOP01/NEWFIL01",
                &["sub"],
            )],
        )]);

        let changes = plan.resolve(&store, true, Some(&info));

        assert_eq!(
            changes,
            vec![
                TagKeyChange::Moved {
                    from: MEGA_SUB.to_string(),
                    to: format!("{MEGA_DEST}/NEWTOP01"),
                    tags: vec![red.clone()],
                },
                TagKeyChange::Moved {
                    from: child,
                    to: format!("{MEGA_DEST}/NEWTOP01/NEWFIL01"),
                    tags: vec![red],
                },
            ]
        );
    }

    /// Moving a local folder to MEGA moves the tags of the apex and what is under it to the key of
    /// the new handle (#2763). The source key of what is under it is built by stringing the child's
    /// relative segments onto the apex's key. Fails when: the tags of what is under it remain at
    /// the source (leftovers) / it moves to a name-based key such as `<new apex>/a.txt`.
    #[test]
    fn a_local_folder_moved_into_mega_carries_tags_to_the_new_handles() {
        let top = url(r"C:\work\dir");
        let child = url(r"C:\work\dir\sub\a.txt");
        let (store, red, _) = store_with(&[&top, &child]);
        let src_fs = mock_fs();
        let dest_fs = mock_fs();
        let plan = into_mega(&src_fs, &dest_fs, true, r"C:\work\dir", &top);
        let mut info = transfer_info(&src_fs, r"C:\work\dir", "/DIRB0002/NEWDIR01");
        info.descendant_items = HashMap::from([(
            PathBuf::from(r"C:\work\dir"),
            vec![
                descendant(r"C:\work\dir\sub", "/DIRB0002/NEWDIR01/NEWSUB01", &["dir"]),
                descendant(
                    r"C:\work\dir\sub\a.txt",
                    "/DIRB0002/NEWDIR01/NEWSUB01/NEWFIL01",
                    &["dir", "sub"],
                ),
            ],
        )]);

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&top).is_empty());
        assert!(store.assigned_ids(&child).is_empty());
        assert_eq!(
            store.assigned_ids(&format!("{MEGA_DEST}/NEWDIR01")),
            vec![red.clone()]
        );
        assert_eq!(
            store.assigned_ids(&format!("{MEGA_DEST}/NEWDIR01/NEWSUB01/NEWFIL01")),
            vec![red]
        );
        assert_eq!(changes.len(), 2, "{changes:?}");
    }

    /// Copying a local file to MEGA leaves the source's tag and also attaches to the key of the new
    /// handle (#2763). Fails when: it does not follow / it strips from the source.
    #[test]
    fn a_local_file_copied_into_mega_tags_the_new_handle() {
        let src = url(r"C:\work\a.txt");
        let (store, red, _) = store_with(&[&src]);
        let src_fs = mock_fs();
        let dest_fs = mock_fs();
        let plan = into_mega(&src_fs, &dest_fs, false, r"C:\work\a.txt", &src);
        let info = transfer_info(&src_fs, r"C:\work\a.txt", "/DIRB0002/NEWFIL01");

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert_eq!(store.assigned_ids(&src), vec![red.clone()]);
        assert_eq!(
            store.assigned_ids(&format!("{MEGA_DEST}/NEWFIL01")),
            vec![red]
        );
    }

    /// Moving a flat-ID (Google Drive) folder to MEGA moves what is under it from the key of the
    /// child's boundary path (ID) to the key of the new handle (#2763). Fails when: it does not
    /// follow what is under a flat ID.
    #[test]
    fn a_flat_id_folder_moved_into_mega_carries_descendant_tags() {
        let top = VirtualPath::from_string("gdrive://top").to_canonical_url();
        let child = VirtualPath::from_string("gdrive://a").to_canonical_url();
        let (store, red, _) = store_with(&[&child]);
        let src_fs = mock_fs();
        let dest_fs = mock_fs();
        let plan = into_mega(&src_fs, &dest_fs, true, "gdrive://top", &top);
        let mut info = transfer_info(&src_fs, "gdrive://top", "/DIRB0002/NEWDIR01");
        info.descendant_items = HashMap::from([(
            PathBuf::from("gdrive://top"),
            vec![descendant(
                "gdrive://a",
                "/DIRB0002/NEWDIR01/NEWFIL01",
                &["Top"],
            )],
        )]);

        let changes = plan.resolve(&store, true, Some(&info));

        assert_eq!(
            changes,
            vec![TagKeyChange::Moved {
                from: child,
                to: format!("{MEGA_DEST}/NEWDIR01/NEWFIL01"),
                tags: vec![red],
            }]
        );
    }

    /// A duplicate or plan with no destination FS cannot distinguish the kind of landing, so it
    /// does not follow to MEGA as before (#2763). Fails when: it follows as streaming though it
    /// cannot distinguish.
    #[test]
    fn a_duplicate_into_mega_is_not_followed() {
        let (store, _, _) = store_with(&[MEGA_SUB]);
        let fs = mock_fs();
        let plan = TagFollowPlan::Duplicate {
            sources: TagSourceKeys::single_fs(
                fs.clone(),
                [(PathBuf::from("/DIRA0001/SUBC0003"), MEGA_SUB.to_string())].into(),
            ),
            dest_dirs: [(
                PathBuf::from("/DIRA0001/SUBC0003"),
                VirtualPath::from_string("mega://me@example.com/DIRA0001"),
            )]
            .into(),
        };
        let info = transfer_info(&fs, "/DIRA0001/SUBC0003", "/DIRA0001/NEWDUP01");

        assert!(plan.resolve(&store, true, Some(&info)).is_empty());
    }

    /// A copy does not follow because what is under it becomes new handles (#2755).
    #[test]
    fn a_native_mega_copy_is_not_followed() {
        let (store, _, _) = store_with(&[MEGA_SUB]);
        let fs = mock_fs();
        let plan = mega_transfer(&fs, Some(&fs), false, MEGA_SUB);
        let info = transfer_info(&fs, "/DIRA0001/SUBC0003", "/DIRB0002/SUBC0003");

        assert!(plan.resolve(&store, true, Some(&info)).is_empty());
    }

    /// A plan without `dest_fs` cannot judge a native landing, so it does not follow (#2755).
    #[test]
    fn a_plan_without_dest_fs_does_not_follow_into_mega() {
        let (store, _, _) = store_with(&[MEGA_SUB]);
        let fs = mock_fs();
        let plan = mega_transfer(&fs, None, true, MEGA_SUB);
        let info = transfer_info(&fs, "/DIRA0001/SUBC0003", "/DIRB0002/SUBC0003");

        assert!(plan.resolve(&store, true, Some(&info)).is_empty());
    }

    #[test]
    fn a_move_carries_the_tag_to_the_new_key() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );

        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(&fs, r"C:\work\a.txt", r"D:\dst\a.txt")),
        );
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&url(r"C:\work\a.txt")).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\dst\a.txt")), vec![red]);
    }

    /// A copy attaches to the copy destination **while leaving** the source's tag (the same
    /// behavior as Finder / DOpus).
    #[test]
    fn a_copy_tags_the_new_item_without_losing_the_source() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            false,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );

        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(&fs, r"C:\work\a.txt", r"D:\dst\a.txt")),
        );
        apply_all(&store, &changes);

        assert_eq!(
            store.assigned_ids(&url(r"C:\work\a.txt")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&url(r"D:\dst\a.txt")), vec![red]);
    }

    /// #2261: a duplicate can follow a different destination for each source. A duplicate from
    /// search results has a different parent folder per item, so it cannot be expressed in the
    /// shape of `Transfer`, which reuses one `dest_dir` for all items.
    #[test]
    fn duplicate_plan_uses_each_sources_own_destination() {
        let (store, red, _) = store_with(&[&url(r"C:\dir1\a.txt"), &url(r"C:\dir2\b.txt")]);
        let fs = mock_fs();
        let plan = TagFollowPlan::Duplicate {
            sources: TagSourceKeys::single_fs(
                fs.clone(),
                [
                    (PathBuf::from(r"C:\dir1\a.txt"), url(r"C:\dir1\a.txt")),
                    (PathBuf::from(r"C:\dir2\b.txt"), url(r"C:\dir2\b.txt")),
                ]
                .into_iter()
                .collect(),
            ),
            dest_dirs: [
                (PathBuf::from(r"C:\dir1\a.txt"), physical(r"C:\dir1")),
                (PathBuf::from(r"C:\dir2\b.txt"), physical(r"C:\dir2")),
            ]
            .into_iter()
            .collect(),
        };

        let changes = plan.resolve(
            &store,
            true,
            Some(&info(
                vec![
                    (
                        PathBuf::from(r"C:\dir1\a.txt"),
                        PathBuf::from(r"C:\dir1\a~1.txt"),
                    ),
                    (
                        PathBuf::from(r"C:\dir2\b.txt"),
                        PathBuf::from(r"C:\dir2\b~1.txt"),
                    ),
                ],
                vec![SourceFs(fs.clone()), SourceFs(fs.clone())],
                Vec::new(),
                Vec::new(),
                HashMap::new(),
            )),
        );
        assert!(apply_all(&store, &changes));

        // The source's tag stays (a duplicate is a copy), and each also attaches to **its own**
        // destination. A mutation that gathers all items to one destination would attach b~1.txt
        // under dir1 (a wrong key) and this would turn red.
        assert_eq!(
            store.assigned_ids(&url(r"C:\dir1\a.txt")),
            vec![red.clone()]
        );
        assert_eq!(
            store.assigned_ids(&url(r"C:\dir1\a~1.txt")),
            vec![red.clone()]
        );
        assert_eq!(
            store.assigned_ids(&url(r"C:\dir2\b.txt")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&url(r"C:\dir2\b~1.txt")), vec![red]);
    }

    /// The destination's name is taken from the **results**. Resolving a unique name (`a (2).txt`)
    /// happens on the worker side, so building with the submitted name would move the tag to a key
    /// that does not exist.
    #[test]
    fn the_destination_name_comes_from_the_outcome_not_from_the_source() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );

        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(&fs, r"C:\work\a.txt", r"D:\dst\a (2).txt")),
        );
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"D:\dst\a (2).txt")), vec![red]);
        assert!(store.assigned_ids(&url(r"D:\dst\a.txt")).is_empty());
    }

    /// It does not touch items that did not appear in the results (failure, skip). Trusting the
    /// submitted list as it is would move the tag to a destination that was never created and
    /// remove it from the one that exists.
    #[test]
    fn items_missing_from_the_outcome_keep_their_tags() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt"), &url(r"C:\work\b.txt")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\dst",
            &[
                (r"C:\work\a.txt", &url(r"C:\work\a.txt")),
                (r"C:\work\b.txt", &url(r"C:\work\b.txt")),
            ],
        );

        // b.txt failed and does not appear in the results.
        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(&fs, r"C:\work\a.txt", r"D:\dst\a.txt")),
        );
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"D:\dst\a.txt")), vec![red.clone()]);
        assert_eq!(store.assigned_ids(&url(r"C:\work\b.txt")), vec![red]);
        assert!(store.assigned_ids(&url(r"D:\dst\b.txt")).is_empty());
    }

    /// Moving a folder moves the assignments under it along with it. A route that occurs more
    /// easily than moving one at a time, and the main culprit of "I organized and all the tags came
    /// off".
    #[test]
    fn moving_a_folder_carries_the_tags_of_everything_under_it() {
        let (store, red, _) = store_with(&[
            &url(r"C:\work"),
            &url(r"C:\work\docs\a.txt"),
            &url(r"C:\work2\other.txt"),
        ]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\dst", &[(r"C:\work", &url(r"C:\work"))]);

        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(&fs, r"C:\work", r"D:\dst\work")),
        );
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"D:\dst\work")), vec![red.clone()]);
        assert_eq!(
            store.assigned_ids(&url(r"D:\dst\work\docs\a.txt")),
            vec![red.clone()]
        );
        // A neighboring folder whose name is merely longer is not dragged in.
        assert_eq!(store.assigned_ids(&url(r"C:\work2\other.txt")), vec![red]);
    }

    /// Passes the placement of hierarchy preservation (#1645). If not passed, only the following
    /// flattens, and two files of the same name in different folders gather into one key and one
    /// tag vanishes.
    #[test]
    fn the_recreated_hierarchy_is_carried_into_the_new_key() {
        let (store, red, _) = store_with(&[&url(r"C:\src\2024\a.txt")]);
        let fs = mock_fs();
        let plan = TagFollowPlan::Transfer {
            dest_fs: None,
            is_move: true,
            dest_dir: physical(r"D:\dst"),
            sources: TagSourceKeys::single_fs(
                fs.clone(),
                [(
                    PathBuf::from(r"C:\src\2024\a.txt"),
                    url(r"C:\src\2024\a.txt"),
                )]
                .into(),
            ),
            rel_dirs: [(
                PathBuf::from(r"C:\src\2024\a.txt"),
                vec!["2024".to_string()],
            )]
            .into(),
        };

        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(
                &fs,
                r"C:\src\2024\a.txt",
                r"D:\dst\2024\a.txt",
            )),
        );
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"D:\dst\2024\a.txt")), vec![red]);
        assert!(store.assigned_ids(&url(r"D:\dst\a.txt")).is_empty());
    }

    /// It also follows the names folded by flatten copy / flatten move (#1479). **There is no need
    /// to add a field to the plan**.
    ///
    /// The destination key's name is taken by [`transferred_identity_key`] **from the results'
    /// destination path**, so the folded name is already in it. The reason `rel_dirs` is held
    /// separately is that, in order to rebuild the destination directory from the canonical URL
    /// side rather than the FS boundary path, **only the segment list** is needed, and the name
    /// arrives by a different route from that.
    ///
    /// If this is not recorded, someone trying to fix it in the direction of adding a field to the
    /// following would end up deriving the same material twice.
    ///
    /// [`transferred_identity_key`]: crate::application::navigator::transferred_identity_key
    #[test]
    fn a_folded_name_is_followed_without_a_field_of_its_own() {
        let (store, red, _) = store_with(&[&url(r"C:\src\2024\a.txt")]);
        let fs = mock_fs();
        // Flatten copy does not cut subfolders = `rel_dirs` stays empty (the same as the `transfer`
        // default).
        let plan = transfer(
            &fs,
            true,
            r"D:\dst",
            &[(r"C:\src\2024\a.txt", &url(r"C:\src\2024\a.txt"))],
        );

        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(
                &fs,
                r"C:\src\2024\a.txt",
                r"D:\dst\2024_a.txt",
            )),
        );
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"D:\dst\2024_a.txt")), vec![red]);
        assert!(store.assigned_ids(&url(r"D:\dst\a.txt")).is_empty());
    }

    #[test]
    fn a_rename_moves_the_key_to_the_new_name() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt")]);
        let plan = TagFollowPlan::Rename {
            path: PathBuf::from(r"C:\work\a.txt"),
            key: url(r"C:\work\a.txt"),
            new_name: "b.txt".to_string(),
        };

        let changes = plan.resolve(&store, true, None);
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"C:\work\b.txt")), vec![red]);
        assert!(store.assigned_ids(&url(r"C:\work\a.txt")).is_empty());
    }

    fn moved(from: &str, to: &str) -> TagKeyChange {
        TagKeyChange::Moved {
            from: url(from),
            to: url(to),
            tags: Vec::new(),
        }
    }

    fn landing(depart: &str, planned: &str, actual: &str) -> LandingRename {
        LandingRename {
            depart_name: depart.to_string(),
            planned: planned.to_string(),
            actual: actual.to_string(),
        }
    }

    /// #2527: when the redo of a move descended into the same-named folder `D\a` at the destination
    /// and carried children, the re-pointing is divided, for each child, only for those whose
    /// landing side (`to`) is under the carried child. The re-pointing of the folder descended into
    /// (`D\a`) itself and of the children that were not carried (`D\a\skip.txt`) is discarded —
    /// applying it would attach tags to the user's folder.
    #[test]
    fn partition_moves_under_splits_by_the_landing_to() {
        let changes = vec![
            moved(r"C:\S\a", r"C:\D\a"),
            moved(r"C:\S\a\x.txt", r"C:\D\a\x.txt"),
            moved(r"C:\S\a\sub\y.txt", r"C:\D\a\sub\y.txt"),
            moved(r"C:\S\a\skip.txt", r"C:\D\a\skip.txt"),
        ];
        let tops = vec![PathBuf::from(r"C:\D\a\x.txt"), PathBuf::from(r"C:\D\a\sub")];
        let got = partition_moves_under(&changes, &tops, &[], &[], true);
        assert_eq!(
            got,
            vec![
                vec![moved(r"C:\S\a\x.txt", r"C:\D\a\x.txt")],
                vec![moved(r"C:\S\a\sub\y.txt", r"C:\D\a\sub\y.txt")],
            ]
        );
    }

    /// #3401: `A.txt` and `a.txt` (and the folders `Box` and `box`) were both carried. Each change
    /// goes to the child spelled like it, wherever that child is in the list. Fails when: the first
    /// child that matches with case folded takes it.
    #[test]
    fn partition_under_prefers_the_exact_spelling() {
        let (upper, lower) = (
            moved(r"C:\S\a\A.txt", r"C:\D\a\A.txt"),
            moved(r"C:\S\a\a.txt", r"C:\D\a\a.txt"),
        );
        let (upper_dir, lower_dir) = (
            moved(r"C:\S\a\Box\f.txt", r"C:\D\a\Box\f.txt"),
            moved(r"C:\S\a\box\f.txt", r"C:\D\a\box\f.txt"),
        );
        let tops = [
            r"C:\D\a\a.txt",
            r"C:\D\a\A.txt",
            r"C:\D\a\box",
            r"C:\D\a\Box",
        ]
        .map(PathBuf::from);
        assert_eq!(
            partition_moves_under(
                &[
                    upper.clone(),
                    lower.clone(),
                    upper_dir.clone(),
                    lower_dir.clone()
                ],
                &tops,
                &[],
                &[],
                true
            ),
            vec![vec![lower], vec![upper], vec![lower_dir], vec![upper_dir]]
        );
    }

    /// #3401: a key that kept another spelling of the parent folder than the record still goes to
    /// its child. Fails when: only exact matches are accepted.
    #[test]
    fn partition_under_still_folds_a_differently_spelled_parent() {
        let change = moved(r"C:\S\a\x.txt", r"c:\d\a\x.txt");
        assert_eq!(
            partition_moves_under(
                std::slice::from_ref(&change),
                &[PathBuf::from(r"C:\D\a\x.txt")],
                &[vec![false, false, false, false, true]],
                &[],
                true
            ),
            vec![vec![change]]
        );
        // In a folder that tells names apart by case, another spelling of the name is another file.
        let twin = moved(r"C:\S\a\X.txt", r"C:\D\a\X.txt");
        let top = [PathBuf::from(r"C:\D\a\x.txt")];
        let sort = |exact| {
            partition_moves_under(
                std::slice::from_ref(&twin),
                &top,
                &[vec![false, false, false, false, exact]],
                &[],
                true,
            )
        };
        assert_eq!(sort(true), vec![Vec::new()]);
        // Where case is ignored it is the same file, which arrives under its present spelling.
        assert_eq!(
            sort(false),
            vec![vec![moved(r"C:\S\a\X.txt", r"C:\D\a\x.txt")]]
        );
    }

    /// #3401: the folder goes back to Google Drive with an untagged `a.txt` and a tagged `A.txt`.
    /// Only `A.txt` has a change, and its new ID is the one that gets the tag, whichever child comes
    /// first. A child whose parent is spelled differently is still found. Fails when: `a.txt` takes
    /// the change of `A.txt` with case folded.
    #[test]
    fn descendant_flat_landings_keep_case_distinct_children_apart() {
        let key = |s: &str| VirtualPath::from_string(s).to_canonical_url();
        let changes = [TagKeyChange::Moved {
            from: key("gdrive://old_upper"),
            to: url(r"C:\D\Top\A.txt"),
            tags: Vec::new(),
        }];
        let lower = descendant(r"C:\D\Top\a.txt", "new_lower", &["Top"]);
        let upper = descendant(r"C:\D\Top\A.txt", "new_upper", &["Top"]);
        for children in [[&lower, &upper], [&upper, &lower]] {
            let landings = descendant_flat_landings(&changes, children, false, &HashSet::new());
            assert_eq!(
                retarget_move_landings(&changes, &landings, false),
                vec![TagKeyChange::Moved {
                    from: key("gdrive://new_upper"),
                    to: url(r"C:\D\Top\A.txt"),
                    tags: Vec::new(),
                }]
            );
        }
        let respelled = descendant(r"c:\d\Top\A.txt", "new_upper", &["Top"]);
        assert_eq!(
            descendant_flat_landings(&changes, [&respelled], false, &HashSet::new()).len(),
            1
        );
        // `A.txt` was removed outside the app, so only `a.txt` went back.
        let landings = |dir: &str| {
            let exact = HashSet::from([PathBuf::from(dir)]);
            descendant_flat_landings(&changes, [&lower], false, &exact).len()
        };
        assert_eq!(landings(r"C:\D\Top"), 0);
        // Where case is ignored, it is `A.txt` itself under a new spelling.
        assert_eq!(landings(r"C:\D"), 1);
    }

    /// #2527: the landing side of a revert (Undo) is `from`. Even for the same change, it is sorted
    /// by the apex on the `from` side — looking at the `to` side gives not a single hit.
    #[test]
    fn partition_moves_under_splits_by_the_landing_from_on_undo() {
        let changes = vec![
            moved(r"C:\S\a", r"C:\D\a"),
            moved(r"C:\S\a\x.txt", r"C:\D\a\x.txt"),
        ];
        let tops = vec![PathBuf::from(r"C:\S\a\x.txt")];
        assert_eq!(
            partition_moves_under(&changes, &tops, &[], &[], false),
            vec![vec![moved(r"C:\S\a\x.txt", r"C:\D\a\x.txt")]]
        );
        assert_eq!(
            partition_moves_under(&changes, &tops, &[], &[], true),
            vec![Vec::<TagKeyChange>::new()]
        );
    }

    /// #2353: the record of renaming the folder `a -> b` (including the re-pointing of `x.txt`
    /// under it). If Undo's revert landed at `a (2)`, the cancellation's landing (`from` side) is
    /// fixed to `a (2)` for both the apex and what is under it. The `to` side (departure) and the
    /// changes of other items are not touched.
    #[test]
    fn retarget_landings_moves_the_undo_landing_to_the_actual_name() {
        let changes = vec![
            moved(r"C:\w\a", r"C:\w\b"),
            moved(r"C:\w\a\x.txt", r"C:\w\b\x.txt"),
            moved(r"C:\w\c.txt", r"C:\w\e.txt"),
        ];
        let got = retarget_landings(&changes, &[landing("b", "a", "a (2)")], false);
        assert_eq!(
            got,
            vec![
                moved(r"C:\w\a (2)", r"C:\w\b"),
                moved(r"C:\w\a (2)\x.txt", r"C:\w\b\x.txt"),
                moved(r"C:\w\c.txt", r"C:\w\e.txt"),
            ]
        );
    }

    /// #2353 (PR#2355 review P2): even when the folder itself is untagged and only what is under it
    /// has tags — the record has no change of the apex — the landings of what is under it are fixed
    /// to under the actual apex. Taking the apex's change as the clue would fix nothing, and the
    /// tag would be returned to the same-named child of the collision counterpart (`a\x.txt`).
    #[test]
    fn retarget_landings_fixes_descendants_without_a_change_for_the_top() {
        let changes = vec![
            moved(r"C:\w\a\x.txt", r"C:\w\b\x.txt"),
            moved(r"C:\w\a\s\y.txt", r"C:\w\b\s\y.txt"),
        ];
        // Undo (the revert of `b -> a` landed at `a (2)`).
        assert_eq!(
            retarget_landings(&changes, &[landing("b", "a", "a (2)")], false),
            vec![
                moved(r"C:\w\a (2)\x.txt", r"C:\w\b\x.txt"),
                moved(r"C:\w\a (2)\s\y.txt", r"C:\w\b\s\y.txt"),
            ]
        );
        // Redo (the redo of `a -> b` landed at `b (2)`).
        assert_eq!(
            retarget_landings(&changes, &[landing("a", "b", "b (2)")], true),
            vec![
                moved(r"C:\w\a\x.txt", r"C:\w\b (2)\x.txt"),
                moved(r"C:\w\a\s\y.txt", r"C:\w\b (2)\s\y.txt"),
            ]
        );
    }

    /// #2353: Redo (applying the record as it is) has the `to` side as the landing. If `b.txt` was
    /// occupied and it landed at `b (2).txt`, `to` is fixed. A landing as planned, or a rename
    /// whose apex is not found, is not changed.
    #[test]
    fn retarget_landings_moves_the_redo_landing_and_keeps_the_rest() {
        let changes = vec![moved(r"C:\w\a.txt", r"C:\w\b.txt")];
        assert_eq!(
            retarget_landings(&changes, &[landing("a.txt", "b.txt", "b (2).txt")], true),
            vec![moved(r"C:\w\a.txt", r"C:\w\b (2).txt")]
        );
        assert_eq!(
            retarget_landings(&changes, &[landing("a.txt", "b.txt", "b.txt")], true),
            changes,
            "unchanged if as planned"
        );
        assert_eq!(
            retarget_landings(&changes, &[landing("zzz.txt", "b.txt", "b (2).txt")], true),
            changes,
            "unchanged if the departure name does not match (a different item)"
        );
    }

    fn move_landing(planned: &str, actual: &str) -> MoveLanding {
        MoveLanding {
            planned: PathBuf::from(planned),
            actual: PathBuf::from(actual),
            change_range: None,
        }
    }

    /// #3401: `a.txt` landed under another name and `A.txt` (recorded first) landed as planned.
    /// Only the change of `a.txt` is re-pointed, for a move in both directions and for a copy. Fails
    /// when: the first key that matches with case folded is taken for the item.
    #[test]
    fn retarget_landings_of_a_transfer_keep_case_distinct_items_apart() {
        let undo = vec![
            moved(r"C:\s\A.txt", r"C:\d\A.txt"),
            moved(r"C:\s\a.txt", r"C:\d\a.txt"),
        ];
        assert_eq!(
            retarget_move_landings(
                &undo,
                &[move_landing(r"C:\s\a.txt", r"C:\s\a (2).txt")],
                false
            ),
            vec![undo[0].clone(), moved(r"C:\s\a (2).txt", r"C:\d\a.txt")]
        );
        assert_eq!(
            retarget_move_landings(
                &undo,
                &[move_landing(r"C:\d\a.txt", r"C:\d\a (2).txt")],
                true
            ),
            vec![undo[0].clone(), moved(r"C:\s\a.txt", r"C:\d\a (2).txt")]
        );
        assert_eq!(
            retarget_copy_landings(
                &[copied(r"C:\d\A.txt"), copied(r"C:\d\a.txt")],
                &[move_landing(r"C:\d\a.txt", r"C:\d\a (2).txt")]
            ),
            vec![copied(r"C:\d\A.txt"), copied(r"C:\d\a (2).txt")]
        );
    }

    /// #2499: if the revert of the move `C:\src\a.txt -> C:\dst\a.txt` landed at `a (2).txt`, the
    /// cancellation's landing (`from` side) is fixed. The departure side (`to`) and the changes of
    /// other items are not touched.
    #[test]
    fn retarget_move_landings_moves_the_undo_landing_to_the_actual_name() {
        let changes = vec![
            moved(r"C:\src\a.txt", r"C:\dst\a.txt"),
            moved(r"C:\src\b.txt", r"C:\dst\b.txt"),
        ];
        assert_eq!(
            retarget_move_landings(
                &changes,
                &[move_landing(r"C:\src\a.txt", r"C:\src\a (2).txt")],
                false
            ),
            vec![
                moved(r"C:\src\a (2).txt", r"C:\dst\a.txt"),
                moved(r"C:\src\b.txt", r"C:\dst\b.txt"),
            ]
        );
    }

    /// #2499: if the redo (the `to` side is the landing) landed at `C:\dst\a (2).txt`, `to` is
    /// fixed. An item whose landing is as planned is left as it is.
    #[test]
    fn retarget_move_landings_moves_the_redo_landing_and_keeps_the_rest() {
        let changes = vec![
            moved(r"C:\src\a.txt", r"C:\dst\a.txt"),
            moved(r"C:\src\b.txt", r"C:\dst\b.txt"),
        ];
        assert_eq!(
            retarget_move_landings(
                &changes,
                &[
                    move_landing(r"C:\dst\a.txt", r"C:\dst\a (2).txt"),
                    move_landing(r"C:\dst\b.txt", r"C:\dst\b.txt"),
                ],
                true
            ),
            vec![
                moved(r"C:\src\a.txt", r"C:\dst\a (2).txt"),
                moved(r"C:\src\b.txt", r"C:\dst\b.txt"),
            ]
        );
    }

    /// #2499: the apex is identified not by name but by path. Only `a\f.txt` under the folder
    /// `C:\s\a` (untagged) has a tag. Searching by the name `a` would mistake the inner `a` for the
    /// apex and attach to `C:\s\a\a (2)\f.txt` (under the collision counterpart). Correctly it is
    /// `C:\s\a (2)\a\f.txt`.
    #[test]
    fn retarget_move_landings_finds_the_top_by_path_not_by_name() {
        let changes = vec![moved(r"C:\s\a\a\f.txt", r"C:\d\a\a\f.txt")];
        assert_eq!(
            retarget_move_landings(&changes, &[move_landing(r"C:\s\a", r"C:\s\a (2)")], false),
            vec![moved(r"C:\s\a (2)\a\f.txt", r"C:\d\a\a\f.txt")]
        );
    }

    /// When nested apexes both match, it re-points by the one whose planned apex is longer,
    /// regardless of the order of the landings (#2764 changed from first-come to longest match).
    /// Fails when: the apex that came first wins.
    #[test]
    fn retarget_move_landings_prefers_the_longest_top_regardless_of_order() {
        let changes = vec![moved(r"C:\s\a\b\f.txt", r"C:\d\a\b\f.txt")];
        let outer = move_landing(r"C:\s\a", r"C:\s\a (2)");
        let inner = move_landing(r"C:\s\a\b", r"C:\s\a\b (2)");
        let expected = vec![moved(r"C:\s\a\b (2)\f.txt", r"C:\d\a\b\f.txt")];
        assert_eq!(
            retarget_move_landings(&changes, &[outer.clone(), inner.clone()], false),
            expected
        );
        assert_eq!(
            retarget_move_landings(&changes, &[inner, outer], false),
            expected
        );
    }

    /// #2499: a landing whose parent changed, and a landing whose apex is not found in the record,
    /// are not fixed (as recorded). The landing of a flat-ID cloud is fixed by the results' ID (the
    /// test below. #2508).
    #[test]
    fn retarget_move_landings_leaves_reparented_or_unrecorded_landings() {
        let changes = vec![moved(r"C:\src\a.txt", r"C:\dst\a.txt")];
        assert_eq!(
            retarget_move_landings(
                &changes,
                &[move_landing(r"C:\src\a.txt", r"C:\other\a (2).txt")],
                false
            ),
            changes,
            "unchanged if the parent differs"
        );
        assert_eq!(
            retarget_move_landings(
                &changes,
                &[move_landing(r"C:\zzz\a.txt", r"C:\zzz\a (2).txt")],
                false
            ),
            changes,
            "unchanged if the apex is not in the record"
        );
    }

    /// #2508: the revert of an item moved from Google Drive / Box to local recreates it in the
    /// cloud, so the ID changes. The cancellation's landing (`from` side = the old ID's key) is
    /// fixed to the key of the new ID in the results — returning to the old ID would not attach the
    /// tag to the new entity, and the old key would become a leftover. The landing in the record is
    /// `gdrive://{id}` the first time, and a bare ID in a rebuilt record (the second and later
    /// reverts). Another item with a different ID is not touched.
    #[test]
    fn retarget_move_landings_rekeys_a_flat_id_undo_landing_by_the_actual_id() {
        let key = |s: &str| VirtualPath::from_string(s).to_canonical_url();
        let changes = vec![
            TagKeyChange::Moved {
                from: key("gdrive://old_a"),
                to: url(r"C:\dst\a.txt"),
                tags: Vec::new(),
            },
            TagKeyChange::Moved {
                from: key("gdrive://old_b"),
                to: url(r"C:\dst\b.txt"),
                tags: Vec::new(),
            },
        ];
        for planned in ["gdrive://old_a", "old_a"] {
            assert_eq!(
                retarget_move_landings(&changes, &[move_landing(planned, "new_a")], false),
                vec![
                    TagKeyChange::Moved {
                        from: key("gdrive://new_a"),
                        to: url(r"C:\dst\a.txt"),
                        tags: Vec::new(),
                    },
                    changes[1].clone(),
                ],
                "{planned}"
            );
        }
        let boxed = vec![TagKeyChange::Moved {
            from: key("box://11"),
            to: url(r"C:\dst\a.txt"),
            tags: Vec::new(),
        }];
        assert_eq!(
            retarget_move_landings(&boxed, &[move_landing("box://11", "22")], false),
            vec![TagKeyChange::Moved {
                from: key("box://22"),
                to: url(r"C:\dst\a.txt"),
                tags: Vec::new(),
            }]
        );
    }

    /// #2499 (self-review medium): the actual landing is returned by the shell in the entity's
    /// spelling, and the record may be in the spelling the user opened. If only the case of the
    /// parent differs, it is fixed as the same parent — if regarded as a different parent, the tag
    /// would attach to the `a.txt` of the same name that the user created.
    #[test]
    fn retarget_move_landings_treats_a_case_only_parent_difference_as_the_same_parent() {
        let changes = vec![moved(r"c:\work\a.txt", r"C:\dst\a.txt")];
        assert_eq!(
            retarget_move_landings(
                &changes,
                &[move_landing(r"c:\work\a.txt", r"C:\Work\a (2).txt")],
                false
            ),
            vec![moved(r"c:\work\a (2).txt", r"C:\dst\a.txt")]
        );
    }

    /// #2499 (PR#2505 review P2): the record becomes the entity's spelling (`C:\Work\a (2).txt`) by
    /// rebuilding the landing, but the tag's key stays as the user's spelling (`c:/work/…`) from
    /// the previous re-pointing. The apex is still found at the next collision and fixed — a strict
    /// comparison would pass through and the tag would attach to the user's `a (2).txt` of the same
    /// name.
    #[test]
    fn retarget_move_landings_finds_a_top_whose_key_is_spelled_differently() {
        let changes = vec![moved(r"c:\work\a (2).txt", r"C:\dst\a.txt")];
        assert_eq!(
            retarget_move_landings(
                &changes,
                &[move_landing(r"C:\Work\a (2).txt", r"C:\Work\a (3).txt")],
                false
            ),
            vec![moved(r"c:\work\a (3).txt", r"C:\dst\a.txt")]
        );
    }

    /// #2499: also for redo, when the apex folder itself is untagged and only what is under it has
    /// tags, the landings of what is under it are fixed to under the actual apex.
    #[test]
    fn retarget_move_landings_fixes_redo_descendants_without_a_change_for_the_top() {
        let changes = vec![moved(r"C:\s\a\x.txt", r"C:\d\a\x.txt")];
        assert_eq!(
            retarget_move_landings(&changes, &[move_landing(r"C:\d\a", r"C:\d\a (2)")], true),
            vec![moved(r"C:\s\a\x.txt", r"C:\d\a (2)\x.txt")]
        );
    }

    fn copied(to: &str) -> TagKeyChange {
        TagKeyChange::Copied {
            to: url(to),
            tags: Vec::new(),
        }
    }

    /// #2514: if the redo of a copy landed at `C:\dst\a (2).txt`, the copy's destination
    /// (`Copied::to`) and its cancellation (`Forgotten::key`) are fixed to the landing. It also
    /// fixes the case where the apex folder is untagged and the copies are only under it. Items
    /// whose landing is as planned, and re-pointings that do not describe a landing, are not
    /// touched.
    #[test]
    fn retarget_copy_landings_moves_copies_to_the_actual_landing() {
        let changes = vec![
            copied(r"C:\dst\a.txt"),
            TagKeyChange::Forgotten {
                key: url(r"C:\dst\a.txt"),
                tags: Vec::new(),
            },
            copied(r"C:\dst\d\x.txt"),
            copied(r"C:\dst\b.txt"),
            moved(r"C:\dst\a.txt", r"C:\dst\z.txt"),
        ];
        assert_eq!(
            retarget_copy_landings(
                &changes,
                &[
                    move_landing(r"C:\dst\a.txt", r"C:\dst\a (2).txt"),
                    move_landing(r"C:\dst\d", r"C:\dst\d (2)"),
                    move_landing(r"C:\dst\b.txt", r"C:\dst\b.txt"),
                ]
            ),
            vec![
                copied(r"C:\dst\a (2).txt"),
                TagKeyChange::Forgotten {
                    key: url(r"C:\dst\a (2).txt"),
                    tags: Vec::new(),
                },
                copied(r"C:\dst\d (2)\x.txt"),
                copied(r"C:\dst\b.txt"),
                moved(r"C:\dst\a.txt", r"C:\dst\z.txt"),
            ]
        );
    }

    /// #3429: the keys of a connection-type file system hold the connection, while the results hold
    /// only the path on the server, and the names can need encoding. Case is not folded there. Fails
    /// when: the keys are rebuilt from the paths of the results, or the names are compared encoded.
    #[test]
    fn arrived_copies_reads_the_keys_of_a_connection() {
        let copied_to = |p: &str| TagKeyChange::Copied {
            to: VirtualPath::from_string(&format!("sftp://me@host:22/home/F{p}"))
                .to_canonical_url(),
            tags: Vec::new(),
        };
        let changes = ["", "/100% a#.txt", "/s/b.txt", "/gone.txt", "/B.txt"].map(copied_to);
        let dl = |src: &str, dest: &str, rel: &[&str]| {
            crate::application::job_manager::DescendantLanding {
                whole: false,
                src: PathBuf::from(src),
                dest: PathBuf::from(dest),
                rel_dir: rel.iter().map(|s| s.to_string()).collect(),
            }
        };
        let arrived = [
            dl(r"C:\s\F\100% a#.txt", "/home/F/100% a#.txt", &["F"]),
            dl(r"C:\s\F\s\b.txt", "/home/F/s/b (2).txt", &["F", "s"]),
            dl(r"C:\s\F\b.txt", "/home/F/b.txt", &["F"]),
        ];
        let landing = Path::new("/home/F");
        assert_eq!(
            arrived_copies(
                &changes,
                &CarriedItem {
                    sent: Path::new(r"C:\s\F"),
                    planned: landing,
                    actual: landing,
                    arrived: &arrived,
                    previous: &[],
                    only_renamed: false,
                },
                &HashSet::new(),
            ),
            ["", "/100% a#.txt", "/s/b (2).txt"].map(copied_to)
        );
    }

    /// #2514: a landing whose parent changed and a landing whose apex is not found in the record
    /// are not fixed (the same condition as a move).
    #[test]
    fn retarget_copy_landings_leaves_reparented_or_unknown_landings() {
        let changes = vec![copied(r"C:\dst\a.txt")];
        assert_eq!(
            retarget_copy_landings(
                &changes,
                &[move_landing(r"C:\dst\a.txt", r"C:\other\a (2).txt")]
            ),
            changes,
            "unchanged if the parent differs"
        );
        assert_eq!(
            retarget_copy_landings(
                &changes,
                &[move_landing(r"C:\zzz\a.txt", r"C:\zzz\a (2).txt")]
            ),
            changes,
            "unchanged if the apex is not in the record"
        );
    }

    /// PR #3478 review: a child matched by its source goes to its landing also below another folder, with
    /// the shared part of the key as it was spelled, on a server too; a deeper or shallower folder counts.
    /// The landing of a MEGA handle is not built from names. Fails when: only a landing in the same folder
    /// is followed, a folder that differs in case only is taken for the same one, or the names are
    /// not encoded.
    #[test]
    fn retarget_redone_copy_follows_a_child_into_another_folder() {
        let to = |from: &str, planned: &str, actual: &str| {
            let changes = [TagKeyChange::Copied {
                to: VirtualPath::from_string(from).to_canonical_url(),
                tags: Vec::new(),
            }];
            match &retarget_redone_copy(&changes, vec![], vec![move_landing(planned, actual)], &[])
                [..]
            {
                [TagKeyChange::Copied { to, .. }] => to.clone(),
                other => panic!("one copy: {other:?}"),
            }
        };
        let key = |p: &str| VirtualPath::from_string(p).to_canonical_url();
        for (planned, actual) in [
            (r"C:\dst\F\A\r.txt", r"C:\dst\F\B c\100%#.txt"),
            (r"C:\dst\F\r.txt", r"C:\dst\F\B\C\r.txt"),
            (r"C:\dst\F\A\B\r.txt", r"C:\dst\F\r.txt"),
            (r"C:\dst\F\A\r.txt", r"C:\dst\F\a\r.txt"),
            (r"C:\dst\F\A\r.txt", r"C:\dst\F\a\R (2).txt"),
            (r"C:\dst\F\A\r.txt", r"C:\dst\F (2)\B\r.txt"),
        ] {
            assert_eq!(to(planned, planned, actual), key(actual));
        }
        assert_eq!(
            to(
                "sftp://host/home/F/A/r.txt",
                "/home/F/A/r.txt",
                "/home/F/B/r.txt"
            ),
            key("sftp://host/home/F/B/r.txt")
        );
        let handle = format!("{MEGA_DEST}/OLDDIR01/OLDFIL01");
        assert_eq!(
            to(
                &handle,
                "/DIRB0002/OLDDIR01/OLDFIL01",
                "/DIRB0002/NEWDIR01/r.txt"
            ),
            key(&handle)
        );
    }

    /// #2353: a single rename is re-pointed to the real name the results carry (the `b (2).txt`
    /// given by collision avoidance). If there are no results, the name at submission.
    #[test]
    fn a_rename_follows_the_actual_destination_when_reported() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt")]);
        let plan = TagFollowPlan::Rename {
            path: PathBuf::from(r"C:\work\a.txt"),
            key: url(r"C:\work\a.txt"),
            new_name: "b.txt".to_string(),
        };

        let changes = plan.resolve(
            &store,
            true,
            Some(&info(
                vec![(
                    PathBuf::from(r"C:\work\a.txt"),
                    PathBuf::from(r"C:\work\b (2).txt"),
                )],
                Vec::new(),
                Vec::new(),
                Vec::new(),
                HashMap::new(),
            )),
        );
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"C:\work\b (2).txt")), vec![red]);
        assert!(store.assigned_ids(&url(r"C:\work\b.txt")).is_empty());
        assert!(store.assigned_ids(&url(r"C:\work\a.txt")).is_empty());
    }

    /// Batch rename (#935) is **only for those that could actually be renamed**. Touching the items
    /// left by a cancellation partway would make only the tag move to the new name while the screen
    /// still shows the old name.
    #[test]
    fn a_batch_rename_follows_only_what_actually_got_renamed() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt"), &url(r"C:\work\b.txt")]);
        let plan = TagFollowPlan::BatchRename {
            sources: [
                (PathBuf::from(r"C:\work\a.txt"), url(r"C:\work\a.txt")),
                (PathBuf::from(r"C:\work\b.txt"), url(r"C:\work\b.txt")),
            ]
            .into(),
        };

        let changes = plan.resolve(
            &store,
            true,
            Some(&info(
                vec![(
                    PathBuf::from(r"C:\work\a.txt"),
                    PathBuf::from(r"C:\work\001.txt"),
                )],
                Vec::new(),
                Vec::new(),
                Vec::new(),
                HashMap::new(),
            )),
        );
        apply_all(&store, &changes);

        assert_eq!(
            store.assigned_ids(&url(r"C:\work\001.txt")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&url(r"C:\work\b.txt")), vec![red]);
    }

    /// Batch rename returns the number of changes per item in results order (#2358). An item with
    /// tags only under it has a count even without a change of the apex, and an item without tags
    /// or not in `sources` is 0.
    #[test]
    fn batch_rename_resolve_with_spans_counts_changes_per_item() {
        // a has tags only under it (x, y) (the apex a has no tag). b has tags on the apex and on z
        // under it.
        let (store, _, _) = store_with(&[
            &url(r"C:\work\a\x.txt"),
            &url(r"C:\work\a\y.txt"),
            &url(r"C:\work\b"),
            &url(r"C:\work\b\z.txt"),
        ]);
        let plan = TagFollowPlan::BatchRename {
            sources: [
                (PathBuf::from(r"C:\work\a"), url(r"C:\work\a")),
                (PathBuf::from(r"C:\work\b"), url(r"C:\work\b")),
                (PathBuf::from(r"C:\work\c"), url(r"C:\work\c")),
            ]
            .into(),
        };
        let pair = |o: &str, n: &str| (PathBuf::from(o), PathBuf::from(n));
        let outcome = |items| info(items, Vec::new(), Vec::new(), Vec::new(), HashMap::new());

        let (changes, spans) = plan.resolve_with_spans(
            &store,
            true,
            Some(&outcome(vec![
                pair(r"C:\work\c", r"C:\work\003"),
                pair(r"C:\work\a", r"C:\work\001"),
                pair(r"C:\work\b", r"C:\work\002"),
                pair(r"C:\work\unknown", r"C:\work\004"),
            ])),
        );

        assert_eq!(
            spans,
            Some(vec![
                (PathBuf::from(r"C:\work\c"), 0),
                (PathBuf::from(r"C:\work\a"), 2),
                (PathBuf::from(r"C:\work\b"), 2),
                (PathBuf::from(r"C:\work\unknown"), 0),
            ])
        );
        assert_eq!(changes.len(), 4, "total equals the number of changes");

        // `resolve` returns the same list of changes.
        let only_a = outcome(vec![pair(r"C:\work\a", r"C:\work\001")]);
        let (from_spans, _) = plan.resolve_with_spans(&store, true, Some(&only_a));
        assert_eq!(from_spans.len(), 2);
        assert_eq!(plan.resolve(&store, true, Some(&only_a)), from_spans);
    }

    /// #2496: a transfer also returns the number of changes per item in results order (the boundary
    /// for separating tags in the partial failure of the Undo / Redo of a move). Items whose source
    /// key cannot be looked up are also stacked with count 0, and the total matches the length of
    /// the list of changes.
    #[test]
    fn transfer_resolve_with_spans_counts_changes_per_item() {
        let (store, _, _) = store_with(&[
            &url(r"C:\work\a\x.txt"),
            &url(r"C:\work\a\y.txt"),
            &url(r"C:\work\b"),
        ]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\dst",
            &[
                (r"C:\work\a", &url(r"C:\work\a")),
                (r"C:\work\b", &url(r"C:\work\b")),
                (r"C:\work\c", &url(r"C:\work\c")),
            ],
        );
        let pair = |s: &str, d: &str| (PathBuf::from(s), PathBuf::from(d));
        let items = vec![
            pair(r"C:\work\c", r"D:\dst\c"),
            pair(r"C:\work\a", r"D:\dst\a"),
            pair(r"C:\work\unknown", r"D:\dst\unknown"),
            pair(r"C:\work\b", r"D:\dst\b"),
        ];
        let src_fs = vec![SourceFs(fs.clone()); items.len()];
        let outcome = info(items, src_fs, Vec::new(), Vec::new(), HashMap::new());

        let (changes, spans) = plan.resolve_with_spans(&store, true, Some(&outcome));

        assert_eq!(
            spans,
            Some(vec![
                (PathBuf::from(r"C:\work\c"), 0),
                (PathBuf::from(r"C:\work\a"), 2),
                (PathBuf::from(r"C:\work\unknown"), 0),
                (PathBuf::from(r"C:\work\b"), 1),
            ])
        );
        assert_eq!(changes.len(), 3, "total equals the number of changes");
        assert_eq!(plan.resolve(&store, true, Some(&outcome)), changes);

        // With no results both are empty (the boundaries stay `Some`).
        assert_eq!(
            plan.resolve_with_spans(&store, true, None),
            (Vec::new(), Some(Vec::new()))
        );
    }

    /// Permanent deletion drops what is under it too.
    #[test]
    fn a_permanent_delete_forgets_the_subtree() {
        let (store, _, _) = store_with(&[&url(r"C:\work"), &url(r"C:\work\docs\a.txt")]);
        let fs = mock_fs();
        let plan = forget(&fs, &[(r"C:\work", &url(r"C:\work"))]);

        // On success the results are not looked at (the contract that everything submitted was
        // removed).
        let changes = plan.resolve(&store, true, None);
        apply_all(&store, &changes);
        assert!(store.snapshot().assignments.is_empty());
    }

    /// **A permanent deletion that removed only part drops only the tags of what was removed**
    /// (#1764).
    ///
    /// It used to be conditioned on the success of the whole job, so in a deletion where only 1 of
    /// 2 was removed, **the tag of the removed side remained** (`changed_any` says only "something
    /// was removed", so it could not be the material for the decision). Conversely, betting on
    /// success and dropping all would make only the tag silently vanish while the entity exists —
    /// so it narrows by the results (which were removed).
    #[test]
    fn a_partially_failed_permanent_delete_forgets_only_what_it_destroyed() {
        let (store, red, _) = store_with(&[&url(r"C:\work\gone.txt"), &url(r"C:\work\left.txt")]);
        let fs = mock_fs();
        let plan = forget(
            &fs,
            &[
                (r"C:\work\gone.txt", &url(r"C:\work\gone.txt")),
                (r"C:\work\left.txt", &url(r"C:\work\left.txt")),
            ],
        );

        // The 1st was removed and the 2nd failed = the job is Err.
        let changes = plan.resolve(
            &store,
            false,
            Some(&info(
                Vec::new(),
                Vec::new(),
                vec![PathBuf::from(r"C:\work\gone.txt")],
                vec![SourceFs(fs.clone())],
                HashMap::new(),
            )),
        );
        apply_all(&store, &changes);

        assert!(
            store.assigned_ids(&url(r"C:\work\gone.txt")).is_empty(),
            "the assignment of the removed side is dropped"
        );
        assert_eq!(
            store.assigned_ids(&url(r"C:\work\left.txt")),
            vec![red],
            "the assignment of the remaining side is not touched"
        );
    }

    /// If nothing was removed, nothing is dropped (even on success, if there are no results it is
    /// not touched).
    #[test]
    fn a_permanent_delete_that_destroyed_nothing_forgets_nothing() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt")]);
        let fs = mock_fs();
        let plan = forget(&fs, &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))]);

        let changes = plan.resolve(
            &store,
            false,
            Some(&info(
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                HashMap::new(),
            )),
        );
        apply_all(&store, &changes);
        assert_eq!(store.assigned_ids(&url(r"C:\work\a.txt")), vec![red]);
    }

    /// Undo only cancels the forward results. It does not derive the reverse key again, so it does
    /// not miss anything even if the submission route of Undo/Redo does not go through the forward
    /// merge point.
    #[test]
    fn reverting_a_move_puts_the_tag_back() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );
        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(&fs, r"C:\work\a.txt", r"D:\dst\a.txt")),
        );
        apply_all(&store, &changes);

        assert!(revert_all(&store, &changes));
        assert_eq!(store.assigned_ids(&url(r"C:\work\a.txt")), vec![red]);
        assert!(store.assigned_ids(&url(r"D:\dst\a.txt")).is_empty());

        // Redo (applying again) returns it to the original.
        apply_all(&store, &changes);
        assert!(store.assigned_ids(&url(r"C:\work\a.txt")).is_empty());
    }

    /// The Undo of a copy drops only the assignments of the copy destination. It does not touch the
    /// source.
    #[test]
    fn reverting_a_copy_only_drops_the_new_items_tags() {
        let (store, red, _) = store_with(&[&url(r"C:\work\a.txt")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            false,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );
        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(&fs, r"C:\work\a.txt", r"D:\dst\a.txt")),
        );
        apply_all(&store, &changes);

        revert_all(&store, &changes);
        assert_eq!(store.assigned_ids(&url(r"C:\work\a.txt")), vec![red]);
        assert!(store.assigned_ids(&url(r"D:\dst\a.txt")).is_empty());
    }

    /// Tags that were already attached to the destination are not erased by following (hit with an
    /// overwriting copy).
    #[test]
    fn the_destinations_own_tags_survive_the_follow() {
        let (store, red, blue) = store_with(&[&url(r"C:\work\a.txt")]);
        store.assign_all(&url(r"D:\dst\a.txt"), std::slice::from_ref(&blue));
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            false,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );

        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(&fs, r"C:\work\a.txt", r"D:\dst\a.txt")),
        );
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"D:\dst\a.txt")), vec![blue, red]);
    }

    /// For a transfer of items without assignments, no target of following appears (no save or
    /// redraw occurs).
    #[test]
    fn a_transfer_of_untagged_items_changes_nothing() {
        let (store, _, _) = store_with(&[]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\dst",
            &[(r"C:\work\a.txt", &url(r"C:\work\a.txt"))],
        );
        let changes = plan.resolve(
            &store,
            true,
            Some(&transfer_info(&fs, r"C:\work\a.txt", r"D:\dst\a.txt")),
        );
        assert!(changes.is_empty());
        assert!(!apply_all(&store, &changes));
    }

    /// Builds keys from the list of source items. For a row of a synthetic list (`tag://{id}`), the
    /// item path itself is the location.
    #[test]
    fn source_keys_follow_the_listings_own_rules() {
        let local = physical(r"C:\work");
        let keys = source_keys(Some(&local), [(Path::new(r"C:\work\a.txt"), "a.txt")]);
        assert_eq!(
            keys.get(Path::new(r"C:\work\a.txt")).map(String::as_str),
            Some(url(r"C:\work\a.txt").as_str())
        );

        let aggregate = VirtualPath::from_string("tag://t1");
        let cross = source_keys(
            Some(&aggregate),
            [(Path::new("sftp://host/home/alice/a.txt"), "a.txt")],
        );
        // Normal list of a connection FS: the item path is the **boundary form**, so without the
        // list's location the key cannot be derived. This is why the clipboard remembers the list
        // at copy time (`VirtualClipboardSource::listing`, PR #1775 review P2).
        let sftp = VirtualPath::from_string("sftp://host/remote");
        let with_listing = source_keys(Some(&sftp), [(Path::new("/remote/a.txt"), "a.txt")]);
        assert_eq!(
            with_listing
                .get(Path::new("/remote/a.txt"))
                .map(String::as_str),
            Some(
                sftp.join("a.txt")
                    .expect("a location that has children")
                    .to_canonical_url()
                    .as_str()
            )
        );
        let without_listing = source_keys(None, [(Path::new("/remote/a.txt"), "a.txt")]);
        assert!(
            without_listing[Path::new("/remote/a.txt")].starts_with("file://"),
            "without the list it turns into `file://`: {:?}",
            without_listing
        );

        // What a row of a synthetic list holds is the canonical URL itself. It is aligned to the
        // canonical form (completion of the default port, etc.) by round-trip.
        let canonical = VirtualPath::from_string("sftp://host/home/alice/a.txt").to_canonical_url();
        assert_eq!(
            cross
                .get(Path::new("sftp://host/home/alice/a.txt"))
                .map(String::as_str),
            Some(canonical.as_str())
        );
        assert!(canonical.starts_with("sftp://"), "{canonical}");
    }

    /// [`source_keys_of`] attaches the FS to the same derivation as [`source_keys`] (#2073).
    #[test]
    fn source_keys_of_attaches_the_fs_to_the_same_derivation() {
        let fs = mock_fs();
        let local = physical(r"C:\work");
        let table = source_keys_of(Some(&local), [(&fs, Path::new(r"C:\work\a.txt"), "a.txt")]);
        assert_eq!(
            table.get(fs.as_ref(), Path::new(r"C:\work\a.txt")),
            Some(&url(r"C:\work\a.txt"))
        );
        // It cannot be looked up from another FS (the key is the pair `(FS, path)`).
        assert_eq!(
            table.get(mock_fs().as_ref(), Path::new(r"C:\work\a.txt")),
            None
        );
    }

    // ─── Source keys of expanding transfers (#1984 / #1439) (PR#2070 review) ────────────

    /// One placement at expansion. `origin` is "the list of real names of the original parent as
    /// seen from the restore destination" and "the original real name", and `top_src` is the FS
    /// boundary path of the submitted top-level item.
    fn descended_placement(
        top_src: &str,
        origin_rel: &[&str],
        origin_name: &str,
    ) -> DescendedPlacement {
        DescendedPlacement {
            dest_name: None,
            dest_rel_dir: Vec::new(),
            origin: Some(crate::domain::file_system::DescendOrigin {
                rel_dir: origin_rel.iter().map(|s| s.to_string()).collect(),
                name: origin_name.to_string(),
            }),
            top_src: PathBuf::from(top_src),
        }
    }

    /// A child carried to the parent by lift (#1439) follows by building the source key from the
    /// placement even if it is not in the table at submission.
    ///
    /// Fails when: it makes the child out of scope (an implementation that merely does `continue`
    /// if the old `sources.get(fs, src)` is missing) — the tag attached to the lifted child remains
    /// at the old location.
    #[test]
    fn a_lifted_child_carries_its_tag_to_the_new_key() {
        let (store, red, _) = store_with(&[&url(r"C:\p\sub\a.txt")]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"C:\p", &[(r"C:\p\sub", &url(r"C:\p\sub"))]);
        let descended = HashMap::from([(
            PathBuf::from(r"C:\p\sub\a.txt"),
            descended_placement(r"C:\p\sub", &["sub"], "a.txt"),
        )]);

        let changes = plan.resolve(
            &store,
            true,
            Some(&info(
                vec![(
                    PathBuf::from(r"C:\p\sub\a.txt"),
                    PathBuf::from(r"C:\p\a.txt"),
                )],
                vec![SourceFs(fs.clone())],
                Vec::new(),
                Vec::new(),
                descended,
            )),
        );
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&url(r"C:\p\sub\a.txt")).is_empty());
        assert_eq!(store.assigned_ids(&url(r"C:\p\a.txt")), vec![red]);
    }

    /// If the lifted child is a folder, it follows together with what is under it (confirming that
    /// the rule "moves together with what is under it" that `subtree_changes` already has also
    /// works for keys derived from expansion).
    #[test]
    fn a_lifted_subfolder_carries_its_subtree() {
        let (store, red, _) = store_with(&[&url(r"C:\p\sub\inner\c.txt")]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"C:\p", &[(r"C:\p\sub", &url(r"C:\p\sub"))]);
        let descended = HashMap::from([(
            PathBuf::from(r"C:\p\sub\inner"),
            descended_placement(r"C:\p\sub", &["sub"], "inner"),
        )]);

        let changes = plan.resolve(
            &store,
            true,
            Some(&info(
                vec![(
                    PathBuf::from(r"C:\p\sub\inner"),
                    PathBuf::from(r"C:\p\inner"),
                )],
                vec![SourceFs(fs.clone())],
                Vec::new(),
                Vec::new(),
                descended,
            )),
        );
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&url(r"C:\p\sub\inner\c.txt")).is_empty());
        assert_eq!(store.assigned_ids(&url(r"C:\p\inner\c.txt")), vec![red]);
    }

    /// A file that fell to the name folded by descent aggregation (#1984) also follows by building
    /// the source key from the placement.
    #[test]
    fn a_flattened_descendant_carries_its_tag_with_the_folded_name() {
        let (store, red, _) = store_with(&[&url(r"C:\proj\img\a\x.png")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\out",
            &[(r"C:\proj\img", &url(r"C:\proj\img"))],
        );
        let descended = HashMap::from([(
            PathBuf::from(r"C:\proj\img\a\x.png"),
            descended_placement(r"C:\proj\img", &["img", "a"], "x.png"),
        )]);

        let changes = plan.resolve(
            &store,
            true,
            Some(&info(
                vec![(
                    PathBuf::from(r"C:\proj\img\a\x.png"),
                    PathBuf::from(r"D:\out\img_a_x.png"),
                )],
                vec![SourceFs(fs.clone())],
                Vec::new(),
                Vec::new(),
                descended,
            )),
        );
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&url(r"C:\proj\img\a\x.png")).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\out\img_a_x.png")), vec![red]);
    }

    /// One source folder removed by the cleanup of a move (#2029).
    fn removed_source(
        fs: &Arc<dyn FileSystem>,
        path: &str,
        top_src: &str,
        sub_dirs: &[&str],
    ) -> crate::application::job_manager::RemovedSource {
        crate::application::job_manager::RemovedSource {
            fs: SourceFs(fs.clone()),
            path: PathBuf::from(path),
            top_src: PathBuf::from(top_src),
            top_name: PathBuf::from(top_src)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            sub_dirs: sub_dirs.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// The results of folding `C:\p\Sub` (`a.txt`, `S\b.txt`) and moving it to `D:\out`, with `S`
    /// and `Sub` removed.
    fn flattened_sub_info(fs: &Arc<dyn FileSystem>) -> TransferUndoInfo {
        let mut i = info(
            vec![
                (
                    PathBuf::from(r"C:\p\Sub\a.txt"),
                    PathBuf::from(r"D:\out\Sub_a.txt"),
                ),
                (
                    PathBuf::from(r"C:\p\Sub\S\b.txt"),
                    PathBuf::from(r"D:\out\Sub_S_b.txt"),
                ),
            ],
            vec![SourceFs(fs.clone()), SourceFs(fs.clone())],
            Vec::new(),
            Vec::new(),
            HashMap::from([
                (
                    PathBuf::from(r"C:\p\Sub\a.txt"),
                    descended_placement(r"C:\p\Sub", &["Sub"], "a.txt"),
                ),
                (
                    PathBuf::from(r"C:\p\Sub\S\b.txt"),
                    descended_placement(r"C:\p\Sub", &["Sub", "S"], "b.txt"),
                ),
            ]),
        );
        i.removed_sources = vec![
            removed_source(fs, r"C:\p\Sub\S", r"C:\p\Sub", &["S"]),
            removed_source(fs, r"C:\p\Sub", r"C:\p\Sub", &[]),
        ];
        i
    }

    /// #2784: drops the assignments of the source folders (the starting point `Sub` and the
    /// subfolder `S`) that became empty and were removed by a move that folded the hierarchy, and
    /// restores them with Undo (`revert_all`). The tags of the carried files move to the landing of
    /// the folded name.
    ///
    /// Fails when: the key of the removed folder remains as a leftover / it does not come back with
    /// Undo.
    #[test]
    fn a_flattened_move_forgets_the_removed_source_folders() {
        let (store, red, _) = store_with(&[
            &url(r"C:\p\Sub"),
            &url(r"C:\p\Sub\S"),
            &url(r"C:\p\Sub\a.txt"),
            &url(r"C:\p\Sub\S\b.txt"),
        ]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[(r"C:\p\Sub", &url(r"C:\p\Sub"))]);

        let changes = plan.resolve(&store, true, Some(&flattened_sub_info(&fs)));
        assert!(apply_all(&store, &changes));

        for gone in [
            r"C:\p\Sub",
            r"C:\p\Sub\S",
            r"C:\p\Sub\a.txt",
            r"C:\p\Sub\S\b.txt",
        ] {
            assert!(store.assigned_ids(&url(gone)).is_empty(), "{gone}");
        }
        assert_eq!(
            store.assigned_ids(&url(r"D:\out\Sub_a.txt")),
            vec![red.clone()]
        );
        assert_eq!(
            store.assigned_ids(&url(r"D:\out\Sub_S_b.txt")),
            vec![red.clone()]
        );

        assert!(revert_all(&store, &changes));
        for back in [
            r"C:\p\Sub",
            r"C:\p\Sub\S",
            r"C:\p\Sub\a.txt",
            r"C:\p\Sub\S\b.txt",
        ] {
            assert_eq!(store.assigned_ids(&url(back)), vec![red.clone()], "{back}");
        }
    }

    /// #2784: the change of a removed folder is counted in the spans of all the items that were
    /// under it — if the total of the spans does not match the length of the list of changes, the
    /// record loses its per-item boundaries (#2496), and counting in only one item would, with a
    /// partial Undo that "Skip"s that item, not return the tag to the recreated parent (PR#2793
    /// review P2).
    ///
    /// Fails when: the folder's change is not counted in any span / it is counted for an item that
    /// is not under it / it is counted for only part of what is under it.
    #[test]
    fn removed_folder_forgets_are_counted_in_the_spans_of_every_item_under_it() {
        let (store, red, _) = store_with(&[
            &url(r"C:\p\Sub"),
            &url(r"C:\p\Sub\S"),
            &url(r"C:\p\Sub\S\b.txt"),
        ]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[(r"C:\p\Sub", &url(r"C:\p\Sub"))]);
        let info = flattened_sub_info(&fs);

        let (changes, spans) = plan.resolve_with_spans(&store, true, Some(&info));
        let spans = spans.expect("a move returns boundaries");
        let forgotten = |p: &str| TagKeyChange::Forgotten {
            key: url(p),
            tags: vec![red.clone()],
        };
        assert_eq!(
            changes,
            vec![
                forgotten(r"C:\p\Sub"),
                TagKeyChange::Moved {
                    from: url(r"C:\p\Sub\S\b.txt"),
                    to: url(r"D:\out\Sub_S_b.txt"),
                    tags: vec![red.clone()],
                },
                forgotten(r"C:\p\Sub\S"),
                forgotten(r"C:\p\Sub"),
            ],
            "the starting point Sub has the spans of both a.txt and b.txt under it, and S has the span of b.txt under it"
        );
        assert_eq!(
            spans,
            vec![
                (PathBuf::from(r"C:\p\Sub\a.txt"), 1),
                (PathBuf::from(r"C:\p\Sub\S\b.txt"), 3),
            ]
        );
        assert!(plan.unrecorded_changes(&store, Some(&info)).is_empty());
    }

    /// #2784: a folder that no item passes under (`E`, which was empty from the start) is not
    /// recreated by Undo, so it is not put in the record and is applied only in the forward
    /// direction (`unrecorded_changes`).
    ///
    /// Fails when: it is put in the record (Undo's cancellation returns the tag to the `E` with no
    /// entity and regenerates a leftover) / it is not applied (the key of `E` remains as a
    /// leftover).
    #[test]
    fn a_removed_folder_without_items_under_it_is_forgotten_unrecorded() {
        let (store, red, _) = store_with(&[&url(r"C:\p\Sub\E")]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[(r"C:\p\Sub", &url(r"C:\p\Sub"))]);
        let mut info = flattened_sub_info(&fs);
        info.removed_sources
            .insert(0, removed_source(&fs, r"C:\p\Sub\E", r"C:\p\Sub", &["E"]));

        let (changes, _) = plan.resolve_with_spans(&store, true, Some(&info));
        assert!(changes.is_empty(), "{changes:?}");
        assert_eq!(
            plan.unrecorded_changes(&store, Some(&info)),
            vec![TagKeyChange::Forgotten {
                key: url(r"C:\p\Sub\E"),
                tags: vec![red],
            }]
        );
        // A copy has no cleanup.
        let copy = transfer(&fs, false, r"D:\out", &[(r"C:\p\Sub", &url(r"C:\p\Sub"))]);
        assert!(copy.unrecorded_changes(&store, Some(&info)).is_empty());
    }

    /// #2784: the key of a subfolder of a MEGA source is the apex's key strung with the boundary
    /// path's relative segments (handles). Stringing real names would give a nonexistent key
    /// (`…/SUBC0003/S`).
    ///
    /// Fails when: it strings the real names of `sub_dirs` even for MEGA.
    #[test]
    fn a_removed_mega_folder_is_forgotten_by_its_handle_chain() {
        let sub = format!("{MEGA_SUB}/DIRS0004");
        let (store, _, _) = store_with(&[&sub]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[("/DIRA0001/SUBC0003", MEGA_SUB)]);
        let mut info = transfer_info(&fs, "/DIRA0001/SUBC0003/DIRS0004/FILE0005", r"D:\out\b.txt");
        info.descended_placements = HashMap::from([(
            PathBuf::from("/DIRA0001/SUBC0003/DIRS0004/FILE0005"),
            descended_placement("/DIRA0001/SUBC0003", &["Sub", "S"], "b.txt"),
        )]);
        info.removed_sources = vec![removed_source(
            &fs,
            "/DIRA0001/SUBC0003/DIRS0004",
            "/DIRA0001/SUBC0003",
            &["S"],
        )];

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));
        assert!(store.assigned_ids(&sub).is_empty(), "{changes:?}");
    }

    /// #2784: a folder without assignments makes no change (an empty `Forgotten` is not stacked).
    #[test]
    fn an_untagged_removed_folder_makes_no_change() {
        let (store, red, _) = store_with(&[&url(r"C:\p\Sub\a.txt")]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[(r"C:\p\Sub", &url(r"C:\p\Sub"))]);

        let changes = plan.resolve(&store, true, Some(&flattened_sub_info(&fs)));
        assert_eq!(
            changes,
            vec![TagKeyChange::Moved {
                from: url(r"C:\p\Sub\a.txt"),
                to: url(r"D:\out\Sub_a.txt"),
                tags: vec![red],
            }]
        );
    }

    /// #2784: the key of a subfolder of a flat-ID cloud (Google Drive) is that folder's own
    /// boundary path (`gdrive://{id}`). Stringing names onto the apex's key would give a
    /// nonexistent key.
    ///
    /// Fails when: it strings real names even for flat IDs.
    #[test]
    fn a_removed_flat_id_folder_is_forgotten_by_its_own_id() {
        let sub_key = VirtualPath::from_string("gdrive://sub1").to_canonical_url();
        let (store, _, _) = store_with(&[&sub_key]);
        let fs = mock_fs();
        let top_key = VirtualPath::from_string("gdrive://top1").to_canonical_url();
        let plan = transfer(&fs, true, r"D:\out", &[("gdrive://top1", &top_key)]);
        let mut i = info(
            vec![(
                PathBuf::from("gdrive://child1"),
                PathBuf::from(r"D:\out\Top_S_b.txt"),
            )],
            vec![SourceFs(fs.clone())],
            Vec::new(),
            Vec::new(),
            HashMap::from([(
                PathBuf::from("gdrive://child1"),
                descended_placement("gdrive://top1", &["Top", "S"], "b.txt"),
            )]),
        );
        i.removed_sources = vec![removed_source(
            &fs,
            "gdrive://sub1",
            "gdrive://top1",
            &["S"],
        )];

        let changes = plan.resolve(&store, true, Some(&i));
        assert!(apply_all(&store, &changes));
        assert!(store.assigned_ids(&sub_key).is_empty());
    }

    /// #2784: a folder of the same boundary path removed on a different source FS is looked up by
    /// that FS's apex key (#2073). A folder on an FS not in the table at submission is not touched.
    #[test]
    fn a_removed_folder_of_an_unknown_fs_is_left_alone() {
        let (store, _, _) = store_with(&[&url(r"C:\p\Sub")]);
        let fs = mock_fs();
        let other = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[(r"C:\p\Sub", &url(r"C:\p\Sub"))]);
        let mut i = flattened_sub_info(&fs);
        i.removed_sources = vec![removed_source(&other, r"C:\p\Sub", r"C:\p\Sub", &[])];

        let changes = plan.resolve(&store, true, Some(&i));
        assert!(
            !changes
                .iter()
                .any(|c| matches!(c, TagKeyChange::Forgotten { .. })),
            "{changes:?}"
        );
    }

    /// An expanded item whose `origin` is `None` (the list carried the location, etc.; the "cannot
    /// be derived" of #2033) stays out of scope as before — what cannot be derived is not turned
    /// into a default place (#1947).
    #[test]
    fn a_descendant_without_an_origin_is_left_alone() {
        let (store, _, _) = store_with(&[&url(r"C:\p\sub\x.txt")]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"C:\p", &[(r"C:\p\sub", &url(r"C:\p\sub"))]);
        let descended = HashMap::from([(
            PathBuf::from(r"C:\p\sub\x.txt"),
            DescendedPlacement {
                dest_name: None,
                dest_rel_dir: Vec::new(),
                origin: None,
                top_src: PathBuf::from(r"C:\p\sub"),
            },
        )]);

        let changes = plan.resolve(
            &store,
            true,
            Some(&info(
                vec![(
                    PathBuf::from(r"C:\p\sub\x.txt"),
                    PathBuf::from(r"C:\p\x.txt"),
                )],
                vec![SourceFs(fs.clone())],
                Vec::new(),
                Vec::new(),
                descended,
            )),
        );
        assert!(changes.is_empty());
    }

    /// A child that descended from a flat-ID cloud (Google Drive) and was carried follows even
    /// without `origin` (PR#2070 re-review). Google Drive can put `/` in a name, so there are
    /// children for which `origin_of` returns `None`, but the key is the child's own id
    /// (`gdrive://{id}`) and is settled regardless of the name.
    ///
    /// Fails when: it looks at the presence of `origin` before the flat-ID decision (only children
    /// whose name contains `/` drop out of following).
    #[test]
    fn a_flat_id_descendant_follows_even_without_an_origin() {
        let child_key = VirtualPath::from_string("gdrive://child1").to_canonical_url();
        let (store, red, _) = store_with(&[&child_key]);
        let fs = mock_fs();
        let top_key = VirtualPath::from_string("gdrive://top1").to_canonical_url();
        let plan = transfer(&fs, true, r"D:\out", &[("gdrive://top1", &top_key)]);
        let descended = HashMap::from([(
            PathBuf::from("gdrive://child1"),
            DescendedPlacement {
                dest_name: Some("img_a_b.png".to_string()),
                dest_rel_dir: Vec::new(),
                // The name `a/b.png` cannot be interpreted as a one-level child, so `origin_of` is
                // `None`.
                origin: None,
                top_src: PathBuf::from("gdrive://top1"),
            },
        )]);

        let changes = plan.resolve(
            &store,
            true,
            Some(&info(
                vec![(
                    PathBuf::from("gdrive://child1"),
                    PathBuf::from(r"D:\out\img_a_b.png"),
                )],
                vec![SourceFs(fs.clone())],
                Vec::new(),
                Vec::new(),
                descended,
            )),
        );
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&child_key).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\out\img_a_b.png")), vec![red]);
    }

    // ─── #2073: cross-cutting aggregate lists that separate the source FS (the same boundary path
    // on different connection destinations) ────────────

    /// Separate tags attached to the same boundary path (`/home/a.txt`) of different connection
    /// destinations each follow to their own destination. Fails in an implementation that keeps
    /// only one, drops both, or looks up by path alone.
    #[test]
    fn two_sources_with_the_same_boundary_path_move_their_own_tags() {
        let fs_a = mock_fs();
        let fs_b = mock_fs();
        let key_a = VirtualPath::from_string("sftp://host-a/home/a.txt").to_canonical_url();
        let key_b = VirtualPath::from_string("sftp://host-b/home/a.txt").to_canonical_url();

        let store = TagManager::new();
        let tag1 = store.create("tag1", TagColor::Red).id;
        let tag2 = store.create("tag2", TagColor::Blue).id;
        store.assign_all(&key_a, std::slice::from_ref(&tag1));
        store.assign_all(&key_b, std::slice::from_ref(&tag2));

        let mut sources = TagSourceKeys::default();
        sources.insert(&fs_a, PathBuf::from("/home/a.txt"), key_a.clone());
        sources.insert(&fs_b, PathBuf::from("/home/a.txt"), key_b.clone());
        let plan = TagFollowPlan::Transfer {
            dest_fs: None,
            is_move: true,
            dest_dir: physical(r"C:\d"),
            sources,
            rel_dirs: HashMap::new(),
        };

        let changes = plan.resolve(
            &store,
            true,
            Some(&info(
                vec![
                    (PathBuf::from("/home/a.txt"), PathBuf::from(r"C:\d\a.txt")),
                    (
                        PathBuf::from("/home/a.txt"),
                        PathBuf::from(r"C:\d\a (2).txt"),
                    ),
                ],
                vec![SourceFs(fs_a.clone()), SourceFs(fs_b.clone())],
                Vec::new(),
                Vec::new(),
                HashMap::new(),
            )),
        );
        assert_eq!(changes.len(), 2, "one for each destination: {changes:?}");
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"C:\d\a.txt")), vec![tag1]);
        assert_eq!(store.assigned_ids(&url(r"C:\d\a (2).txt")), vec![tag2]);
        assert!(store.assigned_ids(&key_a).is_empty());
        assert!(store.assigned_ids(&key_b).is_empty());
    }

    /// With the same boundary path on different connection destinations, when only one (host-b)
    /// failed to delete the source, what remains is only host-b's item — host-a was removed so it
    /// moves, and host-b is copied (PR#2547 review). Fails when: it looks up what remains by
    /// boundary path alone (even the removed host-a becomes a copy, and the assignment of the old
    /// key becomes a leftover).
    #[test]
    fn a_retained_source_does_not_shadow_the_same_path_on_another_host() {
        let fs_a = mock_fs();
        let fs_b = mock_fs();
        let key_a = VirtualPath::from_string("sftp://host-a/home/a.txt").to_canonical_url();
        let key_b = VirtualPath::from_string("sftp://host-b/home/a.txt").to_canonical_url();

        let store = TagManager::new();
        let tag1 = store.create("tag1", TagColor::Red).id;
        let tag2 = store.create("tag2", TagColor::Blue).id;
        store.assign_all(&key_a, std::slice::from_ref(&tag1));
        store.assign_all(&key_b, std::slice::from_ref(&tag2));

        let mut sources = TagSourceKeys::default();
        sources.insert(&fs_a, PathBuf::from("/home/a.txt"), key_a.clone());
        sources.insert(&fs_b, PathBuf::from("/home/a.txt"), key_b.clone());
        let plan = TagFollowPlan::Transfer {
            dest_fs: None,
            is_move: true,
            dest_dir: physical(r"C:\d"),
            sources,
            rel_dirs: HashMap::new(),
        };

        let mut info = info(
            vec![
                (PathBuf::from("/home/a.txt"), PathBuf::from(r"C:\d\a.txt")),
                (
                    PathBuf::from("/home/a.txt"),
                    PathBuf::from(r"C:\d\a (2).txt"),
                ),
            ],
            vec![SourceFs(fs_a.clone()), SourceFs(fs_b.clone())],
            Vec::new(),
            Vec::new(),
            HashMap::new(),
        );
        // Only host-b failed to delete the source.
        info.move_source_retained = true;
        info.retained_sources = vec![(SourceFs(fs_b.clone()), PathBuf::from("/home/a.txt"))];

        let changes = plan.resolve(&store, true, Some(&info));
        assert_eq!(changes.len(), 2, "one for each destination: {changes:?}");
        apply_all(&store, &changes);

        // host-a moved (there is no assignment on the old key, and it attaches at the destination).
        assert!(store.assigned_ids(&key_a).is_empty());
        assert_eq!(store.assigned_ids(&url(r"C:\d\a.txt")), vec![tag1]);
        // host-b's source remained, so it is a copy (the assignment on the old key also remains).
        assert_eq!(store.assigned_ids(&key_b), vec![tag2.clone()]);
        assert_eq!(store.assigned_ids(&url(r"C:\d\a (2).txt")), vec![tag2]);
    }

    /// A partially failed permanent deletion forgets only the part for the source FS that can be
    /// said to have been removed. It does not drag in the assignments of another connection
    /// destination with the same boundary path.
    #[test]
    fn forget_narrows_by_source_fs_on_partial_failure() {
        let fs_a = mock_fs();
        let fs_b = mock_fs();
        let key_a = VirtualPath::from_string("sftp://host-a/home/a.txt").to_canonical_url();
        let key_b = VirtualPath::from_string("sftp://host-b/home/a.txt").to_canonical_url();

        let store = TagManager::new();
        let tag = store.create("tag", TagColor::Red).id;
        store.assign_all(&key_a, std::slice::from_ref(&tag));
        store.assign_all(&key_b, std::slice::from_ref(&tag));

        let mut sources = TagSourceKeys::default();
        sources.insert(&fs_a, PathBuf::from("/home/a.txt"), key_a.clone());
        sources.insert(&fs_b, PathBuf::from("/home/a.txt"), key_b.clone());
        let plan = TagFollowPlan::Forget { sources };

        // Only host-b was removed (failure).
        let changes = plan.resolve(
            &store,
            false,
            Some(&info(
                Vec::new(),
                Vec::new(),
                vec![PathBuf::from("/home/a.txt")],
                vec![SourceFs(fs_b.clone())],
                HashMap::new(),
            )),
        );
        apply_all(&store, &changes);

        assert!(store.assigned_ids(&key_b).is_empty(), "host-b forgotten");
        assert_eq!(store.assigned_ids(&key_a), vec![tag], "host-a remains");
    }

    /// When the list of the results' source FSes does not match the item count, it is excluded as a
    /// whole rather than silently truncated with `zip` (the same "do not fall to the default" rule
    /// as #1947).
    #[test]
    fn resolve_refuses_an_outcome_whose_fs_column_is_misaligned() {
        let fs = mock_fs();
        let (store, _, _) = store_with(&[&url(r"C:\work\a.txt"), &url(r"C:\work\b.txt")]);
        let plan = transfer(
            &fs,
            true,
            r"D:\dst",
            &[
                (r"C:\work\a.txt", &url(r"C:\work\a.txt")),
                (r"C:\work\b.txt", &url(r"C:\work\b.txt")),
            ],
        );

        let changes = plan.resolve(
            &store,
            true,
            Some(&info(
                vec![
                    (
                        PathBuf::from(r"C:\work\a.txt"),
                        PathBuf::from(r"D:\dst\a.txt"),
                    ),
                    (
                        PathBuf::from(r"C:\work\b.txt"),
                        PathBuf::from(r"D:\dst\b.txt"),
                    ),
                ],
                vec![SourceFs(fs.clone())], // There are 2 items but only 1 FS.
                Vec::new(),
                Vec::new(),
                HashMap::new(),
            )),
        );
        assert!(
            changes.is_empty(),
            "results whose list of source FSes is off are out of scope on the transfer side too"
        );

        let forget_plan = forget(
            &fs,
            &[
                (r"C:\work\a.txt", &url(r"C:\work\a.txt")),
                (r"C:\work\b.txt", &url(r"C:\work\b.txt")),
            ],
        );
        let changes = forget_plan.resolve(
            &store,
            false,
            Some(&info(
                Vec::new(),
                Vec::new(),
                vec![
                    PathBuf::from(r"C:\work\a.txt"),
                    PathBuf::from(r"C:\work\b.txt"),
                ],
                vec![SourceFs(fs.clone())], // There are 2 deleted items but only 1 FS.
                HashMap::new(),
            )),
        );
        assert!(
            changes.is_empty(),
            "results whose list of source FSes is off are out of scope on the deletion side too"
        );
    }

    /// An item split into children by expansion (lift, descent aggregation) is also tied to the
    /// correct parent key for each source FS. Children of different connection destinations with
    /// the same boundary path are not mixed up.
    #[test]
    fn descended_children_of_two_hosts_follow_their_own_top_key() {
        let fs_a = mock_fs();
        let fs_b = mock_fs();
        let top_a = VirtualPath::from_string("sftp://host-a/A").to_canonical_url();
        let top_b = VirtualPath::from_string("sftp://host-b/A").to_canonical_url();
        let child_a = VirtualPath::from_string("sftp://host-a/A/x").to_canonical_url();
        let child_b = VirtualPath::from_string("sftp://host-b/A/x").to_canonical_url();

        let store = TagManager::new();
        let tag1 = store.create("tag1", TagColor::Red).id;
        let tag2 = store.create("tag2", TagColor::Blue).id;
        store.assign_all(&child_a, std::slice::from_ref(&tag1));
        store.assign_all(&child_b, std::slice::from_ref(&tag2));

        let mut sources = TagSourceKeys::default();
        sources.insert(&fs_a, PathBuf::from("/A"), top_a);
        sources.insert(&fs_b, PathBuf::from("/A"), top_b);
        let plan = TagFollowPlan::Transfer {
            dest_fs: None,
            is_move: true,
            dest_dir: physical(r"D:\d"),
            sources,
            rel_dirs: HashMap::new(),
        };
        // The child's boundary path overlaps as `/A/x` on both hosts, but the contents of
        // `DescendedPlacement` are decided only by the structure so the same contents are fine
        // (`top_src` is looked up separately by the source FS).
        let descended = HashMap::from([(
            PathBuf::from("/A/x"),
            descended_placement("/A", &["A"], "x"),
        )]);

        let changes = plan.resolve(
            &store,
            true,
            Some(&info(
                vec![
                    (PathBuf::from("/A/x"), PathBuf::from(r"D:\d\x")),
                    (PathBuf::from("/A/x"), PathBuf::from(r"D:\d\x (2)")),
                ],
                vec![SourceFs(fs_a.clone()), SourceFs(fs_b.clone())],
                Vec::new(),
                Vec::new(),
                descended,
            )),
        );
        apply_all(&store, &changes);

        assert_eq!(store.assigned_ids(&url(r"D:\d\x")), vec![tag1]);
        assert_eq!(store.assigned_ids(&url(r"D:\d\x (2)")), vec![tag2]);
        assert!(store.assigned_ids(&child_a).is_empty());
        assert!(store.assigned_ids(&child_b).is_empty());
    }

    // ─── #2531: what is under a flat-ID folder when carried to another FS ────────────

    fn flat_key(s: &str) -> String {
        VirtualPath::from_string(s).to_canonical_url()
    }

    fn descendant(
        src: &str,
        dest: &str,
        rel: &[&str],
    ) -> crate::application::job_manager::DescendantLanding {
        crate::application::job_manager::DescendantLanding {
            whole: false,
            src: PathBuf::from(src),
            dest: PathBuf::from(dest),
            rel_dir: rel.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// The results of carrying `gdrive://top` to `D:\out\Top`. What is under it is `a.txt`, `S` and
    /// `S\b.txt`.
    fn flat_folder_info(fs: &Arc<dyn FileSystem>) -> TransferUndoInfo {
        let mut info = transfer_info(fs, "gdrive://top", r"D:\out\Top");
        info.descendant_items = HashMap::from([(
            PathBuf::from("gdrive://top"),
            vec![
                descendant("gdrive://a", r"D:\out\Top\a.txt", &["Top"]),
                descendant("gdrive://s", r"D:\out\Top\S", &["Top"]),
                descendant("gdrive://b", r"D:\out\Top\S\b.txt", &["Top", "S"]),
            ],
        )]);
        info
    }

    /// Moving a flat-ID folder moves the tags of what is under it (children, grandchildren) to the
    /// keys of the destination's hierarchy. The child's key `gdrive://{id}` is not under the
    /// parent's key, so it cannot be picked by prefix. Fails when: it does not read the landings of
    /// what is under it (`descendant_items`).
    #[test]
    fn moving_a_flat_id_folder_to_a_local_dir_moves_descendant_tags() {
        let (store, red, _) = store_with(&[&flat_key("gdrive://a"), &flat_key("gdrive://b")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\out",
            &[("gdrive://top", &flat_key("gdrive://top"))],
        );

        let changes = plan.resolve(&store, true, Some(&flat_folder_info(&fs)));
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&flat_key("gdrive://a")).is_empty());
        assert!(store.assigned_ids(&flat_key("gdrive://b")).is_empty());
        assert_eq!(
            store.assigned_ids(&url(r"D:\out\Top\a.txt")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&url(r"D:\out\Top\S\b.txt")), vec![red]);
    }

    /// For a copy, the tags of what is under it are copied (they also remain at the source).
    #[test]
    fn copying_a_flat_id_folder_copies_descendant_tags() {
        let (store, red, _) = store_with(&[&flat_key("gdrive://b")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            false,
            r"D:\out",
            &[("gdrive://top", &flat_key("gdrive://top"))],
        );

        let changes = plan.resolve(&store, true, Some(&flat_folder_info(&fs)));
        assert!(apply_all(&store, &changes));

        assert_eq!(
            store.assigned_ids(&flat_key("gdrive://b")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&url(r"D:\out\Top\S\b.txt")), vec![red]);
    }

    // ─── #2764: what is under a MEGA folder when carried to another FS ────────────

    /// The results of carrying MEGA's `SUBC0003` (display name `Sub`) to `D:\out\Sub`. What is
    /// under it is `FILE0002` (`a.txt`), `DIRS0004` (`S`) and `DIRS0004/FILE0005` (`S\b.txt`).
    fn mega_folder_info(fs: &Arc<dyn FileSystem>) -> TransferUndoInfo {
        let mut info = transfer_info(fs, "/DIRA0001/SUBC0003", r"D:\out\Sub");
        info.descendant_items = HashMap::from([(
            PathBuf::from("/DIRA0001/SUBC0003"),
            vec![
                descendant("/DIRA0001/SUBC0003/FILE0002", r"D:\out\Sub\a.txt", &["Sub"]),
                descendant("/DIRA0001/SUBC0003/DIRS0004", r"D:\out\Sub\S", &["Sub"]),
                descendant(
                    "/DIRA0001/SUBC0003/DIRS0004/FILE0005",
                    r"D:\out\Sub\S\b.txt",
                    &["Sub", "S"],
                ),
            ],
        )]);
        info
    }

    /// Moving a MEGA folder to local moves the tags of the apex and what is under it to the keys of
    /// the destination's names. The segments of the keys under it are handles, so prefix
    /// replacement would give a nonexistent key `D:\out\Sub\FILE0002`. Fails when: it moves what is
    /// under it by prefix / it does not read the recorded landings of what is under it.
    #[test]
    fn moving_a_mega_folder_to_a_local_dir_moves_descendant_tags_by_name() {
        let a = format!("{MEGA_SUB}/FILE0002");
        let b = format!("{MEGA_SUB}/DIRS0004/FILE0005");
        let (store, red, _) = store_with(&[MEGA_SUB, &a, &b]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[("/DIRA0001/SUBC0003", MEGA_SUB)]);

        let changes = plan.resolve(&store, true, Some(&mega_folder_info(&fs)));
        assert!(apply_all(&store, &changes));

        for gone in [MEGA_SUB, &a, &b] {
            assert!(store.assigned_ids(gone).is_empty(), "{gone}");
        }
        assert!(store.assigned_ids(&url(r"D:\out\Sub\FILE0002")).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\out\Sub")), vec![red.clone()]);
        assert_eq!(
            store.assigned_ids(&url(r"D:\out\Sub\a.txt")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&url(r"D:\out\Sub\S\b.txt")), vec![red]);
    }

    /// For a copy, the tags of what is under it are copied to the keys of the names (they also
    /// remain at the source). Fails when: it copies what is under it by prefix even for a copy.
    #[test]
    fn copying_a_mega_folder_copies_descendant_tags_by_name() {
        let b = format!("{MEGA_SUB}/DIRS0004/FILE0005");
        let (store, red, _) = store_with(&[&b]);
        let fs = mock_fs();
        let plan = transfer(&fs, false, r"D:\out", &[("/DIRA0001/SUBC0003", MEGA_SUB)]);

        let changes = plan.resolve(&store, true, Some(&mega_folder_info(&fs)));
        assert!(apply_all(&store, &changes));

        assert_eq!(store.assigned_ids(&b), vec![red.clone()]);
        assert!(
            store
                .assigned_ids(&url(r"D:\out\Sub\DIRS0004\FILE0005"))
                .is_empty()
        );
        assert_eq!(store.assigned_ids(&url(r"D:\out\Sub\S\b.txt")), vec![red]);
    }

    // ─── #2780: expansion (Flatten / Lift) where the source is MEGA ────────────

    /// The boundary path of MEGA's grandchild `DIRS0004/FILE0005` (`S\b.txt`).
    const MEGA_GRANDCHILD_SRC: &str = "/DIRA0001/SUBC0003/DIRS0004/FILE0005";

    /// The results of carrying one expanded child (the source is MEGA's `SUBC0003`).
    fn descended_mega_info(
        fs: &Arc<dyn FileSystem>,
        src: &str,
        dest: &str,
        placement: DescendedPlacement,
    ) -> TransferUndoInfo {
        info(
            vec![(PathBuf::from(src), PathBuf::from(dest))],
            vec![SourceFs(fs.clone())],
            Vec::new(),
            Vec::new(),
            HashMap::from([(PathBuf::from(src), placement)]),
        )
    }

    /// Descent-flattening a MEGA folder to local moves the tags of the folded grandchild to the key
    /// of the destination's name. Fails when: it builds the child's source key from the real names
    /// of `origin` (`…/SUBC0003/S/b.txt` is a nonexistent key, the assignment is not found and it
    /// does not follow).
    #[test]
    fn a_flattened_mega_descendant_carries_its_tag_by_name() {
        let b = format!("{MEGA_SUB}/DIRS0004/FILE0005");
        let (store, red, _) = store_with(&[&b]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[("/DIRA0001/SUBC0003", MEGA_SUB)]);
        let info = descended_mega_info(
            &fs,
            MEGA_GRANDCHILD_SRC,
            r"D:\out\Sub_S_b.txt",
            descended_placement("/DIRA0001/SUBC0003", &["Sub", "S"], "b.txt"),
        );

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&b).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\out\Sub_S_b.txt")), vec![red]);
    }

    /// Lifting a MEGA child folder to local moves the tags of the child and of what is under it
    /// (the recorded landings) to the keys of names. Fails when: it builds the child's source key
    /// from real names (neither the child's assignment nor the source key of what is under it is
    /// found).
    #[test]
    fn a_lifted_mega_subfolder_carries_its_descendants_by_name() {
        let s = format!("{MEGA_SUB}/DIRS0004");
        let b = format!("{MEGA_SUB}/DIRS0004/FILE0005");
        let (store, red, _) = store_with(&[&s, &b]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[("/DIRA0001/SUBC0003", MEGA_SUB)]);
        let child_src = "/DIRA0001/SUBC0003/DIRS0004";
        let mut info = descended_mega_info(
            &fs,
            child_src,
            r"D:\out\S",
            descended_placement("/DIRA0001/SUBC0003", &["Sub"], "S"),
        );
        info.descendant_items = HashMap::from([(
            PathBuf::from(child_src),
            vec![descendant(MEGA_GRANDCHILD_SRC, r"D:\out\S\b.txt", &["S"])],
        )]);

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&s).is_empty());
        assert!(store.assigned_ids(&b).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\out\S")), vec![red.clone()]);
        assert_eq!(store.assigned_ids(&url(r"D:\out\S\b.txt")), vec![red]);
    }

    /// In a lift within the same MEGA (native move, the handle does not change), the tags of what
    /// is under the child move to under the parent's chain. Fails when: it builds the child's
    /// source key from real names (the prefix does not hit the assignments).
    #[test]
    fn a_mega_descendant_lifted_natively_keeps_its_handle_chain() {
        let b = format!("{MEGA_SUB}/DIRS0004/FILE0005");
        let (store, red, _) = store_with(&[&b]);
        let fs = mock_fs();
        let plan = TagFollowPlan::Transfer {
            is_move: true,
            dest_dir: VirtualPath::from_string("mega://me@example.com/DIRA0001"),
            sources: TagSourceKeys::single_fs(
                fs.clone(),
                [(PathBuf::from("/DIRA0001/SUBC0003"), MEGA_SUB.to_string())].into(),
            ),
            rel_dirs: HashMap::new(),
            dest_fs: Some(SourceFs(fs.clone())),
        };
        let info = descended_mega_info(
            &fs,
            "/DIRA0001/SUBC0003/DIRS0004",
            "/DIRA0001/DIRS0004",
            descended_placement("/DIRA0001/SUBC0003", &["Sub"], "S"),
        );

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&b).is_empty());
        assert_eq!(
            store.assigned_ids("mega://me@example.com/DIRA0001/DIRS0004/FILE0005"),
            vec![red]
        );
    }

    /// Carrying an expanded MEGA grandchild to another MEGA (another FS instance) moves the tag to
    /// the new handle the job recorded (streaming, the route of #2763). For a copy it also remains
    /// at the source. Fails when: it builds the child's source key from real names / it does not
    /// pass the correct source key to the streaming route.
    #[test]
    fn a_flattened_mega_descendant_streamed_into_another_mega_follows_the_new_handle() {
        let b = format!("{MEGA_SUB}/DIRS0004/FILE0005");
        for is_move in [true, false] {
            let (store, red, _) = store_with(&[&b]);
            let src_fs = mock_fs();
            let dest_fs = mock_fs();
            let plan = into_mega(&src_fs, &dest_fs, is_move, "/DIRA0001/SUBC0003", MEGA_SUB);
            let info = descended_mega_info(
                &src_fs,
                MEGA_GRANDCHILD_SRC,
                "/DIRB0002/NEWFIL01",
                descended_placement("/DIRA0001/SUBC0003", &["Sub", "S"], "b.txt"),
            );

            let changes = plan.resolve(&store, true, Some(&info));
            assert!(apply_all(&store, &changes), "is_move={is_move}");

            let to = format!("{MEGA_DEST}/NEWFIL01");
            assert_eq!(
                store.assigned_ids(&to),
                vec![red.clone()],
                "is_move={is_move}"
            );
            let left = store.assigned_ids(&b);
            if is_move {
                assert!(left.is_empty(), "a move removes the source assignment");
            } else {
                assert_eq!(left, vec![red], "a copy leaves the source assignment");
            }
        }
    }

    /// A MEGA child follows even without `origin` — the key is a chain of handles and is settled
    /// regardless of the name. Fails when: it looks at the presence of `origin` before the MEGA
    /// decision.
    #[test]
    fn a_mega_descendant_follows_even_without_an_origin() {
        let b = format!("{MEGA_SUB}/DIRS0004/FILE0005");
        let (store, red, _) = store_with(&[&b]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[("/DIRA0001/SUBC0003", MEGA_SUB)]);
        let info = descended_mega_info(
            &fs,
            MEGA_GRANDCHILD_SRC,
            r"D:\out\Sub_S_b.txt",
            DescendedPlacement {
                dest_name: Some("Sub_S_b.txt".to_string()),
                dest_rel_dir: Vec::new(),
                origin: None,
                top_src: PathBuf::from("/DIRA0001/SUBC0003"),
            },
        );

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&b).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\out\Sub_S_b.txt")), vec![red]);
    }

    /// In a move where the source remains (it includes a converted item / deleting the source
    /// failed), the tags of what is under it are copied rather than moved. The child is still on
    /// Drive, so moving would strip the tag from the entity that remains (self-review high). Fails
    /// when: it makes `Moved` without looking at the item's `retained_sources`.
    #[test]
    fn a_move_that_keeps_its_sources_copies_descendant_tags() {
        let (store, red, _) = store_with(&[&flat_key("gdrive://a")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\out",
            &[("gdrive://top", &flat_key("gdrive://top"))],
        );
        let mut info = flat_folder_info(&fs);
        info.retained_sources
            .push((SourceFs(fs.clone()), PathBuf::from("gdrive://top")));

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert_eq!(
            store.assigned_ids(&flat_key("gdrive://a")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&url(r"D:\out\Top\a.txt")), vec![red]);
    }

    /// In a move where the source remains, the top-level item's own tag is also copied rather than
    /// moved (#2543). A folder that contains a Google Doc stays on Drive as `Converted`, so moving
    /// would strip the tag from the remaining `Top`, and it would attach only to the local copy.
    /// Fails when: it passes the job's `is_move` as it is to the apex's `subtree_changes`.
    #[test]
    fn a_move_that_keeps_its_top_level_source_copies_its_tag() {
        let (store, red, _) = store_with(&[&flat_key("gdrive://top")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\out",
            &[("gdrive://top", &flat_key("gdrive://top"))],
        );
        let mut info = flat_folder_info(&fs);
        info.retained_sources
            .push((SourceFs(fs.clone()), PathBuf::from("gdrive://top")));

        let changes = plan.resolve(&store, true, Some(&info));
        assert_eq!(
            changes,
            vec![TagKeyChange::Copied {
                to: url(r"D:\out\Top"),
                tags: vec![red.clone()],
            }]
        );
        assert!(apply_all(&store, &changes));

        assert_eq!(
            store.assigned_ids(&flat_key("gdrive://top")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&url(r"D:\out\Top")), vec![red]);
    }

    /// Also when deleting the source failed for a path-type source (SFTP), the apex and what is
    /// picked up under it by prefix are copied rather than moved (#2543). What is under it is
    /// picked up by prefix, not by `descendant_items`, so it does not ride on the route of #2531
    /// that fixed only children. Fails when: it makes either the apex or what is under it by prefix
    /// `Moved` (the source side's tag disappears).
    #[test]
    fn a_retained_path_keyed_source_copies_its_subtree_tags() {
        let top = VirtualPath::from_string("sftp://host/home/U").to_canonical_url();
        let child = VirtualPath::from_string("sftp://host/home/U/a.txt").to_canonical_url();
        let (store, red, _) = store_with(&[&top, &child]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[("/home/U", &top)]);
        let mut info = transfer_info(&fs, "/home/U", r"D:\out\U");
        info.retained_sources
            .push((SourceFs(fs.clone()), PathBuf::from("/home/U")));

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(
            changes
                .iter()
                .all(|c| matches!(c, TagKeyChange::Copied { .. })),
            "all changes of an item whose source remained are copies: {changes:?}"
        );
        assert!(apply_all(&store, &changes));

        assert_eq!(store.assigned_ids(&top), vec![red.clone()]);
        assert_eq!(store.assigned_ids(&child), vec![red.clone()]);
        assert_eq!(store.assigned_ids(&url(r"D:\out\U")), vec![red.clone()]);
        assert_eq!(store.assigned_ids(&url(r"D:\out\U\a.txt")), vec![red]);
    }

    /// #3476: a rename asks about the tagged keys below its items as a transfer does, not about the item,
    /// its neighbour `F2`, or below one whose keys go by identity: no rename moves those. Fails when: one
    /// of the two kinds asks nothing, or one of the exclusions is dropped.
    #[test]
    fn source_probes_of_a_rename_lists_the_tagged_files_below_the_items() {
        let (store, ..) = store_with(&[
            &url(r"C:\S\F"),
            &url(r"C:\S\F\sub\c.txt"),
            &url(r"C:\S\F2\d.txt"),
            "gdrive://folder/x",
            &format!("{MEGA_SUB}/FILE0009"),
        ]);
        let items = [
            (r"C:\S\F", url(r"C:\S\F")),
            ("folder", "gdrive://folder".to_string()),
            ("/DIRA0001/SUBC0003", MEGA_SUB.to_string()),
        ]
        .map(|(path, key)| (PathBuf::from(path), key));
        let want = [crate::application::job_manager::SourceProbe {
            item: r"C:\S\F".into(),
            path: r"C:\S\F\sub\c.txt".into(),
        }];
        let batch = TagFollowPlan::BatchRename {
            sources: items.clone().into(),
        };
        assert_eq!(batch.source_probes(&store), want);
        for (i, (path, key)) in items.into_iter().enumerate() {
            let single = TagFollowPlan::Rename {
                path,
                key,
                new_name: "G".to_string(),
            };
            let want = if i == 0 { &want[..] } else { &[] };
            assert_eq!(single.source_probes(&store), want, "{single:?}");
        }
    }

    /// #3466: a copy and a duplicate ask about the tagged keys below their items, and only those: not
    /// the item itself, not its neighbour `F2`, not an item whose keys go by identity or whose key
    /// does not point at the path that is sent. A move asks the same (#3471), and within one MEGA
    /// account also about the MEGA item, whose keys go by prefix there. Fails when: one of the
    /// exclusions is dropped, a move asks nothing, a move or a copy to another place asks about the
    /// MEGA item, or a path is not in the form of the source file system.
    #[test]
    fn source_probes_lists_the_tagged_files_below_the_items() {
        let fs = mock_fs();
        let sftp =
            |p: &str| VirtualPath::from_string(&format!("sftp://host{p}")).to_canonical_url();
        let (store, ..) = store_with(&[
            &url(r"C:\S\F"),
            &url(r"C:\S\F\a b.txt"),
            &url(r"C:\S\F\sub\c.txt"),
            &url(r"C:\S\F2\d.txt"),
            &sftp("/home/G/e.txt"),
            "gdrive://folder/x",
            &format!("{MEGA_SUB}/FILE0009"),
            &url(r"C:\Other\f.txt"),
        ]);
        let items = [
            (r"C:\S\F", url(r"C:\S\F")),
            ("/home/G", sftp("/home/G")),
            ("folder", "gdrive://folder".to_string()),
            ("/DIRA0001/SUBC0003", MEGA_SUB.to_string()),
            (r"D:\elsewhere", url(r"C:\Other")),
        ];
        let srcs: Vec<(&str, &str)> = items.iter().map(|(p, k)| (*p, k.as_str())).collect();
        let asked = |plan: &TagFollowPlan| {
            let mut probes: Vec<(PathBuf, PathBuf)> = plan
                .source_probes(&store)
                .into_iter()
                .map(|p| (p.item, p.path))
                .collect();
            probes.sort();
            probes
        };
        let want: Vec<(PathBuf, PathBuf)> = [
            ("/home/G", "/home/G/e.txt"),
            (r"C:\S\F", r"C:\S\F\a b.txt"),
            (r"C:\S\F", r"C:\S\F\sub\c.txt"),
        ]
        .map(|(item, path)| (item.into(), path.into()))
        .into();
        let mut want = want;
        want.sort();
        let copy = transfer(&fs, false, r"D:\out", &srcs);
        assert_eq!(asked(&copy), want);
        let TagFollowPlan::Transfer { sources, .. } = copy else {
            unreachable!()
        };
        let duplicate = TagFollowPlan::Duplicate {
            sources,
            dest_dirs: HashMap::new(),
        };
        assert_eq!(asked(&duplicate), want);
        let elsewhere = mock_fs();
        for (is_move, dest_fs, asks_mega) in [
            (true, &elsewhere, false),
            (true, &fs, true),
            (false, &fs, false),
        ] {
            let mut want = want.clone();
            if asks_mega {
                want.push((
                    "/DIRA0001/SUBC0003".into(),
                    "/DIRA0001/SUBC0003/FILE0009".into(),
                ));
                want.sort();
            }
            let mut plan = transfer(&fs, is_move, r"D:\out", &srcs);
            let TagFollowPlan::Transfer { dest_fs: to, .. } = &mut plan else {
                unreachable!()
            };
            *to = Some(SourceFs(dest_fs.clone()));
            assert_eq!(asked(&plan), want, "move: {is_move}, MEGA: {asks_mega}");
        }
    }

    /// A row that did not arrive (#3403). `exact_name`: whether its own folder tells names apart
    /// by case (the folders above it fold case).
    fn unarrived_item(
        fs: &Arc<dyn FileSystem>,
        path: &str,
        exact_name: bool,
    ) -> crate::application::job_manager::UnarrivedItem {
        let path = PathBuf::from(path);
        let mut exact_components = vec![false; path.components().count()];
        if let Some(last) = exact_components.last_mut() {
            *last = exact_name;
        }
        crate::application::job_manager::UnarrivedItem {
            fs: SourceFs(fs.clone()),
            path,
            exact_components,
        }
    }

    /// `src` landed on an existing item, and all below it arrived except for the rows (#3446).
    fn all_below(
        fs: &Arc<dyn FileSystem>,
        src: &str,
    ) -> crate::application::job_manager::MergedArrival {
        crate::application::job_manager::MergedArrival {
            fs: SourceFs(fs.clone()),
            src: PathBuf::from(src),
            whole: true,
            descendants: Vec::new(),
        }
    }

    /// The results of moving or copying `C:\S\F` into `D:\out`, where an `F` already was, with
    /// the rows `unarrived` that did not arrive (#3403). The shell reports the merged `F` as one
    /// carried item.
    fn merged_folder(
        fs: &Arc<dyn FileSystem>,
        is_move: bool,
        unarrived: &[&str],
    ) -> (TagFollowPlan, TransferUndoInfo) {
        let plan = transfer(fs, is_move, r"D:\out", &[(r"C:\S\F", &url(r"C:\S\F"))]);
        let mut info = transfer_info(fs, r"C:\S\F", r"D:\out\F");
        info.overwrote = true;
        info.overwritten = vec![PathBuf::from(r"C:\S\F")];
        info.merged_arrivals = vec![all_below(fs, r"C:\S\F")];
        info.unarrived = unarrived
            .iter()
            .map(|p| unarrived_item(fs, p, false))
            .collect();
        (plan, info)
    }

    /// #3403: in a move that merges `F` into the existing one, the user skips `A.txt`. It stays
    /// at the source and keeps its tag; the unrelated `D:\out\F\A.txt` does not get it. `b.txt`
    /// was carried and its tag moves. Fails when: the tags of everything under `F` follow it.
    #[test]
    fn transfer_move_keeps_tags_of_a_skipped_child_in_a_merge() {
        let (a, b) = (url(r"C:\S\F\A.txt"), url(r"C:\S\F\b.txt"));
        let (store, red, _) = store_with(&[&a, &b]);
        let fs = mock_fs();
        // The shell reports the row in the entity's spelling.
        let (plan, info) = merged_folder(&fs, true, &[r"c:\s\f\a.TXT"]);

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert_eq!(store.assigned_ids(&a), vec![red.clone()]);
        assert!(store.assigned_ids(&url(r"D:\out\F\A.txt")).is_empty());
        assert!(store.assigned_ids(&b).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\out\F\b.txt")), vec![red]);
    }

    /// #3403: a skipped subfolder keeps the tags of itself and everything under it. A sibling
    /// whose name only starts the same (`sub2`) still moves. Fails when: a row is matched by string
    /// prefix, or only the row's own key is left out.
    #[test]
    fn transfer_move_keeps_tags_under_a_skipped_subfolder() {
        let sub = url(r"C:\S\F\sub");
        let c = url(r"C:\S\F\sub\c.txt");
        let d = url(r"C:\S\F\sub2\d.txt");
        let (store, red, _) = store_with(&[&sub, &c, &d]);
        let fs = mock_fs();
        let (plan, info) = merged_folder(&fs, true, &[r"C:\S\F\sub"]);

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert_eq!(store.assigned_ids(&sub), vec![red.clone()]);
        assert_eq!(store.assigned_ids(&c), vec![red.clone()]);
        assert!(store.assigned_ids(&url(r"D:\out\F\sub\c.txt")).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\out\F\sub2\d.txt")), vec![red]);
    }

    /// #3403: on a connection-type source the rows are boundary paths (`/home/F/A.txt`) and the
    /// keys are URLs (`sftp://host/home/F/A.txt`); a skipped file still keeps its tag there. Fails
    /// when: the rows are compared only as canonical URLs.
    #[test]
    fn transfer_from_sftp_keeps_tags_of_a_skipped_child() {
        let key = |p: &str| VirtualPath::from_string(&format!("sftp://host{p}")).to_canonical_url();
        let (top, a, b) = (key("/home/F"), key("/home/F/A.txt"), key("/home/F/b.txt"));
        let (store, red, _) = store_with(&[&a, &b]);
        let fs = mock_fs();
        let plan = transfer(&fs, true, r"D:\out", &[("/home/F", &top)]);
        let mut info = transfer_info(&fs, "/home/F", r"D:\out\F");
        info.overwrote = true;
        info.overwritten = vec![PathBuf::from("/home/F")];
        info.merged_arrivals = vec![all_below(&fs, "/home/F")];
        info.unarrived = vec![unarrived_item(&fs, "/home/F/A.txt", true)];

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert_eq!(store.assigned_ids(&a), vec![red.clone()]);
        assert!(store.assigned_ids(&url(r"D:\out\F\A.txt")).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\out\F\b.txt")), vec![red]);
    }

    /// #3403: in a case-sensitive folder, `A.txt` and `a.txt` are two files. Skipping `A.txt`
    /// keeps its tag back, and `a.txt`, which was carried, takes its tag along. In an ordinary
    /// folder the same row, spelled differently, still keeps `A.txt`'s tag back. Fails when: the
    /// name is folded in a folder that tells case apart, or spelled exactly in one that does not.
    #[test]
    fn transfer_move_tells_case_distinct_names_apart_in_a_case_sensitive_folder() {
        let (upper, lower) = (url(r"C:\S\F\A.txt"), url(r"C:\S\F\a.txt"));
        let (store, red, blue) = store_with(&[&upper]);
        store.assign_all(&lower, std::slice::from_ref(&blue));
        let fs = mock_fs();
        let (plan, mut info) = merged_folder(&fs, true, &[]);
        // The parent folder is spelled differently from the key; only the name has to match.
        info.unarrived = vec![unarrived_item(&fs, r"c:\s\f\A.txt", true)];

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert_eq!(store.assigned_ids(&upper), vec![red]);
        assert!(store.assigned_ids(&url(r"D:\out\F\A.txt")).is_empty());
        assert!(store.assigned_ids(&lower).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\out\F\a.txt")), vec![blue]);

        let (store, red, _) = store_with(&[&upper]);
        let (plan, mut info) = merged_folder(&fs, true, &[]);
        info.unarrived = vec![unarrived_item(&fs, r"C:\S\F\a.TXT", false)];
        let changes = plan.resolve(&store, true, Some(&info));
        assert!(changes.is_empty(), "{changes:?}");
        assert_eq!(store.assigned_ids(&upper), vec![red]);
    }

    /// #3403: in a case-sensitive `F`, `Box\f.txt` and `box\f.txt` are two files whose parent
    /// folders differ only by case. Skipping `Box\f.txt` keeps its tag back, and `box\f.txt`, which
    /// was carried, takes its tag along. Fails when: only the last component is matched as
    /// spelled and the folders above it are folded.
    #[test]
    fn transfer_move_tells_case_distinct_parent_folders_apart() {
        let (upper, lower) = (url(r"C:\S\F\Box\f.txt"), url(r"C:\S\F\box\f.txt"));
        let (store, red, blue) = store_with(&[&upper]);
        store.assign_all(&lower, std::slice::from_ref(&blue));
        let fs = mock_fs();
        let (plan, mut info) = merged_folder(&fs, true, &[]);
        // `C:`, `\`, `S`, `F` fold; `F` holds `Box` and `Box` holds `f.txt`, both case-sensitive.
        info.unarrived = vec![crate::application::job_manager::UnarrivedItem {
            fs: SourceFs(fs.clone()),
            path: PathBuf::from(r"C:\S\F\Box\f.txt"),
            exact_components: vec![false, false, false, false, true, true],
        }];

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert_eq!(store.assigned_ids(&upper), vec![red]);
        assert!(store.assigned_ids(&url(r"D:\out\F\Box\f.txt")).is_empty());
        assert!(store.assigned_ids(&lower).is_empty());
        assert_eq!(store.assigned_ids(&url(r"D:\out\F\box\f.txt")), vec![blue]);
    }

    /// #3403: a copy that merges does not copy the tags of a skipped file onto the unrelated file
    /// at the destination; a carried sibling's tags are copied. A row of another file system with
    /// the same path does not count. Fails when: `Copied` is made for the skipped file.
    #[test]
    fn transfer_copy_does_not_copy_tags_of_a_skipped_child() {
        let (a, b) = (url(r"C:\S\F\A.txt"), url(r"C:\S\F\b.txt"));
        let (store, red, _) = store_with(&[&a, &b]);
        let fs = mock_fs();
        let (plan, info) = merged_folder(&fs, false, &[r"C:\S\F\A.txt"]);

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&url(r"D:\out\F\A.txt")).is_empty());
        assert_eq!(
            store.assigned_ids(&url(r"D:\out\F\b.txt")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&a), vec![red.clone()]);

        let (store, red, _) = store_with(&[&a, &b]);
        let (plan, mut info) = merged_folder(&fs, false, &[]);
        info.unarrived = vec![unarrived_item(&mock_fs(), r"C:\S\F\A.txt", false)];
        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));
        assert_eq!(store.assigned_ids(&url(r"D:\out\F\A.txt")), vec![red]);
    }

    /// #3451: [`CarriedNames::below`] rewrites only a change below an item whose names differ beyond
    /// case. A key that keeps the user's spelling (`file.txt` for `File.txt`), a key of an ID or of
    /// handles (MEGA, below a top that matches), the
    /// item itself, a copy and a change below no item stay as they are. Fails when: any of them is
    /// rewritten, or the order changes.
    #[test]
    fn carried_names_below_leaves_case_ids_and_other_changes_alone() {
        let moved = |from: &str, to: &str| TagKeyChange::Moved {
            from: from.to_string(),
            to: to.to_string(),
            tags: Vec::new(),
        };
        let gd = VirtualPath::from_string("gdrive://id_a").to_canonical_url();
        let mega =
            VirtualPath::from_string("mega://me@example.com/DIRA0001/TOP00001").to_canonical_url();
        let changes = vec![
            moved(&url(r"C:\S\F\a.txt"), &url(r"D:\out\F\a~1.txt")),
            moved(&url(r"C:\S\F\File.txt"), &url(r"D:\out\F\file.txt")),
            moved(&gd, &url(r"D:\out\F\b~1.txt")),
            moved(&format!("{mega}/FILE0001"), &url(r"D:\out\F\e~1.txt")),
            moved(&url(r"C:\S\F"), &url(r"D:\out\F")),
            moved(&url(r"C:\S\G\c.txt"), &url(r"D:\out\G\c~1.txt")),
            TagKeyChange::Copied {
                to: url(r"D:\out\F\d~1.txt"),
                tags: Vec::new(),
            },
        ];
        let mega_top = VirtualPath::from_string(&mega).fs_boundary_path();
        let items = [
            (Path::new(r"D:\out\F"), Path::new(r"C:\S\F")),
            (Path::new(r"D:\out\F"), mega_top.as_path()),
        ];
        let out = CarriedNames::new([], false, &HashSet::new()).below(&changes, items);
        let mut want = changes.clone();
        want[0] = moved(&url(r"C:\S\F\a~1.txt"), &url(r"D:\out\F\a~1.txt"));
        assert_eq!(out, want);
    }

    /// The item that [`ItemTops::above`] is to find, by going through all items (before #3495).
    fn above_one_by_one(
        items: &[(&Path, &Path)],
        sent: &str,
        land: &str,
    ) -> Option<(usize, usize)> {
        let top_of = |key: &str, top: &Path| {
            let url = boundary_url(top);
            key_and_ancestors(key)
                .find(|a| {
                    VirtualPath::from_string(a).fs_boundary_path() == top || same_location(a, &url)
                })
                .map(str::len)
        };
        items.iter().find_map(|(sent_top, planned)| {
            let (s, l) = (top_of(sent, sent_top)?, top_of(land, planned)?);
            let depth = sent[s..].matches('/').count();
            (depth > 0 && land[l..].matches('/').count() == depth).then_some((l, depth))
        })
    }

    /// #3495: the item found by lookup is the one that going through all items finds: the first of the
    /// record, also where one is below another and where two differ only in case, by the path of a
    /// server or a cloud as well as by the location. Fails when: one of the two indexes is left out,
    /// the nearest item or a later case twin is taken instead of the first, or an item whose landing
    /// does not match hides the next one.
    #[test]
    fn item_tops_answer_as_a_comparison_with_each_item() {
        let items: Vec<(&Path, &Path)> = [
            (r"C:\S\F", r"D:\T\F"),
            (r"C:\S\f", r"D:\T\f~1"),
            (r"C:\S\F", r"D:\T\f~1"),
            (r"C:\S\F\sub", r"D:\T\F\sub"),
            (r"C:\S\F\sub", r"D:\T\sub"),
            (r"C:\S\F\a.txt", r"D:\T\F\a.txt"),
            (r"C:\S\Ä b", r"D:\T\Ä b"),
            (r"\\wsl.localhost\U\S\F", "/T/F"),
            (r"\\wsl.localhost\U\S\f", r"D:\T\F"),
            ("/S/F", r"D:\T\F"),
            ("/S/f", r"D:\T\F"),
            ("https://contoso.sharepoint.com/sites/s/Docs/F", r"D:\T\F"),
            (r"C:\S\F", "https://www.dropbox.com/home/F"),
            (r"C:\", "/"),
            ("/", r"D:\"),
        ]
        .map(|(sent, planned)| (Path::new(sent), Path::new(planned)))
        .into();
        let mut keys: Vec<String> = [
            r"C:\a.txt",
            r"D:\a.txt",
            r"C:\S\F",
            r"C:\S\F\a.txt",
            r"c:\s\f\A.txt",
            r"C:\S\f\a.txt",
            r"C:\S\F\sub\x.txt",
            r"C:\S\F\SUB\deep\x.txt",
            r"C:\S\ä B\x.txt",
            r"\\wsl.localhost\U\S\F\a.txt",
            r"\\wsl.localhost\U\S\f\a.txt",
            r"D:\T\F",
            r"D:\T\F\a.txt",
            r"d:\t\f\a.txt",
            r"D:\T\F~1\a.txt",
            r"D:\T\F\sub\x.txt",
            r"D:\T\sub\x.txt",
            r"D:\T\F\sub\deep\x.txt",
            r"D:\T\Ä B\x.txt",
            "https://contoso.sharepoint.com/sites/s/Docs/F/a.txt",
            "https://www.dropbox.com/home/F/a.txt",
        ]
        .map(url)
        .into();
        keys.extend(
            ["S/F/a.txt", "S/f/a.txt", "T/F/a.txt", "a.txt"].map(|p| format!("sftp://u@h/{p}")),
        );

        let mut found = vec![0; items.len()];
        for (i, first) in items.iter().enumerate() {
            for second in &items {
                let two = [*first, *second];
                let tops = ItemTops::new(two);
                for sent in &keys {
                    for land in &keys {
                        let want = above_one_by_one(&two, sent, land);
                        assert_eq!(tops.above(sent, land), want, "{two:?} {sent} {land}");
                        found[i] += usize::from(want.is_some());
                    }
                }
            }
        }
        // Two items that are both above a pair of keys give another landing each.
        let both = [
            (Path::new(r"C:\S"), Path::new(r"D:\T")),
            (Path::new(r"C:\S\F"), Path::new(r"D:\T\F")),
        ];
        let (sent, land) = (url(r"C:\S\F\a.txt"), url(r"D:\T\F\a.txt"));
        let depth = |items| ItemTops::new(items).above(&sent, &land).map(|(_, d)| d);
        assert_eq!(depth(both), Some(2));
        assert_eq!(depth([both[1], both[0]]), Some(1));
        // Of two case twins with one below the first between them, none spelled like the keys, the first.
        let twins = [
            (Path::new(r"C:\Top"), Path::new(r"D:\Top")),
            (Path::new(r"C:\Top\F"), Path::new(r"D:\Top\F")),
            (Path::new(r"C:\tOP"), Path::new(r"D:\tOP")),
        ];
        let (sent, land) = (url(r"C:\TOP\F\a.txt"), url(r"D:\TOP\F\a.txt"));
        let found_first = ItemTops::new(twins).above(&sent, &land);
        assert_eq!(found_first, above_one_by_one(&twins, &sent, &land));
        assert_eq!(found_first.map(|(_, d)| d), Some(2));
        assert!(found.iter().all(|&n| n > 0), "{found:?}");
    }

    /// #3444: a folder that arrived only in part from Google Drive or into MEGA. The children have keys
    /// of their own there, so they are known from the pairs. The source keeps its tags, for a move too.
    /// Fails when: the pairs of such a folder are not read, or the tags of a move are taken away.
    #[test]
    fn a_partly_arrived_folder_follows_ids_and_handles() {
        let partial = |fs: &Arc<dyn FileSystem>, src: &str, dest: &str, child| {
            let mut info = info(vec![], vec![], vec![], vec![], HashMap::new());
            info.partly_arrived = vec![crate::application::job_manager::PartialArrival {
                fs: SourceFs(fs.clone()),
                src: PathBuf::from(src),
                dest: PathBuf::from(dest),
                merged: true,
                paired: true,
                descendants: vec![child],
            }];
            info
        };
        for is_move in [false, true] {
            let (store, red, _) = store_with(&[&flat_key("gdrive://t"), &flat_key("gdrive://c")]);
            let fs = mock_fs();
            let top = flat_key("gdrive://t");
            let plan = transfer(&fs, is_move, r"D:\out", &[("gdrive://t", &top)]);
            let child = descendant("gdrive://c", r"D:\out\T\c (2).txt", &["T"]);
            let info = partial(&fs, "gdrive://t", r"D:\out\T", child);
            apply_all(&store, &plan.unrecorded_changes(&store, Some(&info)));
            for key in [url(r"D:\out\T"), url(r"D:\out\T\c (2).txt"), top] {
                assert_eq!(store.assigned_ids(&key), vec![red.clone()], "{key}");
            }

            let (store, red, _) = store_with(&[&url(r"C:\S\F\c.txt"), &url(r"C:\S\F\skip.txt")]);
            let (src_fs, dest_fs) = (mock_fs(), mock_fs());
            let plan = TagFollowPlan::Transfer {
                is_move,
                dest_dir: VirtualPath::from_string(MEGA_DEST),
                sources: TagSourceKeys::single_fs(
                    src_fs.clone(),
                    [(PathBuf::from(r"C:\S\F"), url(r"C:\S\F"))].into(),
                ),
                rel_dirs: HashMap::new(),
                dest_fs: Some(SourceFs(dest_fs)),
            };
            let child = descendant(r"C:\S\F\c.txt", "/DIRB0002/NEWTOP01/NEWFIL01", &["F"]);
            let info = partial(&src_fs, r"C:\S\F", "/DIRB0002/NEWTOP01", child);
            let changes = plan.unrecorded_changes(&store, Some(&info));
            let to = VirtualPath::from_string(&format!("{MEGA_DEST}/NEWTOP01/NEWFIL01"));
            assert_eq!(
                changes,
                vec![TagKeyChange::Copied {
                    to: to.to_canonical_url(),
                    tags: vec![red]
                }]
            );
        }
    }

    /// Whether the source remained is decided per item. A child of A, which was actually deleted,
    /// next to B, which is `Converted` (the source remains) in the same move, moves (the tag of
    /// `gdrive://a1` disappears and attaches at the destination). A child of B is copied. Fails
    /// when: it decides whether children move or are copied by the job-wide flag
    /// (`move_source_retained`) (even A's children become copies, and the assignments of the
    /// removed A's children become leftovers).
    #[test]
    fn a_move_keeps_descendants_of_a_deleted_top_moving_beside_a_retained_one() {
        let (store, red, _) = store_with(&[&flat_key("gdrive://a1"), &flat_key("gdrive://b1")]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\out",
            &[
                ("gdrive://ta", &flat_key("gdrive://ta")),
                ("gdrive://tb", &flat_key("gdrive://tb")),
            ],
        );
        let mut info = transfer_info(&fs, "gdrive://ta", r"D:\out\TA");
        info.items
            .push((PathBuf::from("gdrive://tb"), PathBuf::from(r"D:\out\TB")));
        info.item_src_fs.push(info.item_src_fs[0].clone());
        info.move_source_retained = true;
        info.retained_sources
            .push((SourceFs(fs.clone()), PathBuf::from("gdrive://tb")));
        info.descendant_items = HashMap::from([
            (
                PathBuf::from("gdrive://ta"),
                vec![descendant("gdrive://a1", r"D:\out\TA\a1.txt", &["TA"])],
            ),
            (
                PathBuf::from("gdrive://tb"),
                vec![descendant("gdrive://b1", r"D:\out\TB\b1.txt", &["TB"])],
            ),
        ]);

        let changes = plan.resolve(&store, true, Some(&info));
        assert!(apply_all(&store, &changes));

        assert!(store.assigned_ids(&flat_key("gdrive://a1")).is_empty());
        assert_eq!(
            store.assigned_ids(&url(r"D:\out\TA\a1.txt")),
            vec![red.clone()]
        );
        assert_eq!(
            store.assigned_ids(&flat_key("gdrive://b1")),
            vec![red.clone()]
        );
        assert_eq!(store.assigned_ids(&url(r"D:\out\TB\b1.txt")), vec![red]);
    }

    /// The changes of what is under it go into the count of the apex's item (because the
    /// partial-failure split of #2496 cuts by per-item spans). Fails when: it adds the changes of
    /// what is under it outside the item loop.
    #[test]
    fn descendant_changes_count_toward_their_top_item_span() {
        let (store, _, _) = store_with(&[
            &flat_key("gdrive://top"),
            &flat_key("gdrive://a"),
            &flat_key("gdrive://b"),
        ]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\out",
            &[("gdrive://top", &flat_key("gdrive://top"))],
        );

        let (changes, spans) = plan.resolve_with_spans(&store, true, Some(&flat_folder_info(&fs)));
        assert_eq!(changes.len(), 3);
        assert_eq!(spans, Some(vec![(PathBuf::from("gdrive://top"), 3)]));
    }

    /// Children of a path-type source are picked up by prefix, so it does not add the landings of
    /// what is under it even if they are in the results. Fails when: it adds what is under it
    /// without looking at the shape of the source (the same re-pointing is stacked twice).
    #[test]
    fn descendants_of_a_path_keyed_source_are_not_followed_twice() {
        let child = url(r"C:\work\Top\a.txt");
        let (store, _, _) = store_with(&[&child]);
        let fs = mock_fs();
        let plan = transfer(
            &fs,
            true,
            r"D:\out",
            &[(r"C:\work\Top", &url(r"C:\work\Top"))],
        );
        let mut info = transfer_info(&fs, r"C:\work\Top", r"D:\out\Top");
        info.descendant_items = HashMap::from([(
            PathBuf::from(r"C:\work\Top"),
            vec![descendant(
                r"C:\work\Top\a.txt",
                r"D:\out\Top\a.txt",
                &["Top"],
            )],
        )]);

        let changes = plan.resolve(&store, true, Some(&info));
        assert_eq!(
            changes,
            vec![TagKeyChange::Moved {
                from: child,
                to: url(r"D:\out\Top\a.txt"),
                tags: store.assigned_ids(&url(r"C:\work\Top\a.txt")),
            }]
        );
    }

    /// The revert (local → Google Drive) recreates what is under it too, so the children's IDs also
    /// change. From the landings of what is under it, the children's cancellation landings are
    /// fixed to the keys of the new IDs. Passing them together with the apex's landing does not
    /// break each other. Fails when: it does not add the landings of what is under it (the children
    /// return to the old ID's keys and become leftovers).
    #[test]
    fn undo_relands_descendant_tags_on_new_flat_ids() {
        let changes = vec![
            TagKeyChange::Moved {
                from: flat_key("gdrive://top"),
                to: url(r"D:\out\Top"),
                tags: Vec::new(),
            },
            TagKeyChange::Moved {
                from: flat_key("gdrive://b"),
                to: url(r"D:\out\Top\S\b.txt"),
                tags: Vec::new(),
            },
        ];
        // The revert job sends `D:\out\Top` and recreates what is under it with bare new IDs.
        let reverse = [
            descendant(r"D:\out\Top\S", "new_s", &["Top"]),
            descendant(r"D:\out\Top\S\b.txt", "new_b", &["Top", "S"]),
        ];
        let mut landings = vec![move_landing("gdrive://top", "new_top")];
        landings.extend(descendant_flat_landings(
            &changes,
            &reverse,
            false,
            &HashSet::new(),
        ));

        assert_eq!(
            retarget_move_landings(&changes, &landings, false),
            vec![
                TagKeyChange::Moved {
                    from: flat_key("gdrive://new_top"),
                    to: url(r"D:\out\Top"),
                    tags: Vec::new(),
                },
                TagKeyChange::Moved {
                    from: flat_key("gdrive://new_b"),
                    to: url(r"D:\out\Top\S\b.txt"),
                    tags: Vec::new(),
                },
            ]
        );
    }

    /// The revert of an item carried out of MEGA recreates the entity, so the apex's handle
    /// changes. It is re-pointed to the key of the new handle in the results (#2764). Fails when:
    /// it does not re-point MEGA's landing (it returns to the old handle's key and becomes a
    /// leftover).
    #[test]
    fn undo_relands_a_mega_top_on_the_new_handle() {
        let changes = vec![TagKeyChange::Moved {
            from: MEGA_SUB.to_string(),
            to: url(r"D:\out\Sub"),
            tags: Vec::new(),
        }];
        let landings = [move_landing("/DIRA0001/SUBC0003", "/DIRA0001/NEWTOP01")];

        assert_eq!(
            retarget_move_landings(&changes, &landings, false),
            vec![TagKeyChange::Moved {
                from: flat_key("mega://me@example.com/DIRA0001/NEWTOP01"),
                to: url(r"D:\out\Sub"),
                tags: Vec::new(),
            }]
        );
    }

    /// What is under it is re-pointed one at a time to the key of a new handle by its own landing,
    /// and does not lose to the apex's prefix replacement. Fails when: it does not pick up the
    /// landings of what is under it / the apex's prefix replacement wins and gives
    /// `…/NEWTOP01/DIRS0004/FILE0005` (the longest match is dropped).
    #[test]
    fn undo_relands_mega_descendants_on_new_handles() {
        let child = format!("{MEGA_SUB}/DIRS0004/FILE0005");
        let changes = vec![
            TagKeyChange::Moved {
                from: MEGA_SUB.to_string(),
                to: url(r"D:\out\Sub"),
                tags: Vec::new(),
            },
            TagKeyChange::Moved {
                from: child,
                to: url(r"D:\out\Sub\S\b.txt"),
                tags: Vec::new(),
            },
        ];
        let reverse = [
            descendant(r"D:\out\Sub\S", "/DIRA0001/NEWTOP01/NEWDIR01", &["Sub"]),
            descendant(
                r"D:\out\Sub\S\b.txt",
                "/DIRA0001/NEWTOP01/NEWDIR01/NEWFIL01",
                &["Sub", "S"],
            ),
        ];
        let mut landings = vec![move_landing("/DIRA0001/SUBC0003", "/DIRA0001/NEWTOP01")];
        landings.extend(descendant_flat_landings(
            &changes,
            &reverse,
            false,
            &HashSet::new(),
        ));

        assert_eq!(
            retarget_move_landings(&changes, &landings, false),
            vec![
                TagKeyChange::Moved {
                    from: flat_key("mega://me@example.com/DIRA0001/NEWTOP01"),
                    to: url(r"D:\out\Sub"),
                    tags: Vec::new(),
                },
                TagKeyChange::Moved {
                    from: flat_key("mega://me@example.com/DIRA0001/NEWTOP01/NEWDIR01/NEWFIL01"),
                    to: url(r"D:\out\Sub\S\b.txt"),
                    tags: Vec::new(),
                },
            ]
        );
    }

    /// Even if the apex is untagged and only what is under it has tags, what is under it is
    /// re-pointed to the key of a new handle by its own landing. The apex's landing is found as an
    /// ancestor of the keys under it, but by the longest match the landing of what is under it
    /// itself wins. Fails when: the apex's prefix replacement wins and gives `…/NEWTOP01/FILE0002`
    /// (a nonexistent key).
    #[test]
    fn undo_relands_a_descendant_of_an_untagged_mega_top_on_its_own_handle() {
        let changes = vec![TagKeyChange::Moved {
            from: format!("{MEGA_SUB}/FILE0002"),
            to: url(r"D:\out\Sub\a.txt"),
            tags: Vec::new(),
        }];
        let reverse = [descendant(
            r"D:\out\Sub\a.txt",
            "/DIRA0001/NEWTOP01/NEWFIL01",
            &["Sub"],
        )];
        let mut landings = vec![move_landing("/DIRA0001/SUBC0003", "/DIRA0001/NEWTOP01")];
        landings.extend(descendant_flat_landings(
            &changes,
            &reverse,
            false,
            &HashSet::new(),
        ));

        assert_eq!(
            retarget_move_landings(&changes, &landings, false),
            vec![TagKeyChange::Moved {
                from: flat_key("mega://me@example.com/DIRA0001/NEWTOP01/NEWFIL01"),
                to: url(r"D:\out\Sub\a.txt"),
                tags: Vec::new(),
            }]
        );
    }

    /// The redo of a local → MEGA move recreates it in MEGA, so the landing-side `to` is fixed to
    /// the results' handle. Fails when: it does not re-point MEGA's landing in the direction of
    /// redo (`landing_is_to`).
    #[test]
    fn redo_into_mega_relands_on_new_handles() {
        let changes = vec![TagKeyChange::Moved {
            from: url(r"C:\work\dir"),
            to: format!("{MEGA_DEST}/OLDTOP01"),
            tags: Vec::new(),
        }];
        let landings = [move_landing("/DIRB0002/OLDTOP01", "/DIRB0002/NEWTOP02")];

        assert_eq!(
            retarget_move_landings(&changes, &landings, true),
            vec![TagKeyChange::Moved {
                from: url(r"C:\work\dir"),
                to: format!("{MEGA_DEST}/NEWTOP02"),
                tags: Vec::new(),
            }]
        );
    }

    /// Even for the revert of a record moved to a connection FS (SFTP), the landings of what is
    /// under it are picked up. The boundary path of a connection FS is `/home/Top/b.txt`, and
    /// `boundary_url` cannot restore the connection destination, so it does not match by the
    /// matching key. Fails when: it looks up children by the matching key alone (it does not look
    /// at an exact match of the boundary path).
    #[test]
    fn undo_relands_descendant_tags_landed_on_a_connection_fs() {
        let sftp = VirtualPath::from_string("sftp://host/home/Top/b.txt");
        assert_eq!(sftp.fs_boundary_path(), PathBuf::from("/home/Top/b.txt"));
        let changes = vec![TagKeyChange::Moved {
            from: flat_key("gdrive://b"),
            to: sftp.to_canonical_url(),
            tags: Vec::new(),
        }];
        let reverse = [descendant("/home/Top/b.txt", "new_b", &["Top"])];
        let landings = descendant_flat_landings(&changes, &reverse, false, &HashSet::new());

        assert_eq!(
            retarget_move_landings(&changes, &landings, false),
            vec![TagKeyChange::Moved {
                from: flat_key("gdrive://new_b"),
                to: sftp.to_canonical_url(),
                tags: Vec::new(),
            }]
        );
    }

    /// #2781: for the Redo of a copy, what is under it matches the previous landing and this
    /// landing by the child's source. Only children whose landing changed become a pair of
    /// `(previous, this)`. Fails when: it mistakes the matching by source / it does not exclude
    /// children with the same landing / it includes children that exist on only one side.
    #[test]
    fn relanded_copy_descendants_pairs_children_by_source() {
        let top = PathBuf::from("/SRC/Top");
        let previous = HashMap::from([(
            top.clone(),
            vec![
                descendant("/SRC/Top/c1", "/P/OLD1", &["Top"]),
                descendant("/SRC/Top/c2", "/P/SAME", &["Top"]),
            ],
        )]);
        let current = HashMap::from([(
            top,
            vec![
                descendant("/SRC/Top/c1", "/P/NEW1", &["Top"]),
                descendant("/SRC/Top/c2", "/P/SAME", &["Top"]),
                descendant("/SRC/Top/c3", "/P/NEW3", &["Top"]),
            ],
        )]);
        assert_eq!(
            relanded_copy_descendants(&previous, &current),
            vec![move_landing("/P/OLD1", "/P/NEW1")]
        );
    }

    /// Rows and keys that differ in case, depth, spelling and file system, with each kind of exactness.
    fn case_twin_rows(
        fs: &Arc<dyn FileSystem>,
    ) -> Vec<crate::application::job_manager::UnarrivedItem> {
        let paths = [
            r"C:\S\F\A.txt",
            r"C:\S\F\a.txt",
            r"C:\S\f\sub",
            r"C:\S\F\Ä b.txt",
            r"C:\S\F",
            r"\\wsl.localhost\U\S\F\A.txt",
            "/S/F/A.txt",
            "/S/F/a.txt",
            "https://contoso.sharepoint.com/sites/s/Docs/F/A.txt",
            "https://www.dropbox.com/home/F/a.txt",
            "gdrive://folder/a.txt",
            "gdrive://folder",
        ];
        paths
            .iter()
            .flat_map(|path| {
                let count = Path::new(path).components().count();
                [0, 1, 2, count].map(|exact| {
                    let mut item = unarrived_item(fs, path, false);
                    for flag in item.exact_components.iter_mut().rev().take(exact) {
                        *flag = true;
                    }
                    item
                })
            })
            .collect()
    }

    fn case_twin_keys() -> Vec<String> {
        let mut keys: Vec<String> = [
            r"C:\S\F",
            r"c:\s\f",
            r"C:\S\F\A.txt",
            r"C:\S\F\a.txt",
            r"C:\S\f\A.txt",
            r"C:\S\F\sub\deep\x.txt",
            r"C:\S\F\SUB\x.txt",
            r"C:\S\F\sub2",
            r"C:\S\F\ä B.txt",
            r"\\wsl.localhost\U\S\F\a.txt",
            r"\\wsl.localhost\U\S\F\A.txt",
            r"D:\T\F\A.txt",
            r"D:\T\F\a.txt",
            r"D:\T\F\SUB\x.txt",
            r"D:\t\f\sub\x.txt",
        ]
        .map(url)
        .into();
        keys.extend(["A.txt", "a.txt", "sub/x"].map(|name| format!("sftp://u@h/S/F/{name}")));
        keys
    }

    /// What `UnarrivedRows::covers` answered when it compared a key with each row (before #3492).
    fn covered_one_by_one(rows: &[(PathBuf, Vec<bool>)], key: &str) -> bool {
        key_and_ancestors(key).any(|a| {
            let at = VirtualPath::from_string(a).fs_boundary_path();
            rows.iter().any(|(path, exact)| {
                at == *path
                    || (location_match_key(a) == location_match_key(&boundary_url(path))
                        && spelled_like(&at, path, exact))
            })
        })
    }

    /// The rows of one item as they were found by going through all of them (before #3492).
    fn landed_one_by_one(
        rows: &[crate::application::job_manager::UnarrivedItem],
        (src, dest): (&Path, &Path),
    ) -> Vec<(PathBuf, Vec<bool>)> {
        let depth = src.components().count();
        rows.iter()
            .filter(|u| {
                let top: PathBuf = u.path.components().take(depth).collect();
                top == src
                    || (top.components().count() == depth
                        && same_location(&boundary_url(&top), &boundary_url(src))
                        && spelled_like(&top, src, &u.exact_components))
            })
            .map(|u| {
                let mut exact = vec![false; dest.components().count()];
                exact.extend(u.exact_components.iter().skip(depth));
                let below = u.path.components().skip(depth);
                (dest.components().chain(below).collect(), exact)
            })
            .collect()
    }

    /// #3492: the rows found by hash are those that a comparison with every row finds. Fails when: one
    /// of the rows with the same location key is left out, the exactness of a component is lost, or a
    /// path that only its spelling matches is not found.
    #[test]
    fn unarrived_rows_answer_as_a_comparison_with_each_row() {
        let rows = case_twin_rows(&mock_fs());
        let keys = case_twin_keys();
        let plain = |u: &crate::application::job_manager::UnarrivedItem| {
            (u.path.clone(), u.exact_components.clone())
        };
        let mut covered = 0;
        for (i, first) in rows.iter().enumerate() {
            for second in &rows[i..] {
                let found = UnarrivedRows::new([first, second]);
                for key in &keys {
                    let want = covered_one_by_one(&[plain(first), plain(second)], key);
                    assert_eq!(found.covers(key), want, "{first:?} {second:?} {key}");
                    covered += usize::from(want);
                }
            }
        }
        assert!(covered > 0);
    }

    /// #3492: each item gets the rows that going through all of them for it finds, also where one item
    /// is below another and where two differ only in case. Fails when: a row goes to one item only, or
    /// `applies` is asked with the wrong numbers.
    #[test]
    fn landed_rows_answer_as_a_comparison_with_each_item() {
        let rows = case_twin_rows(&mock_fs());
        let mut keys = case_twin_keys();
        keys.push("sftp://u@h/T/F/a.txt".to_string());
        let items: Vec<(&Path, &Path)> = [
            (r"C:\S", r"D:\T"),
            (r"C:\S\F", r"D:\T\F"),
            (r"C:\S\f", r"D:\T\F"),
            (r"C:\S\F\sub", r"D:\T\F\sub"),
            (r"C:\S\F\a.txt", r"D:\T\F\a.txt"),
            (r"C:\Other", r"D:\T\F"),
            ("/S/F", r"D:\T\F"),
            ("/S/F", "/T/F"),
            // The path of a cloud item is a URL. Put together again from its components it is no longer
            // one, so it is the same path with another location key.
            ("https://contoso.sharepoint.com/sites/s/Docs/F", r"D:\T\F"),
            ("https://www.dropbox.com/home/F", r"D:\T\F"),
            ("gdrive://folder", r"D:\T\F"),
        ]
        .map(|(src, dest)| (Path::new(src), Path::new(dest)))
        .into();
        let mut owned = vec![0; items.len()];
        for (n, row) in rows.iter().enumerate() {
            let landed = UnarrivedRows::landed_under_each([row], &items, |_, _| true);
            for ((item, found), owned) in items.iter().zip(&landed).zip(&mut owned) {
                *owned += usize::from(!found.is_empty());
                let want = landed_one_by_one(std::slice::from_ref(row), *item);
                assert_eq!(found.is_empty(), want.is_empty(), "{row:?} {item:?}");
                for key in &keys {
                    let want = covered_one_by_one(&want, key);
                    assert_eq!(found.covers(key), want, "{row:?} {item:?} {key}");
                }
            }
            let only = UnarrivedRows::landed_under_each(&rows, &items, |r, i| (r, i) == (n, 1));
            assert_eq!(only[1].is_empty(), landed[1].is_empty(), "{row:?}");
            assert!(only[0].is_empty() && only[2..].iter().all(UnarrivedRows::is_empty));
        }
        // Every item but `C:\Other` has a row, so none is compared without being looked up.
        let without: Vec<usize> = (0..items.len()).filter(|&i| owned[i] == 0).collect();
        assert_eq!(without, [5]);
    }

    /// #3492: the sorted keys give the keys at or under an item. Fails when: a neighbor that sorts
    /// between the item and what is under it (`F-2`, `F.txt`) is taken in, or hides what is under it.
    #[test]
    fn assigned_keys_under_an_item_are_found_in_the_sorted_list() {
        use crate::application::navigator::is_key_at_or_under;
        let all = [
            "file:///C:/S",
            "file:///C:/S/F",
            "file:///C:/S/F-2",
            "file:///C:/S/F-2/x.txt",
            "file:///C:/S/F.txt",
            "file:///C:/S/F/a.txt",
            "file:///C:/S/F/sub/b.txt",
            "file:///C:/S/F0",
            "file:///C:/S/f/a.txt",
        ];
        let (store, ..) = store_with(&all);
        let keys = AssignedKeys::of(&store);
        for top in all
            .into_iter()
            .chain(["file:///C:/S/F/sub", "file:///C:", "x"])
        {
            let found: Vec<&str> = keys.under(top).map(String::as_str).collect();
            let want: Vec<&str> = all
                .into_iter()
                .filter(|key| is_key_at_or_under(key, top))
                .collect();
            assert_eq!(found, want, "{top}");
        }
    }

    /// #3492 (the reproduction of the Issue): a folder with 400 tagged files is renamed or copied, and
    /// half of them are gone; and 400 items are copied one by one. Fails when: a key is compared with
    /// every gone file again, or every key is looked at for each item.
    #[test]
    fn following_many_tags_compares_a_linear_number_of_times() {
        const COUNT: usize = 400;
        let fs = mock_fs();
        let paths: Vec<String> = (0..COUNT).map(|i| format!(r"C:\S\F\f{i}.txt")).collect();
        let keys: Vec<String> = paths.iter().map(|p| url(p)).collect();
        let (store, ..) = store_with(&keys.iter().map(String::as_str).collect::<Vec<_>>());
        let folder = (r"C:\S\F", url(r"C:\S\F"));
        let mut folder_info = transfer_info(&fs, folder.0, r"D:\out\F");
        folder_info.gone_sources = paths[..COUNT / 2]
            .iter()
            .map(|p| crate::application::job_manager::GoneSource {
                item: unarrived_item(&fs, p, false),
                arrived_in: Vec::new(),
            })
            .collect();
        let rename = TagFollowPlan::Rename {
            path: folder.0.into(),
            key: folder.1.clone(),
            new_name: "F2".to_string(),
        };
        let mut rename_info = folder_info.clone();
        rename_info.items[0].1 = r"C:\S\F2".into();
        let each: Vec<(&str, &str)> = paths
            .iter()
            .zip(&keys)
            .map(|(p, k)| (p.as_str(), k.as_str()))
            .collect();
        let each_info = info(
            paths
                .iter()
                .enumerate()
                .map(|(i, p)| (p.into(), format!(r"D:\out\f{i}.txt").into()))
                .collect(),
            vec![SourceFs(fs.clone()); COUNT],
            Vec::new(),
            Vec::new(),
            HashMap::new(),
        );
        for (plan, info, followed) in [
            (rename, &rename_info, COUNT / 2),
            (
                transfer(&fs, false, r"D:\out", &[(folder.0, &folder.1)]),
                &folder_info,
                COUNT / 2,
            ),
            (transfer(&fs, false, r"D:\out", &each), &each_info, COUNT),
        ] {
            let (compared, changes) =
                comparisons::during(|| plan.resolve(&store, true, Some(info)));
            assert_eq!(changes.len(), followed);
            assert!(compared <= 4 * COUNT, "{compared}");
        }
    }

    /// The search of [`landing_tops`] as it was before #3497: every change for every landing.
    fn landing_tops_by_scan(
        changes: &[TagKeyChange],
        landings: &[MoveLanding],
        side: LandingSide,
    ) -> Vec<(String, String)> {
        let keys = |of: &[TagKeyChange]| -> Vec<String> {
            of.iter().filter_map(|c| side.key(c)).cloned().collect()
        };
        let find = |keys: &[String], hit: &dyn Fn(&str) -> Option<String>| {
            keys.iter()
                .find_map(|key| key_and_ancestors(key).find_map(|a| Some((a.to_string(), hit(a)?))))
        };
        let all = keys(changes);
        landings
            .iter()
            .filter(|l| l.planned != l.actual)
            .filter_map(|l| {
                let flat = all.iter().find_map(|key| {
                    let new = relanded_flat_id_key(key, &l.planned, &l.actual)?;
                    Some((key.clone(), new))
                });
                let relanded =
                    flat.or_else(|| find(&all, &|a| relanded_handle_key(a, &l.planned, &l.actual)));
                if relanded.is_some() {
                    return relanded;
                }
                if !same_parent(&l.planned, &l.actual) {
                    return None;
                }
                let name = l.actual.file_name()?.to_string_lossy().into_owned();
                let own = l.change_range.clone().and_then(|r| changes.get(r));
                let own = keys(own.unwrap_or(changes));
                let is_top = |hit: bool| hit.then(String::new);
                let (top, _) = find(&own, &|a| {
                    is_top(VirtualPath::from_string(a).fs_boundary_path() == l.planned)
                })
                .or_else(|| {
                    find(&own, &|a| {
                        is_top(same_location(a, &boundary_url(&l.planned)))
                    })
                })?;
                let actual = renamed_identity_key(&top, &name)?;
                Some((top, actual))
            })
            .collect()
    }

    /// The re-pointing of [`rebase_landing_side`] as it was before #3497: every top for every change.
    fn rebase_by_scan(
        changes: &[TagKeyChange],
        tops: &[(String, String)],
        side: LandingSide,
    ) -> Vec<TagKeyChange> {
        let retarget = |key: &String| {
            let mut best: Option<(usize, String)> = None;
            for (planned, actual) in tops {
                if let Some(new_key) = rebase_identity_key(key, planned, actual)
                    && best.as_ref().is_none_or(|(len, _)| planned.len() > *len)
                {
                    best = Some((planned.len(), new_key));
                }
            }
            best.map_or_else(|| key.clone(), |(_, k)| k)
        };
        changes.iter().map(|c| side.rebase(c, retarget)).collect()
    }

    /// The search of [`retarget_landings`] as it was before #3497: every change for every rename.
    fn retarget_landings_by_scan(
        changes: &[TagKeyChange],
        renames: &[LandingRename],
        side: LandingSide,
    ) -> Vec<TagKeyChange> {
        let tops: Vec<(String, String)> = renames
            .iter()
            .filter(|r| r.planned != r.actual)
            .filter_map(|r| {
                changes.iter().find_map(|c| {
                    let (depart, land) = (side.sent_key(c)?, side.key(c)?);
                    let top = key_and_ancestors(depart).find_map(|dp| {
                        if renamed_identity_key(dp, &r.depart_name).as_deref() != Some(dp) {
                            return None;
                        }
                        let lp = renamed_identity_key(dp, &r.planned)?;
                        (rebase_identity_key(depart, dp, &lp).as_ref() == Some(land)).then_some(lp)
                    })?;
                    let actual = renamed_identity_key(&top, &r.actual)?;
                    Some((top, actual))
                })
            })
            .collect();
        rebase_by_scan(changes, &tops, side)
    }

    /// Keys of every shape that a landing can have: of names, IDs and handles, nested, differing in case
    /// only, and with the same boundary path on two servers or accounts.
    fn landing_keys() -> Vec<String> {
        [
            url(r"C:\s\A\b\f.txt"),
            url(r"C:\s\a\b\f.txt"),
            url(r"C:\s\a"),
            url(r"c:\S\a\b\g.txt"),
            url(r"C:\s\a\a\f.txt"),
            url(r"C:\s\Ä b%.txt"),
            url(r"C:\s\ä b%.txt"),
            url(r"\\srv\share\d\a.txt"),
            url(r"\\SRV\Share\d\a.txt"),
            url(r"\\wsl.localhost\U\d\a.txt"),
            url(r"\\wsl.localhost\U\d\A.txt"),
            "archive:///C:/s/z.zip!/d/a.txt".to_string(),
            "archive:///C:/S/z.zip!/d/A.txt".to_string(),
            "sftp://u@host-a:22/home/d/a.txt".to_string(),
            "sftp://u@host-b:22/home/d/a.txt".to_string(),
            "https://contoso.sharepoint.com/sites/s/Docs/d/a.txt".to_string(),
            "https://www.dropbox.com/home/d/a%20b.txt".to_string(),
            "https://onedrive.live.com/d/a.txt".to_string(),
            "gdrive://11".to_string(),
            "pcloud://11".to_string(),
            "box://11".to_string(),
            "box://22".to_string(),
            "mega://u@example.com/DIRA0001/SUBA0001/FILE0001".to_string(),
            "mega://u@example.com/DIRA0001".to_string(),
            "mega://v@example.com/DIRA0001/FILE0002".to_string(),
        ]
        .into()
    }

    /// #3497: looking the changes up gives the same keys as going through all of them for each landing,
    /// for one landing and for all together, in both orders. Fails when: a kind of key is not in the
    /// lookup, another change than the first or another ancestor than the longest is taken, or the item's
    /// own changes are not kept to.
    #[test]
    fn landings_are_looked_up_as_by_going_through_all_changes() {
        let keys = landing_keys();
        let count = keys.len();
        let mut landings = Vec::new();
        for (n, key) in keys.iter().enumerate() {
            for a in key_and_ancestors(key) {
                let at = VirtualPath::from_string(a);
                let planned = at.fs_boundary_path();
                let mut spelled = vec![planned.clone()];
                spelled.extend(flat_id_scheme(&at).map(|_| PathBuf::from(at.to_canonical_url())));
                spelled.push(planned.to_string_lossy().to_uppercase().into());
                for planned in spelled {
                    let named = planned.with_file_name("n (2)");
                    for actual in [
                        named,
                        "99".into(),
                        "box://99".into(),
                        "/DIRB0001/NEWF0001".into(),
                    ] {
                        for change_range in [None, Some(n..n + 1), Some(0..n), Some(0..count + 9)] {
                            landings.push(MoveLanding {
                                planned: planned.clone(),
                                actual: actual.clone(),
                                change_range,
                            });
                        }
                    }
                }
            }
        }
        let mut reversed = landings.clone();
        reversed.reverse();
        let elsewhere = url(r"Z:\x");
        // Of two keys with the same boundary path, only the first is found: each is the first once.
        let mut found = HashSet::new();
        for backward in [false, true] {
            let mut keys = keys.clone();
            if backward {
                keys.reverse();
            }
            for side in [
                LandingSide::MovedTo,
                LandingSide::MovedFrom,
                LandingSide::Copied,
            ] {
                let changes: Vec<TagKeyChange> = keys
                    .iter()
                    .map(|key| match side {
                        LandingSide::MovedTo => TagKeyChange::Moved {
                            from: elsewhere.clone(),
                            to: key.clone(),
                            tags: Vec::new(),
                        },
                        LandingSide::MovedFrom => TagKeyChange::Moved {
                            from: key.clone(),
                            to: elsewhere.clone(),
                            tags: Vec::new(),
                        },
                        LandingSide::Copied => TagKeyChange::Copied {
                            to: key.clone(),
                            tags: Vec::new(),
                        },
                    })
                    .collect();
                for landings in landings
                    .iter()
                    .map(std::slice::from_ref)
                    .chain([landings.as_slice(), reversed.as_slice()])
                {
                    let tops = landing_tops(&changes, landings, side);
                    if landings.len() == 1 {
                        assert_eq!(
                            tops,
                            landing_tops_by_scan(&changes, landings, side),
                            "{landings:?}"
                        );
                        found.extend(tops.iter().map(|(planned, _)| planned.clone()));
                    }
                    assert_eq!(
                        rebase_landing_side(&changes, &tops, side),
                        rebase_by_scan(&changes, &tops, side),
                        "{landings:?}"
                    );
                }
            }
        }
        for key in &keys {
            assert!(found.contains(key), "no landing for {key}");
        }
    }

    /// #3497: the same for the Undo and the Redo of renames, of an item itself and of a folder above a
    /// tagged file. Fails when: the item of a rename is looked up by the names of another place, or a
    /// name that is encoded in the key is not found.
    #[test]
    fn renames_are_looked_up_as_by_going_through_all_changes() {
        let mut changes = Vec::new();
        let mut names = HashSet::new();
        for key in landing_keys() {
            for (n, a) in key_and_ancestors(&key).enumerate() {
                let name = format!("n {n}%ä");
                let Some(to) = renamed_identity_key(a, &name)
                    .and_then(|new| rebase_identity_key(&key, a, &new))
                else {
                    continue;
                };
                names.insert((last_names(a, 1).concat(), name));
                changes.push(TagKeyChange::Moved {
                    from: key.clone(),
                    to,
                    tags: Vec::new(),
                });
            }
        }
        let mut renames: Vec<LandingRename> = names
            .iter()
            .flat_map(|(old, new)| {
                [
                    landing(old, new, "x (2)"),
                    landing(old, new, new),
                    landing(new, old, "x (2)"),
                    landing(&old.to_uppercase(), new, "x (3)"),
                ]
            })
            .collect();
        renames.sort_by(|a, b| (&a.depart_name, &a.planned).cmp(&(&b.depart_name, &b.planned)));
        let mut backward = changes.clone();
        backward.reverse();
        for changes in [changes, backward] {
            for (side, landing_is_to) in [
                (LandingSide::MovedTo, true),
                (LandingSide::MovedFrom, false),
            ] {
                let mut repointed = HashSet::new();
                for renames in renames
                    .iter()
                    .map(std::slice::from_ref)
                    .chain([renames.as_slice()])
                {
                    let got = retarget_landings(&changes, renames, landing_is_to);
                    assert_eq!(
                        got,
                        retarget_landings_by_scan(&changes, renames, side),
                        "{renames:?}"
                    );
                    if let [only] = renames
                        && got != changes
                    {
                        repointed.extend([only.depart_name.clone(), only.planned.clone()]);
                    }
                }
                for name in ["f.txt", "a", "d", "Ä b%.txt", "a b.txt", "A.txt"] {
                    assert!(repointed.contains(name), "{name}: {repointed:?}");
                }
            }
        }
    }

    /// #3497: the same for the folders that the Undo of a move made again. Fails when: a planned path is
    /// looked up in one of its two forms only (a bare ID, or with the scheme).
    #[test]
    fn removed_folders_are_looked_up_as_by_going_through_all_of_them() {
        let forgotten: Vec<TagKeyChange> = landing_keys()
            .into_iter()
            .map(|key| TagKeyChange::Forgotten {
                key,
                tags: Vec::new(),
            })
            .collect();
        let landings = [
            move_landing("gdrive://11", "91"),
            move_landing("11", "92"),
            move_landing("box://22", "box://93"),
            move_landing("/DIRA0001", "/DIRB0001"),
            move_landing("/DIRA0001/FILE0002", "/DIRB0001/no handle"),
            move_landing(r"C:\s\a", r"C:\s\a (2)"),
        ];
        let by_scan = |landings: &[MoveLanding]| -> Vec<String> {
            landing_keys()
                .into_iter()
                .map(|key| {
                    landings
                        .iter()
                        .find_map(|l| {
                            relanded_flat_id_key(&key, &l.planned, &l.actual)
                                .or_else(|| relanded_handle_key(&key, &l.planned, &l.actual))
                        })
                        .unwrap_or(key)
                })
                .collect()
        };
        let mut backward = landings.to_vec();
        backward.reverse();
        for landings in [landings.to_vec(), backward] {
            let got: Vec<String> = retarget_removed_folders(&forgotten, &landings)
                .iter()
                .map(|c| LandingSide::Copied.key(c).unwrap().clone())
                .collect();
            assert_eq!(got, by_scan(&landings));
            assert_eq!(
                got.iter()
                    .zip(landing_keys())
                    .filter(|(a, b)| *a != b)
                    .count(),
                5
            );
        }
    }
}
