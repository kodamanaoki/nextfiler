use super::file_op;
use super::probe_progress::{Question, watched};
use crate::application::file_hash::{FileHashEntry, HashAlgorithm, HashTarget, hash_stream};
use crate::application::file_signature::SignatureVerifier;
use crate::application::folder_size::{FolderSizeEntry, FolderSizeTarget, FolderSizeTotals};
use crate::application::unique_name::{
    name_exists, resolve_duplicate_name, resolve_duplicate_names, resolve_series_duplicate_names,
    resolve_unique_name,
};
use crate::domain::FileSystem;
use crate::domain::archive_format::CompressOptions;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{
    ByteProgressScope, DeleteOutcome, EmptyDirRemoval, FileTimestamps, ProgressInfo, ResourceKey,
    TransferSource, TrashedItem, is_same_filesystem, resource_key_of,
};
use crate::domain::fs_boundary_path::{boundary_name, renamed_path};
use crate::domain::job_ui::{
    ConflictInfo, ConflictResolution, ConflictResolver, ConflictSide, JobUiDelegate,
    UnattendedPolicy,
};
use crate::domain::link::LinkIdentity;
use crate::domain::timestamp_tolerance::TimestampTolerance;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use super::{ItemOutcome, ItemOutcomeKind, TransferUndoInfo, cross_fs_copy_items};
use crate::domain::file_system::{NativeCopyOutcome, TransferDest};

/// A helper that, while a copy/move runs, aggregates "the top-level destinations that were actually
/// created" and decides whether the operation can be undone (`clean`) (#560). It takes the results
/// of both the native capture and the streaming path, and finally writes them out to
/// [`JobContext::transfer_undo`].
struct TransferUndoAccumulator {
    items: Vec<(PathBuf, PathBuf)>,
    /// The source FS of each entry, in the same order and count as [`items`](Self::items) (#2073).
    item_src_fs: Vec<super::SourceFs>,
    clean: bool,
    /// Whether this operation overwrote even one item (both the native capture and the streaming
    /// path). As in Explorer, the OS handles an overwrite and the old content is lost, so it is
    /// excluded from Undo; it is also used to suppress the partial Undo record on partial failure
    /// in #544 (#576).
    overwrote: bool,
    /// The sources of the items that landed on an existing item (#2521). `add_native` pushes from
    /// `TransferDest::overwrote`, and `add_streaming` from `ItemOutcomeKind::Landed` (a merge into
    /// an existing folder, or an [Overwrite] of a top-level file, #2532).
    overwritten: Vec<PathBuf>,
    /// Whether a move's source deletion failed and left the intermediate state "copied, but the
    /// source remains too" (#544 Phase 2). When true, the completed items are not a complete move
    /// (the source survives), so the partial Undo on failure (putting dest back to the source)
    /// would collide with the source that still exists. Used to suppress the reversible Move
    /// record.
    move_source_retained: bool,
    /// The access rights of the items whose access rights were adjusted, **before** the adjustment
    /// (#1583). Only a move fills it.
    acl_snapshots: Vec<crate::domain::acl::AclSnapshot>,
    /// The placement of each item that the expansion (`expand_descended`) brought back (#2033).
    /// Empty when there was no descent instruction.
    descended_placements:
        std::collections::HashMap<PathBuf, crate::domain::file_system::DescendedPlacement>,
    /// The landings of descendants that a cross-FS transfer noted (#2531). The key is the source of
    /// the top-level item. Only `Copied` / `Converted` go in (for `CopiedPartial` and the like, the
    /// destination tree does not correspond to the source, and those of a `Landed` are in
    /// `merged_arrivals`).
    descendant_items: std::collections::HashMap<PathBuf, Vec<super::DescendantLanding>>,
    /// `(source FS, source)` of the top-level items whose source remained after a move (#2543).
    /// Only `mark_sources_retained` pushes to it.
    retained_sources: Vec<(super::SourceFs, PathBuf)>,
    /// Whether there was a real change that does not appear in `items` (#2633). Set when an item
    /// that failed or was interrupted midway left what it created or wrote at the destination
    /// (`ItemOutcomeKind::Failed { wrote: true }`), or when a native transfer created or removed a
    /// folder itself ([`NativeCopyOutcome::changed_folders`], #3388).
    changed_any: bool,
    /// The source folders that the move's cleanup (#2029) actually removed (#2784).
    removed_sources: Vec<super::RemovedSource>,
    /// The intermediate destination folders that the move job confirmed or created with
    /// `ensure_dest_subdir` (#2784).
    ensured_dirs: std::collections::HashMap<Vec<String>, PathBuf>,
    /// The `(source FS, boundary path)` of the items that did not arrive (#3403). Handed to
    /// [`TransferUndoInfo::unarrived`].
    unarrived: Vec<super::UnarrivedItem>,
    /// The items that did not arrive and have no row ([`super::StoppedArrival::missing`], #3449).
    missing: Vec<(super::SourceFs, PathBuf)>,
    /// Handed to [`TransferUndoInfo::exact_sent_dirs`] (#3401).
    exact_sent_dirs: std::collections::HashSet<PathBuf>,
    /// Handed to [`TransferUndoInfo::arrived_names`] (#3401).
    arrived_names: std::collections::HashMap<PathBuf, Vec<String>>,
    /// Handed to [`TransferUndoInfo::partly_arrived`] (#3444).
    partly_arrived: Vec<super::PartialArrival>,
    /// Handed to [`TransferUndoInfo::merged_arrivals`] (#3446).
    merged_arrivals: Vec<super::MergedArrival>,
    /// Handed to [`TransferUndoInfo::renamed_below`] (#3451).
    renamed_below: std::collections::HashMap<PathBuf, Vec<super::DescendantLanding>>,
    /// Handed to [`TransferUndoInfo::gone_sources`] (#3461).
    gone_sources: Vec<super::GoneSource>,
}

/// Whether folders tell names apart by case, asked once per folder (#3386).
#[derive(Default)]
struct FolderRules {
    known: Vec<(
        Arc<dyn FileSystem>,
        std::collections::HashMap<PathBuf, bool>,
    )>,
}

impl FolderRules {
    /// One flag per component of `path`: whether the folder holding it tells names apart by case.
    /// Once `cancel` is set, no further folder is asked, and one not known yet counts as `false`.
    fn exact_components(
        &mut self,
        fs: &Arc<dyn FileSystem>,
        path: &Path,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Vec<bool> {
        let at = self
            .known
            .iter()
            .position(|(f, _)| {
                crate::domain::file_system::is_same_filesystem(f.as_ref(), fs.as_ref())
            })
            .unwrap_or_else(|| {
                self.known.push((fs.clone(), Default::default()));
                self.known.len() - 1
            });
        let known = &mut self.known[at].1;
        let mut dir = PathBuf::new();
        path.components()
            .map(|component| {
                let exact = match component {
                    std::path::Component::Normal(_) if !dir.as_os_str().is_empty() => {
                        *known.entry(dir.clone()).or_insert_with(|| {
                            !cancel.load(std::sync::atomic::Ordering::Relaxed)
                                && matches!(
                                    fs.name_equivalence_in(&dir, &[]),
                                    crate::domain::file_system::NameEquivalence::Exact
                                )
                        })
                    }
                    _ => false,
                };
                dir.push(component);
                exact
            })
            .collect()
    }
}

/// The real names of the folders from below `root` down to `dir`, each looked up once (`known`). A
/// folder that cannot be looked up keeps the name it has in `dir`.
fn real_names_below(
    fs: &dyn FileSystem,
    root: &Path,
    dir: &Path,
    known: &mut std::collections::HashMap<PathBuf, String>,
) -> Vec<String> {
    let depth = dir
        .components()
        .count()
        .saturating_sub(root.components().count());
    let mut names: Vec<String> = dir
        .ancestors()
        .take(depth)
        .filter_map(|at| {
            let spelled = at.file_name()?.to_string_lossy().into_owned();
            Some(
                known
                    .entry(at.to_path_buf())
                    .or_insert_with(|| fs.get_item(at).map_or(spelled, |item| item.name))
                    .clone(),
            )
        })
        .collect();
    names.reverse();
    names
}

/// `landed`, with the names of `top` and of everything below it as they are on the disk (#3429).
///
/// An existing item keeps its own spelling, but the shell reports that of the source where the user
/// chose to overwrite (measured), and a tag is looked up by the spelling that the list shows. Only the
/// local file system is asked: on a server it would be one round trip for each file.
fn real_landing(
    fs: &dyn FileSystem,
    top: &Path,
    landed: PathBuf,
    known: &mut std::collections::HashMap<PathBuf, String>,
) -> PathBuf {
    match top.parent() {
        Some(root) if fs.as_shell_actionable().is_some() && landed.starts_with(root) => root.join(
            real_names_below(fs, root, &landed, known)
                .iter()
                .collect::<PathBuf>(),
        ),
        _ => landed,
    }
}

/// Adds the folders above `path` that tell names apart by case to `exact`, each asked once (`asked`).
fn note_exact_above(
    fs: &Arc<dyn FileSystem>,
    path: &Path,
    asked: &mut std::collections::HashSet<PathBuf>,
    exact: &mut std::collections::HashSet<PathBuf>,
) {
    for dir in path.ancestors().skip(1) {
        // The folders above one that was asked were asked with it.
        if dir.as_os_str().is_empty() || !asked.insert(dir.to_path_buf()) {
            break;
        }
        if fs.name_equivalence_in(dir, &[]) == crate::domain::file_system::NameEquivalence::Exact {
            exact.insert(dir.to_path_buf());
        }
    }
}

impl TransferUndoAccumulator {
    fn new() -> Self {
        Self {
            items: Vec::new(),
            item_src_fs: Vec::new(),
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            changed_any: false,
            removed_sources: Vec::new(),
            ensured_dirs: Default::default(),
            unarrived: Vec::new(),
            missing: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        }
    }

    /// Takes in the rows that did not arrive (#3403), with the file system each belongs to, and the
    /// items without a row that [`add_streaming`](Self::add_streaming) noted (#3449).
    ///
    /// The rule of every folder on each row's path (whether it tells names apart by case) is asked
    /// here, once per folder, on the worker thread (#3386): a parent that differs only by case
    /// (`Box` and `box`) can tell two rows apart as well as the name itself can.
    fn note_unarrived(&mut self, rows: &super::UnfinishedRows) {
        let mut rules = FolderRules::default();
        // Also a canceled job records what did not arrive.
        let never = std::sync::atomic::AtomicBool::new(false);
        self.unarrived = rows
            .unarrived()
            .into_iter()
            .chain(std::mem::take(&mut self.missing))
            .map(|(fs, path)| super::UnarrivedItem {
                exact_components: rules.exact_components(&fs.0, &path, &never),
                fs,
                path,
            })
            .collect();
    }

    /// Takes in the probed sources that were certainly absent ([`gone_items`], #3461), with the items
    /// that hold them all the same ([`gone_after_transfer`]). After the results have their final names.
    fn note_gone_sources(
        &mut self,
        gone: Vec<super::UnarrivedItem>,
        dest_fs: &dyn FileSystem,
        ctx: &JobContext,
        asked_after_cancel: impl Fn(&std::path::Path) -> bool,
    ) {
        if gone.is_empty() {
            return;
        }
        let by_identity = |fs: &dyn FileSystem| {
            dest_fs
                .as_writable()
                .is_some_and(|w| super::records_descendants(fs, w))
        };
        let merged_index = super::MergedIndex::new(&self.merged_arrivals);
        let mut products = Vec::with_capacity(self.items.len() + self.partly_arrived.len());
        for ((src, dest), fs) in self.items.iter().zip(&self.item_src_fs) {
            let fs = fs.0.as_ref();
            let merged = merged_index.of(fs, src);
            let noted = merged
                .map(|m| &m.descendants)
                .or_else(|| self.descendant_items.get(src))
                .or_else(|| self.renamed_below.get(src));
            products.push(Product {
                fs,
                src,
                dest,
                noted: noted.map_or(&[], Vec::as_slice),
                all_noted: merged.is_some_and(|m| !m.whole) || by_identity(fs),
            });
        }
        products.extend(self.partly_arrived.iter().map(|partial| Product {
            fs: partial.fs.0.as_ref(),
            src: &partial.src,
            dest: &partial.dest,
            noted: &partial.descendants,
            all_noted: partial.merged || partial.paired,
        }));
        self.gone_sources = gone_after_transfer(
            gone,
            &products,
            dest_fs,
            ctx.cancellation_token,
            ctx.progress,
            asked_after_cancel,
        );
    }

    /// Takes in the intermediate folders under the destination that were confirmed or created
    /// (#2784).
    fn note_ensured_dirs(&mut self, dirs: std::collections::HashMap<Vec<String>, PathBuf>) {
        self.ensured_dirs = dirs;
    }

    /// Takes in how the items with the same name were settled before the transfer (#3404). An item left
    /// at the source makes the transfer incomplete. A folder taken apart amounts to a merge into an
    /// existing folder: its children cannot be put back by carrying the submitted items.
    fn note_settled(&mut self, settled: &super::same_name::Settled) {
        if !settled.left.is_empty() {
            self.clean = false;
        }
        if !settled.opened.is_empty() {
            self.clean = false;
            self.overwrote = true;
        }
    }

    /// Takes in the source folders that the move's cleanup actually removed (#2784).
    fn note_removed_sources(&mut self, removed: Vec<super::RemovedSource>) {
        self.removed_sources = removed;
    }

    /// Takes in the placement of each item that the expansion brought back (#2033). Empty when
    /// there was no descent instruction, in which case the record uses the placement at
    /// submission time as before.
    fn note_descended(
        &mut self,
        placements: std::collections::HashMap<
            PathBuf,
            crate::domain::file_system::DescendedPlacement,
        >,
    ) {
        self.descended_placements = placements;
    }

    /// Takes in the result of the access-rights adjustment (#1583).
    ///
    /// **Even for a failed adjustment, it accepts what was rewritten up to that point** — if the
    /// items that were already rewritten are not put in the history, Undo produces "the move was
    /// reverted but the permissions are still adjusted".
    fn add_acl_snapshots(&mut self, snapshots: Vec<crate::domain::acl::AclSnapshot>) {
        self.acl_snapshots.extend(snapshots);
    }

    /// Records the top-level items whose source remained (#2531 / #2543): items that were
    /// converted and written out, and items that the source deletion did not remove.
    ///
    /// Because the source of a completed item remains, the partial Undo on failure is not recorded
    /// as a reversible Move (it stops safely instead of leaving the intermediate state, #544
    /// Phase 2). **The job-wide flag (`move_source_retained`) is derived from here** — setting
    /// them separately would create a route where only one of them is set.
    ///
    /// The key is the pair of the source FS and the boundary path (to tell apart the same path on
    /// different connection targets). `src_fs` is the source FS of `srcs`.
    fn mark_sources_retained(&mut self, src_fs: &Arc<dyn FileSystem>, srcs: &[PathBuf]) {
        self.retained_sources.extend(
            srcs.iter()
                .map(|p| (super::SourceFs(src_fs.clone()), p.clone())),
        );
        if !srcs.is_empty() {
            self.move_source_retained = true;
        }
    }

    /// An operation spanning several source FSs is treated as irreversible because it is not
    /// "completed within a single FS".
    ///
    /// **What is counted is the number of distinct FSs, not the number of groups** (#1645). A
    /// hierarchy-preserving copy splits groups by `(source FS, relative hierarchy)`, so even with
    /// one source there can be several groups. If groups were counted, a transfer that completes
    /// within a single FS would drop out of Undo merely by having a relative hierarchy.
    fn note_src_fs_count(&mut self, count: usize) {
        if count != 1 {
            self.clean = false;
        }
    }

    /// Takes in the result of the native capture (the real destination and whether anything was
    /// overwritten). An item that was overwritten loses its old content on the inverse operation,
    /// so it is treated as irreversible (clean=false) (#576).
    ///
    /// **An entry whose left side is not the submitted source itself** is a child that the
    /// unattended mode carried after descending into a colliding folder
    /// (`expand_colliding_folders`, #1448), which amounts to a merge into an existing folder. As
    /// with a merge with confirmation (`TransferDest::overwrote`), it is treated as irreversible
    /// and as an overwrite (#2528). Looking at the counts alone, when exactly one child descended
    /// and it was offset by a skip, the record passes as clean; the record's item then becomes the
    /// child, its placement cannot be looked up, and Redo falls directly under the destination and
    /// the move's Undo directly under the source.
    /// It is not pushed to `overwritten` (the per-item landings) — the Redo / Undo split takes the
    /// descended child out of the expansion. The real names of the folders it arrived in, below
    /// the job's destination `dest` on `dest_fs`, are noted for tag following (#3401).
    fn add_native(
        &mut self,
        src_fs: &Arc<dyn FileSystem>,
        (dest_fs, dest): (&Arc<dyn FileSystem>, &Path),
        paths: &[PathBuf],
        dests: Vec<TransferDest>,
    ) {
        if dests.len() != paths.len() {
            self.clean = false;
        }
        // Compare both sides after passing them through the same normalization (the local FS returns
        // `item.src` already normalized). If a difference in spelling broke the match, even a
        // transfer that did not descend would silently drop out of Undo. A set is used so that a
        // 10,000-item transfer does not turn into a comparison quadratic in the item count.
        let normalize = crate::domain::virtual_path::normalize_path_buf;
        let submitted: std::collections::HashSet<PathBuf> =
            paths.iter().map(|p| normalize(p)).collect();
        let mut names = std::collections::HashMap::new();
        for d in &dests {
            if !submitted.contains(&normalize(&d.src)) {
                self.clean = false;
                self.overwrote = true;
                if let (Some(from), Some(to)) = (d.src.parent(), d.dest.parent())
                    && !self.arrived_names.contains_key(from)
                {
                    let arrived = real_names_below(dest_fs.as_ref(), dest, to, &mut names);
                    self.arrived_names.insert(from.to_path_buf(), arrived);
                }
            }
        }
        for d in dests {
            let mut landed = d.dest;
            if d.overwrote {
                self.clean = false;
                self.overwrote = true;
                self.overwritten.push(d.src.clone());
                let top = landed.clone();
                landed = real_landing(dest_fs.as_ref(), &top, landed, &mut names);
            }
            self.items.push((d.src, landed));
            self.item_src_fs.push(super::SourceFs(src_fs.clone()));
        }
    }

    /// Notes what the shell carried into folders that were there before
    /// (`NativeCopyOutcome::merged_arrivals`) in the same form as the descendants of a streaming
    /// transfer (#3429).
    ///
    /// `is_move`: the folders of the source can be gone, so they are not asked. Those that tell names
    /// apart by case are in `NativeCopyOutcome::exact_opened` then (#3446).
    fn add_merged_arrivals(
        &mut self,
        src_fs: &Arc<dyn FileSystem>,
        dest_fs: &Arc<dyn FileSystem>,
        merged: Vec<crate::domain::file_system::MergedArrivals>,
        is_move: bool,
    ) {
        let mut asked = std::collections::HashSet::new();
        let mut names = std::collections::HashMap::new();
        for item in merged {
            let depth = item.src.components().count();
            let mut landings = Vec::with_capacity(item.below.len());
            for crate::domain::file_system::ArrivedBelow { src, dest, whole } in item.below {
                if !is_move {
                    note_exact_above(src_fs, &src, &mut asked, &mut self.exact_sent_dirs);
                }
                let below = src.components().count() - depth;
                let dest = match dest.ancestors().nth(below).map(Path::to_path_buf) {
                    Some(at) => real_landing(dest_fs.as_ref(), &at, dest, &mut names),
                    None => dest,
                };
                // The names at the destination from that of the top-level item down to the parent.
                let mut rel_dir: Vec<String> = dest
                    .components()
                    .rev()
                    .skip(1)
                    .take(below)
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect();
                rel_dir.reverse();
                landings.push(super::DescendantLanding {
                    src,
                    dest,
                    rel_dir,
                    whole,
                });
            }
            self.merged_arrivals.push(super::MergedArrival {
                fs: super::SourceFs(src_fs.clone()),
                src: item.src,
                whole: item.whole,
                descendants: landings,
            });
        }
    }

    /// Takes in the result of the streaming copy (`ItemOutcome`). Anything other than a complete
    /// copy is irreversible.
    ///
    /// **An item that landed on an existing item** (`Landed`, #2532) is put in the results just
    /// like `TransferDest::overwrote` in `add_native`, treated as irreversible and as an
    /// overwrite, and pushed to the per-item `overwritten`. If it were not put in, the move's
    /// Undo / Redo split (`split_move`) would treat this item as "done" and move it to the record
    /// on the other side, and the next cancellation would carry the user's existing folder along
    /// with its contents.
    ///
    /// The case rule of the folders that held the descendants is asked here (#3401): a move has not
    /// deleted its sources yet.
    ///
    /// **Where the list of a complete item goes** (#3451): the full pairs to `descendant_items`
    /// when [`records_descendants`](super::records_descendants) says the source or the destination
    /// is ID-based, and otherwise (only the children that landed under another name) to
    /// `renamed_below`. A destination that is not writable counts as not recording — the copy
    /// could not have run into it anyway.
    fn add_streaming(
        &mut self,
        src_fs: &Arc<dyn FileSystem>,
        dest_fs: &Arc<dyn FileSystem>,
        outcomes: &[ItemOutcome],
    ) {
        let records = dest_fs
            .as_writable()
            .is_some_and(|w| super::records_descendants(src_fs.as_ref(), w));
        self.add_streaming_as(src_fs, records, outcomes);
    }

    /// [`add_streaming`](Self::add_streaming) with the decision of `records_descendants` given.
    fn add_streaming_as(
        &mut self,
        src_fs: &Arc<dyn FileSystem>,
        records: bool,
        outcomes: &[ItemOutcome],
    ) {
        let mut asked = std::collections::HashSet::new();
        for o in outcomes {
            if let ItemOutcomeKind::Landed { .. } = o.kind {
                self.clean = false;
                self.overwrote = true;
                self.overwritten.push(o.src.clone());
            }
            match &o.kind {
                // An item that was converted and written out (#1874) is also **recorded as a
                // complete transfer**. Everything that had to be carried was created at the
                // destination, and canceling the Copy (i.e. deleting the `.docx` that was created)
                // loses nothing. Not deleting the source on a Move is handled by another axis
                // (`retained_sources`) — dropping `clean` here would take even a copy that can be
                // canceled safely out of Undo (PR#1884 review P2).
                ItemOutcomeKind::Copied { dest }
                | ItemOutcomeKind::Converted { dest }
                | ItemOutcomeKind::Landed { dest } => {
                    self.items.push((o.src.clone(), dest.clone()));
                    self.item_src_fs.push(super::SourceFs(src_fs.clone()));
                    for child in &o.descendants {
                        note_exact_above(src_fs, &child.src, &mut asked, &mut self.exact_sent_dirs);
                    }
                    if matches!(o.kind, ItemOutcomeKind::Landed { .. }) {
                        self.merged_arrivals.push(super::MergedArrival {
                            fs: super::SourceFs(src_fs.clone()),
                            src: o.src.clone(),
                            whole: false,
                            descendants: o.descendants.clone(),
                        });
                    } else if !o.descendants.is_empty() {
                        let into = if records {
                            &mut self.descendant_items
                        } else {
                            &mut self.renamed_below
                        };
                        into.insert(o.src.clone(), o.descendants.clone());
                    }
                }
                // Not in `items`, so that it stays out of every record that can be undone, but the tags
                // of what arrived follow (#3444).
                ItemOutcomeKind::CopiedPartial {
                    dest,
                    merged,
                    paired,
                } => {
                    self.clean = false;
                    for child in &o.descendants {
                        note_exact_above(src_fs, &child.src, &mut asked, &mut self.exact_sent_dirs);
                    }
                    self.partly_arrived.push(super::PartialArrival {
                        fs: super::SourceFs(src_fs.clone()),
                        src: o.src.clone(),
                        dest: dest.clone(),
                        merged: *merged,
                        paired: *paired,
                        descendants: o.descendants.clone(),
                    });
                }
                ItemOutcomeKind::Skipped => {
                    self.clean = false;
                }
                // An item that failed after being carried partway (#2633) is not put in a record that
                // can be canceled — a copy has no landing in its results for what it left at the
                // destination (what cannot be pointed at cannot be deleted), and for a move the
                // source remains, so reverting would collide. However, what was left at the
                // destination is a real change, so only the flag is set, making the Redo series be
                // discarded. The tags of what had arrived follow (#3449).
                ItemOutcomeKind::Failed { wrote, arrived } => {
                    self.clean = false;
                    self.changed_any |= wrote;
                    if let Some(arrived) = arrived {
                        for child in &o.descendants {
                            note_exact_above(
                                src_fs,
                                &child.src,
                                &mut asked,
                                &mut self.exact_sent_dirs,
                            );
                        }
                        self.missing.extend(
                            arrived
                                .missing
                                .iter()
                                .map(|src| (super::SourceFs(src_fs.clone()), src.clone())),
                        );
                        self.partly_arrived.push(super::PartialArrival {
                            fs: super::SourceFs(src_fs.clone()),
                            src: o.src.clone(),
                            dest: arrived.dest.clone(),
                            merged: arrived.merged,
                            paired: arrived.paired,
                            descendants: o.descendants.clone(),
                        });
                    }
                }
            }
        }
    }

    /// Gives the items `outcomes` that landed on an existing one, and what is below them, their names on
    /// the disk ([`real_landing`], #3429). After [`add_streaming`](Self::add_streaming).
    fn name_streamed_landings(&mut self, dest_fs: &Arc<dyn FileSystem>, outcomes: &[ItemOutcome]) {
        let mut names = std::collections::HashMap::new();
        // By source, so that the results are not searched once per item.
        let mut tops = std::collections::HashMap::<&Path, Vec<&Path>>::new();
        for o in outcomes {
            if let ItemOutcomeKind::Landed { dest: top } = &o.kind {
                tops.entry(&o.src).or_default().push(top);
            }
        }
        let mut name = |top: &Path, landed: &mut PathBuf| {
            *landed = real_landing(dest_fs.as_ref(), top, std::mem::take(landed), &mut names);
        };
        let of = |src: &Path| tops.get(src).map_or(&[][..], Vec::as_slice);
        for (src, landed) in &mut self.items {
            if let Some(top) = of(src).iter().find(|top| landed == *top) {
                name(top, landed);
            }
        }
        for merged in &mut self.merged_arrivals {
            let tops = of(&merged.src);
            for child in &mut merged.descendants {
                if let Some(top) = tops.iter().find(|top| child.dest.starts_with(top)) {
                    name(top, &mut child.dest);
                }
            }
        }
    }

    /// The same for the folders that arrived in part into an existing one
    /// ([`TransferUndoInfo::partly_arrived`], #3444). Called once, at the end of the job.
    fn name_partial_landings(&mut self, dest_fs: &dyn FileSystem) {
        let mut names = std::collections::HashMap::new();
        for partial in self.partly_arrived.iter_mut().filter(|p| p.merged) {
            let top = partial.dest.clone();
            let mut name = |landed: &mut PathBuf| {
                *landed = real_landing(dest_fs, &top, std::mem::take(landed), &mut names);
            };
            name(&mut partial.dest);
            for child in &mut partial.descendants {
                name(&mut child.dest);
            }
        }
    }

    /// Reflects whether an overwrite occurred and writes the result out to `ctx`.
    fn finish(mut self, conflict: &ConflictResolver, ctx: &JobContext) {
        // Overwrites on the streaming route (cloud and the like) are recorded by the
        // ConflictResolver. An operation in which an overwrite occurred is not a complete copy
        // (clean=false) and is excluded from Undo (overwrote=true, #576).
        if conflict.overwrote() {
            self.clean = false;
            self.overwrote = true;
        }
        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: self.items,
            clean: self.clean,
            overwrote: self.overwrote,
            overwritten: self.overwritten,
            move_source_retained: self.move_source_retained,
            changed_any: self.changed_any,
            deleted_paths: Vec::new(),
            acl_snapshots: self.acl_snapshots,
            descended_placements: self.descended_placements,
            descendant_items: self.descendant_items,
            retained_sources: self.retained_sources,
            item_src_fs: self.item_src_fs,
            deleted_src_fs: Vec::new(),
            removed_sources: self.removed_sources,
            ensured_dirs: self.ensured_dirs,
            unarrived: self.unarrived,
            exact_sent_dirs: self.exact_sent_dirs,
            arrived_names: self.arrived_names,
            partly_arrived: self.partly_arrived,
            merged_arrivals: self.merged_arrivals,
            renamed_below: self.renamed_below,
            gone_sources: self.gone_sources,
        });
    }
}

/// The items whose **source a Move may delete** (#1516 / #1874).
///
/// Only a complete copy (`Copied`) qualifies. The others each have a different reason, but the
/// answer is the same: "do not delete":
///
/// - `CopiedPartial`: skips remain among the descendants. Deleting would lose the uncopied items
/// - `Converted`: the written-out `.docx` is **not the same thing** as the Drive native document.
///   Deleting it would make the comments, the revision history and the co-editing state
///   unrecoverable (Drive deletion does not go through the Recycle Bin)
/// - `Skipped`: there is nothing at the destination to begin with
/// - `Failed`: the children that could not be carried remain at the source. What was carried
///   before the failure may remain at the destination (`wrote`, #2633), but deleting the source
///   would lose the rest
///
/// **This is extracted into a function because the mapping could not be observed without
/// assembling a whole job.** A mistake that tips toward the "may delete" side when a kind is added
/// leads straight to data loss in a real account, yet while it is buried inside `MoveJob` a
/// mutation slips through (a hole that sat next to PR#1884 review P1). The same question on the
/// external D&D side (`deletable_move_sources`) is also an independent function.
fn sources_safe_to_delete(outcomes: Vec<ItemOutcome>) -> Vec<PathBuf> {
    outcomes
        .into_iter()
        .filter_map(|o| match o.kind {
            // An item that landed on an existing item (#2532) also carried everything down to the
            // descendants. That the side it arrived at is the user's existing item is a matter of
            // the Undo record and has nothing to do with whether the source may be deleted.
            ItemOutcomeKind::Copied { .. } | ItemOutcomeKind::Landed { .. } => Some(o.src),
            ItemOutcomeKind::Converted { .. }
            | ItemOutcomeKind::CopiedPartial { .. }
            | ItemOutcomeKind::Skipped
            | ItemOutcomeKind::Failed { .. } => None,
        })
        .collect()
}

/// Of the items whose source remains after a Move, those **known to remain before any deletion is
/// attempted** (#2543).
///
/// The counterpart of [`sources_safe_to_delete`]. Only an item that was converted and written out
/// (`Converted`) qualifies. An item whose source deletion was attempted but which was not removed
/// cannot be known until the deletion result is seen, so it does not belong here.
///
/// The `match` is exhaustive for the same reason as in the counterpart function — when a kind that
/// leaves the source is added, the compiler stops the mutation that leaks out of here (if it
/// leaked, the tags of that top-level item would be stripped).
fn sources_kept_by_conversion(outcomes: &[ItemOutcome]) -> Vec<PathBuf> {
    outcomes
        .iter()
        .filter_map(|o| match o.kind {
            ItemOutcomeKind::Converted { .. } => Some(o.src.clone()),
            ItemOutcomeKind::Copied { .. }
            | ItemOutcomeKind::Landed { .. }
            | ItemOutcomeKind::CopiedPartial { .. }
            | ItemOutcomeKind::Skipped
            | ItemOutcomeKind::Failed { .. } => None,
        })
        .collect()
}

/// In the move verification (#2621), narrows down the sources that may be deleted **by the result
/// of the comparison**. The return value is `(delete, keep)`.
///
/// The comparison is per file, but the source deletion is per top-level item (what is passed to
/// `delete_items_partial` is the submitted items), so **a top-level item to which even one
/// problem row belongs is kept as a whole** — if one child of a folder does not match, the folder
/// is kept along with the siblings that did match. What ties a row to its top-level item is
/// [`UnfinishedItem::top_src`] (some FSs cannot be tied by path containment; see the doc of that
/// field).
///
/// It is used not only for comparison rows but also to narrow down by the rows that were not
/// carried (any [`UnfinishedItem`]) (a verified move across volumes,
/// `MoveJob::move_by_verified_native_copy`).
///
/// If `verified` is false (the comparison did not finish = canceled), everything is kept. Deleting
/// the source of an item that was not compared can leave only a broken destination.
///
/// [`UnfinishedItem`]: crate::domain::file_system::UnfinishedItem
/// [`UnfinishedItem::top_src`]: crate::domain::file_system::UnfinishedItem::top_src
fn sources_cleared_by_verify(
    copied: Vec<PathBuf>,
    issues: &[crate::domain::file_system::UnfinishedItem],
    verified: bool,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    if !verified {
        return (Vec::new(), copied);
    }
    // Compare both sides after passing them through the same normalization (the rows of a shell
    // transfer may come back with an already normalized spelling; same reason as in
    // `add_native`).
    let normalize = crate::domain::virtual_path::normalize_path_buf;
    let flagged: std::collections::HashSet<PathBuf> =
        issues.iter().map(|i| normalize(&i.top_src)).collect();
    copied
        .into_iter()
        .partition(|p| !flagged.contains(&normalize(p)))
}

/// An entry for calling [`sources_cleared_by_verify`] from tests (because it is not visible from
/// outside the module).
#[cfg(test)]
pub(super) fn sources_cleared_by_verify_for_test(
    copied: Vec<PathBuf>,
    issues: &[crate::domain::file_system::UnfinishedItem],
    verified: bool,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    sources_cleared_by_verify(copied, issues, verified)
}

/// An entry for calling [`sources_kept_by_conversion`] from tests (because it is not visible from
/// outside the module).
#[cfg(test)]
pub(super) fn sources_kept_by_conversion_for_test(outcomes: &[ItemOutcome]) -> Vec<PathBuf> {
    sources_kept_by_conversion(outcomes)
}

/// An entry for calling [`sources_safe_to_delete`] from tests (because it is not visible from
/// outside the module).
#[cfg(test)]
pub(super) fn sources_safe_to_delete_for_test(outcomes: Vec<ItemOutcome>) -> Vec<PathBuf> {
    sources_safe_to_delete(outcomes)
}

/// An entry for reading the result of `add_streaming` (the recorded `(source, destination)` and
/// `clean`) from tests.
///
/// [`TransferUndoAccumulator`] is the internal state of a job, and it can be observed from outside
/// only after it has been written out to `JobContext`. **Which `ItemOutcomeKind` goes into the
/// Undo record** is a rule tied directly to the outcome (in PR#1884 review P2, a converted copy
/// was silently dropped), so this mapping alone can be pinned without assembling a whole job.
#[cfg(test)]
pub(super) fn undo_accumulation_for_test(
    src_fs: &Arc<dyn FileSystem>,
    outcomes: &[ItemOutcome],
) -> (Vec<(PathBuf, PathBuf)>, bool) {
    let mut acc = TransferUndoAccumulator::new();
    acc.add_streaming_as(src_fs, true, outcomes);
    (acc.items, acc.clean)
}

/// Returns only what `add_streaming` copied into `descendant_items` (#2531).
#[cfg(test)]
pub(super) fn descendant_items_for_test(
    src_fs: &Arc<dyn FileSystem>,
    outcomes: &[ItemOutcome],
) -> std::collections::HashMap<PathBuf, Vec<super::DescendantLanding>> {
    let mut acc = TransferUndoAccumulator::new();
    acc.add_streaming_as(src_fs, true, outcomes);
    acc.descendant_items
}

/// An entry for reading from tests the result of calling `mark_sources_retained` after
/// `add_streaming` (`retained_sources` and the job-wide `move_source_retained`) (#2543).
#[cfg(test)]
pub(super) fn retained_after_marking_for_test(
    src_fs: &Arc<dyn FileSystem>,
    outcomes: &[ItemOutcome],
    retained: &[PathBuf],
) -> (Vec<(super::SourceFs, PathBuf)>, bool) {
    let mut acc = TransferUndoAccumulator::new();
    acc.add_streaming_as(src_fs, true, outcomes);
    acc.mark_sources_retained(src_fs, retained);
    (acc.retained_sources, acc.move_source_retained)
}

/// Delegates the post-transfer access-rights adjustment to the destination FS (#1583). Copy and
/// move go through this same single function.
///
/// **It does not check the kind of FS** — an FS that has no access rights (cloud / connection)
/// relies on the default implementation of [`WritableFileSystem::adjust_transfer_acl`] (which does
/// nothing), and adding a check such as `is_local` here would split the decision between two
/// places, the FS side and the job side. An FS that cannot be written to does not come down this
/// route in the first place, but if it does, it is tipped toward the side where nothing happens.
///
/// [`WritableFileSystem::adjust_transfer_acl`]:
///     crate::domain::file_system::WritableFileSystem::adjust_transfer_acl
///
/// `merged` is [`NativeCopyOutcome::merged_folders`]: a folder made for it is adjusted like any other
/// destination.
fn adjust_transfer_acl(
    dest_fs: &dyn FileSystem,
    dests: &[TransferDest],
    merged: &[TransferDest],
    action: &crate::domain::acl::AclAction,
) -> (
    Vec<crate::domain::acl::AclSnapshot>,
    Result<(), crate::domain::error::AppError>,
) {
    if action.is_noop() {
        return (Vec::new(), Ok(()));
    }
    let dests: Vec<TransferDest> = merged.iter().chain(dests).cloned().collect();
    dest_fs
        .as_writable()
        .map(|w| w.adjust_transfer_acl(&dests, action))
        .unwrap_or_else(|| (Vec::new(), Ok(())))
}

/// Resolves `move_acl = "preserve"` into the source DACLs captured **before** a native move
/// (#2970). Any other action is returned as is.
///
/// **It has to run before the transfer** for the same reason as [`capture_native_dir_times`]: the
/// shell's own move across volumes has deleted the source by the time it returns. The verified move
/// still has its source when it adjusts, but it goes through the same capture so that the two move
/// routes write the same material. The sources are read through their own FS; an FS without access
/// rights captures nothing, and an empty [`Carry`](crate::domain::acl::AclAction::Carry) is a no-op.
/// A source that could not be read is not an error here: it rides in the `Carry` and is reported by
/// the adjustment.
///
/// `copies` is `true` on the verified-move route: `move_rewrites_data` sends the whole group down
/// the copy-then-delete route when even one item is on another volume, so same-volume items are
/// copied too and must be captured. The shell-move arm passes `false`.
fn capture_move_acl(
    src_fs: &dyn FileSystem,
    paths: &[PathBuf],
    dest: &std::path::Path,
    copies: bool,
    action: &crate::domain::acl::AclAction,
) -> crate::domain::acl::AclAction {
    use crate::domain::acl::AclAction;
    if *action != AclAction::PreserveAcrossVolumes {
        return action.clone();
    }
    let carry = src_fs
        .as_writable()
        .map(|w| w.capture_transfer_acl(paths, dest, copies))
        .unwrap_or_default();
    AclAction::Carry(carry)
}

/// Captures the modification times of the folders of the source tree **before** a native transfer
/// (#1486).
///
/// The return value is in the same order as `paths`. When nothing is captured (the feature is off
/// / the destination does not accept it / children cannot be pointed at with a relative segment
/// list), it returns an empty `Vec`, and [`restore_native_dir_times`] does nothing.
///
/// **It is captured before the transfer because of moves.** A transfer left to the shell cannot be
/// peeked at midway, and by the time the move has finished the source is gone. Copy is aligned to
/// the same shape — even if the source is rewritten during the transfer, the value the user was
/// looking at goes onto the destination as it was.
fn capture_native_dir_times(
    enabled: bool,
    src_fs: &dyn FileSystem,
    dest_fs: &dyn FileSystem,
    paths: &[PathBuf],
    cancellation_token: &AtomicBool,
) -> Vec<Vec<super::transfer_timestamps::SourceDirTime>> {
    if !enabled
        || !super::transfer_timestamps::dest_accepts_timestamps(dest_fs)
        || !super::transfer_timestamps::dest_addressable_by_path(dest_fs)
    {
        return Vec::new();
    }
    paths
        .iter()
        .map(|p| {
            super::transfer_timestamps::collect_source_dir_times(
                src_fs,
                p,
                Some(cancellation_token),
            )
        })
        .collect()
}

/// Writes the modification times captured by [`capture_native_dir_times`] back to the real
/// destinations that could be captured (#1486).
///
/// The correspondence is looked up by `TransferDest::src` (the very element of the input
/// `paths`). **The number of captures can be smaller than `paths`** (items that could not be
/// transferred, FSs that do not support capture), so it looks up from the `dests` side and does
/// nothing for items that are absent. The index is built only once up front — scanning `paths`
/// linearly for each item would turn a transfer with thousands of selected items into path
/// comparisons quadratic in the item count.
///
/// `merged` is [`NativeCopyOutcome::merged_folders`]. Where several were merged into one folder, the
/// first one decides its time. What one of them would have put there can have lost its name to
/// another item, so only what is a folder at the destination is written to.
fn restore_native_dir_times(
    dest_fs: &dyn FileSystem,
    paths: &[PathBuf],
    captured: &[Vec<super::transfer_timestamps::SourceDirTime>],
    dests: &[TransferDest],
    merged: &[TransferDest],
) {
    if captured.is_empty() {
        return;
    }
    let index: std::collections::HashMap<&PathBuf, usize> =
        paths.iter().enumerate().map(|(i, p)| (p, i)).collect();
    for d in dests {
        let Some(times) = index.get(&d.src).and_then(|i| captured.get(*i)) else {
            continue;
        };
        let pairs = super::transfer_timestamps::resolve_dest_paths(&d.dest, times);
        super::transfer_timestamps::apply_modified(dest_fs, &pairs);
    }
    for m in merged.iter().rev() {
        let Some(times) = index.get(&m.src).and_then(|i| captured.get(*i)) else {
            continue;
        };
        let mut pairs = super::transfer_timestamps::resolve_dest_paths(&m.dest, times);
        pairs.retain(|(path, _)| {
            dest_fs
                .get_item(path)
                .is_ok_and(|item| item.is_dir() && !item.is_reparse_point())
        });
        super::transfer_timestamps::apply_modified(dest_fs, &pairs);
    }
}

/// Writes the source's modification times back to the folders that the destination FS **reproduced
/// on its own** (#1854).
///
/// The second function with the same purpose, paired with [`restore_native_dir_times`]. They are
/// separate because **the place that knows the real destination differs**, while the write-back
/// convention (deepest first, best effort) shares the single
/// [`transfer_timestamps::apply_modified`].
///
/// - The pre-scan side targets only destinations where children can be pointed at with a relative
///   segment list (an FS where a synthetic path becomes a valid address). The setting is looked at
///   by [`capture_native_dir_times`], and if it is off, empty is returned.
/// - This side is for destinations (Google Drive, #1844) that do not accept a folder in a
///   server-side transfer and reproduce the hierarchy by **creating a container plus copying the
///   descendants**. The FS itself created the container, so it can hold the real id.
///
/// **`enabled` is received explicitly** because the capture is done unconditionally on the FS
/// side — it is a value that can be taken without adding even one round trip, so the setting is
/// not passed to the FS, and whether `reproduced` is empty is not a gate.
///
/// [`transfer_timestamps::apply_modified`]: super::transfer_timestamps::apply_modified
fn restore_reproduced_dir_times(
    enabled: bool,
    dest_fs: &dyn FileSystem,
    reproduced: &[(PathBuf, std::time::SystemTime)],
) {
    if !enabled {
        return;
    }
    super::transfer_timestamps::apply_modified(dest_fs, reproduced);
}

/// Writes the modification times back to the folders that were merged before the transfer (#3404).
/// After everything was placed in them, because a write advances the time.
fn restore_merged_dir_times(
    enabled: bool,
    dest_fs: &dyn FileSystem,
    settled: &super::same_name::Settled,
    dirs: &std::collections::HashMap<Vec<String>, PathBuf>,
) {
    if !enabled {
        return;
    }
    let pairs: Vec<(PathBuf, std::time::SystemTime)> = settled
        .dir_times
        .iter()
        .filter_map(|(rel_dir, modified)| Some((dirs.get(rel_dir)?.clone(), *modified)))
        .collect();
    super::transfer_timestamps::apply_modified(dest_fs, &pairs);
}

/// Fails if a folder that was merged before the transfer is not at the destination (#3404).
/// [`ensure_dest_subdir`] takes a failure to create it for "already exists", and an empty folder has no
/// item that would fail afterwards, so a move would remove the source.
fn confirm_merged_dirs(
    dest_fs: &dyn FileSystem,
    settled: &super::same_name::Settled,
    dirs: &std::collections::HashMap<Vec<String>, PathBuf>,
) -> Result<(), AppError> {
    for dir in settled.merged_dirs.iter().filter_map(|d| dirs.get(d)) {
        if !dest_fs.get_item(dir)?.is_dir() {
            return Err(AppError::AlreadyExists(dir.display().to_string()));
        }
    }
    Ok(())
}

/// A group of [`group_transfer_items`]: the `(path, display name, destination name)` entries that
/// share the same source FS and the same relative hierarchy at the destination.
pub(super) struct TransferGroup {
    /// The source FS of this group.
    pub(super) fs: Arc<dyn FileSystem>,
    /// The segment list of the subfolder cut under the destination directory (#1645). Empty =
    /// directly under the destination.
    pub(super) rel_dir: Vec<String>,
    /// The `(path, display name, destination name)` tuples. The display name is for the progress
    /// dialog (#467); the destination name is the name that a flatten copy / flatten move folded
    /// (#1479; `None` = keep the source's name).
    pub(super) items: Vec<(PathBuf, String, Option<String>)>,
    /// Whether the only item of this group has a name that an earlier item of the job has too
    /// ([`same_name::separate_repeats`](super::same_name::separate_repeats), #3404).
    pub(super) repeats_own: bool,
}

impl TransferGroup {
    /// Splits into three parallel columns. **The shape that the FS entry points receive is exactly
    /// these three**, so the place where the split happens is closed into one — if the caller
    /// built them separately, narrowing only one of them would silently shift the order (the same
    /// reason `transfer_items` derives `srcs` and `intended` from a single list).
    fn split(&self) -> (Vec<PathBuf>, Vec<String>, Vec<Option<String>>) {
        let mut paths = Vec::with_capacity(self.items.len());
        let mut names = Vec::with_capacity(self.items.len());
        let mut dest_names = Vec::with_capacity(self.items.len());
        for (path, name, dest_name) in &self.items {
            paths.push(path.clone());
            names.push(name.clone());
            dest_names.push(dest_name.clone());
        }
        (paths, names, dest_names)
    }
}

/// Turns the items of groups that have never been tried into not-attempted (`NotAttempted`) rows
/// (#2638).
///
/// Groups are transferred in order, one source FS at a time, and stop on failure. The groups after
/// the stop **never had a chance to be tried** — unless they are put in the list (#1904), there
/// is no entry point for a retry. `top_src` is the item itself (items in a group are top-level).
/// An empty `rel_dir` is enough — the retry side (`retry_source`) adds the owner's `rel_dir` and
/// carries the owner's `dest_name` over to the row where `src == top_src`. The name is the
/// `TransferGroup` display name (on flat-id file systems it cannot be derived from the path).
fn untried_group_rows(groups: &[TransferGroup], unfinished: &mut super::UnfinishedRows) {
    for g in groups {
        // The source FS of a row is the FS of that group (#2648).
        unfinished.extend(
            &g.fs,
            g.items.iter().map(
                |(path, name, _)| crate::domain::file_system::UnfinishedItem {
                    top_src: path.clone(),
                    src: path.clone(),
                    name: name.clone(),
                    rel_dir: Vec::new(),
                    kind: crate::domain::file_system::UnfinishedKind::NotAttempted,
                    landed_name: None,
                },
            ),
        );
    }
}

/// Decides whether a native transfer (the server-side / OS-level `copy_items` / `move_items`) can
/// be used. True only when they are the same instance and the src side satisfies
/// `supports_native_transfer()`. Otherwise (a different FS, a different account, no native
/// transfer support) it falls back to the streaming route of `cross_fs_copy_items`.
pub(super) fn use_native_transfer(src_fs: &dyn FileSystem, dest_fs: &dyn FileSystem) -> bool {
    is_same_filesystem(src_fs, dest_fs)
        && src_fs
            .as_writable()
            .is_some_and(|w| w.supports_native_transfer())
}

/// Groups the copy/move items by the **instance identity of the source FS** (`is_same_filesystem`
/// = `Arc::ptr_eq`) and the **relative hierarchy at the destination**
/// ([`TransferSource::rel_dir`], #1645). Within each group the FS instance and the destination are
/// the same, so whether to use a native bulk transfer (`copy_items` / `move_items`) or streaming
/// can be decided per group. The order of first appearance is preserved.
///
/// Each item is held as a `(path, display name)` pair. The display name is for the progress
/// dialog and is used on file systems like Google Drive, where the real name cannot be derived
/// from the `gdrive://{id}` path (#467).
pub(super) fn group_transfer_items(items: &[TransferSource]) -> Vec<TransferGroup> {
    group_items(items, true)
}

/// Groups the items by the **source FS only** (#1757). For operations that have no destination
/// (delete).
///
/// The difference from [`group_transfer_items`] is that it does not look at `rel_dir`. A delete
/// has no destination, and therefore no "subfolder cut under the destination" either — if split by
/// `rel_dir`, items of the same FS would be divided into several groups for no meaningful reason,
/// and only the number of `delete_items` calls would grow.
///
/// In practice the delete item list is built with `rel_dir` left empty, so the result is the same
/// for now, but **it does not depend on its being built that way** — depending on it would
/// silently change the behavior on the day the delete entry point becomes able to receive the item
/// list of a hierarchy-preserving copy.
pub(super) fn group_by_src_fs(items: &[TransferSource]) -> Vec<TransferGroup> {
    group_items(items, false)
}

/// The implementation of [`group_transfer_items`] / [`group_by_src_fs`]. If `split_by_rel_dir` is
/// false, it groups by the source FS only (the group's `rel_dir` is that of the first item to
/// appear).
fn group_items(items: &[TransferSource], split_by_rel_dir: bool) -> Vec<TransferGroup> {
    let mut groups: Vec<TransferGroup> = Vec::new();
    for item in items {
        if let Some(group) = groups.iter_mut().find(|g| {
            is_same_filesystem(g.fs.as_ref(), item.fs.as_ref())
                && (!split_by_rel_dir || g.rel_dir == item.rel_dir)
        }) {
            group
                .items
                .push((item.path.clone(), item.name.clone(), item.dest_name.clone()));
        } else {
            groups.push(TransferGroup {
                fs: item.fs.clone(),
                rel_dir: item.rel_dir.clone(),
                items: vec![(item.path.clone(), item.name.clone(), item.dest_name.clone())],
                repeats_own: false,
            });
        }
    }
    groups
}

/// The **number of distinct source FSs** appearing in the group list (for
/// [`TransferUndoAccumulator::note_src_fs_count`]).
pub(super) fn distinct_src_fs_count(groups: &[TransferGroup]) -> usize {
    let mut seen: Vec<&Arc<dyn FileSystem>> = Vec::new();
    for group in groups {
        if !seen
            .iter()
            .any(|fs| is_same_filesystem(fs.as_ref(), group.fs.as_ref()))
        {
            seen.push(&group.fs);
        }
    }
    seen.len()
}

/// The rule for the names a narrowed copy / move puts under `dest` (#3211): the source's folder
/// names that the expansion turns into subfolders at the destination. The same rule as the one
/// `copy_one_item` applies to every name it places, taken from the destination root.
pub(super) fn transfer_name_rule(
    dest_fs: &dyn FileSystem,
    dest: &std::path::Path,
) -> crate::domain::fs_boundary_path::TransferNameRule {
    let composes_paths = dest_fs
        .as_writable()
        .is_none_or(|w| !w.requires_create_before_write());
    crate::domain::fs_boundary_path::TransferNameRule::for_destination(dest, composes_paths)
}

/// Creates the relative hierarchy `rel_dir` under the destination `base` and returns **the
/// destination that was actually created** (#1645).
///
/// To keep the number of creations down to the actual number of relative paths, the prefixes that
/// were created (or already existed) are remembered in `cache` — creating an intermediate folder
/// is slow even on the cloud (#445). If `rel_dir` is empty, it returns `base` as is and calls the
/// API not even once (= the cost of the conventional route does not change).
///
/// The manner is the same as the directory creation in
/// [`copy_one_item`](crate::application::job_manager): **the return value becomes the next
/// parent** (because on an ID-based FS a synthetic path becomes an invalid id). An existing folder
/// of the same name is picked up first with `resolve_existing` — without it an ID-based FS would
/// create one every time, while a path-based FS returns `Ok(None)`, so it reads a `create_dir`
/// failure as "already exists" and continues with the synthetic path.
pub(super) fn ensure_dest_subdir(
    dest_fs: &dyn FileSystem,
    base: &std::path::Path,
    rel_dir: &[String],
    cache: &mut std::collections::HashMap<Vec<String>, PathBuf>,
) -> Result<PathBuf, AppError> {
    if rel_dir.is_empty() {
        return Ok(base.to_path_buf());
    }
    let Some(w_dest_fs) = dest_fs.as_writable() else {
        return Err(unsupported_write_err());
    };
    let mut prefix: Vec<String> = Vec::with_capacity(rel_dir.len());
    let mut current = base.to_path_buf();
    for segment in rel_dir {
        prefix.push(segment.clone());
        if let Some(known) = cache.get(&prefix) {
            current = known.clone();
            continue;
        }
        // The segments come from the source's folder names (the held-filter / exclusion
        // expansion), which check them before they get here (#3211). Checked again at the join, so
        // a route that forgets cannot put a container — and everything under it — outside the
        // destination; the failure below is swallowed, so a `..` refused by `create_dir` would
        // otherwise become the next parent.
        crate::domain::fs_boundary_path::check_transfer_child_name(
            segment,
            &current,
            !w_dest_fs.requires_create_before_write(),
        )?;
        let target = crate::domain::fs_boundary_path::join_child(&current, segment);
        current = match w_dest_fs.resolve_existing(&current, segment)? {
            Some(existing) => existing,
            None => match w_dest_fs.create_dir(&current, segment, None) {
                Ok(created) => created,
                // An ID-based FS cannot proceed without the parent id, so the failure is propagated.
                // The same goes for an FS whose boundary-path segments are the identity (MEGA,
                // #2763), because a synthetic path cannot be made the parent.
                Err(e)
                    if w_dest_fs.requires_create_before_write()
                        || w_dest_fs.reports_landed_identity() =>
                {
                    return Err(e);
                }
                // For a path-based FS "already exists" is the most frequent reason for failure, so
                // it continues with the synthetic path.
                Err(_) => target,
            },
        };
        cache.insert(prefix.clone(), current.clone());
    }
    Ok(current)
}

/// The context passed when a job runs. It bundles progress, cancellation and the UI delegate.
pub struct JobContext<'a> {
    /// The ID of the running job. Used so that a job in the `Concurrent` lane can put its own
    /// JobId in the result notification.
    pub job_id: super::JobId,
    pub progress: &'a (dyn Fn(ProgressInfo) + Send + Sync),
    pub cancellation_token: &'a AtomicBool,
    /// The destination to which UI confirmations such as overwrite conflicts are delegated.
    pub ui: &'a dyn JobUiDelegate,
    /// The custodian of the encrypted-archive keys (#1397 / #2187). It is the contents of the same
    /// `Arc` that was handed to the viewing-side provider, and `run_job` puts in the one held by
    /// `JobManager`. `None` means "this route does not ask for a key" — a shorthand for when a test
    /// builds a `JobContext` directly; the production `run_job` is always `Some`.
    /// A job bundles it with `ctx.ui` to build a
    /// [`JobArchivePassword`](crate::application::archive_password::JobArchivePassword) (the one
    /// place for bundling is `JobArchivePassword`; the decision to ask is not made here).
    pub archive_password: Option<&'a crate::application::archive_password::ArchivePassword>,
    /// The output slot in which a copy/move job records and returns "the destinations that were
    /// actually created" (#560). `run_job` takes it out after execution and puts it in the
    /// completion notification. Other jobs do not touch it.
    pub transfer_undo: std::cell::RefCell<Option<super::TransferUndoInfo>>,
    /// The output slot in which a copy/move job records and returns "**the items that were not
    /// carried**" (#1904). Like `transfer_undo`, `run_job` takes it out and puts it in the
    /// completion notification.
    ///
    /// It does not piggyback on `transfer_undo` because **the conditions under which it remains
    /// differ**. The Undo record is made only for a reversible transfer (a single overwrite drops
    /// the whole thing), but the list must be shown even for a transfer that overwrote — rather,
    /// **it is exactly in such a transfer that one wants to see what was not carried**. Putting
    /// them in the same slot would make one vanish for the convenience of the other.
    pub transfer_report: std::cell::RefCell<Option<super::TransferReport>>,
}

/// The lane in which a job runs. `JobManager` uses it for dispatching.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JobLane {
    /// Handled in a queue in submission order (file operations in general; the order is kept
    /// across writes).
    ///
    /// The default is serial, one at a time. If parallelization (#1475) is chosen in the settings,
    /// only jobs whose [`FileJob::resource_keys`] do not intersect run side by side, and jobs that
    /// intersect stay serial in submission order.
    Exclusive,
    /// Spawns a thread per job and runs them in parallel (for read operations and for scans that
    /// are mainly reads and should not block other file operations). Whether a progress dialog
    /// appears is decided not by the lane but by `op_type` (`ApplyViewPropsJob` / `SyncScanJob`
    /// show a dialog even in this lane).
    Concurrent,
}

/// A job for one operation executed in the backend.
///
/// An implementation exists for each operation kind, and `execute` calls the corresponding
/// `FileSystem` operation. It corresponds to KIO's `CopyJob` / `DeleteOrTrashJob` and the like.
pub trait FileJob: Send {
    /// The operation kind (`file_op::*`) put in the completion notification
    /// (`AppMessage::FileOpComplete`).
    fn op_type(&self) -> usize;

    /// Runs the job.
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError>;

    /// The execution lane. The default is `Exclusive` (a queue in submission order).
    ///
    /// File operations can take time on cloud storage and the like, so all writing operations
    /// adopt `Exclusive`. Read operations (listing, tree expansion, role resolution, sort
    /// computation, preview generation, shortcut resolution) and scans that are mainly reads
    /// (applying view settings to a subtree, the folder-sync scan) return `Concurrent`.
    fn lane(&self) -> JobLane {
        JobLane::Exclusive
    }

    /// The keys of the resources this job touches (#1475). With the parallelization of the
    /// `Exclusive` lane, **only jobs that do not intersect** run side by side. It is not read in
    /// the `Concurrent` lane.
    ///
    /// The default is [`ResourceKey::All`] = conflicts with every other job (stays serial even if
    /// parallelization is chosen). Only the transfer jobs (copy / move / duplicate / compress /
    /// extract), whose places to touch are all known at submission, declare it; rename, delete,
    /// create, applying a sync, and restoring from the Recycle Bin stay at the default — the
    /// restore destination is not known until the inside of the Recycle Bin is read, and the
    /// others are fast, so the benefit of running them side by side is slim.
    ///
    /// **If you declare it, put in both the source and the destination.** With only one of them,
    /// two jobs that touch the same place in opposite directions would run side by side. A place
    /// that could not be resolved is tipped by [`resource_key_of`] to `All`.
    fn resource_keys(&self) -> Vec<ResourceKey> {
        vec![ResourceKey::All]
    }

    /// The "subjects of the operation" put in the persistent operation log (#1449).
    ///
    /// Only **jobs that can change the substance of files and folders** are recorded, and such a
    /// job returns `Some`. **Jobs that only read (and internal jobs) return `None`**: listing,
    /// scanning, computation and the like. So that the decision "whether to record it" cannot be
    /// skipped when a new job is added, **no default implementation is provided**.
    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects>;

    /// Re-checks the declaration of [`log_subjects`](Self::log_subjects) against the results after
    /// execution (`ctx.transfer_undo`).
    ///
    /// The default is "if the left side of a result matches the path of an item, make the
    /// destination the right side of the result"
    /// ([`OperationSubjects::apply_landed`](crate::application::operation_log::OperationSubjects::apply_landed)).
    /// This is how the collision avoidance of a rename, the alias landing of a copy, and the
    /// destination inside the Recycle Bin become results. A job whose left side of a result is not
    /// the path of an item (the `(parent, what was created)` of the create jobs) overrides it itself.
    fn land_subjects(
        &self,
        subjects: &mut crate::application::operation_log::OperationSubjects,
        landed: &TransferUndoInfo,
    ) {
        subjects.apply_landed(&landed.items);
    }
}

/// Turns the write destination of one sync copy into the string put in the `to` of the operation
/// log (#1449).
///
/// **For ID-based systems (Google Drive / Box), the child's path is not synthesized.** `join` adds
/// the child as an unresolved `(name, "")`, so `to_fs_path()` returns a fragment that puts the
/// child's **name** in the position of the id, and neither the destination folder's id nor the
/// entity's id remains (PR review P2). The child's id is not known before writing, so the child's
/// name is appended to the display path of the destination folder, and the canonical URL of the
/// destination folder (which carries the id chain) is attached in parentheses — a search hits by
/// display name, and which folder it went into can be traced by id. For any other FS it is the
/// child's boundary path itself.
fn sync_copy_destination(
    dest_dir: &crate::domain::virtual_path::VirtualPath,
    name: &str,
) -> Option<String> {
    if dest_dir.is_id_based() {
        return Some(format!(
            "{}/{} ({})",
            dest_dir.address_bar_path(),
            name,
            dest_dir.to_canonical_url()
        ));
    }
    dest_dir
        .join(name)
        .map(|to| to.to_fs_path().to_string_lossy().into_owned())
}

/// The `log_subjects` of the transfer jobs (#1449): the display name and path of each item, and the
/// destination folder.
///
/// The display name is [`TransferSource::name`] (not derived from the path; on flat-id file systems
/// the path becomes an id).
fn transfer_subjects(
    items: &[TransferSource],
    dest: Option<&std::path::Path>,
) -> Option<crate::application::operation_log::OperationSubjects> {
    use crate::application::operation_log::{OperationSubjects, SubjectItem};
    Some(OperationSubjects::new(
        items
            .iter()
            .map(|i| SubjectItem::of(i.name.clone(), &i.path)),
        dest,
    ))
}

/// The `resource_keys` of the transfer jobs (#1475): the `(FS, path)` of each item and the `(FS,
/// path)` of the destination.
///
/// **Resolve per item. Do not infer from the parent folder.** Even siblings with the same parent
/// can resolve to different volumes if they are mounted folders / junctions (`C:\root\ordinary` is
/// `C:`, `C:\root\mount` is `D:`; `GetVolumePathNameW` returns where the junction leads). If it
/// were reused per parent, one volume would drop out of the reserved set and another transfer
/// using it would run side by side (PR#2072 review P2).
///
/// Reuse is allowed only **when a share (`Share`) is looked up with the same drive letter**. An
/// assigned drive is 1 letter = 1 share, and both `L:\a` and `L:\b` get the same first 2 segments
/// (= the share) in the answer of `WNetGetUniversalNameW` — this is not an inference but follows
/// from the letter mapping being unique. Sending a selection of thousands of items through
/// `WNetGetUniversalNameW` per item (0.3–3 ms each on this development machine's NAS) would block
/// the dispatcher in the meantime, so only this one point is deduplicated. Resolving a local volume
/// (the `GetVolumePathNameW` family) involves no real I/O, so it is paid per item.
///
/// The returned set has its duplicates removed (what `scheduler::conflicts` regards as the same
/// resource becomes one). Correctness does not change if they are not removed, but linear
/// comparisons against the held keys grow by the number of items.
///
/// **`All` is never the key that deduplication drops; it swallows every key it would drop.** If
/// even one place cannot be resolved, the whole job must "conflict with everything else" (the
/// convention is that a resolution failure tips to the safe side). If "already present" is judged
/// with `conflicts`, `All` conflicts with anything, so when another key is already in, **`All` is
/// the one that gets discarded** — in the in-app verification of 2026-09-13, the key of a
/// destination on a `subst` drive was dropped in exactly this way and the job ran side by side as
/// a job holding only `Share`.
fn transfer_keys<'a>(
    items: impl Iterator<Item = (&'a dyn FileSystem, &'a std::path::Path)>,
    dest_fs: &'a dyn FileSystem,
    dest: &'a std::path::Path,
) -> Vec<ResourceKey> {
    // (address of the FS, drive letter) → the share to which that letter resolved on that FS.
    let mut shares_by_drive: Vec<(usize, [u8; 2], ResourceKey)> = Vec::new();
    let mut keys: Vec<ResourceKey> = Vec::new();
    let mut unresolved = false;
    let mut push = |key: ResourceKey| {
        if matches!(key, ResourceKey::All) {
            unresolved = true;
        } else if !keys.iter().any(|k| super::scheduler::conflicts(k, &key)) {
            keys.push(key);
        }
    };
    // Resolve the destination by the same procedure as the items (a share of the same letter can
    // be reused).
    for (fs, path) in items.chain(std::iter::once((dest_fs, dest))) {
        let fs_addr = fs as *const dyn FileSystem as *const () as usize;
        let drive = drive_letter_of(path);
        let cached = drive.and_then(|d| {
            shares_by_drive
                .iter()
                .find(|(addr, letter, _)| *addr == fs_addr && *letter == d)
                .map(|(_, _, key)| key.clone())
        });
        let key = match cached {
            Some(key) => key,
            None => {
                let key = resource_key_of(fs, path);
                if let (Some(d), ResourceKey::Share(_)) = (drive, &key) {
                    shares_by_drive.push((fs_addr, d, key.clone()));
                }
                key
            }
        };
        push(key);
    }
    if unresolved {
        return vec![ResourceKey::All];
    }
    keys
}

/// The drive letter of a path of the form `X:\...` (2 bytes, case folded). UNC, relative and cloud
/// ids do not match here and give `None`.
fn drive_letter_of(path: &std::path::Path) -> Option<[u8; 2]> {
    let text = path.to_str()?;
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        Some([bytes[0].to_ascii_uppercase(), b':'])
    } else {
        None
    }
}

/// Notifies the progress of one item for count-based jobs (bulk attribute change, unblock) (#939).
/// Both are limited to the local FS and never receive flat-ID paths. Jobs that reach the cloud use
/// [`report_named_item_progress`] (#2674).
///
/// Unless progress is notified, the progress dialog (= the cancel button) is not created and a
/// large number of items cannot be interrupted. Byte amounts are not handled, so they stay at 0
/// and progress is expressed by the item count alone.
fn report_item_progress(ctx: &JobContext, total: usize, processed: usize, path: &std::path::Path) {
    let current_item_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    report_named_item_progress(ctx, total, processed, current_item_name);
}

/// [`report_item_progress`] for when the display name is known (#1427).
///
/// Some file systems cannot derive the name from the path, so if the caller has the real name it
/// is used — on flat-ID clouds (Google Drive / Box) `file_name()` becomes the file id, and the
/// progress dialog shows `1a2B3c…`.
pub(super) fn report_named_item_progress(
    ctx: &JobContext,
    total: usize,
    processed: usize,
    current_item_name: String,
) {
    (ctx.progress)(ProgressInfo {
        total_items: total,
        processed_items: processed,
        total_bytes: 0,
        processed_bytes: 0,
        current_item_name,
        byte_scope: ByteProgressScope::Item,
    });
}

/// Carries "the targets that could actually be applied" of a bulk-change job
/// (attributes/timestamps) to the Undo infrastructure (#939).
///
/// The point is to write it out **regardless of success or failure**, so that on a mid-way cancel
/// or a partial failure only the part that was applied can be canceled. Without this, a
/// half-changed state would not remain in the history, and the next Undo would cancel "the
/// operation before that one" (a break in strict reverse order). It relies on the contract that
/// `run_job` does `take()` on `ctx.transfer_undo` and puts it in the completion notification
/// regardless of the return value of `execute`.
///
/// `TransferUndoInfo.items` is a slot of `(src, dest)` pairs for copy/move, so in this job, whose
/// target is a single path, the same path is put on both sides and used as the set of "applied
/// paths".
fn write_applied_subset(ctx: &JobContext, applied: Vec<PathBuf>, clean: bool) {
    *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
        virtual_trash_fs: None,
        trash_gone: Vec::new(),
        removed_sources: Default::default(),
        ensured_dirs: Default::default(),
        virtual_trashed: Vec::new(),
        links: Default::default(),
        items: applied.into_iter().map(|p| (p.clone(), p)).collect(),
        clean,
        // An attribute/timestamp change involves neither an overwrite nor a source remaining after
        // a move.
        overwrote: false,
        overwritten: Vec::new(),
        move_source_retained: false,
        changed_any: false,
        deleted_paths: Vec::new(),
        deleted_src_fs: Vec::new(),
        acl_snapshots: Vec::new(),
        descended_placements: std::collections::HashMap::new(),
        descendant_items: Default::default(),
        retained_sources: Default::default(),
        item_src_fs: Vec::new(),
        unarrived: Vec::new(),
        exact_sent_dirs: Default::default(),
        arrived_names: Default::default(),
        partly_arrived: Vec::new(),
        merged_arrivals: Vec::new(),
        renamed_below: Default::default(),
        gone_sources: Vec::new(),
    });
}

/// Carries "the one item the create job actually made" to the Undo infrastructure (#1079).
///
/// `TransferUndoInfo.items` is a slot of `(src, dest)` pairs for copy/move, so for creation just
/// one pair of `(parent directory, real path of the created item)` is put in and used (the same
/// treatment as the bulk change of #939 reusing the same slot as the set of "applied paths").
/// It is written out **only on success** — if an Undo record were pushed with nothing created, `Z`
/// would go and delete a path that does not exist.
fn write_created_item(ctx: &JobContext, parent: &std::path::Path, created: PathBuf) {
    *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
        virtual_trash_fs: None,
        trash_gone: Vec::new(),
        removed_sources: Default::default(),
        ensured_dirs: Default::default(),
        virtual_trashed: Vec::new(),
        links: Default::default(),
        items: vec![(parent.to_path_buf(), created)],
        clean: true,
        // Creation involves neither an overwrite nor a source remaining after a move.
        overwrote: false,
        overwritten: Vec::new(),
        move_source_retained: false,
        changed_any: false,
        deleted_paths: Vec::new(),
        deleted_src_fs: Vec::new(),
        acl_snapshots: Vec::new(),
        descended_placements: std::collections::HashMap::new(),
        descendant_items: Default::default(),
        retained_sources: Default::default(),
        item_src_fs: Vec::new(),
        unarrived: Vec::new(),
        exact_sent_dirs: Default::default(),
        arrived_names: Default::default(),
        partly_arrived: Vec::new(),
        merged_arrivals: Vec::new(),
        renamed_below: Default::default(),
        gone_sources: Vec::new(),
    });
}

/// The multi-item version of [`write_created_item`] (#1365). Puts `(the item's key, the root the
/// item belongs to)` per item (#2492). The roots are a sequence with duplicate values removed
/// (several items may belong to the same root). The key is [`create_dirs_entry_key`].
fn write_created_items(ctx: &JobContext, items: Vec<(PathBuf, PathBuf)>, clean: bool) {
    *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
        virtual_trash_fs: None,
        trash_gone: Vec::new(),
        removed_sources: Default::default(),
        ensured_dirs: Default::default(),
        virtual_trashed: Vec::new(),
        links: Default::default(),
        items,
        clean,
        overwrote: false,
        overwritten: Vec::new(),
        move_source_retained: false,
        changed_any: false,
        deleted_paths: Vec::new(),
        deleted_src_fs: Vec::new(),
        acl_snapshots: Vec::new(),
        descended_placements: std::collections::HashMap::new(),
        descendant_items: Default::default(),
        retained_sources: Default::default(),
        item_src_fs: Vec::new(),
        unarrived: Vec::new(),
        exact_sent_dirs: Default::default(),
        arrived_names: Default::default(),
        partly_arrived: Vec::new(),
        merged_arrivals: Vec::new(),
        renamed_below: Default::default(),
        gone_sources: Vec::new(),
    });
}

fn unsupported_write_err() -> AppError {
    AppError::Io(
        ErrorDetail::key("error-detail-fs-no-write").into_io(std::io::ErrorKind::Unsupported),
    )
}

fn unsupported_compress_err() -> AppError {
    AppError::Io(
        ErrorDetail::key("error-detail-fs-no-compress").into_io(std::io::ErrorKind::Unsupported),
    )
}

fn unsupported_extract_err() -> AppError {
    AppError::Io(
        ErrorDetail::key("error-detail-fs-no-extract").into_io(std::io::ErrorKind::Unsupported),
    )
}

fn unsupported_link_err() -> AppError {
    AppError::Io(
        ErrorDetail::key("error-detail-fs-no-links").into_io(std::io::ErrorKind::Unsupported),
    )
}

pub struct CreateDirJob {
    /// The **parent** of the creation destination (an FS boundary path). It is held without being
    /// joined with the name (#1855) — on flat-id file systems the parent id cannot be recovered from
    /// the joined spelling (Drive allows `/` and `\` in names).
    pub parent_path: PathBuf,
    /// The name of the folder to create. Even if it contains a separator it is not rejected here —
    /// whether to accept it is up to the FS.
    pub name: String,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for CreateDirJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_DIR
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        let created = w.create_dir(&self.parent_path, &self.name, self.hwnd)?;
        // Put **the place that was actually created** in the completion notification (#1412).
        // As the convention of [`WritableFileSystem::create_dir`] says, whoever puts a child inside
        // this must use this value as the parent, not the synthesized `{parent}/{name}` — for the
        // local FS it is the normalized path (drive-relative `X:new` → `X:\new`, #958), and for an
        // id-based cloud it is the newly assigned id; neither is known at submission. The route
        // that moves the selected items right after creation (#1412) looks this up as the
        // destination.
        //
        // The history side also fixes the `OperationRecord::Create` it records with this value
        // (#2344; `undo_controller::build_create_dir_record`). In a place that needs administrator
        // rights, the shell's re-creation can turn it into `名前 (2)`, so do not change the shape of
        // the `(parent, real path)` pair.
        write_created_item(ctx, &self.parent_path, created);
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let path = crate::domain::fs_boundary_path::join_child(&self.parent_path, &self.name);
        Some(OperationSubjects::new(
            [SubjectItem::of(self.name.clone(), &path)],
            None,
        ))
    }

    /// The result is `(parent, what was created)` (`write_created_item`), so the default matching
    /// does not hit. The synthesized `{parent}/{name}` is a path that does not exist on an id-based
    /// cloud, and even locally it can point to a different existing folder because of the shell's
    /// re-creation (`名前 (2)`, #2344). Replace it with what was created (the same as
    /// `CreateFileJob`; PR review P2).
    fn land_subjects(
        &self,
        subjects: &mut crate::application::operation_log::OperationSubjects,
        landed: &TransferUndoInfo,
    ) {
        if let Some((_, created)) = landed.items.first()
            && let Some(item) = subjects.items.first_mut()
        {
            let path = created.to_string_lossy().into_owned();
            // Do not derive the name from the path (on an id-based cloud it becomes an id). Keep the
            // declared name.
            item.path = path;
        }
    }
}

/// The result of the bulk folder-creation job (#1365). It is the material for the completion
/// toast; the job writes it and the presentation layer reads it when the completion notification
/// is received (shared through `Arc<Mutex<_>>`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateDirsOutcome {
    /// The total number of newly created folders (including intermediate ones).
    pub created: usize,
    /// The number of items that already existed down to the leaf.
    pub skipped: usize,
    /// The items that failed. `(display of the item (segments joined with `\`), reason)`.
    pub failed: Vec<(String, crate::domain::error::ErrorDetail)>,
    /// When there is only one item and it could be resolved down to the end, **the real path of
    /// each level** (in order of closeness to the parent; whether created or already existing).
    /// Opening the new folder and moving the selected items into it, which follow a hierarchy
    /// input of one item (`a\b\c`), use it as the destination — the Undo root (`transfer_undo`) is the topmost new level, so it
    /// cannot be used as the destination.
    ///
    /// It holds not only the end but also the intermediate levels because the locations on an
    /// id-based cloud (Google Drive / Box) are **a chain in which each ancestor has a real id**.
    /// If the intermediate levels were built by name, the place reached by going back with `..` or
    /// the breadcrumbs would enumerate a nonexistent id.
    pub chain: Option<Vec<PathBuf>>,
}

/// The result of creating one item (a sequence of hierarchy segments from the parent).
struct CreateDirsEntryResult {
    /// The number of levels newly created by this item.
    created: usize,
    /// The path of the first level that became new (the levels under it vanish together with it,
    /// so they are not counted).
    root: Option<PathBuf>,
    /// The cause of the failure. Even if some levels were created before it, `created` / `root`
    /// are valid.
    error: Option<AppError>,
    /// The real paths of the levels that could be resolved (in order of closeness to the parent).
    /// For an item that failed there is only a partial list.
    chain: Vec<PathBuf>,
}

/// A job that creates several hierarchical paths at once (#1365). Each item of `entries` is a
/// sequence of segments from the parent.
///
/// For each level it checks "does it already exist" with `resolve_existing` → `try_exists`, and
/// calls `create_dir` only for the levels that are missing. **The return value of `create_dir` is
/// used as the parent of the next level** — a synthetic path is invalid on an id-based FS (see the
/// similar note in [`CreateDirJob`]). The failure of one item does not stop the other items.
pub struct CreateDirsJob {
    /// The **parent** of the creation destination (an FS boundary path).
    pub parent_path: PathBuf,
    pub entries: Vec<Vec<String>>,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
    /// Where the result is handed over. Written when the job ends (whether it succeeded, failed or
    /// was canceled).
    pub outcome: Arc<std::sync::Mutex<CreateDirsOutcome>>,
}

impl CreateDirsJob {
    fn create_entry(
        &self,
        w: &dyn crate::domain::file_system::WritableFileSystem,
        segments: &[String],
    ) -> CreateDirsEntryResult {
        let mut result = CreateDirsEntryResult {
            created: 0,
            root: None,
            error: None,
            chain: Vec::with_capacity(segments.len()),
        };
        let mut current = self.parent_path.clone();
        for seg in segments {
            match self.step(w, &current, seg) {
                Ok((next, is_new)) => {
                    if is_new {
                        result.created += 1;
                        if result.root.is_none() {
                            result.root = Some(next.clone());
                        }
                    }
                    result.chain.push(next.clone());
                    current = next;
                }
                Err(e) => {
                    result.error = Some(e);
                    break;
                }
            }
        }
        result
    }

    /// Resolves `seg` under `dir`. The return value is `(the path of that level, whether it was
    /// newly created)`.
    fn step(
        &self,
        w: &dyn crate::domain::file_system::WritableFileSystem,
        dir: &std::path::Path,
        seg: &str,
    ) -> Result<(PathBuf, bool), AppError> {
        if let Some(p) = w.resolve_existing(dir, seg)? {
            // An id-based FS (Google Drive / Box) also returns a **file** of the same name. If it is
            // not a folder, nothing can be created under it (handled the same as the `try_exists`
            // branch below).
            if !self.fs.get_item(&p)?.is_dir() {
                return Err(AppError::AlreadyExists(seg.to_string()));
            }
            return Ok((p, false));
        }
        let target = crate::domain::fs_boundary_path::join_child(dir, seg);
        if self.fs.try_exists(&target)? {
            // If a file of the same name exists, nothing can be created under it.
            if !self.fs.get_item(&target)?.is_dir() {
                return Err(AppError::AlreadyExists(seg.to_string()));
            }
            return Ok((target, false));
        }
        match w.create_dir(dir, seg, self.hwnd) {
            Ok(created) => Ok((created, true)),
            // On a path-based FS the synthetic path is valid, so it can continue even if the folder
            // was created first because of a race. On an id-based one (an FS that needs the entity
            // before creation) the synthetic path is invalid, so it is treated as a failure.
            // `ServerRenamed` is the same race on a server that renames instead of refusing.
            Err(AppError::AlreadyExists(_) | AppError::ServerRenamed { .. })
                if !w.requires_create_before_write() =>
            {
                Ok((target, false))
            }
            Err(e) => Err(e),
        }
    }
}

/// Whether `path` is `base` itself or under it (case-insensitive).
///
/// The duplicate removal at interpretation time is case-insensitive, but `A | a\b` remains as
/// separate items, and the second item walks the existing `A` by **the spelling of the input**
/// `a`. `Path::starts_with` is case-sensitive, so `…\a\b` is not seen as being under `…\A` and the
/// roots become nested (Undo deletes `A` first and loses sight of `a\b`).
fn is_within_ignoring_case(path: &std::path::Path, base: &std::path::Path) -> bool {
    let lower = |p: &std::path::Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    lower(path).starts_with(lower(base))
}

/// The **identity key** of an item of a bulk creation (a sequence of segments from the parent)
/// (#2492). The path made by joining each segment onto `parent` in order with
/// [`join_child`](crate::domain::fs_boundary_path::join_child).
///
/// It is not a real path — with the shell's re-creation (#2344) the real path can become `A (2)`
/// and the like, and on an id-based FS a synthetic path is invalid. It is a key only so that the
/// side where the job puts it in the results and the side where the history looks up the item
/// produce the same value, and it is not used anywhere else.
pub(crate) fn create_dirs_entry_key(parent: &std::path::Path, segments: &[String]) -> PathBuf {
    segments.iter().fold(parent.to_path_buf(), |p, s| {
        crate::domain::fs_boundary_path::join_child(&p, s)
    })
}

impl FileJob for CreateDirsJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_DIRS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        let mut outcome = CreateDirsOutcome::default();
        let mut roots: Vec<PathBuf> = Vec::new();
        // `(the item's key, the root the item belongs to)`. An item that created nothing and
        // belongs to no root is not put in.
        let mut items: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut first_error: Option<AppError> = None;
        let mut cancelled = false;
        for segments in &self.entries {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                cancelled = true;
                break;
            }
            let r = self.create_entry(w, segments);
            outcome.created += r.created;
            // What is under a root made by a previous item (`a\b` after `a`) is not counted as a
            // root. Undo sends each root to the Recycle Bin, so if they were put in nested, it
            // would look for `a\b` after `a` has already vanished and fail.
            let owner = match r.root {
                Some(root) => match roots
                    .iter()
                    .find(|known| is_within_ignoring_case(&root, known))
                {
                    Some(known) => Some(known.clone()),
                    None => {
                        roots.push(root.clone());
                        Some(root)
                    }
                },
                // An item that created nothing new (`a` after `a\x`) also belongs to a known root if
                // the levels it walked are under that root.
                None => r
                    .chain
                    .iter()
                    .find_map(|p| roots.iter().find(|known| is_within_ignoring_case(p, known)))
                    .cloned(),
            };
            if let Some(owner) = owner {
                items.push((create_dirs_entry_key(&self.parent_path, segments), owner));
            }
            if self.entries.len() == 1 && r.error.is_none() {
                outcome.chain = Some(r.chain);
            }
            match r.error {
                Some(e) => {
                    outcome.failed.push((segments.join("\\"), e.as_detail()));
                    first_error.get_or_insert(e);
                }
                None if r.created == 0 => outcome.skipped += 1,
                None => {}
            }
        }
        // Write the results regardless of success, failure or cancellation. Unless the creation made
        // up to the midpoint is also left in the history, the next Undo would cancel the previous
        // operation (a break in strict reverse order).
        if !items.is_empty() {
            write_created_items(ctx, items, outcome.failed.is_empty());
        }
        *self
            .outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = outcome;
        if cancelled {
            return Err(AppError::OperationCancelled);
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self.entries.iter().map(|segments| {
            let path = create_dirs_entry_key(&self.parent_path, segments);
            SubjectItem::of(segments.join("\\"), &path)
        });
        Some(OperationSubjects::new(items, None))
    }

    /// Does not use the default matching. The result is `(the item's key, the topmost new folder
    /// that holds the item)`, and the right side is not "the place it landed" — left at the default,
    /// it would write the topmost folder as the destination, like `C:\w\a\b → C:\w\a`. The item's
    /// path is left as declared (the sequence of levels fixed at submission).
    fn land_subjects(
        &self,
        _subjects: &mut crate::application::operation_log::OperationSubjects,
        _landed: &TransferUndoInfo,
    ) {
    }
}

/// A job that creates one empty file. **This job also resolves** the unique name
/// (`New File (2)` …).
///
/// The resolution is calls to `exists` / `resolve_existing`, which become synchronous HTTP on a
/// cloud FS. It was put on the presentation side (the UI thread) in #541, but on SharePoint a
/// single check, including the site/drive resolution, takes several round trips and loops more as
/// same-named items increase, so the UI froze for several seconds (#1079). After returning it to
/// the worker thread, **putting the path that was actually created in the completion notification**
/// ([`write_created_item`]) keeps the requirement of #541 that "Undo can identify the created
/// item". It is the real path that the FS returned, not a synthetic path, so it became accurate
/// even on id-based clouds (Box/GD).
pub struct CreateFileJob {
    pub parent_path: PathBuf,
    /// The **base name** of the file to create (normally `new-file-default-name`, already resolved
    /// in the language shown when the command ran). If the same name already
    /// exists, `(2)`, `(3)` … are appended to avoid the collision. Redo (#541) also passes the
    /// resolved name as the base, so if the same name has reappeared after Undo, a number is
    /// assigned on the safe side.
    pub base_name: String,
    pub fs: Arc<dyn FileSystem>,
    /// The parent window used when the shell shows its confirmation/elevation UI (#2344).
    pub hwnd: Option<isize>,
}

impl FileJob for CreateFileJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_FILE
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        let name = resolve_unique_name(&self.base_name, |n| {
            name_exists(self.fs.as_ref(), &self.parent_path, n)
        });
        let created = w.create_file(&self.parent_path, &name, self.hwnd)?;
        write_created_item(ctx, &self.parent_path, created);
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        // The unique-name resolution happens at execution time (it involves I/O), so here it is
        // declared by the base name, and what was actually created is swapped in by
        // `land_subjects`.
        let path = crate::domain::fs_boundary_path::join_child(&self.parent_path, &self.base_name);
        Some(OperationSubjects::new(
            [SubjectItem::of(self.base_name.clone(), &path)],
            None,
        ))
    }

    /// The result is `(parent, what was created)` (`write_created_item`), so the default matching
    /// does not hit. The item is replaced with what was created (the actual name, such as
    /// `New File (2).txt`).
    fn land_subjects(
        &self,
        subjects: &mut crate::application::operation_log::OperationSubjects,
        landed: &TransferUndoInfo,
    ) {
        if let Some((_, created)) = landed.items.first()
            && let Some(item) = subjects.items.first_mut()
        {
            *item = crate::application::operation_log::SubjectItem::named_by_path(created);
        }
    }
}

/// A job that creates a file from the shell's "New" template (#884). For local physical paths only
/// (writing the template's contents is done by `infrastructure::shell_new` with `std::fs`). `dest`
/// is a full path that the caller has already made unique.
pub struct CreateFromTemplateJob {
    pub template: crate::domain::shell_new::ShellNewTemplate,
    pub dest: PathBuf,
}

impl FileJob for CreateFromTemplateJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_FROM_TEMPLATE
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        match crate::infrastructure::shell_new::create_from_template(&self.template, &self.dest) {
            Ok(()) => Ok(()),
            Err(e) => {
                // If a half-made item was left behind because it could not be deleted, put it in the
                // results as a created item (so that the history can pick it up even on failure;
                // the same reason as `record_template_result`; a repeat of the PR#2694 review P2).
                if e.left_behind
                    && let Some(parent) = self.dest.parent()
                {
                    write_created_item(ctx, parent, self.dest.clone());
                }
                Err(e.error)
            }
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        Some(OperationSubjects::new(
            [SubjectItem::named_by_path(&self.dest)],
            None,
        ))
    }
}

/// Sorts the result of one item of a bulk file creation (#2678) into the results (`items`) and the
/// material for the completion toast (`outcome`). If it failed, returns that failure.
///
/// **Even on failure, an item that left a half-made item behind is put in the results**
/// (`TemplateCreateError::left_behind`). A destination for which even the cleanup deletion failed
/// may really exist as our own creation; if it were not put in, the change would leak out of the
/// history, and when all items failed in this form the next Undo would cancel a different earlier
/// operation (a repeat of the PR#2694 review P2). Undo sends the items that were put in to the
/// Recycle Bin. The way failures are counted does not change (the toast reports them as failures).
pub(crate) fn record_template_result(
    result: Result<(), crate::infrastructure::shell_new::TemplateCreateError>,
    dest: &std::path::Path,
    items: &mut Vec<(PathBuf, PathBuf)>,
    outcome: &mut CreateFilesOutcome,
) -> Result<(), AppError> {
    match result {
        Ok(()) => {
            outcome.created += 1;
            items.push((dest.to_path_buf(), dest.to_path_buf()));
            Ok(())
        }
        Err(e) => {
            if e.left_behind {
                items.push((dest.to_path_buf(), dest.to_path_buf()));
            }
            let name = dest
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            outcome.failed.push((name, e.error.as_detail()));
            Err(e.error)
        }
    }
}

/// The result of the bulk file-creation job (#2678). It is the material for the completion toast;
/// the job writes it and the presentation layer reads it when the completion notification is
/// received (shared through `Arc<Mutex<_>>`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateFilesOutcome {
    /// The number of files newly created.
    pub created: usize,
    /// The items that failed. `(name, reason)`.
    pub failed: Vec<(String, crate::domain::error::ErrorDetail)>,
}

/// A job that creates files in bulk from a ShellNew template with a list of already fixed names
/// (#2678). For local physical paths only (the same as [`CreateFromTemplateJob`]). An existing name
/// is not overwritten (`create_from_template` returns a failure), and only that item is counted as
/// a failure while the job continues.
pub struct CreateFilesFromTemplateJob {
    pub template: crate::domain::shell_new::ShellNewTemplate,
    pub parent: PathBuf,
    pub names: Vec<String>,
    pub outcome: Arc<std::sync::Mutex<CreateFilesOutcome>>,
}

impl FileJob for CreateFilesFromTemplateJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_FILES_FROM_TEMPLATE
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let mut outcome = CreateFilesOutcome::default();
        let mut items: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut first_error: Option<AppError> = None;
        let mut cancelled = false;
        for name in &self.names {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                cancelled = true;
                break;
            }
            let dest = self.parent.join(name);
            let result =
                crate::infrastructure::shell_new::create_from_template(&self.template, &dest);
            if let Err(e) = record_template_result(result, &dest, &mut items, &mut outcome) {
                first_error.get_or_insert(e);
            }
        }
        // Write the results regardless of success, failure or cancellation (the creation made up to
        // the midpoint is also left in the history; the same as `CreateDirsJob`).
        if !items.is_empty() {
            write_created_items(ctx, items, outcome.failed.is_empty() && !cancelled);
        }
        *self
            .outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = outcome;
        if cancelled {
            return Err(AppError::OperationCancelled);
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .names
            .iter()
            .map(|name| SubjectItem::of(name.clone(), &self.parent.join(name)));
        Some(OperationSubjects::new(items, None))
    }
}

/// A job that creates shortcuts (`.lnk`) (#590). `items` is `(link target, full path of the .lnk
/// to create)`. For local physical paths only. COM is already initialized by the worker thread's
/// `ComScope`.
pub struct CreateShortcutsJob {
    pub items: Vec<(PathBuf, PathBuf)>,
}

impl FileJob for CreateShortcutsJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_SHORTCUTS
    }

    fn execute(&self, _ctx: &JobContext) -> Result<(), AppError> {
        for (target, lnk) in &self.items {
            crate::infrastructure::shortcut::create_shortcut(target, lnk)?;
        }
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .items
            .iter()
            .map(|(_target, lnk)| SubjectItem::named_by_path(lnk));
        Some(OperationSubjects::new(items, None))
    }
}

/// Where to put one link (the result of conflict resolution).
enum LinkPlacement {
    /// Create anew under this name (no collision, or the alias of "keep both").
    Fresh(String),
    /// Replace an existing item ("Overwrite"). `existing` is the boundary path of the item to be
    /// replaced.
    Replace {
        existing: PathBuf,
        /// Whether the existing item is a real folder that is not a reparse point. Only a real
        /// folder is removed with `remove_empty_dir` (fails if it is not empty = the tree is not
        /// deleted).
        existing_is_plain_dir: bool,
    },
}

/// The path of the link that was created, and the record taken right after creation (`None` if it
/// could not be taken; #2369).
type LinkPlaced = (PathBuf, Option<LinkIdentity>);

/// Replaces an existing item with a link. It is done in an **order that does not lose the existing
/// item even if the creation fails** (PR#2095 review P1).
///
/// 1. Set the existing item aside by renaming it to a temporary name (`{name}.replaced`, which
///    does not collide with the existing one).
/// 2. Create the link under the freed name. On failure, put the set-aside item back under its
///    original name and return the error — `create_link` commonly fails for insufficient
///    privilege (1314), a different volume (17), and ordinary I/O, so in an order that deletes
///    the existing item first, "merely choosing overwrite deletes the existing item and leaves
///    nothing at the destination".
/// 3. Delete the set-aside item. A real folder uses `remove_empty_dir` (fails if not empty);
///    anything else (a file, a file link, a junction / symbolic link to a folder) uses a
///    permanent deletion without elevation ([`delete_permanently_without_elevation`]; #2368) —
///    reparse points are routed here because `remove_empty_dir` rejects reparse points as a
///    safety valve of #1402, and permanent deletion removes only the link itself
///    (`reparse_point_tests`). If it cannot be deleted, delete the link that was created, put the
///    set-aside item back under its original name and return the error (a folder with contents
///    remains without its tree being deleted).
///
/// When the restoration (the rollback of 2 and 3) fails, the original failure is wrapped in
/// [`AppError::LinkReplaceKeptAside`] and returned (#2359). The existing item remains under the
/// temporary name, so it is not lost, but if only the original failure (e.g. "Access is denied")
/// were returned, the user would have no way to know that their own file had changed to a
/// temporary name. That the restoration destination is occupied does happen in reality — when the
/// container of a junction was left behind because it could not be deleted (measurement;
/// `local_filesystem::link::create_junction`), or when another process created the same name
/// during the rollback. The restoration is a rename that does not overwrite (`MoveFileExW`), so if
/// it is occupied it fails with `AlreadyExists` (back when it went through the shell, it silently
/// became `名前 (2)` with `FOF_RENAMEONCOLLISION`).
///
/// # A link that could not be deleted in the rollback (#2362)
///
/// When even the link created is impossible to delete in the rollback of 3, the link blocks the
/// original name, so the restoration necessarily fails, and the temporary name of the existing
/// item is reported in the same way. **This link really exists, so it is returned to the caller in
/// the second element of the error** — the caller puts it in the Undo results (`created`) so that
/// it can be canceled. Without returning it, a "link that cannot be undone" would be left in the
/// user's hands. It is returned only when the deletion failed, the restoration also failed, and
/// either what is at the original name could be matched as the created link itself
/// ([`LinkPresence::InPlace`]), or the query failed and cannot decide
/// ([`LinkPresence::Unknown`]) but the record taken right after creation exists — because if the
/// restoration had succeeded, what is at that name is the existing item, and it could also be an
/// item that another process created after it vanished.
/// Even when undecidable, if the record exists it is put in, and at Undo time it is re-matched
/// against the record (#2369). An undecidable case without a record cannot be put in, because
/// there is no way to confirm the identity. The record returned is a `LinkIdentity`, returned in
/// the same form as the link's record on success. Undo only deletes the link, and the existing
/// item remains under the temporary name (the temporary name has been reported in the error). When
/// returning it, the reason the link could not be deleted is also put in the error's `link_left`,
/// and the message tells that what is at the original name is the created link (or, if
/// undecidable, "possibly remaining") (#2365 / #2369; whether it can be deleted by Undo is fixed
/// into `undoable` by the caller depending on whether it is a Redo; #2380).
///
/// Reachability has been measured (`elevation_probe::probe_link_replace_both_deletes_fail`): in a
/// place where the parent has an ACL that "allows creating but not deleting" and only the existing
/// item has an explicit permission, the created link inherits the parent's ACE, has no DELETE, and
/// cannot be deleted because the deletion does not elevate (`ItemsNotDeletedAccessDenied`;
/// previously the shell's elevation prompt appeared; #2368). If, after the set-aside, another
/// process opens the set-aside item without share-delete, 3 also fails with
/// `ItemsNotDeletedInUse`.
///
/// # The set-aside and the restoration do not elevate (#2347)
///
/// The rename is done with [`rename_without_elevation`]. Creating a link cannot be elevated through
/// a direct API (`docs/dev/specs/operations/elevation.md` §6), so if the set-aside were done by a
/// shell rename, in a place that needs administrator rights it would go "confirmation and UAC
/// (set-aside) → creation is denied access → confirmation and UAC (restoration)", and nothing
/// would happen even if the user approved twice (if the restoration is declined, the existing item
/// remains under the temporary name). With a rename that does not elevate, access is denied at the
/// set-aside, and it stops without touching the existing item.
///
/// The price: even in an unprotected place, when another process has the existing item open and it
/// cannot be renamed, it fails without showing the shell's retry UI (if it is in use, the holder
/// is named; #1348).
///
/// The deletion of the set-aside item and the deletion that removes the link created in the
/// rollback also do not elevate, for the same reason (#2368). Both use
/// [`delete_permanently_without_elevation`]. The normal permanent deletion retries an item left
/// by an access denial with the shell's elevation prompt (UAC), but approving cannot make the link
/// creatable, so it is meaningless here. The first pass (through the shell) is the same, so a
/// reparse point deletes only the link itself, and naming the holder when it is in use does not
/// change.
///
/// [`rename_without_elevation`]: crate::domain::file_system::WritableFileSystem::rename_without_elevation
/// [`delete_permanently_without_elevation`]: crate::domain::file_system::WritableFileSystem::delete_permanently_without_elevation
#[allow(clippy::too_many_arguments)]
fn replace_existing_with_link(
    w: &dyn crate::domain::file_system::WritableFileSystem,
    dest_fs: &dyn FileSystem,
    dest_dir: &std::path::Path,
    dest_name: &str,
    existing: &std::path::Path,
    existing_is_plain_dir: bool,
    target: &std::path::Path,
    kind: crate::domain::link::LinkKind,
) -> Result<LinkPlaced, (AppError, Option<(PathBuf, LinkIdentity)>)> {
    let backup_name = resolve_unique_name(&format!("{dest_name}.replaced"), |n| {
        name_exists(dest_fs, dest_dir, n)
    });
    w.rename_without_elevation(existing, &backup_name)
        .map_err(|e| (e, None))?;
    let backup = crate::domain::fs_boundary_path::join_child(dest_dir, &backup_name);
    // Put the set-aside item back under its original name and decide the error returned to the
    // user. If it cannot be put back, attach to `cause` the name under which the existing item
    // remains.
    let restore = |why: &str, cause: AppError| -> AppError {
        match w.rename_without_elevation(&backup, dest_name) {
            Ok(()) => cause,
            Err(e) => {
                log::error!(
                    "cannot roll back the replacement for link creation ({why}): could not put {} back as {}: {e} (original failure: {cause})",
                    backup.display(),
                    dest_name
                );
                AppError::LinkReplaceKeptAside {
                    name: dest_name.to_string(),
                    kept_as: backup_name.clone(),
                    cause: std::sync::Arc::new(cause),
                    link_left: None,
                }
            }
        }
    };

    let link = match w.create_link(dest_dir, dest_name, target, kind) {
        Ok(link) => link,
        Err(e) => return Err((restore("link creation failed", e), None)),
    };
    // The record used to check, when the link could not be deleted in the rollback, whether what is
    // at the original name is this link itself (#2362). `None` if it could not be taken (cannot
    // match = treated as undecidable). It is also used for the re-matching at Undo time, so it is
    // returned on success as well (#2369).
    let created = dest_fs
        .get_item(&link)
        .ok()
        .as_ref()
        .and_then(LinkIdentity::of);

    let removed = if existing_is_plain_dir {
        match w.remove_empty_dir(&backup) {
            Ok(EmptyDirRemoval::Removed) => Ok(()),
            Ok(EmptyDirRemoval::Unsupported) => Err(AppError::Io(
                ErrorDetail::key("error-detail-fs-no-link-over-folder")
                    .into_io(std::io::ErrorKind::Unsupported),
            )),
            Err(e) => Err(e),
        }
    } else {
        w.delete_permanently_without_elevation(std::slice::from_ref(&backup))
    };
    if let Err(e) = removed {
        let link_removal_error = match w
            .delete_permanently_without_elevation(std::slice::from_ref(&link))
        {
            Ok(()) => None,
            Err(undo_err) => {
                log::error!(
                    "cannot roll back the replacement for link creation (the existing item could not be deleted): could not delete the created link {}: {undo_err}",
                    link.display()
                );
                Some(undo_err)
            }
        };
        let mut err = restore("the existing item could not be deleted", e);
        // If it could be put back, what is at that name is the existing item, so putting it in as a
        // link would make Undo send the existing item to the Recycle Bin. Only when it could not be
        // put back, check whether what is there is the created link itself.
        let presence = if link_removal_error.is_some()
            && matches!(err, AppError::LinkReplaceKeptAside { .. })
        {
            Some(link_presence(dest_fs, &link, created.as_ref()))
        } else {
            None
        };
        // Even when undecidable, put it in if the record exists (it is re-matched at Undo time;
        // #2369). If there is no record, do not put it in.
        let survivor = match (presence, created) {
            (Some(LinkPresence::InPlace | LinkPresence::Unknown), Some(identity)) => {
                Some((link, identity))
            }
            _ => None,
        };
        // The remaining link is put in the results, so the message also states that what is at the
        // original name is the created link (or, if undecidable, "possibly remaining") and the
        // reason it could not be deleted (#2365 / #2369). When it is not put in, it is not added.
        // Whether it can be deleted by Undo is decided by whether this is a Redo (the failure of a
        // Redo is not put in the history), so the caller fixes `undoable` (#2380).
        if survivor.is_some()
            && let (AppError::LinkReplaceKeptAside { link_left, .. }, Some(undo_err)) =
                (&mut err, link_removal_error)
        {
            *link_left = Some(crate::domain::error::LeftLink {
                cause: std::sync::Arc::new(undo_err),
                undoable: true,
                confirmed: presence == Some(LinkPresence::InPlace),
            });
        }
        return Err((err, survivor));
    }
    Ok((link, created))
}

/// Whether the link whose removal failed in the rollback still remains at the original name
/// (#2362 / #2369).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkPresence {
    /// There is an item that matches the record taken right after creation (the created link
    /// itself).
    InPlace,
    /// It is certainly absent, or it has been swapped for a different item.
    Gone,
    /// Cannot be decided (the query itself failed, or there is no record).
    Unknown,
}

/// Checks whether the link whose removal failed in the rollback remains at the original name
/// (#2362 / #2369).
///
/// **An `Err` from the deletion does not prove "it has not vanished"** (a shell failure is
/// returned before the check of what remains; `crud::run_delete_into`). If an item that another
/// process created under the same name after it vanished were put in, Undo would send it to the
/// Recycle Bin (Undo does not re-match the recorded path). So `created`, the record taken right
/// after creation, is matched against the current item with [`LinkIdentity::matches`]:
///
/// - The same item → [`LinkPresence::InPlace`].
/// - Certainly absent (`PathNotFound`) or a different item → [`LinkPresence::Gone`].
/// - The query itself failed, or there is no record (the current item cannot be matched) →
///   [`LinkPresence::Unknown`]. If the record exists, the caller leaves it to the re-matching at
///   Undo time and puts it in the results (#2369).
fn link_presence(
    dest_fs: &dyn FileSystem,
    link: &std::path::Path,
    created: Option<&LinkIdentity>,
) -> LinkPresence {
    let now = match dest_fs.get_item(link) {
        Ok(now) => now,
        Err(e) => {
            if matches!(e.root_cause(), AppError::PathNotFound(_)) {
                return LinkPresence::Gone;
            }
            log::warn!(
                "failed to query the link left by the rollback (cannot tell whether it remains): {}: {e}",
                link.display()
            );
            return LinkPresence::Unknown;
        }
    };
    match created {
        Some(created) if created.matches(&now) => LinkPresence::InPlace,
        Some(_) => LinkPresence::Gone,
        None => LinkPresence::Unknown,
    }
}

/// Creates the destination folder `dest_dir` with its parents when it is certainly absent — link
/// creation (#3097) and the streaming arm of copy / move (#3098).
///
/// Only [`AppError::PathNotFound`] ("certainly absent") leads to the creation. An existing item,
/// or a lookup that cannot decide, is left to the write that follows as before, so an existing
/// destination gets no extra write. A destination with no parent or no name (a drive root, the
/// root of an archive) is not created, and neither is a folder inside an archive (the archive FS
/// reports a missing entry as `ArchiveError`, not `PathNotFound`). The parents come from the FS's
/// `create_dir` (the local FS creates them; `crud::create_dir`).
///
/// The path `create_dir` returns is not used: the caller goes on writing to `dest_dir` as given,
/// which assumes a path-based FS. On an ID-based FS a typed path that does not exist has no id to
/// write under in the first place, so the write after this fails as it did before.
///
/// The native arm of copy / move does not come here: the local FS creates a missing destination
/// itself before handing the transfer to the shell (`transfer::copy_items`).
pub(super) fn ensure_dest_dir_if_absent(
    dest_fs: &dyn FileSystem,
    dest_dir: &std::path::Path,
) -> Result<(), AppError> {
    // Matched without `root_cause()` on purpose: only a measured absence counts, and a wrapped
    // (`Unresolved`) lookup is not a measurement, so it is left to the write as undecided.
    if !matches!(dest_fs.get_item(dest_dir), Err(AppError::PathNotFound(_))) {
        return Ok(());
    }
    let (Some(parent), Some(name)) = (dest_dir.parent(), dest_dir.file_name()) else {
        return Ok(());
    };
    let Some(w) = dest_fs.as_writable() else {
        return Err(unsupported_write_err());
    };
    match w.create_dir(parent, &name.to_string_lossy(), None) {
        Ok(_) => Ok(()),
        // Another process created it between the lookup and the creation.
        Err(AppError::AlreadyExists(_)) => Ok(()),
        Err(e) => Err(e),
    }
}

/// A job that creates links (symbolic links / hard links / junctions) (#1342).
///
/// The results are written **regardless of success or failure** (it relies on the contract that
/// `run_job` takes out `ctx.transfer_undo` regardless of the return value of `execute`. The reason
/// is the same as for [`BatchRenameJob`] — even on a mid-way failure the links created so far
/// really exist, so unless they are handed to the Undo infrastructure they can no longer be
/// canceled).
///
/// Overwrite replaces only when the existing item is a file, a link (reparse point) or an empty
/// folder, and makes a folder with contents fail (the tree is not deleted). The replacement is
/// done by [`replace_existing_with_link`] in an **order that does not lose the existing item even
/// if the creation fails**, and a request to replace the link target itself is refused with
/// [`AppError::LinkReplacesSource`].
///
/// A destination folder that does not exist is created with its parents, as copy / move and
/// extraction do and as the destination dialogs promise (#3097). Undo removes only the links; the
/// created folder stays, as it does after undoing a copy into a new folder.
pub struct CreateLinksJob {
    pub items: Vec<TransferSource>,
    pub dest_dir: PathBuf,
    pub dest_fs: Arc<dyn FileSystem>,
    pub mode: crate::domain::link::LinkMode,
    pub unattended: Option<UnattendedPolicy>,
    pub timestamp_tolerance: TimestampTolerance,
    /// Whether the results of a failed run (the links that could be created, and the links left by
    /// the rollback) are put in the Undo history (#2365). A normal creation is put in
    /// (`undo_controller::build_link_record`). A Redo is not — a failed Redo only returns the record
    /// to the redo side (`split_history_outcome`). If the remaining link were announced as
    /// "removable with Undo" even though it is not put in, Undo would do nothing or cancel a
    /// different operation.
    pub failure_recorded_for_undo: bool,
}

impl FileJob for CreateLinksJob {
    fn op_type(&self) -> usize {
        file_op::CREATE_LINKS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.dest_fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        if !w.supports_link_creation() {
            return Err(unsupported_link_err());
        }

        let mut conflict = ConflictResolver::for_policy(
            ctx.ui,
            self.items.len() > 1,
            self.unattended,
            self.timestamp_tolerance,
        );

        let total = self.items.len();
        let mut created: Vec<(PathBuf, PathBuf)> = Vec::new();
        // The record of each created link taken right after creation (#2369). A link for which it
        // could not be taken has no key.
        let mut identities: std::collections::HashMap<PathBuf, LinkIdentity> =
            std::collections::HashMap::new();
        let mut overwrote = false;
        // The paths of the links whose replacement succeeded (#2380).
        let mut overwritten: Vec<PathBuf> = Vec::new();
        let mut error = None;
        // Whether the destination folder has been checked (and created if missing) (#3097). It is
        // done right before the first fresh link rather than up front, so that a run that stops on
        // its first source, or is cancelled, leaves no empty folder behind.
        let mut dest_ensured = false;

        for (i, item) in self.items.iter().enumerate() {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                error = Some(AppError::OperationCancelled);
                break;
            }
            report_named_item_progress(ctx, total, i, item.name.clone());

            let dest_name: &str = item.dest_name.as_deref().unwrap_or(&item.name);

            let source_item = match item.fs.get_item(&item.path) {
                Ok(fi) => fi,
                Err(e) => {
                    error = Some(e);
                    break;
                }
            };
            let is_dir = source_item.is_dir();

            let placement = if name_exists(self.dest_fs.as_ref(), &self.dest_dir, dest_name) {
                let existing =
                    crate::domain::fs_boundary_path::join_child(&self.dest_dir, dest_name);
                let dest_item = self.dest_fs.get_item(&existing).ok();
                let info = if conflict.needs_conflict_info() {
                    let source = ConflictSide::of(&source_item);
                    let dest = dest_item.as_ref().map(ConflictSide::of).unwrap_or_default();
                    let info = ConflictInfo::new(dest_name, source, dest);
                    match &dest_item {
                        Some(fi) => info.with_dest_name(fi.name.clone()),
                        None => info,
                    }
                } else {
                    ConflictInfo::named(dest_name)
                };
                match conflict.resolve(&info) {
                    ConflictResolution::Overwrite => {
                        // **Do not replace the link target itself** (PR#2095 review P1). The initial
                        // destination of a single pane is the source's own folder, so choosing
                        // "Overwrite" at the default makes `existing` the selection source — for a
                        // hard link the original is deleted and the creation fails, and for a
                        // symbolic link the original turns into a self-referencing link. The
                        // identification of names is left to the FS (`canonicalize_path` brings
                        // them to the actual spelling).
                        let same_fs = is_same_filesystem(item.fs.as_ref(), self.dest_fs.as_ref());
                        if same_fs
                            && self.dest_fs.canonicalize_path(&existing)
                                == item.fs.canonicalize_path(&item.path)
                        {
                            error = Some(AppError::LinkReplacesSource(dest_name.to_string()));
                            break;
                        }
                        LinkPlacement::Replace {
                            existing,
                            existing_is_plain_dir: dest_item
                                .as_ref()
                                .is_some_and(|fi| fi.is_dir() && !fi.is_reparse_point()),
                        }
                    }
                    ConflictResolution::KeepBoth => {
                        LinkPlacement::Fresh(resolve_duplicate_name(dest_name, |n| {
                            name_exists(self.dest_fs.as_ref(), &self.dest_dir, n)
                        }))
                    }
                    ConflictResolution::Skip => continue,
                    ConflictResolution::Cancel => {
                        error = Some(AppError::OperationCancelled);
                        break;
                    }
                }
            } else {
                LinkPlacement::Fresh(dest_name.to_string())
            };

            let kind = self.mode.kind_for(is_dir);
            let outcome = match placement {
                LinkPlacement::Fresh(link_name) => {
                    if !dest_ensured {
                        if let Err(e) =
                            ensure_dest_dir_if_absent(self.dest_fs.as_ref(), &self.dest_dir)
                        {
                            error = Some(e);
                            break;
                        }
                        dest_ensured = true;
                    }
                    w.create_link(&self.dest_dir, &link_name, &item.path, kind)
                }
                .map(|link| {
                    let identity = self
                        .dest_fs
                        .get_item(&link)
                        .ok()
                        .as_ref()
                        .and_then(LinkIdentity::of);
                    (link, identity)
                }),
                LinkPlacement::Replace {
                    existing,
                    existing_is_plain_dir,
                } => {
                    match replace_existing_with_link(
                        w,
                        self.dest_fs.as_ref(),
                        &self.dest_dir,
                        dest_name,
                        &existing,
                        existing_is_plain_dir,
                        &item.path,
                        kind,
                    ) {
                        // Count it as "overwrote" only when the replacement succeeded. On a failed
                        // run the existing item is left under its original name (or the temporary
                        // name if it could not be put back), so nothing has been lost.
                        Ok(placed) => {
                            overwrote = true;
                            // If what was replaced is a link that this job itself created (two
                            // sources of the same name were selected), only something it made
                            // itself was lost, and deleting the link now in place restores the
                            // original state. It is not counted as an overwrite that cannot be
                            // undone (#2380). A same name with a different spelling (case) does
                            // not match, so it is counted as an overwrite = tips toward the side
                            // that does not cancel.
                            if !created.iter().any(|(_, link)| *link == placed.0) {
                                overwritten.push(placed.0.clone());
                            }
                            Ok(placed)
                        }
                        // A link left because it could not be deleted in the rollback really
                        // exists, so even on failure it is put in the results so that Undo can
                        // delete it (#2362).
                        Err((mut e, survivor)) => {
                            // If a replacement under the same name succeeded earlier, that path
                            // is removed from the history (`build_link_record`), so the remaining
                            // link cannot be deleted by Undo either.
                            let mut recorded = self.failure_recorded_for_undo;
                            if let Some((link, identity)) = survivor {
                                recorded &= !overwritten.contains(&link);
                                identities.insert(link.clone(), identity);
                                created.push((item.path.clone(), link));
                            }
                            // The remaining link goes into the history separately from a replaced
                            // link of a different name (`build_link_record` removes only the
                            // replaced ones; #2380). The failure of a Redo is not put in the Undo
                            // history in the first place, so the message does not promise that it
                            // can be "removed with Undo" (#2365, self-review M1 / PR#2378 P2).
                            if !recorded
                                && let AppError::LinkReplaceKeptAside {
                                    link_left: Some(left),
                                    ..
                                } = &mut e
                            {
                                left.undoable = false;
                            }
                            Err(e)
                        }
                    }
                }
            };
            match outcome {
                Ok((link, identity)) => {
                    // Do not leave the record of the link at the same path (this job's own link,
                    // replaced by a source of the same name). If an old record remained when the
                    // new one could not be taken, the Undo matching would judge the link now in
                    // place as "swapped" and drop it from the history without deleting it (#2380,
                    // PR#2400 P2).
                    match identity {
                        Some(identity) => identities.insert(link.clone(), identity),
                        None => identities.remove(&link),
                    };
                    created.push((item.path.clone(), link));
                }
                Err(e) => {
                    error = Some(e);
                    break;
                }
            }
        }

        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: super::LinkUndoFacts {
                identities,
                settled: Vec::new(),
                overwritten,
            },
            items: created,
            clean: error.is_none() && !overwrote,
            overwrote,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        });

        match error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        transfer_subjects(&self.items, Some(&self.dest_dir))
    }
}

pub struct RenameJob {
    pub target: PathBuf,
    pub new_name: String,
    /// The tagged files below [`target`](Self::target) that the job asks about before the rename
    /// (#3476). Those that are certainly absent go to [`TransferUndoInfo::gone_sources`].
    pub probe_sources: Vec<super::SourceProbe>,
    /// What the new name is (the Undo restores via `RestoreName`; #2366).
    pub intent: crate::domain::file_system::RenameIntent,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for RenameJob {
    fn op_type(&self) -> usize {
        file_op::RENAME
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        let gone = gone_before_rename(&self.probe_sources, [&self.target], &self.fs, ctx)?;
        // Run it as a single-item `rename_batch` and, if the FS knows the actual destination,
        // receive it (#2353). For collision avoidance the shell on the local FS may append
        // `b (2).txt`, and an Undo by the planned name would rename someone else's file that it
        // collided with. The default implementation merely calls `rename` and the behavior is the
        // same.
        let outcome = w.rename_batch(
            &[(self.target.clone(), self.new_name.clone())],
            self.intent,
            self.hwnd,
            None,
            None,
        );
        // If the FS does not know the actual destination, do not put it in (do not build the
        // planned path here; the UI side uses the planned value). Only the files that were gone
        // are noted then (#3476), and the planned path serves to look for them.
        let is_renamed = outcome.renamed.contains(&0);
        let actual = outcome.actual_paths.get(&0).filter(|_| is_renamed);
        let gone_sources = if is_renamed {
            let renamed = [match actual {
                Some(actual) => Renamed::as_reported(&self.target, actual),
                None => Renamed::as_planned(&self.target, &self.new_name),
            }];
            gone_after_rename(gone, &self.probe_sources, &renamed, &self.fs, ctx)
        } else {
            Vec::new()
        };
        if actual.is_some() || !gone_sources.is_empty() {
            *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
                virtual_trash_fs: None,
                trash_gone: Vec::new(),
                removed_sources: Default::default(),
                ensured_dirs: Default::default(),
                virtual_trashed: Vec::new(),
                links: Default::default(),
                items: actual
                    .map(|actual| (self.target.clone(), actual.clone()))
                    .into_iter()
                    .collect(),
                clean: outcome.error.is_none(),
                overwrote: false,
                overwritten: Vec::new(),
                move_source_retained: false,
                changed_any: false,
                deleted_paths: Vec::new(),
                deleted_src_fs: Vec::new(),
                acl_snapshots: Vec::new(),
                descended_placements: std::collections::HashMap::new(),
                descendant_items: Default::default(),
                retained_sources: Default::default(),
                item_src_fs: Vec::new(),
                unarrived: Vec::new(),
                exact_sent_dirs: Default::default(),
                arrived_names: Default::default(),
                partly_arrived: Vec::new(),
                merged_arrivals: Vec::new(),
                renamed_below: Default::default(),
                gone_sources,
            });
        }
        match outcome.error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        // The job does not hold the display name from before the rename, so the new name is used
        // for `name`.
        let to = renamed_path(&self.target, &self.new_name);
        Some(OperationSubjects::new(
            [SubjectItem::renamed(
                self.new_name.clone(),
                &self.target,
                &to,
            )],
            None,
        ))
    }
}

/// Runs a batch rename as a single job (#934, parent #43). The executable (`Ok`) items of the
/// [`RenamePlan`] computed beforehand are renamed together with [`batch_rename::apply_plan`], and
/// on partial failure the part that could be renamed is kept (#544; no automatic rollback).
/// Whether it stops at a failure or continues with the rest depends on the FS — locally it is a
/// single shell operation, and if the user skips, the rest continues (#2346).
///
/// The recording of "1 batch = 1 operation" on the Undo stack is handled by the caller (the dialog,
/// #935), which reuses the inverse-operation list of [`batch_rename::apply_plan`], so this job
/// sticks to execution only (it puts only success or failure in the completion notification).
pub struct BatchRenameJob {
    pub plan: crate::application::batch_rename::RenamePlan,
    /// The tagged files below the items of [`plan`](Self::plan) that the job asks about before the
    /// rename, as [`RenameJob::probe_sources`] (#3476).
    pub probe_sources: Vec<super::SourceProbe>,
    /// What the new name is (the Undo restores via `RestoreName`; #2366).
    pub intent: crate::domain::file_system::RenameIntent,
    pub fs: Arc<dyn FileSystem>,
    /// The parent window of the elevation prompt (the shell's "Administrator permission is
    /// required") (#2346).
    pub hwnd: Option<isize>,
}

impl FileJob for BatchRenameJob {
    fn op_type(&self) -> usize {
        file_op::BATCH_RENAME
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let gone = gone_before_rename(
            &self.probe_sources,
            self.plan.applicable().map(|e| &e.old_path),
            &self.fs,
            ctx,
        )?;
        // Unless progress is notified, the progress dialog is not created and the cancel button on
        // it does not appear either (= a batch rename of a large number of items cannot be
        // interrupted), so always pass ctx.progress.
        let outcome = crate::application::batch_rename::apply_plan(
            &self.fs,
            &self.plan,
            self.intent,
            self.hwnd,
            Some(ctx.cancellation_token),
            Some(ctx.progress),
        );
        let renamed: Vec<(PathBuf, PathBuf)> = outcome
            .undo
            .entries
            .iter()
            .map(|e| (e.old_path.clone(), e.new_path.clone()))
            .collect();
        let planned: std::collections::HashMap<&Path, &Path> = self
            .plan
            .applicable()
            .map(|e| (e.old_path.as_path(), e.new_path.as_path()))
            .collect();
        let landed: Vec<Renamed> = outcome
            .undo
            .entries
            .iter()
            .map(|e| match planned.get(e.old_path.as_path()) {
                Some(planned) if *planned == e.new_path => {
                    Renamed::as_planned(&e.old_path, &e.new_name)
                }
                _ => Renamed::as_reported(&e.old_path, &e.new_path),
            })
            .collect();
        let gone_sources = gone_after_rename(gone, &self.probe_sources, &landed, &self.fs, ctx);
        // Carry the `(old path, new path)` pairs that were actually renamed to the Undo
        // infrastructure (#935). The point is to write them out **regardless of success or
        // failure**, so that on a mid-way cancel or a partial failure the successful part can be
        // canceled as one batch. Without this, a half-renamed state would not remain in the
        // history, and the next Undo would cancel "the operation before that one" (a break in
        // strict reverse order).
        //
        // This relies on the contract that `run_job` does `take()` on `ctx.transfer_undo`
        // regardless of the return value of `execute` and puts it in the completion notification
        // (the same reason copy/move run `undo.finish()` before the `?`). Changing this to "carry
        // only on success" would also break this job's cancellation handling at the same time.
        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: renamed,
            clean: outcome.error.is_none(),
            // A rename does not overwrite (collisions are already excluded by the plan) and has
            // nothing to do with a source remaining after a move.
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources,
        });
        match outcome.error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .plan
            .applicable()
            .map(|e| SubjectItem::renamed(e.old_name.clone(), &e.old_path, &e.new_path));
        Some(OperationSubjects::new(items, None))
    }
}

/// Folds the outcome of a bulk-change job (attributes / timestamps) into a single error
/// (#2668 / #2672).
///
/// `failures` is `(display name, error)`. `untried` holds the display names of the items that were
/// not tried because the connection was lost, and they are appended to the end of the names as
/// items that could not be changed (they are not included in the cause-identity `mixed`). `wrap`
/// builds the aggregate error from `(names, cause, mixed)`.
pub(super) fn bulk_change_result(
    single: bool,
    mut failures: Vec<(String, AppError)>,
    untried: Vec<String>,
    cancelled: bool,
    wrap: fn(String, Arc<AppError>, bool) -> AppError,
) -> Result<(), AppError> {
    // Failures take priority. Items left unprocessed by a cancellation are the result of the
    // user's own action, so they are not reported. If there is only one target, the user already
    // knows which item it is, so the original error (and its original severity) is returned
    // without wrapping. The list of names is needed only for multiple targets.
    if single && let Some((_, e)) = failures.pop() {
        return Err(e);
    }
    if !failures.is_empty() {
        // Compare the identity of the cause by the content after substitution. With `message_key`
        // alone, `Io` errors with different OS codes (vanished / in use) would be folded into one
        // sentence as the same cause.
        let first = failures[0].1.as_detail();
        let mixed = failures.iter().any(|(_, e)| e.as_detail() != first);
        let names = crate::domain::error::summarize_names(
            failures
                .iter()
                .map(|(n, _)| n.clone())
                .chain(untried.iter().cloned()),
        );
        let cause = failures.remove(0).1;
        return Err(wrap(names, Arc::new(cause), mixed));
    }
    if cancelled {
        return Err(AppError::OperationCancelled);
    }
    Ok(())
}

/// Uses the last element of the path as the display name (the whole path if there is none). On
/// flat-ID cloud paths the last element is the ID, so a route that can carry a display name uses
/// that instead.
fn path_display_name(p: &std::path::Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

/// A job that changes the attributes of multiple targets in bulk (#939).
///
/// Each `(path, attribute value, mask)` means "of that path's attributes, set only the bits of
/// `mask` to the attribute value". The bits outside `mask` keep the actual attributes at the time
/// of application — so that even if the values in the list or in the Undo record are stale, the
/// compression and encryption that the operation did not touch are not dragged in (#1464). Undo /
/// Redo also call the same job with only the bits that operation changed as the mask.
///
/// Items that fail are skipped, the job continues, and the failures are aggregated and returned
/// (#2668). Undo covers only the part that could be applied.
pub struct ChangeAttributesJob {
    pub entries: Vec<(PathBuf, u32, u32)>,
    pub fs: Arc<dyn FileSystem>,
}

impl FileJob for ChangeAttributesJob {
    fn op_type(&self) -> usize {
        file_op::CHANGE_ATTRIBUTES
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        let total = self.entries.len();
        let mut applied: Vec<PathBuf> = Vec::new();
        let mut failures: Vec<(String, AppError)> = Vec::new();
        let mut cancelled = false;
        for (i, (path, attributes, mask)) in self.entries.iter().enumerate() {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                cancelled = true;
                break;
            }
            report_item_progress(ctx, total, i, path);
            match w.set_attributes_masked(path, *attributes, *mask) {
                Ok(()) => applied.push(path.clone()),
                Err(e) => failures.push((path_display_name(path), e)),
            }
        }
        write_applied_subset(ctx, applied, failures.is_empty() && !cancelled);
        bulk_change_result(
            self.entries.len() == 1,
            failures,
            Vec::new(),
            cancelled,
            |names, cause, mixed| AppError::AttributesNotChanged {
                names,
                cause,
                mixed,
            },
        )
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .entries
            .iter()
            .map(|(path, _, _)| SubjectItem::named_by_path(path));
        Some(OperationSubjects::new(items, None))
    }
}

/// A job that deletes the `Zone.Identifier` (Mark of the Web) of the selected items in bulk
/// (#1373).
pub struct UnblockJob {
    /// The starting points that the submitting side took from the selection. A file is itself; a
    /// folder is recursed into its descendants.
    pub roots: Vec<PathBuf>,
    pub fs: Arc<dyn FileSystem>,
    /// The number of streams actually deleted (the count of times `remove_zone_identifier` returned
    /// `Ok(true)`).
    pub removed: Arc<std::sync::atomic::AtomicUsize>,
}

impl UnblockJob {
    /// Scans under `dir` depth-first and pushes the target paths into `targets` (the same shape as
    /// `ApplyViewPropsJob::walk`). The folder itself is also made a target, but it does not descend
    /// into a folder that is a reparse point (to avoid junction cycles).
    ///
    /// **An enumeration failure (access denied, etc.) is noted in `error`, for a starting point or
    /// for a descendant alike, and the scan continues.** If a failure among the descendants were
    /// silently skipped as `ApplyViewPropsJob::walk` does, the descendants of that branch would not
    /// enter `targets` at all while the job succeeded, and the completion side would show the
    /// success toast "unblocked" — the user could not tell that the `Zone.Identifier` of that
    /// branch remained (PR#2180 review P1). Only a cancellation makes the return value `Err`.
    fn walk(
        &self,
        dir: &std::path::Path,
        ctx: &JobContext,
        targets: &mut Vec<PathBuf>,
        error: &mut Option<AppError>,
    ) -> Result<(), AppError> {
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Err(AppError::OperationCancelled);
        }
        let mut sink = crate::domain::file_system::VecSink::default();
        match self
            .fs
            .list_directory(dir, &mut sink, Some(ctx.cancellation_token))
        {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            // Note the branch that could not be read and continue (the result becomes a failure).
            Err(e) => {
                *error = Some(e);
                return Ok(());
            }
        }
        for item in sink.items {
            if item.file_type == crate::domain::file_system::FileType::ParentDir {
                continue;
            }
            targets.push(item.path.clone());
            // The total is unknown until the scan completes, so show the number found in a single
            // dialog (without an item-count bar) (the same shape as `ApplyViewPropsJob::walk`;
            // revealed with total_items=1 and processed_items>0).
            (ctx.progress)(ProgressInfo {
                total_items: 1,
                processed_items: targets.len(),
                total_bytes: 0,
                processed_bytes: 0,
                current_item_name: crate::fl!("unblock-progress-collecting", count = targets.len()),
                byte_scope: ByteProgressScope::Item,
            });
            // Do not recurse into a reparse point (directory junction / symlink / volume mount
            // point).
            if item.is_dir() && !item.is_reparse_point() {
                self.walk(&item.path, ctx, targets, error)?;
            }
        }
        Ok(())
    }
}

impl FileJob for UnblockJob {
    fn op_type(&self) -> usize {
        file_op::UNBLOCK_ITEMS
    }

    /// The deletion is excluded from Undo (re-creating a `Zone.Identifier` is a pointless
    /// operation), so unlike the attribute/timestamp change jobs it does not call
    /// `write_applied_subset` — "how far it got" for an operation that cannot be rolled back is not
    /// mixed into the Undo history. Even when an error occurs it does not abort, and processes the
    /// collected targets to the end (there is no reason to stop the unblocking of other targets
    /// because of one failure).
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        if !w.supports_zone_identifier_removal() {
            return Err(AppError::Unsupported);
        }

        // 1. Collect: a file is itself; a folder is recursed into its descendants (the folder
        //    itself is also a target).
        //
        // An enumeration failure (access denied, etc.), for a starting point or for a descendant
        // alike, **neither stops the job here nor stays silent**. There are several starting
        // points, and just because one cannot be read there is no reason not to unblock the other
        // starting points or even that folder's own stream (`ApplyViewPropsJob::walk` stops at a
        // failure of the starting point because it has only one). The failure is noted in `error`,
        // the job proceeds to the deletion phase, and returns it as the result (the success toast
        // is not shown). Only a cancellation exits immediately.
        let mut targets: Vec<PathBuf> = Vec::new();
        let mut error = None;
        for root in &self.roots {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                return Err(AppError::OperationCancelled);
            }
            match self.fs.get_item(root) {
                Ok(item) if item.is_dir() => {
                    targets.push(root.clone());
                    if !item.is_reparse_point() {
                        self.walk(root, ctx, &mut targets, &mut error)?;
                    }
                }
                // When `get_item` returns `Err` or the item is a file, only that path is made the
                // target. If it has vanished, the deletion side merely returns `Ok(false)`.
                _ => targets.push(root.clone()),
            }
        }

        // 2. Delete: continue to the end without aborting, and return the last error seen
        //    (including one from the collection phase).
        let total = targets.len();
        for (i, path) in targets.iter().enumerate() {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                error = Some(AppError::OperationCancelled);
                break;
            }
            report_item_progress(ctx, total, i, path);
            match w.remove_zone_identifier(path) {
                Ok(true) => {
                    self.removed
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                Ok(false) => {}
                Err(e) => error = Some(e),
            }
        }
        match error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self.roots.iter().map(|p| SubjectItem::named_by_path(p));
        Some(OperationSubjects::new(items, None))
    }
}

/// The delete job (#563 / #862 / #1757 / #1764).
///
/// # Why each item holds its FS
///
/// A single selection in a cross-aggregated list (`tag://{id}`, #1318) **can span** local and
/// cloud. It receives [`TransferSource`], regroups with [`group_by_src_fs`], and calls the bulk
/// delete per FS — the same shape copy/move took in #1644. A single-FS caller builds it with
/// [`TransferSource::all_from`], so neither the cost nor the number of calls of the conventional
/// route changes.
pub struct DeleteJob {
    /// The deletion targets. Each item holds `(path, display name, source FS)`. The display name is
    /// for the progress dialog (#467). `rel_dir` has no meaning for a deletion (there is no
    /// destination), so it is not looked at.
    pub items: Vec<TransferSource>,
    pub hwnd: Option<isize>,
    /// Whether this is a permanent deletion that does not go through the Recycle Bin (#862). When
    /// true, no means of restoration remains, so the material for restoration (the path inside the
    /// Recycle Bin) is not put in the completion notification — only the mark that "the entity
    /// vanished" is put in, and relying on it an `Opaque` is pushed to the history (#1757 /
    /// #1758).
    pub permanent: bool,
    /// The Virtual Trash policy (#1434). When `Some`, among normal deletions the items for which
    /// the FS declared
    /// [`supports_virtual_trash`](crate::domain::file_system::WritableFileSystem::supports_virtual_trash)
    /// are moved to the local set-aside folder, neither to the shell's Recycle Bin nor permanently
    /// deleted. **It does not apply to a permanent deletion (`permanent`)** — an operation the user
    /// chose with "it need not be restorable".
    pub virtual_trash: Option<crate::domain::virtual_trash::VirtualTrashPolicy>,
}

/// Splits the group's items into "those set aside to the Virtual Trash" and "those deleted as
/// before" (#1434). What is under the set-aside folder is not set aside (in portable use, when
/// the set-aside destination is on removable media, deleting the contents of the set-aside
/// folder would set them aside nested into itself). With `policy` `None` nothing is set aside.
///
/// Shared by [`DeleteJob`] and [`SyncApplyJob`] (#3072).
fn split_virtual(
    policy: Option<&crate::domain::virtual_trash::VirtualTrashPolicy>,
    writable: &dyn crate::domain::file_system::WritableFileSystem,
    paths: Vec<PathBuf>,
    names: Vec<String>,
) -> (Vec<PathBuf>, Vec<String>, Vec<PathBuf>, Vec<String>) {
    let Some(policy) = policy else {
        return (Vec::new(), Vec::new(), paths, names);
    };
    let (mut vp, mut vn, mut rp, mut rn) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (path, name) in paths.into_iter().zip(names) {
        // Neither what is under the set-aside folder nor its ancestors are set aside. Setting
        // an ancestor aside would try to carry the set-aside folder itself into its own
        // subtree (when the exe's folder is deleted in portable use).
        if writable.supports_virtual_trash(&path)
            && !crate::domain::virtual_trash::is_under_root(&path, &policy.root)
            && !crate::domain::virtual_trash::is_under_root(&policy.root, &path)
        {
            vp.push(path);
            vn.push(name);
        } else {
            rp.push(path);
            rn.push(name);
        }
    }
    (vp, vn, rp, rn)
}

impl FileJob for DeleteJob {
    fn op_type(&self) -> usize {
        file_op::DELETE_ITEMS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // The deletion is regrouped and called per FS, but **neither success/failure nor the
        // results are closed per group**. Even if it fails midway, what was deleted up to that point
        // is gone — exiting early with `?` would leave the results out of the history, and the `Z`
        // right after would cancel the unrelated previous operation (#1720 / #1758). The loop is run
        // in a closure that closes over the mutable borrow, and the result is captured before being
        // written.
        //
        // The FS boundary's `delete_items` has the contract "all items if `Ok`" and **cannot express
        // a partial failure within a group**. That is why `delete_items_partial`, which carries the
        // results, is called (#1764).
        //
        // `trashed` and `changed_any` have different roles (#1757):
        //
        // - `trashed` … **the material for restoration**. Only a local FS that can capture the path
        //   inside the Recycle Bin returns it.
        // - `deleted` … **the identity of what vanished**. It is filled even for a deletion that has
        //   no material, and the history narrowing and the tag following read it.
        // - `changed_any` … **the mark of a real change**. It is set even for a real change whose
        //   identity cannot be named. If "did it vanish" were measured by the number captured, a
        //   successful cloud deletion would turn into "nothing happened".
        let mut trashed: Vec<(PathBuf, PathBuf)> = Vec::new();
        // The `(original path, set-aside destination)` pairs set aside to the Virtual Trash
        // (#1434). The slot is separate from `trashed` because the way to restore differs (that one
        // is the shell's `undelete`; this one is a restoring transfer from the set-aside
        // destination).
        let mut virtual_trashed: Vec<(PathBuf, PathBuf)> = Vec::new();
        let virtual_trash_fs = self
            .virtual_trash
            .as_ref()
            .filter(|_| !self.permanent)
            .map(|p| super::SourceFs(p.local_fs.clone()));
        let mut deleted_paths: Vec<PathBuf> = Vec::new();
        // The source FS of each entry, in the same order and count as `deleted_paths` (#2073).
        let mut deleted_src_fs: Vec<super::SourceFs> = Vec::new();
        let mut changed_any = false;
        let groups = group_by_src_fs(&self.items);
        // If there are several source FSs, the inverse operation (`restore_items`) cannot be thrown
        // at a single FS. The decision also exists on the submitting side
        // (`PendingDelete::from_sources`), but it is tipped twice (handled the same as
        // `TransferUndoAccumulator::note_src_fs_count`). **The number captured is not looked at** —
        // since it became a form that records only the results, missed items are absorbed not here
        // but by the reconciliation in `build_delete_record` (#1764).
        let clean = groups.len() == 1;
        let result = (|| -> Result<(), AppError> {
            for group in groups {
                let fs = group.fs.clone();
                // A deletion has no destination, so there is no destination name either (#1479).
                let (paths, names, _) = group.split();
                let Some(writable) = fs.as_writable() else {
                    return Err(unsupported_write_err());
                };
                let (vpaths, vnames, paths, names) = split_virtual(
                    self.virtual_trash.as_ref().filter(|_| !self.permanent),
                    writable,
                    paths,
                    names,
                );
                if let Some(policy) = self.virtual_trash.as_ref()
                    && !vpaths.is_empty()
                {
                    let (outcome, vresult) = super::virtual_trash_jobs::trash_into_virtual(
                        ctx, policy, &fs, &vpaths, &vnames, self.hwnd,
                    );
                    // A partially deleted folder (some of its descendants vanished) is also a real
                    // change. It does not go into the record, but it must not be allowed to skip
                    // over the history (a pillar of #1757).
                    changed_any |= !outcome.trashed.is_empty() || outcome.partial;
                    for (src, _) in &outcome.trashed {
                        deleted_paths.push(src.clone());
                        deleted_src_fs.push(super::SourceFs(fs.clone()));
                    }
                    virtual_trashed.extend(outcome.trashed);
                    vresult?;
                }
                if paths.is_empty() {
                    continue;
                }
                let (outcome, group_result) = if self.permanent {
                    // Permanent deletion (#862). No path inside the Recycle Bin is produced, so
                    // there is no material for restoration, and the caller (the UI) does not
                    // register an Undo context either. **Even when something is lost, the fact
                    // that it was "lost" is recorded** (a pillar of #1757 / #541).
                    writable.delete_items_permanently_partial(
                        &paths,
                        Some(&names),
                        self.hwnd,
                        Some(ctx.progress),
                        Some(ctx.cancellation_token),
                    )
                } else {
                    writable.delete_items_partial(
                        &paths,
                        Some(&names),
                        self.hwnd,
                        Some(ctx.progress),
                        Some(ctx.cancellation_token),
                    )
                };
                changed_any |= outcome.deleted_any;
                deleted_src_fs.extend(std::iter::repeat_n(
                    super::SourceFs(fs.clone()),
                    outcome.deleted.len(),
                ));
                deleted_paths.extend(outcome.deleted);
                trashed.extend(outcome.trashed.into_iter().map(|t| (t.src, t.trash)));
                group_result?;
            }
            Ok(())
        })();
        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            links: Default::default(),
            item_src_fs: Vec::new(),
            items: trashed,
            clean,
            // A delete has neither an overwrite nor a source remaining after a move (#544).
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any,
            deleted_paths,
            deleted_src_fs,
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            virtual_trash_fs: virtual_trash_fs.filter(|_| !virtual_trashed.is_empty()),
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed,
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        });
        result
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        transfer_subjects(&self.items, None)
    }
}

/// The Undo of link creation (sends the created links to the Recycle Bin; #2369).
///
/// The op_type is `DELETE_ITEMS`, the same as for a deletion. The entity is "sent to the Recycle
/// Bin and vanishes", which is a deletion itself, and this puts the handling of the completion
/// notification (the history narrowing and the tag following read `deleted_paths`) on top of the
/// existing deletion.
///
/// Before deleting, an item that has a record ([`LinkIdentity`]) is matched against the current
/// item (done on the job side, so it does not block the UI). If it is the same item, it is sent.
/// One that has been swapped for a different item, or is certainly absent, is not deleted and is
/// treated as settled (`links.settled`). One whose query failed is not deleted and is not put in
/// `settled` either (it can be deleted by another Undo after the connection returns). An item
/// without a record is sent without matching (as before), but if it is certainly absent it is
/// treated as settled.
///
/// If the deletion itself fails, that failure is returned (taking priority over the notification of
/// swaps and holds). The held items remain in the record and are matched again at the next Undo,
/// and the items that had been swapped move to the redo side as settled — neither loses state; only
/// this time's message is lost.
pub struct UndoLinksJob {
    pub items: Vec<(PathBuf, Option<LinkIdentity>)>,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for UndoLinksJob {
    fn op_type(&self) -> usize {
        file_op::DELETE_ITEMS
    }

    /// The results are written regardless of success or failure (the same as `DeleteJob`; even if it
    /// fails midway, what was deleted is gone).
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let mut to_delete: Vec<PathBuf> = Vec::new();
        let mut absent: Vec<PathBuf> = Vec::new();
        let mut replaced: Vec<PathBuf> = Vec::new();
        let mut held: Vec<PathBuf> = Vec::new();
        let mut cancelled = false;
        for (i, (link, identity)) in self.items.iter().enumerate() {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                // The rest has not been checked, so it is neither deleted nor treated as settled.
                held.extend(self.items[i..].iter().map(|(p, _)| p.clone()));
                cancelled = true;
                break;
            }
            // Items without a record are queried too. Judging absence does not need the identity,
            // and handing something certainly absent to the deletion ends in failure and does not
            // get settled — the existence check before submission was removed (`target_paths`), so
            // unless it is picked up here the record keeps failing at the head of the undo and can
            // no longer reach older operations (#561).
            match (identity, self.fs.get_item(link)) {
                (_, Err(e)) if matches!(e.root_cause(), AppError::PathNotFound(_)) => {
                    absent.push(link.clone());
                }
                // Without a record it cannot be matched, so it is sent as before (a query failure is
                // also left to the deletion to judge).
                (None, _) => to_delete.push(link.clone()),
                (Some(identity), Ok(now)) if identity.matches(&now) => {
                    to_delete.push(link.clone());
                }
                (Some(_), Ok(_)) => replaced.push(link.clone()),
                (Some(_), Err(e)) => {
                    log::warn!(
                        "Undo of links: the query failed, so it is left without deleting: {}: {e}",
                        link.display()
                    );
                    held.push(link.clone());
                }
            }
        }

        let mut trashed: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut deleted_paths: Vec<PathBuf> = Vec::new();
        let mut deleted_src_fs: Vec<super::SourceFs> = Vec::new();
        let mut changed_any = false;
        let mut delete_result: Result<(), AppError> = Ok(());
        if !to_delete.is_empty() {
            if let Some(writable) = self.fs.as_writable() {
                let names: Vec<String> = to_delete.iter().map(|p| item_file_name(p)).collect();
                let (outcome, result) = writable.delete_items_partial(
                    &to_delete,
                    Some(&names),
                    self.hwnd,
                    Some(ctx.progress),
                    Some(ctx.cancellation_token),
                );
                changed_any = outcome.deleted_any;
                deleted_src_fs.extend(std::iter::repeat_n(
                    super::SourceFs(self.fs.clone()),
                    outcome.deleted.len(),
                ));
                deleted_paths = outcome.deleted;
                trashed.extend(outcome.trashed.into_iter().map(|t| (t.src, t.trash)));
                delete_result = result;
            } else {
                delete_result = Err(unsupported_write_err());
            }
        }

        let mut settled = deleted_paths.clone();
        settled.extend(absent);
        settled.extend(replaced.iter().cloned());
        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: super::LinkUndoFacts {
                identities: std::collections::HashMap::new(),
                settled,
                overwritten: Vec::new(),
            },
            item_src_fs: Vec::new(),
            items: trashed,
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any,
            deleted_paths,
            deleted_src_fs,
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        });

        delete_result?;
        if cancelled {
            return Err(AppError::OperationCancelled);
        }
        if replaced.is_empty() && held.is_empty() {
            return Ok(());
        }
        let names = |paths: &[PathBuf]| {
            crate::domain::error::summarize_names(paths.iter().map(|p| item_file_name(p)))
        };
        Err(AppError::LinkUndoIncomplete {
            replaced: names(&replaced),
            held: names(&held),
        })
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .items
            .iter()
            .map(|(link, _)| SubjectItem::named_by_path(link));
        Some(OperationSubjects::new(items, None))
    }
}

/// The last name of the path (for display and progress). The whole path if it cannot be taken.
fn item_file_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// A job that restores items sent to the Recycle Bin to their original paths (the reverse operation
/// of Delete, used by Undo; #541).
///
/// The restoration is done with `ShellActionFileSystem::restore_items` (via IContextMenu) for an FS
/// that has a shell (local), and otherwise with `restore_trashed` of an FS that can restore its
/// server-side trash by ID (`supports_trash_restore`; Google Drive, #2712). For an FS with neither
/// capability, an unsupported error is returned.
pub struct RestoreItemsJob {
    /// The restoration key (with `restore_trashed` it is [`TrashedItem::trash`]; on the shell route
    /// it is the path inside the Recycle Bin).
    pub paths: Vec<PathBuf>,
    /// The original paths before deletion, in the same order as `paths` (the [`TrashedItem::src`] of
    /// `restore_trashed`). For a record whose length does not match, the key is put into `src` as
    /// it is (equivalent to `trash == src`). The shell route does not use it.
    pub origins: Vec<PathBuf>,
    /// The display names in the same order as `paths` (for the progress of `restore_trashed`; #467).
    /// `None` for a record whose length does not match.
    pub names: Option<Vec<String>>,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for RestoreItemsJob {
    fn op_type(&self) -> usize {
        file_op::RESTORE_ITEMS
    }

    /// The results of the shell route may be discarded. This route is dedicated to the Undo of a
    /// deletion, and the history is decided by the pending context from submission time
    /// (`apply_completion` consumes it, so it does not fall to `Opaque`; #1784).
    ///
    /// The `restore_trashed` route (#2712) puts the per-item results in `transfer_undo` — to move
    /// what could be restored to Redo and remove from the record what is not in the Recycle Bin
    /// either (`split_trash_restore_undo`).
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        if let Some(s) = self.fs.as_shell_actionable() {
            return s.restore_items(&self.paths, self.hwnd).1;
        }
        match self.fs.as_writable() {
            Some(w) if w.supports_trash_restore() => {
                // **Restore in the reverse order of the deletion** (#2713). When a parent and its
                // child are put in the same deletion, the child vanishes first, so restoring in
                // the same order would find the parent still in the Recycle Bin and the child's
                // restoration would get a 404 (OneDrive personal), dropping it from the record as
                // "can no longer be restored". The results are matched by key, so the order does
                // not affect the outcome.
                //
                // When the length of `origins` does not match (normally it does not happen because
                // `subset` aligns them), the key is put into `src`. What can be restored this way is
                // only an FS whose key is the original path itself (Google Drive / Box); the others
                // fail at the precheck or at the restoration and remain in the record.
                let items: Vec<TrashedItem> = self
                    .paths
                    .iter()
                    .enumerate()
                    .rev()
                    .map(|(i, trash)| TrashedItem {
                        src: if self.origins.len() == self.paths.len() {
                            self.origins[i].clone()
                        } else {
                            trash.clone()
                        },
                        trash: trash.clone(),
                    })
                    .collect();
                let names: Option<Vec<String>> = self
                    .names
                    .as_ref()
                    .map(|n| n.iter().rev().cloned().collect());
                let (outcome, result) = w.restore_trashed(
                    &items,
                    names.as_deref(),
                    Some(ctx.progress),
                    Some(ctx.cancellation_token),
                );
                *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
                    // The history matching (`split_trash_restore_undo`) is done by key, so
                    // `(key, key)`.
                    items: outcome
                        .restored
                        .iter()
                        .map(|p| (p.clone(), p.clone()))
                        .collect(),
                    clean: true,
                    changed_any: !outcome.restored.is_empty(),
                    trash_gone: outcome.gone,
                    ..Default::default()
                });
                result
            }
            _ => Err(unsupported_write_err()),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        // The display name cannot be derived from the path on a cloud's flat ids, so if it was
        // carried, use it.
        let names = self.names.as_ref().filter(|n| n.len() == self.paths.len());
        let items = self.paths.iter().enumerate().map(|(i, path)| match names {
            Some(names) => SubjectItem::of(names[i].clone(), path),
            None => SubjectItem::named_by_path(path),
        });
        Some(OperationSubjects::new(items, None))
    }
}

/// A job that restores all items in the Recycle Bin to their original paths (#1326).
///
/// It is separate from [`RestoreItemsJob`] because the way the targets are decided differs — that
/// one targets the set of paths captured at deletion time, while this one targets **the contents
/// of the Recycle Bin at execution time**. If the UI side enumerated first and then passed the
/// paths, that enumeration (measured at over 3,300 items) would run on the UI thread (#1571).
pub struct RestoreAllItemsJob {
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for RestoreAllItemsJob {
    fn op_type(&self) -> usize {
        file_op::RESTORE_ITEMS
    }

    /// **Puts the results in the completion notification** (#1784). Unlike [`RestoreItemsJob`],
    /// this route has no pending context, so whether to push to the history is decided by the
    /// completion notification side. `success` therefore cannot stand in for a real change — this
    /// command **can be run even on an empty Recycle Bin** (`needs_recycle_bin`), and `undelete`
    /// returns `Ok` even when the collision dialog is canceled. The decision is shaped so that
    /// `UndoController::has_mutation_evidence` looks only at `changed_any`.
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(shell) = self.fs.as_shell_actionable() else {
            return Err(unsupported_write_err());
        };
        let (outcome, result) = shell.restore_all_items(self.hwnd);
        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            // It has no inverse operation (`Opaque`), so no material is needed. Only the mark of a
            // real change is carried.
            items: Vec::new(),
            clean: false,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: outcome.restored_any,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        });
        result
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        // The targets are the contents of the Recycle Bin at execution time and are not known at
        // submission.
        Some(crate::application::operation_log::OperationSubjects::default())
    }
}

/// Turns the probed-absent sources into [`UnarrivedItem`](super::UnarrivedItem)s, with the case
/// rule of every folder on each path, asked here like
/// [`note_unarrived`](TransferUndoAccumulator::note_unarrived) (#3461, #3465). Called before the
/// transfer: a move takes the folders away (#3467). A canceled job transfers nothing and drops the
/// result, so no further folder is asked then.
fn gone_items(
    gone: Vec<(super::SourceFs, PathBuf)>,
    cancel: &std::sync::atomic::AtomicBool,
) -> Vec<super::UnarrivedItem> {
    let mut rules = FolderRules::default();
    gone.into_iter()
        .map(|(fs, path)| super::UnarrivedItem {
            exact_components: rules.exact_components(&fs.0, &path, cancel),
            fs,
            path,
        })
        .collect()
}

/// Asks, before a transfer, which of `probes` are certainly absent (#3461, #3465, #3466). The file
/// system asked is that of the item the probe names, looked up in `owners` (not by path prefix: a
/// flat-ID source such as Google Drive has children whose path does not start with the parent's); a
/// probe whose item has no owner is ignored. Where the same path is sent from two connections at once,
/// both are asked, and each answers for its own item. The paths of one file system are asked in one
/// `try_exists_each` call, each once. Only `Ok(false)` counts: an error is "unknown" and is left out,
/// so that a tag is kept rather than dropped. Stops asking when the job is canceled. A question that
/// drags on is reported ([`watched`], #3484).
fn probe_gone_sources<'a>(
    probes: &[super::SourceProbe],
    owners: impl Iterator<Item = (&'a Path, &'a Arc<dyn FileSystem>)>,
    cancel: &std::sync::atomic::AtomicBool,
    progress: &(dyn Fn(ProgressInfo) + Send + Sync),
) -> Vec<super::UnarrivedItem> {
    if probes.is_empty() {
        return Vec::new();
    }
    let mut owner_fs = std::collections::HashMap::<&Path, Vec<&Arc<dyn FileSystem>>>::new();
    for (item, fs) in owners {
        let known = owner_fs.entry(item).or_default();
        if !known
            .iter()
            .any(|k| crate::domain::file_system::is_same_filesystem(k.as_ref(), fs.as_ref()))
        {
            known.push(fs);
        }
    }
    // The paths grouped by file system, in first-seen order.
    type Group<'p> = (
        Arc<dyn FileSystem>,
        Vec<PathBuf>,
        std::collections::HashSet<&'p Path>,
    );
    let mut groups: Vec<Group> = Vec::new();
    for probe in probes {
        if probe.path == probe.item {
            continue;
        }
        for owner in owner_fs.get(probe.item.as_path()).into_iter().flatten() {
            let at = groups
                .iter()
                .position(|(fs, ..)| {
                    crate::domain::file_system::is_same_filesystem(fs.as_ref(), owner.as_ref())
                })
                .unwrap_or_else(|| {
                    groups.push(((*owner).clone(), Vec::new(), Default::default()));
                    groups.len() - 1
                });
            let (_, paths, seen) = &mut groups[at];
            if seen.insert(&probe.path) {
                paths.push(probe.path.clone());
            }
        }
    }
    let question = Question {
        total: groups.iter().map(|(_, paths, _)| paths.len()).sum(),
        after: false,
        cancel,
        progress,
    };
    watched(question, |answered| {
        let mut gone = Vec::new();
        for (fs, paths, _) in groups {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            let answers = fs.try_exists_each(&paths, Some(cancel), answered);
            for (path, answer) in paths.into_iter().zip(answers) {
                if matches!(answer, Ok(false)) {
                    gone.push((super::SourceFs(fs.clone()), path));
                }
            }
        }
        // The rules of the folders are asked for as well, so this can take long too.
        gone_items(gone, cancel)
    })
}

/// Asks, before anything is transferred or renamed, which of `probes` are certainly absent
/// ([`probe_gone_sources`]). If the job is canceled meanwhile, nothing is carried or renamed: what was
/// not asked about would count as present, and its tag would go to a place without a file.
fn gone_before<'a>(
    probes: &[super::SourceProbe],
    owners: impl Iterator<Item = (&'a Path, &'a Arc<dyn FileSystem>)>,
    ctx: &JobContext,
) -> Result<Vec<super::UnarrivedItem>, AppError> {
    if probes.is_empty() {
        return Ok(Vec::new());
    }
    let gone = probe_gone_sources(probes, owners, ctx.cancellation_token, ctx.progress);
    if ctx
        .cancellation_token
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        return Err(AppError::OperationCancelled);
    }
    Ok(gone)
}

/// One item of the results, as [`gone_after_transfer`] looks below it.
struct Product<'a> {
    fs: &'a dyn FileSystem,
    src: &'a Path,
    dest: &'a Path,
    /// What the job noted below it.
    noted: &'a [super::DescendantLanding],
    /// Whether everything that arrived below it is in `noted`: it landed on an existing item, where
    /// the place of a file can hold an unrelated one, or its names are IDs.
    all_noted: bool,
}

/// `gone` (the answers of [`probe_gone_sources`]), each with the products that hold it all the same: a
/// file restored from the Recycle Bin while the job ran is carried if its folder had not been yet, and
/// is not if it had (PR #3472 review). So the source is not asked again; the pairs that the job noted
/// tell, and where they do not name what arrived, the product itself is asked.
///
/// A product that nothing else was carried to has only what came from the source, under its names. It
/// is asked by the names below it; where the folder of the source tells names apart by case, the listing
/// of the product must spell the name the same, or it is another file. Only `Ok(true)` counts: what was absent
/// before the transfer stays gone when the answer is an error, as after a cancellation. A path for which
/// `asked_after_cancel` holds is asked about also then. A question that drags on is reported as before
/// the transfer (#3484).
fn gone_after_transfer(
    gone: Vec<super::UnarrivedItem>,
    products: &[Product<'_>],
    dest_fs: &dyn FileSystem,
    cancel: &std::sync::atomic::AtomicBool,
    progress: &(dyn Fn(ProgressInfo) + Send + Sync),
    asked_after_cancel: impl Fn(&Path) -> bool,
) -> Vec<super::GoneSource> {
    use std::collections::{HashMap, HashSet};
    if gone.is_empty() {
        return Vec::new();
    }
    let mut by_src = HashMap::<&Path, Vec<usize>>::new();
    let mut noted = HashMap::<&Path, Vec<(usize, &super::DescendantLanding)>>::new();
    let mut carried_to = HashMap::<&Path, usize>::new();
    for (at, product) in products.iter().enumerate() {
        by_src.entry(product.src).or_default().push(at);
        *carried_to.entry(product.dest).or_default() += 1;
        for landing in product.noted {
            noted.entry(&landing.src).or_default().push((at, landing));
        }
    }
    let mut out: Vec<super::GoneSource> = gone
        .into_iter()
        .map(|item| super::GoneSource {
            item,
            arrived_in: Vec::new(),
        })
        .collect();
    // `(number of the source, number of the product, number of names below the known landing)`, and
    // the path to ask about.
    let mut asked: Vec<(usize, usize, usize)> = Vec::new();
    let mut paths: Vec<PathBuf> = Vec::new();
    for (number, source) in out.iter_mut().enumerate() {
        let from = |at: usize| {
            crate::domain::file_system::is_same_filesystem(
                products[at].fs,
                source.item.fs.0.as_ref(),
            )
        };
        // The nearest known landing at or above the source decides, for each product.
        let mut settled = HashSet::new();
        for (depth, above) in source.item.path.ancestors().enumerate() {
            let mut ask = |at: usize, landing: &Path| {
                if carried_to[products[at].dest] > 1 {
                    return;
                }
                let Ok(rest) = source.item.path.strip_prefix(above) else {
                    return;
                };
                asked.push((number, at, depth));
                paths.push(rest.iter().fold(landing.to_path_buf(), |dir, name| {
                    crate::domain::fs_boundary_path::join_child(&dir, &name.to_string_lossy())
                }));
            };
            for (at, landing) in noted.get(above).into_iter().flatten() {
                if !from(*at) || !settled.insert(*at) {
                    continue;
                }
                if depth == 0 {
                    source.arrived_in.push(products[*at].dest.to_path_buf());
                } else if landing.whole || !products[*at].all_noted {
                    ask(*at, &landing.dest);
                }
            }
            for at in by_src.get(above).into_iter().flatten() {
                if from(*at) && settled.insert(*at) && depth > 0 && !products[*at].all_noted {
                    ask(*at, products[*at].dest);
                }
            }
        }
    }
    let never = std::sync::atomic::AtomicBool::new(false);
    let question = Question {
        total: paths.len(),
        after: true,
        cancel,
        progress,
    };
    // The names in each folder that was looked at; empty if it could not be read.
    let mut names = HashMap::<PathBuf, HashSet<String>>::new();
    // Whether the destination itself spells `path` so. The file system that is asked for `BACK.txt` can
    // find `back.txt`, and not every one gives back the name on the disk for a path, but a listing does.
    let mut is_spelled = |path: &Path, cancel: &std::sync::atomic::AtomicBool| {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return false;
        };
        // No further folder is read once the job is canceled; what was not confirmed did not arrive.
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        names
            .entry(dir.to_path_buf())
            .or_insert_with(|| {
                let mut sink = crate::domain::file_system::VecSink::default();
                match dest_fs.list_directory(dir, &mut sink, Some(cancel)) {
                    Ok(()) => sink.items.into_iter().map(|item| item.name).collect(),
                    Err(_) => HashSet::new(),
                }
            })
            .contains(name.to_string_lossy().as_ref())
    };
    watched(question, |answered| {
        // Judging the paths follows their links, which can take long too.
        let (regardless, until_canceled): (Vec<_>, Vec<_>) = asked
            .into_iter()
            .zip(paths)
            .partition(|(_, path)| asked_after_cancel(path));
        for (group, cancel) in [(regardless, &never), (until_canceled, cancel)] {
            let (asked, paths): (Vec<_>, Vec<_>) = group.into_iter().unzip();
            let answers = dest_fs.try_exists_each(&paths, Some(cancel), answered);
            for (((number, at, depth), path), answer) in asked.into_iter().zip(&paths).zip(answers)
            {
                let source = &mut out[number];
                // The last `depth` names, those below the landing, from the last one up.
                let exact_below = source.item.exact_components.iter().rev().take(depth);
                let is_it = matches!(answer, Ok(true))
                    && path
                        .ancestors()
                        .zip(exact_below)
                        .all(|(at, exact)| !exact || is_spelled(at, cancel));
                if is_it {
                    source.arrived_in.push(products[at].dest.to_path_buf());
                }
            }
        }
    });
    out
}

/// Which paths of `fs` a job that takes its sources away asks about even after a cancellation, for
/// [`gone_after_transfer`].
///
/// A file restored in time has left the sending side with its folder, also if a later item was
/// canceled, and its tag would stay at a key without a file (PR #3473 review). So a place on a
/// local disk is asked about all the same; it is one lookup for each file that was gone. Nothing
/// across the network is asked after a cancellation, also not a share (by its UNC path, a mapped
/// drive or a link): one lookup on a stalled one can hold the cancellation for a long time. Each
/// path is judged, not the destination, since a folder below it can be a link too. A shell location
/// (`::{GUID}`, no absolute path) does not tell where it leads, so it is not asked either.
fn on_local_disk(fs: &dyn FileSystem) -> impl Fn(&Path) -> bool {
    let by_path = fs.as_shell_actionable().is_some();
    move |path| {
        by_path
            && path.is_absolute()
            && crate::infrastructure::local_filesystem::query::stays_on_local_volumes(path)
    }
}

/// Asks, before the rename of `targets`, which of `probes` are certainly absent (#3476), as a move
/// does ([`gone_before`]).
fn gone_before_rename<'a>(
    probes: &[super::SourceProbe],
    targets: impl IntoIterator<Item = &'a PathBuf>,
    fs: &Arc<dyn FileSystem>,
    ctx: &JobContext,
) -> Result<Vec<super::UnarrivedItem>, AppError> {
    let owners = targets.into_iter().map(|target| (target.as_path(), fs));
    gone_before(probes, owners, ctx)
}

/// An item that a job renamed, for [`gone_after_rename`].
struct Renamed {
    old: PathBuf,
    new_name: String,
    /// Where the item is now, in the form the file system lists it.
    new: PathBuf,
}

impl Renamed {
    /// Renamed as planned. In an `https://` path the typed name is encoded: the file system decodes
    /// it, so a name typed as `G%20X` would lead to its neighbour `G X` (PR #3480 review).
    fn as_planned(old: &Path, new_name: &str) -> Self {
        Self {
            old: old.to_path_buf(),
            new_name: new_name.to_string(),
            new: renamed_path(old, new_name),
        }
    }

    /// The file system reported where the item landed.
    fn as_reported(old: &Path, new: &Path) -> Self {
        Self {
            old: old.to_path_buf(),
            new_name: boundary_name(new),
            new: new.to_path_buf(),
        }
    }

    /// Whether the name is the same under the rule of `fs` for a folder that does not tell names
    /// apart by case, so that the old path still leads to the item.
    fn is_same_place(&self, fs: &dyn FileSystem) -> bool {
        crate::infrastructure::path_identity::same_name(
            fs.name_equivalence(),
            &boundary_name(&self.old),
            &self.new_name,
        )
    }
}

/// `gone` (the answers of [`gone_before_rename`]) for [`TransferUndoInfo::gone_sources`], after the
/// items of `renamed` were renamed.
///
/// A file below items that were **renamed in place** is left out, so that its tag is moved. That is a
/// change of letter case only, in a folder that does not tell names apart by case: the old path still
/// leads to the renamed folder, so restoring the file puts it there, and it is listed with the new
/// spelling, by which its tag is looked up.
fn gone_after_rename(
    gone: Vec<super::UnarrivedItem>,
    probes: &[super::SourceProbe],
    renamed: &[Renamed],
    fs: &Arc<dyn FileSystem>,
    ctx: &JobContext,
) -> Vec<super::GoneSource> {
    use std::collections::HashMap;
    if gone.is_empty() {
        return Vec::new();
    }
    let landed: HashMap<&Path, &Renamed> = renamed
        .iter()
        .map(|item| (item.old.as_path(), item))
        .collect();
    let mut owners = HashMap::<&Path, Vec<&Path>>::new();
    for probe in probes {
        owners.entry(&probe.path).or_default().push(&probe.item);
    }
    let gone = gone
        .into_iter()
        .filter(|item| {
            let owners = owners
                .get(item.path.as_path())
                .map_or(&[][..], Vec::as_slice);
            let mut pairs = owners.iter().filter_map(|old| landed.get(old)).peekable();
            let in_place = pairs.peek().is_some()
                && pairs.all(|renamed| {
                    let at = renamed.old.components().count().saturating_sub(1);
                    renamed.is_same_place(fs.as_ref())
                        && !item.exact_components.get(at).copied().unwrap_or(false)
                });
            !in_place
        })
        .collect();
    let products: Vec<Product> = renamed
        .iter()
        .map(|item| Product {
            fs: fs.as_ref(),
            src: &item.old,
            dest: &item.new,
            noted: &[],
            all_noted: false,
        })
        .collect();
    gone_after_transfer(
        gone,
        &products,
        fs.as_ref(),
        ctx.cancellation_token,
        ctx.progress,
        on_local_disk(fs.as_ref()),
    )
}

pub struct CopyJob {
    /// The copy targets. Each item holds `(path, display name, source FS)`, and a selection that
    /// spans several FSs is supported too.
    pub items: Vec<TransferSource>,
    /// Source paths that the job asks about before the transfer (#3461). Those that are certainly
    /// absent go to [`TransferUndoInfo::gone_sources`]. A probe whose `item` is none of `items`
    /// is ignored; empty = no query.
    pub probe_sources: Vec<super::SourceProbe>,
    pub dest: PathBuf,
    pub dest_fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
    /// The adjustment applied to the access rights of the copy destination after the transfer
    /// (#1583). A value resolved from the settings; the default is
    /// [`AclAction::SystemDefault`](crate::domain::acl::AclAction::SystemDefault) = do nothing.
    pub acl: crate::domain::acl::AclAction,
    /// Whether to align the modification times of the created folders with the source (#1486). A
    /// value resolved from the settings; the default is `false` (the current behavior = they get
    /// the transfer time).
    pub preserve_dir_timestamps: bool,
    /// The default action of the unattended mode (#1448). A value resolved from the settings;
    /// `None` is the current behavior = confirm at every collision.
    pub unattended: Option<crate::domain::job_ui::UnattendedPolicy>,
    /// The tolerance within which modification times are regarded as "the same time" (#1485). It
    /// affects the "newer" mark in the overwrite confirmation dialog. The unattended mode's "keep
    /// the newer" **does not look at this** (see `domain::job_ui::keep_newer`).
    pub timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    /// Whether to re-read and compare the source and destination after copying (#1387).
    pub verify: bool,
}

impl FileJob for CopyJob {
    fn op_type(&self) -> usize {
        file_op::COPY_ITEMS
    }

    fn resource_keys(&self) -> Vec<ResourceKey> {
        transfer_keys(
            self.items
                .iter()
                .map(|item| (item.fs.as_ref(), item.path.as_path())),
            self.dest_fs.as_ref(),
            &self.dest,
        )
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // The list of items that were not carried (#1904). **Written out to ctx regardless of
        // success or failure** — it is precisely in a failed transfer that "which ones remained"
        // is needed. It is **prepared before the expansion** so that the reparse points the descent
        // (#1984) did not descend into and the folders whose enumeration failed can be put in it —
        // without that, the feature that is supposed to gather the descendants would silently miss
        // some of them.
        let mut unfinished = super::UnfinishedRows::new();

        // Expand the descendants of the marked folders into one item per file (#1984). The point is
        // to place this **before the grouping**; the reason is in the documentation of the
        // `flatten_descend` module. If there is no descent instruction the item list is returned
        // as is = the cost of the conventional transfer does not change.
        let mut expansion = super::flatten_descend::expand_descended(
            &self.items,
            ctx.progress,
            ctx.cancellation_token,
            &mut unfinished,
            &crate::infrastructure::item_metadata::MetadataResolver,
            Some(transfer_name_rule(self.dest_fs.as_ref(), &self.dest)),
        )?;

        // Whether a transfer with an include mask ends without carrying even one item (#2577). If it
        // is empty although nothing was missed, the UI tells with a toast that the approved
        // transfer did nothing (`TransferReport::nothing_matched`).
        let nothing_matched = self.items.iter().any(|s| s.include_mask().is_some())
            && expansion.items.is_empty()
            && unfinished.is_empty();

        // Without a confirmation, items that would land on the same name are settled before anything
        // is grouped, because no route sees all of them (#3404).
        let settled = super::same_name::settle(
            &mut expansion,
            self.unattended,
            false,
            self.dest_fs.as_ref(),
            &self.dest,
            &mut unfinished,
            ctx.cancellation_token,
        )?;
        // In a copy it is correct for the source to remain, so the source folders that were opened
        // (#2029) are not used and are discarded — only `MoveJob` calls the cleanup
        // (`remove_emptied_sources`).
        let super::flatten_descend::DescendExpansion {
            items,
            placements,
            opened: _,
            ensure_dirs,
        } = expansion;

        // Share one ConflictResolver across the whole job so that "overwrite all / skip all"
        // extends to every group. In the unattended mode (#1448) the resolver answers immediately
        // by the policy and never asks the delegate.
        //
        // **The count is the one after the expansion** (#1984). Even for a flatten copy submitted
        // with a single folder, if what is actually carried is 50 files, "Apply to all" must be
        // offered — judged by the count at submission, the user would answer the same confirmation
        // 50 times.
        let mut conflict = ConflictResolver::for_policy(
            ctx.ui,
            items.len() > 1,
            self.unattended,
            self.timestamp_tolerance,
        );

        // Aggregate "the destinations actually created" for the Undo infrastructure (#560). When it
        // spans several src_fs groups, it is not completed within a single FS, so it is treated as
        // irreversible.
        let mut undo = TransferUndoAccumulator::new();
        undo.note_descended(placements);
        undo.note_settled(&settled);
        let gone = gone_before(
            &self.probe_sources,
            self.items
                .iter()
                .map(|owner| (owner.path.as_path(), &owner.fs)),
            ctx,
        )?;
        let mut groups = group_transfer_items(&items);
        if conflict.tracks_own_items() && items.len() + ensure_dirs.len() > 1 {
            groups =
                super::same_name::separate_repeats(groups, &ensure_dirs, self.dest_fs.as_ref());
        }
        undo.note_src_fs_count(distinct_src_fs_count(&groups));
        // The cache of creation destinations for the intermediate folders made by the
        // hierarchy-preserving copy (#1645). Shared across the whole job, so that a common prefix is
        // created only once.
        let mut dir_cache = std::collections::HashMap::new();
        // The targets of the post-copy verification (#1387). For each group, gather the pairs of
        // files that were actually written. It is held outside the closure, so even if the transfer
        // fails midway, what could be carried remains.
        let mut verify_targets: Vec<crate::application::copy_verify::VerifyTargets> = Vec::new();

        // So that the completed destinations can be carried to the Undo infrastructure even on a
        // mid-way failure, `undo.finish()` is always run at the end regardless of the result (#544).
        // An early return with `?` would skip finish and lose the partial results, so the loop is
        // run in a closure that closes over the mutable borrow, and finish runs after the result is
        // captured. The number of groups the transfer loop **started** (counted at the point it
        // passes `ensure_dest_subdir`). When it stops on a failure, the groups after that have never
        // been tried (#2638).
        let reached = std::cell::Cell::new(0usize);
        // Whether the folders without an item of their own were created (#3404).
        let dirs_ensured = std::cell::Cell::new(false);
        let result = (|| -> Result<(), AppError> {
            // Whether the missing destination has been created (#3098). The streaming arm writes
            // into it without creating it (the native arm's FS creates it itself), so it is
            // created once per job before the first streaming group or `ensure_dirs` container —
            // **before `reached` counts the group**, so that a failure to create it lists the
            // group as not attempted (#2638), and before the subfolders that are made under it.
            let mut dest_ensured = false;
            if !ensure_dirs.is_empty() {
                ensure_dest_dir_if_absent(self.dest_fs.as_ref(), &self.dest)?;
                dest_ensured = true;
            }
            // A folder whose contents were all excluded by the exclusion expansion (#1406) has no
            // items to carry, so only the container is created at the destination ahead of the
            // groups (the creation destinations are shared with the same cache as the groups).
            for rel_dir in &ensure_dirs {
                let made =
                    ensure_dest_subdir(self.dest_fs.as_ref(), &self.dest, rel_dir, &mut dir_cache)?;
                // An item with the name of this folder must not replace it (#3404).
                super::same_name::enter_dir(
                    &mut conflict,
                    self.dest_fs.as_ref(),
                    &self.dest,
                    rel_dir,
                    made,
                    &dir_cache,
                );
            }
            confirm_merged_dirs(self.dest_fs.as_ref(), &settled, &dir_cache)?;
            dirs_ensured.set(true);
            for (gi, group) in groups.iter().enumerate() {
                let src_fs = group.fs.clone();
                let rel_dir = group.rel_dir.clone();
                if !dest_ensured && !use_native_transfer(src_fs.as_ref(), self.dest_fs.as_ref()) {
                    ensure_dest_dir_if_absent(self.dest_fs.as_ref(), &self.dest)?;
                    dest_ensured = true;
                }
                // The real destination of this group. If the relative hierarchy is empty it is
                // `self.dest` itself (the conventional route).
                let dest = ensure_dest_subdir(
                    self.dest_fs.as_ref(),
                    &self.dest,
                    &rel_dir,
                    &mut dir_cache,
                )?;
                let dest = super::same_name::enter_dir(
                    &mut conflict,
                    self.dest_fs.as_ref(),
                    &self.dest,
                    &rel_dir,
                    dest,
                    &dir_cache,
                );
                reached.set(gi + 1);
                let (paths, names, dest_names) = group.split();
                super::same_name::announce_repeat(
                    &mut conflict,
                    self.dest_fs.as_ref(),
                    &dest,
                    group,
                );
                let landed_before = undo.items.len();
                if use_native_transfer(src_fs.as_ref(), self.dest_fs.as_ref()) {
                    // The folders' modification times are captured **before** the transfer (#1486;
                    // the reason is in the function's documentation).
                    let dir_times = capture_native_dir_times(
                        self.preserve_dir_timestamps,
                        src_fs.as_ref(),
                        self.dest_fs.as_ref(),
                        &paths,
                        ctx.cancellation_token,
                    );
                    // A native transfer within the same instance. The local FS captures and returns
                    // the real destinations and whether anything was overwritten (Undo is possible),
                    // while the cloud and the like return an empty Vec (capture unsupported =
                    // excluded from Undo). `add_native` judges a count mismatch, an overwrite and a
                    // descent (a merge into an existing folder, #2528) as irreversible.
                    //
                    // **Take in the results first even on failure** (#1720). Exiting early with `?`
                    // would leave the items that were actually transferred out of the history, and
                    // the Undo right after would cancel the unrelated previous operation. The same
                    // shape as the streaming route below (`(outcomes, res)`).
                    let (outcome, res) = src_fs
                        .as_writable()
                        .map(|w| {
                            w.copy_items_partial(
                                &paths,
                                Some(&names),
                                Some(&dest_names),
                                &dest,
                                self.hwnd,
                                &mut conflict,
                                Some(ctx.progress),
                                Some(ctx.cancellation_token),
                                self.verify,
                            )
                        })
                        .unwrap_or_else(|| {
                            (NativeCopyOutcome::default(), Err(unsupported_write_err()))
                        });
                    let NativeCopyOutcome {
                        dests,
                        reproduced_dir_times,
                        unfinished: not_transferred,
                        verify_pairs,
                        server_copied,
                        merged_folders,
                        changed_folders,
                        exact_opened,
                        merged_arrivals,
                    } = outcome;
                    if super::same_name::list_kept_repeat(&conflict, group, &mut unfinished) {
                        undo.clean = false;
                        res?;
                        continue;
                    }
                    super::same_name::list_skipped(
                        &conflict,
                        self.dest_fs.as_ref(),
                        group,
                        &not_transferred,
                        &mut unfinished,
                    );
                    unfinished.extend(&src_fs, not_transferred);
                    // The targets of the post-copy verification (#1387). A transfer whose landing
                    // cannot be named (a server-side copy) is reported as "unverified".
                    // - `Some(list)`: **only the items actually sent** that the FS noted. If items
                    //   skipped because of a collision were also put in, things that were not
                    //   carried would become problem rows. Even if the transfer fails midway, what
                    //   could be sent is reported (the success of `res` is not asked).
                    // - `None`: an FS that does not note them. Tipping to the safe side, if the
                    //   transfer succeeded all of `paths` are made "unverified" (skips are included,
                    //   but that is better than silently succeeding). On `Err` nothing is put in —
                    //   a failure before the transfer also returns `None`, so it cannot be told
                    //   apart from what was sent.
                    if self.verify {
                        match verify_pairs {
                            Some(pairs) => verify_targets.push(
                                crate::application::copy_verify::VerifyTargets::Pairs {
                                    src_fs: src_fs.clone(),
                                    pairs,
                                },
                            ),
                            None => {
                                let (srcs, names): (Vec<PathBuf>, Vec<String>) = match server_copied
                                {
                                    Some(list) => {
                                        // The display name is looked up by position from `names`,
                                        // which is in the same order as `paths`.
                                        let names = list
                                            .iter()
                                            .filter_map(|c| {
                                                paths
                                                    .iter()
                                                    .position(|p| p == c)
                                                    .map(|i| names[i].clone())
                                            })
                                            .collect();
                                        (list, names)
                                    }
                                    None if res.is_ok() => (paths.clone(), names.clone()),
                                    None => (Vec::new(), Vec::new()),
                                };
                                if !srcs.is_empty() {
                                    verify_targets.push(
                                        crate::application::copy_verify::VerifyTargets::NotVerifiable {
                                            src_fs: src_fs.clone(),
                                            srcs,
                                            names,
                                        },
                                    );
                                }
                            }
                        }
                    }
                    // The access-rights adjustment (#1583) is done **on the results of the
                    // finished transfer**. Even if the transfer failed midway, the destinations of
                    // what could be carried already exist, so it is handled the same way.
                    let (_snapshots, acl_res) = adjust_transfer_acl(
                        self.dest_fs.as_ref(),
                        &dests,
                        &merged_folders,
                        &self.acl,
                    );
                    // Like the permissions, **on the results of what finished being carried**. A
                    // folder's modification time advances at the moment a child is written, so this
                    // point, after the shell has written everything, is the first position where it
                    // takes effect (#1486).
                    restore_native_dir_times(
                        self.dest_fs.as_ref(),
                        &paths,
                        &dir_times,
                        &dests,
                        &merged_folders,
                    );
                    // The route where the destination FS reproduced the hierarchy (#1854). The
                    // cleanup of an overwrite (the rename from the temporary name) is also finished
                    // inside `copy_items_partial`, so the direction is that **this overwrites again
                    // the time the rename advanced** (a Google Drive rename moves the modification
                    // time; #1845).
                    restore_reproduced_dir_times(
                        self.preserve_dir_timestamps,
                        self.dest_fs.as_ref(),
                        &reproduced_dir_times,
                    );
                    undo.changed_any |= changed_folders;
                    undo.add_native(&src_fs, (&self.dest_fs, &self.dest), &paths, dests);
                    undo.exact_sent_dirs.extend(exact_opened);
                    undo.add_merged_arrivals(&src_fs, &self.dest_fs, merged_arrivals, false);
                    // The transfer's error is propagated with priority. "It is not at the
                    // destination" is the matter to fix first, and a permission mismatch can be
                    // said only about the items that could be carried.
                    res.and(acl_res)?;
                    super::same_name::note_carried(
                        &mut conflict,
                        self.dest_fs.as_ref(),
                        &dest,
                        group,
                        &undo.items[landed_before..],
                    );
                } else {
                    // Between different FSs, or within the same FS that does not support native
                    // transfer, copy by streaming. The name is not needed because the cross_fs side
                    // takes it from the FileItem.
                    //
                    // A copy out of an archive is a route the user started explicitly, so asking
                    // for the key is fine (#2187). It is not passed to the native-transfer arm (the
                    // `use_native_transfer` side above) — that one requires `as_writable()`. An
                    // archive (ZIP) became writable in #1477, but `supports_native_transfer =
                    // false`, so it does not come to the native-transfer arm.
                    let password_source = ctx.archive_password.map(|store| {
                        crate::application::archive_password::JobArchivePassword::new(store, ctx.ui)
                    });
                    let src_fs_for_undo = src_fs.clone();
                    let verify_cell = std::cell::RefCell::new(Vec::new());
                    let (outcomes, not_transferred, res) = cross_fs_copy_items(
                        paths,
                        Some(&names),
                        Some(&dest_names),
                        src_fs,
                        dest,
                        self.dest_fs.clone(),
                        ctx.progress,
                        Some(ctx.cancellation_token),
                        &mut conflict,
                        self.preserve_dir_timestamps,
                        password_source
                            .as_ref()
                            .map(|s| s as &dyn crate::domain::file_system::ArchivePasswordSource),
                        self.verify.then_some(&verify_cell),
                    );
                    undo.add_streaming(&src_fs_for_undo, &self.dest_fs, &outcomes);
                    undo.name_streamed_landings(&self.dest_fs, &outcomes);
                    unfinished.extend(&src_fs_for_undo, not_transferred);
                    // Even for a failed group, the pairs written up to that point are pushed before
                    // `res?`.
                    if self.verify {
                        verify_targets.push(
                            crate::application::copy_verify::VerifyTargets::Pairs {
                                src_fs: src_fs_for_undo,
                                pairs: verify_cell.into_inner(),
                            },
                        );
                    }
                    res?;
                }
            }
            Ok(())
        })();

        // The subsequent groups have never been tried (#2638). If it stopped on a failure, put them
        // in the list as not attempted. **A cancellation is not put in** (the same convention as
        // #2632 — the user stopped it). The decision uses the `result` of the transfer loop, before
        // the verification. Only once at the merge point, not at each `?`.
        if let Err(e) = &result
            && !matches!(e, AppError::OperationCancelled)
        {
            untried_group_rows(&groups[reached.get()..], &mut unfinished);
        }
        if dirs_ensured.get() && !matches!(result, Err(AppError::OperationCancelled)) {
            undo.changed_any |= !settled.merged_dirs.is_empty();
            restore_merged_dir_times(
                self.preserve_dir_timestamps,
                self.dest_fs.as_ref(),
                &settled,
                &dir_cache,
            );
        }

        undo.note_unarrived(&unfinished);
        undo.name_partial_landings(self.dest_fs.as_ref());
        undo.note_gone_sources(gone, self.dest_fs.as_ref(), ctx, |_| false);
        undo.finish(&conflict, ctx);
        // The post-copy verification (#1387). Done **after the transfer**, on what could be
        // carried. Even if the transfer failed midway, the files that could be written are
        // compared (the failure itself is reported by the list and the result). If it was
        // canceled, no verification is done either — the user wanted to stop.
        //
        // A cancellation of the verification is returned as a cancellation of the job. The Undo
        // record has already been finished by the `finish` above, so what was carried remains
        // cancelable.
        let result = if self.verify && !matches!(result, Err(AppError::OperationCancelled)) {
            let password_source = ctx.archive_password.map(|store| {
                crate::application::archive_password::JobArchivePassword::new(store, ctx.ui)
            });
            let (issues, verify_res) = crate::application::copy_verify::verify_targets(
                verify_targets,
                self.dest_fs.as_ref(),
                password_source
                    .as_ref()
                    .map(|s| s as &dyn crate::domain::file_system::ArchivePasswordSource),
                Some(ctx.cancellation_token),
                ctx.progress,
            );
            unfinished.append(issues);
            result.and(verify_res)
        } else {
            result
        };
        // The list is written to a **separate slot** from the Undo record (#1904). `undo.finish`
        // drops the record if there was even one overwrite, but the list must be shown precisely
        // for such a transfer.
        //
        // `sources` is the item list **after the expansion** (#1984). The descent aggregation
        // expands folders into their descendant files at the entrance, so the top-level items from
        // there on are not in the list at submission time — the list the job actually handled is
        // passed so that the list's retry can find the owner.
        let (unfinished, unfinished_src_fs) = unfinished.into_parts();
        *ctx.transfer_report.borrow_mut() = Some(super::TransferReport {
            unfinished,
            unfinished_src_fs,
            // The items that were not carried and the folders taken apart own rows too (#3404).
            sources: [items, settled.left, settled.opened].concat(),
            nothing_matched,
        });
        result
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        transfer_subjects(&self.items, Some(&self.dest))
    }
}

/// Refuses a self-move of an archive (#1477). The cross-FS (streaming) arm of `MoveJob` calls it
/// before the transfer.
///
/// Returns `Err` (nothing is carried) if any source falls under either of the following —
///
/// 1. The destination is a physical archive, and the source is **that archive file itself or a
///    folder containing it**. After writing the archive as an entry, the source (the physical
///    archive) would be deleted, and the archive would be lost along with it.
/// 2. The source and the destination are **the same archive** (they may be different instances),
///    and the source's parent is the same as the destination (a move in place), or the destination
///    is the source itself or under it. If the source is deleted after writing itself to the same
///    entry, the only entry vanishes. An item that gets a different name at the destination
///    (`dest_name`) is a rename in place, so it is not refused even if the parent is the same.
fn refuse_archive_self_move(
    src_fs: &dyn FileSystem,
    dest_fs: &dyn FileSystem,
    paths: &[PathBuf],
    names: &[String],
    dest_names: &[Option<String>],
    dest: &std::path::Path,
) -> Result<(), AppError> {
    use crate::domain::error::ErrorDetail;
    use crate::domain::file_system::{is_same_store, physical_path_contains};
    let Some(archive) = dest_fs.backing_file() else {
        return Ok(());
    };
    if paths.iter().any(|p| physical_path_contains(p, archive)) {
        return Err(AppError::ArchiveError(ErrorDetail::key(
            "error-detail-archive-move-into-itself",
        )));
    }
    if !is_same_store(src_fs, dest_fs) {
        return Ok(());
    }
    // Archive-internal paths are aligned to `/` separators with the leading and trailing
    // separators dropped.
    let norm = |p: &std::path::Path| {
        p.to_string_lossy()
            .replace('\\', "/")
            .trim_matches('/')
            .to_string()
    };
    let dest_norm = norm(dest);
    let onto_itself = paths.iter().enumerate().any(|(i, p)| {
        let src_norm = norm(p);
        let parent = src_norm.rsplit_once('/').map_or("", |(parent, _)| parent);
        let renamed = match (dest_names.get(i), names.get(i)) {
            (Some(Some(dn)), Some(n)) => dn != n,
            _ => false,
        };
        (parent == dest_norm && !renamed)
            || dest_norm == src_norm
            || dest_norm.starts_with(&format!("{src_norm}/"))
    });
    if onto_itself {
        return Err(AppError::ArchiveError(ErrorDetail::key(
            "error-detail-move-onto-itself",
        )));
    }
    Ok(())
}

pub struct MoveJob {
    /// The move targets. Each item holds `(path, display name, source FS)`, and a selection that
    /// spans several FSs is supported too.
    pub items: Vec<TransferSource>,
    /// Source paths that the job asks about before the transfer (#3467). The convention is the same
    /// as [`CopyJob`].
    pub probe_sources: Vec<super::SourceProbe>,
    pub dest: PathBuf,
    pub dest_fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
    /// The adjustment applied to the access rights of the move destination after the transfer
    /// (#1583). A forward move gets the value resolved from the settings; **the restoring transfer
    /// of an Undo gets [`AclAction::Restore`]** (it writes back through the same single route).
    ///
    /// [`AclAction::Restore`]: crate::domain::acl::AclAction::Restore
    pub acl: crate::domain::acl::AclAction,
    /// Whether to align the modification times of the created folders with the source (#1486). The
    /// convention is the same as [`CopyJob`].
    pub preserve_dir_timestamps: bool,
    /// The default action of the unattended mode (#1448). The convention is the same as
    /// [`CopyJob`]. **The restoring transfer of an Undo is always `None`** (so that the
    /// cancellation does not become a second destruction).
    pub unattended: Option<crate::domain::job_ui::UnattendedPolicy>,
    /// The tolerance of modification times (#1485). The convention is the same as [`CopyJob`].
    pub timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    /// Whether to compare the source and destination before deleting the source and delete the
    /// source only of the items that matched (#2621). **The restoring transfer of an Undo is always
    /// `false`**.
    pub verify: bool,
}

impl MoveJob {
    /// For a verified move, whether the native move of the source FS rewrites the contents (= it
    /// becomes a copy and a delete) (#2621). If true, it is routed to
    /// [`move_by_verified_native_copy`](Self::move_by_verified_native_copy).
    fn rewrites_on_native_move(
        &self,
        src_fs: &Arc<dyn FileSystem>,
        paths: &[PathBuf],
        dest: &std::path::Path,
    ) -> bool {
        self.verify
            && src_fs
                .as_writable()
                .is_some_and(|w| w.native_move_rewrites_data(paths, dest))
    }

    /// Performs a native move across volumes as "copy with the shell → compare → delete only the
    /// sources that matched" (#2621).
    ///
    /// The copy is left to the shell (the OS's overwrite confirmation and merging are the same as
    /// for a copy). What may be deleted is only those top-level items that **arrived at the
    /// destination** and belong neither to the rows that were not carried (skipped, failed,
    /// unknown) nor to the problem rows of the comparison. If one child of a folder was skipped,
    /// that folder's source is kept (the shell's [Skip] returns as success, so the outcome is
    /// looked at in the per-item rows).
    #[allow(clippy::too_many_arguments)]
    fn move_by_verified_native_copy(
        &self,
        ctx: &JobContext,
        src_fs: &Arc<dyn FileSystem>,
        paths: Vec<PathBuf>,
        names: Vec<String>,
        dest_names: Vec<Option<String>>,
        dest: PathBuf,
        conflict: &mut ConflictResolver,
        undo: &mut TransferUndoAccumulator,
        unfinished: &mut super::UnfinishedRows,
    ) -> Result<(), AppError> {
        let Some(w) = src_fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        // Capture the folders' modification times before the transfer (#1486; the same as copy).
        let dir_times = capture_native_dir_times(
            self.preserve_dir_timestamps,
            src_fs.as_ref(),
            self.dest_fs.as_ref(),
            &paths,
            ctx.cancellation_token,
        );
        // Capture the sources' permissions before the transfer too (#2970; the same as the
        // native-move arm).
        let acl = capture_move_acl(src_fs.as_ref(), &paths, &dest, true, &self.acl);
        let (outcome, copy_res) = w.copy_items_partial(
            &paths,
            Some(&names),
            Some(&dest_names),
            &dest,
            self.hwnd,
            conflict,
            Some(ctx.progress),
            Some(ctx.cancellation_token),
            true,
        );
        let NativeCopyOutcome {
            dests,
            unfinished: not_transferred,
            verify_pairs,
            merged_folders,
            changed_folders,
            exact_opened,
            merged_arrivals,
            ..
        } = outcome;

        // From here on the sources are handled in the **normalized spelling**. The record
        // (`add_native`) is built from `d.src` = the spelling the shell transfer normalized, and the
        // retention check of the tag following (`is_source_retained`) compares by exact match, so
        // marking with the spelling at submission would make a source that was kept be read as
        // "moved".
        let normalize = crate::domain::virtual_path::normalize_path_buf;
        let name_by_path: std::collections::HashMap<PathBuf, String> = paths
            .iter()
            .map(|p| normalize(p))
            .zip(names.iter().cloned())
            .collect();
        let landed: std::collections::HashSet<PathBuf> =
            dests.iter().map(|d| normalize(&d.src)).collect();
        let (on_dest, not_landed): (Vec<PathBuf>, Vec<PathBuf>) = paths
            .iter()
            .map(|p| normalize(p))
            .partition(|p| landed.contains(p));
        // Of the top-level items that arrived at the destination, those that have no row of items
        // that were not carried. The ones that have one are "the destination was made but the
        // source remains too".
        let (copied, incomplete) = sources_cleared_by_verify(on_dest, &not_transferred, true);
        undo.mark_sources_retained(src_fs, &incomplete);
        // Top-level items that appear neither in the landings nor in the rows of items that were not
        // carried. The unattended mode **descended** into the folder and carried the children
        // individually, because one of that name is at the destination (skip, keep both;
        // `expand_colliding_folders`) or comes from this transfer too (`merged_folders`), and there
        // is no landing of the top item itself. With a shell move the descended shell would
        // also be cleaned up, but here it is a copy, so even after carrying the children the source
        // remains entirely. **Do not leave it silently** — mark that it was kept, and show it in the
        // list.
        let reported: std::collections::HashSet<PathBuf> = not_transferred
            .iter()
            .map(|u| normalize(&u.top_src))
            .collect();
        let descended: Vec<PathBuf> = not_landed
            .into_iter()
            .filter(|p| !reported.contains(p))
            .collect();
        undo.mark_sources_retained(src_fs, &descended);
        unfinished.extend(src_fs, not_transferred);
        // If the transfer itself failed or was interrupted, that error tells that it did not arrive
        // (no row is added).
        if copy_res.is_ok() {
            unfinished.extend(
                src_fs,
                descended
                    .into_iter()
                    .map(|p| crate::domain::file_system::UnfinishedItem {
                        name: name_by_path
                            .get(&p)
                            .cloned()
                            .unwrap_or_else(|| p.to_string_lossy().into_owned()),
                        top_src: p.clone(),
                        src: p,
                        rel_dir: Vec::new(),
                        kind: crate::domain::file_system::UnfinishedKind::NotVerified,
                        landed_name: None,
                    }),
            );
        }

        // Permissions and times are applied to the results of what finished being carried (the same
        // as copy). Adjust with the move's setting value and note the pre-adjustment state in the
        // history (the same as the native-move arm).
        let (snapshots, acl_res) =
            adjust_transfer_acl(self.dest_fs.as_ref(), &dests, &merged_folders, &acl);
        undo.add_acl_snapshots(snapshots);
        restore_native_dir_times(
            self.dest_fs.as_ref(),
            &paths,
            &dir_times,
            &dests,
            &merged_folders,
        );
        undo.changed_any |= changed_folders;
        undo.add_native(src_fs, (&self.dest_fs, &self.dest), &paths, dests);
        undo.exact_sent_dirs.extend(exact_opened);
        // The sources are still there: this is a copy, and they are deleted below.
        undo.add_merged_arrivals(src_fs, &self.dest_fs, merged_arrivals, false);

        // If the pairs could not be noted, nothing can be compared — leave everything as
        // "unverified" (the safe side).
        let target = match verify_pairs {
            Some(pairs) => crate::application::copy_verify::VerifyTargets::Pairs {
                src_fs: src_fs.clone(),
                pairs,
            },
            None => crate::application::copy_verify::VerifyTargets::NotVerifiable {
                src_fs: src_fs.clone(),
                names: copied
                    .iter()
                    .map(|c| {
                        name_by_path
                            .get(c)
                            .cloned()
                            .unwrap_or_else(|| c.to_string_lossy().into_owned())
                    })
                    .collect(),
                srcs: copied.clone(),
            },
        };
        let (copied, verify_res) = self.verify_before_delete(
            ctx,
            src_fs,
            target,
            copied,
            matches!(copy_res, Err(AppError::OperationCancelled)),
            // The source is local (not an archive), so no key is asked for.
            None,
            undo,
            unfinished,
        );
        let del_res = self.delete_moved_sources(ctx, src_fs, copied, &name_by_path, undo);
        copy_res.and(acl_res).and(verify_res).and(del_res)
    }

    /// Compares **before** deleting the sources and returns only the sources that may be deleted
    /// (#2621). In the returned `Result`, only a cancellation of the comparison is `Err`.
    ///
    /// The sources of the top-level items that did not match or could not be compared are kept —
    /// deleting the source while the destination is broken cannot be undone. The kept items are
    /// marked as the "source remains too" intermediate state, the same as a deletion failure, and
    /// the comparison rows are put in the list. If `transfer_cancelled`, no comparison is done
    /// either (the user wanted to stop) — nothing was compared, so not a single one is deleted.
    #[allow(clippy::too_many_arguments)]
    fn verify_before_delete(
        &self,
        ctx: &JobContext,
        src_fs: &Arc<dyn FileSystem>,
        target: crate::application::copy_verify::VerifyTargets,
        copied: Vec<PathBuf>,
        transfer_cancelled: bool,
        password: crate::domain::file_system::PasswordSource<'_>,
        undo: &mut TransferUndoAccumulator,
        unfinished: &mut super::UnfinishedRows,
    ) -> (Vec<PathBuf>, Result<(), AppError>) {
        let (issues, res) = if transfer_cancelled {
            (
                super::UnfinishedRows::new(),
                Err(AppError::OperationCancelled),
            )
        } else {
            crate::application::copy_verify::verify_targets(
                vec![target],
                self.dest_fs.as_ref(),
                password,
                Some(ctx.cancellation_token),
                ctx.progress,
            )
        };
        let (clear, keep) = sources_cleared_by_verify(copied, issues.items(), res.is_ok());
        undo.mark_sources_retained(src_fs, &keep);
        unfinished.append(issues);
        (clear, res)
    }

    /// Deletes the sources that have been carried (and passed the comparison). Items that were not
    /// deleted are marked as having their source remain.
    fn delete_moved_sources(
        &self,
        ctx: &JobContext,
        src_fs: &Arc<dyn FileSystem>,
        copied: Vec<PathBuf>,
        name_by_path: &std::collections::HashMap<PathBuf, String>,
        undo: &mut TransferUndoAccumulator,
    ) -> Result<(), AppError> {
        if copied.is_empty() {
            return Ok(());
        }
        // Look up the display names corresponding to the items to delete (when the source is GD,
        // show the real name rather than the file_id).
        let copied_names: Vec<String> = copied
            .iter()
            .map(|p| {
                name_by_path
                    .get(p)
                    .cloned()
                    .unwrap_or_else(|| p.to_string_lossy().to_string())
            })
            .collect();
        let (del_outcome, del_res) = src_fs
            .as_writable()
            .map(|w| {
                // The source deletion of a cross-FS move. The path inside the Recycle Bin
                // (`trashed`) is not used for Undo (because the inverse operation is done on the
                // destination side), so it is not used. The items that vanished (`deleted`) are
                // used below to work out which sources remained.
                w.delete_items_partial(
                    &copied,
                    Some(&copied_names),
                    self.hwnd,
                    Some(ctx.progress),
                    Some(ctx.cancellation_token),
                )
            })
            .unwrap_or_else(|| (DeleteOutcome::none(), Err(unsupported_write_err())));

        // If the source deletion failed, it is the intermediate state "copied, but the source
        // remains too". Mark it so that the completed items are not recorded as a reversible Move
        // (#544 Phase 2).
        if del_res.is_err() {
            // Even if the bulk deletion dies midway, the items that vanished appear in the results
            // (#1764). Record as having their source remain only the items that did not vanish —
            // if all of them were made remaining, the tags under the items that vanished would
            // become debris (#2531 PR review P2).
            let deleted: std::collections::HashSet<&PathBuf> = del_outcome.deleted.iter().collect();
            let left: Vec<PathBuf> = copied
                .iter()
                .filter(|p| !deleted.contains(p))
                .cloned()
                .collect();
            undo.mark_sources_retained(src_fs, &left);
        }
        del_res
    }
}

impl FileJob for MoveJob {
    fn op_type(&self) -> usize {
        file_op::MOVE_ITEMS
    }

    fn resource_keys(&self) -> Vec<ResourceKey> {
        transfer_keys(
            self.items
                .iter()
                .map(|item| (item.fs.as_ref(), item.path.as_path())),
            self.dest_fs.as_ref(),
            &self.dest,
        )
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // The list of items that were not carried (#1904). The reason it is prepared before the
        // expansion is the same as for Copy.
        let mut unfinished = super::UnfinishedRows::new();

        // The expansion of descendants (#1984) is also the same as Copy. **Fixing only the copy and
        // forgetting the move** is the most common way for a feature with paired verbs to fall (the
        // same reason `new_name` was added to `move_one` in #1479). A lift (#1439) is also expanded
        // at the same entrance.
        let mut expansion = super::flatten_descend::expand_descended(
            &self.items,
            ctx.progress,
            ctx.cancellation_token,
            &mut unfinished,
            &crate::infrastructure::item_metadata::MetadataResolver,
            Some(transfer_name_rule(self.dest_fs.as_ref(), &self.dest)),
        )?;

        // Whether a transfer with an include mask ends without carrying even one item (#2577). If it
        // is empty although nothing was missed, the UI tells with a toast that the approved
        // transfer did nothing (`TransferReport::nothing_matched`).
        let nothing_matched = self.items.iter().any(|s| s.include_mask().is_some())
            && expansion.items.is_empty()
            && unfinished.is_empty();

        // Without a confirmation, items that would land on the same name are settled before anything
        // is grouped, because no route sees all of them (#3404).
        let settled = super::same_name::settle(
            &mut expansion,
            self.unattended,
            true,
            self.dest_fs.as_ref(),
            &self.dest,
            &mut unfinished,
            ctx.cancellation_token,
        )?;
        // `opened` (#2029) is kept to hand to the cleanup after the carrying is done
        // (`remove_emptied_sources`) — a cleanup for **move only**; copy does not call it.
        let super::flatten_descend::DescendExpansion {
            items,
            placements,
            opened,
            ensure_dirs,
        } = expansion;

        // Share one ConflictResolver across the whole job (the same as Copy; the count is the one
        // after the expansion).
        let mut conflict = ConflictResolver::for_policy(
            ctx.ui,
            items.len() > 1,
            self.unattended,
            self.timestamp_tolerance,
        );

        // Aggregate "the destinations actually created" for the Undo infrastructure (#560) (the
        // same as Copy).
        let mut undo = TransferUndoAccumulator::new();
        undo.note_descended(placements);
        undo.note_settled(&settled);
        let gone = gone_before(
            &self.probe_sources,
            self.items
                .iter()
                .map(|owner| (owner.path.as_path(), &owner.fs)),
            ctx,
        )?;
        let mut groups = group_transfer_items(&items);
        if conflict.tracks_own_items() && items.len() + ensure_dirs.len() > 1 {
            groups =
                super::same_name::separate_repeats(groups, &ensure_dirs, self.dest_fs.as_ref());
        }
        undo.note_src_fs_count(distinct_src_fs_count(&groups));
        // The cache of creation destinations for the intermediate folders made by the
        // hierarchy-preserving copy (#1645) (the same as Copy).
        let mut dir_cache = std::collections::HashMap::new();

        // As with Copy, so that the completed destinations can be carried to the Undo
        // infrastructure even on a mid-way failure, `undo.finish()` is always run at the end
        // regardless of the result (#544). The loop is run in a closure that closes over the
        // mutable borrow. The number of groups the transfer loop **started** (counted at the point
        // it passes `ensure_dest_subdir`). When it stops on a failure, the groups after that have
        // never been tried (#2638).
        let reached = std::cell::Cell::new(0usize);
        // Whether the folders without an item of their own were created (#3404).
        let dirs_ensured = std::cell::Cell::new(false);
        let result = (|| -> Result<(), AppError> {
            // Whether the missing destination has been created (#3098; the same placement and
            // reasons as Copy — before `reached` counts the group).
            let mut dest_ensured = false;
            if !ensure_dirs.is_empty() {
                ensure_dest_dir_if_absent(self.dest_fs.as_ref(), &self.dest)?;
                dest_ensured = true;
            }
            // A folder whose contents were all excluded by the exclusion expansion (#1406) has no
            // items to carry, so only the container is created at the destination ahead of the
            // groups (the creation destinations are shared with the same cache as the groups).
            for rel_dir in &ensure_dirs {
                let made =
                    ensure_dest_subdir(self.dest_fs.as_ref(), &self.dest, rel_dir, &mut dir_cache)?;
                // An item with the name of this folder must not replace it (#3404).
                super::same_name::enter_dir(
                    &mut conflict,
                    self.dest_fs.as_ref(),
                    &self.dest,
                    rel_dir,
                    made,
                    &dir_cache,
                );
            }
            confirm_merged_dirs(self.dest_fs.as_ref(), &settled, &dir_cache)?;
            dirs_ensured.set(true);
            for (gi, group) in groups.iter().enumerate() {
                let src_fs = group.fs.clone();
                let rel_dir = group.rel_dir.clone();
                let native = use_native_transfer(src_fs.as_ref(), self.dest_fs.as_ref());
                if !dest_ensured && !native {
                    ensure_dest_dir_if_absent(self.dest_fs.as_ref(), &self.dest)?;
                    dest_ensured = true;
                }
                let dest = ensure_dest_subdir(
                    self.dest_fs.as_ref(),
                    &self.dest,
                    &rel_dir,
                    &mut dir_cache,
                )?;
                let dest = super::same_name::enter_dir(
                    &mut conflict,
                    self.dest_fs.as_ref(),
                    &self.dest,
                    &rel_dir,
                    dest,
                    &dir_cache,
                );
                reached.set(gi + 1);
                let (paths, names, dest_names) = group.split();
                super::same_name::announce_repeat(
                    &mut conflict,
                    self.dest_fs.as_ref(),
                    &dest,
                    group,
                );
                let landed_before = undo.items.len();
                if native && self.rewrites_on_native_move(&src_fs, &paths, &dest) {
                    // A native move across volumes has the shell do the copy and the deletion in one
                    // go, and a comparison cannot be inserted in between. If verification is on,
                    // split it ourselves into copy → compare → delete (#2621).
                    self.move_by_verified_native_copy(
                        ctx,
                        &src_fs,
                        paths,
                        names,
                        dest_names,
                        dest.clone(),
                        &mut conflict,
                        &mut undo,
                        &mut unfinished,
                    )?;
                    super::same_name::note_carried(
                        &mut conflict,
                        self.dest_fs.as_ref(),
                        &dest,
                        group,
                        &undo.items[landed_before..],
                    );
                } else if native {
                    // **For a move it has to be captured before the transfer** (#1486). By the time
                    // the carrying is done the source is gone, and a transfer left to the shell
                    // cannot be peeked at midway.
                    let dir_times = capture_native_dir_times(
                        self.preserve_dir_timestamps,
                        src_fs.as_ref(),
                        self.dest_fs.as_ref(),
                        &paths,
                        ctx.cancellation_token,
                    );
                    // The same holds for the permissions of `move_acl = "preserve"` (#2970).
                    let acl = capture_move_acl(src_fs.as_ref(), &paths, &dest, false, &self.acl);
                    // A native transfer within the same instance. The local FS captures and returns
                    // the real destinations and whether anything was overwritten (Undo is possible),
                    // while most clouds return an empty Vec (capture unsupported = excluded from
                    // Undo). MEGA returns the real destination of a move (for the tag following,
                    // #2755), but a move within the same cloud FS is excluded from Undo by
                    // `build_transfer_record` regardless of whether there is a real destination (a
                    // requirement on the Recycle Bin capability). `add_native` judges a count
                    // mismatch, an overwrite and a descent (a merge into an existing folder, #2528)
                    // as irreversible.
                    //
                    // As with Copy, **take in the results first even on failure** (#1720). Even if
                    // a move has missed items, the other items have actually moved, so if they are
                    // not in the history the means to put them back vanishes.
                    let (outcome, res) = src_fs
                        .as_writable()
                        .map(|w| {
                            w.move_items_partial(
                                &paths,
                                Some(&names),
                                Some(&dest_names),
                                &dest,
                                self.hwnd,
                                &mut conflict,
                                Some(ctx.progress),
                                Some(ctx.cancellation_token),
                            )
                        })
                        .unwrap_or_else(|| {
                            (NativeCopyOutcome::default(), Err(unsupported_write_err()))
                        });
                    // In a move `reproduced_dir_times` is always empty (the container is not
                    // re-created).
                    let NativeCopyOutcome {
                        dests,
                        unfinished: not_transferred,
                        merged_folders,
                        changed_folders,
                        exact_opened,
                        merged_arrivals,
                        ..
                    } = outcome;
                    if super::same_name::list_kept_repeat(&conflict, group, &mut unfinished) {
                        undo.mark_sources_retained(&src_fs, &paths);
                        undo.clean = false;
                        res?;
                        continue;
                    }
                    super::same_name::list_skipped(
                        &conflict,
                        self.dest_fs.as_ref(),
                        group,
                        &not_transferred,
                        &mut unfinished,
                    );
                    unfinished.extend(&src_fs, not_transferred);
                    // The access-rights adjustment (#1583). A move is a **re-attachment of the same
                    // object**, so the pre-adjustment state is noted and carried to the history —
                    // because the restoring transfer does not bring the permissions back.
                    let (snapshots, acl_res) =
                        adjust_transfer_acl(self.dest_fs.as_ref(), &dests, &merged_folders, &acl);
                    undo.add_acl_snapshots(snapshots);
                    // A move within the same volume has the OS re-attach the object together with
                    // its times, so here it is a no-op that merely rewrites the same value. It
                    // takes effect across volumes (measured).
                    restore_native_dir_times(
                        self.dest_fs.as_ref(),
                        &paths,
                        &dir_times,
                        &dests,
                        &merged_folders,
                    );
                    undo.changed_any |= changed_folders;
                    undo.add_native(&src_fs, (&self.dest_fs, &self.dest), &paths, dests);
                    undo.exact_sent_dirs.extend(exact_opened);
                    undo.add_merged_arrivals(&src_fs, &self.dest_fs, merged_arrivals, true);
                    res.and(acl_res)?;
                    super::same_name::note_carried(
                        &mut conflict,
                        self.dest_fs.as_ref(),
                        &dest,
                        group,
                        &undo.items[landed_before..],
                    );
                } else {
                    // A self-move of an archive (#1477) is refused **before anything is written**. If
                    // the source were deleted after committing to the archive, the only entity (the
                    // archive file itself, or the same entry inside the archive) would be lost. The
                    // last bastion for submissions that do not pass through the UI guard
                    // (`evaluate_drop`) (Undo/Redo, external drops, etc.).
                    refuse_archive_self_move(
                        src_fs.as_ref(),
                        self.dest_fs.as_ref(),
                        &paths,
                        &names,
                        &dest_names,
                        &dest,
                    )?;
                    // Between different FSs, or within the same FS that does not support native
                    // transfer, copy first and then delete "only the successfully copied items"
                    // from the source FS (so that uncopied items are not deleted on a partial
                    // failure). To show the real name in the later deletion, the path → display name
                    // mapping is kept (#467). The name column of the list (#1904) uses `names` as it
                    // is — it must be passed in the same order as `paths`, and cannot be built from
                    // `name_by_path` (which has no order).
                    let name_by_path: std::collections::HashMap<PathBuf, String> =
                        paths.iter().cloned().zip(names.iter().cloned()).collect();
                    // A move out of an archive is a route the user started explicitly, so asking for
                    // the key is fine (#2187). A move from an archive (ZIP, #1477) comes here (the
                    // source can be deleted only when the archive is writable, and
                    // `sources_writable_or_warn` rejects it earlier). It is the same line as its pair
                    // in Copy, so they are kept aligned.
                    let password_source = ctx.archive_password.map(|store| {
                        crate::application::archive_password::JobArchivePassword::new(store, ctx.ui)
                    });
                    let password = password_source
                        .as_ref()
                        .map(|s| s as &dyn crate::domain::file_system::ArchivePasswordSource);
                    // The targets of the verification (#2621). Gather the pairs of files that finished
                    // being written (the convention is the same as CopyJob).
                    let verify_cell = std::cell::RefCell::new(Vec::new());
                    let (outcomes, not_transferred, copy_res) = cross_fs_copy_items(
                        paths,
                        Some(&names),
                        Some(&dest_names),
                        src_fs.clone(),
                        dest,
                        self.dest_fs.clone(),
                        ctx.progress,
                        Some(ctx.cancellation_token),
                        &mut conflict,
                        self.preserve_dir_timestamps,
                        password,
                        self.verify.then_some(&verify_cell),
                    );

                    undo.add_streaming(&src_fs, &self.dest_fs, &outcomes);
                    undo.name_streamed_landings(&self.dest_fs, &outcomes);
                    unfinished.extend(&src_fs, not_transferred);

                    // An item that was converted and written out keeps its source (#1874). It is the
                    // intermediate state "the destination was made but the source remains too", and
                    // suppresses the reversible Move record — otherwise Undo would try to put the
                    // `.docx` back on top of the Google Doc that still exists. Mark per item
                    // (#2543) — the job-wide mark is derived from there.
                    undo.mark_sources_retained(&src_fs, &sources_kept_by_conversion(&outcomes));

                    let mut copied: Vec<PathBuf> = sources_safe_to_delete(outcomes);

                    // Compare **before** deleting the sources (#2621). The sources of the top-level
                    // items that did not match or could not be compared are kept — deleting the
                    // source while the destination is broken cannot be undone. The kept items are
                    // marked as the "source remains too" intermediate state, the same as a deletion
                    // failure.
                    //
                    // **Compare per group, then delete.** If the comparison were done all at once
                    // after all groups finished being carried, then when the transfer failed in a
                    // middle group there would be no occasion to delete the sources of the earlier
                    // groups (moves so far deleted what could be carried).
                    let mut verify_res = Ok(());
                    if self.verify {
                        let (clear, res) = self.verify_before_delete(
                            ctx,
                            &src_fs,
                            crate::application::copy_verify::VerifyTargets::Pairs {
                                src_fs: src_fs.clone(),
                                pairs: verify_cell.into_inner(),
                            },
                            copied,
                            matches!(copy_res, Err(AppError::OperationCancelled)),
                            password,
                            &mut undo,
                            &mut unfinished,
                        );
                        copied = clear;
                        verify_res = res;
                    }

                    let del_res =
                        self.delete_moved_sources(ctx, &src_fs, copied, &name_by_path, &mut undo);

                    // Propagate the copy's error with priority, then the comparison (only a
                    // cancellation is `Err`), and finally the deletion's error.
                    copy_res.and(verify_res).and(del_res)?;
                }
            }
            Ok(())
        })();

        // The subsequent groups have never been tried (#2638). If it stopped on a failure, put them
        // in the list as not attempted. **A cancellation is not put in** (the same convention as
        // #2632 — the user stopped it). The decision uses the `result` of the transfer loop, before
        // the verification. Only once at the merge point, not at each `?`.
        if let Err(e) = &result
            && !matches!(e, AppError::OperationCancelled)
        {
            untried_group_rows(&groups[reached.get()..], &mut unfinished);
        }
        if dirs_ensured.get() && !matches!(result, Err(AppError::OperationCancelled)) {
            undo.changed_any |= !settled.merged_dirs.is_empty();
            restore_merged_dir_times(
                self.preserve_dir_timestamps,
                self.dest_fs.as_ref(),
                &settled,
                &dir_cache,
            );
        }

        // The cleanup of the source folders that were opened (#2029). **Move only** — in a copy it
        // is correct for the source to remain. **It runs even for a failed transfer** (a folder may
        // have become empty only for the part of the children that could be carried, and leaving
        // those would pile up shells that look "moved but only copied"). A cancellation is the
        // exception — the user stopped it, so no round trips are added to the cloud.
        // Nor does it run if the folders of the destination could not be created: nothing was carried,
        // and an empty source folder would be lost (#3404).
        if dirs_ensured.get() && !matches!(result, Err(AppError::OperationCancelled)) {
            let removed =
                super::flatten_descend::remove_emptied_sources(opened, ctx.cancellation_token);
            undo.note_removed_sources(removed);
        }
        // The intermediate folders under the destination that were confirmed or created (#2784).
        // The new ID of a folder that the Undo's restoring transfer re-created is used for
        // re-attaching tags.
        undo.note_ensured_dirs(dir_cache);

        undo.note_unarrived(&unfinished);
        undo.name_partial_landings(self.dest_fs.as_ref());
        undo.note_gone_sources(
            gone,
            self.dest_fs.as_ref(),
            ctx,
            on_local_disk(self.dest_fs.as_ref()),
        );
        undo.finish(&conflict, ctx);
        // The list is written to a **separate slot** from the Undo record (#1904). `undo.finish`
        // drops the record if there was even one overwrite, but the list must be shown precisely
        // for such a transfer.
        //
        // `sources` is the item list **after the expansion** (#1984). The descent aggregation
        // expands folders into their descendant files at the entrance, so the top-level items from
        // there on are not in the list at submission time — the list the job actually handled is
        // passed so that the list's retry can find the owner.
        let (unfinished, unfinished_src_fs) = unfinished.into_parts();
        *ctx.transfer_report.borrow_mut() = Some(super::TransferReport {
            unfinished,
            unfinished_src_fs,
            // The items that were not carried and the folders taken apart own rows too (#3404).
            sources: [items, settled.left, settled.opened].concat(),
            nothing_matched,
        });
        result
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        transfer_subjects(&self.items, Some(&self.dest))
    }
}

pub struct DuplicateJob {
    /// The items to duplicate. The same shape for one item or several (#1427). The names have been
    /// resolved before submission by [`DuplicateNameResolveJob`], and are guaranteed not to
    /// duplicate per destination (the destination became per item in #2261).
    pub items: Vec<super::DuplicateItem>,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
    /// The adjustment applied to the access rights of the duplicate destination (#1583). It comes
    /// from **the same setting as copy** (`copy_acl`) — the duplicate is also a "newly created
    /// object", and the inheritance block comes off in the same way.
    pub acl: crate::domain::acl::AclAction,
    /// Source paths that the job asks about before duplicating (#3465). Those that are certainly
    /// absent go to [`TransferUndoInfo::gone_sources`]. A probe whose `item` is none of the
    /// items' `source` is ignored; empty = no query.
    pub probe_sources: Vec<super::SourceProbe>,
}

impl FileJob for DuplicateJob {
    fn op_type(&self) -> usize {
        file_op::DUPLICATE_ITEM
    }

    /// Both the source and the destination live inside `fs` (the same FS), so the per-item
    /// destination alone is enough (#2261). Even if several items are duplicated into the same
    /// folder, the destination keys are merged into one.
    ///
    /// **`All` is not the one that deduplication drops; it swallows everything** (the same convention
    /// as [`transfer_keys`]). `conflicts` is always true against `All`, so if another key went in
    /// first, `All` would be discarded as "already present", and the job would run concurrently
    /// with another job that uses a destination that could not be resolved.
    fn resource_keys(&self) -> Vec<ResourceKey> {
        let mut keys: Vec<ResourceKey> = Vec::new();
        for item in &self.items {
            let key = resource_key_of(self.fs.as_ref(), &item.dest_dir.fs_boundary_path());
            if matches!(key, ResourceKey::All) {
                return vec![ResourceKey::All];
            }
            if !keys.iter().any(|k| super::scheduler::conflicts(k, &key)) {
                keys.push(key);
            }
        }
        keys
    }

    /// Duplicates each item in order and carries **only what was actually created** to the Undo
    /// infrastructure (#1427).
    ///
    /// The remaining items are not dropped on a single failure because a multi-selection
    /// duplicate is "N independent creations" (not an operation that piles items into one
    /// destination, like a transfer). Irregular names (a trailing period, etc.) are rejected by
    /// [`WritableFileSystem::duplicate_item`] before it hands them to the shell, so it would make
    /// no sense for one of them in the selection to make all the others fail (#1720).
    ///
    /// There are three ways the returned error is decided. **When not a single item could be
    /// created, the first error is returned as is** — the reason is the only clue, and swallowing
    /// it would make the failure of a single duplicate coarser than it is today. When at least one
    /// item was created, the error is [`AppError::ItemsNotTransferred`] naming the **source
    /// names** that were missed (all we know for sure is "this one was not created"). Cancellation
    /// takes priority over both — it is the user's own action, so only the fact that the job was
    /// cut short there is returned.
    ///
    /// The successful part is written out **regardless of success or failure**. If it were not
    /// piled up, a partial run would not stay in the history, and the next `Z` would undo the
    /// unrelated operation before it (the same reason as #935 / #1720).
    ///
    /// # Cutting off a numbered series (#2677)
    ///
    /// In a batch where the same `source` appears several times (a numbered series with a
    /// specified number of copies), when one item of that source fails (an `Err` other than
    /// `OperationCancelled`), **the rest of that source is not tried** and is reported as missed
    /// (other sources continue). The reported name is `new_name` if that source appears several
    /// times in the batch (to tell which number of the series it was), otherwise `display_name`.
    /// This guarantees that "the results of each source are contiguous from the head of that
    /// source's item sequence" — the Undo side matches the results against the items in order of
    /// appearance, so a series with a gap in the middle would be mismatched.
    ///
    /// Before the loop, [`probe_sources`](Self::probe_sources) are asked and the certainly absent
    /// ones go to [`TransferUndoInfo::gone_sources`] (#3465); neither a duplicate (#3466) nor its
    /// Redo must tag a key that has no file in the folder it created.
    ///
    /// The cancel flag is checked both **between items** (this loop) and **inside an item**
    /// (`ctx.cancellation_token` passed to `duplicate_item`; #2066). With only the check between
    /// items, "Cancel Job" would never take effect, because the user usually selects just
    /// one item.
    ///
    /// # The **partial products** of an item that stopped midway are also put into the results (#2066 PR review P1)
    ///
    /// Attribution is **settled by the FS through the return value of
    /// [`WritableFileSystem::duplicate_item`], `(Option<PathBuf>, Result<(), AppError>)`** — for
    /// the hierarchy-preserving copy of a folder, the real id of the container the FS created; for
    /// S3, the destination key of any item that was carried over; for local, the destination that
    /// remained after the shell transfer. We do not adopt a synthesized path
    /// (`join_child(dest_dir, new_name)`) plus an `exists` comparison before and after the call.
    /// On an FS with flat IDs such as Google Drive / Box, a synthesized path is not a valid id and
    /// `exists` is always false, so it cannot be resolved, and even on path-based FSs a comparison
    /// before and after the call was a TOCTOU that drags in a same-named creation by another
    /// process. **The responsibility to "not return an item that existed before the call" lies with
    /// the FS** (see the doc of `.0`).
    ///
    /// [`WritableFileSystem::duplicate_item`]: crate::domain::WritableFileSystem::duplicate_item
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        let total = self.items.len();
        let gone = probe_gone_sources(
            &self.probe_sources,
            self.items
                .iter()
                .map(|owner| (owner.source.as_path(), &self.fs)),
            ctx.cancellation_token,
            ctx.progress,
        );
        let mut created: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut skipped: Vec<String> = Vec::new();
        let mut first_error: Option<AppError> = None;
        let mut cancelled = false;
        // Numbered series (#2677): in a batch where the same `source` appears several times, when
        // one item of that source fails, the rest are not tried. The reported name of a missed
        // item is also `new_name`, only for that source.
        let repeated =
            |source: &PathBuf| self.items.iter().filter(|x| &x.source == source).count() > 1;
        let skipped_name = |item: &super::DuplicateItem| {
            if repeated(&item.source) {
                item.new_name.clone()
            } else {
                item.display_name.clone()
            }
        };
        let mut failed_sources: Vec<&PathBuf> = Vec::new();
        for (i, item) in self.items.iter().enumerate() {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                cancelled = true;
                break;
            }
            if failed_sources.contains(&&item.source) {
                skipped.push(skipped_name(item));
                continue;
            }
            report_named_item_progress(ctx, total, i, item.display_name.clone());
            let dest_dir = item.dest_dir.fs_boundary_path();
            let (made, res) = w.duplicate_item(
                &item.source,
                &dest_dir,
                &item.new_name,
                self.hwnd,
                Some(ctx.cancellation_token),
            );
            // Use the FS's return value as the product as is (regardless of success or failure; see
            // the section in the doc). `None` despite `Ok` is a contract violation, but filling in
            // a synthesized path is better than dropping the result.
            if let Some(made) = made {
                created.push((item.source.clone(), made));
            } else if res.is_ok() {
                log::warn!(
                    "duplicate_item returned Ok but did not return the path of the product: {:?}",
                    item.source
                );
                created.push((
                    item.source.clone(),
                    crate::domain::fs_boundary_path::join_child(&dest_dir, &item.new_name),
                ));
            }
            match res {
                Ok(()) => {}
                // The user canceled (job list, progress dialog, shell window). Do not continue
                // with the rest.
                Err(AppError::OperationCancelled) => {
                    cancelled = true;
                    break;
                }
                Err(e) => {
                    skipped.push(skipped_name(item));
                    failed_sources.push(&item.source);
                    first_error.get_or_insert(e);
                }
            }
        }
        let clean = !cancelled && skipped.is_empty();
        // The permission adjustment (#1583) is applied to **only what could be created**. A
        // duplicate is created after a unique name has been resolved, so no overwrite happens and
        // `overwrote` is always false. The record from before the adjustment is not carried back
        // — Undo sends the products to the Recycle Bin, so the adjustment disappears with them
        // (the same as copy).
        let dests: Vec<TransferDest> = created
            .iter()
            .map(|(src, dest)| TransferDest {
                src: src.clone(),
                dest: dest.clone(),
                overwrote: false,
            })
            .collect();
        let (_snapshots, acl_res) = adjust_transfer_acl(self.fs.as_ref(), &dests, &[], &self.acl);
        let products: Vec<Product> = created
            .iter()
            .map(|(src, dest)| Product {
                fs: self.fs.as_ref(),
                src,
                dest,
                noted: &[],
                all_noted: false,
            })
            .collect();
        let gone_sources = gone_after_transfer(
            gone,
            &products,
            self.fs.as_ref(),
            ctx.cancellation_token,
            ctx.progress,
            |_| false,
        );
        *ctx.transfer_undo.borrow_mut() = Some(TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            item_src_fs: vec![super::SourceFs(self.fs.clone()); created.len()],
            items: created.clone(),
            clean,
            // A duplicate is created after a unique name has been resolved, so no overwrite
            // happens, and it has nothing to do with a move's leftover source.
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources,
        });
        if cancelled {
            return Err(AppError::OperationCancelled);
        }
        // `first_error` being `Some` and `skipped` being non-empty are equivalent (both are
        // pushed in the same arm). Branching on `skipped.is_empty()` here would mean filling in an
        // unreachable "failed without an error" branch.
        // The error of the duplicate itself takes priority. "Could not be created" is what should
        // be fixed first, and a permission mismatch can only be stated for the items that were
        // created (the same order as the two transfers).
        match first_error {
            None => acl_res,
            Some(e) if created.is_empty() => Err(e),
            Some(_) => Err(AppError::ItemsNotTransferred(
                crate::domain::error::summarize_names(skipped),
            )),
        }
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self.items.iter().map(|d| {
            let to = crate::domain::fs_boundary_path::join_child(
                &d.dest_dir.fs_boundary_path(),
                &d.new_name,
            );
            SubjectItem {
                to: Some(to.to_string_lossy().into_owned()),
                ..SubjectItem::of(d.display_name.clone(), &d.source)
            }
        });
        Some(OperationSubjects::new(items, None))
    }
}

// ─── DuplicateNameResolveJob (Concurrent lane) ────────────────────────────
// Resolves the unique name of a duplicate asynchronously (#1087). The result is sent to the UI as
// a custom window message through the dedicated `DuplicateNameResolvedNotifier`, and the UI side
// opens the input dialog after receiving it.

/// "Which items to resolve a duplicate name for, and into where" (#1087).
///
/// It also carries the identifiers of the submitter (`pane_index` / `view_id`) used to judge
/// whether the completion notification has gone stale.
#[derive(Clone)]
pub struct DuplicateNameResolveRequest {
    pub pane_index: usize,
    /// The submitting tab. The receiving side compares it with the current active tab to judge
    /// staleness.
    pub view_id: crate::application::roles_updater::ViewId,
    /// `(path (FS boundary form), display name, destination folder)` of the items to duplicate.
    /// The unique name is built on the display name. `file_name()` derived from the path is not
    /// used because on Google Drive / Box the default name would be the file_id (a convention
    /// from before #1087). Even a multi-selection (#1427) is bundled into one request — splitting
    /// the requests per item would clash with the UI side's design of holding only one wait
    /// (discarding rapid repeats).
    ///
    /// The destination is held **per item** (#2261). For a duplicate from search results, the
    /// parent folder differs per item, while in a normal view all items have the same value (the
    /// pane's current folder). On an FS with hierarchical paths it matches `source.parent()`, but
    /// it cannot be derived on an FS with flat IDs, so it is carried explicitly.
    pub items: Vec<(PathBuf, String, crate::domain::virtual_path::VirtualPath)>,
    /// The FS that the source and the destination of each item belong to.
    pub fs: Arc<dyn FileSystem>,
    /// When `Some`, `items` has exactly one entry, and that item is expanded into `count` copies
    /// (#2677). The result is already approved (the name dialog doubled as the approval, so the UI
    /// does not stack another confirmation).
    pub series: Option<DuplicateSeries>,
}

/// The specification of a numbered-series duplicate with a specified number of copies (#2677).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateSeries {
    /// The name of the first copy (the name settled in the dialog; used as is). The second and
    /// later ones are numbered based on it.
    pub first_name: String,
    /// The number of copies to create (including `first_name`).
    pub count: usize,
    /// The listing (location) of the submitting pane at the time of approval. The source key for
    /// tag following is built from it — by the time the result is received, the pane may be
    /// looking at a different location or a different tab, and re-deriving it on receipt would
    /// mix up the source.
    pub listing: crate::domain::virtual_path::VirtualPath,
}

/// The job that resolves the unique name of a duplicate. It runs via `thread::spawn` on the
/// Concurrent lane.
///
/// The reason to take it off the UI thread is that the decision **can stall**. `name_exists`
/// calls `WritableFileSystem::resolve_existing` / `FileSystem::exists`, which on cloud FSs
/// becomes synchronous HTTP through `block_on_async`. On SharePoint, one decision takes several
/// round trips including the site/drive resolution, and the search crushes the existing `foo~1`,
/// `foo~2` … one by one, so **the more often the same item is duplicated, the more round trips
/// there are**. With an unresponsive server it does not return until the timeout.
pub struct DuplicateNameResolveJob {
    pub request: DuplicateNameResolveRequest,
    pub duplicate_name_notifier: Arc<dyn super::DuplicateNameResolvedNotifier>,
}

impl FileJob for DuplicateNameResolveJob {
    fn op_type(&self) -> usize {
        file_op::RESOLVE_DUPLICATE_NAME
    }

    /// This is a read-type job with no progress dialog, so it runs on the Concurrent lane. If it
    /// were put on the Exclusive lane, the dialog would not open until the running copy, etc.
    /// finished.
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let cancelled = || {
            ctx.cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
        };
        // Check for cancellation just before execution. Do not run a request that, after being
        // submitted, has moved on to another location.
        if cancelled() {
            return Ok(());
        }
        let req = &self.request;
        if let Some(series) = &req.series {
            // Numbered-series mode (#2677): expand 1 item into `count` copies.
            debug_assert_eq!(
                req.items.len(),
                1,
                "name resolution for a numbered series accepts only 1 item"
            );
            let [(source, display_name, dest_dir)] = req.items.as_slice() else {
                log::warn!(
                    "name resolution for a numbered series accepts only 1 item (items={})",
                    req.items.len()
                );
                return Ok(());
            };
            let boundary = dest_dir.fs_boundary_path();
            let names = resolve_series_duplicate_names(
                &series.first_name,
                series.count,
                req.fs.name_equivalence(),
                |n| !cancelled() && name_exists(req.fs.as_ref(), &boundary, n),
            );
            if cancelled() {
                return Ok(());
            }
            self.duplicate_name_notifier.notify_duplicate_name_resolved(
                super::DuplicateNameResolvedPayload {
                    job_id: ctx.job_id,
                    pane_index: req.pane_index,
                    view_id: req.view_id,
                    items: names
                        .into_iter()
                        .map(|new_name| super::DuplicateItem {
                            source: source.clone(),
                            display_name: display_name.clone(),
                            new_name,
                            dest_dir: dest_dir.clone(),
                        })
                        .collect(),
                    fs: req.fs.clone(),
                    approved_listing: Some(series.listing.clone()),
                },
            );
            return Ok(());
        }
        // Check for cancellation **on every query**. The numbering crushes `foo~1`, `foo~2` … one
        // by one until a free number is found, so with a check only at the start, a job that was
        // supposed to be discarded would keep making the remaining round trips to the end (if the
        // user mashes the keys or navigates in a folder with many existing duplicates, the
        // synchronous HTTP of the discarded resolution overlaps with the new resolution). After
        // cancellation, it answers "free" to cut the search short, and the result is discarded by
        // the check right after this. With a multi-selection (#1427) the round trips grow by the
        // number of items, so a check at this granularity helps more than in the single case.
        // The reserved names are folded by the FS's name equivalence rule (PR#1744 review P2). If
        // only the reserved set were compared as raw strings while the existing-name check
        // (`name_exists`) folds, Box would treat `foo~2.txt` and `FOO~2.txt` as different and hand
        // out the same name twice.
        //
        // **The reserved set is kept independent per destination** (#2261). For a duplicate from
        // search results, the parent can differ per item, so folding them in one reserved set would
        // make same-named items in different folders avoid each other, and one of them would be
        // numbered unnecessarily. Group by destination (equality of `VirtualPath`) and call
        // `resolve_duplicate_names` for each group — the order of appearance keeps the original
        // order.
        struct DestGroup {
            dest_dir: crate::domain::virtual_path::VirtualPath,
            boundary: PathBuf,
            indices: Vec<usize>,
            display_names: Vec<String>,
        }
        let mut groups: Vec<DestGroup> = Vec::new();
        for (idx, (_, name, dest_dir)) in req.items.iter().enumerate() {
            match groups.iter_mut().find(|g| &g.dest_dir == dest_dir) {
                Some(g) => {
                    g.indices.push(idx);
                    g.display_names.push(name.clone());
                }
                None => groups.push(DestGroup {
                    dest_dir: dest_dir.clone(),
                    boundary: dest_dir.fs_boundary_path(),
                    indices: vec![idx],
                    display_names: vec![name.clone()],
                }),
            }
        }
        let mut resolved_names: Vec<Option<String>> = vec![None; req.items.len()];
        for group in &groups {
            if cancelled() {
                break;
            }
            let unique_names =
                resolve_duplicate_names(&group.display_names, req.fs.name_equivalence(), |n| {
                    !cancelled() && name_exists(req.fs.as_ref(), &group.boundary, n)
                });
            for (idx, name) in group.indices.iter().zip(unique_names) {
                resolved_names[*idx] = Some(name);
            }
        }
        // The check after resolution. If the user navigated away while a result was waited on for a
        // long time on an unresponsive FS, discard it (notifying would suddenly open a duplicate
        // dialog unrelated to where the user is now). Not notifying the half-finished names of a
        // search that was cut short is also the job of this check.
        if cancelled() {
            return Ok(());
        }
        self.duplicate_name_notifier.notify_duplicate_name_resolved(
            super::DuplicateNameResolvedPayload {
                job_id: ctx.job_id,
                pane_index: req.pane_index,
                view_id: req.view_id,
                items: req
                    .items
                    .iter()
                    .zip(resolved_names)
                    .map(
                        |((source, display_name, dest_dir), new_name)| super::DuplicateItem {
                            source: source.clone(),
                            display_name: display_name.clone(),
                            new_name: new_name.unwrap_or_default(),
                            dest_dir: dest_dir.clone(),
                        },
                    )
                    .collect(),
                fs: req.fs.clone(),
                approved_listing: None,
            },
        );
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

pub struct CompressJob {
    pub srcs: Vec<PathBuf>,
    pub src_fs: Arc<dyn FileSystem>,
    pub dest: PathBuf,
    /// The specification chosen in the UI (format #866 / password #1650). It takes effect
    /// independently of the extension of `dest`.
    ///
    /// In contrast to extraction ([`ExtractJob`]), which holds the key **store**
    /// (`ArchivePassword`), this holds the key **as the specification for this one job**. The key
    /// for creation is the value the user has just decided, which is a different thing from "a
    /// value remembered in order to open that archive".
    pub options: CompressOptions,
}

impl FileJob for CompressJob {
    fn op_type(&self) -> usize {
        file_op::COMPRESS_ITEMS
    }

    /// Each source item, and the archive to create (`dest`). The archive is created on the same
    /// FS as the source.
    fn resource_keys(&self) -> Vec<ResourceKey> {
        transfer_keys(
            self.srcs
                .iter()
                .map(|path| (self.src_fs.as_ref(), path.as_path())),
            self.src_fs.as_ref(),
            &self.dest,
        )
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        self.src_fs
            .as_compressible()
            .map(|c| {
                c.compress_items(
                    &self.srcs,
                    &self.dest,
                    &self.options,
                    None,
                    Some(ctx.progress),
                    Some(ctx.cancellation_token),
                )
            })
            .unwrap_or_else(|| Err(unsupported_compress_err()))
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self.srcs.iter().map(|p| SubjectItem::named_by_path(p));
        Some(OperationSubjects::new(items, Some(&self.dest)))
    }
}

pub struct ExtractJob {
    pub src: PathBuf,
    pub src_fs: Arc<dyn FileSystem>,
    pub dest: PathBuf,
    /// The specification chosen in the extract dialog (#1364). Like [`CompressJob::options`] on
    /// the creation side, it is held as **the specification for this one job** (remembering it is
    /// the settings side's job).
    pub options: crate::domain::archive_format::ExtractOptions,
}

impl FileJob for ExtractJob {
    fn op_type(&self) -> usize {
        file_op::EXTRACT_ITEMS
    }

    /// The archive (`src`) and the extraction destination (`dest`). Both are paths on `src_fs`.
    fn resource_keys(&self) -> Vec<ResourceKey> {
        transfer_keys(
            std::iter::once((self.src_fs.as_ref(), self.src.as_path())),
            self.src_fs.as_ref(),
            &self.dest,
        )
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // The job side holds a prompt only on the **routes the user started explicitly** —
        // extraction, and copy / move out of an archive (#2187) — while the provider side just
        // silently uses the key it holds. The key store is carried by
        // [`JobContext::archive_password`] (the wiring was made a single line in #1397 / #2187)
        // — the **same `Arc`** that was handed to the browsing-side provider, so a key entered
        // once here also takes effect as is for the listing and the preview.
        let password_source = ctx.archive_password.map(|store| {
            crate::application::archive_password::JobArchivePassword::new(store, ctx.ui)
        });
        self.src_fs
            .as_compressible()
            .map(|c| {
                c.extract_items(
                    &self.src,
                    &self.dest,
                    None,
                    password_source
                        .as_ref()
                        .map(|s| s as &dyn crate::domain::file_system::ArchivePasswordSource),
                    self.options,
                    Some(ctx.progress),
                    Some(ctx.cancellation_token),
                )
            })
            .unwrap_or_else(|| Err(unsupported_extract_err()))
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        Some(OperationSubjects::new(
            [SubjectItem::named_by_path(&self.src)],
            Some(&self.dest),
        ))
    }
}

/// The job that splits the selected file into parts of a specified size (#868).
///
/// The substance is [`file_split::split_file`](crate::application::file_split::split_file), which
/// works with only `open_read` + `open_write`, not with an FS capability (like
/// `CompressibleFileSystem`). This is only the job's container (handing over progress and the
/// cancellation token).
pub struct SplitFileJob {
    pub src: PathBuf,
    pub fs: Arc<dyn FileSystem>,
    pub dest_dir: PathBuf,
    /// The base name of the output parts. `base_name.001`, `.002`, … are created.
    pub base_name: String,
    /// The size of the original file (the denominator of the progress). The value the list holds
    /// is carried as is.
    pub total_bytes: u64,
    pub part_size: u64,
    /// The spelling of the size the user typed. It is inserted into the error text for when
    /// there are too many parts.
    pub size_display: String,
}

impl FileJob for SplitFileJob {
    fn op_type(&self) -> usize {
        file_op::SPLIT_FILE
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        crate::application::file_split::split_file(
            self.fs.as_ref(),
            &self.src,
            &self.base_name,
            &self.dest_dir,
            self.total_bytes,
            self.part_size,
            &self.size_display,
            Some(ctx.progress),
            Some(ctx.cancellation_token),
        )
        .map(|_| ())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        Some(OperationSubjects::new(
            [SubjectItem::named_by_path(&self.src)],
            Some(&self.dest_dir),
        ))
    }
}

/// The job that joins numbered parts into one file (#868). The reverse of [`SplitFileJob`].
pub struct JoinFilesJob {
    /// The real name of the selected part. On an FS with flat ids it cannot be restored from the
    /// path, so the value at the time of selection is carried (the same reason as #467). It may
    /// be a part in the middle; joining always starts from `.001`.
    pub selected_part: String,
    pub fs: Arc<dyn FileSystem>,
    pub dest_dir: PathBuf,
    /// The output file name (normally the original name with `.NNN` stripped).
    pub out_name: String,
}

impl FileJob for JoinFilesJob {
    fn op_type(&self) -> usize {
        file_op::JOIN_FILES
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        crate::application::file_split::join_files(
            self.fs.as_ref(),
            &self.selected_part,
            &self.dest_dir,
            &self.out_name,
            Some(ctx.progress),
            Some(ctx.cancellation_token),
        )
        .map(|_| ())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let out = crate::domain::fs_boundary_path::join_child(&self.dest_dir, &self.out_name);
        Some(OperationSubjects::new(
            [SubjectItem::of(self.out_name.clone(), &out)],
            Some(&self.dest_dir),
        ))
    }
}

/// The job that changes the timestamps of multiple targets in bulk (#939).
///
/// For each `(path, FileTimestamps)`, only the kinds that are `Some` are set, and `None` is left
/// as is. In the forward operation all entries hold the same date and time (the uniform value
/// specified in the dialog), while Undo holds the old value per item. The job side only "writes
/// the specified value" in both cases, so they can be handled symmetrically.
///
/// An item that fails is skipped and the job continues, and the failures are aggregated and
/// returned (#2672). Undo covers only what could be applied. If the connection itself is lost,
/// the rest is not tried and is included in the items that could not be changed.
pub struct UpdateTimestampsJob {
    pub entries: Vec<(PathBuf, FileTimestamps)>,
    /// The display names in the same order as `entries`. On cloud flat-ID paths `file_name`
    /// becomes the ID, so the submitting side carries them. If the index is out of range, it
    /// falls back to `path_display_name`.
    pub names: Vec<String>,
    pub fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
}

impl FileJob for UpdateTimestampsJob {
    fn op_type(&self) -> usize {
        file_op::UPDATE_TIMESTAMPS
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let Some(w) = self.fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        // The write batch (#1477). If it cannot be started, return without writing anything (and
        // without calling commit).
        w.begin_write_batch()?;
        let total = self.entries.len();
        let mut applied: Vec<PathBuf> = Vec::new();
        let mut applied_names: Vec<String> = Vec::new();
        let mut failures: Vec<(String, AppError)> = Vec::new();
        let mut untried: Vec<String> = Vec::new();
        let mut cancelled = false;
        let name_of = |i: usize, path: &std::path::Path| {
            self.names
                .get(i)
                .cloned()
                .unwrap_or_else(|| path_display_name(path))
        };
        for (i, (path, ts)) in self.entries.iter().enumerate() {
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                cancelled = true;
                break;
            }
            // Show the progress with the same display name as the failure notification (on a
            // flat-ID cloud, file_name is the ID) (#2674).
            report_named_item_progress(ctx, total, i, name_of(i, path));
            match w.update_timestamps(path, ts.created, ts.modified, ts.accessed, self.hwnd) {
                Ok(()) => {
                    applied.push(path.clone());
                    applied_names.push(name_of(i, path));
                }
                Err(e) => {
                    let lost = crate::domain::connection_provider::is_connection_lost(&e);
                    failures.push((name_of(i, path), e));
                    if lost {
                        // The connection itself was lost. Do not make the rest reconnect and
                        // re-authenticate one item at a time.
                        untried = self
                            .entries
                            .iter()
                            .enumerate()
                            .skip(i + 1)
                            .map(|(j, (p, _))| name_of(j, p))
                            .collect();
                        break;
                    }
                }
            }
        }
        // Commit the write batch (#1477). It is also called when the job was cut short by
        // cancellation or loss of the connection. If it fails, not a single one of the staged
        // writes has been committed — `AppError` is not `Clone`, so `ce` is put on the first item
        // that was counted as a success, and the rest are moved by name only to `untried` (the
        // items that could not be changed).
        if let Err(ce) = w.commit_write_batch()
            && !applied.is_empty()
        {
            let mut names = std::mem::take(&mut applied_names).into_iter();
            if let Some(first) = names.next() {
                failures.push((first, ce));
            }
            untried.extend(names);
            applied.clear();
        }
        write_applied_subset(ctx, applied, failures.is_empty() && !cancelled);
        bulk_change_result(
            self.entries.len() == 1,
            failures,
            untried,
            cancelled,
            |names, cause, mixed| AppError::TimestampsNotChanged {
                names,
                cause,
                mixed,
            },
        )
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        let items = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, (path, _))| match self.names.get(i) {
                Some(name) => SubjectItem::of(name.clone(), path),
                None => SubjectItem::named_by_path(path),
            });
        Some(OperationSubjects::new(items, None))
    }
}

// ─── RoleResolveJob (Concurrent lane) ─────────────────────────────────────
// Asynchronously resolves the roles (icons, etc.) of the visible range of ListView / TreeView.
// The result is sent to the UI as a custom window message through the dedicated
// `RoleResolvedNotifier`.

use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, ViewId};

/// The job that resolves the roles of the visible range. It runs via `thread::spawn` on the
/// Concurrent lane.
///
/// It resolves the role values with `resolver` and passes the result to the UI thread through
/// `role_notifier`.
pub struct RoleResolveJob {
    pub view_id: ViewId,
    pub item: RoleItem,
    pub kind: RoleKind,
    pub resolver: Arc<dyn RoleResolver>,
    pub role_notifier: Arc<dyn super::RoleResolvedNotifier>,
}

impl FileJob for RoleResolveJob {
    fn op_type(&self) -> usize {
        file_op::ROLE_RESOLVE
    }

    /// This is a read-type job with no progress dialog, so it runs on the Concurrent lane.
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // Check for cancellation just before execution, to abort a request that scrolled out of
        // range.
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        if let Ok(value) =
            self.resolver
                .resolve_cancellable(&self.item, self.kind, ctx.cancellation_token)
        {
            // The second cancellation check after resolution. Discard a result that scrolled out of
            // range after a long-running process (PIDL resolution, etc.).
            if ctx
                .cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                return Ok(());
            }
            self.role_notifier
                .notify_role_resolved(super::RoleResolvedPayload {
                    // Carry its own JobId. This keeps a notification that slipped past the second
                    // cancellation check from being treated as the result of a **different** job
                    // that was resubmitted with the same key (#883).
                    job_id: ctx.job_id,
                    view_id: self.view_id,
                    index: self.item.index,
                    kind: self.kind,
                    value,
                });
        }
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── MetadataScanJob (Concurrent lane) ───────────────────────────────────
// When the sort specification includes a metadata role, reads all the not-yet-scanned files of
// the displayed folder (#1385). Resolving only the visible range (`RoleResolveJob`) leaves no
// values for off-screen items, so they could not be sorted. The result is not distributed per
// item; it is sent to the UI **only once, on completion**, through the dedicated
// `MetadataScanNotifier`.

/// One target of the metadata scan.
#[derive(Clone, Debug)]
pub struct MetadataScanTarget {
    /// The stable ID of the list model (source index).
    pub stable_id: usize,
    pub item: RoleItem,
    /// The modification time on the model at submission. It is copied into the result and
    /// returned, and used to judge staleness on application.
    pub modified: Option<std::time::SystemTime>,
    /// The item's path at submission (`FileItem.path`). It is copied into the result and
    /// returned, and used to judge a rename on application.
    pub source_path: std::path::PathBuf,
}

/// The job that scans the metadata of all items. It runs via `thread::spawn` on the Concurrent
/// lane.
///
/// It resolves each target with `resolver` as `RoleKind::Metadata` and **checks for cancellation
/// per item**. An item whose resolution failed is also included in the result as "no value"
/// (otherwise it would stay unscanned, and a rescan would keep being submitted at every
/// completion). If canceled, nothing is notified.
pub struct MetadataScanJob {
    pub view_id: ViewId,
    pub targets: Vec<MetadataScanTarget>,
    pub resolver: Arc<dyn RoleResolver>,
    pub notifier: Arc<dyn super::MetadataScanNotifier>,
}

impl FileJob for MetadataScanJob {
    fn op_type(&self) -> usize {
        file_op::METADATA_SCAN
    }

    /// This is a read-type job with no progress dialog, so it runs on the Concurrent lane.
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let cancelled = || {
            ctx.cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
        };
        let mut results = Vec::with_capacity(self.targets.len());
        for target in &self.targets {
            if cancelled() {
                return Ok(());
            }
            let metadata = match self.resolver.resolve(&target.item, RoleKind::Metadata) {
                Ok(crate::application::roles_updater::RoleValue::Metadata(value)) => value,
                _ => None,
            };
            results.push(super::MetadataScanResult {
                stable_id: target.stable_id,
                modified: target.modified,
                source_path: target.source_path.clone(),
                metadata,
            });
        }
        // Also discard a result that was canceled while the last item was being resolved.
        if cancelled() {
            return Ok(());
        }
        self.notifier
            .notify_metadata_scanned(super::MetadataScanCompletion {
                job_id: ctx.job_id,
                view_id: self.view_id,
                results,
            });
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── SortJob (Concurrent lane) ────────────────────────────────────────────
// Runs the re-sort triggered by the column header on the JobManager's Concurrent lane (#540 Phase
// 2b route B). It takes the heavy `order.sort_by(key_cmp)` off the UI thread. The result (the new
// display order) cannot be carried in execute's return value, so it is sent to the UI as a custom
// window message through the dedicated `SortDoneNotifier`.

use crate::application::item_model::{SortSnapshot, SortSpec};

/// The background sort job. It runs via `thread::spawn` on the Concurrent lane.
///
/// It orders `snapshot` (the model's keys + a snapshot of the display order) by `spec` (primary
/// key + secondary key) and passes the new display order to the UI thread through
/// `sort_notifier`.
pub struct SortJob {
    pub view_id: ViewId,
    pub generation: u64,
    pub snapshot: SortSnapshot,
    pub spec: SortSpec,
    pub sort_notifier: Arc<dyn super::SortDoneNotifier>,
}

impl FileJob for SortJob {
    fn op_type(&self) -> usize {
        file_op::SORT
    }

    /// This is a read-type job with no progress dialog (a sort computation), so it runs on the
    /// Concurrent lane.
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // Check for cancellation just before execution, to abort an old sort that was overwritten
        // by a re-click, etc.
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        // The heavy sort runs here (on the worker thread).
        let order = self.snapshot.sorted_order(self.spec);
        // The second cancellation check after the computation. Discard a result that was
        // overwritten after a long sort.
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        self.sort_notifier
            .notify_sort_done(super::SortDoneCompletion {
                job_id: ctx.job_id,
                view_id: self.view_id,
                generation: self.generation,
                spec: self.spec,
                order,
            });
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── PreviewJob (Concurrent lane) ─────────────────────────────────────────
// Asynchronously generates the preview content (image / text / handler / meta) of the selected
// file (#795). The result is sent to the UI as a custom window message through the dedicated
// `PreviewReadyNotifier`.

use crate::application::preview::{PreviewRequest, PreviewResolver, PreviewTarget};

/// The preview generation job. It runs via `thread::spawn` on the Concurrent lane (each thread
/// has already initialized STA COM with `ComScope`, so WIC can be used).
///
/// It resolves the content with `resolver` and passes the result to the UI thread through
/// `preview_notifier`. Like `RoleResolveJob`, it checks for cancellation before and after
/// resolve, and discards a result after the selection has moved.
pub struct PreviewJob {
    pub target: PreviewTarget,
    pub request: PreviewRequest,
    pub resolver: Arc<dyn PreviewResolver>,
    pub preview_notifier: Arc<dyn super::PreviewReadyNotifier>,
}

impl FileJob for PreviewJob {
    fn op_type(&self) -> usize {
        file_op::PREVIEW
    }

    /// This is a read-type job with no progress dialog, so it runs on the Concurrent lane.
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // Check for cancellation just before execution, to abort an old request that was
        // overwritten by a selection change.
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        // Resolution (reading / decoding) happens here (on the worker thread) and does not block
        // the UI. On failure it falls back to the meta display, which guarantees the UI "shows
        // something without crashing" (the #795 acceptance criterion). Only when the archive asked
        // for a key, or the key it holds was rejected, is the reason carried so that the UI can
        // guide the user to the key entry point (the View menu item "Enter Archive Password")
        // (#2177). Everything else is collapsed into `DecodeFailed` as before.
        let result = self.resolver.resolve(&self.request).unwrap_or_else(|err| {
            let reason = match err.root_cause() {
                AppError::ArchivePasswordRequired(name) => {
                    crate::application::preview::MetaReason::ArchivePasswordRequired {
                        archive: name.clone(),
                    }
                }
                AppError::ArchivePasswordIncorrect(name) => {
                    crate::application::preview::MetaReason::ArchivePasswordIncorrect {
                        archive: name.clone(),
                    }
                }
                _ => crate::application::preview::MetaReason::DecodeFailed,
            };
            crate::application::preview::PreviewResult::Meta(
                crate::application::preview::PreviewMeta::from_request(&self.request, reason),
            )
        });
        // The second cancellation check after resolution. Discard a result whose selection moved
        // after a long read / decode.
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        self.preview_notifier
            .notify_preview_ready(super::PreviewReadyPayload {
                job_id: ctx.job_id,
                target: self.target,
                result,
            });
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── InfoMetadataJob (Concurrent lane) ────────────────────────────────────
// Asynchronously reads the metadata (shooting date and time, image size, etc.) of the one cursor
// row that the details tab (#1507) shows. Reading the values is left to the same `RoleResolver`
// (`RoleKind::Metadata`) as the column display.

/// The job that reads the metadata for the details tab. It runs via `thread::spawn` on the
/// Concurrent lane (each thread has already initialized STA COM with `ComScope`, so the property
/// system can be used).
///
/// Like `PreviewJob`, it checks for cancellation before and after resolution, and discards a
/// result after the selection has moved. Even when resolution fails, it notifies "no value"
/// (without notifying, the details would stay in the before-loading state, and there would also
/// be no basis for deciding to resubmit).
pub struct InfoMetadataJob {
    pub target: PreviewTarget,
    pub item: RoleItem,
    pub resolver: Arc<dyn RoleResolver>,
    pub notifier: Arc<dyn super::InfoMetadataNotifier>,
}

impl FileJob for InfoMetadataJob {
    fn op_type(&self) -> usize {
        file_op::INFO_METADATA
    }

    /// This is a read-type job with no progress dialog, so it runs on the Concurrent lane.
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let cancelled = || {
            ctx.cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
        };
        if cancelled() {
            return Ok(());
        }
        let read = self.resolver.read_metadata(&self.item);
        // The second cancellation check after reading.
        if cancelled() {
            return Ok(());
        }
        self.notifier
            .notify_info_metadata(super::InfoMetadataPayload {
                job_id: ctx.job_id,
                target: self.target,
                in_use: read.is_err(),
                metadata: read.unwrap_or(None),
            });
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── InfoLinksJob (Concurrent lane) ───────────────────────────────────────

/// The job that reads the link information (#3373) and the named streams (#3374) for the details
/// tab.
///
/// It notifies **before** checking the target of a link and once more after it, because the check
/// can wait tens of seconds for a server that does not answer.
pub struct InfoLinksJob {
    pub target: PreviewTarget,
    pub path: PathBuf,
    pub reader: Arc<dyn crate::domain::link::LinkInfoReader>,
    pub notifier: Arc<dyn super::InfoLinksNotifier>,
}

impl FileJob for InfoLinksJob {
    fn op_type(&self) -> usize {
        file_op::INFO_LINKS
    }

    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let cancelled = || {
            ctx.cancellation_token
                .load(std::sync::atomic::Ordering::Relaxed)
        };
        let notify = |info, finished| {
            self.notifier.notify_info_links(super::InfoLinksPayload {
                job_id: ctx.job_id,
                target: self.target,
                info,
                finished,
            });
        };
        if cancelled() {
            return Ok(());
        }
        let mut info = self.reader.read(&self.path);
        if cancelled() {
            return Ok(());
        }
        if info.as_ref().is_some_and(|i| i.pointer.is_some()) {
            notify(info.clone(), false);
            let state = self.reader.target_state(&self.path);
            if cancelled() {
                return Ok(());
            }
            if let Some(pointer) = info.as_mut().and_then(|i| i.pointer.as_mut()) {
                pointer.state = Some(state);
            }
        }
        notify(info, true);
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── ShortcutResolveJob (Concurrent lane) ─────────────────────────────────
// Asynchronously resolves the target of a link file (`.lnk` / `.url`) (#1054 / #1055 / #1062). The
// result is sent to the UI as a custom window message through the dedicated
// `ShortcutResolvedNotifier`.

use crate::application::navigator::CloudFileSystems;
use crate::domain::shortcut::{LinkKind, ShortcutResolver, ShortcutTarget};

/// "Which link file to resolve, and from where" (#1054 / #1055 / #1062).
///
/// It also carries the identifiers of the submitter (`pane_index` / `view_id`) used to judge
/// whether the completion notification has gone stale.
#[derive(Clone)]
pub struct ShortcutResolveRequest {
    pub pane_index: usize,
    /// The submitting tab. The receiving side compares it with the current active tab to judge
    /// staleness.
    pub view_id: crate::application::roles_updater::ViewId,
    pub link_path: PathBuf,
    /// The display name. When falling back to the conventional route it is needed to sort between
    /// an Office URI and a browser URL (on an FS whose paths are opaque IDs, the real name cannot
    /// be restored from `link_path`).
    pub link_name: String,
    /// What to resolve. For a link file, the kind that the submitting side determined (the
    /// extension is not re-examined here so that the determination does not diverge on an FS
    /// whose paths are opaque IDs (Google Drive / Box), #1062).
    pub subject: LinkSubject,
    /// The FS on which the link file is **placed** (i.e. the FS of the submitting pane, #1062).
    /// Whether it is an FS that can be handed a path by the shell decides the entry point of
    /// resolution (`resolve` / `resolve_remote`).
    pub source_fs: Arc<dyn FileSystem>,
}

/// The target of resolution (#2879). A link file (`.lnk` / `.url`) and a symbolic link are read in
/// fundamentally different ways — the former is read for its **contents** to extract the target,
/// while the latter makes the server **follow** the link to see the kind.
#[derive(Clone)]
pub enum LinkSubject {
    /// A link file. `ShortcutResolver` reads it.
    File(LinkKind),
    /// The row of a symbolic link on an FS that cannot be handed a path by the shell (SFTP / FTP)
    /// (#2879). The row itself is carried so that, when the target is a folder, the UI side can
    /// route it to the **same entry point as a folder row** (`open_directory_listing_item`) —
    /// the derivation of the destination (the rules for search results and cross-aggregated lists)
    /// belongs there.
    Symlink(crate::domain::FileItem),
}

/// The job that resolves the target of a link file (`.lnk` / `.url`) and of a symbolic link
/// (#2879). A symbolic link does not use [`ShortcutResolver`]; it is made to be followed by the FS
/// it sits on ([`LinkSubject`]). It runs via `thread::spawn` on the Concurrent lane (each thread
/// has already initialized STA COM with `ComScope`, so `IShellLinkW` can be used).
///
/// The reason to take it off the UI thread is that resolution **can stall**. Following with
/// `IShellLinkW::Resolve`, checking that the target actually exists (`std::fs::metadata`), reading
/// a `.url`, and `get_item()` to the cloud all involve network I/O, and on an unresponsive share or
/// server they do not return until the timeout.
pub struct ShortcutResolveJob {
    /// What to resolve and from where (including the submitter's identifiers).
    pub request: ShortcutResolveRequest,
    pub resolver: Arc<dyn ShortcutResolver>,
    /// The cloud FS store used to check the kind of a `.url`'s target and, if it is a file, to
    /// look up the URI to open (#1055 / #1063). An `Arc` shared with all panes / tabs. If the
    /// slot is empty because of not being signed in, etc., it cannot be checked, so the
    /// candidate is not used as is and falls back to the conventional route (the browser).
    pub cloud_fs: Arc<CloudFileSystems>,
    pub shortcut_notifier: Arc<dyn super::ShortcutResolvedNotifier>,
}

impl ShortcutResolveJob {
    /// Resolves the target of a link file through the **entry point that fits the FS it sits on**
    /// (#1062). A symbolic link (#2879) does not go through the resolver but to
    /// [`resolve_symlink`](Self::resolve_symlink).
    ///
    /// The predicate for the branch is `as_shell_actionable()`, the **same one** as the dispatch
    /// of "open" (`FileExecuteController::open_file_item`). An FS that can be handed a path by the
    /// shell (local / shell namespace / search results) can be passed straight to
    /// `IPersistFile::Load`, but cloud / WebDAV / FTP / SFTP / archive cannot, so the file is
    /// dropped to a temporary file with `open_read()` before being resolved. If only this place
    /// decided by a different predicate (e.g. how the path looks), one of the routes would
    /// silently do nothing.
    fn resolve_target(&self) -> ShortcutTarget {
        let req = &self.request;
        let kind = match &req.subject {
            LinkSubject::File(kind) => *kind,
            LinkSubject::Symlink(_) => {
                return Self::resolve_symlink(req.source_fs.as_ref(), &req.link_path);
            }
        };
        if req.source_fs.as_shell_actionable().is_some() {
            self.resolver.resolve(&req.link_path)
        } else {
            self.resolver
                .resolve_remote(req.source_fs.as_ref(), &req.link_path, kind)
        }
    }

    /// Decides the kind of a symbolic link's target by making the FS it sits on **follow the
    /// link** (#2879).
    ///
    /// SFTP's `get_item` is `SSH_FXP_STAT` (i.e. it follows), so it returns `Directory` if the
    /// target is a folder and `PathNotFound` if there is no target. An FS that does not follow
    /// (FTP's `stat` looks it up from the parent's LIST) returns `Symlink` as is, so the kind
    /// cannot be decided and it falls to `Unresolved` (i.e. the conventional file route).
    ///
    /// Failures other than "not found" are not dropped to `Unresolved` because the file route's
    /// "cannot open" notification would be wrong for a link to a folder. A notification that
    /// carries the link name is used instead.
    ///
    /// FTP is also submitted (only the presence of the shell capability is looked at, so whether
    /// it follows is not known before submission). If the query (the parent's LIST) succeeds, it
    /// returns to the conventional route as `Symlink`, but if it fails, here it becomes a
    /// notification with the link name, the same as SFTP — since the query is failing, going on
    /// to the file route could not open it either.
    fn resolve_symlink(fs: &dyn FileSystem, link_path: &std::path::Path) -> ShortcutTarget {
        match fs.get_item(link_path) {
            Ok(item) => match item.file_type {
                crate::domain::FileType::Directory => ShortcutTarget::LinkedDirectory,
                crate::domain::FileType::Symlink => ShortcutTarget::Unresolved,
                _ => ShortcutTarget::File,
            },
            Err(AppError::PathNotFound(_)) => ShortcutTarget::BrokenLink,
            Err(error) => {
                log::warn!("symbolic link target check failed for {link_path:?}: {error}");
                ShortcutTarget::UnreadableLink
            }
        }
    }

    /// Settles the **candidate** cloud location that the resolution of a `.url` returned, against
    /// the actual item (#1055 / #1063).
    ///
    /// `cloud_location_for_url()` looks only at the syntax of the URL and cannot decide whether a
    /// canonical URL is a folder or a file (guessing by the extension would misjudge an
    /// extensionless file such as `README` as a folder, navigate to it and hit an enumeration
    /// error). Here `get_item()` is thrown at the link target's FS, and the destination is
    /// settled per kind:
    ///
    /// - directory → [`ShortcutTarget::Location`] (navigate within the pane)
    /// - file → [`ShortcutTarget::CloudFile`] (build even the URI to open externally, #1063)
    ///
    /// **The building of a file's URI is finished here** because `document_url()` of personal
    /// OneDrive involves an API round trip for CID resolution and cannot be called on the UI
    /// thread. The dispatch itself is consolidated in
    /// [`web_open_uri`](crate::application::web_open::web_open_uri), and it gives the same result
    /// as opening the same file within a pane (the behavior does not diverge by route).
    ///
    /// When it cannot be confirmed (the FS is not registered = not signed in / the item is
    /// missing / an API error / the URL cannot be looked up), it falls to
    /// [`ShortcutTarget::Unresolved`], and the caller delegates the `.url` itself to the shell
    /// (i.e. opens it in the browser). It does not go unresponsive.
    ///
    /// A sharing link cannot be looked up with `get_item()` (Graph's sharing link API is a
    /// separate route), so the confirmation is skipped. A sharing link has already been
    /// identified by the URL's kind marker (`/:f:/`).
    fn confirm_cloud_target(&self, target: ShortcutTarget) -> ShortcutTarget {
        let ShortcutTarget::Location(vpath) = target else {
            return target;
        };
        let url = match &vpath {
            VirtualPath::SharePoint { url }
            | VirtualPath::OneDrive { url }
            | VirtualPath::Dropbox { url } => url.clone(),
            _ => return ShortcutTarget::Unresolved,
        };
        if VirtualPath::is_sharepoint_sharing_url(&url) {
            return ShortcutTarget::Location(vpath);
        }
        let Some(fs) = vpath
            .service_type()
            .and_then(|service| self.cloud_fs.fs_for_service(service))
        else {
            return ShortcutTarget::Unresolved;
        };
        let fs_path = vpath.to_fs_path();
        match fs.get_item(&fs_path) {
            Ok(item) if item.file_type.is_dir() => ShortcutTarget::Location(vpath),
            Ok(item) => Self::cloud_file_target(fs.as_ref(), &fs_path, &item.name, vpath),
            Err(error) => {
                log::debug!("`.url` link target check failed for {url}: {error}");
                ShortcutTarget::Unresolved
            }
        }
    }

    /// Turns the file on the cloud that the link points to into a [`ShortcutTarget::CloudFile`]
    /// with a URI to open externally (#1063).
    ///
    /// An FS without the Web URL capability (which could happen through future additions or
    /// replacements) or an item whose URL cannot be looked up falls to
    /// [`ShortcutTarget::Unresolved`], and the `.url` itself is delegated to the shell.
    fn cloud_file_target(
        fs: &dyn crate::domain::file_system::FileSystem,
        fs_path: &std::path::Path,
        name: &str,
        vpath: VirtualPath,
    ) -> ShortcutTarget {
        let Some(web_fs) = fs.as_web_openable() else {
            return ShortcutTarget::Unresolved;
        };
        match crate::application::web_open::web_open_uri(web_fs, fs_path, name) {
            Ok(uri) => ShortcutTarget::CloudFile {
                location: vpath,
                uri,
            },
            Err(error) => {
                log::debug!("`.url` link target has no open URI for {name}: {error}");
                ShortcutTarget::Unresolved
            }
        }
    }
}

impl FileJob for ShortcutResolveJob {
    fn op_type(&self) -> usize {
        file_op::RESOLVE_SHORTCUT
    }

    /// This is a read-type job with no progress dialog, so it runs on the Concurrent lane.
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // Check for cancellation just before execution. Do not run a request that, after being
        // submitted, has moved on to another location.
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        // The `.url` candidate was chosen from the syntax of the URL alone, so settle it against
        // the actual link target.
        let target = self.confirm_cloud_target(self.resolve_target());
        // The second check after resolution. If the user navigated away while a result was waited
        // on for a long time on an unresponsive target, discard it (notifying would cause an
        // unintended navigation or toast).
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        self.shortcut_notifier
            .notify_shortcut_resolved(super::ShortcutResolvedPayload {
                job_id: ctx.job_id,
                pane_index: self.request.pane_index,
                view_id: self.request.view_id,
                link_path: self.request.link_path.clone(),
                link_name: self.request.link_name.clone(),
                symlink_item: match &self.request.subject {
                    LinkSubject::Symlink(item) => Some(item.clone()),
                    LinkSubject::File(_) => None,
                },
                target,
            });
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── ListDirectoryJob (Concurrent lane) ───────────────────────────────────
// Runs the directory enumeration of the list view on the JobManager's Concurrent lane. The result
// data (Vec<FileItem>) cannot be carried in execute's return value, so it is sent to the UI as a
// custom window message through the dedicated `ListDirectoryNotifier`.

use crate::application::navigator::Navigator;

/// The directory enumeration job of the list view. It runs via `thread::spawn` on the Concurrent
/// lane.
pub struct ListDirectoryJob {
    pub req: crate::application::navigator::NavigationRequest,
    pub pane_index: usize,
    pub list_notifier: Arc<dyn super::ListDirectoryNotifier>,
}

impl FileJob for ListDirectoryJob {
    fn op_type(&self) -> usize {
        file_op::LIST_DIR
    }

    /// This is a read-type job with no progress dialog, so it runs on the Concurrent lane.
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // Check the cancellation token just before execution, and also pass the token to the scan
        // itself so that a mid-way cancel takes effect at batch boundaries (the scan of a huge
        // directory stops within a few hundred items after a navigation switch). The load after
        // completion catches the case where, after the enumeration finished, the result is
        // discarded as an old navigation request.
        let cancelled_before = ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed);
        let result = if cancelled_before {
            Err(AppError::OperationCancelled)
        } else {
            // Send AppMessage::ListDirPartial to the UI as each batch arrives, so that even for a
            // huge directory the rows are shown incrementally without waiting for the scan of all
            // items to finish (#533). The commit is notify_list_complete.
            let on_batch =
                |items: Vec<FileItem>, nav: Option<crate::application::navigator::NavCommit>| {
                    self.list_notifier
                        .notify_list_partial(super::ListDirPartial {
                            job_id: ctx.job_id,
                            pane_index: self.pane_index,
                            items,
                            nav,
                        });
                };
            match Navigator::list_for_request(
                &self.req,
                Some(ctx.cancellation_token),
                Some(&on_batch),
            ) {
                Ok(prep) => {
                    if ctx
                        .cancellation_token
                        .load(std::sync::atomic::Ordering::Relaxed)
                    {
                        Err(AppError::OperationCancelled)
                    } else {
                        Ok(prep)
                    }
                }
                Err(e) => Err(e),
            }
        };

        // The completion notification is always sent exactly once, whether the job succeeded,
        // failed or was canceled. The receiving side (the UI thread) reclaims it with
        // `Box::from_raw`, matches the tab by JobId, and discards stale results.
        self.list_notifier
            .notify_list_complete(super::ListDirCompletion {
                job_id: ctx.job_id,
                pane_index: self.pane_index,
                path: self.req.path.clone(),
                result,
            });

        // The UI side returns early from the generic `notify_complete` of `run_job` when
        // `op_type == LIST_DIR`, so it is fine to always return `Ok(())` here and have it treated
        // as a success.
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── TreeExpansionJob (Concurrent lane) ──────────────────────────────────
// Runs the expansion of the children of the tree view on the JobManager's Concurrent lane. The
// result data (Vec<FileItem>) cannot be carried in execute's return value, so it is sent to the UI
// as a custom window message through the dedicated `TreeExpansionNotifier`.
//
// By accepting `producer` as a closure, the same job type handles both the standard directory
// enumeration (fs.list_directory + filter + sort) and custom expansions such as the OneDrive root
// (OAuth API + dynamic construction of labels).

use crate::domain::file_system::FileItem;

/// The closure type that the tree view's child-expansion job calls on a Concurrent worker thread.
///
/// The `&AtomicBool` argument is the cancellation token. In the middle of a long-running process
/// it can peek at `load(Relaxed)` to abort early (currently unused by callers; `execute` only
/// checks before and after).
pub type TreeExpansionProducer =
    Box<dyn FnOnce(&std::sync::atomic::AtomicBool) -> Result<Vec<FileItem>, AppError> + Send>;

/// The child folder enumeration job. It runs via `thread::spawn` on the Concurrent lane.
///
/// The destination is one of two kinds, a tree node or the breadcrumb flyout (#825), carried by
/// [`ExpansionTarget`](super::ExpansionTarget). The enumeration itself is the same.
pub struct TreeExpansionJob {
    pub target: super::ExpansionTarget,
    // `execute` can only be called with `&self`, so the FnOnce is consumed inside it by taking it
    // out of a Mutex+Option.
    producer: std::sync::Mutex<Option<TreeExpansionProducer>>,
    pub tree_notifier: Arc<dyn super::TreeExpansionNotifier>,
}

impl TreeExpansionJob {
    /// Standard directory expansion: `fs.list_directory()` → `is_dir()` (+ visibility) filter →
    /// sort by name. Directories that are out of scope are excluded to match the same enumeration
    /// filter as the list pane (#835 hidden attribute + #1457 always-hidden patterns). The caller
    /// passes the resolved value of the parent folder.
    pub fn new_for_directory(
        fs: Arc<dyn FileSystem>,
        path: PathBuf,
        target: super::ExpansionTarget,
        tree_notifier: Arc<dyn super::TreeExpansionNotifier>,
        visibility: crate::application::visibility_filter::VisibilityFilter,
    ) -> Self {
        Self::new_custom(
            target,
            Box::new(move |_token| {
                let items = crate::domain::file_system::collect_directory(fs.as_ref(), &path)?;
                let mut dirs: Vec<FileItem> = items
                    .into_iter()
                    .filter(|i| i.file_type.is_dir() && visibility.admits(i))
                    .collect();
                dirs.sort_by(|a, b| a.name.cmp(&b.name));
                Ok(dirs)
            }),
            tree_notifier,
        )
    }

    /// Custom expansion: the `producer` closure builds the `Vec<FileItem>` with arbitrary logic.
    /// Used for the OneDrive root expansion (OAuth API + dynamic construction of labels), etc.
    pub fn new_custom(
        target: super::ExpansionTarget,
        producer: TreeExpansionProducer,
        tree_notifier: Arc<dyn super::TreeExpansionNotifier>,
    ) -> Self {
        Self {
            target,
            producer: std::sync::Mutex::new(Some(producer)),
            tree_notifier,
        }
    }
}

impl FileJob for TreeExpansionJob {
    fn op_type(&self) -> usize {
        file_op::TREE_EXPAND
    }

    /// This is a read-type job with no progress dialog, so it runs on the Concurrent lane.
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // Check the cancellation token just before and just after execution. The logic inside the
        // producer is a synchronous API, so it cannot be aborted midway, but two cases can be
        // caught: (1) an early cancel right after spawn, and (2) discarding the result as an old
        // expansion request (after a collapse, etc.) once long I/O has finished.
        let cancelled_before = ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed);
        let result: Result<Vec<FileItem>, AppError> = if cancelled_before {
            Err(AppError::OperationCancelled)
        } else {
            let producer = self.producer.lock().ok().and_then(|mut g| g.take());
            match producer {
                Some(p) => match p(ctx.cancellation_token) {
                    Ok(items) => {
                        if ctx
                            .cancellation_token
                            .load(std::sync::atomic::Ordering::Relaxed)
                        {
                            Err(AppError::OperationCancelled)
                        } else {
                            Ok(items)
                        }
                    }
                    Err(e) => Err(e),
                },
                None => Err(AppError::Io(
                    ErrorDetail::with_diagnostic(
                        "error-detail-unexpected-state",
                        "TreeExpansionJob producer already consumed",
                    )
                    .into_io(std::io::ErrorKind::Other),
                )),
            }
        };

        // The completion notification is always sent exactly once, whether the job succeeded,
        // failed or was canceled. The receiving side (the UI thread) reclaims it with
        // `Box::from_raw`, routes it to the destination by `target`, matches `completion.job_id`
        // against the destination side's in-flight record, and discards the payload on a mismatch.
        self.tree_notifier
            .notify_tree_expansion_complete(super::TreeExpansionCompletion {
                job_id: ctx.job_id,
                target: self.target,
                result,
            });

        // The UI side returns early from the generic `notify_complete` of `run_job` when
        // `op_type == TREE_EXPAND`, so it is fine to always return `Ok(())` here and have it
        // treated as a success.
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ─── ApplyViewPropsJob (Concurrent lane) ──────────────────────────────────
// Recursively scans the subtree under the start folder and collects the canonical URL of each
// descendant folder (the keys of `folder_views`) (equivalent to Dolphin's `ApplyViewPropsJob`,
// #485).
//
// The actual writing of the view settings (`ViewProperties`) happens on the UI thread (config
// holds no lock, and the invariant is that only the UI thread writes it). This job sticks to the
// scan = key collection and piles the keys into `collected` (`Arc<Mutex<Vec<String>>>`), which is
// shared with the UI thread. After completion the UI thread reads it out and applies the snapshot
// in bulk.
//
// Progress is notified as the number of folders through the generic `progress` callback, and
// cancellation takes effect at directory boundaries and batch boundaries (the token is passed to
// `list_directory`). Reparse points (junction / symlink / mount point) are not recursed into (to
// avoid cycles and duplicate enumeration; the same policy as the search walk).

use crate::domain::virtual_path::VirtualPath;

/// The scan job for applying to a subtree in bulk. It runs via `thread::spawn` on the Concurrent
/// lane.
pub struct ApplyViewPropsJob {
    /// The folder the scan starts from.
    pub start: VirtualPath,
    /// The FileSystem of the same scheme as the start. The whole subtree is enumerated on the
    /// same FS (archive entry is excluded, so the scheme is constant).
    pub fs: Arc<dyn FileSystem>,
    /// The canonical URLs of the collected descendant folders. The UI thread reads them out on
    /// completion and applies them to config.
    pub collected: Arc<std::sync::Mutex<Vec<String>>>,
}

impl ApplyViewPropsJob {
    /// Scans under `dir` depth-first and piles the canonical URLs of the descendant folders into
    /// `collected`. An enumeration error of the start itself (`is_root`) is propagated to the
    /// caller, while errors below it (access denied, etc.) are skipped and the scan continues.
    fn walk(&self, dir: &VirtualPath, ctx: &JobContext, is_root: bool) -> Result<(), AppError> {
        if ctx
            .cancellation_token
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Err(AppError::OperationCancelled);
        }
        let mut sink = crate::domain::file_system::VecSink::default();
        match self
            .fs
            .list_directory(&dir.to_fs_path(), &mut sink, Some(ctx.cancellation_token))
        {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            // If the start itself cannot be read, propagate it as a job failure (distinguished from
            // 0 items).
            Err(e) if is_root => return Err(e),
            // Skip an enumeration error below the start and continue.
            Err(_) => return Ok(()),
        }

        for item in sink.items {
            if item.file_type == crate::domain::file_system::FileType::ParentDir
                || !item.file_type.is_dir()
            {
                continue;
            }
            // Do not recurse into a reparse point (directory junction / symlink / volume mount
            // point). LocalFileSystem also returns a junction as a Directory, so without rejecting
            // it by attribute the scan would enter a junction cycle (e.g.
            // C:\Users\...\Application Data) and never end.
            if item.is_reparse_point() {
                continue;
            }
            // The child VirtualPath is derived the same way as double-click navigation (the single
            // source for key consistency).
            let child = dir.child_for_listing_item(&item.path.to_string_lossy(), &item.name);
            // Do not descend into a Shell namespace that is not a file system (This PC, Network,
            // Control Panel) (#2298). The check of the start (`supports_apply_view_props`) looks
            // only at the start, but directly under `shell:Desktop`, which has the FS bit set,
            // This PC etc. are lined up, and the scan would walk all drives from This PC
            // (measured 2026-09-27).
            if let VirtualPath::Shell(parsing_name) = &child
                && !crate::infrastructure::shell_filesystem::shell_location_is_filesystem(
                    parsing_name,
                )
            {
                continue;
            }
            let count = {
                let mut guard = self.collected.lock().unwrap_or_else(|e| e.into_inner());
                guard.push(child.to_canonical_url());
                guard.len()
            };
            // The total is unknown until the scan completes, so use a single dialog (with no count
            // bar) and show the progress as the number of folders in item_text (revealed with
            // total_items=1 and processed_items>0).
            (ctx.progress)(ProgressInfo {
                total_items: 1,
                processed_items: count,
                total_bytes: 0,
                processed_bytes: 0,
                current_item_name: crate::fl!("apply-viewprops-progress", count = count),
                byte_scope: ByteProgressScope::Item,
            });
            self.walk(&child, ctx, false)?;
        }
        Ok(())
    }
}

impl FileJob for ApplyViewPropsJob {
    fn op_type(&self) -> usize {
        file_op::APPLY_VIEW_PROPS
    }

    /// A subtree scan can take a long time, but it is mainly reads (the config write is on the
    /// UI thread) and should not block other file operations, so it runs on the Concurrent lane.
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // The collected result (`collected`) is read out by the UI thread after the completion
        // notification. Here only the outcome of the scan (whether the start could be read,
        // whether it was canceled) is returned as a `Result`.
        self.walk(&self.start, ctx, true)
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

use crate::application::folder_sync::{
    SyncCopy, SyncDirection, SyncPlan, SyncScan, classify_level, content_pairs, resolve_content,
};
use crate::domain::file_system::VecSink;
use crate::domain::job_ui::NoopJobUiDelegate;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The scan job that recursively matches two folders against each other and collects the
/// differences (#940).
///
/// The judgment is closed within [`classify_level`]; this only handles enumeration and recursion.
/// The collected differences are independent of the mode, and the preview side decides between
/// mirror and update with [`SyncPlan::from_scan`].
pub struct SyncScanJob {
    /// The start of the left side (the active pane).
    pub source_root: VirtualPath,
    /// The start of the right side (the opposite pane).
    pub target_root: VirtualPath,
    pub source_fs: Arc<dyn FileSystem>,
    pub target_fs: Arc<dyn FileSystem>,
    /// Where results are collected. The UI thread reads it out on completion and hands it to the
    /// preview.
    pub collected: Arc<Mutex<SyncScan>>,
    /// The tolerance within which modification times are regarded as "the same time" (#1485). It
    /// goes through the same index as the comparison mark (#861), so **the judgment when the same
    /// two folders are compared agrees between the two**.
    pub timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    /// Also compare the contents of pairs of files of the same size (#1383). After the
    /// enumeration, it reuses [`ContentCompareJob`] to read them, and folds the result into the
    /// scan result with [`resolve_content`].
    pub compare_content: bool,
}

impl SyncScanJob {
    fn walk(
        &self,
        source: &VirtualPath,
        target: &VirtualPath,
        prefix: &str,
        ctx: &JobContext,
        is_root: bool,
    ) -> Result<(), AppError> {
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let (Some(source_items), Some(target_items)) = (
            self.list(&self.source_fs, source, ctx, is_root)?,
            self.list(&self.target_fs, target, ctx, is_root)?,
        ) else {
            return Ok(());
        };
        // The identity rule for names is decided **for each pair of folders**, as the stricter of
        // the two sides (#3386). The case-sensitive attribute belongs to a single folder, so the
        // rule of the parent says nothing about this one. Folding the names of a folder that
        // distinguishes them would pair `A.txt` with an unrelated `a.txt`, and the sync would
        // overwrite or delete the wrong file.
        let rule = |fs: &Arc<dyn FileSystem>, dir: &VirtualPath, items: &[FileItem]| {
            let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
            fs.name_equivalence_in(&dir.to_fs_path(), &names)
        };
        let target_rule = rule(&self.target_fs, target, &target_items);
        let case = rule(&self.source_fs, source, &source_items).stricter(target_rule);
        let out = classify_level(
            source,
            target,
            prefix,
            &source_items,
            &target_items,
            case,
            self.timestamp_tolerance,
            self.compare_content,
        );
        let mut entries = out.entries;
        // Only rows with a right item can become deletions (right-only, #3072) or overwrites (a
        // same-kind counterpart, #3088), so only they are asked whether the Recycle Bin can take
        // the item. Left-only rows have no target and are never marked here. `classify_level` is
        // pure and leaves the flag false.
        if let Some(writable) = self.target_fs.as_writable() {
            for entry in &mut entries {
                if let Some(target) = &entry.target {
                    entry.target_untrashable = !writable.can_move_to_trash(&target.to_fs_path());
                }
            }
            // A left row without a counterpart carries the mark of the right item that occupies its
            // name (see `SyncEntry::target_untrashable`). That is a kind mismatch, or a name that
            // differs only in case when the left folder distinguishes case and the right one does
            // not (#3386), or a name that only a cloud on the right takes for the same while the
            // local left folder keeps the two apart (#3391). So it is matched by **the rule of the
            // right folder**, where the copy would land.
            let mut kept: HashMap<String, Vec<String>> = HashMap::new();
            for e in &entries {
                if e.source.is_none() && e.target_untrashable {
                    kept.entry(target_rule.name_key(&e.relative))
                        .or_default()
                        .push(e.relative.clone());
                }
            }
            for entry in &mut entries {
                if entry.source.is_some()
                    && entry.target.is_none()
                    && kept
                        .get(&target_rule.name_key(&entry.relative))
                        .is_some_and(|names| {
                            names.iter().any(|name| {
                                crate::infrastructure::path_identity::same_name(
                                    target_rule,
                                    name,
                                    &entry.relative,
                                )
                            })
                        })
                {
                    entry.target_untrashable = true;
                }
            }
        }
        let found = {
            let mut guard = self.collected.lock().unwrap_or_else(|e| e.into_inner());
            guard.entries.extend(entries);
            guard.skipped_links += out.skipped_links;
            guard.entries.len()
        };
        // The total is unknown until the scan completes, so show the number of differences found
        // in a single dialog (with no count bar) (the same form as `ApplyViewPropsJob`; revealed
        // with total_items=1 and processed_items>0).
        (ctx.progress)(ProgressInfo {
            total_items: 1,
            processed_items: found.max(1),
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: crate::fl!("sync-scan-progress", count = found),
            byte_scope: ByteProgressScope::Item,
        });
        for (source_child, target_child, relative) in out.descend {
            self.walk(&source_child, &target_child, &relative, ctx, false)?;
        }
        Ok(())
    }

    /// Enumerates one folder.
    ///
    /// If the start itself cannot be read, the job fails (there is nothing to compare against). If
    /// something below it cannot be read, it returns `None` and skips that branch. If the two sides
    /// were matched with only one side readable, the whole unreadable side would look like "absent
    /// on the other side" and the mirror would go on to delete that folder, so **only branches
    /// readable on both sides become differences**.
    ///
    /// A skipped branch is not swallowed; it is counted in [`SyncScan::unreadable`]. Nothing
    /// happens to that branch (it is neither copied nor deleted), but the preview is incomplete by
    /// that much, so the count is always presented to keep the user from misreading it as "there
    /// are no differences".
    fn list(
        &self,
        fs: &Arc<dyn FileSystem>,
        dir: &VirtualPath,
        ctx: &JobContext,
        is_root: bool,
    ) -> Result<Option<Vec<FileItem>>, AppError> {
        let mut sink = VecSink::default();
        match fs.list_directory(&dir.to_fs_path(), &mut sink, Some(ctx.cancellation_token)) {
            Ok(()) => Ok(Some(sink.items)),
            Err(AppError::OperationCancelled) => Err(AppError::OperationCancelled),
            Err(e) if is_root => Err(e),
            Err(e) => {
                log::warn!(
                    "enumeration failed during the sync scan (skipping this branch): {dir:?}: {e}"
                );
                self.collected
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .unreadable += 1;
                Ok(None)
            }
        }
    }
}

impl FileJob for SyncScanJob {
    fn op_type(&self) -> usize {
        file_op::SYNC_SCAN
    }

    /// The scan only reads and should not block other file operations (the same reason as
    /// `ApplyViewPropsJob`).
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        self.walk(&self.source_root, &self.target_root, "", ctx, true)?;
        if !self.compare_content {
            return Ok(());
        }
        // Content comparison (#1383). Hold the lock only while taking out the pairs, and release
        // it during the reads.
        let pairs = {
            let guard = self.collected.lock().unwrap_or_else(|e| e.into_inner());
            content_pairs(&guard)
        };
        let result = if pairs.is_empty() {
            ContentCompareResult::default()
        } else {
            let out = Arc::new(Mutex::new(ContentCompareResult::default()));
            ContentCompareJob {
                pairs,
                own_fs: self.source_fs.clone(),
                other_fs: self.target_fs.clone(),
                collected: out.clone(),
            }
            .execute(ctx)?;
            let mut guard = out.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        let mut guard = self.collected.lock().unwrap_or_else(|e| e.into_inner());
        resolve_content(&mut guard, &result);
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

/// The item count shown while the mirror's deletions are set aside to the Virtual Trash (#3072).
///
/// The set-aside move (`MoveJob` inside `trash_into_virtual`) reports counts that are not a
/// running total: each parent folder is carried as its own group whose count starts from 0 again,
/// and within a group the removal of the sources reports its own count after the copy's (PR #3086
/// review, measured as `[0, 0, 1, 1, 0, 0, 1, 1]` for two parents). Telling those stages apart from
/// the numbers alone is guesswork, so this passes on only **the highest count reached so far,
/// capped at the number of items handed over**: it never goes back and never exceeds the plan. It
/// may lag behind across groups; the exact number is settled from the outcome once the set-aside
/// returns.
pub(super) struct SetAsideCount {
    reached: AtomicUsize,
    limit: usize,
}

impl SetAsideCount {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            reached: AtomicUsize::new(0),
            limit,
        }
    }

    /// The count to show for a report of `processed` from the set-aside move.
    pub(super) fn observe(&self, processed: usize) -> usize {
        let capped = processed.min(self.limit);
        self.reached
            .fetch_max(capped, Ordering::Relaxed)
            .max(capped)
    }
}

/// The job that executes the [`SyncPlan`] settled by the scan (#940).
///
/// **It does not write Undo information (`transfer_undo`).** Copies and deletions are mixed in
/// one job, so the reverse operation cannot be expressed as a single Undo entry (there is no way
/// to correctly "delete the copies and restore the deletions" in one step). As with permanent
/// deletion (#862), the caller does not register an Undo context either. The deletions of a
/// mirror go to the Recycle Bin, or to the Virtual Trash on locations without one (#1434), so
/// they can be reverted by restoring from there. Items that can go to neither are never in the
/// plan (they are kept and shown in the preview, #3072). With the Virtual Trash setting off, a
/// location without a Recycle Bin deletes permanently, the same as the user's delete.
///
/// With the per-row change of direction (#1383), it also carries right-to-left copies
/// ([`SyncDirection::ToSource`]).
///
/// Before a mirror overwrites right-side files in place, the versions it is about to replace are
/// **copied** into one Virtual Trash set-aside unit (#3088), on every location (an overwrite never
/// goes to the Windows Recycle Bin), so that the replaced version can be restored from the Virtual
/// Trash. The right file is never deleted for this: the overwrite itself is unchanged (in place,
/// pre-approved), so a failed or cancelled run leaves no right file missing. With the Virtual
/// Trash setting off (`virtual_trash` is `None`) nothing is set aside and files are overwritten as
/// before. If the copy-aside fails, exceeds the limit, or the deletions that follow fail, the
/// unit is discarded and the sync stops before any right file was overwritten.
pub struct SyncApplyJob {
    pub plan: SyncPlan,
    pub source_fs: Arc<dyn FileSystem>,
    pub target_fs: Arc<dyn FileSystem>,
    pub hwnd: Option<isize>,
    /// The tolerance for modification times (#1485). **It is not used for approved
    /// overwrites** — the pre-approving resolver does not ask the delegate, so there is nowhere to
    /// apply it. It is used on the "unexpected conflict" side of
    /// [`copy_differences`](Self::copy_differences), where an overwrite confirmation dialog
    /// actually appears. If the same value as the scan (`SyncScanJob`) were not carried, the
    /// preview and the dialog would decide "newer" by different rules within the same single sync.
    pub timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    /// The Virtual Trash policy (#1434 / #3072). The mirror's deletion is a deletion the user chose
    /// in the preview, so like the user's delete items on a location without a Recycle Bin are
    /// set aside to the Virtual Trash. `None` = the setting is off, the same as the user's delete.
    pub virtual_trash: Option<crate::domain::virtual_trash::VirtualTrashPolicy>,
}

impl SyncApplyJob {
    /// Deletes the items that exist only on the right in a mirror: items on a location without a
    /// Recycle Bin are set aside to the Virtual Trash (when the policy is on), and the rest go to
    /// the Recycle Bin. Items that can go to neither were already left out of the plan (#3072).
    fn delete_extras(
        &self,
        ctx: &JobContext,
        progress: &(dyn Fn(ProgressInfo) + Send + Sync),
        done: &AtomicUsize,
    ) -> Result<(), AppError> {
        if self.plan.deletes.is_empty() {
            return Ok(());
        }
        let paths: Vec<PathBuf> = self
            .plan
            .deletes
            .iter()
            .map(|d| d.target.to_fs_path())
            .collect();
        let names: Vec<String> = self
            .plan
            .deletes
            .iter()
            .map(|d| d.target.file_name().unwrap_or_default())
            .collect();
        let Some(writable) = self.target_fs.as_writable() else {
            return Err(unsupported_write_err());
        };
        let (vpaths, vnames, paths, names) =
            split_virtual(self.virtual_trash.as_ref(), writable, paths, names);
        if let Some(policy) = self.virtual_trash.as_ref()
            && !vpaths.is_empty()
        {
            // The count the set-aside move reports is not a running total of its own (see
            // `SetAsideCount`); only what it has reached so far is passed on, so the running total
            // (`progress` adds `done`) never goes back and never runs past the plan.
            let count = SetAsideCount::new(vpaths.len());
            let set_aside_progress = |info: ProgressInfo| {
                progress(ProgressInfo {
                    processed_items: count.observe(info.processed_items),
                    ..info
                });
            };
            // A context of its own so that the count bar stays a running total and no undo
            // information leaks into this job's slots.
            let inner_ctx = JobContext {
                job_id: ctx.job_id,
                progress: &set_aside_progress,
                cancellation_token: ctx.cancellation_token,
                ui: ctx.ui,
                archive_password: ctx.archive_password,
                transfer_undo: std::cell::RefCell::new(None),
                transfer_report: std::cell::RefCell::new(None),
            };
            let (outcome, vresult) = super::virtual_trash_jobs::trash_into_virtual(
                &inner_ctx,
                policy,
                &self.target_fs,
                &vpaths,
                &vnames,
                self.hwnd,
            );
            done.fetch_add(outcome.trashed.len(), Ordering::Relaxed);
            vresult?;
        }
        if paths.is_empty() {
            return Ok(());
        }
        writable.delete_items(
            &paths,
            Some(&names),
            self.hwnd,
            Some(progress),
            Some(ctx.cancellation_token),
        )?;
        done.fetch_add(paths.len(), Ordering::Relaxed);
        Ok(())
    }

    /// Copies the right-side versions a mirror is about to overwrite into one Virtual Trash
    /// set-aside unit (#3088) and returns the unit's path. `Ok(None)` when nothing needs to be set
    /// aside: the Virtual Trash setting is off, or the plan overwrites nothing. The right files are
    /// not touched; on any failure (including the limit and cancellation) the unit is already
    /// discarded when the error returns.
    fn copy_replaced_versions(
        &self,
        ctx: &JobContext,
        progress: &(dyn Fn(ProgressInfo) + Send + Sync),
        done: &AtomicUsize,
    ) -> Result<Option<PathBuf>, AppError> {
        let Some(policy) = self.virtual_trash.as_ref() else {
            return Ok(None);
        };
        if self.plan.set_asides.is_empty() {
            return Ok(None);
        }
        let paths: Vec<PathBuf> = self
            .plan
            .set_asides
            .iter()
            .map(|d| d.target.to_fs_path())
            .collect();
        let names: Vec<String> = self
            .plan
            .set_asides
            .iter()
            .map(|d| d.target.file_name().unwrap_or_default())
            .collect();
        // The copy reports counts that are not a running total (see `SetAsideCount`).
        let count = SetAsideCount::new(paths.len());
        let set_aside_progress = |info: ProgressInfo| {
            progress(ProgressInfo {
                processed_items: count.observe(info.processed_items),
                ..info
            });
        };
        // A context of its own so that the count bar stays a running total and no undo
        // information leaks into this job's slots.
        let inner_ctx = JobContext {
            job_id: ctx.job_id,
            progress: &set_aside_progress,
            cancellation_token: ctx.cancellation_token,
            ui: ctx.ui,
            archive_password: ctx.archive_password,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        let unit = super::virtual_trash_jobs::copy_into_virtual(
            &inner_ctx,
            policy,
            &self.target_fs,
            &paths,
            &names,
            self.hwnd,
        )?;
        done.fetch_add(paths.len(), Ordering::Relaxed);
        Ok(unit)
    }

    /// Transfers the differences (the default is left to right; with the per-row change of
    /// direction it also carries right to left, #1383). They are grouped by destination directory
    /// × direction into one transfer each.
    fn copy_differences(
        &self,
        ctx: &JobContext,
        progress: &(dyn Fn(ProgressInfo) + Send + Sync),
        done: &AtomicUsize,
    ) -> Result<(), AppError> {
        // Pre-approval is limited to the items that **the preview showed as overwrites**.
        //
        // An item whose destination did not exist at scan time appears in the preview as "copy",
        // and the user does not see that as approval of an overwrite. If another process created
        // the same name between the approval and the execution, pre-approving in bulk would delete
        // a file that was never shown without confirmation (violating the acceptance criterion
        // "no change happens that is not reflected in the preview"). Those go to confirmation as
        // usual.
        let silent = NoopJobUiDelegate;
        let mut preapproved = ConflictResolver::preapproved(&silent);
        // An unexpected conflict **actually shows a dialog**, so apply the same tolerance as the
        // scan (#1485). If this were left as `new`, then in a sync by a user who set
        // `timestamp_tolerance_secs`, the preview's difference judgment and the dialog's "newer"
        // mark would be decided by different rules.
        let mut unexpected =
            ConflictResolver::for_policy(ctx.ui, true, None, self.timestamp_tolerance);
        // Items left out because their name cannot be placed at the destination (#3234), or because
        // an overwrite was refused (#3423). The other groups are still carried; the sync then ends as
        // a partial failure naming them.
        let mut rejected = Vec::new();
        for (dest_dir, overwrite, direction, items) in group_by_dest(&self.plan.copies) {
            let conflict: &mut ConflictResolver = if overwrite {
                &mut preapproved
            } else {
                &mut unexpected
            };
            let srcs: Vec<PathBuf> = items.iter().map(|c| c.source.to_fs_path()).collect();
            let names: Vec<String> = items
                .iter()
                .map(|c| c.source.file_name().unwrap_or_default())
                .collect();
            let dest = dest_dir.to_fs_path();
            // A right-to-left group swaps the source and destination FSs (#1383).
            let (from_fs, to_fs) = match direction {
                SyncDirection::ToTarget => (&self.source_fs, &self.target_fs),
                SyncDirection::ToSource => (&self.target_fs, &self.source_fs),
            };
            if use_native_transfer(from_fs.as_ref(), to_fs.as_ref()) {
                from_fs
                    .as_writable()
                    .map(|w| {
                        w.copy_items(
                            &srcs,
                            Some(&names),
                            // Sync is a mirror, so nothing is renamed (#1479).
                            None,
                            &dest,
                            self.hwnd,
                            conflict,
                            Some(progress),
                            Some(ctx.cancellation_token),
                        )
                    })
                    .unwrap_or_else(|| Err(unsupported_write_err()))?;
                // An overwrite the FS refused because a folder is involved (#3423): the call still
                // succeeds, so without this the sync would report the item as synced.
                for refused in conflict.refused() {
                    if let Some(i) = srcs.iter().position(|src| *src == refused.src) {
                        rejected.push((items[i].relative.clone(), refused.detail.clone()));
                    }
                }
                // The resolver is shared by the groups.
                conflict.take_left_names();
            } else {
                let count = srcs.len();
                // Folder sync has its own preview and confirmation flow, so the transfer list
                // (#1904) is not built here (the same reason as `preserve_dir_timestamps`). The
                // rows of items left out because of their own name are kept, though (#3234): they
                // are named in the sync's result below.
                let (_, unfinished, res) = cross_fs_copy_items(
                    // Kept to tie each row back to its copy (`rejected_rows`).
                    srcs.clone(),
                    // Sync does not build a list, so no display names are needed either.
                    None,
                    // Sync is a mirror, so nothing is renamed (#1479).
                    None,
                    from_fs.clone(),
                    dest,
                    to_fs.clone(),
                    progress,
                    Some(ctx.cancellation_token),
                    conflict,
                    // Folder sync is a different operation from the copy / move commands and is
                    // outside the scope of the setting `file_operations.preserve_dir_timestamps`
                    // (#1486).
                    false,
                    // Folder sync is outside the scope of #2187 (it does not ask; status quo).
                    None,
                    // Folder sync does not verify (#1387).
                    None,
                );
                // An error that stopped the transfer takes priority (it is the thing to fix
                // first); the left-out items of this run are in the log.
                res?;
                rejected.extend(rejected_rows(&items, &srcs, unfinished));
                done.fetch_add(count, Ordering::Relaxed);
                continue;
            }
            done.fetch_add(srcs.len(), Ordering::Relaxed);
        }
        not_synced_result(rejected)
    }
}

/// The items a streaming transfer of one sync group left out while it went on (#3234): the
/// `Failed` rows, which `cross_fs_copy_items` notes for a name that cannot be placed under the
/// destination (#3211) and for an item of the other kind there (#3423). Each is named by its path relative to the sync roots — the form of the
/// preview's path column — because a rejected name such as `..` alone does not say which item it
/// was. The other kinds are not reported: `Skipped` is the user's choice in a conflict dialog, and
/// `NotAttempted` only accompanies an error that stops the sync anyway.
fn rejected_rows(
    items: &[&SyncCopy],
    srcs: &[PathBuf],
    unfinished: Vec<crate::domain::file_system::UnfinishedItem>,
) -> Vec<(String, crate::domain::file_system::FailureDetail)> {
    use crate::domain::file_system::UnfinishedKind;
    if unfinished.is_empty() {
        return Vec::new();
    }
    // Looked up once per row, so it is an index rather than a scan of the group (a group can hold
    // every item of one destination folder; PR review P3).
    let copy_of: HashMap<&PathBuf, &SyncCopy> = srcs.iter().zip(items.iter().copied()).collect();
    unfinished
        .into_iter()
        .filter_map(|row| {
            let UnfinishedKind::Failed { detail } = row.kind else {
                return None;
            };
            // The row's top-level item is one of this group's copies; its relative path's parent
            // is where the row's own `rel_dir` (which starts with the top item's name) hangs. The
            // parent is what remains after **taking off the top item's name**, not the part
            // before the last `/` — an id-based FS allows `/` inside a name (`2024/Q1`, #1855).
            let top_name = row.rel_dir.first().unwrap_or(&row.name).clone();
            let parent = copy_of
                .get(&row.top_src)
                .and_then(|c| c.relative.strip_suffix(top_name.as_str()))
                .and_then(|p| p.strip_suffix('/'))
                .map(str::to_string);
            let name = parent
                .into_iter()
                .chain(row.rel_dir)
                .chain(std::iter::once(row.name))
                .collect::<Vec<_>>()
                .join("/");
            Some((name, detail))
        })
        .collect()
}

/// Folds the items a sync left out (#3234) into its result: `Ok` when there are none, otherwise a
/// partial failure naming them with the first one's reason (the same shape as #2668).
fn not_synced_result(
    rejected: Vec<(String, crate::domain::file_system::FailureDetail)>,
) -> Result<(), AppError> {
    use crate::domain::file_system::FailureDetail;
    let Some((_, first)) = rejected.first() else {
        return Ok(());
    };
    let mixed = rejected.iter().any(|(_, d)| d != first);
    let cause = match first.clone() {
        FailureDetail::Raw(text) => ErrorDetail::Raw(text),
        FailureDetail::Localized { key, args } => ErrorDetail::Localized { key, args },
    };
    Err(AppError::ItemsNotSynced {
        names: crate::domain::error::summarize_names(rejected.iter().map(|(n, _)| n)),
        cause: Box::new(cause),
        mixed,
    })
}

impl FileJob for SyncApplyJob {
    fn op_type(&self) -> usize {
        file_op::SYNC_APPLY
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // The copies aside are counted too when they are made (only with the Virtual Trash on), so
        // the running count never exceeds the total (#3088).
        let aside = if self.virtual_trash.is_some() {
            self.plan.set_asides.len()
        } else {
            0
        };
        let total = self.plan.total() + aside;
        // Each `copy_items` / `delete_items` counts only what it received, from 0, so passing
        // that through as is would make the count bar roll back every time the destination
        // changes. Add the completed count to turn it into a running number for the whole job.
        let done = AtomicUsize::new(0);
        let outer = ctx.progress;
        let report = |info: ProgressInfo| {
            outer(ProgressInfo {
                total_items: total,
                processed_items: done.load(Ordering::Relaxed) + info.processed_items,
                ..info
            });
        };
        // First copy the versions the overwrites will replace into the Virtual Trash (#3088): this
        // changes nothing on the right, so a failure here stops the sync with nothing to undo.
        let unit = self.copy_replaced_versions(ctx, &report, &done)?;
        // Run the deletions next. In a kind mismatch (replacing the directory on the right with a
        // same-named file from the left), if the order were reversed, the deletion would take away
        // the file that was just put in place.
        if let Err(e) = self.delete_extras(ctx, &report, &done) {
            // Nothing was overwritten yet, so the copies aside would only be clutter.
            if let (Some(policy), Some(unit)) = (self.virtual_trash.as_ref(), unit.as_deref()) {
                super::virtual_trash_jobs::discard_set_aside_unit(policy, unit);
            }
            return Err(e);
        }
        // A failure from here on keeps the unit: some overwrites may already have happened.
        self.copy_differences(ctx, &report, &done)
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        // The job does not hold the root of the sync destination, so `destination` is not set.
        // Instead, each copy holds in `to` the place it writes per item (`dest_dir` + name) — so
        // that the overwritten file on the right can be looked up by its destination path (PR
        // review P2). Sync does not build `transfer_undo`, so it cannot be made up for by the
        // re-check in `land_subjects`.
        let deletes = self.plan.deletes.iter().map(|d| {
            let path = d.target.to_fs_path();
            SubjectItem::of(d.target.file_name().unwrap_or_default(), &path)
        });
        let copies = self.plan.copies.iter().map(|c| {
            let name = c.source.file_name().unwrap_or_default();
            let mut item = SubjectItem::of(name.clone(), &c.source.to_fs_path());
            item.to = sync_copy_destination(&c.dest_dir, &name);
            item
        });
        Some(OperationSubjects::new(deletes.chain(copies), None))
    }
}

/// The job that computes the hashes of the selected files and verifies their digital signatures
/// (#643 / #1240).
///
/// It only reads, so it uses the `Concurrent` lane (the same reason as `SyncScanJob` /
/// `ApplyViewPropsJob` — it should not block file operations). The result is piled into
/// `collected`, and the UI thread reads it out on the completion notification
/// (`op_type = HASH_FILES`) and shows the dialog.
///
/// **A single failure does not discard the batch.** Even if unreadable files (permissions, locks,
/// a network outage) are mixed in, the other results are returned, and the failure is kept as a
/// message in [`FileHashEntry::outcome`]. It aborts only on cancellation, which means stopping
/// the whole job.
pub struct FileHashJob {
    pub items: Vec<HashTarget>,
    /// The source FS of the targets. Local, inside an archive, cloud or connection file system —
    /// any will do as long as it implements `open_read`.
    pub fs: Arc<dyn FileSystem>,
    pub algorithms: Vec<HashAlgorithm>,
    /// The signature verifier (#1240). If `None`, signatures are not looked at.
    ///
    /// **Whether it is passed expresses "whether the target is local".** `WinVerifyTrust`
    /// requires a real file path, so the caller passes it only when the target is local. It must
    /// not be judged here from how the path looks — an item inside an archive also looks like an
    /// absolute path.
    ///
    /// This verification **goes out to the network (revocation checking)**. That is why it runs
    /// on the job thread, and the same route must not be called from the UI thread.
    pub verifier: Option<Arc<dyn SignatureVerifier>>,
    /// Where results are collected. The UI thread reads it out on completion.
    pub collected: Arc<Mutex<Vec<FileHashEntry>>>,
}

impl FileHashJob {
    /// Computes one item. The `Err` of the return value is **only cancellation** (= aborting the
    /// whole job). A read failure is folded into the entry and returned as `Ok`.
    fn hash_one(
        &self,
        target: &HashTarget,
        ctx: &JobContext,
        report: &dyn Fn(u64, &str),
        done_bytes: u64,
    ) -> Result<FileHashEntry, AppError> {
        let outcome = self
            .fs
            .open_read(&target.path)
            .and_then(|mut reader| {
                hash_stream(
                    reader.as_mut(),
                    &self.algorithms,
                    None,
                    Some(ctx.cancellation_token),
                    &|n| report(done_bytes + n, &target.name),
                )
            })
            .map_err(|e| {
                // Cancellation is not the failure of this one item but an abort of the whole job. If
                // folded into the entry, it would remain as an "unreadable file", and something the
                // user stopped on purpose would look like a failure.
                if matches!(e, AppError::OperationCancelled) {
                    return e;
                }
                log::warn!("hash computation failed: {}: {e}", target.path.display());
                e
            });
        match outcome {
            Err(AppError::OperationCancelled) => Err(AppError::OperationCancelled),
            other => Ok(FileHashEntry {
                target: target.clone(),
                outcome: other.map_err(|e| e.as_detail()),
                signature: None,
            }),
        }
    }

    /// Verifies the digital signature of one item (#1240). If there is no verifier, `None` (=
    /// not verified).
    ///
    /// **It does not return `Err` even on failure.** As on the hash side, the batch is not
    /// discarded merely because the signature of one item could not be inspected. The fact that it
    /// could not be read is kept as a message and shown in the row.
    fn verify_signature(
        &self,
        target: &HashTarget,
    ) -> Option<
        Result<
            crate::application::file_signature::SignatureReport,
            crate::domain::error::ErrorDetail,
        >,
    > {
        let verifier = self.verifier.as_ref()?;
        Some(verifier.verify(&target.path).map_err(|e| {
            log::warn!(
                "signature verification failed: {}: {e}",
                target.path.display()
            );
            e.as_detail()
        }))
    }

    /// Takes a marker of the actual file. It is not taken when signatures are not inspected (there
    /// is no `verifier`).
    ///
    /// The route that reads the hash (`open_read`) and the route that inspects the signature
    /// (`WinVerifyTrust` reopens from the path) open the file separately, so **if it is swapped in
    /// between, the results of different files line up in one row**. It is taken in order to
    /// detect that by comparing before and after.
    ///
    /// **Size and modification time are not enough** (they match if the file is swapped for one of
    /// the same size and the time is restored), so it uses
    /// [`FileIdentity`](crate::application::file_signature::FileIdentity), which also looks at the
    /// volume serial number, the file ID and the change time.
    fn identity(
        &self,
        target: &HashTarget,
    ) -> Option<crate::application::file_signature::FileIdentity> {
        self.verifier.as_ref()?.identity(&target.path)
    }
}

impl FileJob for FileHashJob {
    fn op_type(&self) -> usize {
        file_op::HASH_FILES
    }

    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // The total is the sum of the sizes the list holds. All of it is known up front, so it can
        // claim `ByteProgressScope::Job`, and the transfer speed and remaining time (#904) are
        // shown as is.
        let total_bytes: u64 = self.items.iter().map(|i| i.size).sum();
        let total_items = self.items.len();
        let outer = ctx.progress;
        let processed_items = AtomicUsize::new(0);
        let report = |bytes: u64, name: &str| {
            outer(ProgressInfo {
                total_items,
                processed_items: processed_items.load(Ordering::Relaxed),
                total_bytes,
                // The size in the list can be stale, and if the amount actually read exceeds it, the
                // ratio goes over 100% and the bar breaks. The total side cannot be moved (it is
                // the denominator of the remaining time), so the numerator is capped.
                processed_bytes: bytes.min(total_bytes),
                current_item_name: name.to_string(),
                byte_scope: ByteProgressScope::Job,
            })
        };

        let mut done_bytes = 0u64;
        for target in &self.items {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            // Show "which file is current" before the read starts. For a large file the name would
            // stay that of the previous file until the first chunk returns.
            report(done_bytes, &target.name);

            // Only when signatures are inspected, note the file's state before the hash is read
            // (for the comparison described below).
            let identity_before = self.identity(target);

            let mut entry = self.hash_one(target, ctx, &report, done_bytes)?;
            // Signature verification is performed **only on files that could be read** (#1240). For
            // one that could not be read, `WinVerifyTrust` would also fail for the same reason, and
            // two failures with different causes would merely line up in the row of the same file.
            // "Not verified" stays `None` and does not claim "there is no signature".
            //
            // Cancellation is checked just before because this call **cannot be interrupted**.
            // Going out to the network for revocation checking can take several seconds to return,
            // and the stop is delayed by that much.
            if entry.outcome.is_ok() && !ctx.cancellation_token.load(Ordering::Relaxed) {
                entry.signature = self.verify_signature(target);

                // **The hash and the signature must be of the same file.** The two open the file
                // separately, so if it is swapped in between, "the hash of the old contents" and
                // "the signature of the new contents is valid" line up in the same row. This can
                // happen ordinarily through the completion of a download or an update by another
                // process, and since this screen is used to judge the safety of distributed files,
                // a mixed result is the one thing that must never be shown. When detected, neither
                // result is shown (if only one were kept, the kept side would look verified).
                //
                // **If the marker could not be taken, the answer is "cannot be confirmed", not
                // "unchanged".** The failure to take it is not itself evidence of identity, and
                // letting `None == None` pass as a match would silently let a vanished file or a
                // change in permissions through.
                if self.verifier.is_some() {
                    let identity_after = self.identity(target);
                    match (identity_before, identity_after) {
                        (Some(before), Some(after)) if before == after => {}
                        (Some(_), Some(_)) => {
                            log::warn!(
                                "the file changed during verification: {}",
                                target.path.display()
                            );
                            entry.outcome = Err(crate::domain::error::ErrorDetail::key(
                                "file-verify-changed-during-check",
                            ));
                            entry.signature = None;
                        }
                        _ => {
                            log::warn!(
                                "could not confirm that the file did not change during verification: {}",
                                target.path.display()
                            );
                            entry.outcome = Err(crate::domain::error::ErrorDetail::key(
                                "file-verify-identity-unknown",
                            ));
                            entry.signature = None;
                        }
                    }
                }
            }
            // Accumulate progress with **the amount actually read** (not the size in the list). For
            // a failed item, add its size — otherwise the ratio from then on would not reach the
            // total, and the bar would never get to the end.
            done_bytes += match &entry.outcome {
                Ok(o) => o.bytes_hashed,
                Err(_) => target.size,
            };
            processed_items.fetch_add(1, Ordering::Relaxed);
            self.collected
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(entry);
            report(done_bytes, &target.name);
        }
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

/// The job that computes the total size of the selected items (#39).
///
/// It only enumerates, so it uses the `Concurrent` lane (the same reason as `SyncScanJob` /
/// `FileHashJob` — it should not block file operations). The result is returned to the UI by the
/// dedicated notification [`FolderSizeNotifier`], and **no progress dialog is shown**
/// (`FOLDER_SIZE` is `Dedicated`). If a dialog opened and closed every time a few folders were
/// measured, it would not be an operation that can be pressed casually on demand. Aborting is not
/// done with the dialog's cancel button; the UI side calls `request_cancel` on navigation or on a
/// new request.
///
/// **A single failure does not discard the batch.** Even if unreadable folders are mixed in, the
/// results of the other targets are returned, and the failure is kept as a message in
/// [`FolderSizeEntry::outcome`] (the same decision as `FileHashJob` of #643).
///
/// [`FolderSizeNotifier`]: super::FolderSizeNotifier
pub struct FolderSizeJob {
    pub targets: Vec<FolderSizeTarget>,
    /// The source FS of the targets. Any FS will do as long as it implements `list_directory`.
    pub fs: Arc<dyn FileSystem>,
    /// The result per target. The UI thread reads it out on the completion notification
    /// ([`FolderSizePhase::Finished`]).
    pub collected: Arc<Mutex<Vec<FolderSizeEntry>>>,
    pub notifier: Arc<dyn super::FolderSizeNotifier>,
    /// The matching term of the held filter (#1347, #2229). It narrows only what is below a folder
    /// target (a top-level target that is a file is counted regardless; the convention of
    /// `measure_target`). Metadata conditions (`width:` etc., #2577) are also evaluated.
    pub mask: Option<String>,
    /// The calculation of disk usage (#1481). If `true`, the allocated size is also obtained in
    /// addition to the logical size (heavy, because a handle is opened per file). `false` calls
    /// the probe not at all, as before.
    pub on_disk: bool,
}

/// The interval at which notifications during the scan are thinned out.
///
/// Progress comes up every time one folder has been read, so in a tree with a large number of
/// small folders it would be thousands of times per second. Calling `PostMessage` as is would fill
/// the message queue and make the UI sluggish (the same reason as the generic progress route
/// thinning at 100ms).
const FOLDER_SIZE_NOTIFY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

impl FolderSizeJob {
    fn notify(&self, ctx: &JobContext, totals: FolderSizeTotals, phase: super::FolderSizePhase) {
        self.notifier.notify_folder_size(super::FolderSizeUpdate {
            job_id: ctx.job_id,
            totals,
            phase,
        });
    }

    fn push(&self, entry: FolderSizeEntry) {
        self.collected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(entry);
    }
}

impl FileJob for FolderSizeJob {
    fn op_type(&self) -> usize {
        file_op::FOLDER_SIZE
    }

    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        // The running total of what is settled. It does not include the one being scanned, and
        // only at notification time the progress at that moment is added (writing the progress
        // back into the settled side would mix the share of a failed target into the final
        // result).
        let mut done = FolderSizeTotals::default();
        let last_sent = std::cell::Cell::new(std::time::Instant::now());
        // Build it once and reuse it for all targets (the same reason as
        // `ItemCondition::matcher`). Metadata conditions (#2577) are read and evaluated one item at
        // a time on this job's thread during the scan.
        let mask = self
            .mask
            .as_deref()
            .map(crate::application::subtree_mask::SubtreeMask::parse);

        // There is a single allocation meter for all targets (to remove hard-link duplicates across
        // targets).
        let probe = crate::infrastructure::local_filesystem::query::file_allocation;
        let mut tally = self
            .on_disk
            .then(|| crate::application::folder_size::AllocationTally::new(&probe));

        for target in &self.targets {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                self.notify(ctx, done, super::FolderSizePhase::Cancelled);
                return Err(AppError::OperationCancelled);
            }

            let report = |partial: FolderSizeTotals| {
                let now = std::time::Instant::now();
                if now.duration_since(last_sent.get()) < FOLDER_SIZE_NOTIFY_INTERVAL {
                    return;
                }
                last_sent.set(now);
                let mut running = done;
                running.add(partial);
                self.notify(ctx, running, super::FolderSizePhase::Running);
            };

            // Take the mtime obtained by a direct stat before the enumeration (local folders only).
            // The calculation itself enumerates what is below, so taking it afterwards would save
            // "the value advanced by this calculation", and the comparison the next time it is
            // opened would always mismatch. Because it is taken before the enumeration, a change
            // that happens during the calculation falls conservatively to the "stale" side (it is
            // merely treated as old the next time it is opened, which does no harm).
            let direct = if target.is_dir {
                match &target.path {
                    crate::domain::virtual_path::VirtualPath::Physical(p) => {
                        crate::infrastructure::local_filesystem::query::direct_modified(p)
                    }
                    // Cloud, archive and connection file systems keep the mtime from the list (the
                    // list's value comes from an API and is trustworthy, or there is no means of a
                    // direct stat).
                    _ => None,
                }
            } else {
                None
            };

            // The substitution of the logical size for a target that is not Physical is handled by
            // `measure_target` (we only pass the tally).
            match crate::application::folder_size::measure_target(
                self.fs.as_ref(),
                target,
                Some(ctx.cancellation_token),
                &report,
                mask.as_ref(),
                &crate::infrastructure::item_metadata::MetadataResolver,
                tally.as_mut(),
            ) {
                // Cancellation is not the failure of this one item but an abort of the whole job. If
                // folded into the entry, it would remain as an "unreadable folder", and something
                // the user stopped on purpose would look like a failure.
                Err(AppError::OperationCancelled) => {
                    self.notify(ctx, done, super::FolderSizePhase::Cancelled);
                    return Err(AppError::OperationCancelled);
                }
                Ok(totals) => {
                    done.add(totals);
                    let mut target = target.clone();
                    if let Some(direct) = direct {
                        target.modified = Some(direct);
                    }
                    self.push(FolderSizeEntry {
                        target,
                        outcome: Ok(totals),
                    });
                }
                Err(e) => {
                    log::warn!("folder size calculation failed: {}: {e}", target.name);
                    // A target that was entirely unreadable is also counted as an "unreadable
                    // branch". Without counting it, `0 B` would be shown without a caveat even
                    // though nothing could be read.
                    done.unreadable += 1;
                    self.push(FolderSizeEntry {
                        target: target.clone(),
                        outcome: Err(e.as_detail()),
                    });
                }
            }
        }

        // Announce completion after the results have been piled up. If announced first, the UI
        // would read an empty `collected`.
        self.notify(ctx, done, super::FolderSizePhase::Finished);
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

/// Groups copies by "destination directory × whether it overwrites".
///
/// They are grouped by destination because `copy_items` takes the form of passing several sources
/// for a single destination (a sync across levels has to be re-split into this unit). They are
/// also split by direction (#1383) because the source FS and the destination FS are swapped. They
/// are also split by whether they overwrite because only "the items the preview showed as
/// overwrites" can be pre-approved, and mixing a new copy into the same call would overwrite that
/// one too without confirmation. The order of first appearance is kept (so that the order of the
/// preview matches the execution order).
pub(super) fn group_by_dest(
    copies: &[SyncCopy],
) -> Vec<(VirtualPath, bool, SyncDirection, Vec<&SyncCopy>)> {
    let mut groups: Vec<(VirtualPath, bool, SyncDirection, Vec<&SyncCopy>)> = Vec::new();
    let mut index: HashMap<(String, bool, bool), usize> = HashMap::new();
    for copy in copies {
        let key = (
            copy.dest_dir.to_canonical_url(),
            copy.overwrite,
            // `SyncDirection` does not implement Hash, so the direction goes into the key as the
            // boolean "is it right to left".
            copy.direction == SyncDirection::ToSource,
        );
        match index.get(&key) {
            Some(&at) => groups[at].3.push(copy),
            None => {
                index.insert(key, groups.len());
                groups.push((
                    copy.dest_dir.clone(),
                    copy.overwrite,
                    copy.direction,
                    vec![copy],
                ));
            }
        }
    }
    groups
}

// ============================================================================
// Duplicate file search (#879)
// ============================================================================

use crate::application::duplicate_finder::{
    DUPLICATE_HASH, DuplicateCandidate, DuplicateGroup, DuplicateHashCache, DuplicateScan, HashKey,
    PARTIAL_HASH_BYTES, dedup_by_path, group_by_hash, group_by_size, keep_group,
};
use crate::application::file_hash::HashOutcome;
use crate::application::item_condition::{ItemCondition, ItemConditionMatcher};
use crate::domain::file_system::FileType;
use std::path::Path;
use std::sync::atomic::AtomicU64;

/// The result of the second stage (head hash).
enum HeadPass {
    /// The head hashes are complete. Subdivide by value, and send only the groups that still have
    /// several members to the third stage.
    Hashed(Vec<(DuplicateCandidate, HashKey)>),
    /// This group contains a target whose **head alone cannot be read** (RAR over its limit;
    /// #1094), so it gives up on the head comparison and compares the whole group by the whole-file
    /// hash. The contents are the candidates that could be read (those whose read failed are
    /// excluded).
    ///
    /// Using the whole-file hash for just that one is not enough. The comparison key is
    /// `(hex value, whether it was truncated)`, and a whole-file hash differs from a head hash in
    /// **both the value and the truncation flag**, so there is no way for it to land in the same
    /// group as its counterpart (i.e. it would always be missed even if the contents are the same).
    /// The amount read increases, but everyone is put on the same footing.
    NeedsWholeGroup(Vec<DuplicateCandidate>),
}

/// Extends the relative path from the scan start by one level. The separator is `/` (the same
/// notation as `join_relative` in `folder_sync` — it is a relative notation shown to people, not a
/// real path, so it is not matched to each FS's separator character).
fn join_scan_prefix(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    }
}

/// The scan job that looks for duplicate files under the specified folders by staged comparison
/// (#879).
///
/// It only reads, so it uses the `Concurrent` lane (the same reason as `SyncScanJob` /
/// `FileHashJob`). The result is piled into `collected`, and the UI thread reads it out on the
/// completion notification (`op_type = FIND_DUPLICATES`) and shows the result dialog.
///
/// There are three stages:
///
/// 1. Enumerate everything below recursively and group by **size**. A unique size drops out here
///    (not a single byte is read). This stage is the most effective.
/// 2. Hash the **first [`PARTIAL_HASH_BYTES`] bytes** of the remaining candidates and subdivide by
///    value.
/// 3. Hash the **whole file** only for the groups that still have several members, and confirm
///    what is subdivided by value as duplicates.
///
/// A group for which `truncated` was not set in the second stage (i.e. read to the end) skips the
/// third stage, because its value is already the whole-file hash. The measured
/// [`HashOutcome::truncated`] is used for the judgment because, even if the size in the list is
/// stale, "whether it was read to the end" is the one thing it cannot get wrong.
///
/// **A single failure does not discard the batch** (the same as `FileHashJob`). A file that could
/// not be read is removed from the candidates and counted, and the judgment of the rest continues.
/// It aborts only on cancellation.
pub struct DuplicateScanJob {
    /// The scan starts (made plural in #1466). Even if the same file is found twice through nested
    /// starts, the candidates are deduplicated by path, so it does not pair with itself.
    pub roots: Vec<DuplicateScanRoot>,
    /// The reference files. If non-empty, it is reference mode (only the groups that contain a
    /// reference are reported).
    pub references: Vec<DuplicateReference>,
    /// A filter applied **only to the files** found by the scan. Folders are descended into
    /// without being filtered. It is not applied to the references.
    pub filter: Option<ItemCondition>,
    /// The in-session hash cache held by `JobManager` (#2565). Scans repeated in the same window
    /// share it, and files whose size and modification time have not changed are not read again.
    pub hash_cache: Arc<DuplicateHashCache>,
    /// Where results are collected. The UI thread reads it out on completion.
    pub collected: Arc<Mutex<DuplicateScan>>,
}

/// One scan start of the duplicate search.
pub struct DuplicateScanRoot {
    pub path: PathBuf,
    /// The display name of the start shown in the result's "location". It is prepended to
    /// `label/relative path` only when there are two or more starts.
    pub label: String,
    /// The FS to scan. It only needs `list_directory` and `open_read`, so local, inside an archive,
    /// cloud and connection file systems all work.
    pub fs: Arc<dyn FileSystem>,
}

/// One reference file of the duplicate search. It may be on an FS different from the one being
/// searched, so it holds the FS to read from itself.
pub struct DuplicateReference {
    pub candidate: DuplicateCandidate,
    pub fs: Arc<dyn FileSystem>,
}

/// Puts `fs` into the FS table (where the index of `DuplicateCandidate::source` points) and
/// returns its index. If it is the same instance (`Arc::ptr_eq`), the existing index is reused.
fn fs_table_index(table: &mut Vec<Arc<dyn FileSystem>>, fs: &Arc<dyn FileSystem>) -> usize {
    if let Some(at) = table.iter().position(|t| Arc::ptr_eq(t, fs)) {
        return at;
    }
    table.push(fs.clone());
    table.len() - 1
}

/// The context for one scan start (for [`DuplicateScanJob::walk`]).
struct WalkEnv<'a, 'b> {
    fs: &'a Arc<dyn FileSystem>,
    /// The index of `fs` in the FS table.
    source: usize,
    filter: Option<&'a ItemConditionMatcher<'a>>,
    ctx: &'a JobContext<'b>,
}

/// The context shared across stages.
struct StageEnv<'a> {
    /// The FS table. A candidate looks it up here by `source` to open it.
    fss: &'a [Arc<dyn FileSystem>],
    /// Whether it is reference mode (passed to the judgment of [`keep_group`]).
    reference_mode: bool,
}

/// The progress bookkeeping (dedicated to [`DuplicateScanJob`]).
///
/// For each file it books **exactly "the size in the list"**, only once in its lifetime. The head
/// part read in the second stage is read again in the third stage (the same bytes are transferred
/// twice), but the bookkeeping happens only once, so the ratio reaches the total while remaining
/// monotonically increasing.
///
/// Every time one size group has been processed, it is aligned to "the total up to that point"
/// with [`sync_to`](Self::sync_to). A file that became unique in the second stage and dropped out
/// disappears from the group and cannot be counted one by one, so the books are balanced all at
/// once at the group boundary. If anything were left unbooked, the bar would never get to the end.
struct DuplicateProgress<'a, 'b> {
    ctx: &'a JobContext<'b>,
    total_items: usize,
    total_bytes: u64,
    /// The number of bytes booked.
    done: AtomicU64,
    /// The number of files whose fate is settled.
    settled: AtomicUsize,
}

impl DuplicateProgress<'_, '_> {
    /// Reports the current booked amount plus "the progress of the file being read".
    fn report(&self, in_flight: u64, name: &str) {
        (self.ctx.progress)(ProgressInfo {
            total_items: self.total_items,
            processed_items: self.settled.load(Ordering::Relaxed),
            total_bytes: self.total_bytes,
            // If the size in the list is smaller than the real file, the amount read exceeds the
            // total. The total cannot be moved (it is the denominator of the remaining time), so
            // the numerator is capped (the same as `FileHashJob`).
            processed_bytes: (self.done.load(Ordering::Relaxed) + in_flight).min(self.total_bytes),
            current_item_name: name.to_string(),
            byte_scope: ByteProgressScope::Job,
        });
    }

    fn credit(&self, bytes: u64) {
        self.done.fetch_add(bytes, Ordering::Relaxed);
    }

    /// Counts one candidate as "finished being examined".
    ///
    /// **It counts at the point the second stage (head hash) is finished**, and does not count in
    /// the re-read of the third stage (the same file would be counted twice). The count expresses
    /// "how many of the candidates have been touched".
    ///
    /// If it counted only at group boundaries, then in a scan with only one size group (when there
    /// are a great many files of the same size) the count bar would stay stuck at 0 until the end —
    /// the count bar of the progress dialog uses `processed_items` as its position as is.
    fn note_item(&self) {
        self.settled.fetch_add(1, Ordering::Relaxed);
    }

    /// At the boundary of a size group, aligns to the running total up to that point and **reports
    /// once with that value**.
    ///
    /// The arguments are "the total size and count of the files processed so far". The incremental
    /// bookkeeping can only ever be at or below this (at most the file's size is booked per file),
    /// so the ratio does not roll back.
    ///
    /// **Aligning alone is not enough; the report is needed too.** The preceding report was an
    /// in-progress value of the last file read, and unless it is issued again here, the balanced
    /// value never reaches the UI even once — even at the last group, the job would complete with
    /// the bar not reaching the total.
    fn sync_to(&self, bytes: u64, items: usize, name: &str) {
        self.done.store(bytes, Ordering::Relaxed);
        self.settled.store(items, Ordering::Relaxed);
        self.report(0, name);
    }
}

impl DuplicateScanJob {
    /// Enumerates under `dir` depth-first and piles the files into `out` as candidates.
    ///
    /// If the start itself cannot be read, the job fails (there is no place to search). A branch
    /// below it that cannot be read is skipped and counted — swallowing it would tell the user
    /// "there are none" about the duplicates in that branch.
    ///
    /// `prefix` is the relative path from the start to `dir` (empty for the start itself). It is
    /// **built while descending** because there are FSs whose location cannot be derived from the
    /// shape of the path ([`DuplicateCandidate::location`]).
    fn walk(
        env: &WalkEnv,
        dir: &Path,
        prefix: &str,
        out: &mut Vec<DuplicateCandidate>,
        scan: &mut DuplicateScan,
        is_root: bool,
    ) -> Result<(), AppError> {
        let ctx = env.ctx;
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let mut sink = VecSink::default();
        match env
            .fs
            .list_directory(dir, &mut sink, Some(ctx.cancellation_token))
        {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            Err(e) if is_root => return Err(e),
            Err(e) => {
                log::warn!(
                    "enumeration failed in the duplicate search (skipping this branch): {dir:?}: {e}"
                );
                scan.unreadable_dirs += 1;
                return Ok(());
            }
        }

        let mut subdirs: Vec<(PathBuf, String)> = Vec::new();
        for item in sink.items {
            if item.file_type == FileType::ParentDir {
                continue;
            }
            // Links, both files and folders, are excluded from the targets (the same rule as #940).
            // A folder would keep the scan from ever ending because of a junction cycle, and a
            // file is not an independent copy, so it must not be offered as a deletion candidate.
            //
            // **Look at both the attribute bit and the domain kind.** Only the local FS sets
            // `FILE_ATTRIBUTE_REPARSE_POINT`; SFTP / FTP return a link as `FileType::Symlink` +
            // `attributes = 0` (`map_file_type` / `to_file_item`). Looking at the attribute alone
            // would put these links among the candidates as ordinary files, and since `open_read`
            // follows the target on the server side, they would **line up in the same group as the
            // real file**. If the user deletes the real file and keeps the link, the very
            // reference breakage that was to be avoided here would occur. A local link satisfies
            // both conditions, so adding one of them does not increase what is missed.
            //
            // A tag whose contents can be read transparently (deduplication, etc.) is a real file,
            // so it is put among the candidates (#2402).
            if item.file_type == FileType::Symlink || item.is_opaque_reparse_point() {
                scan.skipped_links += 1;
                continue;
            }
            if item.is_dir() {
                let child = join_scan_prefix(prefix, &item.name);
                subdirs.push((item.path, child));
                continue;
            }
            // The filter is applied only to files (folders are routed above to the side that is
            // descended into). It is placed after the exclusion of links, so the number of links is
            // counted regardless of the filter.
            if let Some(filter) = env.filter
                && !filter.matches(&item, &item.name.to_lowercase())
            {
                continue;
            }
            out.push(DuplicateCandidate {
                path: item.path,
                name: item.name,
                size: item.size,
                modified: item.last_modified,
                location: prefix.to_string(),
                source: env.source,
                is_reference: false,
            });
        }
        // The total is not known until the scan finishes. There is no byte denominator yet either,
        // so say "calculating" with `ByteProgressScope::Calculating` (#1234). The speed estimate
        // does not accumulate samples during this time, so the initial speed does not jump when
        // bytes start moving in the second stage.
        (ctx.progress)(ProgressInfo {
            total_items: 1,
            processed_items: out.len().max(1),
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: crate::fl!("duplicate-scan-progress", count = out.len()),
            byte_scope: ByteProgressScope::Calculating,
        });

        for (sub, sub_prefix) in subdirs {
            Self::walk(env, &sub, &sub_prefix, out, scan, false)?;
        }
        Ok(())
    }

    /// Hashes one file (only the head if there is a `limit`).
    ///
    /// `limit` is **also passed to the side that opens the stream**. Without `open_read_bounded`,
    /// on an FS where `open_read` builds the whole file before returning it (archives), the
    /// head truncation loses its meaning, and on the cloud the entire contents would be
    /// transferred. The `limit` on the `hash_stream` side is for setting
    /// [`HashOutcome::truncated`], and both are needed.
    ///
    /// A format whose "head alone cannot be read" (RAR; #1094) is returned to the caller as
    /// [`AppError::ArchiveEntryTooLarge`] as is. **It must not be mixed with a read failure** —
    /// that would count something that can be read as "could not be read". How it is handled is
    /// decided by [`hash_heads`](Self::hash_heads).
    ///
    /// The token is also passed to the entry point — the archive reader can be stopped (#2108).
    fn hash_file(
        fs: &Arc<dyn FileSystem>,
        path: &Path,
        limit: Option<u64>,
        ctx: &JobContext,
        progress: &dyn Fn(u64),
    ) -> Result<HashOutcome, AppError> {
        let mut reader = match limit {
            Some(l) => fs.open_read_bounded(path, l, Some(ctx.cancellation_token))?,
            None => fs.open_read(path)?,
        };
        hash_stream(
            reader.as_mut(),
            &[DUPLICATE_HASH],
            limit,
            Some(ctx.cancellation_token),
            progress,
        )
    }

    /// Folds the hash result into a [`HashKey`].
    ///
    /// Only one kind was requested, so the value is always present, but `unwrap` is not used —
    /// even if `hashes` is empty, it becomes the key "empty hex value", which **matches only
    /// others like itself**, so it does not tip toward wrongly reporting a duplicate.
    fn key_of(outcome: &HashOutcome) -> HashKey {
        HashKey {
            hex: outcome.get(DUPLICATE_HASH).unwrap_or_default().to_string(),
            truncated: outcome.truncated,
        }
    }

    /// Second stage: hash the head of each candidate. Those that could not be read are removed
    /// from the candidates.
    ///
    /// Even when it hits a target whose "head alone cannot be read" (#1094), it **does not bail out
    /// midway**. If it did, the candidates after that point would be passed to the third stage
    /// having bypassed the bookkeeping (bytes and count), and the treatment within the group would
    /// be uneven — the count would not advance to the end of the group, and the bytes would fall
    /// short by the head portion for each candidate. It runs to the end and passes the group to the
    /// third stage in a state where **everyone in the group has been booked the same amount**.
    fn hash_heads(
        &self,
        files: &[DuplicateCandidate],
        ctx: &JobContext,
        p: &DuplicateProgress,
        scan: &mut DuplicateScan,
        env: &StageEnv,
    ) -> Result<HeadPass, AppError> {
        let mut hashed = Vec::with_capacity(files.len());
        // The candidates that could be read (including those whose "head alone cannot be read").
        // This is what is passed to the third stage, and those whose read failed are not included —
        // including them would make them fail once more in the whole-file hash and count
        // `unreadable_files` twice.
        let mut readable = Vec::with_capacity(files.len());
        let mut needs_whole_group = false;
        for c in files {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            // Show "which file is current" before the read starts (for a large file the name would
            // stay that of the previous file until the first chunk returns).
            p.report(0, &c.name);
            let head = c.size.min(PARTIAL_HASH_BYTES);
            let fs = &env.fss[c.source];
            // If the same version was already computed in a previous scan, do not read it (#2565).
            // The booking is the same amount as on a miss.
            if let Some(key) = self.hash_cache.lookup_head(fs, c) {
                p.credit(head);
                hashed.push((c.clone(), key));
                readable.push(c.clone());
                p.note_item();
                continue;
            }
            let outcome = Self::hash_file(fs, &c.path, Some(PARTIAL_HASH_BYTES), ctx, &|n| {
                p.report(n.min(head), &c.name)
            });
            match outcome {
                Ok(o) => {
                    p.credit(head);
                    let key = Self::key_of(&o);
                    self.hash_cache.store_head(fs, c, &key);
                    hashed.push((c.clone(), key));
                    readable.push(c.clone());
                }
                Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
                // "Head alone cannot be read" is not a read failure (#1094). Even if only this one
                // were turned into a whole-file hash, it **would not meet its counterpart** — both
                // the value and the truncation flag differ from the other candidates that have a
                // head hash, so it always falls into a different group. Give up on the head
                // comparison itself and compare the whole group by the whole file.
                //
                // Not a single byte has been read, but **the head portion is booked anyway**. It is
                // the portion that the whole-file hash after this will certainly read, and not
                // changing how things are booked within the group lets the progress advance
                // naturally (the third stage books only the rest, on the premise that "the head is
                // already booked").
                Err(AppError::ArchiveEntryTooLarge(_)) => {
                    log::debug!(
                        "an entry whose head alone cannot be read is mixed in, so this group is compared by the whole file: {}",
                        c.path.display()
                    );
                    needs_whole_group = true;
                    p.credit(head);
                    readable.push(c.clone());
                }
                Err(e) => {
                    // Do not discard the batch because of the one that could not be read. But do not
                    // drop it silently either — **it has not been confirmed that this file is not a
                    // duplicate.**
                    log::warn!(
                        "head hash failed in the duplicate search: {}: {e}",
                        c.path.display()
                    );
                    scan.unreadable_files += 1;
                }
            }
            // Whether it could be read or not, "one item was examined". It is not counted again
            // in the re-read of the third stage.
            p.note_item();
        }
        Ok(if needs_whole_group {
            HeadPass::NeedsWholeGroup(readable)
        } else {
            HeadPass::Hashed(hashed)
        })
    }

    /// Third stage: hash the whole file and confirm the duplicates.
    fn hash_whole(
        &self,
        files: Vec<DuplicateCandidate>,
        size: u64,
        ctx: &JobContext,
        p: &DuplicateProgress,
        scan: &mut DuplicateScan,
        env: &StageEnv,
    ) -> Result<(), AppError> {
        let head = size.min(PARTIAL_HASH_BYTES);
        let mut hashed = Vec::with_capacity(files.len());
        for c in files {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            p.report(0, &c.name);
            let fs = &env.fss[c.source];
            // If the same version was already computed in a previous scan, do not read it (#2565).
            // The booking is the same amount as on a miss.
            if let Some(hex) = self.hash_cache.lookup_whole(fs, &c) {
                p.credit(c.size.saturating_sub(head));
                hashed.push((
                    c,
                    HashKey {
                        hex,
                        truncated: false,
                    },
                ));
                continue;
            }
            // The head portion was already booked in the second stage. It is re-read, but not
            // booked twice.
            let outcome = Self::hash_file(fs, &c.path, None, ctx, &|n| {
                p.report(n.saturating_sub(head), &c.name)
            });
            p.credit(c.size.saturating_sub(head));
            match outcome {
                Ok(o) => {
                    let key = Self::key_of(&o);
                    self.hash_cache.store_whole(fs, &c, &key.hex);
                    hashed.push((c, key));
                }
                Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
                Err(e) => {
                    log::warn!(
                        "whole-file hash failed in the duplicate search: {}: {e}",
                        c.path.display()
                    );
                    scan.unreadable_files += 1;
                }
            }
        }
        for (key, files) in group_by_hash(hashed) {
            Self::push_confirmed(scan, env, files, size, key.hex);
        }
        Ok(())
    }

    /// Piles a group whose contents are confirmed to match into the result. Before piling it,
    /// **folds aliases by the real file's ID**.
    ///
    /// Deduplication by path ([`dedup_by_path`]) alone cannot tell apart things that reach the same
    /// real file through different paths — via a junction or a directory symlink (`C:\link` →
    /// `C:\data`), a drive mapping and a UNC path (`Z:\` and `\\nas\share`), or a hard link. If
    /// those were made a "duplicate" group, "select all but the first / all but the reference" →
    /// delete would remove the only real file. So in the final stage, items for which
    /// [`FileSystem::file_identity`] is the same are folded into one (first wins; if it is the same
    /// real file as a reference, the reference is kept). Items whose ID cannot be obtained (`None`;
    /// the cloud, etc.) are not folded and rely only on the path comparison. It is looked up only
    /// for confirmed groups, so the number of handle opens is small. After folding, [`keep_group`]
    /// is judged again, and the group is discarded if it no longer satisfies it (tipping toward
    /// missing rather than producing a false positive).
    fn push_confirmed(
        scan: &mut DuplicateScan,
        env: &StageEnv,
        files: Vec<DuplicateCandidate>,
        size: u64,
        hex: String,
    ) {
        if !keep_group(env.reference_mode, &files) {
            return;
        }
        let files = fold_identity_aliases(env.fss, files);
        if !keep_group(env.reference_mode, &files) {
            return;
        }
        scan.groups.push(DuplicateGroup { files, size, hex });
    }
}

/// Folds members that are the same real file ([`FileSystem::file_identity`] is equal) into one.
/// The input order is kept. First wins, but if a **reference** of the same real file comes later,
/// the reference is kept. `None` is not folded.
fn fold_identity_aliases(
    fss: &[Arc<dyn FileSystem>],
    files: Vec<DuplicateCandidate>,
) -> Vec<DuplicateCandidate> {
    use crate::domain::file_system::FileIdentity;
    let mut seen: std::collections::HashMap<FileIdentity, usize> = std::collections::HashMap::new();
    let mut out: Vec<DuplicateCandidate> = Vec::with_capacity(files.len());
    for c in files {
        match fss[c.source].file_identity(&c.path) {
            Some(id) => match seen.get(&id) {
                Some(&at) => {
                    if c.is_reference && !out[at].is_reference {
                        out[at] = c;
                    }
                }
                None => {
                    seen.insert(id, out.len());
                    out.push(c);
                }
            },
            None => out.push(c),
        }
    }
    out
}

impl FileJob for DuplicateScanJob {
    fn op_type(&self) -> usize {
        file_op::FIND_DUPLICATES
    }

    /// Both the scan and the hashing only read, and should not block other file operations (the
    /// same reason as `SyncScanJob` / `FileHashJob`).
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let mut scan = DuplicateScan::default();
        let mut candidates = Vec::new();

        // The FS table. Lined up in the order of the roots' FSs, then the references' FSs, reusing
        // the index for the same instance.
        let mut fss: Vec<Arc<dyn FileSystem>> = Vec::new();
        let matcher = self.filter.as_ref().map(ItemCondition::matcher);
        let multi_root = self.roots.len() > 1;
        let mut root_failure: Option<AppError> = None;
        let mut failed_roots = 0usize;
        // If aborted, do not write a result. Showing a partial list as "the list of duplicates"
        // would have the user delete files while missing the counterparts in places that have not
        // been examined yet.
        for root in &self.roots {
            let source = fs_table_index(&mut fss, &root.fs);
            let env = WalkEnv {
                fs: &root.fs,
                source,
                filter: matcher.as_ref(),
                ctx,
            };
            // If there are two or more starts, the location is `label/relative path` (directly
            // under a start it is `label`).
            let prefix = if multi_root { root.label.as_str() } else { "" };
            match Self::walk(&env, &root.path, prefix, &mut candidates, &mut scan, true) {
                Ok(()) => {}
                Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
                Err(e) => {
                    // The start itself cannot be read. Only when no start can be read does the job
                    // fail; if only some cannot, they are counted as places that could not be read
                    // and the scan continues.
                    log::warn!(
                        "cannot enumerate a start of the duplicate search: {:?}: {e}",
                        root.path
                    );
                    failed_roots += 1;
                    root_failure = Some(e);
                }
            }
        }
        if failed_roots > 0 {
            if failed_roots == self.roots.len() {
                return Err(root_failure.unwrap_or(AppError::OperationCancelled));
            }
            scan.unreadable_dirs += failed_roots;
        }

        let reference_mode = !self.references.is_empty();
        // Make sure that even if the same file is found twice through nested starts, it does not
        // pair with itself.
        let mut candidates = dedup_by_path(candidates);
        let mut references: Vec<DuplicateCandidate> = Vec::with_capacity(self.references.len());
        for r in &self.references {
            let source = fs_table_index(&mut fss, &r.fs);
            references.push(DuplicateCandidate {
                source,
                is_reference: true,
                ..r.candidate.clone()
            });
        }
        // A candidate whose path is equivalent to any reference is excluded regardless of the FS
        // (tipping toward missing). This prevents a reference from pairing with itself.
        if reference_mode {
            candidates.retain(|c| !references.iter().any(|r| r.path == c.path));
        }
        // Put the references first (the order within a group follows the order-of-discovery
        // convention; the references are in the order the caller gave).
        let mut all = references;
        all.append(&mut candidates);
        let candidates = all;
        let env = StageEnv {
            fss: &fss,
            reference_mode,
        };

        // First stage. A file that drops out here is not read at all (not a single byte).
        // In reference mode, size groups unrelated to a reference are dropped here (not a single
        // byte is read). The total is the sum of the size groups that remain.
        let mut size_groups = group_by_size(candidates);
        size_groups.retain(|(_, files)| keep_group(reference_mode, files));
        let p = DuplicateProgress {
            ctx,
            total_items: size_groups.iter().map(|(_, v)| v.len()).sum(),
            total_bytes: size_groups
                .iter()
                .flat_map(|(_, v)| v.iter())
                .map(|c| c.size)
                .sum(),
            done: AtomicU64::new(0),
            settled: AtomicUsize::new(0),
        };

        let mut closed_bytes = 0u64;
        let mut closed_items = 0usize;
        for (size, files) in size_groups {
            closed_bytes += files.iter().map(|c| c.size).sum::<u64>();
            closed_items += files.len();
            // The name to put in the report at the group boundary. `files` is moved after this, so
            // take it here.
            let last_name = files.last().map(|c| c.name.clone()).unwrap_or_default();

            match self.hash_heads(&files, ctx, &p, &mut scan, &env)? {
                HeadPass::Hashed(hashed) => {
                    for (key, files) in group_by_hash(hashed) {
                        if !keep_group(reference_mode, &files) {
                            continue;
                        }
                        if key.truncated {
                            // Only the heads are the same. Read the whole file to confirm.
                            self.hash_whole(files, size, ctx, &p, &mut scan, &env)?;
                        } else {
                            // Read to the end without truncation = this value is already the
                            // whole-file hash. A match of contents is confirmed.
                            Self::push_confirmed(&mut scan, &env, files, size, key.hex);
                        }
                    }
                }
                // A group for which the head comparison is impossible. Compare everyone that could
                // be read by the whole-file hash (#1094). The second stage has already booked the
                // head portion for everyone, so the handling in the third stage is the same as on
                // the normal route.
                HeadPass::NeedsWholeGroup(readable) => {
                    // Even for a group where only the readable candidates remain, a group in
                    // reference mode that lacks a reference or has no counterpart does not need
                    // the whole file read (L1).
                    if keep_group(reference_mode, &readable) {
                        self.hash_whole(readable, size, ctx, &p, &mut scan, &env)?
                    }
                }
            }
            // Balance the books at the group boundary. Files that became unique in the second stage
            // and dropped out, and files that were removed because they could not be read, are
            // booked here for the first time.
            p.sync_to(closed_bytes, closed_items, &last_name);
        }

        *self.collected.lock().unwrap_or_else(|e| e.into_inner()) = scan;
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ============================================================================
// Scan for conditional deletion (#2240)
// ============================================================================

/// The result of [`FilteredDeleteScanJob`]. The material for the confirmation dialog to show "the
/// number of files that will actually be deleted".
#[derive(Clone, Default)]
pub struct FilteredDeleteScan {
    /// The list of files that will actually be deleted after the mask is expanded.
    pub files: Vec<TransferSource>,
    /// The number of items that could not be read / enumerated during the scan (the count of
    /// `UnfinishedItem`).
    pub unfinished_count: usize,
}

/// The pre-confirmation scan of conditional deletion (#2240). Read-only — **it deletes nothing**.
/// A job that merely expands the mask attached to a folder into the files below it and collects
/// the number of targets to show in the confirmation dialog. The deletion is done by the UI
/// submitting a separate `DELETE_ITEMS` after confirmation (the same division of roles as
/// [`DuplicateScanJob`]).
pub struct FilteredDeleteScanJob {
    /// The targets of the scan. The caller must always attach a mask to a folder (the premise of
    /// [`super::flatten_descend::collect_masked_files`]).
    pub items: Vec<TransferSource>,
    /// Where results are collected. The UI thread reads it out on completion.
    pub collected: Arc<Mutex<FilteredDeleteScan>>,
}

impl FileJob for FilteredDeleteScanJob {
    fn op_type(&self) -> usize {
        file_op::COLLECT_FILTERED_DELETE
    }

    /// It only reads and should not block other file operations (the same reason as
    /// `DuplicateScanJob`).
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let mut unfinished = Vec::new();
        let files = super::flatten_descend::collect_masked_files(
            &self.items,
            ctx.progress,
            ctx.cancellation_token,
            &mut unfinished,
            &crate::infrastructure::item_metadata::MetadataResolver,
        )?;
        // On cancellation or error it exits early through `?`, so only the success case reaches
        // here — showing an aborted scan in the confirmation dialog as "the number of targets"
        // would show a number smaller than the real one (the same reason as
        // [`DuplicateScanJob::execute`]).
        *self.collected.lock().unwrap_or_else(|e| e.into_inner()) = FilteredDeleteScan {
            files,
            unfinished_count: unfinished.len(),
        };
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ============================================================================
// CSV/TSV export of a list (#1366)
// ============================================================================

/// One target passed to [`ExportListJob`].
pub struct ExportTarget {
    /// The material of the row to output.
    pub item: FileItem,
    /// The location of this row. It becomes the first argument of the "path" column
    /// ([`DisplayPathFn`](crate::application::list_export::DisplayPathFn)), and the locations of
    /// the rows below are also built from it. `item.path` is an FS boundary path, and connection
    /// file systems and archives have no scheme etc. in it, so the location is held separately by
    /// the side that settles the target (#2434).
    pub location: VirtualPath,
    /// `(FS, path on that FS)` used to descend recursively into what is below. If `None`, it does
    /// not descend — a target whose source FS cannot be looked up, such as a synthetic list,
    /// corresponds to this.
    pub source: Option<(Arc<dyn FileSystem>, PathBuf)>,
}

/// The result of [`ExportListJob`]. The UI thread reads it out on completion and shows it in the
/// completion toast.
#[derive(Clone, Debug, Default)]
pub struct ExportOutcome {
    /// The number of data rows written (the header row is not included).
    pub rows: usize,
    /// The number of branches that could not be read / enumerated during the scan.
    pub unreadable: usize,
}

/// The job that writes the checked rows of a list (or all displayed rows) to CSV/TSV.
///
/// It does both reading (scanning) and writing to the destination, but **it does not change the
/// selected existing items** — the only new thing it creates is one output file, so for the same
/// reason as `FIND_DUPLICATES` / `COLLECT_FILTERED_DELETE` it is `GenericNoRefresh` (the list does
/// not change at all, so it is not re-enumerated).
pub struct ExportListJob {
    pub targets: Vec<ExportTarget>,
    pub options: crate::application::list_export::ExportOptions,
    /// How to build the "path" column. Both top-level rows and rows below are built with this from
    /// **the item itself** and the location of that row (the doc of
    /// [`DisplayPathFn`](crate::application::list_export::DisplayPathFn)).
    pub display_path: crate::application::list_export::DisplayPathFn,
    /// The output destination. Only a physical path returned by the save dialog as
    /// `SIGDN_FILESYSPATH` arrives, so it is held as a `PathBuf` rather than a `VirtualPath`, and
    /// the writing is also done with `std::fs`.
    pub dest: PathBuf,
    /// The result. The UI thread reads it out on completion.
    pub outcome: Arc<Mutex<ExportOutcome>>,
}

/// The in-progress state of the writing. Rows are not accumulated; they are written one at a time
/// to a temporary file (so as not to pile all the items of a large list in memory — a PR review
/// finding).
struct ExportSink<'a, W: std::io::Write> {
    out: W,
    options: &'a crate::application::list_export::ExportOptions,
    rows: usize,
    unreadable: usize,
}

/// Progress is reported every `PROGRESS_EVERY` rows (building the message for every row is not
/// negligible with millions of rows).
const EXPORT_PROGRESS_EVERY: usize = 256;

impl ExportListJob {
    /// Writes one row. **Checks for cancellation before writing** — it can be stopped even in the
    /// middle of formatting and writing.
    fn emit<W: std::io::Write>(
        &self,
        location: &VirtualPath,
        item: &FileItem,
        ctx: &JobContext,
        sink: &mut ExportSink<'_, W>,
    ) -> Result<(), AppError> {
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let row = crate::application::list_export::ExportRow::from_item(
            item,
            (self.display_path)(location, item),
        );
        sink.out
            .write_all(&crate::application::list_export::render_row(
                &row,
                sink.options,
            ))?;
        sink.rows += 1;
        if sink.rows % EXPORT_PROGRESS_EVERY == 1 {
            Self::report_collecting(ctx, sink.rows);
        }
        Ok(())
    }

    /// Writes the rows for one target, and if `options.recursive`, continues depth-first into what
    /// is below (the children line up right after the parent's row).
    fn append_target<W: std::io::Write>(
        &self,
        target: &ExportTarget,
        ctx: &JobContext,
        sink: &mut ExportSink<'_, W>,
    ) -> Result<(), AppError> {
        self.emit(&target.location, &target.item, ctx, sink)?;
        if !self.options.recursive || !target.item.is_dir() || target.item.is_reparse_point() {
            return Ok(());
        }
        let Some((fs, path)) = &target.source else {
            return Ok(());
        };
        self.walk_children(fs.as_ref(), path, &target.location, ctx, sink)
    }

    /// Enumerates under `dir` depth-first and writes in case-insensitive name order.
    ///
    /// The path of a child on its FS uses the `item.path` that the enumeration returned as is (the
    /// same form as [`super::flatten_descend::list_children`] — no home-made concatenation such as
    /// `path.join`. On a flat-id cloud FS (Google Drive / Box) there is no means of building a
    /// `path`, and only the value the FS returned is the material for descending to the next
    /// level).
    ///
    /// The location of a child is built with `dir_location.sibling_from_fs_path(&item.path)`.
    /// `item.path` is an FS boundary path, so without converting it back to a location the scheme
    /// would be lost on connection file systems and archives (#2434).
    ///
    /// A branch whose enumeration failed increments `unreadable` and is skipped, and the scan
    /// continues (the same as `DuplicateScanJob::walk` — a failure of one branch does not give up
    /// the whole export).
    fn walk_children<W: std::io::Write>(
        &self,
        fs: &dyn FileSystem,
        dir: &Path,
        dir_location: &VirtualPath,
        ctx: &JobContext,
        sink: &mut ExportSink<'_, W>,
    ) -> Result<(), AppError> {
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let mut listing = VecSink::default();
        match fs.list_directory(dir, &mut listing, Some(ctx.cancellation_token)) {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            Err(e) => {
                log::warn!(
                    "enumeration failed during the export (skipping this branch): {dir:?}: {e}"
                );
                sink.unreadable += 1;
                return Ok(());
            }
        }

        let mut children: Vec<FileItem> = listing
            .items
            .into_iter()
            .filter(|item| item.file_type != FileType::ParentDir)
            .collect();
        children.sort_by_key(|item| item.name.to_lowercase());

        for item in children {
            let loc = dir_location.sibling_from_fs_path(&item.path);
            self.emit(&loc, &item, ctx, sink)?;
            if item.is_dir() && !item.is_reparse_point() {
                self.walk_children(fs, &item.path, &loc, ctx, sink)?;
            }
        }
        Ok(())
    }

    /// The total is not known until the scan finishes, so "the number found" is reported as the
    /// denominator (the same form as `UnblockJob::walk`; `total_items=1` / `processed_items` is
    /// treated as the count).
    fn report_collecting(ctx: &JobContext, found: usize) {
        (ctx.progress)(ProgressInfo {
            total_items: 1,
            processed_items: found,
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: crate::fl!("export-list-progress-collecting", count = found),
            byte_scope: ByteProgressScope::Item,
        });
    }
}

impl FileJob for ExportListJob {
    fn op_type(&self) -> usize {
        file_op::EXPORT_LIST
    }

    /// It only scans and creates the output file and does not rewrite any existing item, so it
    /// should not block other file operations (the same reason as `DuplicateScanJob` /
    /// `FilteredDeleteScanJob`).
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    /// Writes one row at a time to a temporary file and then swaps it into `dest`. **On abort or
    /// failure, nothing is left at `dest`** — leaving midway through `?` makes the drop of
    /// `NamedTempFile` delete the temporary file. Showing the in-progress state of the writing
    /// would make a broken (or old) output be mistaken for the correct result.
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        use std::io::Write;

        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        // Always create the temporary file in the same folder as `dest` — on a different volume
        // `persist` (rename) cannot cross over. For a relative name with no parent, the current
        // folder is the place.
        let parent = self
            .dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        // This is a direct write, so it cannot be elevated. Access denied maps to a dedicated
        // message (#2343).
        let denied = |e: std::io::Error| {
            crate::infrastructure::local_filesystem::write_denied::admin_required_or(
                AppError::Io(e),
                &self.dest,
            )
        };
        // A failure to create the temporary file is wrapped by `tempfile` around the os error, so
        // it is mapped by kind (#2725).
        let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| {
            crate::infrastructure::local_filesystem::write_denied::temp_file_denied_or(
                e, &self.dest,
            )
        })?;
        let (rows, unreadable) = {
            let mut sink = ExportSink {
                out: std::io::BufWriter::new(tmp.as_file_mut()),
                options: &self.options,
                rows: 0,
                unreadable: 0,
            };
            sink.out
                .write_all(&crate::application::list_export::render_header(
                    &self.options,
                ))?;
            for target in &self.targets {
                self.append_target(target, ctx, &mut sink)?;
            }
            sink.out.flush()?;
            (sink.rows, sink.unreadable)
        };
        Self::report_collecting(ctx, rows);
        // Check before and after the sync too (on a slow NAS `sync_all` takes long). If it could be
        // stopped before the commit (`persist`), the temporary file is discarded and the
        // destination is not touched.
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        tmp.as_file().sync_all()?;
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        tmp.persist(&self.dest).map_err(|e| denied(e.error))?;

        *self.outcome.lock().unwrap_or_else(|e| e.into_inner()) =
            ExportOutcome { rows, unreadable };
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        use crate::application::operation_log::{OperationSubjects, SubjectItem};
        Some(OperationSubjects::new(
            [SubjectItem::named_by_path(&self.dest)],
            None,
        ))
    }
}

// ============================================================================
// Copying the folder structure (#1365)
// ============================================================================

/// One start passed to [`CopyDirTreeJob`].
pub struct DirTreeRoot {
    /// The name that becomes the head of the output relative path (with `emit_self`, it is also
    /// the row of this start itself). It is the display name of a list row or a tree node, and is
    /// not built by subtracting from `path`.
    pub name: String,
    /// The FS that enumerates what is below.
    pub fs: Arc<dyn FileSystem>,
    /// The path on the FS of the enumeration start (FS boundary form).
    pub path: PathBuf,
    /// Whether to emit the row of the start itself. A selected folder is emitted, while for "the
    /// whole subtree of the current folder" the current folder itself is not.
    pub emit_self: bool,
    /// Whether to descend into what is below. The start that is a reparse point emits only its row
    /// and does not descend (the same rule as for what is below).
    pub descend: bool,
}

/// The result of [`CopyDirTreeJob`]. The UI thread reads it out on completion and puts it on the
/// clipboard.
#[derive(Clone, Debug, Default)]
pub struct CopyDirTreeOutcome {
    /// The rows of relative paths (`\`-separated, depth-first, and under the same parent in
    /// lowercase name order).
    pub lines: Vec<String>,
    /// The number of branches that were skipped because their enumeration failed.
    pub unreadable: usize,
}

/// The job that collects only the folders below as rows of relative paths (putting them on the
/// clipboard is the UI side's job).
///
/// Read-only (`GenericNoRefresh` / Concurrent lane, for the same reason as `ExportListJob`). The
/// scan rules are the same as [`ExportListJob::walk_children`] — depth-first, lowercase name
/// order, exclusion of `..`, no descent into a reparse point (the row itself is emitted), the path
/// of a child on its FS uses the `item.path` the enumeration returned as is, and the failure to
/// enumerate a branch is counted in `unreadable` and the job continues. **The only difference is
/// that files are not emitted.**
///
/// The relative path is **built by joining the names traversed with `\`**. On ID-based FSs (Google
/// Drive / Box), `item.path` is not a sequence of names and cannot be built by subtracting paths.
/// The separator is `\` regardless of the FS (to match the spelling that the creation of new
/// folders at the paste destination reads as a hierarchy).
///
/// On abort or failure, nothing is written to `outcome` (a partial list is not put out as a
/// complete structure).
pub struct CopyDirTreeJob {
    pub roots: Vec<DirTreeRoot>,
    pub outcome: Arc<Mutex<CopyDirTreeOutcome>>,
}

impl CopyDirTreeJob {
    /// Adds the folders below `dir` to `lines` as relative paths from `prefix`. If `prefix` is
    /// empty, a row starts with the child's name.
    fn walk(
        fs: &dyn FileSystem,
        dir: &Path,
        prefix: &str,
        ctx: &JobContext,
        out: &mut CopyDirTreeOutcome,
    ) -> Result<(), AppError> {
        if ctx.cancellation_token.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        let mut listing = VecSink::default();
        match fs.list_directory(dir, &mut listing, Some(ctx.cancellation_token)) {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            Err(e) => {
                log::warn!(
                    "enumeration failed while copying the folder structure (skipping this branch): {dir:?}: {e}"
                );
                out.unreadable += 1;
                return Ok(());
            }
        }

        let mut children: Vec<FileItem> = listing
            .items
            .into_iter()
            .filter(|item| item.file_type != FileType::ParentDir && item.is_dir())
            .collect();
        children.sort_by_key(|item| item.name.to_lowercase());

        for item in children {
            let rel = if prefix.is_empty() {
                item.name.clone()
            } else {
                format!("{prefix}\\{}", item.name)
            };
            out.lines.push(rel.clone());
            if out.lines.len() % EXPORT_PROGRESS_EVERY == 1 {
                ExportListJob::report_collecting(ctx, out.lines.len());
            }
            if !item.is_reparse_point() {
                Self::walk(fs, &item.path, &rel, ctx, out)?;
            }
        }
        Ok(())
    }
}

impl FileJob for CopyDirTreeJob {
    fn op_type(&self) -> usize {
        file_op::COPY_DIR_TREE
    }

    /// It only reads and should not block other file operations (the same reason as
    /// `ExportListJob`).
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let mut out = CopyDirTreeOutcome::default();
        for root in &self.roots {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            let prefix = if root.emit_self {
                out.lines.push(root.name.clone());
                root.name.as_str()
            } else {
                ""
            };
            // If the chosen start itself is a junction / a symbolic link to a folder, emit only its
            // row and do not descend, the same as for children. The check in `walk` applies only to
            // enumerated children, and a tree node has no reparse attribute, so the start is
            // verified here by looking up the real item (the caller has already folded a list row
            // into `descend`, but looking it up again gives the same conclusion). "The whole
            // subtree of the current folder", which does not emit the start, is not checked because
            // the user is already inside it. If it cannot be looked up, it descends as before (a
            // failure to enumerate is counted by `walk`).
            let is_link = root.emit_self
                && root
                    .fs
                    .get_item(&root.path)
                    .is_ok_and(|item| item.is_reparse_point());
            if root.descend && !is_link {
                Self::walk(root.fs.as_ref(), &root.path, prefix, ctx, &mut out)?;
            }
        }
        *self.outcome.lock().unwrap_or_else(|e| e.into_inner()) = out;
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

// ============================================================================
// Content comparison (#1349)
// ============================================================================

use crate::application::folder_compare::{ContentComparePair, ContentCompareResult};

/// The job that receives pairs of files that have a counterpart of the same name and size in the
/// opposite pane too, and examines in the background whether their contents match (#1349).
///
/// Judging the third mark condition ("contents match") involves reading, so unlike the other two
/// conditions (`exists` / `same_name_size`, which `FolderIndex::diff_of` judges from the index
/// material alone), it is split out into a job. The judgment result is fed into
/// [`FolderIndex::record_content_equal`] and then goes through the normal marking route (the call
/// from the UI and the completion handling are the presentation layer's responsibility).
///
/// It only reads, so it uses the `Concurrent` lane (the same reason as `DuplicateScanJob` — it
/// should not block file operations). The comparison is the same staged SHA-256
/// ([`DUPLICATE_HASH`]) comparison as `DuplicateScanJob` (first [`PARTIAL_HASH_BYTES`] bytes →
/// the whole file if necessary), and is completed per pair (there is no grouping into size groups
/// as in `DuplicateScanJob` — the caller has already narrowed the pairs down to the same name and
/// size before passing them).
///
/// **A single failure does not discard the batch.** A pair that could not be read is counted in
/// `unreadable` and the job continues, and it aborts only on cancellation (on abort nothing is
/// written to `collected` — a partial result is not allowed to be used for marking).
pub struct ContentCompareJob {
    pub pairs: Vec<ContentComparePair>,
    /// The source FS of the own pane.
    pub own_fs: Arc<dyn FileSystem>,
    /// The source FS of the opposite pane (it may differ from the own pane's; local × cloud, etc.).
    pub other_fs: Arc<dyn FileSystem>,
    /// Where results are collected. The UI thread reads it out on completion.
    pub collected: Arc<Mutex<ContentCompareResult>>,
}

/// The progress bookkeeping (dedicated to [`ContentCompareJob`]). The same idea as
/// `DuplicateProgress` — for each pair it books "the sum of the sizes of both sides (=
/// `size * 2`)" only once in its lifetime. Even if the portion read in the head stage is read again
/// in the whole-file stage, the bookkeeping happens only once, so the ratio reaches the total while
/// remaining monotonically increasing.
///
/// A pair that could not be read may leave the bookkeeping short of the total, so at the end of the
/// job it is forcibly aligned to the total and reported once ([`ContentCompareJob::execute`]).
struct ContentCompareProgress<'a, 'b> {
    ctx: &'a JobContext<'b>,
    total_items: usize,
    total_bytes: u64,
    /// The number of bytes booked.
    done: AtomicU64,
    /// The number of pairs whose fate is settled.
    settled: AtomicUsize,
}

impl ContentCompareProgress<'_, '_> {
    /// Reports the current booked amount plus "the progress of the pair being read".
    fn report(&self, in_flight: u64, name: &str) {
        (self.ctx.progress)(ProgressInfo {
            total_items: self.total_items,
            processed_items: self.settled.load(Ordering::Relaxed),
            total_bytes: self.total_bytes,
            processed_bytes: (self.done.load(Ordering::Relaxed) + in_flight).min(self.total_bytes),
            current_item_name: name.to_string(),
            byte_scope: ByteProgressScope::Job,
        });
    }

    fn credit(&self, bytes: u64) {
        self.done.fetch_add(bytes, Ordering::Relaxed);
    }

    /// Counts one pair as "finished being examined" and reports on the spot.
    fn note_item(&self, name: &str) {
        self.settled.fetch_add(1, Ordering::Relaxed);
        self.report(0, name);
    }
}

impl ContentCompareJob {
    /// Hashes one file (only the head if there is a `limit`). The same form as
    /// `DuplicateScanJob::hash_file`, but the source FS can differ between the own pane and the
    /// opposite pane, so `fs` is taken as an argument.
    fn hash_one(
        fs: &Arc<dyn FileSystem>,
        path: &Path,
        limit: Option<u64>,
        ctx: &JobContext,
        progress: &dyn Fn(u64),
    ) -> Result<HashOutcome, AppError> {
        let mut reader = match limit {
            Some(l) => fs.open_read_bounded(path, l, Some(ctx.cancellation_token))?,
            None => fs.open_read(path)?,
        };
        hash_stream(
            reader.as_mut(),
            &[DUPLICATE_HASH],
            limit,
            Some(ctx.cancellation_token),
            progress,
        )
    }

    /// Settles one pair in the second stage (whole-file hash). The head portion has already been
    /// booked by the caller, so here only the remainder (`size - head`) is booked, for both sides.
    fn compare_whole(
        &self,
        pair: &ContentComparePair,
        ctx: &JobContext,
        p: &ContentCompareProgress,
        result: &mut ContentCompareResult,
    ) -> Result<(), AppError> {
        let head = pair.size.min(PARTIAL_HASH_BYTES);

        let own_outcome = Self::hash_one(&self.own_fs, &pair.own_path, None, ctx, &|n| {
            p.report(n.saturating_sub(head), &pair.name)
        });
        let own_outcome = match own_outcome {
            Ok(o) => o,
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            // If the own side cannot be read, the conclusion is settled as "cannot be compared".
            // Reading the whole counterpart is a waste, and on the cloud it would mean transferring
            // all of it. The booking is completed up to the counterpart's remainder.
            Err(e) => {
                log::warn!(
                    "whole-file hash failed in the content comparison: {}: {e}",
                    pair.own_path.display()
                );
                result.unreadable.push(pair.own_path.clone());
                p.credit(pair.size.saturating_sub(head).saturating_mul(2));
                return Ok(());
            }
        };
        p.credit(pair.size.saturating_sub(head));

        let other_outcome = Self::hash_one(&self.other_fs, &pair.other_path, None, ctx, &|n| {
            p.report(n.saturating_sub(head), &pair.name)
        });
        if let Err(AppError::OperationCancelled) = other_outcome {
            return Err(AppError::OperationCancelled);
        }
        p.credit(pair.size.saturating_sub(head));

        match other_outcome {
            Ok(t) => {
                if own_outcome.get(DUPLICATE_HASH) == t.get(DUPLICATE_HASH) {
                    result.equal.push(pair.own_path.clone());
                }
            }
            Err(e) => {
                log::warn!(
                    "whole-file hash failed in the content comparison: {}: {e}",
                    pair.other_path.display()
                );
                result.unreadable.push(pair.own_path.clone());
            }
        }
        Ok(())
    }

    /// Judges one pair by staged comparison. `Err(OperationCancelled)` is returned to the caller as
    /// is (nothing is piled up here, so that a partial result is not written to `collected`).
    fn compare_pair(
        &self,
        pair: &ContentComparePair,
        ctx: &JobContext,
        p: &ContentCompareProgress,
        result: &mut ContentCompareResult,
    ) -> Result<(), AppError> {
        let head = pair.size.min(PARTIAL_HASH_BYTES);
        p.report(0, &pair.name);

        let own_head = Self::hash_one(
            &self.own_fs,
            &pair.own_path,
            Some(PARTIAL_HASH_BYTES),
            ctx,
            &|n| p.report(n.min(head), &pair.name),
        );
        let own_outcome = match own_head {
            Ok(o) => {
                p.credit(head);
                Some(o)
            }
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            // A format whose "head alone cannot be read" (RAR; #1094) is not a read failure. Give up
            // on the head comparison and compare by the whole file (the `None` branch below). The
            // head portion is what the whole-file hash after this will certainly read, so it is
            // booked here (the same as `DuplicateScanJob::hash_heads`).
            Err(AppError::ArchiveEntryTooLarge(_)) => {
                p.credit(head);
                None
            }
            Err(e) => {
                log::warn!(
                    "head hash failed in the content comparison: {}: {e}",
                    pair.own_path.display()
                );
                result.unreadable.push(pair.own_path.clone());
                p.note_item(&pair.name);
                return Ok(());
            }
        };

        let other_head = Self::hash_one(
            &self.other_fs,
            &pair.other_path,
            Some(PARTIAL_HASH_BYTES),
            ctx,
            &|n| p.report(n.min(head), &pair.name),
        );
        let other_outcome = match other_head {
            Ok(o) => {
                p.credit(head);
                Some(o)
            }
            Err(AppError::OperationCancelled) => return Err(AppError::OperationCancelled),
            Err(AppError::ArchiveEntryTooLarge(_)) => {
                p.credit(head);
                None
            }
            Err(e) => {
                log::warn!(
                    "head hash failed in the content comparison: {}: {e}",
                    pair.other_path.display()
                );
                result.unreadable.push(pair.own_path.clone());
                p.note_item(&pair.name);
                return Ok(());
            }
        };

        match (own_outcome, other_outcome) {
            (Some(own), Some(other)) if own.get(DUPLICATE_HASH) != other.get(DUPLICATE_HASH) => {
                // They already differ at the head. There is no need to read the whole file; they do
                // not match. The remainder that did not need to be read is also booked here — if it
                // were left unbooked, the bar would not advance while pairs settled at the head
                // continue, and it would jump all at once at the final balancing.
                p.credit(pair.size.saturating_sub(head).saturating_mul(2));
            }
            (Some(own), Some(other)) if !own.truncated && !other.truncated => {
                // Both sides were read to the end without truncation = the head hash is already the
                // whole-file hash.
                result.equal.push(pair.own_path.clone());
            }
            _ => {
                // Only the heads are the same (with truncation), or one of them is a target whose
                // "head alone cannot be read". Read the whole file to confirm.
                self.compare_whole(pair, ctx, p, result)?;
            }
        }
        p.note_item(&pair.name);
        Ok(())
    }
}

impl FileJob for ContentCompareJob {
    fn op_type(&self) -> usize {
        file_op::COMPARE_CONTENT
    }

    /// It only reads and should not block other file operations (the same reason as
    /// `DuplicateScanJob`).
    fn lane(&self) -> JobLane {
        JobLane::Concurrent
    }

    fn execute(&self, ctx: &JobContext) -> Result<(), AppError> {
        let p = ContentCompareProgress {
            ctx,
            total_items: self.pairs.len(),
            total_bytes: self
                .pairs
                .iter()
                .map(|pair| pair.size.saturating_mul(2))
                .sum(),
            done: AtomicU64::new(0),
            settled: AtomicUsize::new(0),
        };

        let mut result = ContentCompareResult::default();
        for pair in &self.pairs {
            if ctx.cancellation_token.load(Ordering::Relaxed) {
                return Err(AppError::OperationCancelled);
            }
            self.compare_pair(pair, ctx, &p, &mut result)?;
        }

        // A pair that could not be read may leave the individual bookkeeping short of the total, so
        // at the end of completion it is aligned to the total and reported again (the same reason
        // as `DuplicateProgress::sync_to`).
        p.done.store(p.total_bytes, Ordering::Relaxed);
        p.settled.store(p.total_items, Ordering::Relaxed);
        p.report(0, "");

        *self.collected.lock().unwrap_or_else(|e| e.into_inner()) = result;
        Ok(())
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

#[cfg(test)]
mod rename_job_tests {
    use super::*;
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    /// #2353: Renaming to an existing `b.txt` makes the shell add `b (2).txt` to avoid the
    /// collision. `RenameJob` puts that real destination into `transfer_undo`, and Undo with it
    /// restores one's own file to `a.txt`. Restoring with the planned `b.txt` would turn the
    /// colliding other file (OTHER) into `a.txt`.
    #[test]
    fn rename_job_undo_restores_own_file_not_the_colliding_one() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let a = tmp.path().join("a.txt");
        let b = tmp.path().join("b.txt");
        std::fs::write(&a, b"MINE").unwrap();
        std::fs::write(&b, b"OTHER").unwrap();
        let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());

        let token = AtomicBool::new(false);
        let progress = |_: ProgressInfo| {};
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: super::super::JobId::from_raw(0),
            progress: &progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        RenameJob {
            target: a.clone(),
            new_name: "b.txt".to_string(),
            probe_sources: Vec::new(),
            intent: crate::domain::file_system::RenameIntent::NewName,
            fs: fs.clone(),
            hwnd: None,
        }
        .execute(&ctx)
        .expect("rename");

        let info = ctx
            .transfer_undo
            .borrow_mut()
            .take()
            .expect("the real destination is carried");
        assert!(info.clean);
        let (old, actual) = info.items[0].clone();
        assert_eq!(old, a);
        assert_ne!(actual, b, "the planned name is the other person's file");
        assert_eq!(std::fs::read(&actual).unwrap(), b"MINE");
        assert_eq!(std::fs::read(&b).unwrap(), b"OTHER");

        // The equivalent of Undo at the real destination (restore `new_path` to the old name).
        fs.as_writable()
            .unwrap()
            .rename(&actual, "a.txt", None)
            .expect("undo");
        assert_eq!(std::fs::read(&a).unwrap(), b"MINE");
        assert_eq!(std::fs::read(&b).unwrap(), b"OTHER");
    }

    /// #2353: On an FS that does not report the real destination (the default sequential
    /// implementation), `transfer_undo` is not carried. If the planned path were built and carried
    /// here, then on an ID-based FS it would overwrite the way the submitting side builds it
    /// (`submit_single_rename`), and the Undo record would get a different `new_path`.
    #[test]
    fn rename_job_carries_nothing_when_the_fs_does_not_report_the_destination() {
        let fs: Arc<dyn FileSystem> = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]));
        let token = AtomicBool::new(false);
        let progress = |_: ProgressInfo| {};
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: super::super::JobId::from_raw(0),
            progress: &progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        RenameJob {
            target: PathBuf::from("C:\\d\\a.txt"),
            new_name: "b.txt".to_string(),
            probe_sources: Vec::new(),
            intent: crate::domain::file_system::RenameIntent::NewName,
            fs,
            hwnd: None,
        }
        .execute(&ctx)
        .expect("rename");
        assert!(ctx.transfer_undo.borrow().is_none());
    }
}

#[cfg(test)]
mod transfer_undo_accumulator_tests {
    use super::*;
    use crate::tests::mocks::MockFileSystem;

    /// #2521: `add_native` piles into `overwritten` only the sources of the items that overwrote
    /// (landed on an existing item). If the judgment is dropped or inverted, the basis for not
    /// moving the user's existing items to the Undo side breaks.
    #[test]
    fn add_native_records_overwritten_sources() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let dests = vec![
            TransferDest {
                src: PathBuf::from("C:\\src\\over.txt"),
                dest: PathBuf::from("C:\\dest\\over.txt"),
                overwrote: true,
            },
            TransferDest {
                src: PathBuf::from("C:\\src\\fresh.txt"),
                dest: PathBuf::from("C:\\dest\\fresh.txt"),
                overwrote: false,
            },
        ];
        let paths = vec![
            PathBuf::from("C:\\src\\over.txt"),
            PathBuf::from("C:\\src\\fresh.txt"),
        ];
        let mut acc = TransferUndoAccumulator::new();
        acc.add_native(&src_fs, (&src_fs, Path::new("C:\\dest")), &paths, dests);
        assert_eq!(acc.overwritten, vec![PathBuf::from("C:\\src\\over.txt")]);
        assert!(acc.overwrote);
        assert_eq!(acc.items.len(), 2);
    }

    /// #3403: only the rows of items that did not arrive are noted, each with its own file system.
    /// If a `Verify*` / `NotVerified` row went in, the tags of items that did arrive would be left
    /// behind; if one of the five dropped out, the tags of a skipped child of a merged folder would
    /// move along.
    #[test]
    fn note_unarrived_takes_only_rows_that_did_not_arrive() {
        use crate::domain::file_system::{FailureDetail, UnfinishedItem, UnfinishedKind as K};
        let fs_a: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\a"]));
        let fs_b: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["D:\\b"]));
        let kinds = [
            ("skipped", K::Skipped),
            ("same", K::SameNameInTransfer),
            (
                "failed",
                K::Failed {
                    detail: FailureDetail::Raw("x".into()),
                },
            ),
            ("notattempted", K::NotAttempted),
            ("unknown", K::Unknown),
            ("mismatch", K::VerifyMismatch),
            (
                "unreadable",
                K::VerifyUnreadable {
                    detail: FailureDetail::Raw("x".into()),
                },
            ),
            ("notverified", K::NotVerified),
        ];
        let mut rows = super::super::UnfinishedRows::new();
        for (i, (name, kind)) in kinds.into_iter().enumerate() {
            let src = PathBuf::from(format!("C:\\a\\{name}"));
            let fs = if i % 2 == 0 { &fs_a } else { &fs_b };
            rows.push(
                fs,
                UnfinishedItem {
                    src: src.clone(),
                    name: name.to_string(),
                    top_src: src,
                    rel_dir: Vec::new(),
                    landed_name: None,
                    kind,
                },
            );
        }
        let mut acc = TransferUndoAccumulator::new();
        acc.note_unarrived(&rows);
        let got: Vec<PathBuf> = acc.unarrived.iter().map(|u| u.path.clone()).collect();
        let want: Vec<PathBuf> = ["skipped", "same", "failed", "notattempted", "unknown"]
            .iter()
            .map(|n| PathBuf::from(format!("C:\\a\\{n}")))
            .collect();
        assert_eq!(got, want);
        for (i, fs) in acc.unarrived.iter().map(|u| &u.fs).enumerate() {
            let expected = if i % 2 == 0 { &fs_a } else { &fs_b };
            assert!(crate::domain::file_system::is_same_filesystem(
                fs.0.as_ref(),
                expected.as_ref()
            ));
        }
    }

    fn dest(src: &str, dest: &str) -> TransferDest {
        TransferDest {
            src: PathBuf::from(src),
            dest: PathBuf::from(dest),
            overwrote: false,
        }
    }

    /// #2528: If unattended mode descends into a colliding folder and there is exactly one child,
    /// the counts match, but the left side of the result is not the submitted source itself (it is
    /// the descended child). It is a merge into an existing folder, so it is non-clean and treated
    /// as an overwrite. Judged by count alone, it would pass as clean, and Redo would drop the
    /// child directly under the destination (for a move, Undo would put it back directly under the
    /// source).
    #[test]
    fn add_native_marks_a_descended_single_child_as_merge() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let paths = vec![PathBuf::from("C:\\src\\d")];
        let mut acc = TransferUndoAccumulator::new();
        acc.add_native(
            &src_fs,
            (&src_fs, Path::new("C:\\dest")),
            &paths,
            vec![dest("C:\\src\\d\\x.txt", "C:\\dest\\d\\x.txt")],
        );
        assert!(
            !acc.clean,
            "one descended child is not clean even if the counts match"
        );
        assert!(
            acc.overwrote,
            "a merge into an existing folder suppresses the partial record, the same as an overwrite"
        );
        assert!(
            acc.overwritten.is_empty(),
            "it is not piled into the per-item landings (the expansion of Redo into children excludes the children)"
        );
        assert_eq!(acc.items.len(), 1);
    }

    /// #3401: the names come from the disk, whatever the spelling of the path, and only those below the
    /// destination. Fails when: the names are taken from the path, or a folder that cannot be looked up
    /// is left out.
    #[test]
    fn real_names_below_reads_the_names_from_the_disk() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("DIR\\Sub")).unwrap();
        let fs = crate::infrastructure::local_filesystem::LocalFileSystem::new();
        let names = |dir: &str| {
            real_names_below(
                &fs,
                tmp.path(),
                &tmp.path().join(dir),
                &mut Default::default(),
            )
        };
        assert_eq!(names("dir\\SUB"), ["DIR", "Sub"]);
        assert_eq!(names("dir\\gone"), ["DIR", "gone"]);
        assert!(names("").is_empty());
    }

    /// #3429: what landed on an existing item is noted with the name on the disk, for the item itself
    /// and for the folders and files below it. Fails when: the spelling that the shell reported is kept.
    #[test]
    fn landings_on_existing_items_get_the_names_on_the_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let at = |rel: &str| tmp.path().join(rel);
        std::fs::create_dir_all(at("d\\BOX\\SUB")).unwrap();
        std::fs::write(at("d\\BOX\\SUB\\A.TXT"), "x").unwrap();
        let fs: Arc<dyn FileSystem> =
            Arc::new(crate::infrastructure::local_filesystem::LocalFileSystem::new());
        let mut acc = TransferUndoAccumulator::new();
        acc.add_native(
            &fs,
            (&fs, &at("d")),
            &[at("s\\box")],
            vec![TransferDest {
                overwrote: true,
                ..dest(
                    at("s\\box").to_str().unwrap(),
                    at("d\\box").to_str().unwrap(),
                )
            }],
        );
        let merged = crate::domain::file_system::MergedArrivals {
            src: at("s\\box"),
            whole: false,
            below: vec![crate::domain::file_system::ArrivedBelow {
                src: at("s\\box\\sub\\a.txt"),
                dest: at("d\\box\\sub\\a.txt"),
                whole: false,
            }],
        };
        acc.add_merged_arrivals(&fs, &fs, vec![merged], false);
        assert_eq!(acc.items, [(at("s\\box"), at("d\\BOX"))]);
        let child = &acc.merged_arrivals[0].descendants[0];
        assert_eq!(child.dest, at("d\\BOX\\SUB\\A.TXT"));
        assert_eq!(child.rel_dir, ["BOX", "SUB"]);

        let outcomes = [ItemOutcome {
            src: PathBuf::from("/home/box"),
            kind: ItemOutcomeKind::Landed { dest: at("d\\box") },
            descendants: vec![super::super::DescendantLanding {
                whole: false,
                src: PathBuf::from("/home/box/a.txt"),
                dest: at("d\\box\\sub\\a.txt"),
                rel_dir: vec!["box".to_string(), "sub".to_string()],
            }],
        }];
        let mut acc = TransferUndoAccumulator::new();
        acc.add_streaming_as(&fs, true, &outcomes);
        acc.name_streamed_landings(&fs, &outcomes);
        assert_eq!(acc.items[0].1, at("d\\BOX"));
        assert_eq!(
            acc.merged_arrivals[0].descendants[0].dest,
            at("d\\BOX\\SUB\\A.TXT")
        );

        // #3444: the same for a folder that arrived only in part.
        let mut outcomes = outcomes;
        outcomes[0].kind = ItemOutcomeKind::CopiedPartial {
            dest: at("d\\box"),
            merged: true,
            paired: true,
        };
        let mut acc = TransferUndoAccumulator::new();
        acc.add_streaming_as(&fs, true, &outcomes);
        acc.name_partial_landings(fs.as_ref());
        let partial = &acc.partly_arrived[0];
        assert_eq!(partial.dest, at("d\\BOX"));
        assert_eq!(partial.descendants[0].dest, at("d\\BOX\\SUB\\A.TXT"));
    }

    /// #3451: the list of a complete item goes to `renamed_below` between path-based ends, where it
    /// holds only the children that landed under another name, and to `descendant_items` when the
    /// destination is ID-based, where it holds every pair. Fails when: the two are not told apart, or
    /// both are filled.
    #[test]
    fn add_streaming_keeps_renamed_pairs_apart_from_full_pairs() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let path_based: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let id_based: Arc<dyn FileSystem> =
            Arc::new(MockFileSystem::new(vec![]).with_flat_id_children("C:\\d", vec![]));
        let outcomes = [ItemOutcome {
            src: PathBuf::from("C:\\src\\F"),
            kind: ItemOutcomeKind::Copied {
                dest: PathBuf::from("C:\\d\\F"),
            },
            descendants: vec![super::super::DescendantLanding {
                whole: false,
                src: PathBuf::from("C:\\src\\F\\A.txt"),
                dest: PathBuf::from("C:\\d\\F\\A (2).txt"),
                rel_dir: vec!["F".to_string()],
            }],
        }];
        let key = PathBuf::from("C:\\src\\F");

        let mut acc = TransferUndoAccumulator::new();
        acc.add_streaming(&src_fs, &path_based, &outcomes);
        assert!(acc.descendant_items.is_empty());
        assert_eq!(acc.renamed_below[&key], outcomes[0].descendants);

        let mut acc = TransferUndoAccumulator::new();
        acc.add_streaming(&src_fs, &id_based, &outcomes);
        assert!(acc.renamed_below.is_empty());
        assert_eq!(acc.descendant_items[&key], outcomes[0].descendants);
    }

    /// #3401: the folders that held the descendants are noted when they tell names apart by case,
    /// at any depth, and the others are not. Fails when: only the folder directly above a child is
    /// asked, or every folder is noted.
    #[test]
    fn add_streaming_notes_the_folders_that_tell_names_apart() {
        use crate::domain::file_system::NameEquivalence;
        let fs = MockFileSystem::new(vec![]);
        for dir in ["C:\\src\\d", "C:\\elsewhere"] {
            fs.name_equivalence_in
                .lock()
                .unwrap()
                .insert(PathBuf::from(dir), NameEquivalence::Exact);
        }
        let src_fs: Arc<dyn FileSystem> = Arc::new(fs);
        let child = |src: &str| super::super::DescendantLanding {
            whole: false,
            src: PathBuf::from(src),
            dest: PathBuf::from("new"),
            rel_dir: vec!["d".to_string()],
        };
        let mut acc = TransferUndoAccumulator::new();
        acc.add_streaming_as(
            &src_fs,
            true,
            &[ItemOutcome {
                src: PathBuf::from("C:\\src\\d"),
                kind: ItemOutcomeKind::Copied {
                    dest: PathBuf::from("new_top"),
                },
                descendants: vec![child("C:\\src\\d\\sub\\x.txt")],
            }],
        );
        assert_eq!(
            acc.exact_sent_dirs,
            std::collections::HashSet::from([PathBuf::from("C:\\src\\d")])
        );

        // #3444: the same for a folder that arrived only in part.
        let mut acc = TransferUndoAccumulator::new();
        acc.add_streaming_as(
            &src_fs,
            true,
            &[ItemOutcome {
                src: PathBuf::from("C:\\src\\d"),
                kind: ItemOutcomeKind::CopiedPartial {
                    dest: PathBuf::from("new_top"),
                    merged: true,
                    paired: true,
                },
                descendants: vec![child("C:\\src\\d\\sub\\x.txt")],
            }],
        );
        assert_eq!(
            acc.exact_sent_dirs,
            std::collections::HashSet::from([PathBuf::from("C:\\src\\d")])
        );
    }

    /// #3429: what the shell copied into an existing folder is noted with the names of the folders at
    /// the destination, and with the source folders that tell names apart by case. Fails when: the
    /// names of the source are noted, or the folders are not asked.
    #[test]
    fn add_merged_arrivals_notes_the_places_at_the_destination() {
        use crate::domain::file_system::NameEquivalence;
        let fs = MockFileSystem::new(vec!["C:\\src"]);
        fs.name_equivalence_in
            .lock()
            .unwrap()
            .insert(PathBuf::from("C:\\src\\d\\sub"), NameEquivalence::Exact);
        let src_fs: Arc<dyn FileSystem> = Arc::new(fs);
        let pair = |src: &str, dest: &str| crate::domain::file_system::ArrivedBelow {
            src: PathBuf::from(src),
            dest: PathBuf::from(dest),
            whole: false,
        };
        let mut acc = TransferUndoAccumulator::new();
        acc.add_merged_arrivals(
            &src_fs,
            &src_fs,
            vec![crate::domain::file_system::MergedArrivals {
                src: PathBuf::from("C:\\src\\d"),
                whole: false,
                below: vec![
                    pair("C:\\src\\d\\a.txt", "C:\\dst\\D\\a.txt"),
                    pair("C:\\src\\d\\sub\\x.txt", "C:\\dst\\D\\SUB\\x.txt"),
                ],
            }],
            false,
        );
        let places: Vec<Vec<String>> = acc.merged_arrivals[0]
            .descendants
            .iter()
            .map(|child| child.rel_dir.clone())
            .collect();
        assert_eq!(places, [vec!["D"], vec!["D", "SUB"]]);
        assert_eq!(
            acc.exact_sent_dirs,
            std::collections::HashSet::from([PathBuf::from("C:\\src\\d\\sub")])
        );
    }

    /// #2528: The form where the reduction from [Skip] and the increase from descending cancel out
    /// so that the counts match is also non-clean.
    #[test]
    fn add_native_marks_merge_when_skip_evens_the_count() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let paths = vec![PathBuf::from("C:\\src\\d"), PathBuf::from("C:\\src\\f.txt")];
        let mut acc = TransferUndoAccumulator::new();
        acc.add_native(
            &src_fs,
            (&src_fs, Path::new("C:\\dest")),
            &paths,
            vec![
                dest("C:\\src\\d\\x.txt", "C:\\dest\\d\\x.txt"),
                dest("C:\\src\\f.txt", "C:\\dest\\f.txt"),
            ],
        );
        assert!(!acc.clean);
        assert!(acc.overwrote);
    }

    /// #2528: A landing under a different name for a top-level item itself (keep both) stays clean
    /// because the source itself is in the results. If the judgment is tightened too much, even
    /// copies that can be undone drop out of the Undo targets.
    #[test]
    fn add_native_keeps_a_renamed_top_level_landing_clean() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let paths = vec![PathBuf::from("C:\\src\\f.txt")];
        let mut acc = TransferUndoAccumulator::new();
        acc.add_native(
            &src_fs,
            (&src_fs, Path::new("C:\\dest")),
            &paths,
            vec![dest("C:\\src\\f.txt", "C:\\dest\\f - コピー.txt")],
        );
        assert!(acc.clean);
        assert!(!acc.overwrote);
    }

    fn outcome(src: &str, kind: ItemOutcomeKind) -> ItemOutcome {
        ItemOutcome {
            src: PathBuf::from(src),
            kind,
            descendants: Vec::new(),
        }
    }

    /// #2532: An item that landed on an existing item on the streaming route (`Landed`) is put in
    /// the results and also piled into the per-item `overwritten`, and treated as irreversible and
    /// as an overwrite. An item that was carried normally does not go into `overwritten`.
    /// Conditions that fail it: folding `Landed` into the same as `Copied` (the split of a move's
    /// Undo / Redo would move the merged item to the other side as "done", and the next undo would
    /// carry the user's existing folder along with its contents) / dropping it from the results
    /// (`split_move` would read it as "remaining", and the record left behind on the original stack
    /// would redo the same merge on the next operation).
    #[test]
    fn add_streaming_records_landed_items_as_overwritten() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let outcomes = vec![
            outcome(
                "C:\\src\\a",
                ItemOutcomeKind::Landed {
                    dest: PathBuf::from("/D/a"),
                },
            ),
            outcome(
                "C:\\src\\b",
                ItemOutcomeKind::Copied {
                    dest: PathBuf::from("/D/b"),
                },
            ),
        ];
        let mut acc = TransferUndoAccumulator::new();
        acc.add_streaming_as(&src_fs, true, &outcomes);
        assert_eq!(acc.overwritten, vec![PathBuf::from("C:\\src\\a")]);
        assert!(
            !acc.clean,
            "a landing on an existing item is not a transfer that can be undone"
        );
        assert!(
            acc.overwrote,
            "it also suppresses the partial record (#544)"
        );
        assert_eq!(
            acc.items,
            vec![
                (PathBuf::from("C:\\src\\a"), PathBuf::from("/D/a")),
                (PathBuf::from("C:\\src\\b"), PathBuf::from("/D/b")),
            ],
            "a landed item is also in the results (so that the split of Undo / Redo does not read it as \"remaining\")"
        );
    }

    /// #2633: When an item that failed midway left something at the destination
    /// (`Failed { wrote: true }`), it is not put in the record that can be undone (`items`); only
    /// the real-change flag `changed_any` is set. If nothing was written, it is not set.
    /// Conditions that fail it: ignoring `Failed` (Redo is not discarded, and a stale Redo survives
    /// even though something was left behind) / putting it in `items` (a copy has no landing for
    /// what was left, and for a move the source remains so restoring would collide) / setting it
    /// always without looking at `wrote` (Redo is discarded even for a failure that wrote nothing).
    #[test]
    fn add_streaming_failed_with_writes_marks_changed_any() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let mut acc = TransferUndoAccumulator::new();
        acc.add_streaming_as(
            &src_fs,
            true,
            &[outcome(
                "C:\\src\\a",
                ItemOutcomeKind::Failed {
                    wrote: true,
                    arrived: None,
                },
            )],
        );
        assert!(
            acc.changed_any,
            "what was left behind is not counted as a real change"
        );
        assert!(
            acc.items.is_empty(),
            "a failed item is not put in the record that can be undone"
        );
        assert!(
            !acc.clean,
            "a transfer that failed midway is not a complete copy"
        );

        let mut acc = TransferUndoAccumulator::new();
        acc.add_streaming_as(
            &src_fs,
            true,
            &[outcome("C:\\src\\a", ItemOutcomeKind::NOTHING_ARRIVED)],
        );
        assert!(
            !acc.changed_any,
            "a failure that wrote nothing is counted as a real change"
        );
        assert!(acc.items.is_empty());
    }

    /// #2532: The results of streaming without a landing are clean as before, and `overwritten` is
    /// empty. Condition that fails it: tightening the landing judgment too much, so that even a
    /// cross-FS move that can be undone drops out of the Undo targets.
    #[test]
    fn add_streaming_without_landing_stays_clean() {
        let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\src"]));
        let mut acc = TransferUndoAccumulator::new();
        acc.add_streaming_as(
            &src_fs,
            true,
            &[outcome(
                "C:\\src\\b",
                ItemOutcomeKind::Copied {
                    dest: PathBuf::from("/D/b"),
                },
            )],
        );
        assert!(acc.clean);
        assert!(!acc.overwrote);
        assert!(acc.overwritten.is_empty());
    }

    /// #2532: An item that landed on an existing item also had everything below it carried over, so
    /// Move deletes the source. It also does not fall under the treatment where the source remains
    /// (`sources_kept_by_conversion`). Condition that fails it: tipping `Landed` toward "not
    /// deleting" (the source remains even though it was moved, and `move_source_retained` also
    /// makes the record impossible to take).
    #[test]
    fn landed_sources_are_deleted_by_move_and_not_retained() {
        let outcomes = vec![outcome(
            "C:\\src\\a",
            ItemOutcomeKind::Landed {
                dest: PathBuf::from("/D/a"),
            },
        )];
        assert!(sources_kept_by_conversion(&outcomes).is_empty());
        assert_eq!(
            sources_safe_to_delete(outcomes),
            vec![PathBuf::from("C:\\src\\a")]
        );
    }
}

/// #2528: Run the descent of unattended mode through a job on a real FS. Even if the descended
/// folder has only one child, the record must not become a transfer that can be undone (clean).
#[cfg(test)]
mod unattended_descend_undo_tests {
    use super::*;
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    /// The destination has a same-named folder `d` (containing `keep.txt`), and the source `d` has
    /// only one child, `x.txt`.
    fn layout(tmp: &tempfile::TempDir) -> (PathBuf, PathBuf) {
        let src = tmp.path().join("src");
        let dest = tmp.path().join("dest");
        std::fs::create_dir_all(src.join("d")).unwrap();
        std::fs::create_dir_all(dest.join("d")).unwrap();
        std::fs::write(src.join("d").join("x.txt"), b"X").unwrap();
        std::fs::write(dest.join("d").join("keep.txt"), b"KEEP").unwrap();
        (src, dest)
    }

    fn source(path: PathBuf, fs: &Arc<dyn FileSystem>) -> TransferSource {
        TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            name: "d".into(),
            path,
            fs: fs.clone(),
            rel_dir: Vec::new(),
        }
    }

    fn run(job: &dyn FileJob) -> TransferUndoInfo {
        let token = AtomicBool::new(false);
        let progress = |_: ProgressInfo| {};
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: super::super::JobId::from_raw(0),
            progress: &progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        job.execute(&ctx).expect("transfer");
        ctx.transfer_undo
            .borrow_mut()
            .take()
            .expect("the results are carried")
    }

    #[test]
    fn copy_job_unattended_descend_into_single_child_is_not_undoable() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let (src, dest) = layout(&tmp);
        let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        let info = run(&CopyJob {
            probe_sources: Vec::new(),
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: Some(UnattendedPolicy::Skip),
            timestamp_tolerance: Default::default(),
            items: vec![source(src.join("d"), &fs)],
            dest: dest.clone(),
            dest_fs: fs.clone(),
            hwnd: None,
            verify: false,
        });
        assert!(
            dest.join("d").join("x.txt").exists(),
            "precondition: it descended and carried the child"
        );
        assert_eq!(
            info.items.len(),
            1,
            "precondition: the results are the 1 descended child (the counts match)"
        );
        assert!(
            !info.clean,
            "a merge into an existing folder is not a transfer that can be undone"
        );
        assert!(info.overwrote);
    }

    #[test]
    fn move_job_unattended_descend_into_single_child_is_not_undoable() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let (src, dest) = layout(&tmp);
        let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        let info = run(&MoveJob {
            probe_sources: Vec::new(),
            verify: false,
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: Some(UnattendedPolicy::KeepBoth),
            timestamp_tolerance: Default::default(),
            items: vec![source(src.join("d"), &fs)],
            dest: dest.clone(),
            dest_fs: fs.clone(),
            hwnd: None,
        });
        assert!(
            dest.join("d").join("x.txt").exists(),
            "precondition: it descended and carried the child"
        );
        assert_eq!(
            info.items.len(),
            1,
            "precondition: the results are the 1 descended child (the counts match)"
        );
        assert!(
            !info.clean,
            "a merge into an existing folder is not a transfer that can be undone"
        );
        assert!(info.overwrote);
    }
}

/// #2532: Run a cross-FS (streaming route) move through a job on a real FS. A top-level item that
/// landed on an existing item at the destination must be put in `overwritten`, and the record must
/// not become a transfer that can be undone (clean).
///
/// The source and the destination are made `LocalFileSystem`s of **different instances** to force
/// the streaming route (`use_native_transfer` looks at instance identity). No real cloud is needed,
/// and the actual behavior in which `create_dir` fails because the folder already exists and
/// continues to the synthesized path (`AlreadyExists`) can be exercised as is. The deletion of the
/// source goes to the Recycle Bin, so the temporary directory is
/// [`crate::tests::recycle_bin::temp_dir`], which sweeps up afterwards.
#[cfg(test)]
mod streaming_landing_undo_tests {
    use super::*;
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    fn source(path: PathBuf, fs: &Arc<dyn FileSystem>) -> TransferSource {
        let name = path
            .file_name()
            .expect("it has a name")
            .to_string_lossy()
            .into_owned();
        TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            name,
            path,
            fs: fs.clone(),
            rel_dir: Vec::new(),
        }
    }

    /// Moves `src_path` to `dest` through the streaming route and returns the results at
    /// completion. The conflict confirmation is answered by `NoopJobUiDelegate` (always
    /// [Overwrite]).
    fn run_move(src_path: PathBuf, dest: PathBuf) -> TransferUndoInfo {
        let src_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        let dest_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        assert!(
            !crate::domain::file_system::is_same_filesystem(src_fs.as_ref(), dest_fs.as_ref()),
            "precondition: they are different instances, so it goes through the streaming route, not the native transfer"
        );
        let token = AtomicBool::new(false);
        let progress = |_: ProgressInfo| {};
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: super::super::JobId::from_raw(0),
            progress: &progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        MoveJob {
            probe_sources: Vec::new(),
            verify: false,
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: None,
            timestamp_tolerance: Default::default(),
            items: vec![source(src_path, &src_fs)],
            dest,
            dest_fs,
            hwnd: None,
        }
        .execute(&ctx)
        .expect("transfer");
        ctx.transfer_undo
            .borrow_mut()
            .take()
            .expect("the results are carried")
    }

    /// Moving `src\a` while the destination has a same-named folder `a` (containing the user's
    /// `keep.txt`) makes it a merge into an existing folder. It is in the results but also in
    /// `overwritten`, and is not clean. Condition that fails it (the implementation before the
    /// fix): the merge is folded into `Copied`, remains clean as a reversible Move, and the next
    /// `Z` carries `D\a` back to the source along with the user's `keep.txt` (the same form as the
    /// real-app reproduction of #2532).
    #[test]
    fn move_job_streaming_into_existing_folder_records_landing() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = crate::tests::recycle_bin::temp_dir();
        let src = tmp.path().join("src");
        let dest = tmp.path().join("dest");
        std::fs::create_dir_all(src.join("a")).unwrap();
        std::fs::create_dir_all(dest.join("a")).unwrap();
        std::fs::write(src.join("a").join("x.txt"), b"X").unwrap();
        std::fs::write(dest.join("a").join("keep.txt"), b"KEEP").unwrap();

        let info = run_move(src.join("a"), dest.clone());

        assert!(
            dest.join("a").join("x.txt").exists() && dest.join("a").join("keep.txt").exists(),
            "precondition: it merged into the existing folder"
        );
        assert!(
            !src.join("a").exists(),
            "precondition: the source is gone (the move completed)"
        );
        assert_eq!(
            info.items.len(),
            1,
            "the merged item is also in the results"
        );
        assert_eq!(
            info.overwritten,
            vec![src.join("a")],
            "the merge into an existing folder is piled as a per-item landing"
        );
        assert!(!info.clean, "a merge is not a transfer that can be undone");
        assert!(info.overwrote);
    }

    /// A move that [Overwrite]s a top-level file is also piled as a per-item landing.
    /// Condition that fails it: expressing the overwrite only by the job-wide
    /// `ConflictResolver::overwrote`, leaving `overwritten` empty (the split of Undo / Redo cannot
    /// tell which item to exclude).
    #[test]
    fn move_job_streaming_overwriting_a_top_level_file_records_landing() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = crate::tests::recycle_bin::temp_dir();
        let src = tmp.path().join("src");
        let dest = tmp.path().join("dest");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(src.join("f.txt"), b"NEW").unwrap();
        std::fs::write(dest.join("f.txt"), b"OLD").unwrap();

        let info = run_move(src.join("f.txt"), dest.clone());

        assert_eq!(
            std::fs::read(dest.join("f.txt")).unwrap(),
            b"NEW",
            "precondition: it was carried with [Overwrite]"
        );
        assert_eq!(info.overwritten, vec![src.join("f.txt")]);
        assert!(!info.clean);
        assert!(info.overwrote);
    }

    /// Contrast: if the destination has no same name, it is clean as before, and `overwritten` is
    /// empty. Condition that fails it: getting the existence check wrong (e.g. looking at one's own
    /// folder right after creating it), so that even a cross-FS move that can be undone drops out
    /// of the Undo targets.
    #[test]
    fn move_job_streaming_into_fresh_folder_stays_clean() {
        let _com = crate::infrastructure::com_scope::ComScope::new();
        let tmp = crate::tests::recycle_bin::temp_dir();
        let src = tmp.path().join("src");
        let dest = tmp.path().join("dest");
        std::fs::create_dir_all(src.join("a")).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(src.join("a").join("x.txt"), b"X").unwrap();

        let info = run_move(src.join("a"), dest.clone());

        assert!(
            dest.join("a").join("x.txt").exists(),
            "precondition: it was carried"
        );
        assert!(
            info.clean,
            "a move into a newly created folder can be undone"
        );
        assert!(!info.overwrote);
        assert!(info.overwritten.is_empty());
        assert_eq!(info.items, vec![(src.join("a"), dest.join("a"))]);
    }
}

#[cfg(test)]
mod role_resolve_job_tests {
    use super::*;
    use crate::application::roles_updater::RoleValue;
    use std::sync::atomic::AtomicUsize;

    /// A resolver that implements only `resolve_cancellable` and records the address of the flag it
    /// received.
    struct RecordingResolver {
        seen: AtomicUsize,
    }

    impl RoleResolver for RecordingResolver {
        fn resolve(&self, _item: &RoleItem, _kind: RoleKind) -> Result<RoleValue, AppError> {
            panic!("RoleResolveJob must call resolve_cancellable");
        }
        fn resolve_cancellable(
            &self,
            _item: &RoleItem,
            _kind: RoleKind,
            cancel: &AtomicBool,
        ) -> Result<RoleValue, AppError> {
            self.seen
                .store(cancel as *const AtomicBool as usize, Ordering::Relaxed);
            Ok(RoleValue::SyncStatus(None))
        }
    }

    /// #1445: The job passes its own cancel flag (`ctx.cancellation_token`) to the resolver as is.
    /// It fails if the implementation reverts to calling `resolve` (or passes a different flag).
    #[test]
    fn execute_passes_the_job_cancellation_token_to_the_resolver() {
        let resolver = Arc::new(RecordingResolver {
            seen: AtomicUsize::new(0),
        });
        let token = AtomicBool::new(false);
        let progress = |_: ProgressInfo| {};
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: super::super::JobId::from_raw(0),
            progress: &progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        RoleResolveJob {
            view_id: ViewId(1),
            item: RoleItem {
                index: 0,
                path: PathBuf::from("a"),
                file_type: crate::domain::file_system::FileType::File,
                name: "a".into(),
                is_virtual: false,
                thumb_size: 0,
                entry_fs: None,
                remote_icon_mime: None,
            },
            kind: RoleKind::SyncStatus,
            resolver: resolver.clone(),
            role_notifier: Arc::new(super::super::NoopRoleResolvedNotifier),
        }
        .execute(&ctx)
        .unwrap();
        assert_eq!(
            resolver.seen.load(Ordering::Relaxed),
            &token as *const AtomicBool as usize
        );
    }
}

/// #3461: the probe of a copy job names its owner item explicitly, so a flat-ID source (Google
/// Drive: the child's path does not start with the folder's) is asked too.
#[cfg(test)]
mod copy_probe_owner_tests {
    use super::*;
    use crate::tests::mocks::MockFileSystem;

    fn source(path: &str, fs: &Arc<dyn FileSystem>) -> TransferSource {
        TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            name: "F".into(),
            path: PathBuf::from(path),
            fs: fs.clone(),
            rel_dir: Vec::new(),
        }
    }

    fn job(items: Vec<TransferSource>, probes: Vec<super::super::SourceProbe>) -> CopyJob {
        let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        CopyJob {
            probe_sources: probes,
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: None,
            timestamp_tolerance: Default::default(),
            items,
            dest: PathBuf::from("dest"),
            dest_fs,
            hwnd: None,
            verify: false,
        }
    }

    fn gone_of(job: &CopyJob, cancel: &AtomicBool) -> Vec<super::super::UnarrivedItem> {
        let owners = job.items.iter().map(|o| (o.path.as_path(), &o.fs));
        probe_gone_sources(&job.probe_sources, owners, cancel, &|_| {})
    }

    fn probe(item: &str, path: &str) -> super::super::SourceProbe {
        super::super::SourceProbe {
            item: PathBuf::from(item),
            path: PathBuf::from(path),
        }
    }

    /// A child whose path does not start with its item's is asked through the item's file system,
    /// and noted when it is absent. Fails when the owner is found by path prefix again (the child
    /// is then never asked and `gone` stays empty), or when a present child is noted.
    #[test]
    fn copy_job_probes_a_flat_id_child_by_its_item() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["idpresent"]));
        let job = job(
            vec![source("idfolder", &fs)],
            vec![
                probe("idfolder", "idpresent"),
                probe("idfolder", "idgone"),
                // Names an item that is not in the job, and the item itself.
                probe("idother", "idgone2"),
                probe("idfolder", "idfolder"),
            ],
        );
        let cancel = AtomicBool::new(false);
        let gone = gone_of(&job, &cancel);
        let paths: Vec<PathBuf> = gone.into_iter().map(|item| item.path).collect();
        assert_eq!(paths, vec![PathBuf::from("idgone")]);
    }

    /// The same path sent from two connections at once is asked on both, and each answers for its own
    /// item (#3466). Fails when only the first item of that path is asked, or when a repeated probe is
    /// noted twice.
    #[test]
    fn copy_job_probes_the_same_path_on_each_connection() {
        let has: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["/home/F/a.txt"]));
        let lacks: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let ask = probe("/home/F", "/home/F/a.txt");
        let job = job(
            vec![source("/home/F", &has), source("/home/F", &lacks)],
            vec![ask.clone(), ask],
        );
        let gone = gone_of(&job, &AtomicBool::new(false));
        assert_eq!(gone.len(), 1);
        assert!(crate::domain::file_system::is_same_filesystem(
            gone[0].fs.0.as_ref(),
            lacks.as_ref()
        ));
    }

    /// Which products hold a source that was gone before the transfer (PR #3472 review): a noted pair
    /// answers for itself; below a folder carried in one piece, or a renamed one of a new folder, the
    /// destination is asked at that landing; below an item whose pairs are all noted, nothing else is.
    /// An error, and a destination that two items share, count as "not there". Fails when: one of
    /// these is asked at the source's name, is not asked, or is taken for arrived.
    #[test]
    fn a_gone_source_is_looked_up_in_each_product() {
        let from: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let to = MockFileSystem::new(vec![
            "/d/new/x.txt",
            "/d/new/sub~1/in.txt",
            "/d/merged/x.txt",
            "/d/merged/whole/in.txt",
            "/d/merged/sub/in.txt",
            "/d/shared/x.txt",
        ])
        .presence_unknown(vec!["/d/unknown/x.txt"]);
        let landing = |src: &str, dest: &str, whole| super::super::DescendantLanding {
            src: PathBuf::from(src),
            dest: PathBuf::from(dest),
            rel_dir: Vec::new(),
            whole,
        };
        let renamed = [landing("/s/F/sub", "/d/new/sub~1", false)];
        let below = [
            landing("/s/F/noted.txt", "/d/merged/noted~1.txt", false),
            landing("/s/F/whole", "/d/merged/whole", true),
            landing("/s/F/sub", "/d/merged/sub", false),
        ];
        let src = Path::new("/s/F");
        let fs = from.as_ref();
        let product = |dest, noted, all_noted| Product {
            fs,
            src,
            dest: Path::new(dest),
            noted,
            all_noted,
        };
        let products = [
            product("/d/new", &renamed[..], false),
            product("/d/merged", &below[..], true),
            product("/d/unknown", &[], false),
            product("/d/shared", &[], false),
            product("/d/shared", &[], false),
        ];
        let arrived = |path: &str| {
            let gone = gone_items(
                vec![(super::super::SourceFs(from.clone()), PathBuf::from(path))],
                &AtomicBool::new(false),
            );
            let found = gone_after_transfer(
                gone,
                &products,
                &to,
                &AtomicBool::new(false),
                &|_| {},
                |_| false,
            );
            assert_eq!(found.len(), 1);
            let mut at = found[0].arrived_in.clone();
            at.sort();
            at
        };
        let at = |dests: &[&str]| dests.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(arrived("/s/F/x.txt"), at(&["/d/new"]));
        assert_eq!(arrived("/s/F/sub/in.txt"), at(&["/d/new"]));
        assert_eq!(arrived("/s/F/whole/in.txt"), at(&["/d/merged"]));
        assert_eq!(arrived("/s/F/noted.txt"), at(&["/d/merged"]));
        assert_eq!(arrived("/s/F/none.txt"), at(&[]));
    }

    /// A destination that ignores case and is not the local disk (Dropbox) finds `back.txt` for
    /// `BACK.txt`; where the source tells the two apart, only the name in its listing counts (PR #3472
    /// review), also for a folder above, and a listing that fails confirms nothing. Where the source
    /// ignores case, the answer is enough. Fails when: the name asked for is taken for the one there,
    /// or an exact folder above is not looked at.
    #[test]
    fn a_gone_source_is_told_from_the_case_twin_that_a_server_finds() {
        let from: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let to = MockFileSystem::new(vec![
            "/d/F/BACK.txt",
            "/d/F/back.txt",
            "/d/F/BOX/in.txt",
            "/d/F/unread/x.txt",
        ]);
        let row = |dir: &str, name: &str| {
            let at = crate::domain::fs_boundary_path::join_child(Path::new(dir), name);
            FileItem::new(name.to_string(), at, FileType::File, 1, None, 0)
        };
        let listed = |dir: &str, names: &[&str]| {
            let rows = names.iter().map(|name| row(dir, name)).collect();
            to.set_directory_listing(PathBuf::from(dir), rows);
        };
        listed("/d/F", &["back.txt", "box", "unread"]);
        listed("/d/F/BOX", &["in.txt"]);
        let products = [Product {
            fs: from.as_ref(),
            src: Path::new("/s/F"),
            dest: Path::new("/d/F"),
            noted: &[],
            all_noted: false,
        }];
        let arrived = |path: &str, exact: bool| {
            let path = PathBuf::from(path);
            let gone = vec![super::super::UnarrivedItem {
                fs: super::super::SourceFs(from.clone()),
                exact_components: vec![exact; path.components().count()],
                path,
            }];
            let found = gone_after_transfer(
                gone,
                &products,
                &to,
                &AtomicBool::new(false),
                &|_| {},
                |_| false,
            );
            !found[0].arrived_in.is_empty()
        };
        assert!(!arrived("/s/F/BACK.txt", true));
        assert!(arrived("/s/F/back.txt", true));
        assert!(!arrived("/s/F/BOX/in.txt", true));
        assert!(!arrived("/s/F/unread/x.txt", true));
        assert!(arrived("/s/F/BACK.txt", false));
    }

    /// A destination on which every path is there, and whose first listing is canceled midway.
    struct CanceledListing {
        cancel: AtomicBool,
        /// The folders listed, each with whether the listing saw the cancellation.
        listed: std::sync::Mutex<Vec<(PathBuf, bool)>>,
    }

    impl FileSystem for CanceledListing {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn crate::domain::file_system::ListingSink,
            cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            self.cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
            let seen = cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed));
            self.listed.lock().unwrap().push((path.to_path_buf(), seen));
            if seen {
                return Err(AppError::OperationCancelled);
            }
            let at = path.join("x.txt");
            let row = FileItem::new("x.txt".into(), at, FileType::File, 1, None, 0);
            sink.push_batch(vec![row]);
            Ok(())
        }
        fn exists(&self, _: &Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(Vec::new())
        }
        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            Err(AppError::PathNotFound(path.display().to_string()))
        }
    }

    /// The job is canceled while the spelling at the destination is read (PR #3472 review): that listing
    /// is told so, no other folder is listed, and neither file counts as arrived. Fails when: the
    /// listing does not get the token, or the next product is still looked at.
    #[test]
    fn a_cancellation_stops_the_spelling_check() {
        let from: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let to = CanceledListing {
            cancel: AtomicBool::new(false),
            listed: Default::default(),
        };
        let products = ["/d/F~1", "/d/F~2"].map(|dest| Product {
            fs: from.as_ref(),
            src: Path::new("/s/F"),
            dest: Path::new(dest),
            noted: &[],
            all_noted: false,
        });
        let path = PathBuf::from("/s/F/x.txt");
        let gone = vec![super::super::UnarrivedItem {
            fs: super::super::SourceFs(from.clone()),
            exact_components: vec![true; path.components().count()],
            path,
        }];
        let found = gone_after_transfer(gone, &products, &to, &to.cancel, &|_| {}, |_| false);
        assert_eq!(
            *to.listed.lock().unwrap(),
            vec![(PathBuf::from("/d/F~1"), true)]
        );
        assert!(found[0].arrived_in.is_empty());
    }

    /// What comes with the two questions is reported as well when it drags on (#3484): asking for the
    /// rule of the folders of a gone file, and judging whether a path is asked about after a
    /// cancellation, which follows its links. Fails when: one of them is left out of the watched part.
    #[test]
    fn the_work_around_the_questions_is_watched_too() {
        /// Finds nothing, and takes long to tell the rule of a folder.
        struct SlowRules;
        impl FileSystem for SlowRules {
            fn list_directory(
                &self,
                _: &Path,
                _: &mut dyn crate::domain::file_system::ListingSink,
                _: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                Ok(())
            }
            fn exists(&self, _: &Path) -> bool {
                false
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                Ok(Vec::new())
            }
            fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
                Err(AppError::PathNotFound(path.display().to_string()))
            }
            fn name_equivalence_in(
                &self,
                _: &Path,
                _: &[&str],
            ) -> crate::domain::file_system::NameEquivalence {
                std::thread::sleep(std::time::Duration::from_millis(1500));
                crate::domain::file_system::NameEquivalence::Exact
            }
        }
        let reports = std::sync::atomic::AtomicUsize::new(0);
        let progress = |info: ProgressInfo| {
            if info.byte_scope == ByteProgressScope::CheckingTags {
                reports.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        };
        let free = AtomicBool::new(false);
        let fs: Arc<dyn FileSystem> = Arc::new(SlowRules);
        let item = Path::new("/F");
        let gone = probe_gone_sources(
            &[probe("/F", "/F/gone")],
            std::iter::once((item, &fs)),
            &free,
            &progress,
        );
        assert_eq!(gone.len(), 1);
        assert!(reports.swap(0, std::sync::atomic::Ordering::Relaxed) > 0);

        let products = [Product {
            fs: fs.as_ref(),
            src: item,
            dest: Path::new("/G"),
            noted: &[],
            all_noted: false,
        }];
        gone_after_transfer(gone, &products, fs.as_ref(), &free, &progress, |_| {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            false
        });
        assert!(reports.load(std::sync::atomic::Ordering::Relaxed) > 0);
    }

    /// Canceled before the transfer, only the lookup in flight is waited for: the rules of the folders
    /// are not asked for after it (PR #3491 review). Fails when: the folders are asked in spite of a
    /// cancellation during the question, or the pass over the folders does not stop midway.
    #[test]
    fn the_rules_of_the_folders_are_not_asked_after_a_cancellation() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        /// Finds nothing. The job is canceled during the lookup of a file, or of the first folder.
        struct Canceling {
            cancel: Arc<AtomicBool>,
            at_file: bool,
            folders: AtomicUsize,
        }
        impl FileSystem for Canceling {
            fn list_directory(
                &self,
                _: &Path,
                _: &mut dyn crate::domain::file_system::ListingSink,
                _: Option<&AtomicBool>,
            ) -> Result<(), AppError> {
                Ok(())
            }
            fn exists(&self, _: &Path) -> bool {
                self.cancel.fetch_or(self.at_file, Ordering::Relaxed);
                false
            }
            fn list_drives(&self) -> Result<Vec<String>, AppError> {
                Ok(Vec::new())
            }
            fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
                Err(AppError::PathNotFound(path.display().to_string()))
            }
            fn name_equivalence_in(
                &self,
                _: &Path,
                _: &[&str],
            ) -> crate::domain::file_system::NameEquivalence {
                self.folders.fetch_add(1, Ordering::Relaxed);
                self.cancel.store(true, Ordering::Relaxed);
                crate::domain::file_system::NameEquivalence::Exact
            }
        }
        for (at_file, asked) in [(true, 0), (false, 1)] {
            let cancel = Arc::new(AtomicBool::new(false));
            let canceling = Arc::new(Canceling {
                cancel: cancel.clone(),
                at_file,
                folders: AtomicUsize::new(0),
            });
            let fs: Arc<dyn FileSystem> = canceling.clone();
            probe_gone_sources(
                &[probe("/F", "/F/a/gone"), probe("/F", "/F/b/gone")],
                std::iter::once((Path::new("/F"), &fs)),
                &cancel,
                &|_| {},
            );
            assert_eq!(canceling.folders.load(Ordering::Relaxed), asked);
        }
    }

    /// A job that is already canceled asks nothing.
    /// Fails when the cancellation is not looked at before asking.
    #[test]
    fn copy_job_probe_stops_when_canceled() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let job = job(
            vec![source("idfolder", &fs)],
            vec![probe("idfolder", "idgone")],
        );
        let cancel = AtomicBool::new(true);
        assert!(gone_of(&job, &cancel).is_empty());
    }
}
