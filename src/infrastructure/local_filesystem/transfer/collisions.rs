//! Items of **one transfer** that would land on the same name (#3388).
//!
//! [`expand_colliding_folders`](super::expand_colliding_folders) looks at what exists before the
//! transfer, so it does not see `x\a.txt` and `y\a.txt` submitted together, nor `a.txt` and `A.txt`
//! of a case-sensitive folder carried to an ordinary one. Left to the shell (measured), "Skip"
//! stopped on its confirmation, and an overwriting move lost the content of the first item without
//! any report.
//!
//! # The rule (the owner's decision)
//!
//! One of them is carried and **the others stay where they are and are listed**
//! ([`UnfinishedKind::SameNameInTransfer`](crate::domain::file_system::UnfinishedKind)). The first
//! one is carried; under "Keep the newer one", the newest. Only an item that already is at the
//! destination under that name comes before them, since it cannot be moved out of the way.
//! "Overwrite" is the permission to replace what was at the destination before, not another item of
//! the same transfer.
//!
//! Folders of the same name are merged, as with an existing folder, and the rule applies to the
//! files in them. "Keep both", the confirmation and folder sync are left to the shell as before.
//!
//! # Why it is planned before the transfer
//!
//! A single item cannot be refused while the shell runs: what `PreCopyItem` / `PreMoveItem` return
//! is ignored when it is a success code and aborts the whole operation when it is a failure
//! (measured).
//!
//! A folder that holds no such names is handed over whole, so that it stays undoable and keeps what
//! the shell carries for a folder. Only a folder that has to be taken apart is opened, and then its
//! destination has to exist before anything can be queued into it ([`Settled::create`]).

use super::{ConflictHandling, IntendedItem, PairKey, TransferMode, is_plain_dir, match_key};
use crate::domain::error::AppError;
use crate::domain::file_system::{NameEquivalence, TransferDest};
use crate::domain::job_ui::UnattendedPolicy;
use crate::infrastructure::local_filesystem::{acl, query};
use crate::infrastructure::{path_identity, win32_path};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// The result of [`settle`].
#[derive(Default)]
pub(super) struct Settled {
    /// The items to carry, in the order of submission.
    pub kept: Vec<IntendedItem>,
    /// The items left at the source because another one took the name.
    pub displaced: Vec<PathBuf>,
    /// Folders that could not be read, and children with a name the shell cannot address.
    pub unresolved: Vec<PathBuf>,
    /// The source folders taken apart (a move removes the ones that end up empty).
    pub opened: Vec<PathBuf>,
    /// The folders to create before queueing, parents first.
    pub create: Vec<NewFolder>,
    /// The submitted folders that were taken apart, for what follows the transfer (access rights,
    /// folder times). `overwrote` is false only for the one whose attributes the destination gets.
    pub merged: Vec<TransferDest>,
    /// Whether [`Settled::create_folders`] created one.
    pub created_any: bool,
}

/// A destination folder that has to exist before its children can be queued.
pub(super) struct NewFolder {
    pub dest: PathBuf,
    /// The source folders merged into it. It takes the attributes of the first.
    pub sources: Vec<PathBuf>,
    /// Whether it also takes the access rights of the first: a move within a volume keeps them.
    pub keeps_access: bool,
}

impl Settled {
    /// Creates the folders of [`Settled::create`]. The sources of one that cannot be created are
    /// reported and kept: with no children, nothing else would tell that they were not carried.
    pub(super) fn create_folders(&mut self) {
        for folder in std::mem::take(&mut self.create) {
            let Some(first) = folder.sources.first() else {
                continue;
            };
            let Err(e) = create_folder_like(first, &folder.dest, folder.keeps_access) else {
                self.created_any = true;
                continue;
            };
            if folder.dest.is_dir() {
                continue;
            }
            log::warn!(
                "cannot create the destination folder {:?}: {e}",
                folder.dest
            );
            self.opened.retain(|src| !folder.sources.contains(src));
            self.merged.retain(|m| m.dest != folder.dest);
            self.unresolved.extend(folder.sources);
        }
    }
}

