//! Switching the display to the Home screen (`home://`, #681) and loading its content.
//!
//! # Do not gather on the UI thread
//!
//! Everything the Home screen shows — drive enumeration, pin display-name resolution, Recent
//! `.lnk` resolution, icon resolution and disk space — **touches the file system and the shell**,
//! and blocks for seconds on a disconnected network drive or an unresponsive network share
//! (`Path::exists()` was measured waiting up to 47 seconds on SMB, #1198; `GetDiskFreeSpaceExW`
//! takes 5.8 seconds on a cold NAS, #881). So the whole collection runs on a background thread
//! and the result is sent back to the UI thread with [`AppMessage::HomeContentLoaded`]. The UI
//! thread only hands the received content to the view.
//!
//! While loading, the view keeps showing the previous content (an empty placeholder the first
//! time). Collapsing it to empty and refilling it makes the screen flicker for a moment every
//! time Home is opened.
//!
//! # One load at a time
//!
//! Navigating to Home, switching tabs and re-showing can happen in quick succession, so each
//! pane is limited to **one load in flight** ([`HomeLoadState`]). Without the limit, workers pile
//! up on a slow machine (the same practice as the status bar's disk space, #1192).

use super::WindowState;
use super::roles_controller::resolves_as_virtual;
use crate::application::home_model::build_home_model;
use crate::domain::file_system::FileType;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::home_root_filesystem::HOME_ROOT_PATH;
use crate::presentation::components::home_view::HomeContent;
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::HWND;

/// Upper limit of cards shown under "Recent Files". The Recent folder accumulates hundreds of
/// entries, so this cut-off avoids resolving `.lnk` files for entries that are not displayed.
/// Two rows' worth (4 cards × 2 rows on a wide screen) is the target.
const MAX_RECENT_CARDS: usize = 8;

/// Per-pane load state. The single load in flight is represented by a mark.
#[derive(Default)]
pub struct HomeLoadState {
    /// `true` while loading. Cleared by the worker's completion notification (on success or
    /// failure alike).
    in_flight: Arc<AtomicBool>,
    /// A refresh request that arrived during collection. Reload **exactly once more** after it
    /// completes.
    ///
    /// Drive hot-plug (#661) and pin additions/removals can also happen during collection. If
    /// the request were dropped, the update would be lost just for the one load that happened to
    /// be in progress, and stale cards would remain until the user leaves and comes back.
    /// However many requests arrive, one reload is enough (each load re-gathers the whole
    /// content as of that moment).
    pending: bool,
}

impl HomeLoadState {
    /// Whether collection may start. If it may, set the mark and return `true`.
    ///
    /// **If one is already running, remember the request and return `false`**
    /// ([`Self::take_resume`] returns it after completion).
    fn begin(&mut self) -> bool {
        if self.in_flight.swap(true, Ordering::SeqCst) {
            self.pending = true;
            return false;
        }
        self.pending = false;
        true
    }

    /// Clear the mark when the thread could not be spawned. If it stayed set, loading would never
    /// work again.
    fn cancel(&mut self) {
        self.in_flight.store(false, Ordering::SeqCst);
    }

    /// Whether collection has finished and a request arrived during it. If `true`, reload (once
    /// only).
    ///
    /// **Do not return `true` during collection (i.e. for the first notification).** Doing so
    /// would start another load without waiting for the second notification.
    fn take_resume(&mut self) -> bool {
        let resume = self.pending && !self.in_flight.load(Ordering::SeqCst);
        if resume {
            self.pending = false;
        }
        resume
    }
}

pub struct HomeController;

impl HomeController {
    /// Whether `path` is Home (`home://`).
    pub fn is_home(path: &VirtualPath) -> bool {
        matches!(path, VirtualPath::Physical(p) if p.to_string_lossy() == HOME_ROOT_PATH)
    }

    /// The [`VirtualPath`] of Home (`home://`). The only form for which [`Self::is_home`] returns
    /// `true`.
    pub fn home_path() -> VirtualPath {
        VirtualPath::Physical(std::path::PathBuf::from(HOME_ROOT_PATH))
    }

