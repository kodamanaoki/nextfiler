//! The command body of the on-demand folder size calculation (#39), and the reflection of its
//! result.
//!
//! Submits a job that computes the total size of the selected items, and receives the progress and
//! the result through [`AppMessage::FolderSizeUpdate`]. Running the scan on the UI thread would
//! freeze the app for tens of seconds on a folder across the network (the same rut as #1198).
//!
//! **No progress dialog is shown** (`FOLDER_SIZE` is `Dedicated`). It is an on-demand operation
//! pressed casually, so a dialog opening and closing at every press would be unusable. Instead the
//! progress is shown in the status bar, and an interruption is caused by "navigating to another
//! location" or "calculating again".
//!
//! There are 2 places the result goes.
//!
//! - **The status bar**: the total over all the targets. It is the readout of what was calculated
//!   last, and it stays until navigating away or the next calculation. However, it appears only
//!   **while the pane and tab it was submitted from are being viewed** (`folder_size_segment`). The
//!   other segments are about the active tab of the active pane, so the total of another location
//!   is not mixed into it.
//! - **The size column**: the value for each target. It is tied to the row, so it stays even when
//!   the cursor moves, and several folders can be measured in turn and compared (a folder's row
//!   normally stays `<dir>`).
//!
//! [`AppMessage::FolderSizeUpdate`]: crate::presentation::windows::main_window::app_message::AppMessage::FolderSizeUpdate

use super::WindowState;
use crate::application::folder_size::{FolderSizeEntry, FolderSizeTarget, FolderSizeTotals};
use crate::application::folder_size_cache::{FolderSizeCache, FolderSizeCacheEntry};
use crate::application::item_model::format_with_commas;
use crate::application::job_manager::{FolderSizePhase, FolderSizeUpdate, JobId};
use crate::application::roles_updater::ViewId;
use crate::domain::FileSystem;
use crate::domain::file_system::FileType;
use crate::domain::virtual_path::{VirtualPath, location_match_key};
use crate::presentation::components::specs::ListViewOperation;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::itemviews::columns;
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// The folder size calculation in progress / just finished (#39).
///
/// The status bar reads it to build its display, and shows nothing when it is `None`.
pub struct FolderSizeState {
    pub job_id: JobId,
    /// The pane it was submitted from. Where the result is put in the size column.
    pub pane_index: usize,
    /// The tab it was submitted from. If the tab was switched before completion, nothing is put in
    /// the column (a tab switch is `NavKind::Replace` and is not a target of the navigation side's
    /// cancellation, so without this the numbers would be written to **another tab of the same
    /// pane**. The same two-stage defense as #1054 / #1087).
    pub view_id: ViewId,
    /// The result for each target. It is complete by the time the completion notification arrives.
    pub collected: Arc<Mutex<Vec<FolderSizeEntry>>>,
    /// The total so far. While scanning, it is the progress.
    pub totals: FolderSizeTotals,
    /// Whether it is still scanning. The status bar uses it to tell "Folder size calculating..."
    /// from the result.
    pub running: bool,
    /// If it was measured with the mask of the held filter (#1347, #2229), its matching word.
    /// If `Some`, [`FolderSizeController::apply_to_size_column`] does not write to the size column
    /// (the reason is in the documentation of that method).
    pub mask: Option<String>,
    /// Whether it is a calculation that also finds the usage on disk (#1481) ("Calculate Usage on
    /// Disk"). If `true`, the status bar adds the allocated size (and the deduplication of hard
    /// links). The size column and the cache stay with the logical value.
    pub on_disk: bool,
}

/// A row that hit the persistent cache (#1415) and was restored with `≈`. The unit of the
/// background check (#2327).
#[derive(Clone, Debug)]
pub(crate) struct CachedSizeHit {
    /// The cache key (canonical URL). Also used to re-look up the row in the current listing when
    /// the result arrives (the stable ID changes on re-enumeration, and names overlap in a
    /// synthetic listing).
    pub url: String,
    /// The real path if the location is `Physical`. Anything else is outside the background check.
    pub physical: Option<std::path::PathBuf>,
    /// The record at the time it was looked up. Used to narrow the invalidation to "if this record
    /// is still the live one".
    pub entry: FolderSizeCacheEntry,
}

/// The result of the background check (#2327). The payload of
/// `AppMessage::FolderSizeCacheChecked`.
///
/// It does not carry the pane and tab it was submitted from, because the places it is reflected in
/// are not limited to those (another pane, tab or window also shows the same record with `≈`.
/// [`FolderSizeController::discard_cached_rows`]).
pub struct FolderSizeCheckResult {
    /// The rows whose directly stat-ed mtime disagreed with the record.
    pub(crate) stale: Vec<CachedSizeHit>,
}

/// `stat`s `hits` one by one and returns those that disagree with the record (in seconds). **Call
/// it on a background thread** (tests call it synchronously with `stat` replaced).
///
/// A row that could not be stat-ed (gone or unreadable) is not concluded to be stale — if it is
/// gone, the watcher or the next enumeration removes the whole row. Rows whose record has no
/// mtime and rows without a real path are also skipped. When `cancel` is raised, it returns what
/// it has so far.
fn stale_hits(
    hits: Vec<CachedSizeHit>,
    cancel: &AtomicBool,
    stat: impl Fn(&std::path::Path) -> Option<std::time::SystemTime>,
) -> Vec<CachedSizeHit> {
    let mut stale = Vec::new();
    for hit in hits {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let (Some(path), Some(saved)) = (hit.physical.as_deref(), hit.entry.modified) else {
            continue;
        };
        let Some(now) = stat(path) else {
            continue;
        };
        if crate::application::folder_size_cache::to_unix_secs(now) != saved {
            stale.push(hit);
        }
    }
    stale
}

pub struct FolderSizeController;

impl FolderSizeController {
    /// The body of `IDM_TOOLS_FOLDER_SIZE`. Submits the total size calculation of the selected
    /// items.
    pub fn start(state: &mut WindowState, pane_index: usize) {
        Self::start_with(state, pane_index, false);
    }

    /// The body of `IDM_TOOLS_FOLDER_SIZE_ON_DISK` (#1481). On top of the logical total, it also
    /// finds the usage on disk.
    pub fn start_on_disk(state: &mut WindowState, pane_index: usize) {
        Self::start_with(state, pane_index, true);
    }

    fn start_with(state: &mut WindowState, pane_index: usize, on_disk: bool) {
        let Some((fs, targets)) = Self::collect_targets(state, pane_index) else {
            return;
        };
        if targets.is_empty() {
            Self::toast_warn(state, crate::fl!("toast-folder-size-no-target"));
            return;
        }
        // If `collect_targets` is `Some` the index is in range, so this `else` is never reached. It
        // is left as `get()` instead of going back to indexing so that the rule of folding an
        // out-of-range index into `None` is a single one in this file.
        let Some(view_id) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.active_tab().view_id)
        else {
            return;
        };

        // Only 1 can run. Pressing again is also a cancellation of the previous calculation (the
        // result goes to a single place, the status bar, so if 2 ran the numbers would be
        // overwritten alternately).
        Self::cancel_in_flight(state);

        let mask = Self::scope_mask(state);
        let collected = Arc::new(Mutex::new(Vec::new()));
        let Some(job_id) = state.services.job_manager.as_ref().and_then(|jm| {
            jm.request_folder_size(targets, fs, collected.clone(), mask.clone(), on_disk)
        }) else {
            return;
        };

