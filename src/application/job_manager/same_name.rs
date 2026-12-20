//! Items of **one job** that would land on the same name at the destination (#3404).
//!
//! The local FS settles the items of one call by itself (#3388, `local_filesystem::transfer::collisions`).
//! That covers neither the other file systems, which look only at what is at the destination when an
//! item's turn comes, nor a local transfer that reaches the shell in several calls (exclude patterns,
//! several source FSs): the later item found the earlier one there and overwrote it.
//!
//! # The rule (the owner's decision, the same as for #3388)
//!
//! One of them is carried and **the others stay where they are and are listed**
//! ([`UnfinishedKind::SameNameInTransfer`]). The first one is carried; under "Keep the newer one",
//! the newest. Only an item that already is at the destination under that name comes before them.
//! Folders of the same name are merged and the rule applies to what is in them.
//!
//! # Where it applies
//!
//! - Unattended (Overwrite, Skip, Keep newer): [`settle`] decides before anything is grouped or
//!   carried, so every route gets one item per name. A transfer in which no two names meet costs no
//!   round trip.
//! - With the confirmation, the answer is not known beforehand. [`separate_repeats`] hands the later
//!   items to a server-side transfer one at a time, so that [`ConflictResolver`] can tell them apart once
//!   "Overwrite all" was chosen.
//! - What is inside one folder is not looked at here. `copy_one_item` checks it against what the job
//!   has placed ([`OwnItems`](crate::domain::job_ui::OwnItems)).

use super::UnfinishedRows;
use super::flatten_descend::{DescendExpansion, OpenedSource, list_children, origin_of};
use super::jobs::{TransferGroup, transfer_name_rule, use_native_transfer};
use crate::application::unique_name;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    DescendedPlacement, FailureDetail, FileItem, FileSystem, FileType, NameEquivalence,
    TransferSource, UnfinishedItem, UnfinishedKind, is_same_filesystem, is_same_store,
};
use crate::domain::fs_boundary_path::join_child;
use crate::domain::job_ui::{ConflictResolver, OwnItem, OwnItems, UnattendedPolicy};
use crate::infrastructure::path_identity;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

/// What [`settle`] adds to a [`DescendExpansion`], whose `items` are then only the ones to carry.
#[derive(Default)]
pub(super) struct Settled {
    /// The items left at the source.
    pub left: Vec<TransferSource>,
    /// The folders taken apart.
    pub opened: Vec<TransferSource>,
    /// The merged folders, as placements below the destination. Parents come first.
    pub merged_dirs: Vec<Vec<String>>,
    /// The modification times for the merged folders that were not at the destination, as
    /// `(placement below the destination, time)`. Parents come first.
    pub dir_times: Vec<(Vec<String>, SystemTime)>,
}

/// Two names with the same key are one name in a folder with the rule `rule`.
pub(super) fn collision_key(rule: NameEquivalence, name: &str) -> String {
    match rule {
        // Here a pair that is missed is overwritten, so Windows decides instead of `to_lowercase`.
        NameEquivalence::IgnoreCaseAsWindows => path_identity::ordinal_key(name),
        _ => rule.name_key(name),
    }
}

/// Whether `existing` at the destination is the item `src` itself, also when they are spelled
/// differently. A round trip is paid only when the spelling differs.
pub(super) fn is_item_itself(
    src_fs: &dyn FileSystem,
    src: &Path,
    dest_fs: &dyn FileSystem,
    existing: &Path,
) -> Result<bool, AppError> {
    Ok(is_same_store(src_fs, dest_fs)
        && (existing == src
            || dest_fs.canonicalize_path(existing) == src_fs.canonicalize_path(src)
            || (is_same_filesystem(src_fs, dest_fs)
                && dest_fs.aliases_same_entry(existing, src)?)))
}

/// Decides which items are carried when several would land on the same name, and rewrites
/// `expansion` accordingly. The others are listed in `rows`. Nothing is written to a file system.
///
/// `policy` is `None` for the confirmation, which is left as it is, like "Keep both". It fails only
/// with [`AppError::OperationCancelled`].
///
/// In a move, folders are merged only where the source can remove the folders that become empty
/// (the owner's decision on PR#3414 review P2). Elsewhere the first one is carried whole and the
/// others stay, instead of leaving emptied folders behind unlisted.
pub(super) fn settle(
    expansion: &mut DescendExpansion,
    policy: Option<UnattendedPolicy>,
    is_move: bool,
    dest_fs: &dyn FileSystem,
    dest: &Path,
    rows: &mut UnfinishedRows,
    cancel: &AtomicBool,
) -> Result<Settled, AppError> {
    let policy = match policy {
        Some(
            policy @ (UnattendedPolicy::Overwrite
            | UnattendedPolicy::Skip
            | UnattendedPolicy::KeepNewer),
        ) => policy,
        Some(UnattendedPolicy::KeepBoth) | None => return Ok(Settled::default()),
    };
    let mut entries: Vec<Entry> = expansion
        .items
        .iter()
        .map(|source| Entry::submitted(source, &expansion.placements))
        .collect();
    let mut planner = Planner {
        policy,
        is_move,
        names: Names::new(dest_fs, dest),
        cancel,
        expansion,
        rows,
        settled: Settled::default(),
    };
    // Every pass takes apart the folders that meet on one level, so it ends at the deepest one.
    while planner.pass(&mut entries)? {}
    let Planner { settled, .. } = planner;
    expansion.items = entries
        .into_iter()
        .filter(|entry| !entry.in_place)
        .map(|entry| entry.source)
        .collect();
    Ok(settled)
}

