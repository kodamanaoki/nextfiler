//! A full scan for sorting by the metadata columns (#1385).
//!
//! Resolution of only the visible range (the route where `RolesController` submits
//! `RoleKind::Metadata`) leaves rows outside the screen without values, so they cannot be ordered
//! (the same goes for grouping and for an immediate filter with a metadata condition; #2570 /
//! #2572). When any of the sort specification, the group-by role or the immediate filter reads
//! metadata, the not-yet-scanned files of the displayed folder are all read in the background by a
//! `MetadataScanJob` (Concurrent lane), and **only once on completion** the result is received via
//! [`AppMessage::MetadataScanned`] and distributed to both the comparison keys and the cell
//! display. It is not distributed in small pieces midway so that the list does not keep reordering
//! during the scan.
//!
//! The same scan is used when a pattern mark (#2578) reads a metadata condition. If the displayed
//! rows contain not-yet-scanned files, a wait is placed in `Tab.pending_metadata_mark` and a scan
//! is started, and [`MetadataSortController::apply_pending_mark`] applies it **only once, on the
//! completion of the full scan issued after the wait was placed** (anything unscanned at that
//! point is a non-match). The wait is not discarded on a re-listing of the same folder, but is
//! discarded when the location changes.
//!
//! While a tag auto-assignment rule (#2578) has a metadata condition, it is also a demand for a
//! scan. This is because the badges and the "Tags" column are evaluated with the **already-scanned
//! values** of the list model (unscanned is a non-match). However, when the tag rule is the only
//! demand, only the files that fall under that rule's location (`under`) are targeted
//! (`TagState::metadata_rules_apply_to`, with the same `scope_witness` that `tags_for` uses) —
//! merely opening a folder outside the location does not read them. Editing a rule
//! (`TagController::persist_and_refresh`) and applying the theme/settings where the tag feature's
//! enabled mark is settled (`LayoutController::ensure_tag_rule_scans`; the listing of tabs
//! restored at startup completes before this) also join as entries. On completion, the list is
//! repainted even if the order does not change (because badges look up values when a row is
//! drawn).
//!
//! The only thing that starts a scan is [`MetadataSortController::ensure_metadata_scan`], and its
//! entries are a sort request (`ViewSettingsController::request_sort`), the group-by setting
//! (`ViewSettingsController::set_group_role`), listing completion (when the saved sort or group-by
//! role is metadata), after a batch of watcher differences, and a change of the immediate filter
//! (#2572) — four places in `OmnibarController`: `on_query_changed`, release of the hold,
//! `deactivate_inner` and `apply_held_filter` — the wait of a pattern mark (`mark_or_defer` of
//! `OmnibarController`, #2578), and the editing of tag rules
//! (`TagController::persist_and_refresh`, #2578). While the filter has a metadata condition, it
//! hides not-yet-scanned items until the scan is done (the placeholder is "Reading metadata…"),
//! and matching items appear through `set_item_metadata` on completion. It is not called from
//! intermediate batches of streaming (#533: values are not applied to a model midway through
//! listing).
//!
//! When none of the sort, grouping, filter, mark wait or tag rules is on metadata (such as when
//! the user returned to something other than metadata), the same entry cancels the in-flight scan
//! — whichever entry it comes from, it is consistent: "if metadata is not needed to order, to
//! group or to narrow, no scan is needed".
//!
//! On the route where the list's model is replaced by a different one
//! (`ListViewOperation::set_model`), the in-flight scan must always be discarded with
//! [`MetadataSortController::cancel_slot`] — the stable IDs of the result belong to the model the
//! scan was submitted for, and in the new model they point to different items.
//!
//! [`AppMessage::MetadataScanned`]: crate::presentation::windows::main_window::app_message::AppMessage::MetadataScanned

use super::roles_controller::{apply_metadata_cells, build_role_item};
use super::{StatusUiController, WindowState};
use crate::application::item_model::SortRole;
use crate::application::job_manager::{
    JobId, JobManager, MetadataScanCompletion, MetadataScanTarget,
};
use crate::application::mark_pattern::MarkPatternSpec;
use crate::application::roles_updater::ViewId;
use crate::presentation::windows::window_state::RolesController;
use std::collections::{HashMap, HashSet};

pub struct MetadataSortController;

impl MetadataSortController {
    /// Cancels the in-flight scan in `slot` (`Tab.metadata_scan`) and empties it.
    ///
    /// So that it can be called while a pane is mutably borrowed, it takes that field and the
    /// `JobManager` rather than the `Tab` (`state.services` and `state.ui` are separate fields, so
    /// they can be borrowed at the same time).
    pub(crate) fn cancel_slot(slot: &mut Option<JobId>, job_manager: Option<&JobManager>) {
        if let Some(job_id) = slot.take()
            && let Some(jm) = job_manager
        {
            jm.request_cancel(job_id);
        }
    }

