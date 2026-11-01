//! Launching and ingesting scans for the item-state overlays (#479).
//!
//! Queries to [`OverlayProviderRegistry`] are **always made on a background thread**. The Git
//! provider launches `git`, and future cloud/VCS providers will go out to the network — for the
//! same reason as #1198, where a single `Path::exists()` blocked on SMB for 47 seconds, they must
//! never be called from the UI thread. The result comes back as
//! [`AppMessage::OverlayStatesScanned`], and the UI thread only puts it into the table and
//! repaints.
//!
//! # The unit of a scan is the folder
//!
//! Results are kept under `dir_key` and do not depend on the pane, so **only one scan is
//! submitted** no matter how many panes show the same folder. In exchange, the target items are
//! the **union over all panes** showing that folder. Looking at the list of just one pane would
//! drop an item from the scan targets when only another pane has been re-listed and holds the new
//! item (e.g. right after pressing F5 in only one of them), and the badge would be missing only on
//! that pane's row.
//!
//! # Do not run twice on the same folder (but do not drop the request)
//!
//! There are three routes that start a scan — "listing completed", "just after startup" and
//! "theme/settings reapplied" — and they get called overlapping within a short time. As with the
//! disk-space query (#1192), the **in-progress directory is held with a mark** so that a second
//! scan is not started on the same folder. The mark is released by `Drop` of [`ScanTicket`], so it
//! does not stay behind even when the thread could not be started.
//!
//! **A held request is remembered and run again exactly once after completion** (the same shape as
//! the home loading in #681). If it were dropped, then when the same folder is **re-listed** during
//! the scan — F5 and the completion of a file operation re-list all panes — only that request
//! would be lost. The side that finished looks only at "is this folder still shown", so it would
//! keep showing the **Git state from before the re-listing** until the next update (e.g. a newly
//! created file gets no untracked badge). A result with a remembered request is known to be stale,
//! so it is discarded without being ingested, and the states are collected again.
//!
//! # Do not stop midway
//!
//! A scan is not interrupted. The I/O for one directory is closed within a single call of
//! [`OverlayProvider::begin`](crate::application::overlay_provider::OverlayProvider::begin) (the
//! per-item queries are only table lookups), and that one call runs inside an external process, so
//! it cannot be interrupted anyway. A result that arrives after the user has moved away is
//! **received and then discarded** by [`OverlayController::handle_scanned`] (the result for a
//! directory that is not displayed is not put in).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::WindowState;
use crate::application::overlay_provider::OverlayStates;
use crate::domain::FileItem;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::itemviews::overlay_badges::dir_key;
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use windows::Win32::Foundation::HWND;

/// Marks for in-progress and pending scans (#479). The key is [`dir_key`].
#[derive(Default)]
struct ScanMarks {
    /// Directories being scanned.
    in_flight: HashSet<String>,
    /// Rescan requests that arrived during a scan. They are run again **exactly once after
    /// completion**.
    ///
    /// However many requests arrive, running again once is enough (the list at that moment is
    /// collected afresh each time).
    pending: HashSet<String>,
}

/// Scans in progress (#479).
#[derive(Default)]
pub struct OverlayScanState {
    marks: Arc<Mutex<ScanMarks>>,
}

/// A claim ticket for one scan in progress. **The mark is released on `Drop`** (the same shape as
/// `ProbeTicket` in #1192).
pub(crate) struct ScanTicket {
    key: String,
    marks: Arc<Mutex<ScanMarks>>,
}

impl Drop for ScanTicket {
    fn drop(&mut self) {
        if let Ok(mut marks) = self.marks.lock() {
            marks.in_flight.remove(&self.key);
        }
    }
}

impl OverlayScanState {
    /// Returns a claim ticket if the scan of `key` may start.
    ///
    /// If one is already running, returns `None` and **remembers the request as pending**
    /// ([`take_pending`](Self::take_pending) returns it after completion). If it were dropped
    /// instead of remembered, the result of a re-listing that happened during the scan would not
    /// be reflected (see the module documentation).
    fn begin(&self, key: &str) -> Option<ScanTicket> {
        let mut marks = self.marks.lock().ok()?;
        if !marks.in_flight.insert(key.to_string()) {
            marks.pending.insert(key.to_string());
            return None;
        }
        Some(ScanTicket {
            key: key.to_string(),
            marks: Arc::clone(&self.marks),
        })
    }