/// Takes the items out of the server-side groups that may meet an earlier item of the job, and makes
/// each a group of its own ([`TransferGroup::repeats_own`]). Whether they do meet is found out when their
/// turn comes ([`announce_repeat`]), so this looks at the names only and errs on the side of separating:
///
/// - the same name, also where the file system claims to tell the two spellings apart,
/// - a name that "Keep both" could have given to an earlier item (`a~1.txt` after `a.txt`),
/// - anything placed in a folder that an earlier item may have brought along,
/// - the name of a folder that the job creates by itself (`ensure_dirs` and the folders of the groups),
/// - anything placed in a folder that a streamed item from a converting source (Google Drive) reaches
///   first. Its name changes on the way (`report` lands as `report.docx`, and "Keep both" may number
///   it), so no rule on names can tell what it will be; [`announce_repeat`] then compares with the name
///   it actually took (PR#3414 review P2).
///
/// The local FS keeps its own confirmation, so its groups stay as they are.
pub(super) fn separate_repeats(
    groups: Vec<TransferGroup>,
    ensure_dirs: &[Vec<String>],
    dest_fs: &dyn FileSystem,
) -> Vec<TransferGroup> {
    if dest_fs
        .as_writable()
        .is_some_and(|w| w.settles_same_names())
    {
        return groups;
    }
    let mut seen: HashSet<(Vec<String>, String)> = HashSet::new();
    let mut numbered: HashSet<(Vec<String>, String)> = HashSet::new();
    // The folders that a streamed item reaches whose name may change on the way.
    let mut converted_into: HashSet<Vec<String>> = HashSet::new();
    let folded =
        |dir: &[String]| -> Vec<String> { dir.iter().map(|s| OwnItems::fold(s)).collect() };
    let mut made: HashSet<Vec<String>> = HashSet::new();
    for dir in ensure_dirs.iter().chain(groups.iter().map(|g| &g.rel_dir)) {
        note_prefixes(&mut made, &folded(dir));
    }
    let mut separated = Vec::with_capacity(groups.len());
    for mut group in groups {
        let dir = folded(&group.rel_dir);
        let in_carried =
            (0..dir.len()).any(|at| seen.contains(&(dir[..at].to_vec(), dir[at].clone())));
        let divides = use_native_transfer(group.fs.as_ref(), dest_fs);
        let mut repeats = Vec::new();
        let mut first = Vec::with_capacity(group.items.len());
        for item in std::mem::take(&mut group.items) {
            let name = item.2.as_deref().unwrap_or(&item.1);
            let key = OwnItems::fold(name);
            let base = without_number(&key);
            let mut path = dir.clone();
            path.push(key.clone());
            let meets = !seen.insert((dir.clone(), key.clone())) || made.contains(&path);
            let meets_numbered = !numbered.insert((dir.clone(), base.clone())) && base != key;
            let meets_converted = converted_into.contains(&dir);
            if !divides && group.fs.as_exportable().is_some() {
                converted_into.insert(dir.clone());
            }
            if (meets || meets_numbered || meets_converted || in_carried) && divides {
                repeats.push(TransferGroup {
                    fs: group.fs.clone(),
                    rel_dir: group.rel_dir.clone(),
                    items: vec![item],
                    repeats_own: true,
                });
            } else {
                first.push(item);
            }
        }
        if !first.is_empty() {
            group.items = first;
            separated.push(group);
        }
        separated.extend(repeats);
    }
    separated
}

/// `a.txt` for `a~1.txt`, the form of `unique_name::resolve_duplicate_name`.
fn without_number(name: &str) -> String {
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    match stem.rsplit_once('~') {
        Some((base, number))
            if !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) =>
        {
            format!("{base}{extension}")
        }
        _ => name.to_string(),
    }
}

/// Whether a path composed from a folder and a name points at the item.
fn composes_paths(dest_fs: &dyn FileSystem) -> bool {
    dest_fs
        .as_writable()
        .is_some_and(|w| !w.requires_create_before_write() && !w.reports_landed_identity())
}