    /// Cancels the in-flight scan of the tab at `(pane_index, tab_index)`.
    pub(crate) fn cancel_for_tab(state: &mut WindowState, pane_index: usize, tab_index: usize) {
        let jm = state.services.job_manager.as_ref();
        if let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)
            .and_then(|p| p.tabs.get_mut(tab_index))
        {
            // Do not discard the pending pattern mark (#2578). It is carried across a re-listing
            // of the same folder (the replacement of a hidden tab also passes through here) and
            // applied by the scan at completion. If the location changes, the location check in
            // `ensure_metadata_scan` / `apply_pending_mark` discards it.
            Self::cancel_slot(&mut tab.metadata_scan, jm);
        }
    }

    /// Cancels the in-flight scan of the tab that has `view_id`. For the routes that close a
    /// tab/pane. Does nothing if the tab has already been removed (`handle_scanned` discards the
    /// result because the view_id is unknown).
    pub(crate) fn cancel_for_view(state: &mut WindowState, view_id: ViewId) {
        let jm = state.services.job_manager.as_ref();
        if let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .iter_mut()
            .flat_map(|p| p.tabs.iter_mut())
            .find(|t| t.view_id == view_id)
        {
            Self::cancel_slot(&mut tab.metadata_scan, jm);
            tab.pending_metadata_mark = None;
        }
    }

    /// When the list of the tab at `(pane_index, tab_index)` **should be ordered by metadata** but
    /// the values are not all there, submits the not-yet-scanned files to a full scan.
    ///
    /// It submits only when any of the sort specification (primary or secondary key), the group-by
    /// role, the immediate filter, the pending pattern mark (#2578) and the tag rules with a
    /// metadata condition (#2578; in this case only the files that fall under the location) reads
    /// metadata, there are not-yet-scanned rows, and that tab has no in-flight scan. If none needs
    /// metadata, the in-flight scan is canceled. It does not submit during a streaming listing.
    ///
    /// **The catcher for the pending pattern mark (#2578) is also placed in this one spot.** If a
    /// wait remains although there is neither a scan nor a streaming listing (zero unscanned
    /// items, or zero readable targets so that no scan was issued), it is applied with the values
    /// available now and consumed. If the wait were left without a scan being issued, a stale
    /// operation would hit new files when files are added later (e.g. when the folder became empty
    /// through a re-listing of the same folder; PR#2616 review). All entries (listing completion,
    /// watcher differences, scan completion and mark confirmation) pass through here, so a
    /// catcher is not placed per route.
    pub(crate) fn ensure_metadata_scan(
        state: &mut WindowState,
        pane_index: usize,
        tab_index: usize,
    ) {
        Self::submit_scan_if_needed(state, pane_index, tab_index);
        let idle_with_pending = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| p.tabs.get(tab_index))
            .is_some_and(|tab| {
                tab.pending_metadata_mark.is_some()
                    && tab.metadata_scan.is_none()
                    && tab.streaming_listing.is_none()
            });
        if idle_with_pending {
            Self::apply_pending_mark(state, pane_index, tab_index);
        }
    }

    /// The body of [`ensure_metadata_scan`](Self::ensure_metadata_scan) (submitting and canceling
    /// the scan).
    fn submit_scan_if_needed(state: &mut WindowState, pane_index: usize, tab_index: usize) {
        // A pending mark (#2578) placed at a different location is discarded before it is counted
        // as demand.
        Self::drop_stale_pending_mark(state, pane_index, tab_index);
        let Some(jm) = state.services.job_manager.as_ref() else {
            return;
        };
        let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| p.tabs.get(tab_index))
        else {
            return;
        };
        let Some(lv) = tab.list_view.as_ref() else {
            return;
        };
        // For the sort, look at the requested one (while a background sort is in flight, the
        // model's specification is still stale). For grouping and the immediate filter (#2572),
        // the model's values are correct. If the model's sort were included in the decision, then
        // when the user returned to something other than metadata during the flight, the scan would
        // not stop because of the stale sort.
        // If none of them is metadata, no scan is needed. An in-flight one is stopped (for example
        // when a metadata column was pressed and the user went right back to another column),
        // because continuing to read would only make the completion discard an unrelated background
        // sort.
        let grouped_by_metadata = matches!(lv.group_role(), Some(SortRole::Metadata(_)));
        // The wait of a pattern mark (#2578) is also demand. If it were not counted, the scan being
        // waited for would be canceled as "no demand".
        let list_need = lv.current_sort().has_metadata_role()
            || grouped_by_metadata
            || lv.filter_reads_metadata()
            || tab.pending_metadata_mark.is_some();
        // While a tag auto-assignment rule has a metadata condition (#2578), that is also demand
        // from tags. However, when this is the only demand, only the files that fall under the
        // rule's location are targeted (the narrowing below).
        let tag_need = state.ui.tags.has_metadata_rules();
        if !list_need && !tag_need {
            Self::cancel_for_tab(state, pane_index, tab_index);
            return;
        }
        let current = tab.navigator.get_current_path().clone();
        // If the tag rules are the only demand and this list has no not-yet-scanned file the rule
        // could affect, it is the same as no demand (such as when the sort was returned from
        // metadata; the in-flight full scan is canceled).
        if !list_need {
            let unscanned: HashSet<usize> = lv.unscanned_metadata_ids().into_iter().collect();
            let tags = &state.ui.tags;
            let mut applies = false;
            lv.for_each_unfiltered_item_with_id(&mut |stable_id, item| {
                applies = applies
                    || (unscanned.contains(&stable_id)
                        && tags.metadata_rules_apply_to(
                            crate::application::navigator::scope_witness(&current, item).as_deref(),
                            item,
                        ));
            });
            if !applies {
                Self::cancel_for_tab(state, pane_index, tab_index);
                return;
            }
        }
        if tab.metadata_scan.is_some() || tab.streaming_listing.is_some() {
            return;
        }
        let unscanned: HashSet<usize> = lv.unscanned_metadata_ids().into_iter().collect();
        if unscanned.is_empty() {
            return;
        }
        let mut targets: Vec<MetadataScanTarget> = Vec::new();
        // Look at all items regardless of the filter (the order is the order of the whole model,
        // unrelated to the filter).
        let tags = &state.ui.tags;
        lv.for_each_unfiltered_item_with_id(&mut |stable_id, item| {
            if !unscanned.contains(&stable_id) {
                return;
            }
            // If the tag rules are the only demand, files whose tags would not change even if the
            // values were read (those dropped by cheap conditions such as being outside the
            // location or the name) are not read. The decision uses the same witness and the same
            // conditions as `tags_for`.
            if !list_need
                && !tags.metadata_rules_apply_to(
                    crate::application::navigator::scope_witness(&current, item).as_deref(),
                    item,
                )
            {
                return;
            }
            // The requested thumbnail size is irrelevant to metadata resolution (0 or less = the
            // default).
            if let Some(role) = build_role_item(stable_id, item, &current, 0, None) {
                targets.push(MetadataScanTarget {
                    stable_id,
                    item: role,
                    modified: item.last_modified,
                    source_path: item.path.clone(),
                });
            }
        });
        if targets.is_empty() {
            return;
        }
        let view_id = tab.view_id;
        let job_id = jm.request_metadata_scan(
            view_id,
            targets,
            state.services.metadata_resolver.clone(),
            state.services.metadata_scan_notifier.clone(),
        );
        let tab = &mut state.ui.pane_manager.panes[pane_index].tabs[tab_index];
        tab.metadata_scan = Some(job_id);
        // If there is a pending mark (#2578), `list_need` is true, so this is a full scan. The wait
        // is applied on this completion. We reach here only when there is no in-flight scan, so the
        // previous wait target either completed (in which case the wait was applied and is gone) or
        // was canceled (re-listing, reissue) — either way, the wait target is re-pointed to the
        // scan just issued. If it were left at the old target, no later completion would ever apply
        // it.
        if let Some(pending) = tab.pending_metadata_mark.as_mut() {
            pending.awaiting = Some(job_id);
        }
    }

    /// Cancels the in-flight scans of all tabs and resubmits them with
    /// [`ensure_metadata_scan`](Self::ensure_metadata_scan). Called exactly once, right after the
    /// window handle is settled (after `notifier.set_hwnd`).
    ///
    /// A completion notification is silently discarded if the window handle is not yet settled
    /// (`notify_metadata_scanned` does nothing when HWND=0). At startup, both the initial listing
    /// of the saved metadata sort (#1385) and the theme application of the tag rules with a
    /// metadata condition (#2578) issue scans before the handle is settled, so for a small folder
    /// the scan completes before then and the notification is lost, and with `Tab.metadata_scan`
    /// left occupied, later submissions stop too (observed in the real-machine verification of
    /// #2578 as the case where badges on tabs restored at startup did not appear). Reissuing after
    /// it is settled always gets through.
    pub(crate) fn resubmit_all_scans(state: &mut WindowState) {
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            for tab_index in 0..state.ui.pane_manager.panes[pane_index].tabs.len() {
                let jm = state.services.job_manager.as_ref();
                let tab = &mut state.ui.pane_manager.panes[pane_index].tabs[tab_index];
                Self::cancel_slot(&mut tab.metadata_scan, jm);
                Self::ensure_metadata_scan(state, pane_index, tab_index);
            }
        }
    }

    /// Discards the pending pattern mark (#2578) if the location where it was placed differs from
    /// the current location.
    ///
    /// The wait is not discarded on a model replacement (a re-listing of the same folder), so this
    /// is the gate that keeps a wait left over after the user navigated away from being applied to
    /// a different folder.
    fn drop_stale_pending_mark(state: &mut WindowState, pane_index: usize, tab_index: usize) {
        if let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)
            .and_then(|p| p.tabs.get_mut(tab_index))
            && let Some(pending) = &tab.pending_metadata_mark
            && pending.location != tab.navigator.get_current_path().to_canonical_url()
        {
            tab.pending_metadata_mark = None;
        }
    }

    /// Takes out and applies the pending pattern mark (`Tab.pending_metadata_mark`, #2578).
    ///
    /// It re-parses the raw input (silently discarding it if it cannot be read — it was already
    /// parsed when it was placed, so this does not normally happen), and applies it as a set
    /// toggle if `toggle`, otherwise with the behavior of `spec`. Rows still unscanned at that
    /// point are non-matches.
    pub(crate) fn apply_pending_mark(state: &mut WindowState, pane_index: usize, tab_index: usize) {
        Self::drop_stale_pending_mark(state, pane_index, tab_index);
        let Some(pending) = state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)
            .and_then(|p| p.tabs.get_mut(tab_index))
            .and_then(|t| t.pending_metadata_mark.take())
        else {
            return;
        };
        let Ok(spec) = MarkPatternSpec::parse(&pending.pattern) else {
            return;
        };
        if let Some(lv) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| p.tabs.get(tab_index))
            .and_then(|t| t.list_view.as_deref())
        {
            if pending.toggle {
                lv.toggle_mark_by_pattern(&spec);
            } else {
                lv.mark_by_pattern(&spec);
            }
        }
        StatusUiController::update_status_bar(state);
    }

    /// Receives the completion of a scan (`AppMessage::MetadataScanned`) and distributes the
    /// result to the comparison keys and the cell display.
    ///
    /// What is discarded: results where `Tab.metadata_scan` does not match `job_id` (after
    /// navigating away, after the tab was closed, or already canceled), items that were updated
    /// during the scan (the current model's `last_modified` differs from that at submission), and
    /// IDs not in the current model (rows hidden by the immediate filter are scan targets
    /// regardless of the filter, and their results are applied too). Updated items remain
    /// unscanned and the final [`ensure_metadata_scan`](Self::ensure_metadata_scan) reads them
    /// again.
    pub(crate) fn handle_scanned(state: &mut WindowState, completion: MetadataScanCompletion) {
        let MetadataScanCompletion {
            job_id,
            view_id,
            results,
        } = completion;

        let Some((pane_index, tab_index)) = state
            .ui
            .pane_manager
            .panes
            .iter()
            .enumerate()
            .find_map(|(pi, pane)| {
                pane.tabs
                    .iter()
                    .position(|t| t.view_id == view_id)
                    .map(|ti| (pi, ti))
            })
        else {
            return;
        };
        {
            let tab = &mut state.ui.pane_manager.panes[pane_index].tabs[tab_index];
            if tab.metadata_scan != Some(job_id) {
                return;
            }
            tab.metadata_scan = None;
        }

        let reordered = {
            let tab = &state.ui.pane_manager.panes[pane_index].tabs[tab_index];
            let Some(lv) = tab.list_view.as_ref() else {
                return;
            };
            // The modified time and path on the current model. An item that differs from the time
            // of submission was updated or renamed during the scan (a rename keeps both the stable
            // ID and the modified time, so it can be told only by the path. Reading the old path
            // fails and gives `None`, and if that were put as the "no value" of the new name, the
            // comparison key would stick at `Scanned(None)` and never be read again).
            let mut now: HashMap<usize, (Option<std::time::SystemTime>, std::path::PathBuf)> =
                HashMap::new();
            lv.for_each_unfiltered_item_with_id(&mut |stable_id, item| {
                now.insert(stable_id, (item.last_modified, item.path.clone()));
            });
            let accepted: Vec<_> = results
                .into_iter()
                .filter(|r| {
                    now.get(&r.stable_id)
                        .is_some_and(|(m, p)| *m == r.modified && *p == r.source_path)
                })
                .map(|r| (r.stable_id, r.metadata))
                .collect();
            if accepted.is_empty() {
                None
            } else {
                // The display (the cells of 6 columns). It goes through the same function as the
                // resolution of the visible range.
                for (stable_id, metadata) in &accepted {
                    apply_metadata_cells(lv.as_ref(), *stable_id, metadata.as_deref());
                }
                // The comparison keys. True if the order changed.
                let reordered = Some(lv.apply_item_metadata(&accepted));
                // If any row received a value, repaint even if the order does not change. The
                // badges of tag auto-assignment rules with a metadata condition (#2578) look up
                // values when a row is drawn, so unless the order moves, the stale display from
                // before the scan would remain.
                lv.invalidate();
                reordered
            }
        };

        if reordered.is_some()
            && state.ui.pane_manager.panes[pane_index].active_tab_index() == tab_index
        {
            // Rebuild the tag chips of the Details tab (#1507) too, so that they show tags from
            // rules that started to take effect with the scanned values (the list's badges appear
            // on repaint, but the chips stay as they were when built).
            super::PreviewController::refresh_info(state);
        }
        if let Some(reordered) = reordered {
            // Advance the generation regardless of whether a reorder happened. If a background sort
            // (#540 route B) is in flight on more than 50,000 items, that job ordered using a
            // snapshot of the keys from before the values were put in, and if the generation were
            // left alone, an order that does not reflect the computation would be laid over the
            // model (the same treatment as `FolderSizeController::apply_to_size_column`).
            state.ui.pane_manager.panes[pane_index].tabs[tab_index].bump_sort_generation();
            let is_active = state.ui.pane_manager.panes[pane_index].active_tab_index() == tab_index;
            if reordered && is_active {
                // The display order changed, so re-fetch the order of the resolution layer too
                // (the same cleanup as `apply_sort_sync`).
                RolesController::seed_roles_updater_for_pane(state, pane_index);
                // With the metadata condition of an immediate filter, the visible count changes on
                // scan completion (#2572). Re-fetch the status bar's count too.
                StatusUiController::update_status_bar(state);
            }
        }

        // The pattern mark that was waiting (#2578) is applied exactly once, right after the values
        // are put in, if this is the completion of the full scan it was waiting for. It is taken
        // out before the rescan — if it were left here, it would keep waiting until the re-reading
        // of updated items finishes. It is not applied on the completion of a scan that was already
        // in flight before the wait was placed (for a scan narrowed by a tag rule's location, rows
        // outside the location would be settled as non-matches while still unscanned).
        let awaited = state.ui.pane_manager.panes[pane_index].tabs[tab_index]
            .pending_metadata_mark
            .as_ref()
            .is_some_and(|p| p.awaiting == Some(job_id));
        if awaited {
            Self::apply_pending_mark(state, pane_index, tab_index);
        }

        // Pick up the unscanned items that increased during the scan (watcher differences, updated
        // items). If a wait remains, the full scan issued here becomes its wait target, and if no
        // more scan is issued, `ensure` applies it with the values available now.
        Self::ensure_metadata_scan(state, pane_index, tab_index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::item_model::{ItemModel, SortRole, SortSpec};
    use crate::application::job_manager::MetadataScanResult;
    use crate::domain::file_system::{FileItem, FileType};
    use crate::domain::item_metadata::{ItemMetadata, MetadataField};
    use crate::presentation::itemviews::columns;
    use crate::presentation::windows::window_state::DirectoryListingController;
    use crate::presentation::windows::window_state::OmnibarController;
    use crate::presentation::windows::window_state::ViewSettingsController;
    use crate::presentation::windows::window_state::pane_test_support::{
        ScanProbe, attach_scan_probe, create_test_state, wait_until_jobs_idle,
    };
    use crate::tests::mocks::MockListView;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, UNIX_EPOCH};
    use windows::Win32::Foundation::HWND;

    const TITLE: SortRole = SortRole::Metadata(MetadataField::Title);
    const ARTIST: SortRole = SortRole::Metadata(MetadataField::Artist);

    fn file(name: &str, secs: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\{name}")),
            FileType::File,
            0,
            Some(UNIX_EPOCH + Duration::from_secs(secs)),
            0,
        )
    }

    fn dir(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\{name}")),
            FileType::Directory,
            0,
            Some(UNIX_EPOCH + Duration::from_secs(1)),
            0,
        )
    }

    /// Observation handles for peeking at the mock's real model and the cells of 6 columns even
    /// after they are put into a `Box`.
    struct Fixture {
        state: WindowState,
        probe: Arc<ScanProbe>,
        model: std::rc::Rc<std::cell::RefCell<Option<Box<dyn ItemModel>>>>,
        cells: crate::presentation::windows::window_state::pane_test_support::CellTextsHandle,
        /// The mock's checked rows (display index).
        checked: Arc<std::sync::Mutex<Vec<i32>>>,
        /// The mock's call record (`invalidate` and so on).
        calls: Arc<std::sync::Mutex<Vec<String>>>,
        /// The placeholder most recently set on the mock.
        placeholder:
            Arc<std::sync::Mutex<crate::presentation::itemviews::item_list_view::ViewPlaceholder>>,
    }

    impl Fixture {
        /// A state with a real `JobManager`, with `items` put in through the listing-completion
        /// route (`apply_items_to_pane`).
        fn new(items: Vec<FileItem>, titles: &[(&str, &str)], gated: bool) -> Self {
            let mut state = create_test_state();
            let mock = MockListView::new();
            let model = mock.real_model.clone();
            let cells = mock.cell_texts.clone();
            let checked = mock.checked_indices.clone();
            let calls = mock.calls.clone();
            let placeholder = mock.placeholder.clone();
            state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
            let probe = ScanProbe::new(titles, gated);
            attach_scan_probe(&mut state, &probe);
            DirectoryListingController::apply_items_to_pane(&mut state, 0, items, None, true)
                .expect("apply_items_to_pane should succeed");
            Self {
                state,
                probe,
                model,
                cells,
                checked,
                calls,
                placeholder,
            }
        }

        /// The names of the checked rows (in display order).
        fn checked_names(&self) -> Vec<String> {
            let names = self.names();
            let mut idx: Vec<usize> = self
                .checked
                .lock()
                .unwrap()
                .iter()
                .map(|&i| i as usize)
                .collect();
            idx.sort_unstable();
            idx.into_iter().map(|i| names[i].clone()).collect()
        }

        fn tab(&self) -> &crate::presentation::windows::window_state::tab::Tab {
            self.state.ui.pane_manager.panes[0].active_tab()
        }

        fn request(&mut self, spec: SortSpec) {
            ViewSettingsController::request_sort(&mut self.state, 0, spec);
        }

        /// The names in the real model's display order.
        fn names(&self) -> Vec<String> {
            let guard = self.model.borrow();
            let model = guard.as_deref().expect("model");
            (0..model.count())
                .filter_map(|i| model.item_at(i).map(|it| it.name.clone()))
                .collect()
        }

        fn unscanned(&self) -> Vec<usize> {
            self.model
                .borrow()
                .as_deref()
                .and_then(|m| m.as_flat())
                .map(|f| f.unscanned_metadata_ids())
                .unwrap_or_default()
        }

        fn cell(&self, id: usize, column: columns::ColumnId) -> Option<String> {
            self.cells.lock().unwrap().get(&(id, column)).cloned()
        }
    }

    /// Sorting by metadata submits one scan, and a second one is not issued even when requested
    /// repeatedly. A name sort does not issue one. Directories are not targets (they are scanned
    /// from creation).
    ///
    /// Fails when: the entry (`request_sort`) does not call it / there is no in-flight check (the
    /// JobId changes on the second request and the files are resolved twice) / it does not look at
    /// the sort specification (a scan is submitted even for a name sort).
    #[test]
    fn request_sort_by_metadata_submits_one_scan() {
        let mut f = Fixture::new(
            vec![
                file("a.txt", 10),
                file("b.txt", 20),
                dir("sub"),
                file("c.txt", 30),
            ],
            &[],
            false,
        );

        f.request(SortSpec::single(SortRole::Name, true));
        assert_eq!(f.tab().metadata_scan, None, "no scan for a name sort");

        f.request(SortSpec::single(TITLE, false));
        let first = f
            .tab()
            .metadata_scan
            .expect("a metadata sort issues a scan");
        f.request(SortSpec::single(ARTIST, false));
        assert_eq!(
            f.tab().metadata_scan,
            Some(first),
            "a second one is not issued even if requested again during the flight"
        );

        wait_until_jobs_idle(&f.state);
        let mut asked = f.probe.asked();
        asked.sort();
        assert_eq!(
            asked,
            vec!["a.txt", "b.txt", "c.txt"],
            "only the not-yet-scanned files are read, once each (directories are not read)"
        );
        let done = f.probe.take_done();
        assert_eq!(
            done.len(),
            1,
            "the completion notification is sent only once"
        );
        assert_eq!(done[0].job_id, first);
    }

    /// Grouping by metadata while keeping the name sort submits one scan.
    ///
    /// Fails when: `set_group_role` does not start a scan (grouping alone does not gather the
    /// values, and all items stay stuck in a single "no value" group).
    #[test]
    fn grouping_by_metadata_submits_scan() {
        let mut f = Fixture::new(vec![file("a.txt", 10), file("b.txt", 20)], &[], false);
        f.request(SortSpec::single(SortRole::Name, true));
        assert_eq!(
            f.tab().metadata_scan,
            None,
            "precondition: no scan for a name sort"
        );

        ViewSettingsController::set_group_role(&mut f.state, Some(ARTIST));

        assert!(
            f.tab().metadata_scan.is_some(),
            "grouping by metadata issues a scan"
        );
        wait_until_jobs_idle(&f.state);
    }

    /// Sets the held filter to `held` and passes through the entry (`apply_held_filter`).
    fn hold(f: &mut Fixture, held: &str) {
        f.state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .held_filter = Some(held.to_string());
        OmnibarController::apply_held_filter(&mut f.state, 0);
    }

    /// Applying a filter with a metadata condition while keeping the name sort submits one scan.
    ///
    /// Fails when: the filter's entry does not call `ensure_metadata_scan` / the start condition
    /// does not look at the filter (not-yet-scanned items stay hidden and stuck).
    #[test]
    fn metadata_filter_submits_scan() {
        let mut f = Fixture::new(vec![file("a.txt", 10), file("b.txt", 20)], &[], false);
        f.request(SortSpec::single(SortRole::Name, true));
        assert_eq!(
            f.tab().metadata_scan,
            None,
            "precondition: no scan for a name sort"
        );

        hold(&mut f, "title:a");

        assert!(
            f.tab().metadata_scan.is_some(),
            "a filter with a metadata condition issues a scan"
        );
        wait_until_jobs_idle(&f.state);
    }

    /// Releasing the hold cancels the in-flight scan (if the sort and grouping are non-metadata
    /// too).
    ///
    /// Fails when: the release entry does not call `ensure_metadata_scan` / the cancel condition
    /// misreads the filter (the unneeded scan reads to the end and a completion notification is
    /// sent).
    #[test]
    fn clearing_metadata_filter_cancels_scan() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[],
            true,
        );
        hold(&mut f, "title:a");
        assert!(
            f.tab().metadata_scan.is_some(),
            "precondition: the scan is in flight"
        );
        f.probe.wait_until_asked(1);

        assert!(OmnibarController::release_held_filter(
            &mut f.state,
            HWND::default()
        ));

        assert_eq!(f.tab().metadata_scan, None, "the release cancels the scan");
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
        assert!(
            f.probe.take_done().is_empty(),
            "a canceled scan sends no notification"
        );
    }

    /// If the scan job panics while the filter with a metadata condition has zero visible items
    /// (#2646), the list's "Reading metadata…" is switched to a failure display. The scan is not
    /// resubmitted.
    ///
    /// Fails when: the panic's completion merely clears `metadata_scan` — "reading" is decided by
    /// whether `Unscanned` remains in the key, so a wait display that never completes would remain
    /// (PR#2654 review P2).
    #[test]
    fn metadata_scan_panic_turns_filter_wait_into_error() {
        use crate::presentation::itemviews::item_list_view::ViewPlaceholder;
        use crate::presentation::windows::file_operation_notifier::CompletePayload;
        use crate::presentation::windows::window_state::FileOperationController;
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[],
            true,
        );
        hold(&mut f, "title:a");
        let job = f
            .tab()
            .metadata_scan
            .expect("precondition: the scan is in flight");
        assert!(
            f.model
                .borrow()
                .as_deref()
                .is_some_and(|m| m.filter_awaits_metadata()),
            "precondition: the filter is waiting for not-yet-scanned items"
        );

        FileOperationController::handle_file_op_complete(
            &mut f.state,
            HWND::default(),
            CompletePayload {
                subjects: None,
                job_id: job,
                op_type: crate::application::job_manager::file_op::METADATA_SCAN,
                result: Err(crate::domain::error::AppError::InternalError(
                    crate::domain::error::ErrorDetail::key_with(
                        crate::application::job_manager::JOB_PANICKED_KEY,
                        vec![("message", "boom".to_string())],
                    ),
                )),
                transfer_undo: None,
                transfer_report: None,
            },
        );

        assert_eq!(
            f.tab().metadata_scan,
            None,
            "the wait is cleared and nothing is resubmitted"
        );
        assert!(
            matches!(
                &*f.placeholder.lock().unwrap(),
                ViewPlaceholder::Error { key, .. }
                    if *key == crate::domain::error::AppError::InternalError(
                        crate::domain::error::ErrorDetail::Raw(String::new())
                    )
                    .message_key()
            ),
            "the reading display is switched to a failure display"
        );
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
    }

    /// When a scan completes during a `title:` filter, only the matching items become visible
    /// (before the scan, all are hidden).
    ///
    /// Fails when: the filter is not re-evaluated on completion (all stay hidden as unscanned) /
    /// everything is passed without looking at whether a value exists.
    #[test]
    fn scan_completion_reveals_metadata_filter_matches() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[("a.txt", "Alpha"), ("b.txt", "Beta"), ("c.txt", "Alps")],
            false,
        );
        hold(&mut f, "title:alp");
        assert!(
            f.names().is_empty(),
            "before the scan, all not-yet-scanned items are hidden"
        );

        wait_until_jobs_idle(&f.state);
        let completion = f.probe.take_done().pop().expect("completion notification");
        let _ =
            crate::presentation::windows::window_state::status_ui_controller::take_last_part0_write(
            );
        MetadataSortController::handle_scanned(&mut f.state, completion);

        assert_eq!(
            f.names(),
            vec!["a.txt", "c.txt"],
            "only the matching items appear"
        );
        // The visible count changed, so Part 0 of the status bar was rewritten (None if the fix is
        // removed).
        assert!(
            crate::presentation::windows::window_state::status_ui_controller::take_last_part0_write()
                .is_some(),
            "update the status bar when the visible count changes on scan completion"
        );
    }

    /// While grouping is on metadata, returning the sort to non-metadata does not cancel the scan.
    ///
    /// Fails when: the cancel decision looks only at the sort (the grouping's scan disappears on a
    /// sort operation).
    #[test]
    fn sorting_away_keeps_scan_while_grouped_by_metadata() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20)],
            &[("a.txt", "Z")],
            true,
        );
        ViewSettingsController::set_group_role(&mut f.state, Some(ARTIST));
        let first = f.tab().metadata_scan.expect("grouping issues a scan");
        f.probe.wait_until_asked(1);

        f.request(SortSpec::single(TITLE, false));
        f.request(SortSpec::single(SortRole::Name, true));

        assert_eq!(
            f.tab().metadata_scan,
            Some(first),
            "if grouping is on metadata, the scan continues even when the sort is returned"
        );
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
    }

    /// Clearing metadata grouping cancels the in-flight scan (if the sort is non-metadata too).
    ///
    /// Fails when: `set_group_role` does not call `ensure_metadata_scan` / does not cancel on
    /// clearing (the unneeded scan reads to the end and a completion notification is sent).
    #[test]
    fn clearing_metadata_group_cancels_scan() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[],
            true,
        );
        ViewSettingsController::set_group_role(&mut f.state, Some(ARTIST));
        assert!(
            f.tab().metadata_scan.is_some(),
            "precondition: the scan is in flight"
        );
        f.probe.wait_until_asked(1);

        ViewSettingsController::set_group_role(&mut f.state, None);

        assert_eq!(f.tab().metadata_scan, None, "clearing cancels the scan");
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
        assert!(
            f.probe.take_done().is_empty(),
            "a canceled scan sends no notification"
        );
    }

    /// On scan completion, the metadata groups are rebuilt according to the values (during the
    /// scan there is a single "no value" group).
    ///
    /// Fails when: the groups are not rebuilt on completion (if the sort stays on name, the order
    /// does not change, and only the groups remain gathered as "no value").
    #[test]
    fn scan_completion_rebuilds_metadata_groups() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[("a.txt", "Zed"), ("b.txt", "Apple"), ("c.txt", "Axe")],
            false,
        );
        ViewSettingsController::set_group_role(&mut f.state, Some(TITLE));
        let totals_and_labels = |f: &Fixture| {
            let guard = f.model.borrow();
            guard
                .as_deref()
                .expect("model")
                .group_spans()
                .iter()
                .map(|s| (s.total, s.label.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            totals_and_labels(&f).len(),
            1,
            "before the scan there is a single no-value group"
        );

        wait_until_jobs_idle(&f.state);
        let completion = f.probe.take_done().pop().expect("completion notification");
        MetadataSortController::handle_scanned(&mut f.state, completion);

        assert_eq!(
            f.names(),
            vec!["b.txt", "c.txt", "a.txt"],
            "ordered by group (A -> Z), and by name within a group"
        );
        assert_eq!(
            totals_and_labels(&f),
            vec![(2, "A".to_string()), (1, "Z".to_string())],
            "it becomes the groups of initial A (Apple, Axe) and Z (Zed)"
        );
    }

    /// The scan result puts the order into value order, fills the cells of 6 columns, and advances
    /// the generation.
    ///
    /// Fails when: the values are not put into the comparison keys (the order does not change) /
    /// they are not distributed to the cells / the generation is not advanced (the result of an
    /// in-flight background sort is laid over with the order from before the values were put in).
    #[test]
    fn scan_results_reorder_and_fill_cells() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[("a.txt", "Z"), ("b.txt", "A"), ("c.txt", "M")],
            false,
        );
        f.request(SortSpec::single(TITLE, false));
        assert_eq!(
            f.names(),
            vec!["a.txt", "b.txt", "c.txt"],
            "while there are no values, all tie and are in name order"
        );
        wait_until_jobs_idle(&f.state);
        let generation = f.tab().sort_generation;
        let completion = f.probe.take_done().pop().expect("completion notification");

        MetadataSortController::handle_scanned(&mut f.state, completion);

        assert_eq!(
            f.names(),
            vec!["b.txt", "c.txt", "a.txt"],
            "ascending by title"
        );
        assert!(f.unscanned().is_empty(), "all become scanned");
        assert_eq!(f.tab().metadata_scan, None);
        assert!(
            f.tab().sort_generation != generation,
            "the generation advances"
        );
        let title_of = |name: &str| {
            let id = ["a.txt", "b.txt", "c.txt"]
                .iter()
                .position(|n| *n == name)
                .unwrap();
            f.cell(id, columns::TITLE)
        };
        assert_eq!(title_of("a.txt").as_deref(), Some("Z"));
        assert_eq!(title_of("b.txt").as_deref(), Some("A"));
        assert_eq!(title_of("c.txt").as_deref(), Some("M"));
        // A column without a value is an empty string (treated as not creating an entry).
        assert!(f.cell(0, columns::ARTIST).is_none_or(|t| t.is_empty()));
    }

    /// If the model is replaced during a scan, the scan is canceled, and a result that arrives late
    /// is not put onto the new model either.
    ///
    /// Fails when: the `set_model` route does not discard the scan (`metadata_scan` remains / the
    /// job keeps running), or the result's JobId is not checked (the stable IDs point to different
    /// items in the new model).
    #[test]
    fn scan_result_for_replaced_model_is_dropped() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[("a.txt", "Z"), ("b.txt", "A"), ("c.txt", "M")],
            true,
        );
        f.request(SortSpec::single(TITLE, false));
        let old = f.tab().metadata_scan.expect("the scan is in flight");
        f.probe.wait_until_asked(1);

        // Equivalent to a re-listing (F5, completion of a file operation, watcher overflow): it is
        // replaced by a different model with the same names.
        DirectoryListingController::apply_items_to_pane(
            &mut f.state,
            0,
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            None,
            true,
        )
        .expect("apply_items_to_pane should succeed");
        assert_eq!(
            f.tab().metadata_scan,
            None,
            "the replacement discards the in-flight scan"
        );

        // The canceled scan stops after the first item it was made to wait on, and sends no
        // notification.
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
        assert!(
            f.probe.take_done().is_empty(),
            "a canceled scan sends no notification"
        );
        assert_eq!(
            f.probe.asked(),
            vec!["a.txt"],
            "items after the cancellation are not read"
        );

        // Even if a notification that slipped through the cancellation arrives late, it is not
        // put onto the new model.
        let generation = f.tab().sort_generation;
        let view_id = f.tab().view_id;
        MetadataSortController::handle_scanned(
            &mut f.state,
            MetadataScanCompletion {
                job_id: old,
                view_id,
                results: vec![MetadataScanResult {
                    stable_id: 0,
                    modified: Some(UNIX_EPOCH + Duration::from_secs(10)),
                    source_path: std::path::PathBuf::from(r"C:\late.txt"),
                    metadata: Some(Arc::new(ItemMetadata {
                        title: Some("late".into()),
                        ..Default::default()
                    })),
                }],
            },
        );
        assert_eq!(f.unscanned().len(), 3, "the new model stays unscanned");
        assert!(f.cell(0, columns::TITLE).is_none());
        assert_eq!(f.tab().sort_generation, generation, "nothing was applied");
    }

    /// An item updated during the scan (the current model's modified time differs from that at
    /// submission) is not given the stale value; it is left unscanned and a rescan is submitted.
    ///
    /// Fails when: the modified time is not checked (the stale value is put in and no rescan
    /// happens) / no rescan is started.
    #[test]
    fn scan_result_for_item_modified_during_scan_is_dropped() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20)],
            &[("a.txt", "Z"), ("b.txt", "A")],
            false,
        );
        f.request(SortSpec::single(TITLE, false));
        let first = f.tab().metadata_scan.expect("a scan is issued");
        wait_until_jobs_idle(&f.state);
        let mut completion = f.probe.take_done().pop().expect("completion notification");
        // The situation where a.txt was updated after the scan: the modified time at submission
        // held by the result differs from the current one.
        for r in &mut completion.results {
            if r.stable_id == 0 {
                r.modified = Some(UNIX_EPOCH + Duration::from_secs(999));
            }
        }

        MetadataSortController::handle_scanned(&mut f.state, completion);

        assert_eq!(
            f.unscanned(),
            vec![0],
            "only the updated a.txt stays unscanned"
        );
        assert!(
            f.cell(0, columns::TITLE).is_none(),
            "the stale value is not put in"
        );
        assert_eq!(f.cell(1, columns::TITLE).as_deref(), Some("A"));
        let second = f
            .tab()
            .metadata_scan
            .expect("a re-reading scan is submitted");
        assert!(second != first, "a new scan");
        wait_until_jobs_idle(&f.state);
        assert_eq!(
            f.probe.asked(),
            vec!["a.txt", "b.txt", "a.txt"],
            "the second time reads only a.txt"
        );
    }

    /// An item renamed during the scan is not given the result read with the old path (P2 of
    /// PR#2569). A rename keeps both the stable ID and the modified time, so it is told apart by
    /// the path. The discarded item stays unscanned and is read again with the new path.
    ///
    /// Fails when: the check is done with the modified time alone — the result for the old path
    /// (`None` from the failed read) is put in as the "no value" of the new name, sticks at
    /// `Scanned(None)`, and is never read again.
    #[test]
    fn scan_result_for_item_renamed_during_scan_is_dropped() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20)],
            &[("a.txt", "Z"), ("b.txt", "A")],
            false,
        );
        f.request(SortSpec::single(TITLE, false));
        let first = f.tab().metadata_scan.expect("a scan is issued");
        wait_until_jobs_idle(&f.state);
        let mut completion = f.probe.take_done().pop().expect("completion notification");
        // The situation where a.txt was renamed after the scan: the path at submission held by the
        // result differs from the current one (the modified time is the same).
        for r in &mut completion.results {
            if r.stable_id == 0 {
                r.source_path = std::path::PathBuf::from(r"C:\old-name.txt");
            }
        }

        MetadataSortController::handle_scanned(&mut f.state, completion);

        assert_eq!(
            f.unscanned(),
            vec![0],
            "only the renamed a.txt stays unscanned"
        );
        assert!(
            f.cell(0, columns::TITLE).is_none(),
            "the result for the old path is not put in"
        );
        assert_eq!(f.cell(1, columns::TITLE).as_deref(), Some("A"));
        let second = f
            .tab()
            .metadata_scan
            .expect("a re-reading scan is submitted");
        assert!(second != first, "a new scan");
        wait_until_jobs_idle(&f.state);
        assert_eq!(
            f.probe.asked(),
            vec!["a.txt", "b.txt", "a.txt"],
            "the second time reads only a.txt"
        );
    }

    /// Files hidden by the immediate filter are scanned too, get values, and sit in value order
    /// after the filter is cleared.
    ///
    /// Fails when: the scan targets or the result check are built from the visible rows
    /// (`for_each_item`) — hidden rows remain at the end as "no value", and do not become value
    /// order even after clearing.
    #[test]
    fn hidden_by_filter_files_are_scanned_too() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.jpg", 20), file("c.txt", 30)],
            &[("a.txt", "Z"), ("b.jpg", "A"), ("c.txt", "M")],
            false,
        );
        // Show only *.jpg (a.txt and c.txt are hidden).
        f.state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap()
            .set_filter(Some("*.jpg"));
        f.request(SortSpec::single(TITLE, false));
        wait_until_jobs_idle(&f.state);
        let completion = f.probe.take_done().pop().expect("completion notification");
        let mut asked = f.probe.asked();
        asked.sort();
        assert_eq!(
            asked,
            vec!["a.txt", "b.jpg", "c.txt"],
            "hidden rows are read too"
        );

        MetadataSortController::handle_scanned(&mut f.state, completion);

        assert!(f.unscanned().is_empty(), "hidden rows get values too");
        f.state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap()
            .set_filter(None);
        assert_eq!(
            f.names(),
            vec!["b.jpg", "c.txt", "a.txt"],
            "after clearing, ascending by title"
        );
        assert_eq!(f.tab().metadata_scan, None, "no re-reading happens either");
    }

    /// Closing a tab cancels that tab's scan (no notification is sent).
    ///
    /// Fails when: the closing route does not stop the scan — after the tab holding the JobId is
    /// gone, no one can cancel it, and the scan runs to the end and keeps doing I/O that is merely
    /// read and thrown away.
    #[test]
    fn closing_tab_cancels_metadata_scan() {
        use windows::Win32::Foundation::{HWND, LPARAM};

        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[("a.txt", "Z")],
            true,
        );
        // The tab to scan is the second one (active). The first remains.
        f.state.ui.pane_manager.panes[0].add_tab(
            crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from(r"D:\one")),
        );
        f.state.ui.pane_manager.panes[0].switch_tab(1);
        let mock = MockListView::new();
        let model = mock.real_model.clone();
        f.state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
        DirectoryListingController::apply_items_to_pane(
            &mut f.state,
            0,
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            None,
            true,
        )
        .expect("apply_items_to_pane should succeed");
        f.model = model;
        f.request(SortSpec::single(TITLE, false));
        assert!(
            f.tab().metadata_scan.is_some(),
            "precondition: the scan is in flight"
        );
        f.probe.wait_until_asked(1);

        crate::presentation::windows::window_state::PaneLifecycleController::close_tab(
            &mut f.state,
            HWND(std::ptr::null_mut()),
            0,
            LPARAM(1),
        );
        assert_eq!(f.state.ui.pane_manager.panes[0].tabs.len(), 1);

        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
        assert!(
            f.probe.take_done().is_empty(),
            "the scan of a closed tab sends no notification"
        );
        assert_eq!(
            f.probe.asked(),
            vec!["a.txt"],
            "items after closing are not read"
        );
    }

    /// Returning to a non-metadata sort cancels the in-flight scan (no notification is sent).
    ///
    /// Fails when: with a non-metadata sort, `ensure_metadata_scan` does nothing and returns — the
    /// scan keeps reading to the end, `metadata_scan` remains, and the completion notification
    /// arrives and makes an unrelated background sort be discarded.
    #[test]
    fn switching_away_from_metadata_sort_cancels_the_scan() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[("a.txt", "Z")],
            true,
        );
        f.request(SortSpec::single(TITLE, false));
        assert!(
            f.tab().metadata_scan.is_some(),
            "precondition: the scan is in flight"
        );
        f.probe.wait_until_asked(1);

        f.request(SortSpec::single(SortRole::Name, false));
        assert_eq!(
            f.tab().metadata_scan,
            None,
            "returning to name discards the scan"
        );

        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
        assert!(
            f.probe.take_done().is_empty(),
            "a canceled scan sends no notification"
        );
        assert_eq!(
            f.probe.asked(),
            vec!["a.txt"],
            "items after the cancellation are not read"
        );
    }

    /// Three items whose title contains `alp` (a.txt / c.txt match, b.txt does not).
    fn marking_fixture(gated: bool) -> Fixture {
        Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[("a.txt", "Alpha"), ("b.txt", "Beta"), ("c.txt", "Alps")],
            gated,
        )
    }

    /// Requesting a mark with a metadata condition on an unscanned list does not mark immediately
    /// but starts a scan, and on the first completion only the matching rows get the mark and the
    /// wait disappears.
    ///
    /// Fails when: it is applied on the spot without placing a wait (it ends with all rows
    /// non-matching because they are unscanned) / no scan is started (the demand decision does not
    /// count the wait) / it is not applied on completion / it marks even non-matching rows.
    #[test]
    fn pending_mark_starts_scan_and_applies_on_completion() {
        let mut f = marking_fixture(false);

        OmnibarController::apply_mark_pattern(&mut f.state, "title:alp");

        let scan = f
            .tab()
            .metadata_scan
            .expect("a scan is issued for the wait");
        let pending = f
            .tab()
            .pending_metadata_mark
            .clone()
            .expect("a wait is placed");
        assert_eq!(pending.pattern, "title:alp");
        assert!(!pending.toggle);
        assert_eq!(
            pending.awaiting,
            Some(scan),
            "the full scan issued becomes the wait target"
        );
        assert!(
            f.checked_names().is_empty(),
            "nothing is marked until the scan is done"
        );

        wait_until_jobs_idle(&f.state);
        let completion = f.probe.take_done().pop().expect("completion notification");
        MetadataSortController::handle_scanned(&mut f.state, completion);

        assert_eq!(f.checked_names(), vec!["a.txt", "c.txt"]);
        assert_eq!(
            f.tab().pending_metadata_mark,
            None,
            "it disappears once applied"
        );
    }

    /// If all rows are already scanned, the mark is applied on the spot without waiting, and
    /// neither a wait nor a scan remains.
    ///
    /// Fails when: a wait is placed even though everything is scanned (no completion notification
    /// arrives, so it is never applied).
    #[test]
    fn pending_mark_applies_immediately_when_already_scanned() {
        let mut f = marking_fixture(false);
        f.request(SortSpec::single(TITLE, false));
        wait_until_jobs_idle(&f.state);
        let completion = f.probe.take_done().pop().expect("completion notification");
        MetadataSortController::handle_scanned(&mut f.state, completion);
        assert!(f.unscanned().is_empty(), "precondition: all are scanned");

        OmnibarController::apply_mark_pattern(&mut f.state, "title:alp");

        assert_eq!(
            f.checked_names(),
            vec!["a.txt", "c.txt"],
            "it is marked immediately"
        );
        assert_eq!(f.tab().pending_metadata_mark, None);
        assert_eq!(f.tab().metadata_scan, None);
    }

    /// Even if the model is replaced by a re-listing of the same folder (listing completion, F5),
    /// the wait remains; the completion of the scan for the old model marks nothing, and it is
    /// applied on the completion of the scan after the replacement (a mark confirmed in the middle
    /// of a streaming listing does not silently vanish through the replacement at listing
    /// completion).
    ///
    /// Fails when: the model-replacement route discards the wait (the toast said "will mark" but
    /// nothing is marked) / it is applied on the completion of the old model's scan (the mark goes
    /// on the row at the same position in a different model).
    #[test]
    fn pending_mark_survives_relisting_same_folder() {
        let mut f = marking_fixture(true);
        OmnibarController::apply_mark_pattern(&mut f.state, "title:alp");
        let old = f.tab().metadata_scan.expect("the scan is in flight");
        assert!(f.tab().pending_metadata_mark.is_some());
        f.probe.wait_until_asked(1);

        DirectoryListingController::apply_items_to_pane(
            &mut f.state,
            0,
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            None,
            true,
        )
        .expect("apply_items_to_pane should succeed");
        assert!(
            f.tab().pending_metadata_mark.is_some(),
            "a replacement for the same folder does not discard the wait"
        );
        // The wait target is re-pointed to the scan issued after the replacement (if it stayed at
        // the canceled old scan, no later completion would ever apply it, and the wait would never
        // be resolved when some file keeps being updated).
        assert_eq!(
            f.tab()
                .pending_metadata_mark
                .as_ref()
                .and_then(|p| p.awaiting),
            f.tab().metadata_scan,
            "the wait target is the scan after the replacement"
        );
        assert_ne!(f.tab().metadata_scan, Some(old));

        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
        let view_id = f.tab().view_id;
        MetadataSortController::handle_scanned(
            &mut f.state,
            MetadataScanCompletion {
                job_id: old,
                view_id,
                results: vec![MetadataScanResult {
                    stable_id: 0,
                    modified: Some(UNIX_EPOCH + Duration::from_secs(10)),
                    source_path: PathBuf::from(r"C:\a.txt"),
                    metadata: Some(Arc::new(ItemMetadata {
                        title: Some("Alpha".into()),
                        ..Default::default()
                    })),
                }],
            },
        );
        assert!(
            f.checked_names().is_empty(),
            "nothing is marked by the old completion"
        );

        // It is applied on the completion of the scan issued for the model after the replacement.
        let current = f
            .tab()
            .metadata_scan
            .expect("the scan after the replacement has been issued");
        assert_ne!(current, old);
        let completion = f
            .probe
            .take_done()
            .into_iter()
            .find(|c| c.job_id == current)
            .expect("the completion notification of the scan after the replacement");
        MetadataSortController::handle_scanned(&mut f.state, completion);
        assert_eq!(f.checked_names(), vec!["a.txt", "c.txt"]);
        assert_eq!(f.tab().pending_metadata_mark, None);
    }

    /// While a wait exists, confirming a pattern mark that applies on the spot (one that is not a
    /// metadata condition) discards the wait (the operation confirmed later takes precedence).
    ///
    /// Fails when: the immediate-apply route leaves the wait (after clearing everything with
    /// `-U *`, the mark for the earlier condition is silently applied on scan completion).
    #[test]
    fn immediate_mark_discards_pending_mark() {
        let mut f = marking_fixture(true);
        OmnibarController::apply_mark_pattern(&mut f.state, "title:alp");
        let scan = f.tab().metadata_scan.expect("the scan is in flight");
        assert!(f.tab().pending_metadata_mark.is_some());

        OmnibarController::apply_mark_pattern(&mut f.state, "-U *");
        assert_eq!(
            f.tab().pending_metadata_mark,
            None,
            "an immediate mark discards the wait"
        );

        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
        if let Some(completion) = f.probe.take_done().into_iter().find(|c| c.job_id == scan) {
            MetadataSortController::handle_scanned(&mut f.state, completion);
        }
        assert!(
            f.checked_names().is_empty(),
            "the earlier condition is not applied on scan completion"
        );
    }

    /// If the tag rules are the only demand and the rule affects no file in this list (outside its
    /// location), returning from a metadata sort cancels the in-flight full scan.
    ///
    /// Fails when: the tag demand is raised merely by "a rule exists" (even in a folder where it
    /// has no effect, the scan keeps reading to the end and makes an unrelated background sort be
    /// discarded on completion).
    #[test]
    fn tag_need_without_applicable_rules_still_cancels_scan() {
        let mut f = Fixture::new(
            vec![file("a.txt", 10), file("b.txt", 20), file("c.txt", 30)],
            &[("a.txt", "Z")],
            true,
        );
        set_metadata_rule(&mut f, r"D:\elsewhere");
        f.request(SortSpec::single(TITLE, false));
        assert!(
            f.tab().metadata_scan.is_some(),
            "precondition: the scan is in flight"
        );
        f.probe.wait_until_asked(1);

        f.request(SortSpec::single(SortRole::Name, false));
        assert_eq!(
            f.tab().metadata_scan,
            None,
            "returning to name discards the scan"
        );

        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
    }

    /// If the same folder is re-listed as empty while a wait exists (such as F5 after deleting all
    /// files), no scan is issued, so the wait is consumed on the spot, and a stale operation does
    /// not apply even if files matching the condition increase later (PR#2616 review P2).
    ///
    /// Fails when: the wait is left when no scan is issued at the completion of the re-listing
    /// (`ensure` with zero unscanned items does nothing and returns).
    #[test]
    fn pending_mark_is_consumed_when_relisting_leaves_nothing_to_scan() {
        let mut f = marking_fixture(true);
        OmnibarController::apply_mark_pattern(&mut f.state, "title:alp");
        assert!(f.tab().pending_metadata_mark.is_some());
        f.probe.wait_until_asked(1);

        DirectoryListingController::apply_items_to_pane(&mut f.state, 0, Vec::new(), None, true)
            .expect("apply_items_to_pane should succeed");
        assert_eq!(
            f.tab().pending_metadata_mark,
            None,
            "no scan is issued, so the wait is consumed"
        );

        // Even if a file matching the condition appears later and is scanned for a different
        // reason (sorting), the stale wait is not applied.
        DirectoryListingController::apply_items_to_pane(
            &mut f.state,
            0,
            vec![file("a.txt", 10)],
            None,
            true,
        )
        .expect("apply_items_to_pane should succeed");
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
        for completion in f.probe.take_done() {
            MetadataSortController::handle_scanned(&mut f.state, completion);
        }
        assert!(
            f.checked_names().is_empty(),
            "a new file is not marked by the stale wait"
        );
    }

    /// If the location where the wait was placed differs from the current location (after
    /// navigating away), the wait is discarded without being applied.
    ///
    /// Fails when: the apply route has no location check (the mark goes on the row with the same
    /// name and position in the destination folder).
    #[test]
    fn pending_mark_dropped_when_location_changes() {
        let mut f = marking_fixture(true);
        OmnibarController::apply_mark_pattern(&mut f.state, "title:alp");
        f.state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_metadata_mark
            .as_mut()
            .expect("a wait is placed")
            .location = "file:///D:/elsewhere".to_string();

        MetadataSortController::apply_pending_mark(&mut f.state, 0, 0);

        assert!(
            f.checked_names().is_empty(),
            "a wait for a different location is not applied"
        );
        assert_eq!(f.tab().pending_metadata_mark, None, "it is discarded");
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
    }

    /// It is not applied on the completion of a scan that was already in flight before the wait was
    /// placed (it may be a scan narrowed by a tag rule's location); the remaining unscanned items
    /// are scanned again in full, and it is applied on that completion.
    ///
    /// Fails when: the wait is applied on any completion (rows outside the location are settled as
    /// non-matches while still unscanned, and the wait is consumed with no full scan happening).
    #[test]
    fn pending_mark_waits_past_a_scan_started_before_it() {
        let mut f = marking_fixture(true);
        f.request(SortSpec::single(TITLE, false));
        let first = f
            .tab()
            .metadata_scan
            .expect("the sorting scan is in flight");

        OmnibarController::apply_mark_pattern(&mut f.state, "title:alp");
        assert_eq!(
            f.tab().pending_metadata_mark.as_ref().map(|p| p.awaiting),
            Some(None),
            "a scan that was already in flight before the wait was placed is not made the wait target"
        );

        // Hand over a completion as if the earlier scan had been narrowed by location and completed
        // without reading a single row of this list.
        let view_id = f.tab().view_id;
        MetadataSortController::handle_scanned(
            &mut f.state,
            MetadataScanCompletion {
                job_id: first,
                view_id,
                results: Vec::new(),
            },
        );
        assert!(
            f.checked_names().is_empty(),
            "a completion that is not the wait target does not apply it"
        );
        let second = f
            .tab()
            .metadata_scan
            .expect("the rest is scanned again in full");
        assert_eq!(
            f.tab()
                .pending_metadata_mark
                .as_ref()
                .and_then(|p| p.awaiting),
            Some(second),
            "the reissued full scan becomes the wait target"
        );

        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
        let completion = f
            .probe
            .take_done()
            .into_iter()
            .find(|c| c.job_id == second)
            .expect("the completion notification of the reissued scan");
        MetadataSortController::handle_scanned(&mut f.state, completion);
        assert_eq!(f.checked_names(), vec!["a.txt", "c.txt"]);
        assert_eq!(f.tab().pending_metadata_mark, None);
    }

    /// A toggle wait is applied on completion as a set toggle (it clears if all matching rows are
    /// already marked).
    ///
    /// Fails when: the wait drops `toggle` and applies as an assignment (the matching rows stay
    /// marked).
    #[test]
    fn pending_toggle_respects_toggle_semantics() {
        let mut f = marking_fixture(false);
        *f.checked.lock().unwrap() = vec![0, 2];
        f.state.ui.ui_components.omnibar_mark_pattern = Some("title:alp".to_string());

        OmnibarController::toggle_mark_with_last_pattern(&mut f.state);

        assert_eq!(
            f.tab().pending_metadata_mark.as_ref().map(|p| p.toggle),
            Some(true)
        );
        wait_until_jobs_idle(&f.state);
        let completion = f.probe.take_done().pop().expect("completion notification");
        MetadataSortController::handle_scanned(&mut f.state, completion);

        assert!(
            f.checked_names().is_empty(),
            "all matching rows were already marked, so it clears"
        );
        assert_eq!(f.tab().pending_metadata_mark, None);
    }

    // ─── Metadata conditions of tag auto-assignment rules (#2578 M2) ───────

    /// Wires up the tag feature and puts in one rule with a metadata condition (location `under`;
    /// unrestricted if empty).
    fn set_metadata_rule(f: &mut Fixture, under: &str) {
        use crate::application::tag_manager::TagManager;
        use crate::application::tag_rule::TagRule;
        use crate::domain::config::AppConfig;
        use crate::domain::tag::TagColor;
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::theme::color_tokens::{AccentColors, ColorTokens};
        let store = Arc::new(TagManager::new());
        let tag = store.create("大きい", TagColor::Red).id;
        store.set_rules(vec![TagRule::new(tag, "width:>1", under, true)]);
        f.state.ui.tags = TagState::new(store);
        f.state.ui.tags.refresh_colors(
            &ColorTokens::new(false, AccentColors::DEFAULT),
            &AppConfig::default(),
        );
    }

    /// Replaces the rules in the current store (an empty `under` means unrestricted).
    fn replace_rules(f: &Fixture, condition: &str, under: &str) {
        use crate::application::tag_rule::TagRule;
        use crate::domain::tag::TagStore;
        let store = f.state.ui.tags.store().expect("store").clone();
        let tag = store.tags()[0].id.clone();
        store.set_rules(vec![TagRule::new(tag, condition, under, true)]);
    }

    /// When only a tag rule with a metadata condition is the demand, a scan starts only if the
    /// files fall under the rule's location. With only a rule whose location is a different
    /// folder, no scan is issued; if the location is the displayed folder (including its
    /// descendants) or has no location, one is issued.
    ///
    /// Fails when: tags are not counted as demand (no scan is issued even with no location) / it is
    /// not narrowed by location (a scan is issued even with only a rule for a different folder).
    #[test]
    fn tag_metadata_rule_triggers_scan_only_in_scope() {
        let mut f = Fixture::new(vec![file("a.txt", 10), file("b.txt", 20)], &[], false);
        assert_eq!(f.tab().metadata_scan, None, "precondition: no demand");
        let here = f.state.ui.pane_manager.panes[0]
            .get_current_path()
            .to_canonical_url();

        // The location is a different folder: no scan.
        set_metadata_rule(&mut f, r"D:\elsewhere");
        MetadataSortController::ensure_metadata_scan(&mut f.state, 0, 0);
        assert_eq!(
            f.tab().metadata_scan,
            None,
            "no scan with only a rule outside the location"
        );

        // The location is the displayed folder: read the files under it.
        replace_rules(&f, "width:>1", &here);
        MetadataSortController::ensure_metadata_scan(&mut f.state, 0, 0);
        assert!(
            f.tab().metadata_scan.is_some(),
            "scan if there are files that fall under the location"
        );
        wait_until_jobs_idle(&f.state);
        let mut asked = f.probe.asked();
        asked.sort();
        assert_eq!(asked, vec!["a.txt", "b.txt"]);
        let completion = f.probe.take_done().pop().expect("completion notification");
        MetadataSortController::handle_scanned(&mut f.state, completion);
        assert_eq!(f.tab().metadata_scan, None);
        assert!(f.unscanned().is_empty());
    }

    /// A rule with a metadata condition and no location is also demand for a scan.
    ///
    /// Fails when: `metadata_rules_apply_to(None)` rejects a rule with no location.
    #[test]
    fn tag_metadata_rule_without_scope_triggers_scan() {
        let mut f = Fixture::new(vec![file("a.txt", 10)], &[], false);
        set_metadata_rule(&mut f, "");
        MetadataSortController::ensure_metadata_scan(&mut f.state, 0, 0);
        assert!(f.tab().metadata_scan.is_some());
        wait_until_jobs_idle(&f.state);
    }

    /// When the tag feature is disabled (opt-out), no scan happens even if there is a rule with a
    /// metadata condition.
    ///
    /// Fails when: the demand is counted from the store's rules alone and `[tags] enabled = false`
    /// is not looked at.
    #[test]
    fn tag_metadata_rule_does_not_scan_when_tags_are_off() {
        use crate::domain::config::{AppConfig, TagConfig};
        use crate::presentation::theme::color_tokens::{AccentColors, ColorTokens};
        let mut f = Fixture::new(vec![file("a.txt", 10)], &[], false);
        set_metadata_rule(&mut f, "");
        let config = AppConfig {
            tags: Some(TagConfig {
                enabled: Some(false),
            }),
            ..Default::default()
        };
        f.state
            .ui
            .tags
            .refresh_colors(&ColorTokens::new(false, AccentColors::DEFAULT), &config);

        MetadataSortController::ensure_metadata_scan(&mut f.state, 0, 0);

        assert_eq!(f.tab().metadata_scan, None);
    }

    /// Editing a rule (`persist_and_refresh`) issues a scan for the displayed tab, and removing the
    /// rule cancels it.
    ///
    /// Fails when: `persist_and_refresh` does not call the entry (even if a rule is added, the open
    /// list is not scanned until it is next re-listed and no badge appears) / the scan is not
    /// canceled when the demand disappears.
    #[test]
    fn rule_change_triggers_scan() {
        use crate::presentation::windows::window_state::TagController;
        let mut f = Fixture::new(vec![file("a.txt", 10), file("b.txt", 20)], &[], true);
        set_metadata_rule(&mut f, r"D:\elsewhere");
        replace_rules(&f, "width:>1", "");
        assert_eq!(
            f.tab().metadata_scan,
            None,
            "precondition: merely editing does not scan"
        );

        TagController::persist_and_refresh(&mut f.state);
        assert!(
            f.tab().metadata_scan.is_some(),
            "adding a metadata rule issues a scan for the displayed tab"
        );

        replace_rules(&f, "*.txt", "");
        TagController::persist_and_refresh(&mut f.state);
        assert_eq!(
            f.tab().metadata_scan,
            None,
            "the scan is canceled once the metadata rule is gone"
        );
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
    }

    /// Editing a rule also scans background tabs (switching tabs causes neither a re-listing nor a
    /// scan, so with only the displayed tab, the badges of the tab switched to would never appear).
    ///
    /// Fails when: `ensure_rule_metadata_scans` goes through only the displayed tab of each pane.
    #[test]
    fn rule_change_scans_background_tabs() {
        use crate::presentation::windows::window_state::TagController;
        let mut f = Fixture::new(vec![file("a.txt", 10), file("b.txt", 20)], &[], true);
        set_metadata_rule(&mut f, r"D:\elsewhere");
        // Send tab 0, which has the list, to the background.
        let pane = &mut f.state.ui.pane_manager.panes[0];
        let front = pane.add_tab(crate::domain::virtual_path::VirtualPath::from_string(
            r"D:\elsewhere",
        ));
        pane.set_active_tab_index(front);
        assert_ne!(f.state.ui.pane_manager.panes[0].active_tab_index(), 0);

        replace_rules(&f, "width:>1", "");
        TagController::persist_and_refresh(&mut f.state);
        assert!(
            f.state.ui.pane_manager.panes[0].tabs[0]
                .metadata_scan
                .is_some(),
            "a scan is issued for the background tab too"
        );
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
    }

    /// At startup, a list whose listing completed before the tag feature's enabled mark was set
    /// (before the color table was built) is also scanned by `ensure_tag_rule_scans`, right after
    /// the color table is built by the theme application.
    ///
    /// Fails when: the theme-application route does not restart the scan for rules with a metadata
    /// condition (badges on tabs restored at startup do not appear until the next navigation;
    /// found in the real-machine verification of #2578).
    #[test]
    fn theme_apply_starts_rule_scan_for_listings_completed_before_tags_were_enabled() {
        use crate::application::tag_manager::TagManager;
        use crate::application::tag_rule::TagRule;
        use crate::domain::config::AppConfig;
        use crate::domain::tag::TagColor;
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::theme::color_tokens::{AccentColors, ColorTokens};
        use crate::presentation::windows::window_state::LayoutController;
        let mut f = Fixture::new(vec![file("a.txt", 10), file("b.txt", 20)], &[], true);
        let store = Arc::new(TagManager::new());
        let tag = store.create("大きい", TagColor::Red).id;
        store.set_rules(vec![TagRule::new(tag, "width:>1", "", true)]);
        // The color table has not been built yet = the state right after startup.
        f.state.ui.tags = TagState::new(store);
        MetadataSortController::ensure_metadata_scan(&mut f.state, 0, 0);
        assert_eq!(
            f.tab().metadata_scan,
            None,
            "precondition: no scan at listing completion before the enabled mark is set"
        );

        f.state.ui.tags.refresh_colors(
            &ColorTokens::new(false, AccentColors::DEFAULT),
            &AppConfig::default(),
        );
        LayoutController::ensure_tag_rule_scans(&mut f.state);
        assert!(
            f.tab().metadata_scan.is_some(),
            "the scan is restarted right after the color table is built"
        );
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
    }

    /// The reissue after the window handle is settled cancels the in-flight scan issued before it
    /// was settled and issues a new scan (the completion notification of a pre-settlement scan may
    /// be discarded, so we do not keep waiting for it).
    ///
    /// Fails when: `ensure` does nothing and returns if a scan is in flight, so calling only
    /// `ensure` without canceling leaves the old scan (whose notification never arrives).
    #[test]
    fn resubmit_all_scans_replaces_scans_started_before_the_window_was_ready() {
        let mut f = Fixture::new(vec![file("a.txt", 10), file("b.txt", 20)], &[], true);
        set_metadata_rule(&mut f, "");
        MetadataSortController::ensure_metadata_scan(&mut f.state, 0, 0);
        let before = f
            .tab()
            .metadata_scan
            .expect("precondition: the scan is in flight");

        MetadataSortController::resubmit_all_scans(&mut f.state);

        let after = f
            .tab()
            .metadata_scan
            .expect("the reissued scan is in flight");
        assert_ne!(
            after, before,
            "the pre-settlement scan is replaced by a new scan"
        );
        f.probe.open_gate();
        wait_until_jobs_idle(&f.state);
    }

    /// The completion of a scan repaints even if the order does not change (because badges look up
    /// values when a row is drawn).
    ///
    /// Fails when: it does not repaint when `reordered == false` (in a list that stays in name
    /// order and where only the tags are decided by the scan, the pre-scan badges remain).
    #[test]
    fn scan_completion_invalidates_even_when_order_is_unchanged() {
        let mut f = Fixture::new(vec![file("a.txt", 10), file("b.txt", 20)], &[], false);
        set_metadata_rule(&mut f, "");
        MetadataSortController::ensure_metadata_scan(&mut f.state, 0, 0);
        wait_until_jobs_idle(&f.state);
        let completion = f.probe.take_done().pop().expect("completion notification");
        f.calls.lock().unwrap().clear();

        MetadataSortController::handle_scanned(&mut f.state, completion);

        assert_eq!(f.names(), vec!["a.txt", "b.txt"], "the order does not move");
        assert!(
            f.calls.lock().unwrap().iter().any(|c| c == "invalidate"),
            "it repaints even if the order does not move"
        );
    }
}