/// Decides which items of one transfer are carried when several would land on the same name.
///
/// `dest` is the destination folder of the transfer. Nothing is written here. It fails only with
/// [`AppError::OperationCancelled`].
pub(super) fn settle(
    handling: ConflictHandling,
    mode: TransferMode,
    dest: &Path,
    items: Vec<IntendedItem>,
    cancel: Option<&AtomicBool>,
) -> Result<Settled, AppError> {
    let policy = match handling.unattended {
        Some(
            policy @ (UnattendedPolicy::Overwrite
            | UnattendedPolicy::Skip
            | UnattendedPolicy::KeepNewer),
        ) => policy,
        Some(UnattendedPolicy::KeepBoth) | None => {
            return Ok(Settled {
                kept: items,
                ..Settled::default()
            });
        }
    };
    let mut planner = Planner {
        policy,
        mode,
        cancel,
        scanned: HashSet::new(),
        to_open: HashSet::new(),
        result: Settled::default(),
    };
    // Folders to look into, deepest first out (an explicit stack, as in `expand_colliding_folders`).
    let mut levels = vec![Level {
        rule: name_rule(dest, None),
        items,
        top: true,
    }];
    while let Some(level) = levels.pop() {
        let mut below = planner.settle_level(level)?;
        below.reverse();
        levels.extend(below);
    }
    Ok(planner.result)
}

/// Creates a folder of [`Settled::create`] with the attributes of its source, as the shell does.
///
/// Not with `CreateDirectoryExW`: it also copies the case-sensitivity of the template (measured), so
/// the folder would not follow the rule the collisions were decided by.
fn create_folder_like(src: &Path, dest: &Path, keeps_access: bool) -> std::io::Result<()> {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_READONLY,
        FILE_ATTRIBUTE_SYSTEM, FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW,
    };
    std::fs::create_dir(dest)?;
    // While it is empty, so that nothing is placed under wider access rights. If they cannot be
    // carried, neither is the folder: its source would be removed with them.
    if keeps_access && acl::carry_access_rights(src, dest).is_err() {
        std::fs::remove_dir(dest)?;
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    let carried = FILE_ATTRIBUTE_HIDDEN
        | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED
        | FILE_ATTRIBUTE_READONLY
        | FILE_ATTRIBUTE_SYSTEM;
    let attributes = std::fs::symlink_metadata(src).map_or(0, |m| m.file_attributes()) & carried.0;
    if attributes != 0 {
        let wide = win32_path::file_api_wide(dest);
        // SAFETY: `wide` is NUL-terminated and outlives the call.
        let set = unsafe {
            SetFileAttributesW(
                windows::core::PCWSTR(wide.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(attributes),
            )
        };
        // Not worth failing for.
        if let Err(e) = set {
            log::debug!("cannot set the attributes of {dest:?}: {e}");
        }
    }
    Ok(())
}

/// The items that land in one folder.
struct Level {
    /// How that folder tells names apart.
    rule: NameEquivalence,
    items: Vec<IntendedItem>,
    /// Whether these are the submitted items themselves.
    top: bool,
}

struct Planner<'a> {
    policy: UnattendedPolicy,
    mode: TransferMode,
    cancel: Option<&'a AtomicBool>,
    /// Every folder [`Planner::scan`] has looked at, as `(source, destination)`. The same source can
    /// go to two places that tell names apart differently, when a folder and one above it are
    /// submitted together. Each folder is looked up itself, not through the ones above it: merging
    /// two folders changes the spelling of the destination below them.
    scanned: HashSet<(PathBuf, PathBuf)>,
    /// The folders that hold a collision, directly or further down, keyed in the same way.
    to_open: HashSet<(PathBuf, PathBuf)>,
    result: Settled,
}