/// The item of this transfer that was placed as `name` in `dir` before, if there is one.
pub(super) fn own_match<'c>(
    conflict: &'c ConflictResolver,
    dest_fs: &dyn FileSystem,
    dir: &Path,
    name: &str,
) -> Option<(&'c str, &'c OwnItem)> {
    conflict.own_items().find(dir, name, |other| {
        let rule = dest_fs.name_equivalence_in(dir, &[]);
        if collision_key(rule, other) == collision_key(rule, name) {
            return true;
        }
        // A server that ignores case although its protocol does not say so (SFTP or WebDAV on
        // Windows). Both have to be there for the question. An answer that fails counts as the same
        // item: it is then left at the source instead of overwriting.
        let (other, path) = (join_child(dir, other), join_child(dir, name));
        composes_paths(dest_fs)
            && dest_fs.exists(&path)
            && dest_fs
                .aliases_same_entry(&other, &path)
                .unwrap_or_else(|e| {
                    log::warn!("cannot tell {other:?} and {path:?} apart: {e}");
                    true
                })
    })
}

/// Enters the folder `rel_dir` below the destination, which the job has created as `made` (its
/// prefixes are in `dirs`), and returns the path to place the items in.
///
/// A folder that the transfer has placed already is entered by the path used then, so that a different
/// spelling does not hide what is in it.
pub(super) fn enter_dir(
    conflict: &mut ConflictResolver,
    dest_fs: &dyn FileSystem,
    base: &Path,
    rel_dir: &[String],
    made: PathBuf,
    dirs: &HashMap<Vec<String>, PathBuf>,
) -> PathBuf {
    if !conflict.tracks_own_items() {
        return made;
    }
    let mut current = base.to_path_buf();
    for (at, name) in rel_dir.iter().enumerate() {
        let Some(made) = dirs.get(&rel_dir[..=at]) else {
            return made;
        };
        current = enter_child(conflict, dest_fs, &current, name, made.clone());
    }
    current
}

/// Enters the folder `name` in `dir`, which was created (or found) as `made`. See [`enter_dir`].
pub(super) fn enter_child(
    conflict: &mut ConflictResolver,
    dest_fs: &dyn FileSystem,
    dir: &Path,
    name: &str,
    made: PathBuf,
) -> PathBuf {
    if !conflict.tracks_own_items() {
        return made;
    }
    let composes = composes_paths(dest_fs);
    let (entered, whole) = match own_match(conflict, dest_fs, dir, name) {
        Some((_, OwnItem::Dir(first))) if composes => (first.clone(), false),
        Some((_, OwnItem::Item(_))) => (made, true),
        _ => (made, false),
    };
    let whole = whole || conflict.own_items().is_whole(dir);
    let own_items = conflict.own_items_mut();
    if whole {
        own_items.note_whole(&entered);
    }
    own_items.note(dir, name, OwnItem::Dir(entered.clone()));
    entered
}

/// Tells the resolver whether the group's item meets an earlier one of the transfer. To be called
/// before every native transfer.
pub(super) fn announce_repeat(
    conflict: &mut ConflictResolver,
    dest_fs: &dyn FileSystem,
    dir: &Path,
    group: &TransferGroup,
) {
    let against_own = group.repeats_own
        && (conflict.own_items().is_whole(dir)
            || group.items.iter().any(|(_, name, dest_name)| {
                own_match(conflict, dest_fs, dir, dest_name.as_deref().unwrap_or(name)).is_some()
            }));
    conflict.set_against_own(against_own);
    conflict.take_left_names();
}

/// Notes what a native transfer placed in `dir`, for the groups after it. `landed` is what it reported
/// as `(source, destination)`.
pub(super) fn note_carried(
    conflict: &mut ConflictResolver,
    dest_fs: &dyn FileSystem,
    dir: &Path,
    group: &TransferGroup,
    landed: &[(PathBuf, PathBuf)],
) {
    let left = conflict.take_left_names();
    if !conflict.tracks_own_items() || conflict.replaces_nothing_more() {
        return;
    }
    let names: Vec<String> = if dest_fs
        .as_writable()
        .is_some_and(|w| w.settles_same_names())
    {
        // The shell asks by itself, so only the report tells what was carried.
        landed
            .iter()
            .filter_map(|(_, dest)| Some(dest.file_name()?.to_string_lossy().into_owned()))
            .collect()
    } else {
        let placed = group
            .items
            .iter()
            .map(|(_, name, dest_name)| dest_name.as_ref().unwrap_or(name))
            .filter(|name| !left.iter().any(|(left, _)| left == *name))
            .cloned();
        let renamed = left
            .iter()
            .filter(|(_, keeps_both)| *keeps_both)
            .filter_map(|(name, _)| numbered_name(dest_fs, dir, name));
        placed.chain(renamed).collect()
    };
    for name in names {
        conflict
            .own_items_mut()
            .note(dir, &name, OwnItem::Item(None));
    }
}

/// The name under which "Keep both" has just placed `name` in `dir`. The transfer does not report it,
/// but it took the first free number, so it is the last one in use before a gap.
fn numbered_name(dest_fs: &dyn FileSystem, dir: &Path, name: &str) -> Option<String> {
    let last = std::cell::RefCell::new(None);
    unique_name::resolve_duplicate_name(name, |candidate| {
        let exists = unique_name::name_exists(dest_fs, dir, candidate);
        if exists && candidate != name {
            *last.borrow_mut() = Some(candidate.to_string());
        }
        exists
    });
    last.into_inner()
}