    /// Swap the visibility of the pane's Home view and list view to match the active tab's
    /// current location.
    ///
    /// If it is Home, this also triggers loading the content. **Call it from a place that is
    /// always passed through after navigation completes, a tab switch and a pane rebuild** (if
    /// only one of them calls it, the previous tab's display remains after switching tabs).
    pub fn sync(state: &mut WindowState, window: HWND, pane_index: usize) {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let home = Self::is_home(pane.get_current_path());
        if let Some(hv) = &pane.home_view {
            hv.set_visible(home);
        }
        if let Some(lv) = &pane.active_tab().list_view {
            lv.set_visible(!home);
        }
        if home {
            Self::load(state, window, pane_index);
        }
    }

    /// **Request a content reload from the panes that are showing Home.**
    ///
    /// The content of Home (drive configuration and pins) changes because of events outside
    /// Home:
    ///
    /// - Drive hot-plug (`WM_DEVICECHANGE` #661). The existing route updates only the tree's
    ///   "Drives" section and the DriveBar.
    /// - Adding or removing a pin. The existing `refresh_pinned_listings` re-lists only the panes
    ///   that are showing `pinned://`.
    ///
    /// Neither reaches the Home cards, so both call this. Panes that are not showing Home are left
    /// alone ([`sync`](Self::sync) loads when they next open Home).
    pub fn request_reload(state: &mut WindowState, window: HWND) {
        let targets: Vec<usize> = (0..state.ui.pane_manager.panes.len())
            .filter(|&i| Self::is_home(state.ui.pane_manager.panes[i].get_current_path()))
            .collect();
        for pane_index in targets {
            Self::load(state, window, pane_index);
        }
    }

    /// Gather the Home content on a background thread.
    ///
    /// If one is in progress, **only remember the request** and return
    /// ([`HomeLoadState::pending`]). If it were dropped without being remembered, a drive/pin
    /// change that happened during collection would not be reflected for that one load.
    fn load(state: &mut WindowState, window: HWND, pane_index: usize) {
        let entry = state.ui.home_load.entry(pane_index).or_default();
        if !entry.begin() {
            return; // One is already running. Reload after it completes.
        }
        let in_flight = entry.in_flight.clone();

        let local_fs = state.services.file_system.clone();
        let pinned = state.services.cloud_fs.pinned_folder_manager();
        // The card icons also go through the fetch tuning (#1374). This is a background thread,
        // but a clone is passed so that the decision and the learning (simplification caused by
        // a timeout) are shared with the UI thread side.
        let icon_tuning = state.ui.icons.clone();
        let hwnd_raw = window.0 as isize;

        let spawned = std::thread::Builder::new()
            .name("nf-home-load".to_string())
            .spawn(move || {
                // Resolving `.lnk` files (`IShellLinkW`) and fetching shell display names need
                // COM.
                let _com = crate::infrastructure::com_scope::ComScope::new();
                let post = |content: HomeContent| {
                    if hwnd_raw != 0 {
                        post_app_message(
                            HWND(hwnd_raw as *mut _),
                            AppMessage::HomeContentLoaded {
                                pane_index,
                                content: Box::new(content),
                            },
                        );
                    }
                };

                // First message: the cards without capacity. **Do not wait for the capacity.**
                // `GetDiskFreeSpaceExW` was measured taking 5.8 seconds on a cold NAS (#881),
                // and if nothing were shown until everything was ready, Home would stay at
                // "Loading…" in the meantime (on a real machine it sometimes did not appear even
                // after 9 seconds). The cards are shown first and only the bars are added later.
                let sources = collect_sources(&local_fs, &pinned, &icon_tuning);
                post(sources.to_content(&HashMap::new()));

                // Second message: with the capacity. The order does not change, so the view
                // keeps its scroll position.
                //
                // **Always send it, even if not a single capacity could be fetched.** The UI
                // thread decides on receiving the second message that "collection has finished"
                // and handles the refresh request that arrived during collection (`pending`).
                // If it were skipped, that request would be left behind on a configuration whose
                // capacity cannot be fetched.
                let capacities = probe_capacities(&sources.drives);
                in_flight.store(false, Ordering::SeqCst);
                post(sources.to_content(&capacities));
            })
            .is_ok();
        if !spawned {
            state.ui.home_load.entry(pane_index).or_default().cancel();
        }
    }