        state.ui.folder_size = Some(FolderSizeState {
            job_id,
            pane_index,
            view_id,
            collected,
            totals: FolderSizeTotals::default(),
            running: true,
            mask,
            on_disk,
        });
        super::StatusUiController::update_status_info(state);
    }

    /// Decides whether the matching word of the held filter (#1347) is also applied to the
    /// expansion of the items under the target in the folder size calculation (#2229).
    ///
    /// It delegates as it is to [`OmnibarController::held_scope_mask`]. `collect_targets` always
    /// takes its targets from the list ([`Pane::get_selected_file_items`]) and does not look at the
    /// tree's selection (there is no separate entry point for the tree), so there is no need to
    /// branch on whether the tree has the focus.
    ///
    /// [`Pane::get_selected_file_items`]: crate::presentation::components::pane::Pane::get_selected_file_items
    fn scope_mask(state: &WindowState) -> Option<String> {
        super::OmnibarController::held_scope_mask(state)
    }

    /// Receives the notifications from the scan job (progress, completion, interruption).
    ///
    /// Anything that does not match the in-flight `JobId` is what a canceled old request had left
    /// posted. If it were not dropped, the old numbers would overwrite the display of the new
    /// calculation.
    pub fn handle_update(state: &mut WindowState, payload: FolderSizeUpdate) {
        let Some(current) = state.ui.folder_size.as_mut() else {
            return;
        };
        if current.job_id != payload.job_id {
            return;
        }

        match payload.phase {
            FolderSizePhase::Running => {
                current.totals = payload.totals;
            }
            FolderSizePhase::Finished => {
                current.totals = payload.totals;
                current.running = false;
                Self::apply_to_size_column(state);
                Self::record_to_cache(state);
            }
            // An interruption removes the display along with it. Leaving the total so far would
            // leave a number smaller than the actual one sitting there as if it were the final
            // value.
            FolderSizePhase::Cancelled => {
                state.ui.folder_size = None;
            }
        }
        super::StatusUiController::update_status_info(state);
    }

    /// Discards the calculation in progress (on navigating or recalculating).
    ///
    /// The display is removed with it. If the previous location's total remained at the
    /// destination, it would look like the number of the location one is now in.
    pub fn cancel_in_flight(state: &mut WindowState) {
        let Some(previous) = state.ui.folder_size.take() else {
            return;
        };
        if previous.running
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(previous.job_id);
        }
    }

    /// Takes out the target pane's current file system and the items to be totaled.
    ///
    /// Not only folders but also the selected files are targets (to answer "how many bytes are the
    /// selected items altogether"). `..` is dropped — the path of its `FileItem` is the parent
    /// folder itself, so picking it up through the focus fallback would measure the whole parent
    /// folder (the same entry guard as #1113 / #939).
    ///
    /// An out-of-range `pane_index` gives `None` (the same rule as
    /// `NavigationController::get_focused_item`, #2181 / #2184). Indexing would panic, but the
    /// caller can simply fold it into "no target".
    fn collect_targets(
        state: &WindowState,
        pane_index: usize,
    ) -> Option<(Arc<dyn FileSystem>, Vec<FolderSizeTarget>)> {
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        let current_path = pane.get_current_path();
        let targets = pane
            .get_selected_file_items()
            .into_iter()
            .filter(|item| item.file_type != FileType::ParentDir)
            .map(|item| {
                let is_dir = item.file_type.is_dir();
                // Only folders have a key in the persistent cache (#1415) (files are not cached).
                let cache_key = is_dir
                    .then(|| {
                        crate::application::navigator::canonical_url_of(
                            current_path,
                            &item.name,
                            &item.path,
                        )
                    })
                    .flatten();
                FolderSizeTarget {
                    path: current_path
                        .child_for_listing_item(&item.path.to_string_lossy(), &item.name),
                    is_dir,
                    name: item.name,
                    size: item.size,
                    cache_key,
                    modified: item.last_modified,
                }
            })
            .collect();
        Some((pane.get_current_fs(), targets))
    }

    /// Puts the result of each target in the size column, and also in the sort's comparison key
    /// (#1426).
    ///
    /// The row is identified **by name, not by display index**, and the write key is the stable ID.
    /// This is so that even if a sort or a differential update came in during the scan and moved
    /// the rows, the value lands on the correct row (the misapplication #548 avoided). Nothing is
    /// written for a target that could not be read — writing 0 bytes would look like an "empty
    /// folder".
    ///
    /// There are **2 destinations, the display (the size column's cell text) and the comparison
    /// key (a number)**, and the same single scan feeds both. A string alone cannot be sorted, and
    /// a number alone would leave the folder row's ` <dir>`, so it cannot be reduced to either one.
    ///
    /// **A result measured with a mask is not written to the size column (#2229).** Even after the
    /// held filter is released, the value narrowed by the mask would remain in the list as that
    /// folder's "size" — the narrowed value is a number that presupposes the mask, not the total of
    /// the folder itself. The result is shown only in the status bar (with the mask wording).
    fn apply_to_size_column(state: &mut WindowState) {
        let Some(current) = state.ui.folder_size.as_ref() else {
            return;
        };
        if current.mask.is_some() {
            return;
        }
        let pane_index = current.pane_index;
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        // If a different tab from the one at submission is being viewed, do not put it (they are
        // not that tab's rows).
        if pane.active_tab().view_id != current.view_id {
            return;
        }
        let Some(list_view) = pane.active_tab().list_view.as_ref() else {
            return;
        };

        let measured: Vec<(String, u64)> = current
            .collected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(|entry| {
                entry
                    .outcome
                    .as_ref()
                    .ok()
                    .map(|totals| (entry.target.name.clone(), totals.bytes))
            })
            .collect();

        let mut updates: Vec<(usize, u64)> = Vec::new();
        list_view.for_each_item(&mut |_index, stable_id, item| {
            if let Some((_, bytes)) = measured.iter().find(|(name, _)| *name == item.name) {
                updates.push((stable_id, *bytes));
            }
        });
        if updates.is_empty() {
            return;
        }
        for &(stable_id, bytes) in &updates {
            list_view.apply_resolved_cell_text(stable_id, columns::SIZE, format_with_commas(bytes));
        }
        let reordered = list_view.apply_measured_sizes(&updates);

        // From here on, touch things only after releasing the borrow of the view.
        //
        // The generation is advanced **regardless of whether a reorder happened**. If a background
        // sort (#540 route B) is in flight for more than 50,000 items, that job sorted with a
        // snapshot of the keys from before the calculation, and if the generation were left as is,
        // the completion notification would be regarded as a generation match and an order that
        // does not reflect the calculation would be laid over the model. If it is advanced,
        // `handle_sort_done` sees the generation mismatch and redoes the sort synchronously with
        // the role the user requested (the same treatment as the natural-sort switch
        // `apply_natural_sort`).
        state.ui.pane_manager.panes[pane_index]
            .active_tab_mut()
            .bump_sort_generation();
        if reordered {
            // The display order changed, so re-take the resolution layer's order as well (the same
            // cleanup as `apply_sort_sync`).
            super::RolesController::seed_roles_updater_for_pane(state, pane_index);
        }
    }

    /// On completion, records the result of the folder targets in the persistent cache (#1415).
    ///
    /// It is done **independently** of [`apply_to_size_column`](Self::apply_to_size_column) — the
    /// display can be written only while the tab it was submitted from is being viewed, but the
    /// calculation result itself is worth keeping for the next time that folder is opened (it is
    /// recorded even if the tab was switched).
    ///
    /// A calculation with a `mask` is not recorded (it is a value that presupposes the held
    /// filter's matching word, so saving it as a plain total would make the next check disagree
    /// with the display without the mask). File targets, targets without a `cache_key`
    /// (`collect_targets` puts `None` for files) and targets that could not be read pass through.
    /// A partial result (with unreadable branches or skipped links) is rejected by
    /// [`FolderSizeCache::record`] itself.
    fn record_to_cache(state: &WindowState) {
        let Some(current) = state.ui.folder_size.as_ref() else {
            return;
        };
        if current.mask.is_some() {
            return;
        }
        let Some(cache) = state.services.folder_size_cache.as_ref() else {
            return;
        };
        let now = std::time::SystemTime::now();
        let collected = current.collected.lock().unwrap_or_else(|e| e.into_inner());
        for entry in collected.iter() {
            if !entry.target.is_dir {
                continue;
            }
            let Some(key) = entry.target.cache_key.as_deref() else {
                continue;
            };
            let Ok(totals) = &entry.outcome else {
                continue;
            };
            cache.record(key, *totals, entry.target.modified, now);
        }
    }

    /// Right after a listing is settled, restores the values held in the persistent cache (#1415)
    /// into the folder rows.
    ///
    /// If `cache.is_empty()`, it returns `false` immediately (skipping the scan itself). For each
    /// folder row (excluding `..`) it builds the canonical URL and writes the value that
    /// `cache.lookup` returned to the size column through
    /// [`ListViewOperation::apply_cached_cell_text`] **with a mark (stale) showing it came from the
    /// cache** — it is not a value measured on the spot, so it is drawn in a lighter color (the
    /// drawing side of `ItemListView`).
    ///
    /// It is put into the comparison key (for sorting) through the same
    /// [`ListViewOperation::apply_measured_sizes`] as a measurement — because a value from the
    /// cache can still be used for sorting (the caller is right after set_model, and the resolution
    /// layer's seed runs after this, so no cleanup is needed even if the order changes).
    ///
    /// A folder whose mtime check disagrees has its whole entry deleted by `cache.lookup`, which
    /// returns `None`, so it is silently skipped here (a re-measurement happens only by the
    /// caller's explicit operation).
    ///
    /// Returns the rows that hit. The listing's mtime on NTFS does not follow changes in the
    /// content, so the caller passes this to [`begin_stale_check`](Self::begin_stale_check) to
    /// stat directly again in the background (#2327).
    pub(crate) fn apply_cached_sizes(
        lv: &dyn ListViewOperation,
        current: &VirtualPath,
        cache: &FolderSizeCache,
    ) -> Vec<CachedSizeHit> {
        if cache.is_empty() {
            return Vec::new();
        }
        // Do not write to the view during the scan (`for_each_item` runs the callback while still
        // borrowing the view's state, so writing inside would keep 2 mutable references to the
        // state alive). Collect first, then write (the same shape as `apply_to_size_column`).
        let mut updates: Vec<(usize, u64)> = Vec::new();
        let mut hits: Vec<CachedSizeHit> = Vec::new();
        lv.for_each_item(&mut |_index, stable_id, item| {
            if item.file_type == FileType::ParentDir || !item.file_type.is_dir() {
                return;
            }
            let Some(location) =
                crate::application::navigator::child_location_of(current, &item.name, &item.path)
            else {
                return;
            };
            let url = location.to_canonical_url();
            if let Some(entry) = cache.lookup(&url, item.last_modified) {
                updates.push((stable_id, entry.bytes));
                hits.push(CachedSizeHit {
                    physical: match location {
                        VirtualPath::Physical(path) => Some(path),
                        _ => None,
                    },
                    url,
                    entry,
                });
            }
        });
        if updates.is_empty() {
            return Vec::new();
        }
        for &(stable_id, bytes) in &updates {
            lv.apply_cached_cell_text(
                stable_id,
                columns::SIZE,
                format!("≈{}", format_with_commas(bytes)),
            );
        }
        lv.apply_measured_sizes(&updates);
        hits
    }

    /// Starts checking for staleness, by **stat-ing directly on a background thread**, the rows
    /// that hit the cache (the return value of [`apply_cached_sizes`](Self::apply_cached_sizes))
    /// (#2327).
    ///
    /// On a local NTFS, even if something directly under a child folder changes, the child's
    /// modification time shown in the parent's listing stays old until someone opens that folder
    /// directly (measurement), and the `cache.lookup` check cannot detect it. It compares the value
    /// at the time of recording (the value `FolderSizeJob` stat-ed directly) with the current
    /// direct stat.
    ///
    /// - The targets are `Physical` locations (local, UNC, mapped drives; rows of search results
    ///   too) whose record has an mtime. For the cloud the listing's value comes from the API and
    ///   the `lookup` check suffices, and archives do not change.
    /// - **Do not stat on the UI thread** (it can block on SMB for tens of seconds, #1198). The
    ///   result returns by `AppMessage::FolderSizeCacheChecked` to
    ///   [`handle_stale_checked`](Self::handle_stale_checked).
    /// - The previous check of the same tab is stopped ([`Tab::folder_size_check_cancel`]). Once a
    ///   new enumeration is settled, the check of the previous listing has served its purpose, and
    ///   this keeps from piling up threads that merely wait on a slow NAS.
    /// - Only a change directly below is detected (a change in grandchildren and below does not
    ///   move the folder's own mtime). Those are shown, as before, by the `≈` display (the value at
    ///   the time of calculation).
    ///
    /// [`Tab::folder_size_check_cancel`]: super::tab::Tab::folder_size_check_cancel
    pub(crate) fn begin_stale_check(
        state: &mut WindowState,
        pane_index: usize,
        tab_index: usize,
        hits: Vec<CachedSizeHit>,
    ) {
        let hwnd_raw = state.ui.main_window.map_or(0, |h| h.0 as isize);
        let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)
            .and_then(|p| p.tabs.get_mut(tab_index))
        else {
            return;
        };
        if let Some(previous) = tab.folder_size_check_cancel.take() {
            previous.store(true, Ordering::Relaxed);
        }
        let hits: Vec<CachedSizeHit> = hits
            .into_iter()
            .filter(|hit| hit.physical.is_some() && hit.entry.modified.is_some())
            .collect();
        if hits.is_empty() || hwnd_raw == 0 {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        tab.folder_size_check_cancel = Some(cancel.clone());

        let spawned = std::thread::Builder::new()
            .name("nf-folder-size-check".to_string())
            .spawn(move || {
                let stale = stale_hits(
                    hits,
                    &cancel,
                    crate::infrastructure::local_filesystem::query::direct_modified,
                );
                if stale.is_empty() {
                    return;
                }
                use crate::presentation::windows::main_window::app_message::{
                    AppMessage, post_app_message,
                };
                // Even if canceled, post what was found. Invalidating the cache is a fact unrelated
                // to the display, and as for reflecting it in the views, the receiving side
                // re-looks up by the locations of each current listing.
                post_app_message(
                    windows::Win32::Foundation::HWND(hwnd_raw as *mut _),
                    AppMessage::FolderSizeCacheChecked(FolderSizeCheckResult { stale }),
                );
            });
        // `thread::spawn` panics when creation fails (a route from the UI thread). The check is
        // left to the next enumeration.
        if let Err(e) = spawned {
            log::warn!("Failed to spawn folder size cache check: {e}");
        }
    }

    /// Receives the result of the background check (#2327).
    ///
    /// 1. **The cache is invalidated regardless of the display** (the stat result is a fact). But
    ///    only through [`FolderSizeCache::invalidate_if_unchanged`], when the record used for the
    ///    check is still the live one — a new record re-measured during the check is not removed.
    /// 2. The display is removed for the rows it could remove in 1 and the rows whose record is
    ///    already gone (another pane's check or the watcher removed it first). Only a row whose
    ///    record was replaced by a re-measurement is left untouched (it cannot be told which
    ///    record the `≈` came from).
    /// 3. Where it is removed from is **not limited to the tab it was submitted from**. Another
    ///    pane, tab or window may also show the same record with `≈`, and the parent's watcher does
    ///    not receive this change, so unless it is removed here it stays until re-enumeration. For
    ///    all tabs of this window it distributes the keys through
    ///    [`discard_cached_rows`](Self::discard_cached_rows), and to other windows through
    ///    `AppMessage::FolderSizeCacheDiscarded` (the cache is shared within the process).
    pub fn handle_stale_checked(state: &mut WindowState, result: FolderSizeCheckResult) {
        let Some(cache) = state.services.folder_size_cache.clone() else {
            return;
        };
        let discard: Vec<String> = result
            .stale
            .iter()
            .filter(|hit| {
                cache.invalidate_if_unchanged(&hit.url, &hit.entry)
                    || cache.lookup(&hit.url, None).is_none()
            })
            .map(|hit| location_match_key(&hit.url))
            .collect();
        if discard.is_empty() {
            return;
        }
        Self::discard_cached_rows(state, &discard);

        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };
        let own = state.ui.main_window;
        for hwnd in crate::presentation::windows::window_registry::all() {
            if Some(hwnd) != own {
                post_app_message(hwnd, AppMessage::FolderSizeCacheDiscarded(discard.clone()));
            }
        }
    }

    /// In all panes and all tabs of this window (hidden tabs too), removes the `≈` display and the
    /// comparison key of the folder rows whose location key (`location_match_key`) is contained in
    /// `keys` (#2327).
    ///
    /// - A row is looked up not by name but by the location key built with `child_location_of` from
    ///   each tab's current location (built the same way as `apply_cached_sizes`; the listings of
    ///   `pinned://` / `tag://` / `search://` line up same-named folders from different locations).
    /// - Only the stale override is removed (`discard_cached_sizes`), so a value measured on the
    ///   spot is not erased.
    /// - The tabs it removed from get their generation advanced (an in-flight background sort
    ///   sorted with the keys from before the removal), and the pane of an active tab whose order
    ///   changed has its resolution layer seeded again (the same cleanup as
    ///   [`apply_to_size_column`](Self::apply_to_size_column), #1426).
    pub fn discard_cached_rows(state: &mut WindowState, keys: &[String]) {
        let mut reseed: Vec<usize> = Vec::new();
        for (pane_index, pane) in state.ui.pane_manager.panes.iter_mut().enumerate() {
            let active = pane.active_tab_index();
            for (tab_index, tab) in pane.tabs.iter_mut().enumerate() {
                let listing = tab.navigator.get_current_path().clone();
                let Some(lv) = tab.list_view.as_ref() else {
                    continue;
                };
                let mut ids: Vec<usize> = Vec::new();
                lv.for_each_item(&mut |_index, stable_id, item| {
                    if !item.file_type.is_dir() || item.file_type == FileType::ParentDir {
                        return;
                    }
                    let Some(location) = crate::application::navigator::child_location_of(
                        &listing, &item.name, &item.path,
                    ) else {
                        return;
                    };
                    if keys.contains(&location_match_key(&location.to_canonical_url())) {
                        ids.push(stable_id);
                    }
                });
                if ids.is_empty() {
                    continue;
                }
                let reordered = lv.discard_cached_sizes(&ids);
                tab.bump_sort_generation();
                if reordered && tab_index == active && !reseed.contains(&pane_index) {
                    reseed.push(pane_index);
                }
            }
        }
        for pane_index in reseed {
            super::RolesController::seed_roles_updater_for_pane(state, pane_index);
        }
    }

    fn toast_warn(state: &mut WindowState, message: String) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
        LayoutController::restore_focus(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::FileItem;
    use crate::presentation::components::specs::ListViewOperation;
    use crate::presentation::windows::window_state::pane_test_support::{
        MeasurementHandles, create_test_state, seed_list_with_viewport_observing_measurement,
    };
    use std::path::{Path, PathBuf};

    fn dir_item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\{name}")),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn file_item(name: &str, size: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\{name}")),
            crate::domain::FileType::File,
            size,
            None,
            0,
        )
    }

    fn target(name: &str, is_dir: bool) -> FolderSizeTarget {
        let path = crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from(format!(
            r"C:\{name}"
        )));
        FolderSizeTarget {
            cache_key: is_dir.then(|| path.to_canonical_url()),
            path,
            name: name.to_string(),
            size: 0,
            is_dir,
            modified: None,
        }
    }

    fn entry(name: &str, bytes: u64) -> FolderSizeEntry {
        FolderSizeEntry {
            target: target(name, true),
            outcome: Ok(FolderSizeTotals {
                bytes,
                files: 1,
                ..Default::default()
            }),
        }
    }

    /// Puts `items` in the listing and sets up an in-flight whose `entries` are already measured.
    /// What it returns is the observation handles of where the result goes (the size column's cell
    /// text and the comparison key).
    fn state_with_measurement(
        items: Vec<FileItem>,
        entries: Vec<FolderSizeEntry>,
    ) -> (WindowState, MeasurementHandles) {
        let mut state = create_test_state();
        let cells = seed_list_with_viewport_observing_measurement(&mut state, items, 10);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        state.ui.folder_size = Some(FolderSizeState {
            job_id: JobId::from_raw(1),
            pane_index: 0,
            view_id,
            collected: Arc::new(Mutex::new(entries)),
            totals: FolderSizeTotals::default(),
            running: true,
            mask: None,
            on_disk: false,
        });
        (state, cells)
    }

    /// The same as [`state_with_measurement`], but set up as a calculation with a mask (narrowed by
    /// the held filter's matching word).
    fn state_with_masked_measurement(
        items: Vec<FileItem>,
        entries: Vec<FolderSizeEntry>,
        mask: &str,
    ) -> (WindowState, MeasurementHandles) {
        let (mut state, cells) = state_with_measurement(items, entries);
        state.ui.folder_size.as_mut().unwrap().mask = Some(mask.to_string());
        (state, cells)
    }

    fn finished(bytes: u64) -> FolderSizeUpdate {
        FolderSizeUpdate {
            job_id: JobId::from_raw(1),
            totals: FolderSizeTotals {
                bytes,
                files: 1,
                ..Default::default()
            },
            phase: FolderSizePhase::Finished,
        }
    }

    /// On completion, the value is put in the size column of the measured target's row. **Nothing
    /// is written to a row that was not measured** (writing would overwrite the file size the
    /// listing holds with the calculation result).
    #[test]
    fn finishing_writes_the_measured_size_into_the_size_column() {
        let (mut state, handles) = state_with_measurement(
            vec![dir_item("sub"), file_item("a.txt", 10)],
            vec![entry("sub", 12_345)],
        );

        FolderSizeController::handle_update(&mut state, finished(12_345));

        let cells = handles.cells.lock().unwrap();
        assert_eq!(
            cells.get(&(0, columns::SIZE)).map(String::as_str),
            Some("12,345"),
            "it should be put in the measured folder's row with comma separators: {cells:?}"
        );
        assert!(
            !cells.contains_key(&(1, columns::SIZE)),
            "nothing is written to a row that was not measured: {cells:?}"
        );
    }

    /// A result with a mask (narrowed by the held filter's matching word) is not written to the
    /// size column (#2229). Because even after the hold is released, the value narrowed by the mask
    /// would remain as the folder's "size".
    #[test]
    fn masked_result_is_not_written_to_the_size_column() {
        let (mut state, handles) = state_with_masked_measurement(
            vec![dir_item("sub")],
            vec![entry("sub", 12_345)],
            "*.jpg",
        );

        FolderSizeController::handle_update(&mut state, finished(12_345));

        assert!(
            handles.cells.lock().unwrap().is_empty(),
            "a result with a mask must not be written to the size column"
        );
        assert!(
            handles.measured.lock().unwrap().is_empty(),
            "a result with a mask must not be put in the sort's comparison key either"
        );
        assert!(
            !state.ui.folder_size.as_ref().unwrap().running,
            "the calculation itself is finished even if it cannot be written to the column"
        );
    }

    // ─── Recording into the persistent cache (#1415) ────────────────────────

    fn cache_state(
        items: Vec<FileItem>,
        entries: Vec<FolderSizeEntry>,
    ) -> (
        WindowState,
        Arc<crate::application::folder_size_cache::FolderSizeCache>,
    ) {
        let (mut state, _handles) = state_with_measurement(items, entries);
        let cache = Arc::new(crate::application::folder_size_cache::FolderSizeCache::new());
        state.services.folder_size_cache = Some(cache.clone());
        (state, cache)
    }

    /// On completion, a folder target that is Ok and not partial is recorded in the cache. A file
    /// target is not recorded because it has no `cache_key`.
    #[test]
    fn finishing_records_into_the_cache() {
        let dir_target = target("sub", true);
        let file_target = target("a.txt", false);
        let (mut state, cache) = cache_state(
            vec![dir_item("sub"), file_item("a.txt", 10)],
            vec![
                FolderSizeEntry {
                    target: dir_target.clone(),
                    outcome: Ok(FolderSizeTotals {
                        bytes: 12_345,
                        files: 1,
                        ..Default::default()
                    }),
                },
                FolderSizeEntry {
                    target: file_target,
                    outcome: Ok(FolderSizeTotals {
                        bytes: 10,
                        files: 1,
                        ..Default::default()
                    }),
                },
            ],
        );

        FolderSizeController::handle_update(&mut state, finished(12_355));

        let key = dir_target.cache_key.as_deref().unwrap();
        assert_eq!(
            cache.lookup(key, None).map(|e| e.bytes),
            Some(12_345),
            "the folder target should be recorded"
        );
        assert_eq!(
            cache.snapshot().len(),
            1,
            "the file target (no cache_key) should not be recorded: {:?}",
            cache.snapshot()
        );
    }

    /// A result with a mask is not recorded in the cache either (for the same reason as the
    /// display).
    #[test]
    fn masked_result_is_not_cached() {
        let (mut state, cache) = cache_state(vec![dir_item("sub")], vec![entry("sub", 999)]);
        state.ui.folder_size.as_mut().unwrap().mask = Some("*.jpg".to_string());

        FolderSizeController::handle_update(&mut state, finished(999));

        assert!(cache.is_empty(), "a result with a mask must not be cached");
    }

    /// A partial result (with unreadable branches, etc.) is not recorded (`FolderSizeCache::record`
    /// itself rejects it).
    #[test]
    fn partial_result_is_not_cached() {
        let dir_target = target("sub", true);
        let (mut state, cache) = cache_state(
            vec![dir_item("sub")],
            vec![FolderSizeEntry {
                target: dir_target,
                outcome: Ok(FolderSizeTotals {
                    bytes: 999,
                    files: 1,
                    unreadable: 1,
                    ..Default::default()
                }),
            }],
        );

        FolderSizeController::handle_update(&mut state, finished(999));

        assert!(cache.is_empty(), "a partial result must not be cached");
    }

    /// It is recorded even if the tab differs (independent of the display (the size column)).
    #[test]
    fn a_result_for_another_tab_is_still_cached() {
        let dir_target = target("sub", true);
        let (mut state, cache) = cache_state(
            vec![dir_item("sub")],
            vec![FolderSizeEntry {
                target: dir_target.clone(),
                outcome: Ok(FolderSizeTotals {
                    bytes: 999,
                    files: 1,
                    ..Default::default()
                }),
            }],
        );
        state.ui.folder_size.as_mut().unwrap().view_id = ViewId(u64::MAX);

        FolderSizeController::handle_update(&mut state, finished(999));

        let key = dir_target.cache_key.as_deref().unwrap();
        assert_eq!(
            cache.lookup(key, None).map(|e| e.bytes),
            Some(999),
            "the calculation result itself should be recorded even for another tab"
        );
    }

    // ─── Applying the cache when a listing is settled (#1415) ───────────────

    /// The canonical URL when `item` is opened in `create_test_state`'s displayed folder (`C:\`).
    /// It is built with the same `canonical_url_of` as the production `apply_cached_sizes`.
    fn listing_key(item: &FileItem) -> String {
        let current =
            crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from(r"C:\"));
        crate::application::navigator::canonical_url_of(&current, &item.name, &item.path)
            .expect("a local folder row has a canonical URL")
    }

    fn secs(n: u64) -> std::time::SystemTime {
        std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(n)
    }

    /// Sets up the cache and then settles the listing (via `apply_items_to_pane`).
    fn list_with_cache(
        items: Vec<FileItem>,
        cache: Arc<FolderSizeCache>,
    ) -> (WindowState, MeasurementHandles) {
        let mut state = create_test_state();
        state.services.folder_size_cache = Some(cache);
        let handles = seed_list_with_viewport_observing_measurement(&mut state, items, 10);
        (state, handles)
    }

    fn totals(bytes: u64) -> FolderSizeTotals {
        FolderSizeTotals {
            bytes,
            files: 1,
            ..Default::default()
        }
    }

    /// When a listing is settled, the size column of a folder row held in the cache is written with
    /// `≈` **as coming from the cache**, and it is also put in the comparison key. It is not
    /// written to the measurement side (`cells`) — if it were, it would not be drawn lighter.
    #[test]
    fn completed_listing_applies_cached_sizes_as_stale() {
        let sub = dir_item("sub");
        let cache = Arc::new(FolderSizeCache::new());
        cache.record(&listing_key(&sub), totals(12_345), None, secs(1_000));

        let (_state, handles) = list_with_cache(vec![sub, file_item("a.txt", 10)], cache);

        let cached = handles.cached_cells.lock().unwrap();
        assert_eq!(
            cached.get(&(0, columns::SIZE)).map(String::as_str),
            Some("≈12,345"),
            "the cached value should be put in the folder row: {cached:?}"
        );
        assert!(
            !cached.contains_key(&(1, columns::SIZE)),
            "nothing is written to a file row: {cached:?}"
        );
        assert_eq!(*handles.measured.lock().unwrap(), vec![(0, 12_345)]);
        assert!(
            handles.cells.lock().unwrap().is_empty(),
            "a value from the cache must not be written as a measurement"
        );
    }

    /// If the row's mtime disagrees with the one at recording time, it is not applied (the entry is
    /// also discarded).
    #[test]
    fn cached_size_with_changed_mtime_is_not_applied() {
        let sub = FileItem::new(
            "sub".to_string(),
            PathBuf::from(r"C:\sub"),
            FileType::Directory,
            0,
            Some(secs(600)),
            0,
        );
        let cache = Arc::new(FolderSizeCache::new());
        cache.record(
            &listing_key(&sub),
            totals(12_345),
            Some(secs(500)),
            secs(1_000),
        );

        let (_state, handles) = list_with_cache(vec![sub], cache.clone());

        assert!(handles.cached_cells.lock().unwrap().is_empty());
        assert!(handles.measured.lock().unwrap().is_empty());
        assert!(
            cache.is_empty(),
            "the disagreeing entry should be discarded"
        );
    }

    /// It is also applied when an enumeration that landed on a hidden tab is settled (the inactive
    /// route of `handle_list_dir_complete`).
    #[test]
    fn hidden_tab_completion_applies_cached_sizes() {
        use crate::application::job_manager::ListDirCompletion;
        use crate::application::navigator::{NavKind, PreparedListing};
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::windows::window_state::DirectoryListingController;

        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let cache = Arc::new(FolderSizeCache::new());
        state.services.folder_size_cache = Some(cache.clone());

        // Built the same way as the existing hidden-tab test
        // (`handle_list_dir_complete_registers_a_settled_listing_that_lands_on_a_hidden_tab`).
        // The observation mock is plugged in only for the hidden tab.
        let hidden_path = VirtualPath::from_physical(PathBuf::from(r"C:\hidden"));
        let hidden = state.ui.pane_manager.panes[0].add_tab(hidden_path.clone());
        assert_ne!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            hidden,
            "precondition: the added tab is hidden"
        );
        let mock = crate::tests::mocks::ui_mock::MockListView::new();
        let cached_cells = mock.cached_cells.clone();
        let job = JobId::from_raw(1);
        {
            let tab = &mut state.ui.pane_manager.panes[0].tabs[hidden];
            tab.list_view = Some(Box::new(mock));
            tab.in_flight_listing = Some(job);
        }

        let sub = FileItem::new(
            "sub".to_string(),
            PathBuf::from(r"C:\hidden\sub"),
            FileType::Directory,
            0,
            Some(secs(500)),
            0,
        );
        let key =
            crate::application::navigator::canonical_url_of(&hidden_path, &sub.name, &sub.path)
                .expect("has a canonical URL");
        cache.record(&key, totals(777), Some(secs(500)), secs(1_000));
        // Also look at the launch of the background check (#2327). It is not started without
        // somewhere to post to, so set up a window that does not exist.
        state.ui.main_window = Some(windows::Win32::Foundation::HWND(std::ptr::dangling_mut()));

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            windows::Win32::Foundation::HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: hidden_path.clone(),
                result: Ok(PreparedListing {
                    path: hidden_path,
                    fs,
                    items: vec![sub],
                    kind: NavKind::Settle,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert_eq!(
            cached_cells
                .lock()
                .unwrap()
                .get(&(0, columns::SIZE))
                .map(String::as_str),
            Some("≈777"),
            "the cache should be applied when a hidden tab is settled too"
        );
        assert!(
            state.ui.pane_manager.panes[0].tabs[hidden]
                .folder_size_check_cancel
                .is_some(),
            "the background check should be started when a hidden tab is settled too (#2327)"
        );
    }

    // ─── Staleness check by a background stat (#2327) ───────────────────────

    /// A folder row with an mtime, in `create_test_state`'s displayed folder (`C:\`).
    fn dir_item_modified(name: &str, modified: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\{name}")),
            FileType::Directory,
            0,
            Some(secs(modified)),
            0,
        )
    }

    /// Puts `sub` (recorded mtime 500) in the cache, settles the listing, and returns the rows that
    /// hit in the restoration.
    fn listed_with_cached_sub() -> (
        WindowState,
        MeasurementHandles,
        Arc<FolderSizeCache>,
        Vec<CachedSizeHit>,
    ) {
        let sub = dir_item_modified("sub", 500);
        let cache = Arc::new(FolderSizeCache::new());
        cache.record(
            &listing_key(&sub),
            totals(12_345),
            Some(secs(500)),
            secs(1_000),
        );
        let (state, handles) = list_with_cache(vec![sub, file_item("a.txt", 10)], cache.clone());
        let current = state.ui.pane_manager.panes[0].get_current_path().clone();
        let hits = FolderSizeController::apply_cached_sizes(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .list_view
                .as_deref()
                .unwrap(),
            &current,
            &cache,
        );
        (state, handles, cache, hits)
    }

    fn checked(_state: &WindowState, stale: Vec<CachedSizeHit>) -> FolderSizeCheckResult {
        FolderSizeCheckResult { stale }
    }

    /// The rows that hit in the restoration come back, if local, with the real path and the record
    /// that was looked up (the input of the background check).
    #[test]
    fn cached_hits_carry_the_physical_path_and_the_entry() {
        let (_state, _handles, _cache, hits) = listed_with_cached_sub();

        assert_eq!(hits.len(), 1, "only the 1 folder row should hit");
        assert_eq!(hits[0].url, listing_key(&dir_item("sub")));
        assert_eq!(hits[0].physical.as_deref(), Some(Path::new(r"C:\sub")));
        assert_eq!(hits[0].entry.modified, Some(500));
    }

    /// Only a row whose directly stat-ed value disagrees with the record in seconds is stale. A row
    /// with the same second, a failed stat, no mtime in the record, or no real path is not
    /// concluded to be stale.
    #[test]
    fn stale_hits_detects_only_changed_mtimes() {
        let (_state, _handles, _cache, hits) = listed_with_cached_sub();
        let base = hits[0].clone();
        let with = |name: &str, physical: Option<&str>, modified: Option<u64>| {
            let mut hit = base.clone();
            hit.url = name.to_string();
            hit.physical = physical.map(PathBuf::from);
            hit.entry.modified = modified;
            hit
        };
        let input = vec![
            with("changed", Some(r"C:\changed"), Some(500)),
            with("same_second", Some(r"C:\same_second"), Some(500)),
            with("vanished", Some(r"C:\vanished"), Some(500)),
            with("no_mtime", Some(r"C:\changed"), None),
            with("no_path", None, Some(500)),
        ];
        let stat = |path: &Path| match path.to_str() {
            Some(r"C:\changed") => Some(secs(600)),
            Some(r"C:\same_second") => Some(secs(500) + std::time::Duration::from_millis(900)),
            _ => None,
        };

        let stale = stale_hits(input, &AtomicBool::new(false), stat);

        let names: Vec<&str> = stale.iter().map(|h| h.url.as_str()).collect();
        assert_eq!(names, vec!["changed"]);
    }

    /// Once canceled, the following rows are not stat-ed.
    #[test]
    fn stale_hits_stops_when_cancelled() {
        let (_state, _handles, _cache, hits) = listed_with_cached_sub();
        let cancel = AtomicBool::new(true);
        let stale = stale_hits(hits, &cancel, |_| {
            panic!("no stat may be performed after the cancel has been raised")
        });
        assert!(stale.is_empty());
    }

    /// A row found to be stale loses its `≈` display and comparison key, and also disappears from
    /// the cache.
    #[test]
    fn checked_result_clears_the_stale_row() {
        let (mut state, handles, cache, hits) = listed_with_cached_sub();
        let before = state.ui.pane_manager.panes[0].active_tab().sort_generation;
        let result = checked(&state, hits);

        FolderSizeController::handle_stale_checked(&mut state, result);

        assert!(
            !handles
                .cached_cells
                .lock()
                .unwrap()
                .contains_key(&(0, columns::SIZE)),
            "the `≈` display should be removed"
        );
        assert!(
            handles.measured.lock().unwrap().is_empty(),
            "the comparison key should be removed too"
        );
        assert!(cache.is_empty(), "the cache entry should disappear too");
        assert_ne!(
            state.ui.pane_manager.panes[0].active_tab().sort_generation,
            before,
            "the generation should be advanced to make the in-flight background sort be discarded"
        );
    }

    /// The display of **another tab** that shows the same record with `≈` is also removed (PR#2332
    /// review P2). The parent's watcher does not receive this change, so if only the tab that
    /// issued the check were cleared, the other tabs would keep the old value until re-enumeration.
    #[test]
    fn checked_result_clears_other_tabs_showing_the_same_entry() {
        let (mut state, first, _cache, hits) = listed_with_cached_sub();
        // Settle a second tab that opened the same location (the first becomes a hidden tab).
        let path = state.ui.pane_manager.panes[0].get_current_path().clone();
        let second_tab = state.ui.pane_manager.panes[0].add_tab(path);
        state.ui.pane_manager.panes[0].set_active_tab_index(second_tab);
        let second = seed_list_with_viewport_observing_measurement(
            &mut state,
            vec![dir_item_modified("sub", 500), file_item("a.txt", 10)],
            10,
        );
        assert!(
            second
                .cached_cells
                .lock()
                .unwrap()
                .contains_key(&(0, columns::SIZE)),
            "precondition: the second is also restored with `≈`"
        );
        let result = checked(&state, hits);

        FolderSizeController::handle_stale_checked(&mut state, result);

        for (label, handles) in [("hidden first tab", &first), ("active second tab", &second)] {
            assert!(
                !handles
                    .cached_cells
                    .lock()
                    .unwrap()
                    .contains_key(&(0, columns::SIZE)),
                "the `≈` of the {label} should be removed too"
            );
            assert!(
                handles.measured.lock().unwrap().is_empty(),
                "the comparison key of the {label} should be removed too"
            );
        }
    }

    /// If it was re-measured during the check and became a new record, neither the cache nor the
    /// view is touched.
    #[test]
    fn checked_result_keeps_a_rerecorded_entry() {
        let (mut state, handles, cache, hits) = listed_with_cached_sub();
        let url = hits[0].url.clone();
        cache.record(&url, totals(99), Some(secs(700)), secs(2_000));
        let result = checked(&state, hits);

        FolderSizeController::handle_stale_checked(&mut state, result);

        assert_eq!(
            cache.lookup(&url, None).map(|e| e.bytes),
            Some(99),
            "a re-measured record must not be erased by an old check"
        );
        assert!(
            handles
                .cached_cells
                .lock()
                .unwrap()
                .contains_key(&(0, columns::SIZE)),
            "the display is not removed by the check result of a record that is not the live one"
        );
    }

    /// If removing changed the order, the resolution layer is seeded again (the same cleanup as
    /// #1426).
    #[test]
    fn checked_result_reseeds_when_reordered() {
        use crate::application::roles_updater::RoleKind;
        use crate::presentation::windows::window_state::pane_test_support::in_flight_job;

        let (mut state, handles, _cache, hits) = listed_with_cached_sub();
        *handles.reorder.lock().unwrap() = true;
        let before = in_flight_job(&state, 0, RoleKind::Icon);
        let result = checked(&state, hits);

        FolderSizeController::handle_stale_checked(&mut state, result);

        assert_ne!(
            in_flight_job(&state, 0, RoleKind::Icon),
            before,
            "the resolution layer was not resubmitted although the display order changed"
        );
    }

    /// A row whose record is already gone (another pane's check or the watcher removed it first)
    /// also loses its `≈`. If it were left, a value known to be stale would stay until the next
    /// re-enumeration.
    #[test]
    fn checked_result_clears_a_row_whose_entry_is_already_gone() {
        let (mut state, handles, cache, hits) = listed_with_cached_sub();
        assert!(
            cache.invalidate_if_unchanged(&hits[0].url, &hits[0].entry),
            "precondition: another check removed it first"
        );
        let result = checked(&state, hits);

        FolderSizeController::handle_stale_checked(&mut state, result);

        assert!(
            !handles
                .cached_cells
                .lock()
                .unwrap()
                .contains_key(&(0, columns::SIZE)),
            "the `≈` should be removed even if the record is already gone"
        );
    }

    /// A row is looked up by the location key, not by name. Even with the same name, it is not
    /// removed by the check result of a different location (`pinned://` / `search://` line up
    /// same-named folders from different locations).
    #[test]
    fn checked_result_matches_rows_by_location_not_name() {
        let (mut state, handles, cache, hits) = listed_with_cached_sub();
        let mut elsewhere = hits[0].clone();
        elsewhere.url =
            crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from(r"D:\other\sub"))
                .to_canonical_url();
        elsewhere.physical = Some(PathBuf::from(r"D:\other\sub"));
        let result = checked(&state, vec![elsewhere]);

        FolderSizeController::handle_stale_checked(&mut state, result);

        assert!(
            handles
                .cached_cells
                .lock()
                .unwrap()
                .contains_key(&(0, columns::SIZE)),
            "the `≈` of `C:\\sub` must not be removed by the result of a different location with the same name"
        );
        assert!(
            cache.lookup(&hits[0].url, None).is_some(),
            "the record of `C:\\sub` should remain too"
        );
    }

    /// Settling an enumeration starts a background check (the cancel mark is replaced), and the
    /// next settling stops the previous check. The route is the settling of the active tab
    /// (`apply_items_to_pane`).
    #[test]
    fn listing_completion_starts_the_check_and_cancels_the_previous_one() {
        let (mut state, _handles, cache, _hits) = listed_with_cached_sub();
        // It is not started without somewhere to post to, so set up a window that does not exist
        // (the stat fails and nothing is posted).
        state.ui.main_window = Some(windows::Win32::Foundation::HWND(std::ptr::dangling_mut()));
        let items = || vec![dir_item_modified("sub", 500), file_item("a.txt", 10)];

        crate::presentation::windows::window_state::DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            items(),
            None,
            true,
        )
        .unwrap();
        let first = state.ui.pane_manager.panes[0]
            .active_tab()
            .folder_size_check_cancel
            .clone()
            .expect("a check should be started if there are rows that hit the cache");
        assert!(!first.load(Ordering::Relaxed));
        assert!(!cache.is_empty(), "precondition: the record remains");

        crate::presentation::windows::window_state::DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            items(),
            None,
            true,
        )
        .unwrap();
        assert!(
            first.load(Ordering::Relaxed),
            "the next settling should stop the previous check"
        );
        let second = state.ui.pane_manager.panes[0]
            .active_tab()
            .folder_size_check_cancel
            .clone()
            .expect("a new check should be started");
        assert!(!Arc::ptr_eq(&first, &second));
    }

    /// The check of a closed tab is stopped.
    #[test]
    fn dropping_the_tab_cancels_its_check() {
        let (mut state, _handles, _cache, _hits) = listed_with_cached_sub();
        let cancel = Arc::new(AtomicBool::new(false));
        let path = state.ui.pane_manager.panes[0].get_current_path().clone();
        let extra = state.ui.pane_manager.panes[0].add_tab(path);
        state.ui.pane_manager.panes[0].tabs[extra].folder_size_check_cancel = Some(cancel.clone());

        drop(state.ui.pane_manager.panes[0].tabs.remove(extra));

        assert!(cancel.load(Ordering::Relaxed));
    }

    // ─── Reflection in the sort (#1426) ─────────────────────────────────────
    //
    // The correctness of the sort itself is the job of the tests on the `FileItemModel::
    // set_measured_sizes` side (the mock has no model, so asserting the order here would stay green
    // even with the implementation broken). What is pinned here is the wiring — **what is passed,
    // with which key, and to which route**.

    /// On completion, the byte count is also put on the measured row's **comparison key**. The
    /// display string alone cannot be sorted.
    #[test]
    fn finishing_puts_the_measured_bytes_on_the_sort_key() {
        let (mut state, handles) = state_with_measurement(
            vec![dir_item("sub"), file_item("a.txt", 10)],
            vec![entry("sub", 12_345)],
        );

        FolderSizeController::handle_update(&mut state, finished(12_345));

        assert_eq!(
            *handles.measured.lock().unwrap(),
            vec![(0, 12_345)],
            "the byte count, not the formatted string, should be passed to the measured folder's stable ID"
        );
    }

    /// The reflection invalidates an in-flight background sort (#540 route B). That job sorted with
    /// **a snapshot of the keys from before the calculation**, and if the generation were left as
    /// is, an order that does not reflect the calculation would be laid over the model (the same
    /// treatment as `ViewSettingsController::apply_natural_sort`).
    #[test]
    fn finishing_invalidates_in_flight_background_sorts() {
        let (mut state, _handles) =
            state_with_measurement(vec![dir_item("sub")], vec![entry("sub", 999)]);
        let job = JobId::from_raw(42);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_sort = Some(job);
        let before = state.ui.pane_manager.panes[0].active_tab().sort_generation;

        FolderSizeController::handle_update(&mut state, finished(999));

        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert_ne!(
            tab.sort_generation, before,
            "the generation did not advance (an order with the old keys would be laid over)"
        );
        assert_eq!(
            tab.in_flight_sort,
            Some(job),
            "the request itself is not discarded (it is redone synchronously due to the mismatch)"
        );
    }

    /// Nothing is done for a result that ties to no row (the target vanished during the scan,
    /// etc.). Advancing the generation unconditionally would drop an in-flight background sort to a
    /// synchronous one for no reason.
    #[test]
    fn a_measurement_that_matches_no_row_changes_nothing() {
        let (mut state, handles) =
            state_with_measurement(vec![dir_item("sub")], vec![entry("gone", 999)]);
        let before = state.ui.pane_manager.panes[0].active_tab().sort_generation;

        FolderSizeController::handle_update(&mut state, finished(999));

        assert!(handles.measured.lock().unwrap().is_empty());
        assert!(handles.cells.lock().unwrap().is_empty());
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab().sort_generation,
            before
        );
    }

    /// If the reflection moved rows (i.e. the list was sorted by the size column), the resolution
    /// layer's order is re-taken too. If it were not, the rows on screen and the resolution targets
    /// of Icon / thumbnail would drift apart (the same cleanup as `apply_sort_sync` of #540).
    #[test]
    fn a_reordering_measurement_reseeds_the_role_resolver() {
        use crate::application::roles_updater::RoleKind;
        use crate::presentation::windows::window_state::pane_test_support::in_flight_job;

        let (mut state, handles) =
            state_with_measurement(vec![dir_item("sub")], vec![entry("sub", 999)]);
        *handles.reorder.lock().unwrap() = true;
        let before = in_flight_job(&state, 0, RoleKind::Icon);

        FolderSizeController::handle_update(&mut state, finished(999));

        assert_ne!(
            in_flight_job(&state, 0, RoleKind::Icon),
            before,
            "the resolution layer was not resubmitted although the display order changed"
        );
    }

    /// For a role under which rows do not move (the name column, etc.), the resolution layer is
    /// left alone. If it were touched, the icons and thumbnails of the visible rows would be
    /// resolved again at every calculation.
    #[test]
    fn a_measurement_without_reordering_leaves_the_role_resolver_alone() {
        use crate::application::roles_updater::RoleKind;
        use crate::presentation::windows::window_state::pane_test_support::in_flight_job;

        let (mut state, _handles) =
            state_with_measurement(vec![dir_item("sub")], vec![entry("sub", 999)]);
        let before = in_flight_job(&state, 0, RoleKind::Icon);

        FolderSizeController::handle_update(&mut state, finished(999));

        assert_eq!(in_flight_job(&state, 0, RoleKind::Icon), before);
    }

    /// Nothing is written for a target that could not be read. Writing `0` would look like an
    /// "empty folder", and the fact that it could not be read would vanish from the display.
    #[test]
    fn an_unreadable_target_gets_no_cell_text() {
        let failed = FolderSizeEntry {
            target: target("sub", true),
            outcome: Err("access denied".into()),
        };
        let (mut state, handles) = state_with_measurement(vec![dir_item("sub")], vec![failed]);

        FolderSizeController::handle_update(&mut state, finished(0));

        assert!(
            handles.cells.lock().unwrap().is_empty(),
            "the cell of a target that could not be read should stay empty"
        );
        assert!(
            handles.measured.lock().unwrap().is_empty(),
            "a target that could not be read is not put in the sort's comparison key either (it would line up at the 0-byte position)"
        );
    }

    /// If a different tab from the one at submission is being viewed, nothing is put in the column.
    /// Doing so would write numbers into the rows of **another tab of the same pane** (a tab switch
    /// is not a target of the navigation side's cancellation, so this really happens).
    #[test]
    fn a_result_for_another_tab_does_not_touch_the_column() {
        let (mut state, handles) =
            state_with_measurement(vec![dir_item("sub")], vec![entry("sub", 999)]);
        // Create the situation where it switched to another tab before completion.
        state.ui.folder_size.as_mut().unwrap().view_id = ViewId(u64::MAX);

        FolderSizeController::handle_update(&mut state, finished(999));

        assert!(
            handles.cells.lock().unwrap().is_empty(),
            "must not write to the rows of another tab"
        );
        assert!(
            handles.measured.lock().unwrap().is_empty(),
            "must not change the order of another tab with the calculation result"
        );
        assert!(
            !state.ui.folder_size.as_ref().unwrap().running,
            "the calculation itself is finished even if it could not be put in the column"
        );
    }

    /// The notification of an old request is dropped. If it were not, the previous numbers would
    /// overwrite the display of the new calculation started by pressing again.
    #[test]
    fn an_update_from_a_stale_job_is_ignored() {
        let (mut state, _cells) =
            state_with_measurement(vec![dir_item("sub")], vec![entry("sub", 10)]);

        FolderSizeController::handle_update(
            &mut state,
            FolderSizeUpdate {
                job_id: JobId::from_raw(2),
                totals: FolderSizeTotals {
                    bytes: 999,
                    ..Default::default()
                },
                phase: FolderSizePhase::Finished,
            },
        );

        let current = state
            .ui
            .folder_size
            .as_ref()
            .expect("the in-flight should remain");
        assert_eq!(
            current.totals.bytes, 0,
            "the numbers must not move on an old notification"
        );
        assert!(
            current.running,
            "must not be treated as finished by an old notification"
        );
    }

    /// An interruption removes the display along with it. Leaving the total so far would leave a
    /// number smaller than the actual one sitting there as if it were the final value.
    #[test]
    fn cancellation_clears_the_display() {
        let (mut state, _cells) =
            state_with_measurement(vec![dir_item("sub")], vec![entry("sub", 10)]);

        FolderSizeController::handle_update(
            &mut state,
            FolderSizeUpdate {
                job_id: JobId::from_raw(1),
                totals: FolderSizeTotals {
                    bytes: 10,
                    ..Default::default()
                },
                phase: FolderSizePhase::Cancelled,
            },
        );

        assert!(state.ui.folder_size.is_none());
    }

    // ─── Discard on navigation (wiring; on the `NavigationController::request_navigation` side)
    // ───
    //
    // The tests above are about the behavior of `FolderSizeController` alone, and whether "discard
    // on navigating" is **wired** to the single entry point of navigation is a separate matter
    // (#708). If this is missing, the previous location's total stays at the destination as "the
    // number of the location one is now in". Of the same type as
    // `navigation_cancels_pending_shortcut_resolution` of #1054.

    /// Creates a state that holds a calculation in progress and its in-flight `JobId` (the scan is
    /// not actually run).
    fn state_with_pending_measurement() -> (WindowState, JobId) {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state_with_fs, enable_role_resolve_jobs,
        };

        let fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![
            "C:\\",
            "C:\\elsewhere",
        ]));
        let mut state = create_test_state_with_fs(fs);
        // Without a `JobManager`, navigation returns before submitting the enumeration, so it does
        // not reach the discard wiring (without this the test would "pass straight through and stay
        // green").
        enable_role_resolve_jobs(&mut state);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let job_id = JobId::from_raw(7);
        state.ui.folder_size = Some(FolderSizeState {
            job_id,
            pane_index: 0,
            view_id,
            collected: Arc::new(Mutex::new(Vec::new())),
            totals: FolderSizeTotals {
                bytes: 4_096,
                ..Default::default()
            },
            running: true,
            mask: None,
            on_disk: false,
        });
        (state, job_id)
    }

    fn null_window() -> windows::Win32::Foundation::HWND {
        windows::Win32::Foundation::HWND(std::ptr::null_mut())
    }

    /// When navigating to another location, both the calculation and the display are discarded. If
    /// they remained, the previous location's total would look like the number of the location one
    /// is now in.
    #[test]
    fn navigation_discards_the_measurement() {
        let (mut state, _job_id) = state_with_pending_measurement();

        super::super::NavigationController::navigate_to_path(
            &mut state,
            null_window(),
            0,
            crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from("C:\\elsewhere")),
            None,
        );

        assert!(
            state.ui.folder_size.is_none(),
            "the calculation result should be discarded on navigating"
        );
    }

    /// It is kept on a re-enumeration of the same path (`NavKind::Replace`, i.e. `F5`, the
    /// completion of a file operation, a refresh from the watcher). Discarding here would make
    /// **the numbers vanish merely because a background automatic refresh ran**.
    #[test]
    fn a_same_path_refresh_keeps_the_measurement() {
        let (mut state, job_id) = state_with_pending_measurement();

        let _ = super::super::NavigationController::refresh_pane(&mut state, 0, None);

        let current = state
            .ui
            .folder_size
            .as_ref()
            .expect("must not be discarded by a re-enumeration of the same path");
        assert_eq!(current.job_id, job_id);
        assert_eq!(current.totals.bytes, 4_096);
    }

    /// It is discarded **only when the pane it was submitted from navigates**. Discarding without
    /// looking at the pane would make a calculation in progress vanish merely by moving another
    /// pane (the same treatment as #1106 / #1087).
    #[test]
    fn other_panes_navigation_keeps_the_measurement() {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let (mut state, job_id) = state_with_pending_measurement();
        push_second_pane(&mut state);

        super::super::NavigationController::navigate_to_path(
            &mut state,
            null_window(),
            1,
            crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from("C:\\elsewhere")),
            None,
        );

        assert_eq!(
            state.ui.folder_size.as_ref().map(|f| f.job_id),
            Some(job_id),
            "must not discard the submitting pane's calculation on another pane's navigation"
        );
    }

    /// While scanning, the progress is taken in and it is not treated as finished (the basis of the
    /// status bar's "Folder size calculating..." display).
    #[test]
    fn a_running_update_advances_the_total_without_finishing() {
        let (mut state, _cells) =
            state_with_measurement(vec![dir_item("sub")], vec![entry("sub", 10)]);

        FolderSizeController::handle_update(
            &mut state,
            FolderSizeUpdate {
                job_id: JobId::from_raw(1),
                totals: FolderSizeTotals {
                    bytes: 4_096,
                    ..Default::default()
                },
                phase: FolderSizePhase::Running,
            },
        );

        let current = state.ui.folder_size.as_ref().unwrap();
        assert_eq!(current.totals.bytes, 4_096);
        assert!(current.running);
    }

    // ---- collect_targets (#2184. Of the same type as #2181's FilePropertiesController) ----

    /// Creates a state where the pane's file system and `services.file_system` are **different
    /// things**. The return value is `(state, the local file system)`.
    ///
    /// `create_test_state_with_fs` sets the same mock in both, so as it is, a regression that
    /// returns the fixed local one (the shape of #1123) would slip through the test.
    fn state_with_distinct_local_fs(
        pane_fs: Arc<crate::tests::mocks::MockFileSystem>,
    ) -> (WindowState, Arc<crate::tests::mocks::MockFileSystem>) {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        let mut state = create_test_state_with_fs(pane_fs);
        let local_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]));
        state.services.file_system = local_fs.clone();
        (state, local_fs)
    }

    /// Plugs in a list view holding only the 1 given item and puts the cursor on that row.
    fn focus_single_item(state: &mut WindowState, item: FileItem) {
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        mock_lv.set_model(Box::new(
            crate::application::item_model::FileItemModel::new(vec![item]),
        ));
        mock_lv.selected_index.lock().unwrap().replace(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(mock_lv);
    }

    /// Sets up an in-flight (`job_id = 7`) while leaving `job_manager: None`. If `start` is in
    /// range and has a target, `cancel_in_flight` takes it, and since nothing is resubmitted
    /// without a JobManager, `folder_size` becomes `None` — the observation point that tells the
    /// out-of-range early return from "passing straight through".
    fn state_with_in_flight_without_job_manager() -> (WindowState, JobId) {
        let pane_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![r"C:\sub"]));
        let (mut state, _local_fs) = state_with_distinct_local_fs(pane_fs);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let job_id = JobId::from_raw(7);
        state.ui.folder_size = Some(FolderSizeState {
            job_id,
            pane_index: 0,
            view_id,
            collected: Arc::new(Mutex::new(Vec::new())),
            totals: FolderSizeTotals::default(),
            running: true,
            mask: None,
            on_disk: false,
        });
        assert!(state.services.job_manager.is_none());
        (state, job_id)
    }

    /// An out-of-range `pane_index` gives `None` (back when it was looked up by indexing, it
    /// panicked with index out of bounds).
    #[test]
    fn collect_targets_is_none_for_an_out_of_range_pane() {
        let pane_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![r"C:\sub"]));
        let (mut state, _local_fs) = state_with_distinct_local_fs(pane_fs);
        focus_single_item(&mut state, dir_item("sub"));
        assert_eq!(state.ui.pane_manager.panes.len(), 1);

        assert!(FolderSizeController::collect_targets(&state, 1).is_none());
    }

    /// The `Some` side is as before — that pane's current file system and the selected items (the
    /// focus-row fallback).
    #[test]
    fn collect_targets_keeps_the_pane_fs_and_targets() {
        let pane_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![r"C:\sub"]));
        let (mut state, local_fs) = state_with_distinct_local_fs(pane_fs.clone());
        focus_single_item(&mut state, dir_item("sub"));

        let (got_fs, targets) =
            FolderSizeController::collect_targets(&state, 0).expect("an in-range pane is Some");

        assert!(
            std::ptr::addr_eq(Arc::as_ptr(&got_fs), Arc::as_ptr(&pane_fs)),
            "it must return the pane's current file system"
        );
        assert!(
            !std::ptr::addr_eq(Arc::as_ptr(&got_fs), Arc::as_ptr(&local_fs)),
            "must not return services.file_system (the fixed local one)"
        );
        assert_eq!(
            targets
                .iter()
                .map(|t| (t.name.as_str(), t.is_dir))
                .collect::<Vec<_>>(),
            vec![("sub", true)]
        );
    }

    /// The caller folds `None` into "no target" — it does not touch the in-flight calculation
    /// either. Back when it was looked up by indexing, the whole entry point panicked.
    #[test]
    fn start_with_an_out_of_range_pane_leaves_the_in_flight_measurement_alone() {
        let (mut state, job_id) = state_with_in_flight_without_job_manager();
        focus_single_item(&mut state, dir_item("sub"));

        FolderSizeController::start(&mut state, 1);

        assert_eq!(
            state.ui.folder_size.as_ref().map(|f| f.job_id),
            Some(job_id),
            "an out-of-range pane does not reach cancel_in_flight"
        );
    }

    /// Control: if in range and there is a target, the in-flight is taken (without a JobManager it
    /// is not resubmitted and ends as `None`). Unless this passes, the test above would stay green
    /// even when "passing straight through".
    #[test]
    fn start_within_range_takes_the_in_flight_measurement() {
        let (mut state, _job_id) = state_with_in_flight_without_job_manager();
        focus_single_item(&mut state, dir_item("sub"));

        FolderSizeController::start(&mut state, 0);

        assert!(state.ui.folder_size.is_none());
    }

    /// Sets up a state with a JobManager and a target, and returns `on_disk` after `run` has
    /// started the calculation.
    fn on_disk_after_start(run: impl FnOnce(&mut WindowState)) -> bool {
        let pane_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![r"C:\sub"]));
        let (mut state, _local_fs) = state_with_distinct_local_fs(pane_fs);
        super::super::pane_test_support::enable_role_resolve_jobs(&mut state);
        focus_single_item(&mut state, dir_item("sub"));

        run(&mut state);

        state
            .ui
            .folder_size
            .as_ref()
            .expect("the calculation should start if there is a JobManager and a target")
            .on_disk
    }

    /// "Calculate Usage on Disk" (#1481) leaves in the state a mark that it also finds the
    /// allocated size, and the normal calculation does not. Whether the status bar adds the
    /// allocated size is decided by this mark alone.
    #[test]
    fn start_on_disk_marks_the_state_and_start_does_not() {
        assert!(on_disk_after_start(
            |s| FolderSizeController::start_on_disk(s, 0)
        ));
        assert!(!on_disk_after_start(|s| FolderSizeController::start(s, 0)));
    }

    /// Even on the completion of the on-disk mode, what is recorded in the cache is the logical
    /// value (`bytes`). Mixing in the allocated value would make the next `≈` display differ from
    /// the size column's value.
    #[test]
    fn on_disk_finish_still_records_the_logical_size() {
        let dir_target = target("sub", true);
        let (mut state, cache) = cache_state(
            vec![dir_item("sub")],
            vec![FolderSizeEntry {
                target: dir_target.clone(),
                outcome: Ok(FolderSizeTotals {
                    bytes: 12_345,
                    files: 1,
                    allocated: 4_096,
                    ..Default::default()
                }),
            }],
        );
        state.ui.folder_size.as_mut().unwrap().on_disk = true;

        FolderSizeController::handle_update(&mut state, finished(12_345));

        let key = dir_target.cache_key.as_deref().unwrap();
        assert_eq!(cache.lookup(key, None).map(|e| e.bytes), Some(12_345));
    }

    // ---- scope_mask (#2229) ----

    /// A `ConfigStore` that returns a fixed `AppConfig` (the same style as the tests of
    /// `omnibar_controller`).
    struct FixedConfigStore(crate::domain::config::AppConfig);

    impl crate::domain::config::ConfigStore for FixedConfigStore {
        fn load(&self) -> crate::domain::config::AppConfig {
            self.0.clone()
        }
        fn save(
            &self,
            _config: &crate::domain::config::AppConfig,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    /// With the setting on and the filter held, `scope_mask` is `Some`.
    #[test]
    fn scope_mask_is_some_when_enabled_and_held() {
        let pane_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![r"C:\sub"]));
        let (mut state, _local_fs) = state_with_distinct_local_fs(pane_fs);
        state.ui.pane_manager.panes[0].active_tab_mut().held_filter = Some("*.txt".to_string());
        state.services.config_repository = Some(Arc::new(FixedConfigStore(
            crate::domain::config::AppConfig {
                filter: Some(crate::domain::config::FilterConfig {
                    clear_on_go_up: None,
                    hide_patterns: None,
                    held_scopes_operations: Some(true),
                }),
                ..Default::default()
            },
        )));

        assert_eq!(
            FolderSizeController::scope_mask(&state),
            Some("*.txt".to_string())
        );
    }

    /// With the setting off, `scope_mask` is `None` even while the filter is held.
    #[test]
    fn scope_mask_is_none_when_disabled() {
        let pane_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![r"C:\sub"]));
        let (mut state, _local_fs) = state_with_distinct_local_fs(pane_fs);
        state.ui.pane_manager.panes[0].active_tab_mut().held_filter = Some("*.txt".to_string());
        state.services.config_repository = Some(Arc::new(FixedConfigStore(
            crate::domain::config::AppConfig {
                filter: Some(crate::domain::config::FilterConfig {
                    clear_on_go_up: None,
                    hide_patterns: None,
                    held_scopes_operations: Some(false),
                }),
                ..Default::default()
            },
        )));

        assert_eq!(FolderSizeController::scope_mask(&state), None);
    }
}