/// Lists the only item of a group that the transfer left out because of an earlier item
/// ([`ConflictResolver::kept_own`]). Returns whether it did.
pub(super) fn list_kept_repeat(
    conflict: &ConflictResolver,
    group: &TransferGroup,
    rows: &mut UnfinishedRows,
) -> bool {
    if !conflict.kept_own() {
        return false;
    }
    for (path, name, _) in &group.items {
        rows.push(
            &group.fs,
            UnfinishedItem {
                src: path.clone(),
                name: name.clone(),
                top_src: path.clone(),
                rel_dir: Vec::new(),
                kind: UnfinishedKind::SameNameInTransfer,
                landed_name: None,
            },
        );
    }
    true
}

/// Lists the top-level items of a server-side group that the transfer skipped against an existing
/// item at the destination (#3420). Every server-side FS resolves conflicts only for the top-level
/// items of a call, with the name it gives at the destination (`dest_name_at`), through
/// [`ConflictResolver::resolve`], so what it left as it is identifies the items it skipped; the FSs
/// need not report them. A skip is attributed by identity first: an FS whose conflict name can differ
/// from the name the job submitted attaches the source
/// ([`ConflictInfo::for_source`](crate::domain::job_ui::ConflictInfo::for_source)), and the item with
/// that path is the one skipped. The other skips (no source, or one that is none of the group's)
/// match by the landing name, for the FSs that name the item as the job did. `reported` are the rows
/// the FS did report, which are not listed twice.
/// The local FS reports its own skips.
///
/// The overwrites the FS refused because a folder is involved are listed here too, as failed with the
/// reason ([`ConflictResolver::refused`], #3423).
pub(super) fn list_skipped(
    conflict: &ConflictResolver,
    dest_fs: &dyn FileSystem,
    group: &TransferGroup,
    reported: &[UnfinishedItem],
    rows: &mut UnfinishedRows,
) {
    if dest_fs
        .as_writable()
        .is_some_and(|writable| writable.settles_same_names())
    {
        return;
    }
    let by_source = |path: &PathBuf| {
        conflict
            .skipped()
            .iter()
            .any(|(_, src)| src.as_ref() == Some(path))
    };
    for (path, name, dest_name) in &group.items {
        if let Some(refused) = conflict.refused().iter().find(|r| r.src == *path) {
            rows.push(
                &group.fs,
                UnfinishedItem {
                    src: path.clone(),
                    name: name.clone(),
                    top_src: path.clone(),
                    rel_dir: Vec::new(),
                    kind: UnfinishedKind::Failed {
                        detail: refused.detail.clone(),
                    },
                    landed_name: None,
                },
            );
            continue;
        }
        let landing = dest_name.as_deref().unwrap_or(name);
        let skipped = by_source(path)
            || conflict.skipped().iter().any(|(left, src)| {
                left == landing
                    && src
                        .as_ref()
                        .is_none_or(|src| !group.items.iter().any(|(item, ..)| item == src))
            });
        if !skipped || reported.iter().any(|row| row.src == *path) {
            continue;
        }
        log::info!(
            "not transferred because an item of the same name is at the destination: {}",
            path.display()
        );
        rows.push(
            &group.fs,
            UnfinishedItem {
                src: path.clone(),
                name: name.clone(),
                top_src: path.clone(),
                rel_dir: Vec::new(),
                kind: UnfinishedKind::Skipped,
                landed_name: None,
            },
        );
    }
}

/// One item under consideration.
struct Entry {
    source: TransferSource,
    /// What the FS says about it. Read only for an item whose name meets another one.
    item: Option<FileItem>,
    /// The name it takes at the destination, where that differs from what `source` says (an item that
    /// is converted on the way).
    landing: Option<String>,
    /// The submitted item it comes from.
    top_src: PathBuf,
    /// The real names from `top_src` down to the parent of this item. Empty for `top_src` itself.
    above: Vec<String>,
    /// Whether the place at the source can no longer be derived from the names (a folded name).
    folded: bool,
    /// Below a folder that is the destination folder itself, so it already is in its place. Nothing is
    /// done for it, but it comes before the others.
    in_place: bool,
}

impl Entry {
    fn submitted(
        source: &TransferSource,
        placements: &HashMap<PathBuf, DescendedPlacement>,
    ) -> Self {
        let placement = placements.get(&source.path);
        let origin = placement.and_then(|p| p.origin.as_ref());
        Self {
            item: None,
            landing: None,
            top_src: placement.map_or_else(|| source.path.clone(), |p| p.top_src.clone()),
            above: origin.map(|o| o.rel_dir.clone()).unwrap_or_default(),
            folded: match placement {
                Some(_) => origin.is_none(),
                None => source.dest_name.is_some(),
            },
            in_place: false,
            source: source.clone(),
        }
    }

    fn landing_name(&self) -> &str {
        self.landing
            .as_deref()
            .or(self.source.dest_name.as_deref())
            .unwrap_or(&self.source.name)
    }

    fn modified(&self) -> Option<SystemTime> {
        self.item.as_ref().and_then(|item| item.last_modified)
    }