    /// Put the content gathered in the background into the view
    /// ([`AppMessage::HomeContentLoaded`]).
    ///
    /// If the user navigated away from Home during loading, **discard it**. Swapping in content
    /// unrelated to the current location behind the scenes is pointless, and it is reloaded the
    /// next time the user returns to Home.
    ///
    /// When collection has finished (i.e. this is the second message), the refresh request that
    /// arrived during collection is handled.
    pub fn handle_loaded(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        content: HomeContent,
    ) {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            // The pane itself disappeared during collection (2 panes → 1 pane, promotion after
            // closing the left pane). The worker still holds the pane number from when it was
            // submitted, so this notification has lost its destination. The load state is
            // cleaned up together (re-creating it with `entry().or_default()` would leave the
            // vanished pane's garbage behind). On the promotion side, `sync` re-reads it anyway.
            state.ui.home_load.remove(&pane_index);
            return;
        };
        let is_home = Self::is_home(pane.get_current_path());
        if is_home && let Some(hv) = &pane.home_view {
            hv.set_content(content);
        }

        // Pick up the refresh request that arrived during collection (hot-plug, pin changes)
        // exactly once, after collection has finished. If the user navigated away in the meantime
        // (`is_home == false`), it is discarded because it is loaded the next time Home is opened.
        let resume = state
            .ui
            .home_load
            .entry(pane_index)
            .or_default()
            .take_resume();
        if resume && is_home {
            Self::load(state, window, pane_index);
        }
    }

    /// A card was activated (`HVN_ITEM_ACTIVATED`). Open its destination.
    ///
    /// **Open it through the list's existing route as is.**
    ///
    /// - Drives and pinned folders go to [`open_pinned_listing_item`], the same as activating an
    ///   item of the `pinned://` listing. It restores the real location string (an absolute path
    ///   for local items, the canonical URL for cloud items) and navigates, and the route is
    ///   shared right up to showing the sign-in confirmation for a cloud service that is not
    ///   signed in.
    /// - Recent files go to
    ///   [`FileExecuteController::open_file_item`](super::FileExecuteController::open_file_item),
    ///   the same as Enter / double-click.
    ///
    /// Writing a separate branch here would create one more place that decides shortcut
    /// resolution and cloud external open (#857 / #1055).
    ///
    /// [`open_pinned_listing_item`]: crate::presentation::windows::listview_notify_handler::open_pinned_listing_item
    pub fn handle_activation(state: &mut WindowState, window: HWND, pane_index: usize) {
        let Some(card) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| p.home_view.as_ref())
            .and_then(|hv| hv.take_activated())
        else {
            return;
        };
        // Make the originating pane the target (the existing route looks at the active pane).
        state.ui.pane_manager.set_active_pane_index(pane_index);
        if card.is_file {
            super::FileExecuteController::open_file_item(
                state,
                pane_index,
                &card.target,
                &card.name,
                window,
            );
        } else {
            crate::presentation::windows::listview_notify_handler::open_pinned_listing_item(
                state,
                window,
                pane_index,
                &card.target.to_string_lossy(),
            );
        }
    }
}

/// Material gathered from the three sources (**runs on a background thread**).
///
/// The content that differs only in whether capacity is present is built twice, so the material
/// is gathered once and carried around.
struct HomeSources {
    drives: Vec<crate::domain::FileItem>,
    pinned: Vec<crate::domain::FileItem>,
    recent: Vec<crate::domain::FileItem>,
    /// Icon indexes in the cards' sequential order (the same as the layout's flat order).
    icons: Vec<i32>,
}