    /// Whether a rescan request for `key` arrived during the scan. **The mark is taken out and
    /// cleared** (it takes effect only once).
    fn take_pending(&self, key: &str) -> bool {
        self.marks
            .lock()
            .map(|mut marks| marks.pending.remove(key))
            .unwrap_or(false)
    }
}

pub struct OverlayController;

impl OverlayController {
    /// Collects, in the background, the states of the folder shown by that pane's active tab.
    ///
    /// **Call it after the listing is settled** (at the end of `apply_items_to_pane`). The scan
    /// covers all items the model holds (including those hidden by filtering), so calling it on a
    /// partial list puts states on only the items present at that moment.
    pub fn refresh_for_pane(state: &mut WindowState, pane_index: usize) {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let dir = pane.active_tab().navigator.get_current_path().clone();
        Self::refresh_dir(state, &dir);
    }

    /// Collects, in the background, the states of each displayed folder.
    ///
    /// Called just after startup (once the HWND is settled) and when the theme/settings are
    /// reapplied. Even when badges are enabled later in the settings, they appear without waiting
    /// for the next folder navigation.
    pub fn refresh_all_panes(state: &mut WindowState) {
        for dir in Self::distinct_active_dirs(state) {
            Self::refresh_dir(state, &dir);
        }
    }

    /// Starts the scan of one folder. **The unit of a scan is the folder, not the pane.**
    ///
    /// The scan results are kept under `dir_key` and do not depend on the pane, so submitting one
    /// scan is enough however many panes show the same folder (without deduplicating, the second
    /// one would set `pending` every time, and the round trip of discarding the result and running
    /// again would never end). In exchange, **the target items are the union over all panes
    /// showing that folder** — looking at the list of just one pane would drop an item from the
    /// scan targets when only another pane has been re-listed and holds the new item, and the
    /// badge would be missing only on that pane's row (PR#1300 review, round 3).
    ///
    /// Does nothing in any of these cases: badges are disabled (setting off / high contrast), no
    /// provider is registered, the destination for results is not settled, the list is empty, or
    /// the same folder is being scanned.
    fn refresh_dir(state: &mut WindowState, dir: &VirtualPath) {
        if !state.ui.overlay_badges.is_active() || state.services.overlay_providers.is_empty() {
            return;
        }
        // Do not run if there is no destination for the result. Even if run, the notification
        // would be discarded, and while the mark is held it would suppress the scan after the
        // destination is settled.
        let Some(hwnd) = state.ui.main_window else {
            return;
        };
        let key = dir_key(dir);
        // Take the mark **before collecting the list**. The routes that start a scan get called
        // overlapping, so the suppressed side would clone all the items only to throw them away (a
        // waste of the UI thread on a huge folder).
        let Some(ticket) = state.ui.overlay_scan.begin(&key) else {
            return; // The same folder is being scanned.
        };
        let items = Self::items_shown_in(state, &key);
        if items.is_empty() {
            return; // `ticket` is dropped here, and the mark is released too.
        }

        let registry = Arc::clone(&state.services.overlay_providers);
        Self::spawn_scan(registry, dir.clone(), items, key, ticket, hwnd.0 as isize);
    }

    /// Merges the items of the active tabs of all panes showing the folder `key`.
    ///
    /// Items hidden by filtering (#642) are collected too. If states are not put on items that are
    /// merely hidden, a list without badges appears for a moment as soon as the filter is cleared.
    ///
    /// Duplicates are deduplicated by path. Even when they show the same folder, how fresh the
    /// model is can differ per pane (e.g. right after pressing F5 in only one of them), so **all
    /// of them are added instead of choosing just one**.
    fn items_shown_in(state: &WindowState, key: &str) -> Vec<FileItem> {
        let mut by_path: HashMap<PathBuf, FileItem> = HashMap::new();
        for pane in &state.ui.pane_manager.panes {
            let tab = pane.active_tab();
            if dir_key(tab.navigator.get_current_path()) != key {
                continue;
            }
            let Some(lv) = tab.list_view.as_ref() else {
                continue;
            };
            lv.for_each_unfiltered_item(&mut |item| {
                by_path
                    .entry(item.path.clone())
                    .or_insert_with(|| item.clone());
            });
        }
        by_path.into_values().collect()
    }