    /// A folder that can be taken apart. A link to a folder is not one: what is behind it is not part
    /// of the item, and a move would empty it.
    fn is_plain_dir(&self) -> bool {
        self.item
            .as_ref()
            .is_some_and(|item| item.is_dir() && !item.is_opaque_reparse_point())
    }
}

/// How the folders below the destination tell names apart.
struct Names<'a> {
    dest_fs: &'a dyn FileSystem,
    dest: &'a Path,
    /// Whether the destination settles the items of one call by itself.
    dest_settles: bool,
    rules: HashMap<Vec<String>, NameEquivalence>,
    /// The first spelling of every folder seen, by `(its parent, key)`.
    spellings: HashMap<(Vec<String>, String), String>,
}

impl<'a> Names<'a> {
    fn new(dest_fs: &'a dyn FileSystem, dest: &'a Path) -> Self {
        Self {
            dest_fs,
            dest,
            dest_settles: dest_fs
                .as_writable()
                .is_some_and(|w| w.settles_same_names()),
            rules: HashMap::new(),
            spellings: HashMap::new(),
        }
    }

    /// The rule of the folder `rel_dir` below the destination. Only the local FS has folders that
    /// differ in it. One that does not exist yet takes over the rule of the folder it is created in.
    fn rule(&mut self, rel_dir: &[String]) -> NameEquivalence {
        if let Some(rule) = self.rules.get(rel_dir) {
            return *rule;
        }
        let rule = match rel_dir.split_last() {
            None => self.dest_fs.name_equivalence_in(self.dest, &[]),
            Some((_, parent)) => {
                let parent_rule = self.rule(parent);
                let path = rel_dir
                    .iter()
                    .fold(self.dest.to_path_buf(), |dir, name| join_child(&dir, name));
                if self.dest_settles && self.dest_fs.exists(&path) {
                    self.dest_fs.name_equivalence_in(&path, &[])
                } else {
                    parent_rule
                }
            }
        };
        self.rules.insert(rel_dir.to_vec(), rule);
        rule
    }

    fn key(&mut self, rel_dir: &[String], name: &str) -> String {
        let rule = self.rule(rel_dir);
        collision_key(rule, name)
    }

    /// `rel_dir` with every segment in the spelling seen first, so that what goes to one folder is
    /// also grouped as one.
    fn canonical(&mut self, rel_dir: &[String]) -> Vec<String> {
        let mut canonical: Vec<String> = Vec::with_capacity(rel_dir.len());
        for name in rel_dir {
            let key = self.key(&canonical, name);
            let spelling = self
                .spellings
                .entry((canonical.clone(), key))
                .or_insert_with(|| name.clone())
                .clone();
            canonical.push(spelling);
        }
        canonical
    }
}

struct Planner<'a> {
    policy: UnattendedPolicy,
    is_move: bool,
    names: Names<'a>,
    cancel: &'a AtomicBool,
    expansion: &'a mut DescendExpansion,
    rows: &'a mut UnfinishedRows,
    settled: Settled,
}