impl HomeSources {
    /// Build the display content with the given capacity table.
    fn to_content(&self, capacities: &HashMap<String, (u64, u64)>) -> HomeContent {
        HomeContent {
            loaded: true,
            model: build_home_model(&self.drives, capacities, &self.pinned, &self.recent),
            icons: self.icons.clone(),
        }
    }
}

/// The `(kind, display name)` passed to the icon resolution of one card (#1374 review finding).
///
/// **A "Recent" card is a real file**, so its kind and name are passed as they are. If every
/// card were resolved as `FileType::Directory` with an empty name, then on the routes that fall
/// to the simple icon (`simple` mode, simplification caused by a timeout) **a file would get the
/// folder icon**, and the extension setting (`simple_extensions`) would always miss because of
/// the directory check. In normal mode `SHGetFileInfoW` looks at the real entity, so no
/// difference shows up and only the simple side was broken.
///
/// Drives and pinned items are resolved as folders (a drive's simple icon becomes the folder
/// icon rather than the drive picture, which is the same cost as for simple icons in general).
fn card_icon_input(card: &crate::application::home_model::HomeCard) -> (FileType, &str) {
    match card.kind {
        crate::application::home_model::HomeCardKind::File { .. } => {
            (FileType::File, card.title.as_str())
        }
        _ => (FileType::Directory, ""),
    }
}

/// Gather the three sources and the icons (**runs on a background thread**). Capacity is not
/// included.
fn collect_sources(
    local_fs: &Arc<dyn crate::domain::FileSystem>,
    pinned: &Option<Arc<crate::application::pinned_folder_manager::PinnedFolderManager>>,
    icon_tuning: &crate::application::icon_tuning::IconTuning,
) -> HomeSources {
    use crate::infrastructure::drives_root_filesystem::build_drives_children;
    use crate::infrastructure::pinned_root_filesystem::build_pinned_children;
    use crate::infrastructure::recent_files::list_recent_files;

    let drives = build_drives_children(local_fs);
    let pinned_items = build_pinned_children(pinned);
    let recent = list_recent_files(MAX_RECENT_CARDS);

    // The icons do not depend on capacity, so they are resolved only once. The order must be the
    // cards' sequential order (i.e. the order `build_home_model` arranges them in).
    let icons = build_home_model(&drives, &HashMap::new(), &pinned_items, &recent)
        .sections
        .iter()
        .flat_map(|section| section.cards.iter())
        .map(|card| {
            let (file_type, name) = card_icon_input(card);
            crate::infrastructure::system_icon::resolve_icon(
                &card.target,
                file_type,
                name,
                resolves_as_virtual(&card.target),
                icon_tuning,
            )
            .index
        })
        .collect();

    HomeSources {
        drives,
        pinned: pinned_items,
        recent,
        icons,
    }
}