impl Planner<'_> {
    fn check_cancel(&self) -> Result<(), AppError> {
        match self.cancel {
            Some(cancel) if cancel.load(Ordering::Relaxed) => Err(AppError::OperationCancelled),
            _ => Ok(()),
        }
    }

    /// Settles the items of one folder. Returns the folders to continue with.
    fn settle_level(&mut self, level: Level) -> Result<Vec<Level>, AppError> {
        self.check_cancel()?;
        let names: Vec<Vec<u16>> = level.items.iter().map(landing_name).collect();
        let mut items: Vec<Option<IntendedItem>> = level.items.into_iter().map(Some).collect();
        let mut below = Vec::new();
        for group in same_name_groups(level.rule, &names) {
            let mut members: Vec<IntendedItem> = group
                .into_iter()
                .filter_map(|at| items[at].take())
                .collect();
            // The same path submitted twice is one item.
            let mut seen = HashSet::new();
            members.retain(|item| seen.insert(item.src.clone()));

            let alone = members.len() == 1;
            let (folders, files) = self.split_by_kind(members);
            if let Some(first) = folders.first() {
                let needs_opening = folders.len() > 1 || self.holds_collision(first, level.rule)?;
                let blocked = first.pre_existed && !first.intended_dest.is_dir();
                if needs_opening && !blocked {
                    below.extend(self.open(folders, level.rule, level.top));
                } else {
                    // Alone, or a file is in the way and the shell has to report that.
                    self.carry_one(folders, level.top);
                }
            } else if !alone
                && self.policy == UnattendedPolicy::Skip
                && files.iter().any(|item| item.pre_existed)
            {
                // All of them collide with what is at the destination. `expand_colliding_folders`
                // drops them for that reason.
                self.result.kept.extend(files);
            } else {
                self.carry_one(files, level.top);
            }
        }
        Ok(below)
    }

    /// Of the items with one name, keeps either the folders or everything else (a link to a folder
    /// counts as the latter) and displaces the rest. What exists at the destination decides, since
    /// only the same kind can be merged or replaced; otherwise the first item does.
    fn split_by_kind(
        &mut self,
        members: Vec<IntendedItem>,
    ) -> (Vec<IntendedItem>, Vec<IntendedItem>) {
        let Some(first) = members.first() else {
            return (Vec::new(), Vec::new());
        };
        let wants_folder = if first.pre_existed {
            first.intended_dest.is_dir()
        } else {
            is_plain_dir(&first.src)
        };
        let (folders, files): (Vec<_>, Vec<_>) = members
            .into_iter()
            .partition(|item| is_plain_dir(&item.src));
        let keep_folders = files.is_empty() || (wants_folder && !folders.is_empty());
        let (folders, files, losers) = if keep_folders {
            (folders, Vec::new(), files)
        } else {
            (Vec::new(), files, folders)
        };
        self.displace(losers);
        (folders, files)
    }

    /// Carries one of the items with the same name and displaces the others.
    fn carry_one(&mut self, mut members: Vec<IntendedItem>, top: bool) {
        // An item that already is at the destination under that name cannot be moved out of the
        // way, so the others give way to it. A submitted item on its own goes to the shell as ever.
        let in_place = (!top || members.len() > 1)
            .then(|| members.iter().position(is_in_place))
            .flatten();
        let winner = in_place.unwrap_or_else(|| self.preferred(&members));
        if winner < members.len() {
            let item = members.remove(winner);
            // Below an opened folder there is nothing to do for it.
            if top || in_place.is_none() {
                self.result.kept.push(item);
            }
        }
        self.displace(members);
    }

    fn preferred(&self, members: &[IntendedItem]) -> usize {
        if self.policy != UnattendedPolicy::KeepNewer || members.len() < 2 {
            return 0;
        }
        let modified = |item: &IntendedItem| {
            std::fs::symlink_metadata(&item.src)
                .and_then(|m| m.modified())
                .ok()
        };
        let mut best = (0, modified(&members[0]));
        for (at, item) in members.iter().enumerate().skip(1) {
            let time = modified(item);
            // Only a strictly newer one, so that the first wins a tie.
            if time > best.1 {
                best = (at, time);
            }
        }
        best.0
    }

    fn displace(&mut self, losers: Vec<IntendedItem>) {
        for item in losers {
            log::info!(
                "not transferred because another item of the transfer has the same name: {:?}",
                item.src
            );
            self.result.displaced.push(item.src);
        }
    }

    /// Takes the folders apart that merge into one destination, so that their children are settled
    /// together.
    fn open(
        &mut self,
        folders: Vec<IntendedItem>,
        parent_rule: NameEquivalence,
        top: bool,
    ) -> Option<Level> {
        let dest = folders.first()?.intended_dest.clone();
        let pre_existed = folders[0].pre_existed;
        let within_volume =
            self.mode == TransferMode::Move && same_volume(&folders[0].src, &folders[0].dest_dir);
        let mut children = Vec::new();
        let mut sources = Vec::new();
        for folder in folders {
            match std::fs::read_dir(&folder.src) {
                Ok(entries) => {
                    sources.push(folder.src.clone());
                    for entry in entries {
                        match entry {
                            Ok(entry) => children.push(entry.path()),
                            Err(e) => {
                                log::warn!("cannot read a child of {:?}: {e}", folder.src);
                                if self.result.unresolved.last() != Some(&folder.src) {
                                    self.result.unresolved.push(folder.src.clone());
                                }
                            }
                        }
                    }
                    // The destination itself must not be removed as an emptied source.
                    if !is_in_place(&folder) {
                        self.result.opened.push(folder.src);
                    }
                }
                Err(e) => {
                    log::warn!("cannot enumerate for the merge: {:?} ({e})", folder.src);
                    self.result.unresolved.push(folder.src);
                }
            }
        }
        // "Skip" leaves a folder that was there before as it is.
        if top && !(pre_existed && self.policy == UnattendedPolicy::Skip) {
            let merged = sources.iter().enumerate().map(|(at, src)| TransferDest {
                src: src.clone(),
                dest: dest.clone(),
                overwrote: pre_existed || at > 0,
            });
            self.result.merged.extend(merged);
        }
        if !pre_existed && !sources.is_empty() {
            self.result.create.push(NewFolder {
                dest: dest.clone(),
                sources,
                keeps_access: within_volume,
            });
        }
        let mut items = Vec::new();
        for child in children {
            if win32_path::has_shell_unaddressable_component(&child) {
                self.result.unresolved.push(child);
                continue;
            }
            let Some(name) = child.file_name() else {
                continue;
            };
            let intended_dest = dest.join(name);
            items.push(IntendedItem {
                src_key: PairKey::of(&child),
                dest_key: match_key(&intended_dest),
                dest_dir: dest.clone(),
                pre_existed: intended_dest.exists(),
                src: child,
                intended_dest,
                copy_name: None,
            });
        }
        Some(Level {
            rule: name_rule(&dest, Some(parent_rule)),
            items,
            top: false,
        })
    }

    /// Whether the content of `folder` has names that collide at the destination.
    fn holds_collision(
        &mut self,
        folder: &IntendedItem,
        rule: NameEquivalence,
    ) -> Result<bool, AppError> {
        // A folder moved within its volume is only renamed, and what is in it is not touched.
        let only_renamed = self.mode == TransferMode::Move
            && !folder.pre_existed
            && same_volume(&folder.src, &folder.dest_dir);
        if only_renamed {
            return Ok(false);
        }
        // Opening a folder must not make its subtree be read again at every level.
        let pair = (folder.src.clone(), folder.intended_dest.clone());
        if !self.scanned.contains(&pair) {
            self.scan(&folder.src, &folder.intended_dest, rule)?;
        }
        Ok(self.to_open.contains(&pair))
    }

    /// Reads the whole tree under `root` and notes the folders that hold a collision.
    fn scan(
        &mut self,
        root: &Path,
        dest: &Path,
        parent_rule: NameEquivalence,
    ) -> Result<(), AppError> {
        // (source folder, its destination, whether that can exist, the rule above it)
        let mut stack = vec![(root.to_path_buf(), dest.to_path_buf(), true, parent_rule)];
        while let Some((dir, dest, may_exist, parent_rule)) = stack.pop() {
            self.check_cancel()?;
            self.scanned.insert((dir.clone(), dest.clone()));
            let exists = may_exist && dest.is_dir();
            let rule = if exists {
                name_rule(&dest, Some(parent_rule))
            } else {
                parent_rule
            };
            // A folder created in one that distinguishes case distinguishes it too.
            if !exists && rule == NameEquivalence::Exact {
                continue;
            }
            // A folder that cannot be read is left to the shell, which reports it.
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut names = Vec::new();
            for entry in entries.flatten() {
                let name = entry.file_name();
                if is_plain_dir_entry(&entry) {
                    stack.push((entry.path(), dest.join(&name), exists, rule));
                }
                names.push(path_identity::wide(Path::new(&name)));
            }
            if same_name_groups(rule, &names).iter().any(|g| g.len() > 1) {
                for above in pairs_above(&dir, &dest) {
                    let at_root = above.0 == root;
                    self.to_open.insert(above);
                    if at_root {
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}

/// `(source, destination)` of a folder and of the ones above it.
fn pairs_above<'a>(src: &'a Path, dest: &'a Path) -> impl Iterator<Item = (PathBuf, PathBuf)> + 'a {
    src.ancestors()
        .zip(dest.ancestors())
        .map(|(src, dest)| (src.to_path_buf(), dest.to_path_buf()))
}

/// The file name at the destination.
fn landing_name(item: &IntendedItem) -> Vec<u16> {
    let name = item.intended_dest.file_name().unwrap_or_default();
    path_identity::wide(Path::new(name))
}

/// How `dir` tells names apart. A folder that does not exist yet takes over the rule of the one it
/// is created in (`parent`, or the nearest one that exists).
fn name_rule(dir: &Path, parent: Option<NameEquivalence>) -> NameEquivalence {
    if let Some(parent) = parent
        && !dir.is_dir()
    {
        return parent;
    }
    let existing = dir.ancestors().find(|a| a.is_dir()).unwrap_or(dir);
    query::directory_name_equivalence(existing, &[])
}

/// Groups the indices of `names` that are one name under `rule`, in the order of first appearance.
///
/// It asks Windows about the raw UTF-16 ([`path_identity::order_wide`]) rather than
/// [`path_identity::same_name`], which goes through lowercasing and `str`: here a pair that is missed
/// is overwritten.
fn same_name_groups(rule: NameEquivalence, names: &[Vec<u16>]) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = if rule == NameEquivalence::Exact {
        let mut by_name: HashMap<&[u16], Vec<usize>> = HashMap::new();
        for (at, name) in names.iter().enumerate() {
            by_name.entry(name).or_default().push(at);
        }
        by_name.into_values().collect()
    } else {
        let mut sorted: Vec<usize> = (0..names.len()).collect();
        // Stable, so the indices within a group stay in order.
        sorted.sort_by(|&a, &b| path_identity::order_wide(&names[a], &names[b]));
        sorted
            .chunk_by(|&a, &b| path_identity::order_wide(&names[a], &names[b]).is_eq())
            .map(<[usize]>::to_vec)
            .collect()
    };
    groups.sort_unstable_by_key(|group| group[0]);
    groups
}

/// Whether both are on one volume, so that a move between them only renames.
fn same_volume(a: &Path, b: &Path) -> bool {
    let volume = acl::volume_identity_of(a);
    volume.is_some() && volume == acl::volume_identity_of(b)
}

/// Whether the item already is what its destination names, also when the two paths lead there by
/// different ways (a junction, `subst`). If the identity cannot be read, the same path counts as the
/// same item.
fn is_in_place(item: &IntendedItem) -> bool {
    if !item.pre_existed {
        return false;
    }
    let same_path = match_key(&item.src) == item.dest_key;
    let ids = (
        query::file_identity(&item.src),
        query::file_identity(&item.intended_dest),
    );
    let (Some(src), Some(dest)) = ids else {
        return same_path;
    };
    // A hard link elsewhere is the same file, but another item.
    src == dest
        && (same_path
            || (path_identity::order_wide(
                &path_identity::wide(Path::new(item.src.file_name().unwrap_or_default())),
                &landing_name(item),
            )
            .is_eq()
                && item
                    .src
                    .parent()
                    .and_then(query::file_identity)
                    .is_some_and(|dir| Some(dir) == query::file_identity(&item.dest_dir))))
}

/// [`is_plain_dir`] from what the enumeration already returned.
fn is_plain_dir_entry(entry: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    entry
        .metadata()
        .is_ok_and(|m| m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0)
}