impl Planner<'_> {
    fn check_cancel(&self) -> Result<(), AppError> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        Ok(())
    }

    /// Settles the names as they are now. Returns whether a folder was taken apart, so that its
    /// children have to be looked at.
    fn pass(&mut self, entries: &mut Vec<Entry>) -> Result<bool, AppError> {
        self.check_cancel()?;
        // The folders that the job creates anyway, because something is placed in them.
        let mut implied: HashSet<Vec<String>> = HashSet::new();
        for rel_dir in &mut self.expansion.ensure_dirs {
            *rel_dir = self.names.canonical(rel_dir);
            note_prefixes(&mut implied, rel_dir);
        }
        for entry in entries.iter_mut() {
            if entry.source.rel_dir.is_empty() {
                continue;
            }
            let canonical = self.names.canonical(&entry.source.rel_dir);
            if canonical != entry.source.rel_dir {
                if let Some(p) = self.expansion.placements.get_mut(&entry.source.path) {
                    p.dest_rel_dir.clone_from(&canonical);
                }
                entry.source.rel_dir = canonical;
            }
            note_prefixes(&mut implied, &entry.source.rel_dir);
        }
        self.read_converted(entries);

        let mut groups: HashMap<(Vec<String>, String), Vec<usize>> = HashMap::new();
        let mut order = Vec::new();
        for (at, entry) in entries.iter().enumerate() {
            let rel_dir = entry.source.rel_dir.clone();
            let key = self.names.key(&rel_dir, entry.landing_name());
            let group = groups.entry((rel_dir.clone(), key.clone())).or_default();
            if group.is_empty() {
                order.push((rel_dir, key));
            }
            group.push(at);
        }

        let mut slots: Vec<Option<Entry>> = entries.drain(..).map(Some).collect();
        // What takes the place of an entry: itself, its children, or nothing.
        let mut placed: Vec<Vec<Entry>> = slots.iter().map(|_| Vec::new()).collect();
        let mut opened_any = false;
        for id in order {
            let members: Vec<(usize, Entry)> = groups
                .remove(&id)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|at| slots[at].take().map(|entry| (at, entry)))
                .collect();
            let is_implied = self.names.spellings.get(&id).is_some_and(|name| {
                let mut folder = id.0.clone();
                folder.push(name.clone());
                implied.contains(&folder)
            });
            if members.len() == 1 && !is_implied {
                for (at, entry) in members {
                    placed[at].push(entry);
                }
                continue;
            }
            self.check_cancel()?;
            opened_any |= self.settle_name(members, is_implied, &mut placed)?;
        }
        entries.extend(placed.into_iter().flatten());
        Ok(opened_any)
    }

    /// Settles the items that have one name. `implied` is whether a folder is created under it anyway.
    fn settle_name(
        &mut self,
        members: Vec<(usize, Entry)>,
        implied: bool,
        placed: &mut [Vec<Entry>],
    ) -> Result<bool, AppError> {
        // The same item submitted twice is one item.
        let mut unique: Vec<(usize, Entry)> = Vec::with_capacity(members.len());
        for (at, entry) in members {
            let twice = unique.iter().any(|(_, other)| {
                other.source.path == entry.source.path
                    && is_same_filesystem(other.source.fs.as_ref(), entry.source.fs.as_ref())
            });
            if !twice {
                unique.push((at, entry));
            }
        }
        let mut members = unique;
        let one_call = self.names.dest_settles
            && members
                .iter()
                .all(|(_, e)| !e.in_place && self.is_native(&e.source));
        if !implied && (members.len() == 1 || one_call) {
            for (at, entry) in members {
                placed[at].push(entry);
            }
            return Ok(false);
        }
        for (_, entry) in &mut members {
            read_item(entry);
        }

        let Some((_, first)) = members.first() else {
            return Ok(false);
        };
        let first_rel = first.source.rel_dir.clone();
        let first_name = first.landing_name().to_string();
        let first_is_dir = first.is_plain_dir();
        let existing = self.existing_at(&first_rel, &first_name);
        let existing_is_dir = existing.as_ref().map(|path| {
            self.names
                .dest_fs
                .get_item(path)
                .is_ok_and(|item| item.is_dir())
        });
        let wants_folder = implied || existing_is_dir.unwrap_or(first_is_dir);
        let (folders, files): (Vec<_>, Vec<_>) =
            members.into_iter().partition(|(_, e)| e.is_plain_dir());

        if implied || files.is_empty() || (wants_folder && !folders.is_empty()) {
            for (_, loser) in files {
                self.displace(loser);
            }
            let alone = folders.len() == 1 && !implied;
            let may_merge = implied
                || match existing_is_dir {
                    None => true,
                    Some(true) => folders.iter().all(|(_, e)| self.merges(&e.source)),
                    Some(false) => false,
                };
            let placeable = transfer_name_rule(self.names.dest_fs, self.names.dest)
                .check(&first_name)
                .is_ok();
            let empties = !self.is_move
                || folders.iter().all(|(_, e)| {
                    e.source
                        .fs
                        .as_writable()
                        .is_some_and(|w| w.removes_empty_dirs())
                });
            // A folder is created under the name anyway (exclude patterns), so a whole folder could
            // only be taken apart, and its source would stay behind emptied. It stays as it is.
            if implied && !empties {
                for (_, loser) in folders {
                    self.displace(loser);
                }
                return Ok(false);
            }
            if !alone && may_merge && placeable && empties {
                let is_new = existing.is_none() && !implied;
                return self.open(folders, existing.as_deref(), is_new, placed);
            }
            self.carry_one(folders, existing.as_deref(), placed);
        } else {
            for (_, loser) in folders {
                self.displace(loser);
            }
            self.carry_one(files, existing.as_deref(), placed);
        }
        Ok(false)
    }

    /// Whether carrying a folder onto an existing one merges the two, so that taking it apart gives
    /// the same result. A server-side transfer and an ID-based destination refuse it or create a second
    /// folder.
    fn merges(&self, source: &TransferSource) -> bool {
        if self.is_native(source) {
            return self.names.dest_settles;
        }
        self.names
            .dest_fs
            .as_writable()
            .is_some_and(|w| !w.requires_create_before_write() && !w.reports_landed_identity())
    }

    fn is_native(&self, source: &TransferSource) -> bool {
        use_native_transfer(source.fs.as_ref(), self.names.dest_fs)
    }

    /// Carries one of the items and leaves the others where they are.
    fn carry_one(
        &mut self,
        members: Vec<(usize, Entry)>,
        existing: Option<&Path>,
        placed: &mut [Vec<Entry>],
    ) {
        let in_place = members
            .iter()
            .position(|(_, e)| self.is_in_place(e, existing));
        // Folders that cannot be merged are handed over in their order. The time of a folder says
        // nothing about what is in it.
        let is_folder = members.iter().all(|(_, e)| e.is_plain_dir());
        let winner = in_place.unwrap_or_else(|| {
            if is_folder {
                0
            } else {
                self.preferred(&members)
            }
        });
        for (nth, (at, entry)) in members.into_iter().enumerate() {
            if nth == winner {
                placed[at].push(entry);
            } else {
                self.displace(entry);
            }
        }
    }

    fn preferred(&self, members: &[(usize, Entry)]) -> usize {
        if self.policy != UnattendedPolicy::KeepNewer {
            return 0;
        }
        let mut best = 0;
        for (nth, (_, entry)) in members.iter().enumerate() {
            // Only a strictly newer one, so that the first wins a tie.
            if entry.modified() > members[best].1.modified() {
                best = nth;
            }
        }
        best
    }

    /// Whether the item already is what its name points at. An identity that cannot be asked counts as
    /// different: the item is then settled by the order.
    fn is_in_place(&self, entry: &Entry, existing: Option<&Path>) -> bool {
        entry.in_place
            || existing.is_some_and(|existing| {
                if self.is_in_same_folder(entry, existing) {
                    return true;
                }
                is_item_itself(
                    entry.source.fs.as_ref(),
                    &entry.source.path,
                    self.names.dest_fs,
                    existing,
                )
                .unwrap_or_else(|e| {
                    log::warn!("cannot tell whether {existing:?} is the item itself: {e}");
                    false
                })
            })
    }

    /// Whether the item is in the folder of `existing` with the same name in another case. The looked up
    /// path takes over the spelling it was asked for, so the paths alone do not tell.
    fn is_in_same_folder(&self, entry: &Entry, existing: &Path) -> bool {
        let source = &entry.source;
        let Some(rule) = self.names.rules.get(&source.rel_dir) else {
            return false;
        };
        let key = |path: &Path| {
            path.file_name()
                .map(|name| collision_key(*rule, &name.to_string_lossy()))
        };
        is_same_store(source.fs.as_ref(), self.names.dest_fs)
            && self
                .names
                .dest_fs
                .as_writable()
                .is_some_and(|w| !w.requires_create_before_write() && !w.reports_landed_identity())
            && existing.parent() == source.path.parent()
            && key(existing) == key(&source.path)
    }

    fn displace(&mut self, entry: Entry) {
        log::info!(
            "not transferred because another item of the transfer has the same name: {:?}",
            entry.source.path
        );
        self.leave(entry.source, UnfinishedKind::SameNameInTransfer);
    }

    /// Lists an item that is not carried, so that a retry from the list finds it.
    fn leave(&mut self, source: TransferSource, kind: UnfinishedKind) {
        self.rows.push(
            &source.fs,
            UnfinishedItem {
                src: source.path.clone(),
                name: source.name.clone(),
                top_src: source.path.clone(),
                rel_dir: Vec::new(),
                kind,
                landed_name: None,
            },
        );
        self.settled.left.push(source);
    }

    /// Takes the folders apart that merge into one, so that their children are settled together.
    fn open(
        &mut self,
        folders: Vec<(usize, Entry)>,
        existing: Option<&Path>,
        is_new: bool,
        placed: &mut [Vec<Entry>],
    ) -> Result<bool, AppError> {
        let mut merged: Option<Vec<String>> = None;
        for (at, folder) in folders {
            self.check_cancel()?;
            let children =
                match list_children(folder.source.fs.as_ref(), &folder.source.path, self.cancel) {
                    Ok(children) => children,
                    Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
                    Err(e) => {
                        log::warn!(
                            "cannot enumerate for the merge: {:?} ({e})",
                            folder.source.path
                        );
                        self.leave(
                            folder.source,
                            UnfinishedKind::Failed {
                                detail: FailureDetail::of(&e),
                            },
                        );
                        continue;
                    }
                };
            let rel_dir = match &merged {
                Some(rel_dir) => rel_dir.clone(),
                None => {
                    let mut rel_dir = folder.source.rel_dir.clone();
                    rel_dir.push(folder.landing_name().to_string());
                    let rel_dir = self.names.canonical(&rel_dir);
                    if is_new && let Some(modified) = folder.modified() {
                        self.settled.dir_times.push((rel_dir.clone(), modified));
                    }
                    // An empty folder has no item that would create it.
                    self.expansion.ensure_dirs.push(rel_dir.clone());
                    self.settled.merged_dirs.push(rel_dir.clone());
                    merged = Some(rel_dir.clone());
                    rel_dir
                }
            };
            placed[at].extend(self.children_of(&folder, children, &rel_dir, existing));
            self.settled.opened.push(folder.source);
        }
        Ok(merged.is_some())
    }

    /// Turns the children of an opened folder into items placed in `rel_dir`.
    fn children_of(
        &mut self,
        folder: &Entry,
        children: Vec<FileItem>,
        rel_dir: &[String],
        existing: Option<&Path>,
    ) -> Vec<Entry> {
        let source = &folder.source;
        let in_place = self.is_in_place(folder, existing);
        let real_name = folder
            .item
            .as_ref()
            .map_or(&source.name, |item| &item.name)
            .clone();
        let mut above = folder.above.clone();
        above.push(real_name);
        if !in_place {
            // The folder itself, and with it what a move removes once it is empty.
            self.expansion.opened.push(OpenedSource {
                fs: source.fs.clone(),
                path: source.path.clone(),
                top_src: folder.top_src.clone(),
                top_name: above[0].clone(),
                sub_dirs: above[1..].to_vec(),
            });
        }
        let keeps_links = self.names.dest_settles && self.is_native(source);
        let mut entries = Vec::with_capacity(children.len());
        for child in children {
            if child.file_type == FileType::ParentDir {
                continue;
            }
            // As in `copy_one_item`, a link below a carried folder is listed and not followed. The
            // shell carries it as a link.
            if child.is_opaque_reparse_point() && !keeps_links && !in_place {
                self.rows.push(
                    &source.fs,
                    UnfinishedItem {
                        src: child.path,
                        name: child.name,
                        top_src: source.path.clone(),
                        rel_dir: vec![folder.landing_name().to_string()],
                        kind: UnfinishedKind::Skipped,
                        landed_name: None,
                    },
                );
                continue;
            }
            if !in_place {
                self.expansion.placements.insert(
                    child.path.clone(),
                    DescendedPlacement {
                        dest_name: None,
                        dest_rel_dir: rel_dir.to_vec(),
                        origin: origin_of(&above, &child.name, folder.folded),
                        top_src: folder.top_src.clone(),
                    },
                );
            }
            entries.push(Entry {
                source: TransferSource {
                    path: child.path.clone(),
                    name: child.name.clone(),
                    fs: source.fs.clone(),
                    rel_dir: rel_dir.to_vec(),
                    dest_name: None,
                    descend: None,
                    subtree: None,
                },
                landing: self.converted_name(source, &child, &child.name),
                item: Some(child),
                top_src: folder.top_src.clone(),
                above: above.clone(),
                folded: folder.folded,
                in_place,
            });
        }
        entries
    }

    /// The path of `name` in the folder `rel_dir` below the destination, if it is there. A failed
    /// lookup counts as absent: the transfer asks again and reports it.
    fn existing_at(&self, rel_dir: &[String], name: &str) -> Option<PathBuf> {
        let dest_fs = self.names.dest_fs;
        let w = dest_fs.as_writable()?;
        let mut current = self.names.dest.to_path_buf();
        for segment in rel_dir.iter().map(String::as_str).chain([name]) {
            current = match w.resolve_existing(&current, segment) {
                Ok(Some(existing)) => existing,
                Ok(None) if !w.requires_create_before_write() => {
                    let path = join_child(&current, segment);
                    dest_fs.get_item(&path).ok()?;
                    path
                }
                _ => return None,
            };
        }
        Some(current)
    }

    /// The name `item` gets when it is converted on the way (a Google document becomes a `.docx`).
    fn converted_name(
        &self,
        source: &TransferSource,
        item: &FileItem,
        name: &str,
    ) -> Option<String> {
        if self.is_native(source) {
            return None;
        }
        source
            .fs
            .as_exportable()?
            .export_plan(name, item.subkind)
            .map(|plan| plan.file_name)
    }

    /// Finds out the names of the items that are converted on the way. What kind an item is has to be
    /// asked, so only those are read whose name meets another one, with or without an extension.
    fn read_converted(&mut self, entries: &mut [Entry]) {
        let converts = |planner: &Self, e: &Entry| {
            e.item.is_none()
                && e.source.fs.as_exportable().is_some()
                && !planner.is_native(&e.source)
        };
        if !entries.iter().any(|e| converts(self, e)) {
            return;
        }
        let mut seen: HashMap<(Vec<String>, String), usize> = HashMap::new();
        for entry in entries.iter() {
            let rel_dir = &entry.source.rel_dir;
            let name = entry.landing_name();
            let mut keys = vec![self.names.key(rel_dir, name)];
            if let Some((stem, _)) = name.rsplit_once('.') {
                keys.push(self.names.key(rel_dir, stem));
            }
            for key in keys {
                *seen.entry((rel_dir.clone(), key)).or_default() += 1;
            }
        }
        for entry in entries.iter_mut() {
            let id = (
                entry.source.rel_dir.clone(),
                self.names.key(&entry.source.rel_dir, entry.landing_name()),
            );
            if !converts(self, entry) || seen.get(&id).is_none_or(|n| *n < 2) {
                continue;
            }
            read_item(entry);
            if let Some(item) = &entry.item {
                let name = entry.source.dest_name.as_deref().unwrap_or(&item.name);
                entry.landing = self.converted_name(&entry.source, item, name);
            }
        }
    }
}

fn read_item(entry: &mut Entry) {
    if entry.item.is_none() {
        match entry.source.fs.get_item(&entry.source.path) {
            Ok(item) => entry.item = Some(item),
            // It stays in the running as a file, and the transfer reports the failure.
            Err(e) => log::warn!("cannot read {:?}: {e}", entry.source.path),
        }
    }
}

fn note_prefixes(implied: &mut HashSet<Vec<String>>, rel_dir: &[String]) {
    for depth in (1..=rel_dir.len()).rev() {
        if !implied.insert(rel_dir[..depth].to_vec()) {
            break;
        }
    }
}