/// Fetch `(free, total capacity)` for each drive (**runs on a background thread**).
///
/// Drives that could not be fetched are left out (i.e. neither the bar nor the numbers are
/// shown). The dialog / long wait on media that is not ready or a disconnected network drive is
/// suppressed by `with_fail_critical_errors`.
fn probe_capacities(drives: &[crate::domain::FileItem]) -> HashMap<String, (u64, u64)> {
    crate::infrastructure::drives_root_filesystem::with_fail_critical_errors(|| {
        drives
            .iter()
            .filter_map(|item| {
                crate::presentation::utils::disk_free_total(&item.path)
                    .map(|value| (item.path.to_string_lossy().to_string(), value))
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Simulates the worker's completion (`in_flight` is cleared just before the second
    /// message).
    fn finish(load: &HomeLoadState) {
        load.in_flight.store(false, Ordering::SeqCst);
    }

    /// "Recent" cards are resolved as files (#1374 review finding).
    ///
    /// If every card were treated as a folder, then only on the routes that fall to the simple
    /// icon **a file would get the folder icon**, and the extension setting would always miss
    /// because of the directory check. Normal mode shows no difference because `SHGetFileInfoW`
    /// looks at the real entity, so **the kind and the name are pinned down here**.
    #[test]
    fn recent_cards_resolve_as_files_with_their_name() {
        use crate::application::home_model::{HomeCard, HomeCardKind};
        use std::path::PathBuf;

        let recent = HomeCard {
            title: "report.xlsx".to_string(),
            target: PathBuf::from(r"C:\Users\foo\Documents\report.xlsx"),
            kind: HomeCardKind::File {
                location: "Documents".to_string(),
            },
        };
        assert_eq!(card_icon_input(&recent), (FileType::File, "report.xlsx"));

        // Drives and pinned items are resolved as folders (the name is not used).
        let drive = HomeCard {
            title: "Windows (C:)".to_string(),
            target: PathBuf::from(r"C:\"),
            kind: HomeCardKind::Drive { capacity: None },
        };
        assert_eq!(card_icon_input(&drive), (FileType::Directory, ""));
        let pinned = HomeCard {
            title: "Documents".to_string(),
            target: PathBuf::from(r"C:\Users\foo\Documents"),
            kind: HomeCardKind::Folder,
        };
        assert_eq!(card_icon_input(&pinned), (FileType::Directory, ""));
    }

    /// A cloud pin does not pass its real path to the shell. The decision is delegated to the same
    /// [`resolves_as_virtual`] as the listing, so no second rule is created here.
    #[test]
    fn cloud_pins_are_resolved_as_virtual() {
        use std::path::Path;
        for target in [
            "gdrive://abc123",
            "https://contoso.sharepoint.com/sites/Team",
        ] {
            assert!(resolves_as_virtual(Path::new(target)), "{target}");
        }
        assert!(!resolves_as_virtual(Path::new(r"C:\Users\foo\Documents")));
    }

    /// Collection is one at a time. Navigating to Home, switching tabs and re-showing happen in
    /// quick succession, so without the limit workers pile up on a slow machine.
    #[test]
    fn only_one_collection_runs_at_a_time() {
        let mut load = HomeLoadState::default();
        assert!(load.begin(), "the first one can start");
        assert!(
            !load.begin(),
            "a second one is started while one is in progress"
        );

        finish(&load);
        assert!(load.begin(), "can start again after completion");
    }

    /// **A refresh request that arrives during collection is not dropped; reload exactly once
    /// after completion.**
    ///
    /// Drive hot-plug (#661) and pin additions/removals can also happen during collection. If the
    /// request were dropped, the update would be lost just for the one load that happened to be
    /// in progress, and stale cards would remain until the user leaves and comes back.
    #[test]
    fn a_request_during_collection_is_replayed_once() {
        let mut load = HomeLoadState::default();
        assert!(load.begin());

        // Refresh requests during collection (one reload is enough however many arrive).
        assert!(!load.begin());
        assert!(!load.begin());

        // At the time of the first notification, collection is still in progress. Reloading here
        // would start a second load without waiting for the second message.
        assert!(
            !load.take_resume(),
            "a reload is about to start during collection"
        );

        finish(&load);
        assert!(
            load.take_resume(),
            "the reload after completion did not happen"
        );
        assert!(!load.take_resume(), "reloading twice for a single request");
    }

    /// Do not reload if there is no refresh request (reloading on every completion notification
    /// would never stop).
    #[test]
    fn no_request_means_no_reload() {
        let mut load = HomeLoadState::default();
        assert!(load.begin());
        finish(&load);
        assert!(!load.take_resume());
    }

    /// The mark does not remain when the thread could not be spawned. If it remained, that pane
    /// could never load again.
    #[test]
    fn a_cancelled_start_releases_the_mark() {
        let mut load = HomeLoadState::default();
        assert!(load.begin());
        load.cancel();
        assert!(
            load.begin(),
            "the mark of the collection that could not start remains"
        );
    }
}