    /// The folders shown by the active tabs (without duplicates). The submission unit of scans.
    fn distinct_active_dirs(state: &WindowState) -> Vec<VirtualPath> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut dirs = Vec::new();
        for pane in &state.ui.pane_manager.panes {
            let dir = pane.active_tab().navigator.get_current_path();
            if seen.insert(dir_key(dir)) {
                dirs.push(dir.clone());
            }
        }
        dirs
    }

    /// Runs the scan on a background thread and returns the result as
    /// [`AppMessage::OverlayStatesScanned`].
    fn spawn_scan(
        registry: Arc<crate::application::overlay_provider::OverlayProviderRegistry>,
        dir: VirtualPath,
        items: Vec<FileItem>,
        key: String,
        ticket: ScanTicket,
        hwnd_raw: isize,
    ) {
        let spawned = std::thread::Builder::new()
            .name("nf-overlay-scan".to_string())
            .spawn(move || {
                // Let providers that touch the shell (e.g. a future cloud sync state) use COM.
                // The Git provider does not, but initialization is cheap, and writing it per
                // provider would make only the forgotten ones fail silently.
                let _com = crate::infrastructure::com_scope::ComScope::new();
                let states = registry.scan(&dir, &items);
                // Release the mark first. Notify only after the UI can receive the result and
                // start the next scan.
                drop(ticket);
                if hwnd_raw != 0 {
                    post_app_message(
                        HWND(hwnd_raw as *mut _),
                        AppMessage::OverlayStatesScanned {
                            dir_key: key,
                            states: Box::new(states),
                        },
                    );
                }
            })
            .is_ok();
        if !spawned {
            log::warn!("[overlay] could not start the scan thread");
            // `ticket` has been moved and is not reached here (if `spawn` fails, the closure is
            // dropped as a whole and Drop runs), so the mark is released automatically.
        }
    }

    /// Ingests the states collected in the background into the table
    /// ([`AppMessage::OverlayStatesScanned`]).
    ///
    /// The following two are not ingested:
    ///
    /// - **The user navigated away during the scan.** Putting in the result for a folder that no
    ///   tab currently shows is seen by no one, and only the table grows.
    /// - **The same folder was re-listed during the scan** (a pending mark exists). This result is
    ///   the state from before the re-listing, so putting it in would leave stale badges until the
    ///   next update. It is discarded and collected again.
    pub fn handle_scanned(state: &mut WindowState, scanned_dir: String, states: OverlayStates) {
        // Always drop the mark regardless of whether the result is accepted (do not rerun on a
        // folder that is not displayed).
        let superseded = state.ui.overlay_scan.take_pending(&scanned_dir);
        let displayed = Self::displayed_dirs(state);
        if !displayed.contains(&scanned_dir) {
            return;
        }
        if superseded {
            Self::refresh_dir_by_key(state, &scanned_dir);
            return;
        }
        state
            .ui
            .overlay_badges
            .set_states(scanned_dir.clone(), states);
        // Drop the results for folders that no tab shows anymore. If they piled up every time the
        // user moved across tabs, the table would grow the longer the app is used.
        state.ui.overlay_badges.retain_dirs(&displayed);
        Self::invalidate_views_showing(state, &scanned_dir);
    }

    /// Reruns the scan on the folder `key`. The entry point for working through the re-listing
    /// request that arrived during a scan, after the scan has finished.
    ///
    /// The rerun is a single scan ([`refresh_dir`](Self::refresh_dir)), and the target items are
    /// the union over all panes showing that folder.
    fn refresh_dir_by_key(state: &mut WindowState, key: &str) {
        let Some(dir) = Self::distinct_active_dirs(state)
            .into_iter()
            .find(|dir| dir_key(dir) == key)
        else {
            // No pane shows it (the caller has already checked, so this is not normally reached).
            return;
        };
        Self::refresh_dir(state, &dir);
    }

    /// The set of [`dir_key`]s of the folders that some pane/tab currently shows.
    fn displayed_dirs(state: &WindowState) -> HashSet<String> {
        state
            .ui
            .pane_manager
            .panes
            .iter()
            .flat_map(|pane| pane.tabs.iter())
            .map(|tab| dir_key(tab.navigator.get_current_path()))
            .collect()
    }

    /// Repaints the views of the active tabs showing `scanned_dir`.
    ///
    /// Inactive tabs are not drawn, so they are left alone (when the user switches to one next,
    /// the decorator reads the same table and draws with the new state).
    fn invalidate_views_showing(state: &WindowState, scanned_dir: &str) {
        for pane in &state.ui.pane_manager.panes {
            let tab = pane.active_tab();
            if dir_key(tab.navigator.get_current_path()) != scanned_dir {
                continue;
            }
            if let Some(lv) = tab.list_view.as_ref() {
                lv.invalidate();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::item_model::OverlayCorner;
    use crate::application::overlay_provider::{
        OverlayProvider, OverlayProviderRegistry, OverlaySession,
    };
    use crate::domain::error::AppError;
    use crate::domain::file_system::FileType;
    use crate::domain::overlay_state::OverlayState;
    use crate::presentation::itemviews::overlay_badges::OverlayBadgeState;
    use crate::presentation::theme::color_tokens::{AccentColors, ColorTokens};
    use std::path::PathBuf;

    fn dir(path: &str) -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from(path))
    }

    fn item(dir: &str, name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("{dir}\\{name}")),
            FileType::File,
            0,
            None,
            0,
        )
    }

    struct AlwaysModified;
    struct AlwaysModifiedSession;

    impl OverlaySession for AlwaysModifiedSession {
        fn state(&self, _item: &FileItem) -> Option<OverlayState> {
            Some(OverlayState::Modified)
        }
    }

    impl OverlayProvider for AlwaysModified {
        fn id(&self) -> &'static str {
            "always"
        }
        fn corner(&self) -> OverlayCorner {
            OverlayCorner::BottomRight
        }
        fn begin(&self, _dir: &VirtualPath) -> Result<Option<Box<dyn OverlaySession>>, AppError> {
            Ok(Some(Box::new(AlwaysModifiedSession)))
        }
    }

    #[test]
    fn a_second_scan_of_the_same_folder_is_not_started() {
        // There are three routes that start a scan, and they overlap within a short time. Without
        // holding the mark, many `git` processes would be started for the same folder.
        let scan = OverlayScanState::default();
        let first = scan.begin("c:/repo");
        assert!(first.is_some(), "the first one starts");
        assert!(
            scan.begin("c:/repo").is_none(),
            "a second one started on the same folder"
        );
        // A different folder can be started independently.
        assert!(scan.begin("c:/other").is_some());

        drop(first);
        assert!(
            scan.begin("c:/repo").is_some(),
            "cannot resume after completion"
        );
    }

    /// A request held during a scan is remembered. If it were dropped, the result of a
    /// re-listing that happened during the scan would not be reflected until the next update.
    #[test]
    fn a_suppressed_request_is_remembered_once() {
        let scan = OverlayScanState::default();
        let ticket = scan.begin("c:/repo");
        assert!(!scan.take_pending("c:/repo"), "no request has arrived yet");

        // Even if a request arrives twice during the scan, running again once is enough.
        assert!(scan.begin("c:/repo").is_none());
        assert!(scan.begin("c:/repo").is_none());
        drop(ticket);

        assert!(
            scan.take_pending("c:/repo"),
            "the held request is not remembered"
        );
        assert!(
            !scan.take_pending("c:/repo"),
            "the mark is not cleared (it reruns repeatedly)"
        );
        // A folder that was not held gets no mark.
        assert!(!scan.take_pending("c:/other"));
    }

    #[test]
    fn a_dropped_ticket_releases_the_mark() {
        // The mark must not stay behind even when the thread could not be started. If it stayed,
        // that folder would never be scanned again.
        let scan = OverlayScanState::default();
        drop(scan.begin("c:/repo"));
        assert!(
            scan.begin("c:/repo").is_some(),
            "the mark of the scan that could not start is left behind"
        );
    }

    /// A result is discarded if the user navigated away during the scan (the same rule as
    /// `a_result_from_a_place_we_left_is_discarded` in #1192). If it were not discarded, the
    /// result for a folder unrelated to where the user is now would go into the table, and merely
    /// having a file with the same name would show another folder's state.
    #[test]
    fn a_result_from_a_folder_we_left_is_discarded() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state(); // The active one is `C:\`
        state.ui.overlay_badges.refresh_colors(
            &ColorTokens::new(false, AccentColors::DEFAULT),
            &crate::domain::config::AppConfig::default(),
        );
        let badges = state.ui.overlay_badges.clone();
        let here_path = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();
        let here = dir_key(&here_path);
        let left = dir_key(&dir("C:\\left"));
        let items = vec![item("C:", "a.txt")];
        let mut registry = OverlayProviderRegistry::new();
        registry.register(Arc::new(AlwaysModified));
        let states = registry.scan(&here_path, &items);

        // The result for a folder that no tab shows does not go in.
        OverlayController::handle_scanned(&mut state, left.clone(), states.clone());
        assert!(decorate_in(&badges, &left, &items[0]).overlays.is_empty());

        // The result for the displayed folder goes in.
        OverlayController::handle_scanned(&mut state, here.clone(), states);
        assert_eq!(decorate_in(&badges, &here, &items[0]).overlays.len(), 1);
    }

    /// If the same folder was re-listed during the scan, the finished result is **not ingested**
    /// (PR#1300 review P2). If it were ingested, the Git state from before the re-listing would
    /// remain until the next update even though the list changed through F5 or the completion of a
    /// file operation (e.g. a newly created file gets no untracked badge).
    #[test]
    fn a_result_superseded_by_a_relisting_is_not_applied() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        state.ui.overlay_badges.refresh_colors(
            &ColorTokens::new(false, AccentColors::DEFAULT),
            &crate::domain::config::AppConfig::default(),
        );
        let badges = state.ui.overlay_badges.clone();
        let here_path = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();
        let here = dir_key(&here_path);
        let items = vec![item("C:", "a.txt")];
        let mut registry = OverlayProviderRegistry::new();
        registry.register(Arc::new(AlwaysModified));
        let states = registry.scan(&here_path, &items);

        // Create the situation where a re-listing of the same folder arrives during the scan
        // (request a second one while the first one's mark is held).
        let ticket = state.ui.overlay_scan.begin(&here);
        assert!(ticket.is_some());
        assert!(
            state.ui.overlay_scan.begin(&here).is_none(),
            "it was not held"
        );
        drop(ticket);

        OverlayController::handle_scanned(&mut state, here.clone(), states.clone());
        assert!(
            decorate_in(&badges, &here, &items[0]).overlays.is_empty(),
            "a result overtaken by a re-listing is ingested"
        );

        // The pending mark is cleared after one use. The next result to arrive is ingested as
        // usual.
        OverlayController::handle_scanned(&mut state, here.clone(), states);
        assert_eq!(decorate_in(&badges, &here, &items[0]).overlays.len(), 1);
    }

    /// The unit of a scan is the folder, not the pane (PR#1300 review, round 2).
    ///
    /// Without deduplicating, when two panes show the same folder the second request sets
    /// `pending` every time, and the round trip of discarding the result and running again at
    /// every completion never ends (`git` keeps running without a result ever being applied). It
    /// also checks that different folders are not deduplicated (the guard in the opposite
    /// direction, against deduplicating too much).
    #[test]
    fn one_scan_per_folder_not_per_pane() {
        use crate::application::navigator::NavKind;
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, nav_commit, push_second_pane,
        };

        let mut state = create_test_state();
        push_second_pane(&mut state); // Both panes are `C:\`
        assert_eq!(state.ui.pane_manager.panes.len(), 2);
        assert_eq!(
            OverlayController::distinct_active_dirs(&state).len(),
            1,
            "scans are doubled up on two panes of the same folder"
        );

        let fs = state.services.file_system.clone();
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .navigator
            .begin_navigation(nav_commit("D:\\work", fs, NavKind::Push));
        assert_eq!(
            OverlayController::distinct_active_dirs(&state).len(),
            2,
            "panes of different folders are deduplicated too"
        );
    }

    /// The scan targets are the **union of the items of all panes** showing that folder
    /// (PR#1300 review, round 3).
    ///
    /// Looking at the list of just one pane would drop an item from the scan targets when only
    /// another pane has been re-listed and holds the new item (e.g. right after pressing F5 in
    /// only one of them), and the badge would be missing only on that pane's row. Moreover, the
    /// pending mark has been cleared, so it is not fixed until the next update.
    #[test]
    fn the_scan_covers_items_from_every_pane_showing_the_folder() {
        use crate::presentation::windows::window_state::DirectoryListingController;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_mock_list_view, create_test_state, push_second_pane,
        };
        use crate::tests::mocks::ui_mock::MockListView;

        let mut state = create_test_state();
        push_second_pane(&mut state); // Both panes are `C:\`
        let here = dir_key(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .navigator
                .get_current_path(),
        );

        // Pane 0 has the list from before the re-listing, and only pane 1 has the new item.
        attach_mock_list_view(&mut state);
        state.ui.pane_manager.panes[1].active_tab_mut().list_view =
            Some(Box::new(MockListView::new()));
        let old = vec![item("C:", "old.txt")];
        let fresh = vec![item("C:", "old.txt"), item("C:", "brand-new.txt")];
        DirectoryListingController::apply_items_to_pane(&mut state, 0, old, None, true)
            .expect("list of pane 0");
        DirectoryListingController::apply_items_to_pane(&mut state, 1, fresh, None, true)
            .expect("list of pane 1");

        let names: HashSet<String> = OverlayController::items_shown_in(&state, &here)
            .into_iter()
            .map(|i| i.name)
            .collect();
        assert!(
            names.contains("brand-new.txt"),
            "the list of the pane holding the new item is missing from the scan targets: {names:?}"
        );
        assert!(names.contains("old.txt"), "{names:?}");
    }

    /// While putting in the result for the displayed folder, the result for folders nobody shows
    /// is dropped. If they piled up every time the user moved across tabs, the table would grow
    /// the longer the app is used.
    #[test]
    fn applying_a_result_also_drops_folders_nobody_shows() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        state.ui.overlay_badges.refresh_colors(
            &ColorTokens::new(false, AccentColors::DEFAULT),
            &crate::domain::config::AppConfig::default(),
        );
        let badges = state.ui.overlay_badges.clone();
        let here_path = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();
        let here = dir_key(&here_path);
        let stale_path = dir("C:\\stale");
        let stale = dir_key(&stale_path);
        let stale_items = vec![item("C:\\stale", "a.txt")];
        let mut registry = OverlayProviderRegistry::new();
        registry.register(Arc::new(AlwaysModified));
        // Leave the result for a folder that was scanned in the past (but that no tab shows now).
        badges.set_states(stale.clone(), registry.scan(&stale_path, &stale_items));
        assert_eq!(
            decorate_in(&badges, &stale, &stale_items[0]).overlays.len(),
            1
        );

        let here_items = vec![item("C:", "b.txt")];
        OverlayController::handle_scanned(
            &mut state,
            here.clone(),
            registry.scan(&here_path, &here_items),
        );

        assert!(
            decorate_in(&badges, &stale, &stale_items[0])
                .overlays
                .is_empty(),
            "the result for a folder nobody shows is left over"
        );
        assert_eq!(
            decorate_in(&badges, &here, &here_items[0]).overlays.len(),
            1
        );
    }

    /// The result obtained through the decorator of the model showing `dir`.
    fn decorate_in(
        badges: &OverlayBadgeState,
        dir: &str,
        item: &FileItem,
    ) -> crate::application::item_model::ItemRoles {
        let mut roles = crate::application::item_model::ItemRoles::default();
        crate::application::item_model::RowDecorator::decorate(
            &badges.decorator(dir.to_string()),
            item,
            &mut roles,
        );
        roles
    }

    #[test]
    fn a_scan_result_shows_up_through_the_decorator() {
        // The chain scan -> table -> decorator must be connected.
        let badges = OverlayBadgeState::new();
        badges.refresh_colors(
            &ColorTokens::new(false, AccentColors::DEFAULT),
            &crate::domain::config::AppConfig::default(),
        );
        let mut registry = OverlayProviderRegistry::new();
        registry.register(Arc::new(AlwaysModified));

        let items = vec![item("C:\\repo", "a.txt")];
        let states = registry.scan(&dir("C:\\repo"), &items);
        // The table key is `dir_key` (= the canonical URL of `VirtualPath`). It is not the raw
        // path string, so both the putting-in side and the lookup side must go through the same
        // function.
        let key = dir_key(&dir("C:\\repo"));
        badges.set_states(key.clone(), states);

        assert_eq!(decorate_in(&badges, &key, &items[0]).overlays.len(), 1);
    }
}
