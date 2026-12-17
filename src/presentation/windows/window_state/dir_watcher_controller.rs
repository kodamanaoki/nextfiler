use super::WindowState;
use super::{
    MetadataSortController, NavigationController, RolesController, StatusUiController,
    TreeController,
};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::specs::ListDiff;
use windows::Win32::Foundation::HWND;

/// Invalidate the persistent folder-size cache (#1415) for the targets of the watch events.
///
/// `dir` itself and its ancestors are always invalidated (a change underneath also affects the
/// ancestors' totals). The children the events point at are invalidated together with everything
/// under them — for a rename, both the old name and the new name (the old name no longer exists,
/// but if its key remained it would never be overwritten). On `overflow` (information lost) it is
/// unknown which child changed, so everything under `dir` is invalidated.
fn invalidate_folder_size_cache_for_events(
    cache: &crate::application::folder_size_cache::FolderSizeCache,
    dir: &std::path::Path,
    events: &[crate::domain::watcher::FsEvent],
    overflow: bool,
) {
    use crate::domain::watcher::FsEvent;
    cache.invalidate_with_ancestors(&VirtualPath::from_physical(dir.to_path_buf()));
    if overflow {
        cache.invalidate_subtree(&VirtualPath::from_physical(dir.to_path_buf()));
        return;
    }
    for event in events {
        match event {
            FsEvent::Added(name) | FsEvent::Removed(name) | FsEvent::Modified(name) => {
                cache.invalidate_subtree(&VirtualPath::from_physical(dir.join(name)));
            }
            FsEvent::Renamed { old_name, new_name } => {
                cache.invalidate_subtree(&VirtualPath::from_physical(dir.join(old_name)));
                cache.invalidate_subtree(&VirtualPath::from_physical(dir.join(new_name)));
            }
            FsEvent::Overflow => {}
        }
    }
}

pub struct DirWatcherController;

impl DirWatcherController {
    /// Re-attach the local-folder watch (#536) to match the specified pane's current path.
    ///
    /// For a `Physical` folder (when it is not yet watched, or the watched target differs), create
    /// a `DirectoryWatcher` and stop the previously watched old folder via `Drop`. For a non-local
    /// location (cloud / archive / Shell), remove the watch. Re-attaching to the same path is a
    /// no-op (this avoids a pointless re-attach on refresh).
    ///
    /// This is called from the UI thread (navigation complete, tab switch, pane count change), but
    /// neither attaching with `watch()` nor the `Drop` of the old watch blocks (#1214). Opening and
    /// closing the handle is done on the worker side, and an open failure (a path with no real
    /// entity, a temporary network drop, etc.) is recovered by the worker itself through retries
    /// (it cannot be observed from here, and the same-path guard prevents re-attaching).
    ///
    /// **The auto-update tuning (#1375) takes effect by squashing the "path we want to watch".**
    /// While paused, when an exclusion pattern matches, or when the item count is at or above the
    /// threshold, it falls to `None` and the watch is removed through the same route as a
    /// non-local display. Because it is squashed **before** the same-path guard, a watch that is
    /// already attached also drops the moment the policy changes (structurally, there is no hole
    /// where a folder that has grown past the threshold keeps being watched).
    pub fn reattach_watcher(state: &mut WindowState, window: HWND, pane_index: usize) {
        // The watch is attached through the FileSystem capability (#693). Without depending on the
        // Win32 watcher directly, it relies on the implementation `as_watchable()` returns (for the
        // local file system, a ReadDirectoryChangesW wrapper).
        let fs = state.services.file_system.clone();
        let new_path = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| {
                p.active_tab()
                    .navigator
                    .get_current_path()
                    .as_physical_path()
                    // A pseudo Physical path (onedrive-root:// etc.) has is_absolute=false. It is
                    // not a real local directory and cannot be watched with
                    // ReadDirectoryChangesW, so it is treated as non-local (the same guard as the
                    // tree watch reconcile_tree_watchers).
                    .filter(|p| p.is_absolute())
            })
            .cloned();
        // Auto-update tuning (#1375). The item count is known **only while this pane is currently
        // showing that folder**, so the material for the decision is taken from the same pair.
        let new_path = new_path.filter(|path| {
            state
                .ui
                .watch
                .allows(path, Self::watched_item_count(state, pane_index))
        });

        // Make `dir_watchers` follow the pane count (elements that disappear on shrinking are
        // stopped by Drop).
        let pane_count = state.ui.pane_manager.panes.len();
        state.ui.dir_watchers.resize_with(pane_count, || None);
        let Some(slot) = state.ui.dir_watchers.get_mut(pane_index) else {
            return;
        };

        match new_path {
            Some(path) => {
                // Do nothing if the same path is already being watched.
                if let Some(active) = slot
                    && active.path == path
                {
                    return;
                }
                // Stop the old watch before attaching the new one (on creation failure, fall back
                // to no watch).
                *slot = None;
                // HWND is not Send, so capture it as an isize and restore it inside the callback
                // to post AppMessage::FsChanged (the infra layer does not know WM_APP, #685).
                let hwnd_raw = window.0 as isize;
                let on_fs_changed = move || {
                    crate::presentation::windows::main_window::app_message::post_app_message(
                        windows::Win32::Foundation::HWND(hwnd_raw as *mut _),
                        crate::presentation::windows::main_window::app_message::AppMessage::FsChanged {
                            pane_index,
                        },
                    );
                };
                // Differential list update (#548): pass the shared sequence in which the watch
                // thread accumulates FsEvents.
                let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
                // A file system that does not support watching (`as_watchable()==None`) does not
                // reach here (the display is always local Physical). Even if it does, fall back
                // to no watch.
                // The debounce window is handed over once per watch (#1375). When it changes
                // through a settings change, `on_settings_changed` re-attaches all watches.
                let debounce = state.ui.watch.debounce();
                let watch_result = fs.as_watchable().map(|w| {
                    w.watch(
                        &path,
                        Box::new(on_fs_changed),
                        Some(events.clone()),
                        debounce,
                    )
                });
                match watch_result {
                    Some(Ok(watcher)) => {
                        // Also watch the parent directory so that a notification is sent when the
                        // displayed folder itself is deleted or renamed (#552). With `events=None`
                        // it only gives the "something changed" notification. On creation failure
                        // (a drive root with no parent, etc.), fall back to no parent watch.
                        let parent_watcher = path.parent().and_then(|parent| {
                            fs.as_watchable().and_then(|w| {
                                w.watch(
                                    parent,
                                    Box::new(move || {
                                        crate::presentation::windows::main_window::app_message::post_app_message(
                                            windows::Win32::Foundation::HWND(hwnd_raw as *mut _),
                                            crate::presentation::windows::main_window::app_message::AppMessage::FsChanged {
                                                pane_index,
                                            },
                                        );
                                    }),
                                    None,
                                    debounce,
                                )
                                .ok()
                            })
                        });
                        *slot = Some(
                            crate::presentation::windows::window_state::state::ActiveDirWatcher {
                                path,
                                watcher,
                                events,
                                parent_watcher,
                            },
                        );
                    }
                    Some(Err(e)) => {
                        log::warn!("Failed to watch directory {:?}: {}", path, e);
                    }
                    None => {
                        log::warn!("File system is not watchable for {:?}", path);
                    }
                }
            }
            None => {
                // Non-local display: remove this pane's watch.
                *slot = None;
            }
        }

        // Following the search result listing (`search://`) (#2250). The entrance that attaches
        // watches is confined to this one place.
        DirWatcherController::reattach_search_watcher(state, window, pane_index);
    }

    /// Re-attach the recursive watch for each origin of the search result listing (`search://`)
    /// (#2250).
    ///
    /// It is attached only when all of the following hold:
    /// - The pane's current location is `VirtualPath::Search { .. }`.
    /// - Auto-update is not paused.
    /// - `navigator.get_current_fs().as_live_search()` is `Some` (only a local search with the
    ///   Walk/Index strategy; the empty-folder condition and server-side search are excluded).
    ///
    /// The origins are only those of [`LiveSearchFileSystem::watch_roots`] for which
    /// `state.ui.watch.allows` is true. **The item-count threshold is not applied** — the load of a
    /// recursive watch is decided not by the number of results but by the size under the origin,
    /// which cannot be known without scanning. When it cannot be known, we fall to the side of
    /// attaching (the same asymmetry as `docs/dev/architecture/directory_watcher.md`). If no
    /// origin remains, nothing is attached.
    ///
    /// The watch goes through `state.services.file_system.as_watchable()` (the local file system;
    /// the pane's `navigator.get_current_fs()` is the `SearchFileSystem` itself and has no
    /// `as_watchable()`) — the same route as the local-folder watch (#536).
    ///
    /// [`LiveSearchFileSystem::watch_roots`]: crate::domain::live_search::LiveSearchFileSystem::watch_roots
    fn reattach_search_watcher(state: &mut WindowState, window: HWND, pane_index: usize) {
        let pane_count = state.ui.pane_manager.panes.len();
        state.ui.search_watchers.resize_with(pane_count, || None);

        fn clear(state: &mut WindowState, pane_index: usize) {
            if let Some(slot) = state.ui.search_watchers.get_mut(pane_index) {
                *slot = None;
            }
        }

        let Some((listing, fs)) = state.ui.pane_manager.panes.get(pane_index).map(|p| {
            (
                p.active_tab().navigator.get_current_path().clone(),
                p.active_tab().navigator.get_current_fs(),
            )
        }) else {
            clear(state, pane_index);
            return;
        };
        // Do not attach while auto-update is paused (`allows` also checks it, but it is checked
        // explicitly here too in order to skip the origin resolution and the FS capability query
        // themselves).
        if !matches!(listing, VirtualPath::Search { .. }) || state.ui.watch.is_paused() {
            clear(state, pane_index);
            return;
        }

        let Some(live) = fs.as_live_search() else {
            clear(state, pane_index);
            return;
        };
        let roots: Vec<std::path::PathBuf> = live
            .watch_roots()
            .into_iter()
            .filter(|root| state.ui.watch.allows(root, None))
            .collect();
        if roots.is_empty() {
            clear(state, pane_index);
            return;
        }

        // Do nothing if the listing is the same, the origin sequence is the same, and every watch
        // is still running. When an origin folder disappears the watch silently ends (#572), so
        // unless liveness is checked too, even F5 does not re-attach it (self-review medium). A
        // re-attached watch retries the open until the origin comes back (#1214).
        if let Some(Some(active)) = state.ui.search_watchers.get(pane_index)
            && active.listing == listing
            && active.roots.len() == roots.len()
            && active
                .roots
                .iter()
                .zip(roots.iter())
                .all(|(rw, r)| &rw.root == r && rw.watcher.is_alive())
        {
            return;
        }

        // Stop the old watch before attaching the new one.
        clear(state, pane_index);

        let watch_fs = state.services.file_system.clone();
        let hwnd_raw = window.0 as isize;
        let debounce = state.ui.watch.debounce();
        let mut root_watches = Vec::new();
        for root in roots {
            let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let on_fs_changed = move || {
                crate::presentation::windows::main_window::app_message::post_app_message(
                    windows::Win32::Foundation::HWND(hwnd_raw as *mut _),
                    crate::presentation::windows::main_window::app_message::AppMessage::FsChanged {
                        pane_index,
                    },
                );
            };
            let watch_result = watch_fs.as_watchable().map(|w| {
                w.watch_subtree(
                    &root,
                    Box::new(on_fs_changed),
                    Some(events.clone()),
                    debounce,
                )
            });
            match watch_result {
                Some(Ok(watcher)) => {
                    root_watches.push(
                        crate::presentation::windows::window_state::state::SearchRootWatch {
                            root,
                            watcher,
                            events,
                        },
                    );
                }
                Some(Err(e)) => {
                    log::warn!("Failed to watch search root {:?}: {}", root, e);
                }
                None => {
                    log::warn!("File system is not watchable for search root {:?}", root);
                }
            }
        }
        if root_watches.is_empty() {
            return;
        }
        if let Some(slot) = state.ui.search_watchers.get_mut(pane_index) {
            *slot = Some(
                crate::presentation::windows::window_state::state::ActiveSearchWatch {
                    listing,
                    roots: root_watches,
                    cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                },
            );
        }
    }

    /// Toggle the pause of auto-update (directory watching) (#1375). Returns `true` if it is
    /// paused **after** the toggle.
    ///
    /// Pausing drops all the list, parent and tree watches, and also makes the existence-check
    /// timer idle ([`Self::check_panes_self_deletion`]). Resuming re-attaches the watches and then
    /// **takes in again the changes that happened while it was stopped** — merely re-attaching
    /// would leave both the list and the tree stale, because no event ever arrives for a
    /// creation/deletion that happened while paused.
    pub fn toggle_auto_update(state: &mut WindowState, window: HWND) -> bool {
        let paused = state.ui.watch.toggle_paused();
        Self::reapply_watch_policy(state, window);
        if !paused {
            Self::resync_after_resume(state, window);
        }
        StatusUiController::update_status_info(state);
        paused
    }

    /// Realign all watches to the current policy (pause, exclusions, threshold, debounce window)
    /// (#1375).
    ///
    /// **Drop everything once, then re-attach.** The re-attach has a "do nothing for the same
    /// path" guard, so changes that do not change the path (the debounce window, an added
    /// exclusion, a changed threshold) are not reflected unless the watches are dropped first. It
    /// is passed through by 4 routes: the pause toggle, a settings change, drive ejection (#1495)
    /// and network drive disconnection (#1378) (the latter two via
    /// `EjectController::reapply_everywhere` and `AppMessage::ReapplyWatchPolicy`), all of which
    /// are explicit user operations, so the cost of re-attaching is not a problem.
    pub fn reapply_watch_policy(state: &mut WindowState, window: HWND) {
        state.ui.dir_watchers.clear();
        state.ui.search_watchers.clear();
        state.ui.tree_watch.watchers.clear();
        Self::reattach_all_watchers(state, window);
        TreeController::reconcile_tree_watchers(state, window);
    }

    /// When auto-update resumes, take in again the changes from while it was stopped (#1375).
    ///
    /// The lists re-list all panes (a pane that is not active was also stopped, so it is just as
    /// stale), and the tree re-fetches the children of the same nodes that are watched. Both ride
    /// on the existing asynchronous routes (listing job / expansion job), so the UI thread does
    /// not stall.
    pub(crate) fn resync_after_resume(state: &mut WindowState, window: HWND) {
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            let _ = NavigationController::refresh_pane(state, pane_index, None);
        }
        TreeController::reload_watched_nodes(state, window);
    }

    /// Re-attach every pane's watch to the currently displayed folder (#536). Called when panes
    /// are added or removed, or when closing the left pane shifts the indexes (pane 1 → 0
    /// promotion), to map each index's watch target correctly again. Surplus slots are truncated
    /// by `resize_with` and stopped by Drop.
    pub fn reattach_all_watchers(state: &mut WindowState, window: HWND) {
        let pane_count = state.ui.pane_manager.panes.len();
        state.ui.dir_watchers.resize_with(pane_count, || None);
        state.ui.search_watchers.resize_with(pane_count, || None);
        for pane_index in 0..pane_count {
            DirWatcherController::reattach_watcher(state, window, pane_index);
        }
    }

    /// The **real local directory** the pane is showing (the path that is the target of the
    /// existence check and the watch).
    ///
    /// A pseudo Physical path (`onedrive-root://` etc.) has `is_absolute=false`; it is not a real
    /// local directory and cannot be watched with `ReadDirectoryChangesW` either, so it is treated
    /// as non-local (the same guard as the tree watch `reconcile_tree_watchers`). Cloud / archive
    /// / Shell are also `None`.
    fn watched_local_path(state: &WindowState, pane_index: usize) -> Option<std::path::PathBuf> {
        state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| {
                p.active_tab()
                    .navigator
                    .get_current_path()
                    .as_physical_path()
                    .filter(|p| p.is_absolute())
            })
            .cloned()
    }

    /// The "item count of the folder this pane is showing" passed to the item-count threshold
    /// (#1375).
    ///
    /// While a listing is in progress this returns `None` (i.e. unknown). A streaming model has
    /// only been filled partway, and deciding on that count would make **the larger the folder,
    /// the more it looks "still small"**, slipping past the threshold. When the listing completes,
    /// `handle_list_dir_complete` goes through this function's caller (`reattach_watcher`), so the
    /// decision with the settled count is always made there.
    ///
    /// The count is taken from the same "the model is the only holder" (#625) as the status bar's
    /// display. Watch events also arrive for rows hidden by a filter, so **all** items are used,
    /// not the visible count.
    fn watched_item_count(state: &WindowState, pane_index: usize) -> Option<usize> {
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        let tab = pane.active_tab();
        if tab.in_flight_listing.is_some() {
            return None;
        }
        tab.list_view.as_ref().map(|lv| lv.total_item_count())
    }

    /// Check whether the displayed local folder itself was deleted/renamed externally, and if it
    /// is gone, navigate to the nearest existing ancestor (#552). Returns `true` when it fell
    /// back, and the caller (the `AppMessage::FsChanged` handler) skips the differential
    /// application.
    ///
    /// The parent directory watch (#552) sends a notification even for the folder's own
    /// deletion/rename, which the self-watcher cannot report, but the notification is only a
    /// "trigger to re-check" and the existence check is the real decision. This also makes it
    /// robust against a missed parent notification (a bulk deletion in a deep hierarchy, etc.).
    /// For a non-local display, or when the folder is alive, it returns `false` (proceeding to the
    /// conventional differential application).
    ///
    /// **The decision uses [`path_presence`] and not `Path::exists()` (#1198).** The latter opens
    /// a handle with `CreateFileW`, so on a network drive it can fail to return for tens of
    /// seconds. This is a synchronous route that decides on the spot whether to apply the diff, so
    /// the decision itself must be light. The check from the periodic timer is not called
    /// synchronously but goes through [`Self::check_panes_self_deletion`].
    ///
    /// [`path_presence`]: crate::presentation::utils::path_presence
    pub fn handle_self_deletion(state: &mut WindowState, window: HWND, pane_index: usize) -> bool {
        // Do not dispose of the pane while auto-update is paused (#1375, PR#1640 review P2). **Even
        // if the watches are dropped at the moment of pausing, an `FsChanged` posted just before it
        // remains in the queue.** Processing it as it is would make the pane move to an ancestor on
        // its own after "Auto update paused" has been shown. A change missed is picked up by the
        // resync on resume.
        if state.ui.watch.is_paused() {
            return false;
        }
        // A non-local display is out of scope (cloud / archive / Shell).
        let Some(current) = DirWatcherController::watched_local_path(state, pane_index) else {
            return false;
        };
        // Dispose only when it is "definitely gone". Cases where it cannot be determined, such as
        // a network drop, are treated as alive (#1198).
        if !crate::presentation::utils::path_presence(&current).is_missing() {
            return false;
        }
        // Fall back to the nearest existing ancestor. The ancestor search runs only here for the
        // first time (it is a route taken only when it is known to be gone, so the cost while it
        // is alive is zero).
        DirWatcherController::apply_fallback(state, window, pane_index, || {
            nearest_existing_ancestor(&current, |p| {
                !crate::presentation::utils::path_presence(p).is_missing()
            })
            .map(VirtualPath::from_physical)
        });
        true
    }

    /// The location the pane is showing (local or non-local alike).
    fn current_pane_path(state: &WindowState, pane_index: usize) -> Option<VirtualPath> {
        state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.get_current_path().clone())
    }

    /// Dispose of a pane judged to be "gone" (#552). This is the shared point that **aligns the
    /// behavior after the judgment in one place** for the synchronous route
    /// ([`Self::handle_self_deletion`]) and the completion of the background check
    /// ([`Self::handle_existence_probed`]). All 4 routes — local and non-local, with a watch
    /// (periodic timer) and without one (once after a listing) — enter here.
    ///
    /// `ancestor` is received lazily so that, when the in-flight guard below applies, even the
    /// file system queries of the ancestor search are skipped.
    ///
    /// **There are two ways to dispose, and only the setting chooses (#1991).** By default it
    /// moves to an ancestor as before, and with `watch.on_folder_gone = "close-tab"` it closes the
    /// tab. **Whichever is chosen, "when to dispose" does not change** — the judgment (only
    /// `Missing` counts as gone, nothing moves while paused, it is deferred during a listing, and
    /// nothing happens if every ancestor is gone) stays shared above this point, and the setting
    /// replaces only the verb. In particular, because **it closes only when an ancestor was
    /// found**, removing a removable drive or unmapping (#661) disappears together with the
    /// fallback destination and falls to "do nothing", so no separate condition for closing is
    /// needed.
    fn apply_fallback(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        ancestor: impl FnOnce() -> Option<VirtualPath>,
    ) {
        // It is gone, but if a listing is already in progress in this pane, do not resubmit the
        // fallback (#552 PR #555 P1). A deleted folder's `current_path` is not updated until the
        // listing completes, so if the existence-check timer re-ran `request_navigation` every
        // second it would keep canceling the in-flight ancestor listing, and on a slow FS
        // (network / huge directory) the fallback would never complete.
        if state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .is_some_and(|p| p.active_tab().in_flight_listing.is_some())
        {
            return;
        }
        // If every ancestor is gone (in theory the drive vanished), do nothing (the leftovers
        // remain, but a destination is not forced).
        let Some(ancestor) = ancestor() else {
            return;
        };
        // The setting is read every time a pane is disposed of (the same convention as the new-tab
        // route in `tab_ops`, so that it takes effect from the first time right after it is
        // changed in the settings dialog). This is a rare route taken only when the folder is
        // known to be definitely gone, so parsing the TOML is not noticeable.
        let closes_tab = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default()
            .closes_tab_when_folder_gone();
        if closes_tab && DirWatcherController::close_gone_tab(state, window, pane_index) {
            return;
        }
        NavigationController::navigate_to_path_as_fallback(
            state, window, pane_index, ancestor, None,
        );
    }

    /// Close the tab that was showing the vanished folder (#1991). Returns `true` if it actually
    /// closed.
    ///
    /// The closing is delegated to [`tab_ops::close_tabs`] — the cleanup after closing a tab
    /// (swapping with Home, re-listing, re-attaching watches, Panel notification, focus
    /// restoration, layout) was unified there in #1428, and rewriting it here would drop one of
    /// them.
    ///
    /// **The last tab is not closed** (a rule of `close_tabs`). In that case `false` is returned
    /// and the caller falls to moving to an ancestor, which is the "fallback destination"; it
    /// neither disposes of the pane nor jumps to `home://` depending on the tab count — if the
    /// fallback destination changed with the count, what happens could not be explained for the
    /// same setting.
    ///
    /// The closing is announced with a toast. When it moves to an ancestor, a trace of the move
    /// remains in the address bar and the tree, but when a tab disappears nothing remains on the
    /// screen. The name goes through [`display_safe`] (#1987) — even if the vanished name is
    /// something like `photo\u{202E}gnp.exe`, its spelling is not shown as it is.
    ///
    /// **It is not left in the closed-tab record (#1343).** `close_tabs` pushes one entry, but
    /// what is closed here is a location judged "definitely gone" — if it stayed in the record,
    /// "reopen closed tab" would open that location and fail to list it, then close it again with
    /// the same judgment, and **the same entry would keep returning to the top** (self-review
    /// high). The tab the user closed on their own, lying beneath it, could never be reached. The
    /// one entry pushed right after closing is taken out and discarded.
    ///
    /// [`tab_ops::close_tabs`]: crate::presentation::keyboard::tab_ops::close_tabs
    /// [`display_safe`]: crate::domain::suspicious_name::display_safe
    fn close_gone_tab(state: &mut WindowState, window: HWND, pane_index: usize) -> bool {
        use crate::presentation::components::toast_notification::ToastOptions;

        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        let active = pane.active_tab_index();
        // Take the name before closing (after closing, `pane` points at a different tab).
        let name = gone_display_name(pane.get_current_path());

        if !unsafe {
            crate::presentation::keyboard::tab_ops::close_tabs(state, window, pane_index, &[active])
        } {
            return false;
        }
        // A vanished location cannot be reopened (see the explanation above). `close_tabs` pushes
        // exactly one entry with `&[active]`, so that one entry is discarded.
        let _ = state.ui.pane_manager.pop_closed_tab();

        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::info(crate::fl!(
                "toast-tab-closed-folder-gone",
                name = name
            )));
        }
        true
    }

    /// Start verifying, **on a background thread**, that the **local** folders all panes are
    /// showing are alive (#552 / #1198). An external deletion at a level above the parent cannot
    /// be detected by the watch, so this is called every second from the existence-check timer
    /// (`WM_TIMER`).
    ///
    /// **The UI thread calls no file system API at all here.** Even after moving the decision to
    /// the light `GetFileAttributesW`, running a query over the network on the UI thread every
    /// second is the same gamble that was lost in #1192. The result comes back as
    /// `AppMessage::FolderExistenceProbed` and [`Self::handle_existence_probed`] receives it.
    /// There is only one worker per pane (the `folder_existence` claim ticket).
    ///
    /// **A non-local display (cloud, connection file system, archive) is not looked at here
    /// (#1310).** The means of decision is one round trip to a service rather than
    /// `GetFileAttributesW`, so running it every second would keep hitting the API once per pane
    /// (quota, billing, rate limits). A file system without a watch is instead verified only once,
    /// **right after the listing finishes** ([`Self::begin_existence_probe`]). Only how it is
    /// triggered differs by whether there is a watch; the decision and the ancestor search take
    /// the same route.
    pub fn check_panes_self_deletion(state: &mut WindowState, window: HWND) {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };

        let hwnd_raw = window.0 as isize;
        for (pane_index, path) in Self::panes_to_probe(state) {
            crate::presentation::windows::window_state::folder_existence::begin_probe(
                &state.ui.folder_existence,
                pane_index,
                |ticket| {
                    let probe_path = path.clone();
                    let spawned = std::thread::Builder::new()
                        .name("nf-folder-exists".to_string())
                        .spawn(move || {
                            // Finish the ancestor search too on the worker side. It hits the file
                            // system once per ancestor traversed, so going back to the UI thread
                            // first would be too late.
                            let fallback = DirWatcherController::probe_fallback(&probe_path)
                                .map(VirtualPath::from_physical);
                            // Clear the mark first. Notify only after the UI can receive the
                            // result and trigger the next check.
                            drop(ticket);
                            if hwnd_raw != 0 {
                                post_app_message(
                                    HWND(hwnd_raw as *mut _),
                                    AppMessage::FolderExistenceProbed {
                                        pane_index,
                                        path: VirtualPath::from_physical(probe_path),
                                        fallback,
                                    },
                                );
                            }
                        });
                    // `thread::spawn` panics on a creation failure (this is a route from the UI
                    // thread, so the whole process would go down). Receive it with `Builder` and
                    // leave it to the next timer.
                    if let Err(e) = spawned {
                        log::warn!("Failed to spawn folder existence probe: {e}");
                    }
                },
            );
        }
    }

    /// The panes for which the periodic timer triggers an existence check, and the paths to check.
    ///
    /// The decision part of [`Self::check_panes_self_deletion`] is separated in order to **make
    /// the conditions for not triggering verifiable from tests**. The check goes out to a
    /// background thread and can finish immediately, so observing "did the worker wake up" after
    /// the fact would be green only on a fast machine (the trace of it waking up is gone). If only
    /// the decision is made a pure function, the conditions can be verified deterministically from
    /// the state.
    ///
    /// Three are excluded:
    ///
    /// - **While auto-update is paused** (#1375). If only the watches were stopped and this kept
    ///   running, a pane that was meant to be stopped would **move to an ancestor on its own**
    ///   (this check goes as far as navigating if the folder is gone). The cost of waking up as
    ///   many background threads as there are panes every second also stops.
    /// - **A non-local display** (cloud, connection file system, archive). The separate route of
    ///   #1310 handles it.
    /// - **A pane with a listing in progress.** It cannot fall back (PR #555 P1), so the check
    ///   is skipped altogether.
    fn panes_to_probe(state: &WindowState) -> Vec<(usize, std::path::PathBuf)> {
        if state.ui.watch.is_paused() {
            return Vec::new();
        }
        (0..state.ui.pane_manager.panes.len())
            .filter(|pane_index| {
                !state
                    .ui
                    .pane_manager
                    .panes
                    .get(*pane_index)
                    .is_some_and(|p| p.active_tab().in_flight_listing.is_some())
            })
            .filter_map(|pane_index| {
                Some((
                    pane_index,
                    DirWatcherController::watched_local_path(state, pane_index)?,
                ))
            })
            .collect()
    }

    /// The body of the existence check that runs on a background thread (#1198). If `path` is
    /// definitely gone, it returns the ancestor to go back to; if it is alive, cannot be
    /// determined, or every ancestor is gone too, it returns `None` (do nothing).
    fn probe_fallback(path: &std::path::Path) -> Option<std::path::PathBuf> {
        use crate::presentation::utils::path_presence;
        if !path_presence(path).is_missing() {
            return None;
        }
        nearest_existing_ancestor(path, |p| !path_presence(p).is_missing())
    }

    /// For a pane whose file system has no watch (cloud, connection, archive), start verifying
    /// **on a background thread**, only once, that the displayed folder is alive (#1310).
    ///
    /// There are only two differences from the local case, and both the behavior after the
    /// decision ([`Self::apply_fallback`]) and the receiver of the result
    /// ([`Self::handle_existence_probed`]) are shared:
    ///
    /// - **Means of decision**: `FileSystem::try_exists` rather than `GetFileAttributesW` (#2164;
    ///   before that, a `get_item` failure was sorted out). "Definitely absent" (`Ok(false)`) is
    ///   mapped by each file system from [`AppError::PathNotFound`], while a communication loss or
    ///   expired authentication rises as an `Err` and [`presence_from_app_error`] makes it
    ///   `Unknown`, i.e. falls to the "exists" side, so merely losing the network never bounces
    ///   the user out of the displayed folder.
    /// - **Frequency of triggering**: not the periodic timer but **only once, right after the
    ///   listing finishes** (the caller is
    ///   [`DirectoryListingController::handle_list_dir_complete`]). This is a constraint so as not
    ///   to keep hitting the service every second, and by triggering after `in_flight_listing` is
    ///   cleared it does not conflict with the in-flight guard of [`Self::apply_fallback`].
    ///
    /// Two things are excluded:
    ///
    /// - **Roots** (the top of a service, section headings). Their content is determined by the
    ///   config and device enumeration, and does not disappear through file operations.
    /// - **Locations rooted in the shell namespace** (the Recycle Bin etc. of `shell://`, and
    ///   search results based on it, [`is_rooted_in_shell_namespace`]). The existence check of
    ///   `ShellFileSystem` is `SHCreateItemFromParsingName`, a call that **succeeds only on a
    ///   thread that has initialized COM**, and the worker triggered here has not. Moreover, it
    ///   does not override `try_exists`, and the default `Ok(exists())` collapses a failure into
    ///   `false`, so passing it through as is would **read an alive namespace as "definitely
    ///   absent"**. A search based on the Recycle Bin (#1586) is delegated by `search://` itself
    ///   to the base's `try_exists` (#2164), so the base is looked at too for exclusion.
    ///
    /// The remaining archives, search results and tag aggregations are let through. What
    /// `try_exists` measures is the existence of an entry inside an archive, the base folder of a
    /// search, and a tag definition (#2164); in every case it is a place where moving to an
    /// ancestor is fine if it is gone, and a failure to read falls to `Unknown` as an `Err`
    /// (`ArchiveError` / the reason of the base file system). The ancestor search is cut off at
    /// the archive root ([`nearest_existing_ancestor_vpath`], #2174) — above it cannot be verified
    /// by the archive file system.
    ///
    /// Returns `true` if a check was triggered. Returns `false` when it was not triggered because
    /// of any of: a local display, a root, a listing in progress, or a check already running. The
    /// listing-failure route decides from this return value whether to suppress the error
    /// notification, so **staying silent although it did not trigger** cannot structurally
    /// happen.
    ///
    /// [`presence_from_app_error`]: crate::presentation::utils::presence_from_app_error
    /// [`AppError::PathNotFound`]: crate::domain::error::AppError::PathNotFound
    /// [`DirectoryListingController::handle_list_dir_complete`]:
    ///     crate::presentation::windows::window_state::DirectoryListingController::handle_list_dir_complete
    pub fn begin_existence_probe(state: &mut WindowState, window: HWND, pane_index: usize) -> bool {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };
        use crate::presentation::windows::window_state::folder_existence;

        // A local display is the periodic timer's job (`check_panes_self_deletion`). Do not check
        // twice.
        if DirWatcherController::watched_local_path(state, pane_index).is_some() {
            return false;
        }
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        // A pane with a listing in progress cannot fall back (PR #555 P1), so the check is skipped
        // altogether.
        if pane.active_tab().in_flight_listing.is_some() {
            return false;
        }
        let current = pane.get_current_path().clone();
        if current.is_root_location() || is_rooted_in_shell_namespace(&current) {
            return false;
        }
        let fs = pane.get_current_fs();

        let hwnd_raw = window.0 as isize;
        let mut started = false;
        folder_existence::begin_probe(&state.ui.folder_existence, pane_index, |ticket| {
            let spawned = std::thread::Builder::new()
                .name("nf-folder-exists".to_string())
                .spawn(move || {
                    // Finish the ancestor search too on the worker side. It makes one round trip
                    // to the service per ancestor level, so going back to the UI thread first
                    // would be too late.
                    let fallback =
                        DirWatcherController::probe_fallback_vpath(fs.as_ref(), &current);
                    // Clear the mark first. Notify only after the UI can receive the result and
                    // trigger the next check.
                    drop(ticket);
                    if hwnd_raw != 0 {
                        post_app_message(
                            HWND(hwnd_raw as *mut _),
                            AppMessage::FolderExistenceProbed {
                                pane_index,
                                path: current,
                                fallback,
                            },
                        );
                    }
                });
            // `thread::spawn` panics on a creation failure (this is a route from the UI thread, so
            // the whole process would go down). Receive it with `Builder` and leave it to the next
            // listing completion.
            match spawned {
                Ok(_) => started = true,
                Err(e) => log::warn!("Failed to spawn folder existence probe: {e}"),
            }
        });
        if !started {
            // Reaching here without starting means either "a check for the same pane is already
            // in progress" or "the thread could not be spawned". **Do not leave the request
            // dropped** (review P2). A file system without a watch has no periodic timer, so
            // missing this one chance means it can never be verified. Pick it up again at the
            // moment the claim ticket frees up ([`Self::handle_existence_probed`]).
            folder_existence::mark_pending(&state.ui.folder_existence, pane_index);
        }
        started
    }

    /// The body of the existence check for a file system without a watch (#1310). Runs on a
    /// background thread. If `path` is definitely gone, it returns the ancestor to go back to; if
    /// it is alive, cannot be determined, or every ancestor is gone, it returns `None`. The
    /// ancestors are verified with the same `fs` as `path`, so the search does not go beyond that
    /// `fs`'s ceiling (the archive root) (#2174).
    fn probe_fallback_vpath(
        fs: &dyn crate::domain::file_system::FileSystem,
        path: &VirtualPath,
    ) -> Option<VirtualPath> {
        use crate::presentation::utils::fs_path_presence;
        if !fs_path_presence(fs, path).is_missing() {
            return None;
        }
        nearest_existing_ancestor_vpath(path, |p| fs_path_presence(fs, p))
    }

    /// Receive the result of the background existence check (#1198 / #1310).
    ///
    /// If the pane moved to another location during the check, discard it (do not bounce it to an
    /// ancestor unrelated to where the user is now). `fallback` is `None` when it is alive, cannot
    /// be determined, or every ancestor is gone, and in all of those doing nothing is correct.
    ///
    /// Identification is done by the canonical URL. Comparing `VirtualPath` / `PathBuf` directly
    /// misses because of drive-relative notation and spelling variations of flat IDs (#958 /
    /// #1164).
    ///
    /// **Even when the result is discarded, the request for a check is not** (review P2). This is
    /// the only UI-thread point called right after the claim ticket frees up, so it also serves as
    /// the place to pick up again a request that could not be triggered because an in-progress
    /// check blocked it (`folder_existence::mark_pending`). A file system without a watch has no
    /// periodic timer, so if it is not picked up here that location can never be verified — a tab
    /// switch triggers a `NavKind::Replace` re-listing (`tab_ops::switch_tab`), so a tab switch
    /// during a check really runs into this.
    pub fn handle_existence_probed(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        path: VirtualPath,
        fallback: Option<VirtualPath>,
    ) {
        use crate::presentation::windows::window_state::folder_existence;

        // While auto-update is paused, discard the result altogether (#1375, PR#1640 review P2).
        // **A check may have started running before the pause** — the decision can take tens of
        // seconds on a network drive (measured 47.6s in #1198), so even if `panes_to_probe` stops
        // new checks, one already running lands after the pause. Processing it as it is would make
        // the pane move to an ancestor on its own after "Auto update paused" has been shown. The
        // worker releases the claim ticket before posting, so there is nothing to release here. A
        // request that was missed (`mark_pending`) stays as a mark and is picked up again by the
        // check after resuming.
        if state.ui.watch.is_paused() {
            return;
        }

        let probed_current = DirWatcherController::current_pane_path(state, pane_index)
            .is_some_and(|current| current.to_canonical_url() == path.to_canonical_url());

        if probed_current {
            // This is the result of checking the current location. A missed request no longer
            // has meaning, so clear the mark (otherwise one more pointless round trip would be
            // sent to an already verified location).
            folder_existence::take_pending(&state.ui.folder_existence, pane_index);
            if fallback.is_some() {
                DirWatcherController::apply_fallback(state, window, pane_index, || fallback);
            }
            return;
        }

        // The pane moved during the check. The result is discarded, but if the check of the
        // destination had been rejected as "already checking", trigger it again here.
        if folder_existence::take_pending(&state.ui.folder_existence, pane_index) {
            DirWatcherController::begin_existence_probe(state, window, pane_index);
        }
    }

    /// On receiving `AppMessage::FsChanged`, drain the pane's watch events and apply them to the
    /// list as a diff (#548).
    ///
    /// On Overflow (buffer overflow), a mismatch between the watch target and the active tab, or
    /// when stat is impossible, it falls back to a full re-listing
    /// ([`refresh_pane`](Self::refresh_pane)) to preserve the #536 route.
    ///
    /// **A per-item stat is not run on the UI thread (#1206).** Building the diff needs
    /// `get_item` (`FindFirstFileW` for local), which was measured blocking for 12 to 20 seconds
    /// on a network drive. After draining, the names that need a stat are gathered and sent to a
    /// background thread, and once the result comes back as `AppMessage::FsEventsStatted`,
    /// [`Self::handle_fs_events_statted`] runs the decision logic. A batch that needs no stat at
    /// all (deletions only) does not touch the file system, so it is applied on the spot.
    pub fn apply_fs_events(state: &mut WindowState, window: HWND, pane_index: usize) {
        use crate::domain::watcher::FsEvent;
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };
        use crate::presentation::windows::window_state::fs_event_stat::{self, StatKey};

        // While a listing job is in flight (during streaming display or a refresh), do not apply
        // diffs (#533). The model displayed in the meantime is the partial listing of the
        // destination, unsorted (arrival order) because of `append_items`, and applying
        // `apply_diff`/`insert_item`, which assume a sorted model, would break the invariant and
        // cause a panic / model corruption. Also, before the commit `current_path`/the watcher
        // point at the old folder.
        //
        // Here the events are **left in the watcher's buffer without being drained**.
        // `handle_list_dir_complete` calls this function again after the listing completes (after
        // the in-flight is cleared, the model rebuilt, and the watcher re-attached) to process the
        // held events. When navigating to a different folder, `reattach_watcher` at completion
        // replaces the watcher itself and discards the old events, and in the case of a refresh
        // (Replace) of the same folder the watcher is kept, so the held events are reflected
        // without being missed (PR #556 re-review P2).
        if state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .is_some_and(|p| p.active_tab().in_flight_listing.is_some())
        {
            return;
        }

        // Also **do not drain** while waiting for the result of the background stat (#1206). If the
        // events were taken out here, later events that arrived during the wait would be applied
        // first and the order would be swapped (if `Removed(a)` overtakes while waiting for the
        // stat of `Added(a)`, a row that should be gone remains). This function is re-entered
        // after the result is applied to process the held events, so nothing is missed.
        //
        // Take the claim ticket **before** draining. If it cannot be taken, we are waiting for a
        // result; if it is taken, it is either sent to the background further on or dropped (by
        // leaving the scope), so the irreversible state of "could not take it although already
        // drained" cannot structurally occur.
        let Some(ticket) =
            fs_event_stat::begin_stat(&state.ui.fs_event_stat, StatKey::List(pane_index))
        else {
            return;
        };

        // Following the search result listing (`search://`) (#2250) branches off here. The
        // local-folder watch (`dir_watchers`) is `None` in a search pane (because
        // `as_physical_path` is `None`), so without dispatching here the drain below would miss
        // and simply return, and none of the events of the search side's `search_watchers` would
        // ever be drained.
        if state
            .ui
            .search_watchers
            .get(pane_index)
            .is_some_and(Option::is_some)
        {
            DirWatcherController::apply_search_fs_events(state, window, pane_index, ticket);
            return;
        }

        // Drain the events the watch thread accumulated.
        let events = {
            let Some(Some(w)) = state.ui.dir_watchers.get(pane_index) else {
                return;
            };
            let Ok(mut g) = w.events.lock() else {
                return;
            };
            std::mem::take(&mut *g)
        };
        // A name that points outside the watched folder becomes an overflow before anything joins
        // or stats it (#3284). The list watch is non-recursive.
        let events = crate::domain::watcher::contain_events(events, false);
        if events.is_empty() {
            return;
        }

        // The active tab's displayed folder and the watch target path. A full re-listing if it is
        // non-local or they do not match.
        let dir = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| {
                p.active_tab()
                    .navigator
                    .get_current_path()
                    .as_physical_path()
                    // A pseudo Physical path (onedrive-root:// etc.) has is_absolute=false. It is
                    // not a real local directory and cannot be watched with
                    // ReadDirectoryChangesW, so it is treated as non-local (the same guard as the
                    // tree watch reconcile_tree_watchers).
                    .filter(|p| p.is_absolute())
            })
            .cloned();
        let watch_path = state
            .ui
            .dir_watchers
            .get(pane_index)
            .and_then(|s| s.as_ref())
            .map(|w| w.path.clone());
        let overflow = events.iter().any(|e| matches!(e, FsEvent::Overflow));

        // #1415: Invalidate the persistent folder-size cache for the targets of this batch. The
        // names in the events are relative to the **watch target**, so the base is `watch_path`,
        // not the displayed folder. Even on the route below that falls to a full re-listing on
        // "the displayed folder and the watch target disagree", the place that changed is itself
        // known, so this is done first (skipping it here would leave stale values in the
        // ancestors of the folder before the move).
        if let (Some(cache), Some(watch_path)) = (
            state.services.folder_size_cache.as_ref(),
            watch_path.as_ref(),
        ) {
            invalidate_folder_size_cache_for_events(cache, watch_path, &events, overflow);
        }

        // Non-local / watch target mismatch is a defensive route where "the source the events were
        // watched from" and "the directory currently displayed" differ. Applying a rename target
        // accumulated for a different directory to the current one would select the wrong item,
        // so here the rename-following name is not used and a full re-listing is done with None.
        let (Some(dir), Some(watch_path)) = (dir, watch_path) else {
            let _ = NavigationController::refresh_pane(state, pane_index, None);
            return;
        };
        if dir != watch_path {
            let _ = NavigationController::refresh_pane(state, pane_index, None);
            return;
        }

        super::PreviewController::note_replaced_file(state, pane_index, &dir, &events);

        // From here on, dir == watch_path is certain. The selection-following name (#546) for when
        // it falls back to a full re-listing on overflow / stat failure. A full re-listing
        // restores the selection by index by default, so if a rename moves a name, the same index
        // points at a different file. If the focused item was renamed in this batch, follow it by
        // supplying its new name (when there is no rename, None preserves the conventional
        // behavior).
        let focused_name =
            NavigationController::get_focused_item(state, pane_index).map(|i| i.name.clone());
        let fallback_target = rename_follow_target(focused_name.as_deref(), &events);

        if overflow {
            let _ =
                NavigationController::refresh_pane(state, pane_index, fallback_target.as_deref());
            return;
        }

        // The names that need a stat to build the diff (added / updated / the new name of a
        // rename). A batch of only deletions does not need to touch the file system, so it is
        // applied on the spot without going to the background.
        let targets = fs_event_stat::list_stat_targets(&events);
        if targets.is_empty() {
            drop(ticket);
            let stats = fs_event_stat::FsEventStats::default();
            DirWatcherController::apply_list_events(state, pane_index, &dir, events, &stats);
            return;
        }

        let (view_id, sort_generation) = {
            let tab = state.ui.pane_manager.panes[pane_index].active_tab();
            (tab.view_id, tab.sort_generation)
        };
        let fs = state.services.file_system.clone();
        let hwnd_raw = window.0 as isize;
        let probe_dir = dir.clone();
        let spawned = std::thread::Builder::new()
            .name("nf-fs-event-stat".to_string())
            .spawn(move || {
                let stats = fs_event_stat::collect(&fs, &probe_dir, &targets);
                // Do not clear the mark; carry it in the message. If it were cleared here, in the
                // gap between clearing it and posting, the UI thread could start the stat of the
                // next batch, and if that one completed and was posted first the event order
                // would be swapped. The receiving side drops it after finishing the differential
                // application.
                if hwnd_raw != 0 {
                    post_app_message(
                        HWND(hwnd_raw as *mut _),
                        AppMessage::FsEventsStatted(fs_event_stat::ListStatResult {
                            pane_index,
                            dir: probe_dir,
                            view_id,
                            sort_generation,
                            events,
                            stats,
                            ticket,
                        }),
                    );
                }
            });
        // `thread::spawn` panics on a creation failure (this is a route from the UI thread, so the
        // whole process would go down). Receive it with `Builder`. The drained events are dropped
        // together with the closure and lost, so fall to a full re-listing so as not to leave a
        // miss (the claim ticket is dropped too, so the mark is cleared).
        if let Err(e) = spawned {
            log::warn!("Failed to spawn fs event stat worker: {e}");
            let _ =
                NavigationController::refresh_pane(state, pane_index, fallback_target.as_deref());
        }
    }

    /// On the completion of the background stat (#1206), apply the drained batch to the list as a
    /// diff.
    ///
    /// If the pane moved or was re-listed during the stat, discard the result altogether
    /// ([`Self::statted_batch_is_current`]). Whether or not it was applied, it always proceeds to
    /// **processing the held events that accumulated while waiting** and **the in-place editing of
    /// the created item** (#884).
    pub fn handle_fs_events_statted(
        state: &mut WindowState,
        window: HWND,
        result: crate::presentation::windows::window_state::fs_event_stat::ListStatResult,
    ) {
        let crate::presentation::windows::window_state::fs_event_stat::ListStatResult {
            pane_index,
            dir,
            view_id,
            sort_generation,
            events,
            stats,
            ticket,
        } = result;
        if DirWatcherController::statted_batch_is_current(
            state,
            pane_index,
            &dir,
            view_id,
            sort_generation,
        ) {
            DirWatcherController::apply_list_events(state, pane_index, &dir, events, &stats);
        }
        // Clear the mark after finishing applying this batch. Until then, the next stat is not
        // allowed to start.
        drop(ticket);
        // Drain here what was deferred during the stat (if a new stat is needed it goes to the
        // background again).
        DirWatcherController::apply_fs_events(state, window, pane_index);
        // **Last**, once the model has settled, start the in-place editing of the created item
        // (#884). At the time the listing completed (the end of `handle_list_dir_complete`) it was
        // deferred because it was waiting for the stat.
        super::FileOperationController::try_begin_pending_inline_rename(state, pane_index);
    }

    /// Whether the result of the background stat may be applied to the current display (#1206).
    fn statted_batch_is_current(
        state: &WindowState,
        pane_index: usize,
        dir: &std::path::Path,
        view_id: crate::application::roles_updater::ViewId,
        sort_generation: u64,
    ) -> bool {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        let tab = pane.active_tab();
        // The full listing that started later is newer. Discard the drained events and leave it to
        // that (the listing ran after the stat, so these changes are already folded into its
        // result).
        if tab.in_flight_listing.is_some() {
            return false;
        }
        // Do not apply if a different tab has become active (`view_id` is issued when the tab is
        // created and does not change on a re-listing, i.e. what this catches is a tab switch).
        if tab.view_id != view_id {
            return false;
        }
        // Do not apply if a re-listing intervened during the stat (PR#1213 review finding). The
        // location and the tab alone would miss a round trip `A → B → A` or a refresh of the same
        // folder, and Insert a stale `FileItem` into an authoritative list, **resurrecting a row
        // that does not exist**. The generation always advances on a new listing.
        if tab.sort_generation != sort_generation {
            return false;
        }
        // If it moved during the stat, do not apply a diff unrelated to where the user is now.
        if DirWatcherController::watched_local_path(state, pane_index).as_deref() != Some(dir) {
            return false;
        }
        // Do not apply while the watch is in the middle of being re-attached (align the drain
        // source with the apply destination).
        state
            .ui
            .dir_watchers
            .get(pane_index)
            .and_then(|s| s.as_ref())
            .is_some_and(|w| w.path.as_path() == dir)
    }

    /// Apply the drained sequence of events to the list as a diff, using the stat results taken
    /// beforehand (#548 / #1206).
    ///
    /// An item with no result in `stats` (stat failure, i.e. the target is already gone because of
    /// a deletion/move right after a rename, etc.) cannot be applied as a diff, so this batch is
    /// aborted and it falls back to a full re-listing (leaving it to the #536 route so that no
    /// stale entry remains).
    fn apply_list_events(
        state: &mut WindowState,
        pane_index: usize,
        dir: &std::path::Path,
        events: Vec<crate::domain::watcher::FsEvent>,
        stats: &crate::presentation::windows::window_state::fs_event_stat::FsEventStats,
    ) {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let view_id = pane.active_tab().view_id;

        // The selection-following name (#546) for when it falls to a full re-listing on a stat
        // failure. A full re-listing restores the selection by index by default, so if a rename
        // moves a name, the same index points at a different file. If the focused item was renamed
        // in this batch, follow it by supplying its new name.
        let focused_name =
            NavigationController::get_focused_item(state, pane_index).map(|i| i.name.clone());
        let fallback_target = rename_follow_target(focused_name.as_deref(), &events);

        // The listing filter (#835 hidden attributes + #1457 always-hidden patterns) is applied to
        // the diff too. Even if items are dropped only in the listing (`StreamingSink`), an item
        // inserted by a watch event carries the stat result in as it is, so the moment `Thumbs.db`
        // or `~$*.docx` is created it appears in the list and stays until the next re-listing. The
        // resolution is the same single route as the listing (`resolve_visibility`), once per
        // batch.
        let visibility = super::DirectoryListingController::resolve_visibility(
            state,
            &VirtualPath::from_string(&dir.to_string_lossy()),
        );

        for ev in events {
            let (diff, item) = match list_diff_for_event(ev, dir, stats, &visibility) {
                EventDiff::Apply(diff, item) => (diff, item),
                EventDiff::Skip => continue,
                EventDiff::Fallback => {
                    let _ = NavigationController::refresh_pane(
                        state,
                        pane_index,
                        fallback_target.as_deref(),
                    );
                    return;
                }
            };
            DirWatcherController::apply_one_list_diff(state, pane_index, view_id, diff, item);
        }

        // Submit the role resolution for the items that newly became visible (already resolved
        // ones are kept by their stable key).
        let viewport = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .list_view
            .as_ref()
            .map(|lv| lv.viewport_range())
            .unwrap_or_default();
        RolesController::submit_role_jobs(state, view_id, None, viewport);

        // Files added or updated by the diff enter as unscanned. If sorting by metadata, trigger
        // the scan only once after the batch (not once per item, #1385).
        if let Some(tab_index) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.active_tab_index())
        {
            MetadataSortController::ensure_metadata_scan(state, pane_index, tab_index);
        }

        if pane_index == state.ui.pane_manager.active_pane_index() {
            super::PreviewController::sync_after_watch_diff(state, pane_index);
            StatusUiController::update_ui_state(state);
            StatusUiController::update_status_bar(state);
        }
    }

    /// Apply one [`ListDiff`] consistently to the View (model) and `roles_updater`.
    fn apply_one_list_diff(
        state: &mut WindowState,
        pane_index: usize,
        view_id: crate::application::roles_updater::ViewId,
        diff: ListDiff,
        item: Option<crate::domain::FileItem>,
    ) {
        // Apply to the View (model). Obtain the display position and the stable ID. Skip on None
        // (target absent, etc.).
        let applied = {
            let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
                return;
            };
            let Some(lv) = pane.active_tab().list_view.as_ref() else {
                return;
            };
            lv.apply_diff(diff)
        };
        let Some(applied) = applied else {
            return;
        };

        // The model changed, so advance the generation (#540 route B). If a background sort is
        // running, its snapshot does not include this diff, so on completion it is discarded as
        // stale and a synchronous re-sort is done.
        if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            pane.active_tab_mut().bump_sort_generation();
        }

        // Single source (#625): the model is the only holder of the list. The diff was already
        // applied to the model by apply_diff above, so no separate update is needed here (the
        // double remove/insert to the old current_items was removed).

        // Incrementally update roles_updater at the same position as the model (resolved/in_flight
        // are unchanged by the stable key).
        if let Some(old) = applied.old_pos {
            if let Some(jm) = state.services.job_manager.as_ref() {
                state
                    .ui
                    .roles_updater
                    .remove_role_item(view_id, old, |id| jm.request_cancel(id));
            } else {
                state
                    .ui
                    .roles_updater
                    .remove_role_item(view_id, old, |_| {});
            }
        }
        if let (Some(new), Some(it)) = (applied.new_pos, item.as_ref()) {
            let role_item = crate::application::roles_updater::RoleItem {
                index: applied.source_id,
                path: it.path.clone(),
                file_type: it.file_type,
                name: it.name.clone(),
                // Only the local watch (#548) and the following of the search result listing
                // (#2250). Both are real local paths, so this is always false
                // (`resolves_as_virtual` is true only for cloud URLs and the like).
                is_virtual: false,
                // Give the rows added by the diff the same requested size as existing rows (#883).
                // If this were left at the default, only files added while in Large/Extra Large
                // view would get a low-resolution thumbnail.
                thumb_size: super::roles_controller::thumb_size_for_pane(state, pane_index),
                entry_fs: None,
                remote_icon_mime: None,
            };
            state
                .ui
                .roles_updater
                .insert_role_item(view_id, new, role_item);
        }
    }

    /// On receiving `AppMessage::FsChanged`, if this pane has the following of the search result
    /// listing (`search://`) (#2250), route it to the drain and the background re-matching. Called
    /// only from [`Self::apply_fs_events`] (the in-flight guard and the acquisition of the claim
    /// ticket are shared with the caller).
    ///
    /// Apart from running
    /// [`LiveSearchFileSystem::rematch`](crate::domain::live_search::LiveSearchFileSystem::rematch)
    /// on a background thread instead of `get_item`, it has the same shape as
    /// [`Self::apply_fs_events`] (the drain, overflow, and the handling of a thread creation
    /// failure).
    fn apply_search_fs_events(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        ticket: crate::presentation::windows::window_state::fs_event_stat::StatTicket,
    ) {
        use crate::domain::watcher::FsEvent;
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };

        let Some(Some(watch)) = state.ui.search_watchers.get(pane_index) else {
            return;
        };
        let cancel = watch.cancel.clone();
        let mut per_root: Vec<(std::path::PathBuf, Vec<FsEvent>)> = Vec::new();
        for rw in &watch.roots {
            let drained = {
                let Ok(mut g) = rw.events.lock() else {
                    continue;
                };
                std::mem::take(&mut *g)
            };
            // A name that points outside the origin becomes an overflow before the exclusion check
            // or `rematch` joins it to the origin (#3284). The origin watch is recursive.
            let drained = crate::domain::watcher::contain_events(drained, true);
            // Apply the folders that are not watched (`[watch] excludes` of #1375) not only to the
            // origin but also to the events beneath it. Even for a search whose origin is `C:\`,
            // changes in an excluded noisy place are not picked up.
            let drained: Vec<FsEvent> = drained
                .into_iter()
                .filter(|ev| search_event_is_watched(&state.ui.watch, &rw.root, ev))
                .collect();
            if !drained.is_empty() {
                per_root.push((rw.root.clone(), drained));
            }
        }
        if per_root.is_empty() {
            return; // The ticket is dropped here and the mark is cleared.
        }
        for (root, events) in &per_root {
            super::PreviewController::note_replaced_file(state, pane_index, root, events);
        }

        // Overflow (information lost) and a batch too large to apply as a diff fall to a full
        // re-listing. The cut is made first by the event count so that the re-matching (stat,
        // reading contents) is not paid for a batch already known to be too large.
        let overflow = per_root
            .iter()
            .any(|(_, evs)| evs.iter().any(|e| matches!(e, FsEvent::Overflow)))
            || per_root.iter().map(|(_, evs)| evs.len()).sum::<usize>()
                > MAX_SEARCH_CHANGES_PER_BATCH;
        if overflow {
            let _ = NavigationController::refresh_pane(state, pane_index, None);
            return;
        }

        let (view_id, sort_generation, listing) = {
            let tab = state.ui.pane_manager.panes[pane_index].active_tab();
            (
                tab.view_id,
                tab.sort_generation,
                tab.navigator.get_current_path().clone(),
            )
        };
        let fs = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .navigator
            .get_current_fs();
        let visibility = Self::search_rematch_visibility(state, pane_index, &listing);
        let hwnd_raw = window.0 as isize;
        let spawned = std::thread::Builder::new()
            .name("nf-search-rematch".to_string())
            .spawn(move || {
                let (changes, needs_refresh) =
                    rematch_search_roots(fs.as_ref(), per_root, &visibility, &cancel);
                if hwnd_raw != 0 {
                    post_app_message(
                        HWND(hwnd_raw as *mut _),
                        AppMessage::SearchEventsRematched(
                            crate::presentation::windows::window_state::fs_event_stat::SearchRematchResult {
                                pane_index,
                                listing,
                                view_id,
                                sort_generation,
                                changes,
                                needs_refresh,
                                visibility,
                                ticket,
                            },
                        ),
                    );
                }
            });
        if let Err(e) = spawned {
            log::warn!("Failed to spawn search rematch worker: {e}");
            let _ = NavigationController::refresh_pane(state, pane_index, None);
        }
    }

    /// The receive handler of [`AppMessage::SearchEventsRematched`]. The same shape as
    /// [`Self::handle_fs_events_statted`] — apply only when currency could be confirmed, and
    /// proceed to draining the held events whether or not it was applied.
    pub fn handle_search_events_rematched(
        state: &mut WindowState,
        window: HWND,
        result: crate::presentation::windows::window_state::fs_event_stat::SearchRematchResult,
    ) {
        let crate::presentation::windows::window_state::fs_event_stat::SearchRematchResult {
            pane_index,
            listing,
            view_id,
            sort_generation,
            changes,
            needs_refresh,
            visibility,
            ticket,
        } = result;

        if DirWatcherController::search_batch_is_current(
            state,
            pane_index,
            &listing,
            view_id,
            sort_generation,
        ) {
            if needs_refresh {
                let _ = NavigationController::refresh_pane(state, pane_index, None);
            } else {
                DirWatcherController::apply_search_changes(
                    state,
                    pane_index,
                    view_id,
                    &visibility,
                    changes,
                );
            }
        }
        // Clear the mark after finishing applying this batch.
        drop(ticket);
        // Drain here the held events that accumulated while waiting for the result.
        DirWatcherController::apply_fs_events(state, window, pane_index);
    }

    /// Whether the result of the background re-matching may be applied to the current display
    /// (#2250). The search version of [`Self::statted_batch_is_current`] — in addition to checking
    /// the location, tab and generation, it also checks that `search_watchers[pane]` is watching
    /// the same `listing` (a result that arrives while the watch is being re-attached is not
    /// applied).
    fn search_batch_is_current(
        state: &WindowState,
        pane_index: usize,
        listing: &VirtualPath,
        view_id: crate::application::roles_updater::ViewId,
        sort_generation: u64,
    ) -> bool {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        let tab = pane.active_tab();
        if tab.in_flight_listing.is_some() {
            return false;
        }
        if tab.view_id != view_id {
            return false;
        }
        if tab.sort_generation != sort_generation {
            return false;
        }
        if tab.navigator.get_current_path() != listing {
            return false;
        }
        state
            .ui
            .search_watchers
            .get(pane_index)
            .and_then(|s| s.as_ref())
            .is_some_and(|w| &w.listing == listing)
    }

    /// The display rule used for re-matching and applying a search result listing (#2338). It is
    /// resolved from the same material as when the listing was enumerated (including the tab's
    /// temporary override `show_hidden_override`, #2265). With `resolve_visibility`, which does
    /// not look at the override, only the rows entering by diff into a listing that shows hidden
    /// files in the tab would be rejected by the default rule, and the descent beneath hidden
    /// folders would also disagree with the listing.
    fn search_rematch_visibility(
        state: &WindowState,
        pane_index: usize,
        listing: &VirtualPath,
    ) -> crate::application::visibility_filter::VisibilityFilter {
        super::DirectoryListingController::tab_visibility_source(state, pane_index).resolve(listing)
    }

    /// Apply a sequence of [`LiveSearchChange`](crate::domain::live_search::LiveSearchChange) to
    /// the search result listing (#2250). As in [`Self::apply_list_events`], there is one listing
    /// filter (#835 / #1457) per batch (the `visibility` used for the re-matching), and each item
    /// goes through [`Self::apply_one_list_diff`], sharing the roles_updater incremental update
    /// and the sort_generation update.
    fn apply_search_changes(
        state: &mut WindowState,
        pane_index: usize,
        view_id: crate::application::roles_updater::ViewId,
        visibility: &crate::application::visibility_filter::VisibilityFilter,
        changes: Vec<crate::domain::live_search::LiveSearchChange>,
    ) {
        use crate::domain::live_search::LiveSearchChange;

        // Consecutive `Remove`s look up what is beneath them together in a single scan
        // (`paths_under_any`). A bulk deletion of a folder delivers a `Removed` for every item
        // beneath it, so scanning all rows one item at a time would make the UI thread loop
        // "item count × row count" times. When an `Upsert` intervenes, flush at that point to
        // preserve the order.
        let mut exact: Vec<std::path::PathBuf> = Vec::new();
        let mut subtrees: std::collections::HashSet<std::path::PathBuf> =
            std::collections::HashSet::new();
        let flush =
            |state: &mut WindowState,
             exact: &mut Vec<std::path::PathBuf>,
             subtrees: &mut std::collections::HashSet<std::path::PathBuf>| {
                let mut targets = std::mem::take(exact);
                if !subtrees.is_empty() {
                    if let Some(lv) = state
                        .ui
                        .pane_manager
                        .panes
                        .get(pane_index)
                        .and_then(|p| p.active_tab().list_view.as_ref())
                    {
                        targets.extend(lv.paths_under_any(subtrees));
                    }
                    subtrees.clear();
                }
                // Trying to remove the same row twice only misses the second time, but do not apply
                // a pointless diff.
                let mut seen = std::collections::HashSet::new();
                for p in targets {
                    if seen.insert(p.clone()) {
                        DirWatcherController::apply_one_list_diff(
                            state,
                            pane_index,
                            view_id,
                            ListDiff::RemovePath(p),
                            None,
                        );
                    }
                }
            };

        for change in changes {
            match change {
                LiveSearchChange::Remove { path, subtree } => {
                    if subtree {
                        subtrees.insert(path);
                    } else {
                        exact.push(path);
                    }
                }
                LiveSearchChange::Upsert(item) => {
                    flush(state, &mut exact, &mut subtrees);
                    if visibility.admits(&item) {
                        DirWatcherController::apply_one_list_diff(
                            state,
                            pane_index,
                            view_id,
                            ListDiff::UpsertPath(item.clone()),
                            Some(item),
                        );
                    } else {
                        DirWatcherController::apply_one_list_diff(
                            state,
                            pane_index,
                            view_id,
                            ListDiff::RemovePath(item.path.clone()),
                            None,
                        );
                    }
                }
            }
        }
        flush(state, &mut exact, &mut subtrees);

        // Submit the role resolution for the items that newly became visible (already resolved
        // ones are kept by their stable key).
        let viewport = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .list_view
            .as_ref()
            .map(|lv| lv.viewport_range())
            .unwrap_or_default();
        RolesController::submit_role_jobs(state, view_id, None, viewport);

        // Files added or updated by the diff enter as unscanned. If sorting by metadata, trigger
        // the scan only once after the batch (not once per item, #1385).
        if let Some(tab_index) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.active_tab_index())
        {
            MetadataSortController::ensure_metadata_scan(state, pane_index, tab_index);
        }

        if pane_index == state.ui.pane_manager.active_pane_index() {
            super::PreviewController::sync_after_watch_diff(state, pane_index);
            StatusUiController::update_ui_state(state);
            StatusUiController::update_status_bar(state);
        }
    }
}

/// The upper limit of one batch applied as a diff in following the search result listing (#2250).
/// Changes beyond it fall to a full re-listing (the note in
/// [`DirWatcherController::apply_search_fs_events`]).
const MAX_SEARCH_CHANGES_PER_BATCH: usize = 512;

/// Re-match the sequence of events for each origin of the search result listing in the
/// background (#2250). The return value is (the changes to apply to the listing, whether
/// everything should be re-listed).
///
/// `visibility` is the same display rule as when the listing was enumerated (#2338). If it is not
/// passed, only the changes that happened inside a hidden folder enter the listing as rows.
///
/// Applying diffs one item at a time pays, on the UI thread, a fixed cost proportional to the
/// count (setting aside the selection, repositioning, layout synchronization). For a large batch
/// (bringing in a large folder, a bulk deletion), a full re-listing is faster and does not stall
/// the UI either (the listing is displayed incrementally in the background).
fn rematch_search_roots(
    fs: &dyn crate::domain::file_system::FileSystem,
    per_root: Vec<(std::path::PathBuf, Vec<crate::domain::watcher::FsEvent>)>,
    visibility: &crate::application::visibility_filter::VisibilityFilter,
    cancel: &std::sync::atomic::AtomicBool,
) -> (Vec<crate::domain::live_search::LiveSearchChange>, bool) {
    let mut changes = Vec::new();
    let mut needs_refresh = false;
    for (root, events) in per_root {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            needs_refresh = true;
            break;
        }
        match fs.as_live_search() {
            Some(live) => match live.rematch(&root, &events, Some(visibility), Some(cancel)) {
                Ok(mut cs) => changes.append(&mut cs),
                Err(e) => {
                    log::warn!("Failed to rematch search root {:?}: {}", root, e);
                    needs_refresh = true;
                }
            },
            None => needs_refresh = true,
        }
    }
    if changes.len() > MAX_SEARCH_CHANGES_PER_BATCH {
        needs_refresh = true;
        changes.clear();
    }
    (changes, needs_refresh)
}

/// Whether, among the events observed at the search origin `root`, there is at least one path
/// outside the folders that are not watched (the exclusions of #1375) (#2250). A rename is kept
/// if either the old name or the new name is outside — a file that moved from inside an
/// exclusion to the outside must be tracked.
fn search_event_is_watched(
    watch: &super::watch_state::WatchState,
    root: &std::path::Path,
    ev: &crate::domain::watcher::FsEvent,
) -> bool {
    use crate::domain::watcher::FsEvent;
    let allows = |rel: &str| watch.allows(&root.join(rel), None);
    match ev {
        FsEvent::Overflow => true,
        FsEvent::Added(rel) | FsEvent::Removed(rel) | FsEvent::Modified(rel) => allows(rel),
        FsEvent::Renamed { old_name, new_name } => allows(old_name) || allows(new_name),
    }
}

/// The result of converting one watch event into a diff to apply to the list
/// ([`list_diff_for_event`]).
///
/// It is a temporary value created per event and consumed on the spot, so there is no point in
/// moving the contents of `Apply` into a `Box` to even out the size (it would only add one
/// allocation per item).
#[allow(clippy::large_enum_variant)]
enum EventDiff {
    /// Apply this diff. The `FileItem` is for the roles_updater incremental update (`None` for a
    /// deletion).
    Apply(ListDiff, Option<crate::domain::FileItem>),
    /// An item the listing filter hides, so do nothing.
    Skip,
    /// There is no stat result (the target is already gone, etc.), so abort this batch and fall
    /// to a full re-listing.
    Fallback,
}

/// Convert one watch event into a list diff that has passed through the listing filter
/// (#835 / #1457).
///
/// Items dropped in the listing are dropped in the diff too — `Added` is not inserted, and an
/// item that has come to be caught by the filter through `Modified` / `Renamed` becomes a
/// deletion (if it is not in the list, the deletion passes through). In the opposite direction (a
/// rename from a name that was caught by the filter) it is passed as `Rename` as it is, and if the
/// old name is not in the list the view side treats it as an insertion
/// (`ItemListView::apply_diff`).
fn list_diff_for_event(
    ev: crate::domain::watcher::FsEvent,
    dir: &std::path::Path,
    stats: &crate::presentation::windows::window_state::fs_event_stat::FsEventStats,
    visibility: &crate::application::visibility_filter::VisibilityFilter,
) -> EventDiff {
    use crate::domain::watcher::FsEvent;
    match ev {
        FsEvent::Overflow => EventDiff::Skip, // Already excluded by the caller, but defensive.
        FsEvent::Removed(name) => EventDiff::Apply(ListDiff::Remove(name), None),
        FsEvent::Added(name) => match stats.get(&dir.join(&name)) {
            Some(item) if !visibility.admits(item) => EventDiff::Skip,
            Some(item) => EventDiff::Apply(ListDiff::Insert(item.clone()), Some(item.clone())),
            None => EventDiff::Fallback,
        },
        FsEvent::Modified(name) => match stats.get(&dir.join(&name)) {
            Some(item) if !visibility.admits(item) => {
                EventDiff::Apply(ListDiff::Remove(name), None)
            }
            Some(item) => EventDiff::Apply(
                ListDiff::Update {
                    name: name.clone(),
                    item: item.clone(),
                },
                Some(item.clone()),
            ),
            None => EventDiff::Fallback,
        },
        FsEvent::Renamed { old_name, new_name } => match stats.get(&dir.join(&new_name)) {
            Some(item) if !visibility.admits(item) => {
                EventDiff::Apply(ListDiff::Remove(old_name), None)
            }
            Some(item) => EventDiff::Apply(
                ListDiff::Rename {
                    old_name,
                    item: item.clone(),
                },
                Some(item.clone()),
            ),
            None => EventDiff::Fallback,
        },
    }
}

/// A pure function that decides the name for the selection to follow on a fallback re-listing
/// (#546). `focused` is the name of the focused item, and `events` is the sequence of `FsEvent`s
/// of this debounce batch. If focused was renamed in this batch, it returns the final new name
/// after following the chain (best-effort). If there is no rename, or focused is not the target,
/// it returns `None` and leaves it to the existing index-restoring behavior.
fn rename_follow_target(
    focused: Option<&str>,
    events: &[crate::domain::watcher::FsEvent],
) -> Option<String> {
    use crate::domain::watcher::FsEvent;
    let mut cur = focused?.to_string();
    let mut renamed = false;
    for ev in events {
        if let FsEvent::Renamed { old_name, new_name } = ev
            && *old_name == cur
        {
            cur = new_name.clone();
            renamed = true;
        }
    }
    renamed.then_some(cur)
}

/// Return the first ancestor of `path` that exists according to the `exists` check (#552). `path`
/// itself is excluded, and it goes back in the order parent → grandparent → …. It is used to find
/// the fallback destination when the displayed folder was deleted externally. Because the
/// existence check is received as an argument, it can be unit-tested without depending on I/O.
fn nearest_existing_ancestor(
    path: &std::path::Path,
    exists: impl Fn(&std::path::Path) -> bool,
) -> Option<std::path::PathBuf> {
    path.ancestors()
        .skip(1)
        .find(|p| exists(p))
        .map(|p| p.to_path_buf())
}

/// Whether the existence check of that location reaches the shell namespace
/// (`ShellFileSystem`) (#1310 / #2164).
///
/// This is the condition under which [`DirWatcherController::begin_existence_probe`] does not
/// start a check worker. In addition to the shell itself (the Recycle Bin etc.), **a search
/// result based on the shell** is also true — `try_exists` of `search://` delegates to the base's
/// `try_exists` (since #2164 the vanish decision looks there), so if it were rejected by
/// `is_shell()` alone, at the listing completion of a search based on the Recycle Bin (#1586) a
/// worker that has not initialized COM would call `SHCreateItemFromParsingName` and read the
/// failure as `false`, i.e. "definitely absent".
///
/// The decision on the base is not made recursive. `RecycleBinSearchBackend` does not take on a
/// search whose base is a search result
/// (`recycle_bin_backend_does_not_claim_a_nested_search_over_the_bin`), so the nesting to look at
/// here is only one level. `is_recycle_bin()` is not used because not only the Recycle Bin but the
/// whole shell namespace is excluded for the same reason (COM initialization).
fn is_rooted_in_shell_namespace(path: &VirtualPath) -> bool {
    match path {
        VirtualPath::Shell(_) => true,
        VirtualPath::Search { base, .. } => base.is_shell(),
        _ => false,
    }
}

/// The `VirtualPath` version of [`nearest_existing_ancestor`] (#1310). Used to find the fallback
/// destination for file systems without a watch (cloud, connection, archive).
///
/// Unlike the local version, it **makes one round trip to the service per level**, so it cannot
/// take the form of walking all of `ancestors()` and applying a predicate. It receives a
/// three-valued answer per level and cuts off early:
///
/// - `Present` … move there.
/// - `Missing` … go back further up.
/// - `Unknown` (communication loss, expired authentication) … **return `None` and do not move.**
///   If it kept going back while undeterminable, a temporary failure would make it run up several
///   levels of the hierarchy.
///
/// On reaching a root (the top of a service, section headings), **make it the destination without
/// verifying**. What lies above the root belongs to a different file system and cannot be
/// verified by this one. The root itself is determined by the config and device enumeration, so
/// it does not disappear through file operations.
///
/// **An archive root ([`VirtualPath::is_archive_root`]) is also a ceiling, but it is not gone to
/// without verifying** (#2174). This is the only place where `VirtualPath::parent()` crosses an
/// FS boundary, and the parent of an archive root is where the archive file is located (a
/// physical folder, or for a nested one a folder inside the parent archive) — the `fs` of
/// `presence` is the archive FS, so passing that path makes the provider look for it as an
/// **archive-internal path** and return `Missing`, and the search runs up to the drive root. On
/// the other hand, unlike a service root, the archive file itself disappears through file
/// operations, so it cannot be made "the destination without verifying" either. The archive root
/// is verified like the other ancestors; if `Present`, move there, and if `Missing`, what lies
/// above it cannot be verified, so it falls to the same side as `Unknown` and returns `None`. The
/// reason "it is never reached" is not entrusted to the contract that the provider's `exists("")`
/// returns `Ok(true)` (#1397 / #2127). The other boundaries (`C:\` → `drives://`, a GD root →
/// `cloud://`, `tag://{id}` → `tag://`) are stopped beforehand by `is_root_location`, and for
/// `search://` the parent = base is delegated to the base by `SearchFileSystem::try_exists`, so
/// it is reached correctly from the same `fs`.
///
/// Because the existence check is received as an argument, it can be unit-tested without
/// depending on I/O (the same shape as the local version).
fn nearest_existing_ancestor_vpath(
    path: &VirtualPath,
    presence: impl Fn(&VirtualPath) -> crate::presentation::utils::PathPresence,
) -> Option<VirtualPath> {
    use crate::presentation::utils::PathPresence;
    let mut current = path.clone();
    loop {
        // The ceiling of this `fs`. Above it is the jurisdiction of a different FS and cannot be
        // verified with `presence`.
        if current.is_archive_root() {
            return None;
        }
        current = current.parent()?;
        if current.is_root_location() {
            return Some(current);
        }
        match presence(&current) {
            PathPresence::Present => return Some(current),
            PathPresence::Unknown => return None,
            PathPresence::Missing => {}
        }
    }
}

/// The spelling used when the toast names the vanished folder (#1991).
///
/// A toast creates a real window, so it cannot be run from the test scaffolding, and `fl!` returns
/// the key as is in a unit test where the locale has not been loaded. If **only the part that
/// builds the material to announce** is made a pure function, the spelling rules can be pinned
/// deterministically (the same shape as `display_items` of #1987).
///
/// The name goes through [`display_safe`] (#1987). Even if the vanished name is something like
/// `photo\u{202E}gnp.exe`, its spelling is not put into the toast as it is — this is the only
/// place that tells "what vanished", so the appearance must not differ from the real entity.
///
/// A location whose last name cannot be obtained (directly under a drive, a pseudo root) falls to
/// the same spelling as the address bar. Showing `C:\` as "no name" would not tell what closed.
///
/// [`display_safe`]: crate::domain::suspicious_name::display_safe
fn gone_display_name(gone: &VirtualPath) -> String {
    let name = gone.file_name().unwrap_or_else(|| gone.address_bar_path());
    crate::domain::suspicious_name::display_safe(&name).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::watcher::FsEvent;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, enable_role_resolve_jobs,
    };
    use std::path::PathBuf;

    /// Even if the displayed folder is gone, the periodic timer's route **does not dispose of the
    /// pane on the UI thread** (#1198).
    ///
    /// The existence check goes out to a background thread, so it is correct that nothing has
    /// happened yet right after returning from `check_panes_self_deletion`. A synchronous
    /// implementation would have the local FS answer "absent" in 0 ms, so **the fallback listing
    /// would always be submitted on the spot** — that is, the asynchrony can be detected even on a
    /// fast drive (the same type of test as "the value is `None` right after" in #1192).
    ///
    /// As a control, it also checks that the synchronous route that decides on the spot whether to
    /// apply the diff (from `AppMessage::FsChanged`) disposes of the pane on the spot as before.
    /// The crux of this fix is that the two trigger differently on the same decision, so checking
    /// only one of them would not catch a mixed-up wiring.
    #[test]
    fn periodic_existence_check_does_not_fall_back_synchronously() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let window = HWND(std::ptr::null_mut());

        // Make a nonexistent local path the displayed one. The ancestor `C:\` exists, so there is
        // a fallback destination.
        let gone = PathBuf::from("C:\\nextfiler-1198-does-not-exist");
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(gone));

        DirWatcherController::check_panes_self_deletion(&mut state, window);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "the periodic timer's existence check should run in the background and not fall back \
             on the spot"
        );

        assert!(
            DirWatcherController::handle_self_deletion(&mut state, window, 0),
            "the synchronous route should judge it \"gone\""
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "the synchronous route submits the listing of the ancestor on the spot"
        );
    }

    /// The result of a background check is **discarded if the pane moved during the check**
    /// (#1198).
    ///
    /// The check can take tens of seconds, so by the time it comes back the pane may be looking at
    /// a different location. Without the comparison, it would "jump on its own to an ancestor
    /// unrelated to where the user is now".
    #[test]
    fn existence_probe_result_is_dropped_when_pane_moved_away() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let window = HWND(std::ptr::null_mut());

        // What was checked is `C:\gone`, but it is now looking at `C:\` (= the initial path of
        // create_test_state).
        DirWatcherController::handle_existence_probed(
            &mut state,
            window,
            0,
            VirtualPath::from_physical(PathBuf::from("C:\\gone")),
            Some(VirtualPath::from_physical(PathBuf::from("C:\\"))),
        );

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "the result should be discarded if the pane moved during the check"
        );
    }

    // ---- Behavior when the displayed folder vanishes (#1991) -----------------------------
    //
    // The decision (only `Missing` counts as gone, nothing moves while paused, it is deferred
    // during a listing) is held by the #552 / #1198 routes above, and what is checked here is only
    // **the verb `apply_fallback` chooses**. The ancestor can be passed as a closure, so this runs
    // deterministically without touching the file system.

    /// A test state with `[watch] on_folder_gone` set. The tabs are two: `C:\` (the initial tab of
    /// `Pane::new`) plus `D:\one`, and the active one is the second.
    ///
    /// The strip (`MockTabControl`) is plugged in because until it is, the UI-following lines are
    /// never executed even once (#1428 review finding).
    fn state_with_action(action: Option<&str>) -> WindowState {
        use crate::presentation::windows::window_state::pane_test_support::{
            FixedConfigStore, create_test_state,
        };

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        state.ui.pane_manager.panes[0].tab_control =
            Some(Box::new(crate::tests::mocks::ui_mock::MockTabControl::new()));
        state.ui.pane_manager.panes[0].sync_tabs();
        state.ui.pane_manager.panes[0]
            .add_tab(VirtualPath::from_physical(PathBuf::from("D:\\one")));
        state.ui.pane_manager.panes[0].switch_tab(1);

        let config = crate::domain::config::AppConfig {
            watch: Some(crate::domain::config::WatchConfig {
                on_folder_gone: action.map(str::to_string),
                ..Default::default()
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(std::sync::Arc::new(FixedConfigStore(config)));
        state
    }

    fn tab_paths(state: &WindowState) -> Vec<VirtualPath> {
        state.ui.pane_manager.panes[0]
            .tabs
            .iter()
            .map(|t| t.navigator.get_current_path().clone())
            .collect()
    }

    fn ancestor() -> Option<VirtualPath> {
        Some(VirtualPath::from_physical(PathBuf::from("C:\\")))
    }

    /// The default (no setting) **moves to the ancestor** as before. Not a single tab is lost.
    ///
    /// The control for the `close-tab` side. Without it, only "it closed" is checked, and it would
    /// stay green even if the default had come to close too.
    #[test]
    fn the_default_moves_to_the_ancestor_without_closing_the_tab() {
        let mut state = state_with_action(None);
        let window = HWND(std::ptr::null_mut());

        DirWatcherController::apply_fallback(&mut state, window, 0, ancestor);

        assert_eq!(
            tab_paths(&state).len(),
            2,
            "the tab is not closed by default"
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "by default the listing of the ancestor is submitted"
        );
    }

    /// With `"close-tab"`, **that tab closes** and no move to the ancestor happens.
    ///
    /// The remaining one is checked by its path. Checking only the count would pass even if a
    /// different tab had been closed.
    #[test]
    fn close_tab_closes_the_gone_tab_instead_of_moving_to_the_ancestor() {
        use crate::domain::config::WATCH_ON_FOLDER_GONE_CLOSE_TAB;

        let mut state = state_with_action(Some(WATCH_ON_FOLDER_GONE_CLOSE_TAB));
        let window = HWND(std::ptr::null_mut());

        DirWatcherController::apply_fallback(&mut state, window, 0, ancestor);

        let paths = tab_paths(&state);
        assert_eq!(paths.len(), 1, "the tab of the vanished folder closes");
        assert_eq!(
            paths[0],
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            "what remains is the tab that did not vanish (the one closed is `D:\\one`)"
        );
    }

    /// **A locked tab (#1395) is not closed even automatically.** `close_tabs` excludes the locked
    /// target, ends up empty and returns `false`, so `close_gone_tab` also returns `false`, and the
    /// caller (`apply_fallback`) flows into the branch for "could not be closed" — moving to the
    /// ancestor.
    #[test]
    fn gone_folder_on_locked_tab_falls_back_to_ancestor() {
        use crate::domain::config::WATCH_ON_FOLDER_GONE_CLOSE_TAB;

        let mut state = state_with_action(Some(WATCH_ON_FOLDER_GONE_CLOSE_TAB));
        // Lock the active tab (the vanished `D:\one`).
        state.ui.pane_manager.panes[0].tabs[1].attrs.locked = true;

        DirWatcherController::apply_fallback(&mut state, HWND(std::ptr::null_mut()), 0, ancestor);

        assert_eq!(
            tab_paths(&state).len(),
            2,
            "a locked tab cannot be closed, so the count does not change"
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "since it cannot be closed, the listing of the ancestor is submitted"
        );
    }

    /// A tab closed automatically **is not left in the closed-tab record (#1343)**.
    ///
    /// If it were left, it would spin in the loop "reopen" → listing fails → closed again by the
    /// same decision → the same entry returns to the top, and the records beneath it could not be
    /// reached. As a control, it first checks that a close by the user on the same scaffolding is
    /// recorded — without that, it could not be told apart from a "not recorded at all" mutation.
    #[test]
    fn a_tab_closed_because_its_folder_is_gone_is_not_recorded_for_reopening() {
        use crate::domain::config::WATCH_ON_FOLDER_GONE_CLOSE_TAB;

        let mut by_user = state_with_action(Some(WATCH_ON_FOLDER_GONE_CLOSE_TAB));
        unsafe {
            crate::presentation::keyboard::tab_ops::close_active_tab(
                &mut by_user,
                HWND(std::ptr::null_mut()),
            )
        };
        assert_eq!(
            by_user.ui.pane_manager.closed_tabs().len(),
            1,
            "control: it is recorded when the user closes it"
        );

        let mut state = state_with_action(Some(WATCH_ON_FOLDER_GONE_CLOSE_TAB));
        DirWatcherController::apply_fallback(&mut state, HWND(std::ptr::null_mut()), 0, ancestor);

        assert_eq!(
            tab_paths(&state).len(),
            1,
            "precondition: it was closed automatically"
        );
        assert!(
            state.ui.pane_manager.closed_tabs().is_empty(),
            "a vanished location cannot be reopened, so it is not left in the record"
        );
    }

    /// An unknown spelling falls to the default. The same when `"ancestor"` is given explicitly.
    #[test]
    fn unknown_and_explicit_ancestor_both_keep_the_tab() {
        use crate::domain::config::WATCH_ON_FOLDER_GONE_ANCESTOR;

        for action in [WATCH_ON_FOLDER_GONE_ANCESTOR, "close_tab", "1"] {
            let mut state = state_with_action(Some(action));
            DirWatcherController::apply_fallback(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                ancestor,
            );
            assert_eq!(
                tab_paths(&state).len(),
                2,
                "`{action}` should not close the tab"
            );
            // The count alone cannot be told apart from a "does nothing now" mutation. Check up to
            // the default **moving to the ancestor**.
            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .in_flight_listing
                    .is_some(),
                "`{action}` should be read as the default (move to the ancestor)"
            );
        }
    }

    /// **The last tab cannot be closed** (a rule of `close_tabs`), so in that case it moves to the
    /// ancestor.
    ///
    /// This pins that the fallback destination was not made to change with the tab count (disposing
    /// of the pane, jumping to `home://`).
    #[test]
    fn close_tab_falls_back_to_the_ancestor_for_the_last_tab() {
        use crate::domain::config::WATCH_ON_FOLDER_GONE_CLOSE_TAB;

        let mut state = state_with_action(Some(WATCH_ON_FOLDER_GONE_CLOSE_TAB));
        // Discard the second tab so that only one remains.
        state.ui.pane_manager.panes[0].remove_tab(0);
        assert_eq!(tab_paths(&state).len(), 1, "precondition: there is one tab");

        DirWatcherController::apply_fallback(&mut state, HWND(std::ptr::null_mut()), 0, ancestor);

        assert_eq!(tab_paths(&state).len(), 1, "the last tab is not closed");
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "since it cannot be closed, the listing of the ancestor is submitted as before"
        );
    }

    /// **If no ancestor survives, nothing happens even with `"close-tab"`** (#661).
    ///
    /// When a removable drive is removed or a network drive is unmapped, both the displayed folder
    /// and its ancestors become `Missing` together. The closing condition piggybacks on whether
    /// there is a fallback destination, so here it falls to "do not move" — if a separate
    /// condition for closing were introduced, the tab would vanish just from unplugging.
    #[test]
    fn nothing_happens_when_no_ancestor_survives() {
        use crate::domain::config::WATCH_ON_FOLDER_GONE_CLOSE_TAB;

        let mut state = state_with_action(Some(WATCH_ON_FOLDER_GONE_CLOSE_TAB));
        let window = HWND(std::ptr::null_mut());

        DirWatcherController::apply_fallback(&mut state, window, 0, || None);

        assert_eq!(
            tab_paths(&state).len(),
            2,
            "the tab is not closed if there is no ancestor"
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "it does not move either if there is no ancestor"
        );
    }

    /// The spelling used to name the folder in the toast goes through [`display_safe`] (#1987). A
    /// location whose last name cannot be obtained falls to the same spelling as the address bar.
    ///
    /// [`display_safe`]: crate::domain::suspicious_name::display_safe
    #[test]
    fn the_name_shown_when_closing_opens_bidi_controls() {
        assert_eq!(
            gone_display_name(&VirtualPath::from_physical(PathBuf::from(
                "C:\\work\\photo\u{202E}gnp"
            ))),
            "photo<U+202E>gnp",
            "bidirectional control characters should be expanded into the spelling"
        );
        assert_eq!(
            gone_display_name(&VirtualPath::from_physical(PathBuf::from("C:\\work\\docs"))),
            "docs",
            "an ordinary name is left as is"
        );
        assert!(
            gone_display_name(&VirtualPath::from_physical(PathBuf::from("C:\\"))).contains("C:"),
            "a location whose name cannot be obtained should fall to the address bar's spelling"
        );
    }

    // ---- Auto-update tuning (#1375) ----------------------------------------
    //
    // Whether to attach is confined to `reattach_watcher`. **The slot is `None` also when nothing
    // was attached**, so "nothing was attached" cannot be told apart, from the caller's state
    // alone, from "the file system did not support watching in the first place". A mock with
    // watch capability (`MockFileSystem::watchable`) is installed and the requests themselves are
    // counted to verify.

    /// A test state with a watch-capable FS installed, and that FS (for observing requests).
    fn watchable_state() -> (
        WindowState,
        std::sync::Arc<crate::tests::mocks::MockFileSystem>,
    ) {
        let fs =
            std::sync::Arc::new(crate::tests::mocks::MockFileSystem::new(vec!["C:\\"]).watchable());
        let state =
            crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs(
                fs.clone(),
            );
        (state, fs)
    }

    /// Whether pane 0 has a watch attached.
    fn has_watcher(state: &WindowState) -> bool {
        state.ui.dir_watchers.first().is_some_and(Option::is_some)
    }

    /// Install `count` items into pane 0's list (the material for the item-count threshold
    /// decision).
    fn show_items(state: &mut WindowState, count: usize) {
        let mock = crate::tests::mocks::MockListView::new();
        let unfiltered = mock.unfiltered_items.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
        let mut items = unfiltered.lock().unwrap();
        for i in 0..count {
            items.push(
                crate::presentation::windows::window_state::pane_test_support::mk_item(&format!(
                    "f{i}.txt"
                )),
            );
        }
    }

    /// Replace `[watch]` and re-attach the watches.
    fn apply_watch_config(
        state: &mut WindowState,
        window: HWND,
        watch: crate::domain::config::WatchConfig,
    ) {
        let config = crate::domain::config::AppConfig {
            watch: Some(watch),
            ..Default::default()
        };
        assert!(
            state.ui.watch.apply_config(&config),
            "precondition: this setting changes the tuning"
        );
        DirWatcherController::reapply_watch_policy(state, window);
    }

    /// The watch is attached with the configured debounce window, and a settings change
    /// **re-attaches it** (#1375).
    ///
    /// The debounce window is handed over once when the watch thread is created, so without
    /// re-attaching, the old window would keep taking effect until the next navigation (it would
    /// look as if changing it in the settings dialog does nothing).
    #[test]
    fn watch_uses_the_configured_debounce_and_is_reattached_on_change() {
        use crate::application::watch_tuning::DEFAULT_DEBOUNCE_MS;

        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());

        DirWatcherController::reattach_watcher(&mut state, window, 0);
        assert!(has_watcher(&state));
        assert_eq!(
            fs.watch_requests(),
            vec![(
                PathBuf::from("C:\\"),
                std::time::Duration::from_millis(DEFAULT_DEBOUNCE_MS as u64)
            )],
            "the default stays at the current behavior (150ms)"
        );

        apply_watch_config(
            &mut state,
            window,
            crate::domain::config::WatchConfig {
                debounce_ms: Some(400),
                ..Default::default()
            },
        );
        assert_eq!(
            fs.watch_requests().last().map(|(_, d)| *d),
            Some(std::time::Duration::from_millis(400)),
            "a settings change re-attaches and hands over the new window"
        );
    }

    /// Pausing detaches the watch and resuming brings it back (#1375).
    #[test]
    fn pausing_detaches_the_watcher_and_resuming_reattaches_it() {
        let (mut state, _fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        assert!(has_watcher(&state), "precondition: the watch is attached");

        assert!(DirWatcherController::toggle_auto_update(&mut state, window));
        assert!(!has_watcher(&state), "pausing drops the watch");

        assert!(!DirWatcherController::toggle_auto_update(
            &mut state, window
        ));
        assert!(has_watcher(&state), "resuming re-attaches it");
    }

    /// No watch is attached to a folder that matches an exclusion pattern (#1375).
    #[test]
    fn an_excluded_folder_is_not_watched() {
        let (mut state, _fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        apply_watch_config(
            &mut state,
            window,
            crate::domain::config::WatchConfig {
                excludes: Some(vec![r"C:\*".to_string()]),
                ..Default::default()
            },
        );

        DirWatcherController::reattach_watcher(&mut state, window, 0);
        assert!(
            !has_watcher(&state),
            "no watch is attached to an excluded path"
        );
    }

    /// **When the item count exceeds the threshold, the watch is dropped even though the path has
    /// not changed** (#1375).
    ///
    /// The re-attach has a "do nothing for the same path" guard, so if the policy decision were
    /// **after** that guard, a folder that was small when opened would stay watched however much it
    /// kept growing (the hole where the threshold takes effect only "when reopened in a state
    /// above the threshold"). This pins that the decision is before the guard.
    #[test]
    fn a_folder_crossing_the_threshold_loses_its_watcher_without_moving() {
        let (mut state, _fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        show_items(&mut state, 1);
        apply_watch_config(
            &mut state,
            window,
            crate::domain::config::WatchConfig {
                max_items: Some(3),
                ..Default::default()
            },
        );
        assert!(
            has_watcher(&state),
            "precondition: it is attached below the threshold"
        );

        // The same folder, but the items grow and reach the threshold (equivalent to a mass
        // creation from outside).
        show_items(&mut state, 3);
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        assert!(
            !has_watcher(&state),
            "on reaching the threshold, the watch is dropped even if the path is the same"
        );

        // It comes back if the count falls (it is not a one-way decision).
        show_items(&mut state, 2);
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        assert!(
            has_watcher(&state),
            "it is re-attached once below the threshold"
        );
    }

    /// The item count is not used for the decision while a listing is in progress (#1375).
    ///
    /// A streaming model has only been filled partway, so deciding on that count would make **the
    /// larger the folder, the more it looks "still small"** and slip past the threshold. The
    /// decision with the settled count is made by the re-attach at listing completion.
    #[test]
    fn the_threshold_is_not_judged_from_a_partial_listing() {
        let (mut state, _fs) = watchable_state();
        show_items(&mut state, 10);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(crate::application::job_manager::JobId::from_raw(1));

        assert_eq!(
            DirWatcherController::watched_item_count(&state, 0),
            None,
            "during a listing the count is treated as \"unknown\""
        );
    }

    // ---- Completions that started running **before** the pause (PR#1640 review P2) ---------
    //
    // Both the watch and the check stop the moment of pausing, but **what started running before
    // that lands** — an already posted `FsChanged` remains in the queue, and an existence check can
    // take tens of seconds on a network drive (measured 47.6s in #1198). Processing a landed result
    // as it is would make the pane move to an ancestor on its own after "Auto update paused" has
    // been shown. **Discarding it and leaving it to the resync on resume** is correct.
    //
    // The differential application (`FsEventsStatted` / `TreeFsEventsStatted`) already drops out.
    // For the list, `statted_batch_is_current` checks "whether the same watch target is attached",
    // so it does not apply once the watch is dropped by the pause. For the tree, the child-attach
    // generation is dropped together with the watch, so it is rejected by the generation check.
    // Here only the 2 routes that move a pane are blocked.

    /// The result of an existence check that arrives during the pause does not move the pane
    /// (#1375).
    ///
    /// View it paired with the control (if not paused, it moves to the ancestor). With only one of
    /// them, it would catch a "green because nothing happens" that is merely a configuration that
    /// does not move in the first place.
    #[test]
    fn a_probe_result_landing_after_the_pause_does_not_move_the_pane() {
        let ancestor = VirtualPath::from_physical(PathBuf::from("C:\\"));
        let gone = PathBuf::from("C:\\nextfiler-1375-gone");

        // Control: if not paused, the listing of the ancestor is submitted from the result for the
        // location that was gone.
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let window = HWND(std::ptr::null_mut());
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(gone.clone()));
        DirWatcherController::handle_existence_probed(
            &mut state,
            window,
            0,
            VirtualPath::from_physical(gone.clone()),
            Some(ancestor.clone()),
        );
        assert!(
            in_flight_listing(&state),
            "precondition: if not paused, it moves to the ancestor"
        );

        // The point: while paused, it does not move even for the same result.
        let mut paused = create_test_state();
        enable_role_resolve_jobs(&mut paused);
        paused.ui.watch.toggle_paused();
        paused.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(gone.clone()));
        DirWatcherController::handle_existence_probed(
            &mut paused,
            window,
            0,
            VirtualPath::from_physical(gone),
            Some(ancestor),
        );
        assert!(
            !in_flight_listing(&paused),
            "a check result that landed during the pause must not move the pane"
        );
    }

    /// An `FsChanged` that arrives during the pause does not dispose of the pane for
    /// self-deletion (#1375).
    ///
    /// The watch is dropped on pausing, but **a notification posted just before it remains in the
    /// queue**.
    #[test]
    fn a_fs_changed_landing_after_the_pause_does_not_fold_the_pane() {
        let gone = PathBuf::from("C:\\nextfiler-1375-does-not-exist");

        // Control: if not paused, the vanished displayed folder is disposed of.
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let window = HWND(std::ptr::null_mut());
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(gone.clone()));
        assert!(
            DirWatcherController::handle_self_deletion(&mut state, window, 0),
            "precondition: if not paused, the vanished displayed folder is disposed of"
        );

        // The point: do not dispose of it while paused (a miss is picked up by the resync on
        // resume).
        let mut paused = create_test_state();
        enable_role_resolve_jobs(&mut paused);
        paused.ui.watch.toggle_paused();
        paused.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(gone));
        assert!(
            !DirWatcherController::handle_self_deletion(&mut paused, window, 0),
            "a notification that landed during the pause must not move the pane"
        );
        assert!(!in_flight_listing(&paused));
    }

    /// A stat result that arrives during the pause is not applied to the list (#1375, PR#1640
    /// review P2).
    ///
    /// This is not a dedicated guard; it is because `statted_batch_is_current`'s "whether the same
    /// watch target is attached" fails on pausing (i.e. the watch is dropped). To **pin that it
    /// depends on that property**, it uses a stat failure — a result that would otherwise fall to a
    /// full re-listing (if it had been applied, `in_flight_listing` would be set).
    #[test]
    fn a_statted_batch_landing_after_the_pause_is_dropped() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        attach_watcher(&mut state, Vec::new());
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let result = statted_result(&state, "C:\\", view_id);

        // Pause and drop the watch (the same route as production).
        state.ui.watch.toggle_paused();
        DirWatcherController::reapply_watch_policy(&mut state, HWND(std::ptr::null_mut()));
        assert!(
            state.ui.dir_watchers.first().is_some_and(Option::is_none),
            "precondition: the watch is dropped by the pause"
        );

        DirWatcherController::handle_fs_events_statted(
            &mut state,
            HWND(std::ptr::null_mut()),
            result,
        );
        assert!(
            !in_flight_listing(&state),
            "a stat result that landed during the pause is not applied (and no fallback re-listing is triggered either)"
        );
        assert!(
            !stat_in_flight(&state),
            "the mark is cleared even when discarding"
        );
    }

    /// While paused, the existence check of the displayed folder is not triggered either (#1375).
    ///
    /// If only the watches were stopped and this check kept running, a pane that was meant to be
    /// stopped would **move to an ancestor on its own**. The decision is looked at as a pure
    /// function because the check goes out to a background thread and can finish immediately —
    /// observing "did the worker wake up" after the fact would be green only on a fast machine.
    #[test]
    fn the_periodic_existence_check_is_skipped_while_paused() {
        let (mut state, _fs) = watchable_state();
        assert_eq!(
            DirWatcherController::panes_to_probe(&state),
            vec![(0, PathBuf::from("C:\\"))],
            "precondition: normally the displayed local folder is checked"
        );

        state.ui.watch.toggle_paused();
        assert!(
            DirWatcherController::panes_to_probe(&state).is_empty(),
            "while paused, not a single pane is checked"
        );
    }

    // ---- Watch events also pass through the listing filter (#1457) ----------------------

    /// Build a result in which the `names` directly under `dir` have been stat-ed (`get_item` of
    /// `MockFileSystem` succeeds for any path, and the attributes are all 0). Only `gone.txt` is
    /// made a stat failure.
    fn stats_for(
        dir: &str,
        names: &[&str],
    ) -> crate::presentation::windows::window_state::fs_event_stat::FsEventStats {
        let fs = crate::tests::mocks::MockFileSystem::new(vec![dir]);
        fs.set_get_item_error(
            PathBuf::from(dir).join("gone.txt"),
            "stat failed".to_string(),
        );
        let fs: std::sync::Arc<dyn crate::domain::FileSystem> = std::sync::Arc::new(fs);
        let mut targets: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        targets.push("gone.txt".to_string());
        crate::presentation::windows::window_state::fs_event_stat::collect(
            &fs,
            std::path::Path::new(dir),
            &targets,
        )
    }

    fn hiding(patterns: &str) -> crate::application::visibility_filter::VisibilityFilter {
        crate::application::visibility_filter::VisibilityFilter {
            show_hidden: false,
            hide: crate::domain::name_matcher::NameMatcher::parse_masks(patterns)
                .map(std::sync::Arc::new),
        }
    }

    /// Names dropped in the listing do not enter the list through watch events either (#1457).
    ///
    /// `Thumbs.db` and `~$report.docx` match the pattern "the moment they are created", so if the
    /// differential application let the filter pass through, the main use of this feature would
    /// break on the route where it occurs most.
    #[test]
    fn watcher_diffs_skip_names_the_global_hide_patterns_reject() {
        let dir = std::path::Path::new("C:\\p");
        let stats = stats_for("C:\\p", &["Thumbs.db", "keep.txt", "old.txt", "a.tmp"]);
        let v = hiding("thumbs.db;*.tmp");

        // Added: a matching name is not inserted. A name that does not match is inserted as
        // before.
        assert!(matches!(
            list_diff_for_event(FsEvent::Added("Thumbs.db".into()), dir, &stats, &v),
            EventDiff::Skip
        ));
        assert!(matches!(
            list_diff_for_event(FsEvent::Added("keep.txt".into()), dir, &stats, &v),
            EventDiff::Apply(ListDiff::Insert(_), Some(_))
        ));
        // Renamed: if renamed to a matching name, remove the old name (if the old name is not in
        // the list, the deletion passes through).
        assert!(matches!(
            list_diff_for_event(
                FsEvent::Renamed {
                    old_name: "old.txt".into(),
                    new_name: "a.tmp".into(),
                },
                dir,
                &stats,
                &v,
            ),
            EventDiff::Apply(ListDiff::Remove(ref old), None) if old == "old.txt"
        ));
        // Modified: a matching name is removed (if it is in the list).
        assert!(matches!(
            list_diff_for_event(FsEvent::Modified("a.tmp".into()), dir, &stats, &v),
            EventDiff::Apply(ListDiff::Remove(ref n), None) if n == "a.tmp"
        ));
        // A stat failure falls back regardless of the filter.
        assert!(matches!(
            list_diff_for_event(FsEvent::Added("gone.txt".into()), dir, &stats, &v),
            EventDiff::Fallback
        ));
    }

    /// Files added by a watch diff to a list sorted by metadata are submitted to the scan **as a
    /// single one after the batch** (#1385).
    ///
    /// Fails when: no scan is triggered after the diff (the added files line up at the end
    /// unscanned) / one is triggered per item (a scan goes out for just the first item, and the
    /// rest are rejected by the in-flight check and not read until the next opportunity — it
    /// checks from the count in the completion notification that there is 1 scan with 2 targets).
    #[test]
    fn watcher_diff_triggers_rescan_of_new_files() {
        use crate::application::item_model::{SortRole, SortSpec};
        use crate::domain::item_metadata::MetadataField;
        use crate::presentation::windows::window_state::ViewSettingsController;
        use crate::presentation::windows::window_state::pane_test_support::{
            ScanProbe, attach_scan_probe, mk_item, wait_until_jobs_idle,
        };
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let (mut state, _fs) = watchable_state();
        let probe = ScanProbe::new(&[("a.txt", "A"), ("b.txt", "B")], false);
        attach_scan_probe(&mut state, &probe);
        let host = attach_real_list_view(&mut state, vec![mk_item("a.txt"), mk_item("b.txt")]);
        let title = SortRole::Metadata(MetadataField::Title);

        // Sort by metadata. The first scan makes the existing 2 items scanned.
        ViewSettingsController::request_sort(&mut state, 0, SortSpec::single(title, false));
        wait_until_jobs_idle(&state);
        let first = probe
            .take_done()
            .pop()
            .expect("completion of the first scan");
        crate::presentation::windows::window_state::MetadataSortController::handle_scanned(
            &mut state, first,
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab().metadata_scan,
            None,
            "precondition: the existing 2 items are scanned"
        );

        // 2 items are added by the watch diff.
        let stats = stats_for("C:\\", &["c.txt", "d.txt"]);
        DirWatcherController::apply_list_events(
            &mut state,
            0,
            std::path::Path::new("C:\\"),
            vec![
                FsEvent::Added("c.txt".into()),
                FsEvent::Added("d.txt".into()),
            ],
            &stats,
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .metadata_scan
                .is_some(),
            "a scan is submitted after the diff batch"
        );
        wait_until_jobs_idle(&state);
        let done = probe.take_done();
        assert_eq!(done.len(), 1, "only one scan");
        let mut names: Vec<String> = probe.asked().into_iter().skip(2).collect();
        names.sort();
        assert_eq!(
            names,
            vec!["c.txt", "d.txt"],
            "the 2 added items are read together"
        );
        assert_eq!(done[0].results.len(), 2);

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// The Details tab shows the links of `C:\\a.txt`, read to the end (#3373).
    fn show_read_links(state: &mut WindowState) {
        use crate::presentation::windows::window_state::pane_test_support::enable_role_resolve_jobs;
        enable_role_resolve_jobs(state);
        let layout = &mut state.ui.layout_state;
        layout.preview_visible = true;
        layout.side_pane_tab = crate::domain::config::SidePaneTab::Details;
        layout.info_links = Some((
            crate::presentation::windows::window_state::layout_state::InfoKey {
                folder_url: "C:/".to_string(),
                path: PathBuf::from(r"C:\a.txt"),
                size: 0,
                modified: None,
            },
            None,
        ));
        layout.info_links_in_flight = None;
    }

    /// `a.txt` as it is after a write by another program: 23 bytes, a time and an attribute.
    fn rewritten() -> crate::domain::FileItem {
        use crate::presentation::windows::window_state::pane_test_support::mk_item;
        let mut item = mk_item("a.txt");
        item.size = 23;
        item.last_modified = Some(std::time::SystemTime::now());
        item.attributes = 1;
        item
    }

    /// Puts the cursor of pane 0 on its first row.
    fn focus_first(state: &WindowState) {
        let tab = state.ui.pane_manager.panes[0].active_tab();
        tab.list_view.as_ref().expect("list").set_selected_item(0);
    }

    /// Applies a write to `a.txt` as a watch diff of the folder.
    fn apply_write(state: &mut WindowState) {
        let dir = std::path::Path::new("C:\\");
        let stats = crate::presentation::windows::window_state::fs_event_stat::FsEventStats::of(
            rewritten(),
        );
        let events = vec![FsEvent::Modified("a.txt".into())];
        DirWatcherController::apply_list_events(state, 0, dir, events, &stats);
    }

    /// The Details tab has the size, the time and the attribute of [`rewritten`].
    fn assert_details_rewritten(state: &WindowState) {
        use crate::presentation::windows::window_state::layout_state::InfoShape;
        let layout = &state.ui.layout_state;
        let view = layout.info_view.as_ref().expect("details");
        let size = crate::presentation::utils::format_size(23);
        assert!(view.rows.iter().any(|row| row.value == size), "{view:?}");
        let shown = layout.info_shown.as_ref().expect("shown");
        assert!(
            matches!(
                shown.shape,
                InfoShape::Item {
                    size: 23,
                    modified: Some(_),
                    attributes: 1,
                    ..
                }
            ),
            "{shown:?}"
        );
    }

    /// Another program writes to the file under the cursor (#3384).
    #[test]
    fn watcher_diff_rebuilds_the_details() {
        use crate::presentation::windows::window_state::pane_test_support::mk_item;
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let (mut state, _fs) = watchable_state();
        let host = attach_real_list_view(&mut state, vec![mk_item("a.txt")]);
        focus_first(&state);
        show_read_links(&mut state);
        apply_write(&mut state);
        assert_details_rewritten(&state);
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// The same for the diff of a search result listing, which is applied by another function.
    #[test]
    fn search_diff_rebuilds_the_details() {
        use crate::domain::live_search::LiveSearchChange;
        use crate::presentation::windows::window_state::pane_test_support::mk_item;
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        let base = PathBuf::from(r"C:\base");
        let listing = show_search_listing(&mut state, fs.clone(), base, r"x in:C:\root1");
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        let host = attach_real_list_view(&mut state, vec![mk_item("a.txt")]);
        focus_first(&state);
        show_read_links(&mut state);
        let changes = vec![LiveSearchChange::Upsert(rewritten())];
        let result = search_rematch_result(&state, listing, changes);
        DirWatcherController::handle_search_events_rematched(&mut state, window, result);
        assert_details_rewritten(&state);
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// Both routes tell the Details tab that a file was replaced, before the diff is applied.
    #[test]
    fn both_routes_report_a_replaced_file_to_the_details() {
        use crate::presentation::windows::window_state::layout_state::InfoKey;
        let hold = |state: &mut WindowState, path: &str| {
            let key = InfoKey {
                folder_url: String::new(),
                path: PathBuf::from(path),
                size: 0,
                modified: None,
            };
            state.ui.layout_state.info_metadata = Some((key, Default::default()));
        };
        let events = || {
            vec![FsEvent::Renamed {
                old_name: "new.tmp".into(),
                new_name: "a.txt".into(),
            }]
        };
        let window = HWND(std::ptr::null_mut());

        let (mut state, _fs) = watchable_state();
        attach_watcher(&mut state, events());
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Physical(PathBuf::from("C:\\")));
        hold(&mut state, r"C:\a.txt");
        DirWatcherController::apply_fs_events(&mut state, window, 0);
        assert!(state.ui.layout_state.info_metadata_replaced, "folder");

        let (mut state, fs) = watchable_state();
        let base = PathBuf::from(r"C:\base");
        show_search_listing(&mut state, fs, base, r"x in:C:\root1");
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        *state.ui.search_watchers[0].as_ref().unwrap().roots[0]
            .events
            .lock()
            .unwrap() = events();
        hold(&mut state, r"C:\root1\a.txt");
        DirWatcherController::apply_fs_events(&mut state, window, 0);
        assert!(state.ui.layout_state.info_metadata_replaced, "search");
    }

    /// The Preview tab does not load the file again after every write (#3384).
    #[test]
    fn watcher_diff_leaves_the_preview_tab_alone() {
        use crate::presentation::windows::window_state::pane_test_support::{
            enable_role_resolve_jobs, mk_item,
        };
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let (mut state, _fs) = watchable_state();
        let host = attach_real_list_view(&mut state, vec![mk_item("a.txt")]);
        focus_first(&state);
        enable_role_resolve_jobs(&mut state);
        state.ui.layout_state.preview_visible = true;
        state.ui.layout_state.side_pane_tab = crate::domain::config::SidePaneTab::Preview;
        let generation = state.ui.layout_state.preview_generation;
        apply_write(&mut state);
        let layout = &state.ui.layout_state;
        assert_eq!(layout.preview_generation, generation);
        assert!(layout.preview_shown.is_none() && layout.info_view.is_none());
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// A name added to the folder changes neither the size nor the time of the other names, so a
    /// watch diff has the links read again (#3373).
    #[test]
    fn watcher_diff_rereads_the_shown_links() {
        use crate::presentation::windows::window_state::pane_test_support::mk_item;
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let (mut state, _fs) = watchable_state();
        let host = attach_real_list_view(&mut state, vec![mk_item("a.txt")]);
        show_read_links(&mut state);
        DirWatcherController::apply_list_events(
            &mut state,
            0,
            std::path::Path::new("C:\\"),
            vec![FsEvent::Added("b.txt".into())],
            &stats_for("C:\\", &["b.txt"]),
        );
        assert!(state.ui.layout_state.info_links_in_flight.is_some());
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// The same for the diff of a search result listing, which is applied by another function.
    #[test]
    fn search_diff_rereads_the_shown_links() {
        use crate::domain::live_search::LiveSearchChange;
        use crate::presentation::windows::window_state::pane_test_support::mk_item;
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        let listing = show_search_listing(
            &mut state,
            fs.clone(),
            PathBuf::from(r"C:\base"),
            r"x in:C:\root1",
        );
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        let host = attach_real_list_view(&mut state, vec![mk_item("a.txt")]);
        show_read_links(&mut state);
        let result = search_rematch_result(
            &state,
            listing,
            vec![LiveSearchChange::Upsert(mk_item("b.txt"))],
        );
        DirWatcherController::handle_search_events_rematched(&mut state, window, result);
        assert!(state.ui.layout_state.info_links_in_flight.is_some());
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    // ---- Take the per-item stat of watch events off the UI thread (#1206) ----------

    /// A stub for building an `ActiveDirWatcher` without attaching a real watcher
    /// (`ReadDirectoryChangesW`).
    struct StubWatch;

    impl crate::domain::watcher::DirectoryWatch for StubWatch {
        fn wait_until_armed(&self, _timeout: std::time::Duration) -> bool {
            true
        }
    }

    /// Attach a watch with `events` accumulated to pane 0's displayed folder (the initial path
    /// `C:\` of `create_test_state`).
    fn attach_watcher(state: &mut WindowState, events: Vec<FsEvent>) {
        state.ui.dir_watchers = vec![Some(
            crate::presentation::windows::window_state::state::ActiveDirWatcher {
                path: PathBuf::from("C:\\"),
                watcher: Box::new(StubWatch),
                events: std::sync::Arc::new(std::sync::Mutex::new(events)),
                parent_watcher: None,
            },
        )];
    }

    /// The result of pane 0's background stat coming back in the form "stat-ed `a.txt` of `dir` but
    /// could not obtain it". The claim ticket is also held, as in production (the mark is not
    /// cleared until the result is applied).
    fn statted_result(
        state: &WindowState,
        dir: &str,
        view_id: crate::application::roles_updater::ViewId,
    ) -> crate::presentation::windows::window_state::fs_event_stat::ListStatResult {
        use crate::presentation::windows::window_state::fs_event_stat::{
            self, ListStatResult, StatKey,
        };
        ListStatResult {
            pane_index: 0,
            dir: PathBuf::from(dir),
            view_id,
            sort_generation: state.ui.pane_manager.panes[0].active_tab().sort_generation,
            events: vec![FsEvent::Added("a.txt".into())],
            stats: Default::default(),
            ticket: fs_event_stat::begin_stat(&state.ui.fs_event_stat, StatKey::List(0))
                .expect("can be taken when no stat is in progress"),
        }
    }

    fn stat_in_flight(state: &WindowState) -> bool {
        use crate::presentation::windows::window_state::fs_event_stat::{self, StatKey};
        fs_event_stat::is_in_flight(&state.ui.fs_event_stat, StatKey::List(0))
    }

    fn in_flight_listing(state: &WindowState) -> bool {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
            .is_some()
    }

    /// The per-item stat of the differential application **is not run on the UI thread** (#1206).
    ///
    /// The FS is made to fail, so **a synchronous implementation would fail the stat on the spot
    /// and always submit a full re-listing** — that is, the asynchrony can be detected even on a
    /// fast local FS (the same type of test as "the value is `None` right after" in #1192). If it
    /// went out to the background, it is correct that nothing has happened right after returning.
    #[test]
    fn list_diff_does_not_stat_on_ui_thread() {
        let fs = std::sync::Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]));
        fs.set_should_fail(true);
        let mut state =
            crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs(
                fs,
            );
        enable_role_resolve_jobs(&mut state);
        attach_watcher(&mut state, vec![FsEvent::Added("a.txt".into())]);

        DirWatcherController::apply_fs_events(&mut state, HWND(std::ptr::null_mut()), 0);

        assert!(
            !in_flight_listing(&state),
            "the stat should run in the background, and the fallback listing is not submitted on the spot"
        );
    }

    /// A name from the list watch that points outside the watched folder is neither stat-ed nor
    /// inserted: it turns the batch into an overflow, which re-lists the folder on the spot
    /// (#3284). Before the fix each of these went to the background stat as `C:\` joined with the
    /// name, and a successful stat inserted a row pointing outside (measured).
    #[test]
    fn list_watch_refuses_escaping_names_with_a_full_relisting() {
        for name in [
            r"D:\outside.txt",
            r"..\outside.txt",
            "D:outside.txt",
            r"\\srv\share\x.txt",
        ] {
            let fs = std::sync::Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]));
            let mut state =
                crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs(
                    fs,
                );
            enable_role_resolve_jobs(&mut state);
            attach_watcher(&mut state, vec![FsEvent::Added(name.into())]);

            DirWatcherController::apply_fs_events(&mut state, HWND(std::ptr::null_mut()), 0);

            assert!(
                in_flight_listing(&state) && !stat_in_flight(&state),
                "{name:?} should re-list the folder instead of being stat-ed"
            );
        }
    }

    /// An item whose stat result could not be obtained falls to a full re-listing **on the side
    /// that receives the result** (preserving the #536 route).
    ///
    /// This checks that moving to the background did not drop the wiring of "fall back on
    /// failure" altogether. With only the test above, an implementation that "does nothing" would
    /// be green.
    #[test]
    fn statted_batch_falls_back_to_refresh_when_stat_failed() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        attach_watcher(&mut state, Vec::new());
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;

        // Empty stats = the result that the stat of `C:\a.txt` failed.
        let result = statted_result(&state, "C:\\", view_id);
        DirWatcherController::handle_fs_events_statted(
            &mut state,
            HWND(std::ptr::null_mut()),
            result,
        );

        assert!(
            in_flight_listing(&state),
            "a stat failure cannot be applied as a diff, so it should fall to a full re-listing"
        );
        assert!(
            !stat_in_flight(&state),
            "the mark is cleared once applying finishes (if it fails to be cleared, this pane never gets diffs applied again)"
        );
    }

    /// The result of a background stat is **discarded if the pane moved during the stat**
    /// (#1206).
    ///
    /// It can take more than ten seconds, so by the time it comes back the pane may be looking at
    /// a different location. Without the comparison, a diff unrelated to where the user is now
    /// (or its fallback re-listing) would be applied.
    #[test]
    fn statted_batch_is_dropped_when_pane_moved_away() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        attach_watcher(&mut state, Vec::new());
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;

        // What was stat-ed is `C:\other`, but it is now looking at `C:\`.
        let result = statted_result(&state, "C:\\other", view_id);
        DirWatcherController::handle_fs_events_statted(
            &mut state,
            HWND(std::ptr::null_mut()),
            result,
        );

        assert!(
            !in_flight_listing(&state),
            "if it moved during the stat, the result should be discarded altogether (and no fallback is triggered either)"
        );
        assert!(
            !stat_in_flight(&state),
            "the mark is cleared even when discarding (if it fails to be cleared, this pane never gets diffs applied again)"
        );
    }

    /// The result of a background stat is **discarded if a re-listing intervened during the
    /// stat** (PR#1213 review finding).
    ///
    /// If the same tab goes back and forth `A → B → A`, or the same folder is refreshed, the
    /// location, `view_id` and watch target all return to the original, so checking only those
    /// would miss the listing that intervened. The list after a listing is authoritative (files
    /// that vanished after the stat are already folded in), so Inserting a stale `FileItem` into
    /// it would resurrect a row that does not exist.
    #[test]
    fn statted_batch_is_dropped_when_listing_intervened() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        attach_watcher(&mut state, Vec::new());
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let result = statted_result(&state, "C:\\", view_id);

        // A re-listing completed during the stat (the generation that `apply_items_to_pane` /
        // streaming advances).
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .bump_sort_generation();
        DirWatcherController::handle_fs_events_statted(
            &mut state,
            HWND(std::ptr::null_mut()),
            result,
        );

        assert!(
            !in_flight_listing(&state),
            "if a listing intervened, the result should be discarded altogether (and no fallback is triggered either)"
        );
        assert!(
            !stat_in_flight(&state),
            "the mark is cleared even when discarding"
        );
    }

    /// The in-place editing of a created item (#884) is **not started while waiting for the
    /// result of the background stat** (#1206).
    ///
    /// The differential application dismisses the inline edit in `apply_diff`. If it were started
    /// at the time the listing completes, it would be trampled by the diff of the stat result that
    /// arrives late. The side that receives the result calls again **after** applying the diff.
    #[test]
    fn pending_inline_rename_waits_for_background_stat() {
        use crate::presentation::windows::window_state::fs_event_stat::{self, StatKey};

        let mut state = create_test_state();
        let mock = crate::tests::mocks::MockListView::new();
        let model_items = mock.model_items.clone();
        let inline_rename_at = mock.inline_rename_at.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
        model_items.lock().unwrap().push(
            crate::presentation::windows::window_state::pane_test_support::mk_item("new.txt"),
        );
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_inline_rename = Some(
            crate::presentation::windows::window_state::PendingInlineEdit::by_name(
                "new.txt".to_string(),
            ),
        );

        // Call it with the stat-in-progress mark kept set (keep holding the claim ticket = the
        // state in which the worker is running).
        let ticket = fs_event_stat::begin_stat(&state.ui.fs_event_stat, StatKey::List(0));
        assert!(ticket.is_some());
        super::super::FileOperationController::try_begin_pending_inline_rename(&mut state, 0);

        assert!(
            inline_rename_at.lock().unwrap().is_none(),
            "in-place editing is not started while waiting for the stat (it would be trampled by the diff)"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_inline_rename
                .as_ref()
                .map(|p| p.name.as_str()),
            Some("new.txt"),
            "the pending value is not used up, and is kept so it can be restarted after the stat completes"
        );

        // Once the mark is cleared, it starts as before.
        drop(ticket);
        super::super::FileOperationController::try_begin_pending_inline_rename(&mut state, 0);
        assert_eq!(*inline_rename_at.lock().unwrap(), Some(0));
    }

    fn renamed(old: &str, new: &str) -> FsEvent {
        FsEvent::Renamed {
            old_name: old.to_string(),
            new_name: new.to_string(),
        }
    }

    #[test]
    fn rename_follow_target_follows_focused_rename() {
        let events = vec![FsEvent::Added("x.txt".into()), renamed("a.txt", "b.txt")];
        assert_eq!(
            rename_follow_target(Some("a.txt"), &events),
            Some("b.txt".to_string())
        );
    }

    #[test]
    fn rename_follow_target_ignores_unrelated_rename() {
        let events = vec![renamed("other.txt", "renamed.txt")];
        // None if the focused item is not the target (preserving the index-restoring behavior).
        assert_eq!(rename_follow_target(Some("a.txt"), &events), None);
    }

    #[test]
    fn rename_follow_target_follows_chain() {
        // If renames chain within the debounce window, follow them to the final new name.
        let events = vec![renamed("a.txt", "b.txt"), renamed("b.txt", "c.txt")];
        assert_eq!(
            rename_follow_target(Some("a.txt"), &events),
            Some("c.txt".to_string())
        );
    }

    #[test]
    fn rename_follow_target_none_without_rename() {
        let events = vec![
            FsEvent::Added("x.txt".into()),
            FsEvent::Removed("y.txt".into()),
        ];
        assert_eq!(rename_follow_target(Some("a.txt"), &events), None);
        // None also when there is no focused item at all.
        assert_eq!(
            rename_follow_target(None, &[renamed("a.txt", "b.txt")]),
            None
        );
    }

    #[test]
    fn nearest_existing_ancestor_skips_self_and_missing_parents() {
        // C:\a\b\c is displayed and only a remains (b and c are deleted) → go back to C:\a.
        let existing: std::collections::HashSet<PathBuf> =
            [PathBuf::from("C:\\a"), PathBuf::from("C:\\")]
                .into_iter()
                .collect();
        let path = PathBuf::from("C:\\a\\b\\c");
        assert_eq!(
            nearest_existing_ancestor(&path, |p| existing.contains(p)),
            Some(PathBuf::from("C:\\a"))
        );
    }

    #[test]
    fn nearest_existing_ancestor_returns_immediate_parent_when_present() {
        let path = PathBuf::from("C:\\foo\\bar");
        // If the parent C:\foo is alive, return it (bar itself is excluded).
        assert_eq!(
            nearest_existing_ancestor(&path, |p| p == std::path::Path::new("C:\\foo")),
            Some(PathBuf::from("C:\\foo"))
        );
    }

    // ---- Invalidation of the persistent folder-size cache (#1415) ----------------------

    fn cache_url(path: &std::path::Path) -> String {
        VirtualPath::from_physical(path.to_path_buf()).to_canonical_url()
    }

    fn seed_cache_entry(
        cache: &crate::application::folder_size_cache::FolderSizeCache,
        path: &std::path::Path,
    ) {
        cache.record(
            &cache_url(path),
            crate::application::folder_size::FolderSizeTotals {
                bytes: 1,
                files: 1,
                ..Default::default()
            },
            None,
            std::time::SystemTime::UNIX_EPOCH,
        );
    }

    /// `dir` itself, its ancestors and the children the events point at (with everything under
    /// them) are gone, and siblings remain. For a rename, both the old name and the new name are
    /// gone.
    #[test]
    fn watcher_events_invalidate_dir_and_ancestors() {
        let cache = crate::application::folder_size_cache::FolderSizeCache::new();
        let dir = PathBuf::from(r"C:\a\b");
        let ancestor = PathBuf::from(r"C:\a");
        let root = PathBuf::from(r"C:\");
        let sibling = PathBuf::from(r"C:\a\c");
        let changed_child = dir.join("sub");
        let descendant_of_changed = changed_child.join("deep");
        let renamed_old = dir.join("old.txt");
        let renamed_new = dir.join("new.txt");

        for p in [
            &dir,
            &ancestor,
            &root,
            &sibling,
            &changed_child,
            &descendant_of_changed,
            &renamed_old,
            &renamed_new,
        ] {
            seed_cache_entry(&cache, p);
        }

        let events = vec![
            FsEvent::Added("sub".into()),
            FsEvent::Renamed {
                old_name: "old.txt".into(),
                new_name: "new.txt".into(),
            },
        ];
        invalidate_folder_size_cache_for_events(&cache, &dir, &events, false);

        assert!(
            cache.lookup(&cache_url(&dir), None).is_none(),
            "dir itself should be gone"
        );
        assert!(
            cache.lookup(&cache_url(&ancestor), None).is_none(),
            "the ancestor should be gone"
        );
        assert!(
            cache.lookup(&cache_url(&root), None).is_none(),
            "the ancestors up to the root should be gone"
        );
        assert!(
            cache.lookup(&cache_url(&sibling), None).is_some(),
            "the sibling folder should remain"
        );
        assert!(
            cache.lookup(&cache_url(&changed_child), None).is_none(),
            "the child the event points at should be gone"
        );
        assert!(
            cache
                .lookup(&cache_url(&descendant_of_changed), None)
                .is_none(),
            "everything under the child the event points at should be gone too"
        );
        assert!(
            cache.lookup(&cache_url(&renamed_old), None).is_none(),
            "the old name of the rename should be gone too"
        );
        assert!(
            cache.lookup(&cache_url(&renamed_new), None).is_none(),
            "the new name of the rename should be gone too"
        );
    }

    /// overflow (information lost) invalidates everything under `dir` (because it is unknown which
    /// child changed).
    #[test]
    fn watcher_overflow_invalidates_the_whole_subtree() {
        let cache = crate::application::folder_size_cache::FolderSizeCache::new();
        let dir = PathBuf::from(r"C:\a\b");
        let ancestor = PathBuf::from(r"C:\a");
        let descendant = dir.join("sub");
        let sibling = PathBuf::from(r"C:\a\c");

        for p in [&dir, &ancestor, &descendant, &sibling] {
            seed_cache_entry(&cache, p);
        }

        invalidate_folder_size_cache_for_events(&cache, &dir, &[FsEvent::Overflow], true);

        assert!(cache.lookup(&cache_url(&dir), None).is_none());
        assert!(cache.lookup(&cache_url(&ancestor), None).is_none());
        assert!(
            cache.lookup(&cache_url(&descendant), None).is_none(),
            "overflow should invalidate everything under it too"
        );
        assert!(
            cache.lookup(&cache_url(&sibling), None).is_some(),
            "the sibling folder should remain"
        );
    }

    /// `apply_fs_events` is **wired** to the invalidation (the 2 tests above call the helper
    /// directly, so they would stay green even if the call were removed). A batch of only
    /// deletions goes through the route applied on the spot.
    #[test]
    fn apply_fs_events_invalidates_the_folder_size_cache() {
        let fs =
            std::sync::Arc::new(crate::tests::mocks::MockFileSystem::new(vec!["C:\\"]).watchable());
        let mut state =
            crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs(
                fs,
            );
        let cache =
            std::sync::Arc::new(crate::application::folder_size_cache::FolderSizeCache::new());
        let watched = PathBuf::from(r"C:\");
        let removed = watched.join("sub");
        let untouched = watched.join("other");
        for p in [&watched, &removed, &untouched] {
            seed_cache_entry(&cache, p);
        }
        state.services.folder_size_cache = Some(cache.clone());
        attach_watcher(&mut state, vec![FsEvent::Removed("sub".into())]);

        DirWatcherController::apply_fs_events(&mut state, HWND(std::ptr::null_mut()), 0);

        assert!(
            cache.lookup(&cache_url(&watched), None).is_none(),
            "the value of the watch target remains"
        );
        assert!(
            cache.lookup(&cache_url(&removed), None).is_none(),
            "the value of the vanished child remains"
        );
        assert!(
            cache.lookup(&cache_url(&untouched), None).is_some(),
            "a child that is not in the events must not be removed"
        );
    }

    /// Even on the route that falls to a full re-listing because the displayed folder and the
    /// watch target disagree, the invalidation is based on the **watch target** (the names in the
    /// events are relative to the watch target).
    #[test]
    fn a_watch_path_mismatch_still_invalidates_around_the_watched_folder() {
        let fs =
            std::sync::Arc::new(crate::tests::mocks::MockFileSystem::new(vec!["C:\\"]).watchable());
        let mut state =
            crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs(
                fs,
            );
        let cache =
            std::sync::Arc::new(crate::application::folder_size_cache::FolderSizeCache::new());
        let watched = PathBuf::from(r"C:\elsewhere");
        let child = watched.join("sub");
        let sibling = PathBuf::from(r"C:\other");
        for p in [&watched, &child, &sibling] {
            seed_cache_entry(&cache, p);
        }
        state.services.folder_size_cache = Some(cache.clone());
        attach_watcher(&mut state, vec![FsEvent::Modified("sub".into())]);
        state.ui.dir_watchers[0].as_mut().unwrap().path = watched.clone();

        DirWatcherController::apply_fs_events(&mut state, HWND(std::ptr::null_mut()), 0);

        assert!(cache.lookup(&cache_url(&watched), None).is_none());
        assert!(
            cache.lookup(&cache_url(&child), None).is_none(),
            "the event's child should be resolved relative to the watch target"
        );
        assert!(cache.lookup(&cache_url(&sibling), None).is_some());
    }

    #[test]
    fn nearest_existing_ancestor_none_when_all_gone() {
        let path = PathBuf::from("C:\\foo\\bar");
        assert_eq!(nearest_existing_ancestor(&path, |_| false), None);
    }

    // ---- Self-deletion fallback for file systems without a watch (#1310) ----------

    use crate::presentation::utils::PathPresence;
    use crate::presentation::windows::window_state::pane_test_support::{
        existence_probe_in_flight, gd_path, next_probe, probing_fs, show_gdrive_folder,
    };

    /// The 3 levels of the state in which `Folder1/Folder3` is open. `Folder3` is the one that is
    /// deleted.
    const FOLDER3: &[(&str, &str)] = &[
        ("root", "Google Drive"),
        ("id1", "Folder1"),
        ("id3", "Folder3"),
    ];

    fn gd_folder3() -> VirtualPath {
        gd_path(FOLDER3)
    }

    fn gd_folder1() -> VirtualPath {
        gd_path(&[("root", "Google Drive"), ("id1", "Folder1")])
    }

    fn presence_of(missing: &[&str], present: &[&str]) -> impl Fn(&VirtualPath) -> PathPresence {
        let missing: Vec<String> = missing.iter().map(|s| s.to_string()).collect();
        let present: Vec<String> = present.iter().map(|s| s.to_string()).collect();
        move |p: &VirtualPath| {
            let id = p.fs_boundary_path().to_string_lossy().to_string();
            if missing.contains(&id) {
                PathPresence::Missing
            } else if present.contains(&id) {
                PathPresence::Present
            } else {
                PathPresence::Unknown
            }
        }
    }

    /// If the parent is alive, go there. The item itself is excluded (the same convention as the
    /// local version).
    #[test]
    fn ancestor_walk_stops_at_the_first_living_parent() {
        assert_eq!(
            nearest_existing_ancestor_vpath(&gd_folder3(), presence_of(&["id3"], &["id1"])),
            Some(gd_folder1())
        );
    }

    /// If the parent is gone too, go back to the grandparent. If the grandparent is the service
    /// root, go there **without verifying**. The root is determined by the config and device
    /// enumeration, and does not disappear through file operations.
    #[test]
    fn ancestor_walk_climbs_past_missing_parents_to_the_service_root() {
        assert_eq!(
            nearest_existing_ancestor_vpath(&gd_folder3(), presence_of(&["id3", "id1"], &[])),
            Some(gd_path(&[("root", "Google Drive")]))
        );
    }

    /// **Do not move when it cannot be determined (communication loss, expired authentication).**
    /// If this fell to the "absent" side, the walk would run up the hierarchy just because the
    /// network dropped for a moment.
    #[test]
    fn ancestor_walk_gives_up_when_a_step_is_unknown() {
        // id1 is in neither list = Unknown.
        assert_eq!(
            nearest_existing_ancestor_vpath(&gd_folder3(), presence_of(&["id3"], &[])),
            None
        );
    }

    /// Nothing is returned for a location that has no parent at all (`parent()` is `None`).
    #[test]
    fn ancestor_walk_returns_none_without_a_parent() {
        let orphan = VirtualPath::Shell("no-separator".to_string());
        assert!(orphan.parent().is_none(), "precondition: it has no parent");
        assert_eq!(
            nearest_existing_ancestor_vpath(&orphan, |_| PathPresence::Missing),
            None
        );
    }

    // ---- The archive root = the ceiling of the archive FS (#2174) --------------------

    fn zip_path(archive: VirtualPath, internal: &str) -> VirtualPath {
        VirtualPath::Archive {
            archive_path: Box::new(archive),
            internal_path: PathBuf::from(internal),
        }
    }

    fn physical_zip(internal: &str) -> VirtualPath {
        zip_path(
            VirtualPath::from_physical(PathBuf::from(r"C:\d\a.zip")),
            internal,
        )
    }

    /// The path of the inner archive, opened from `x/in.zip` inside `C:\o.zip`.
    fn nested_zip(internal: &str) -> VirtualPath {
        zip_path(inner_zip_as_outer_item(), internal)
    }

    /// The item `x/in.zip` inside the outer archive `C:\o.zip` (= the outer path that points at the
    /// inner archive as an item).
    fn inner_zip_as_outer_item() -> VirtualPath {
        zip_path(
            VirtualPath::from_physical(PathBuf::from(r"C:\o.zip")),
            "x/in.zip",
        )
    }

    /// If a subfolder inside the archive is gone, go to the archive root. The archive root is made
    /// the destination after **verifying** it, like the other ancestors (unlike a service root,
    /// the archive file itself disappears through file operations). Fails on a mutation that falls
    /// to `None` without verifying the archive root.
    #[test]
    fn ancestor_walk_stops_at_the_archive_root_when_it_is_present() {
        assert_eq!(
            nearest_existing_ancestor_vpath(&physical_zip("sub"), presence_of(&["sub"], &[""])),
            Some(physical_zip(""))
        );
    }

    /// If the archive root is `Missing` too, **`None`**. Above it (where the archive file is
    /// located) is the jurisdiction of a different FS, and a physical folder or a folder inside the
    /// parent archive must not be passed to the archive FS's `presence` — the provider would look
    /// for it as an archive-internal path and return `Missing`, and the search would run up to the
    /// drive root.
    ///
    /// It records the paths passed to `presence` and also checks that **there is not a single path
    /// outside the archive**. A mutation that goes back to following `parent()` as is returns
    /// `Some(C:\)` for a physical archive, and for a nested archive it measures the folder inside
    /// the parent archive `Archive{o.zip, "x"}` with the inner archive FS, so both fail.
    #[test]
    fn ancestor_walk_does_not_leave_the_archive_when_its_root_is_missing() {
        let asked = std::cell::RefCell::new(Vec::new());
        let record_all_missing = |p: &VirtualPath| {
            asked.borrow_mut().push(p.clone());
            PathPresence::Missing
        };

        // Physical archive: verifies sub → the root ("") and does not go out to C:\d.
        assert_eq!(
            nearest_existing_ancestor_vpath(&physical_zip("sub"), record_all_missing),
            None
        );
        assert_eq!(asked.borrow().as_slice(), &[physical_zip("")]);

        // Nested archive: stops at the inner root and does not measure the outer archive's folder
        // `x` with the inner FS.
        asked.borrow_mut().clear();
        assert_eq!(
            nearest_existing_ancestor_vpath(&nested_zip("sub"), record_all_missing),
            None
        );
        assert_eq!(asked.borrow().as_slice(), &[nested_zip("")]);

        // If the displayed location is the archive root itself, `None` without verifying even one
        // level.
        asked.borrow_mut().clear();
        assert_eq!(
            nearest_existing_ancestor_vpath(&physical_zip(""), record_all_missing),
            None
        );
        assert!(
            asked.borrow().is_empty(),
            "the parent of the archive root is a different FS. Do not verify it"
        );
    }

    /// The same through the body (a mutation that bypasses the helper and follows `parent()` is
    /// caught in the body; the type of #2164 SR low). The only internal paths passed to
    /// `try_exists` are `sub` and `""` (the archive root), and the archive file's location `C:\d`
    /// is not asked of the archive FS.
    #[test]
    fn fallback_probe_never_asks_the_archive_fs_about_the_archive_file_location() {
        let (fs, rx, _gate) = probing_fs(&["sub", ""]);
        let fallback =
            DirWatcherController::probe_fallback_vpath(fs.as_ref(), &physical_zip("sub"));
        assert_eq!(fallback, None);
        let asked: Vec<PathBuf> = rx.try_iter().map(|probe| probe.path).collect();
        assert_eq!(asked, vec![PathBuf::from("sub"), PathBuf::new()]);
    }

    /// The check worker is not started for the shell itself and **a search result based on the
    /// shell** (#2164). `ShellFileSystem` does not override `try_exists`, and in a worker that has
    /// not initialized COM, a failure of `SHCreateItemFromParsingName` turns into `Ok(false)` =
    /// "definitely absent". `try_exists` of `search://` delegates to the base, so a mutation that
    /// goes back to rejecting by `is_shell()` alone fails on the line for the search based on the
    /// Recycle Bin. A search based on a local folder, an archive and the cloud are let through
    /// (places where moving to an ancestor is fine if they are gone).
    #[test]
    fn existence_probe_skips_places_rooted_in_the_shell_namespace() {
        use crate::domain::virtual_path::SearchQuery;
        let recycle_bin = VirtualPath::Shell("::{645FF040-5081-101B-9F08-00AA002F954E}".into());
        assert!(
            recycle_bin.is_shell(),
            "precondition: the Recycle Bin is the shell namespace"
        );
        assert!(is_rooted_in_shell_namespace(&recycle_bin));

        let search_over_bin = VirtualPath::Search {
            base: Box::new(recycle_bin),
            query: Box::new(SearchQuery::new("report")),
        };
        assert!(
            is_rooted_in_shell_namespace(&search_over_bin),
            "the existence check of a search based on the Recycle Bin reaches ShellFileSystem"
        );

        let search_over_local = VirtualPath::Search {
            base: Box::new(VirtualPath::from_string("C:\\work")),
            query: Box::new(SearchQuery::new("report")),
        };
        assert!(!is_rooted_in_shell_namespace(&search_over_local));

        let archive = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::from_string("C:\\work\\a.zip")),
            internal_path: PathBuf::from("sub"),
        };
        assert!(!is_rooted_in_shell_namespace(&archive));
        assert!(!is_rooted_in_shell_namespace(&gd_folder3()));
    }

    /// The cloud existence check is **not run on the UI thread** (the same forbidden move as
    /// #1198 / #1206).
    ///
    /// Both the decision and the ancestor search finish on the worker side. **It looks directly at
    /// the thread that executed the query.** Looking only at `in_flight_listing` being empty is not
    /// enough — the result is applied via `post_app_message`, and the test's `HWND` is null, so
    /// even an implementation that runs synchronously shows no difference in state (measured).
    ///
    /// It also checks that **it queries the vanished item itself → the parent, in that order, and
    /// then cuts off** (to keep a "does nothing" implementation, or one that moves the ancestor
    /// search back to the UI thread, from being green).
    #[test]
    fn cloud_existence_probe_walks_ancestors_on_a_worker() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let window = HWND(std::ptr::null_mut());
        let (fs, rx, _gate) = probing_fs(&["id3"]);
        show_gdrive_folder(&mut state, FOLDER3, fs);

        assert!(
            DirWatcherController::begin_existence_probe(&mut state, window, 0),
            "a check is started for a non-local display"
        );
        assert!(
            !in_flight_listing(&state),
            "the fallback listing is not submitted on the spot"
        );

        let ui_thread = std::thread::current().id();
        let own = next_probe(&rx);
        assert_eq!(own.path, PathBuf::from("id3"), "it verifies itself first");
        assert_ne!(
            own.thread, ui_thread,
            "the decision is not run on the UI thread"
        );

        let parent = next_probe(&rx);
        assert_eq!(
            parent.path,
            PathBuf::from("id1"),
            "if it is gone, the ancestor search continues"
        );
        assert_ne!(
            parent.thread, ui_thread,
            "the ancestor search is not moved back to the UI thread either (one round trip to the service per level)"
        );
    }

    /// It is not started for a local display. That is the periodic timer's job
    /// (`check_panes_self_deletion`), and there is no point in checking twice.
    #[test]
    fn cloud_existence_probe_is_not_started_for_local_panes() {
        let mut state = create_test_state();
        let (fs, _rx, gate) = probing_fs(&[]);
        let held = gate.lock().unwrap();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_fs_for_test(fs);
        // The displayed path is the initial value of `create_test_state`, `C:\` (local).

        assert!(!DirWatcherController::begin_existence_probe(
            &mut state,
            HWND(std::ptr::null_mut()),
            0
        ));
        assert!(
            !existence_probe_in_flight(&state, 0),
            "local is left to Win32's light decision (the FS is not queried)"
        );
        drop(held);
    }

    /// A service root or a section heading is not verified. Its content is determined by the
    /// config and device enumeration and does not disappear through file operations, so there is
    /// no point in adding one round trip on every re-listing.
    #[test]
    fn cloud_existence_probe_is_not_started_for_roots() {
        let mut state = create_test_state();
        let (fs, _rx, gate) = probing_fs(&[]);
        let held = gate.lock().unwrap();
        show_gdrive_folder(&mut state, &[("root", "Google Drive")], fs);

        assert!(!DirWatcherController::begin_existence_probe(
            &mut state,
            HWND(std::ptr::null_mut()),
            0
        ));
        assert!(!existence_probe_in_flight(&state, 0));
        drop(held);
    }

    /// The shell namespace (the Recycle Bin etc.) and a search result based on it are not verified
    /// (#2164).
    ///
    /// The existence check of `ShellFileSystem` is `SHCreateItemFromParsingName`, a call that
    /// succeeds only on a thread that has initialized COM, and the check worker has not. Moreover,
    /// it does not override `try_exists`, and the default `Ok(exists())` collapses a failure into
    /// `false`, so letting it through would **read an alive Recycle Bin as "definitely absent"**.
    /// `try_exists` of `search://` delegates to the base, so a search based on the Recycle Bin
    /// (#1586) is also kept out at the entrance for the same reason — a mutation that returns the
    /// guard to `is_shell()` fails at the second place.
    #[test]
    fn cloud_existence_probe_is_not_started_for_shell_namespaces() {
        use crate::domain::virtual_path::SearchQuery;
        // The parsing name of the Recycle Bin.
        let recycle_bin =
            VirtualPath::Shell("::{645FF040-5081-101B-9F08-00AA002F954E}".to_string());
        let search_over_bin = VirtualPath::Search {
            base: Box::new(recycle_bin.clone()),
            query: Box::new(SearchQuery::new("report")),
        };
        for place in [recycle_bin, search_over_bin] {
            let mut state = create_test_state();
            let (fs, _rx, gate) = probing_fs(&[]);
            let held = gate.lock().unwrap();
            {
                let nav = &mut state.ui.pane_manager.panes[0].active_tab_mut().navigator;
                nav.set_current_path_for_test(place.clone());
                nav.set_current_fs_for_test(fs);
            }

            assert!(
                !DirWatcherController::begin_existence_probe(
                    &mut state,
                    HWND(std::ptr::null_mut()),
                    0
                ),
                "{place:?}"
            );
            assert!(!existence_probe_in_flight(&state, 0), "{place:?}");
            drop(held);
        }
    }

    /// When the check result arrives, the cloud pane **actually** moves to the ancestor (the
    /// completion condition of Issue #1310).
    ///
    /// Even if the decision and the ancestor search are correct, nothing happens on a real machine
    /// unless a navigation is submitted on receiving the result (the lesson of #708: a test of the
    /// implementation and a test of the wiring are different things).
    #[test]
    fn cloud_existence_probe_result_moves_the_pane_to_the_ancestor() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let (fs, _rx, _gate) = probing_fs(&["id3"]);
        show_gdrive_folder(&mut state, FOLDER3, fs);

        DirWatcherController::handle_existence_probed(
            &mut state,
            HWND(std::ptr::null_mut()),
            0,
            gd_folder3(),
            Some(gd_folder1()),
        );

        assert!(
            in_flight_listing(&state),
            "if it is definitely gone, the listing of the nearest ancestor is submitted"
        );
    }

    /// If the pane moved to a different cloud hierarchy during the check, the result is discarded.
    /// Identification is done by the canonical URL, so there is no miss from comparing with
    /// `to_path_buf()`, which returns only the trailing ID (#1164).
    #[test]
    fn cloud_existence_probe_result_is_dropped_when_pane_moved_away() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let (fs, _rx, _gate) = probing_fs(&[]);
        show_gdrive_folder(&mut state, FOLDER3, fs);

        // What was checked is `id9` in a different hierarchy. What it is looking at now is
        // `Folder3`.
        let elsewhere = gd_path(&[
            ("root", "Google Drive"),
            ("id9", "Other"),
            ("id3", "Folder3"),
        ]);
        DirWatcherController::handle_existence_probed(
            &mut state,
            HWND(std::ptr::null_mut()),
            0,
            elsewhere,
            Some(gd_folder1()),
        );

        assert!(
            !in_flight_listing(&state),
            "if it moved during the check, the result should be discarded (looking only at the trailing ID would mix them up)"
        );
    }

    /// **A request that could not be triggered because an in-progress check blocked it is not
    /// dropped** (review P2).
    ///
    /// The claim ticket is keyed only by `pane_index`, so if the same pane switches to tab B while
    /// tab A is being checked, the check is not started even when B's `Replace` listing completes.
    /// After that, A's result is discarded because the paths do not match, and a non-local
    /// location has no periodic timer either, so **B can never be verified** — on Google Drive, a
    /// deleted folder would stay in place, empty.
    ///
    /// It checks that the request is picked up again at the moment the claim ticket frees up
    /// (receiving the result), and that what is verified then is the **destination** location.
    #[test]
    fn a_probe_request_refused_while_another_is_in_flight_is_re_armed() {
        use crate::presentation::windows::window_state::pane_test_support::{
            existence_probe_pending, hold_existence_ticket,
        };

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let window = HWND(std::ptr::null_mut());
        // The destination (equivalent to tab B). `id9` is gone = a place that should move to an
        // ancestor once verified.
        let elsewhere = gd_path(&[
            ("root", "Google Drive"),
            ("id1", "Folder1"),
            ("id9", "Gone"),
        ]);
        let (fs, rx, _gate) = probing_fs(&["id9"]);
        show_gdrive_folder(&mut state, FOLDER3, fs);

        // Tab A's check is in progress (no worker is started and only the claim ticket is held =
        // it can be reproduced without a race).
        let ticket = hold_existence_ticket(&state, 0);

        // The pane moves to B's location, and the completion of its `Replace` tries to trigger a
        // check and is rejected.
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(elsewhere.clone());
        assert!(
            !DirWatcherController::begin_existence_probe(&mut state, window, 0),
            "precondition: it cannot be started because an in-progress check blocks it"
        );
        assert!(
            existence_probe_pending(&state, 0),
            "the request that could not be started must be remembered (if dropped here it can never be verified)"
        );

        // A's check finishes (the claim ticket frees up) and its result arrives. It does not match
        // the current location, so it is discarded.
        drop(ticket);
        DirWatcherController::handle_existence_probed(
            &mut state,
            window,
            0,
            gd_folder3(),
            Some(gd_folder1()),
        );

        assert_eq!(
            next_probe(&rx).path,
            PathBuf::from("id9"),
            "the discarded request must be picked up again and the **destination** location verified"
        );
        assert!(
            !existence_probe_pending(&state, 0),
            "the mark that was picked up again is used up (not accumulated)"
        );
    }

    /// The opposite direction: when the result of checking the current location arrives, the
    /// remembered request is **discarded as no longer needed**. If it were kept, one more
    /// pointless round trip would be sent to an already verified location.
    #[test]
    fn a_pending_request_is_dropped_once_the_current_place_was_probed() {
        use crate::presentation::windows::window_state::pane_test_support::{
            existence_probe_pending, hold_existence_ticket,
        };

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let window = HWND(std::ptr::null_mut());
        // Hold the gate. If a pick-up happens, the worker stops while holding the claim ticket, so
        // "it did not happen" can be told by the claim ticket without a race (it cannot be seen
        // from the channel missing).
        let (fs, _rx, gate) = probing_fs(&[]);
        let held = gate.lock().unwrap();
        show_gdrive_folder(&mut state, FOLDER3, fs);

        let ticket = hold_existence_ticket(&state, 0);
        assert!(!DirWatcherController::begin_existence_probe(
            &mut state, window, 0
        ));
        assert!(
            existence_probe_pending(&state, 0),
            "precondition: the mark is set"
        );

        // It has not moved (what was checked is the current `Folder3`). It was alive, so the
        // fallback is None.
        drop(ticket);
        DirWatcherController::handle_existence_probed(&mut state, window, 0, gd_folder3(), None);

        assert!(
            !existence_probe_pending(&state, 0),
            "when the result of checking the current location arrives, the mark is cleared"
        );
        assert!(
            !existence_probe_in_flight(&state, 0),
            "no pick-up check is triggered (only the mark is cleared)"
        );
        drop(held);
    }

    // ---- Following the search result listing (`search://`) (#2250 M3) --------------

    /// Make pane 0's current location a search result listing. Build a `SearchFileSystem` based
    /// on `base_fs`, resolve the `in:` tokens of `omnibar_text` with [`local_search_roots`] and
    /// reflect them in the origins (the same construction as #1400). The return value is the
    /// installed `listing` (`VirtualPath::Search`).
    fn show_search_listing(
        state: &mut WindowState,
        base_fs: std::sync::Arc<crate::tests::mocks::MockFileSystem>,
        base: PathBuf,
        omnibar_text: &str,
    ) -> VirtualPath {
        use crate::domain::virtual_path::SearchQuery;
        use crate::infrastructure::search_filesystem::{SearchFileSystem, local_search_roots};

        let base_vp = VirtualPath::Physical(base);
        let query = SearchQuery::parse_omnibar_text(omnibar_text);
        let roots = local_search_roots(&base_vp, &query)
            .expect("local origins should resolve (precondition)");
        let search_fs: std::sync::Arc<dyn crate::domain::FileSystem> = std::sync::Arc::new(
            SearchFileSystem::new(base_fs, base_vp.clone(), query.clone()).with_roots(roots),
        );
        let listing = VirtualPath::Search {
            base: Box::new(base_vp),
            query: Box::new(query),
        };
        let nav = &mut state.ui.pane_manager.panes[0].active_tab_mut().navigator;
        nav.set_current_path_for_test(listing.clone());
        nav.set_current_fs_for_test(search_fs);
        listing
    }

    /// When a search result listing with 2 origins from `in:` is watched, `watch_subtree` is
    /// requested once per origin (#2250).
    #[test]
    fn search_listing_gets_one_subtree_watch_per_root() {
        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());

        show_search_listing(
            &mut state,
            fs.clone(),
            PathBuf::from(r"C:\base"),
            r"x in:C:\root1 in:C:\root2",
        );

        DirWatcherController::reattach_watcher(&mut state, window, 0);

        let mut requested: Vec<PathBuf> = fs
            .watch_subtree_requests()
            .into_iter()
            .map(|(p, _)| p)
            .collect();
        requested.sort();
        let mut expected = vec![PathBuf::from(r"C:\root1"), PathBuf::from(r"C:\root2")];
        expected.sort();
        assert_eq!(
            requested, expected,
            "a recursive watch should be requested for each of the 2 origins of in:"
        );
        assert!(
            state.ui.search_watchers[0].is_some(),
            "the search watch should be installed in the slot"
        );
    }

    /// Nothing is attached while paused. An origin that matches an exclusion pattern is treated
    /// the same way (#2250).
    #[test]
    fn search_watch_is_not_attached_while_paused_or_for_excluded_root() {
        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());

        show_search_listing(
            &mut state,
            fs.clone(),
            PathBuf::from(r"C:\base"),
            r"x in:C:\root1 in:C:\root2",
        );

        // Nothing is attached while paused.
        state.ui.watch.toggle_paused();
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        assert!(
            state.ui.search_watchers[0].is_none(),
            "the search watch should not be attached while paused"
        );
        assert!(fs.watch_subtree_requests().is_empty());
        state.ui.watch.toggle_paused();

        // Attach only to what remains after excluding the origins that match an exclusion
        // pattern.
        let config = crate::domain::config::AppConfig {
            watch: Some(crate::domain::config::WatchConfig {
                excludes: Some(vec![r"C:\root1".to_string()]),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(state.ui.watch.apply_config(&config));
        DirWatcherController::reattach_watcher(&mut state, window, 0);

        let requested: Vec<PathBuf> = fs
            .watch_subtree_requests()
            .into_iter()
            .map(|(p, _)| p)
            .collect();
        assert!(
            requested.iter().all(|p| p != &PathBuf::from(r"C:\root1")),
            "an excluded origin should not appear in the watch requests: {requested:?}"
        );
        assert!(
            requested.iter().any(|p| p == &PathBuf::from(r"C:\root2")),
            "an origin that is not excluded should be watched: {requested:?}"
        );
    }

    /// Leaving the search result (moving to another location) drops the watch (#2250).
    #[test]
    fn search_watch_is_dropped_when_leaving_the_search() {
        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());

        show_search_listing(
            &mut state,
            fs.clone(),
            PathBuf::from(r"C:\base"),
            r"x in:C:\root1",
        );
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        assert!(
            state.ui.search_watchers[0].is_some(),
            "precondition: the search watch is attached"
        );

        // Go back to an ordinary local folder.
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\")));
        DirWatcherController::reattach_watcher(&mut state, window, 0);

        assert!(
            state.ui.search_watchers[0].is_none(),
            "the search watch should be dropped after leaving the search result"
        );
    }

    /// Install a real `ItemListView` (with a host window) in pane 0 and load `items` as the
    /// initial model. `MockListView` has default no-op `apply_diff` / `paths_under` and the
    /// effect cannot be observed, so this is used in tests that check whether it is actually
    /// reflected in the model. The returned host window must be `DestroyWindow`ed at the end of
    /// the test.
    fn attach_real_list_view(state: &mut WindowState, items: Vec<crate::domain::FileItem>) -> HWND {
        use crate::presentation::itemviews::item_list_view::ItemListView;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("cannot create the verification window");
        let view = ItemListView::new(host, 1, &state.ui.theme_state.theme)
            .expect("cannot create the list view");
        view.set_model(Box::new(
            crate::application::item_model::FileItemModel::with_location(items, true),
        ));
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(view));
        host
    }

    /// Build a [`SearchRematchResult`] that delivers `changes` to pane 0 as the re-matching
    /// result.
    fn search_rematch_result(
        state: &WindowState,
        listing: VirtualPath,
        changes: Vec<crate::domain::live_search::LiveSearchChange>,
    ) -> crate::presentation::windows::window_state::fs_event_stat::SearchRematchResult {
        use crate::presentation::windows::window_state::fs_event_stat::{self, StatKey};
        let tab = state.ui.pane_manager.panes[0].active_tab();
        let visibility = DirWatcherController::search_rematch_visibility(state, 0, &listing);
        crate::presentation::windows::window_state::fs_event_stat::SearchRematchResult {
            pane_index: 0,
            listing,
            view_id: tab.view_id,
            sort_generation: tab.sort_generation,
            changes,
            needs_refresh: false,
            visibility,
            ticket: fs_event_stat::begin_stat(&state.ui.fs_event_stat, StatKey::List(0))
                .expect("can be taken when no stat is in progress"),
        }
    }

    /// A batch in which a listing intervened (`sort_generation` mismatch) is discarded (#2250).
    ///
    /// An `Upsert` is applied to an empty model, so if applied the count rises to 1 — an "always
    /// apply" mutant turns red on this increase.
    #[test]
    fn rematched_batch_is_dropped_when_listing_intervened() {
        use crate::domain::live_search::LiveSearchChange;
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        let listing = show_search_listing(
            &mut state,
            fs.clone(),
            PathBuf::from(r"C:\base"),
            r"x in:C:\root1",
        );
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        let host = attach_real_list_view(&mut state, Vec::new());
        let item =
            crate::presentation::windows::window_state::pane_test_support::mk_item("new.txt");

        let mut result =
            search_rematch_result(&state, listing, vec![LiveSearchChange::Upsert(item)]);
        // Shift the generation as if a listing intervened.
        result.sort_generation = result.sort_generation.wrapping_add(1);

        DirWatcherController::handle_search_events_rematched(&mut state, window, result);

        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap();
        assert_eq!(
            lv.total_item_count(),
            0,
            "a batch with a mismatched generation should not be applied"
        );
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// A batch is discarded if the pane moved to a different location during the stat (#2250).
    #[test]
    fn rematched_batch_is_dropped_when_pane_moved_away() {
        use crate::domain::live_search::LiveSearchChange;
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        let listing = show_search_listing(
            &mut state,
            fs.clone(),
            PathBuf::from(r"C:\base"),
            r"x in:C:\root1",
        );
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        let host = attach_real_list_view(&mut state, Vec::new());
        let item =
            crate::presentation::windows::window_state::pane_test_support::mk_item("new.txt");

        let result = search_rematch_result(&state, listing, vec![LiveSearchChange::Upsert(item)]);

        // It moved to a different location (`C:\`) during the stat.
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\")));

        DirWatcherController::handle_search_events_rematched(&mut state, window, result);

        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap();
        assert_eq!(
            lv.total_item_count(),
            0,
            "a batch that arrived after the move should not be applied"
        );
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// Applying `Remove { subtree: false }` and `Upsert` to a model that has 2 rows with the same
    /// name changes **only the one pointed at by path** (#2250). A test that fails with a name
    /// key.
    ///
    /// To check that it is actually reflected in the list model, a real `ItemListView` (with a
    /// host window) is installed instead of `MockListView` (whose `apply_diff` is a default
    /// no-op).
    #[test]
    fn rematched_changes_upsert_and_remove_by_path() {
        use crate::domain::FileItem;
        use crate::domain::file_system::FileType;
        use crate::domain::live_search::LiveSearchChange;
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        let listing = show_search_listing(
            &mut state,
            fs.clone(),
            PathBuf::from(r"C:\base"),
            r"x in:C:\root1",
        );
        DirWatcherController::reattach_watcher(&mut state, window, 0);

        // Two rows with the same name "a.txt" in different folders.
        let path1 = PathBuf::from(r"C:\root1\dir1\a.txt");
        let path2 = PathBuf::from(r"C:\root1\dir2\a.txt");
        let item1 = FileItem::new(
            "a.txt".to_string(),
            path1.clone(),
            FileType::File,
            1,
            None,
            0,
        );
        let item2 = FileItem::new(
            "a.txt".to_string(),
            path2.clone(),
            FileType::File,
            2,
            None,
            0,
        );
        let host = attach_real_list_view(&mut state, vec![item1, item2]);

        // Remove path1 and update path2.
        let updated2 = FileItem::new(
            "a.txt".to_string(),
            path2.clone(),
            FileType::File,
            999,
            None,
            0,
        );
        let changes = vec![
            LiveSearchChange::Remove {
                path: path1.clone(),
                subtree: false,
            },
            LiveSearchChange::Upsert(updated2),
        ];
        let result = search_rematch_result(&state, listing, changes);

        DirWatcherController::handle_search_events_rematched(&mut state, window, result);

        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap();
        assert_eq!(
            lv.total_item_count(),
            1,
            "the row of path1 should be removed and only the row of path2 should remain"
        );
        let remaining = lv
            .item_at(0)
            .expect("the one remaining row should be readable");
        assert_eq!(remaining.path, path2, "the remaining row should be path2");
        assert_eq!(
            remaining.size, 999,
            "the row of path2 should be updated with the content of the Upsert"
        );

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// The events accumulated in the per-origin watches are dispatched to the search side and
    /// drained by the receiver of `FsChanged` (`apply_fs_events`) (#2250). Without the dispatch,
    /// the ordinary folder watch is `None` in a search pane, so they would not be drained and
    /// would keep accumulating.
    #[test]
    fn fs_changed_on_a_search_pane_drains_the_root_events() {
        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        show_search_listing(&mut state, fs, PathBuf::from(r"C:\base"), r"x in:C:\root1");
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        let events = state.ui.search_watchers[0].as_ref().unwrap().roots[0]
            .events
            .clone();
        events
            .lock()
            .unwrap()
            .push(FsEvent::Removed("a.txt".into()));

        DirWatcherController::apply_fs_events(&mut state, window, 0);

        assert!(
            events.lock().unwrap().is_empty(),
            "the events of a search pane should be drained by the receiver of FsChanged"
        );
    }

    /// A batch in which an origin's watch lost information (Overflow), and a batch too large to
    /// apply as a diff, fall to a full re-listing (#2250).
    #[test]
    fn search_overflow_and_oversized_batches_fall_back_to_a_full_relisting() {
        for events in [
            vec![FsEvent::Overflow],
            (0..=MAX_SEARCH_CHANGES_PER_BATCH)
                .map(|i| FsEvent::Added(format!("f{i}.txt")))
                .collect(),
        ] {
            let (mut state, fs) = watchable_state();
            enable_role_resolve_jobs(&mut state);
            let window = HWND(std::ptr::null_mut());
            show_search_listing(&mut state, fs, PathBuf::from(r"C:\base"), r"x in:C:\root1");
            DirWatcherController::reattach_watcher(&mut state, window, 0);
            let len = events.len();
            state.ui.search_watchers[0].as_ref().unwrap().roots[0]
                .events
                .lock()
                .unwrap()
                .extend(events);

            DirWatcherController::apply_fs_events(&mut state, window, 0);

            assert!(
                in_flight_listing(&state),
                "a batch of {len} items (containing Overflow / over the limit) should fall to a full re-listing"
            );
        }
    }

    /// A name from an origin's recursive watch that points outside the origin re-lists the search
    /// instead of reaching `rematch` (#3284). Before the fix `rematch` joined it to the origin and
    /// added the file it named — outside the origin — to the results (measured with `..\x` and an
    /// absolute path).
    #[test]
    fn search_watch_refuses_escaping_names_with_a_full_relisting() {
        for name in [
            r"D:\outside.txt",
            r"..\outside.txt",
            r"sub\..\..\outside.txt",
            "D:outside.txt",
        ] {
            assert!(
                search_event_relists(FsEvent::Added(name.into())),
                "{name:?} should fall to a full re-listing instead of being re-matched"
            );
        }
    }

    /// The origin watch is recursive, so a name below a subfolder is a contained relative path and
    /// goes on to the re-matching (#3284). If the search drain checked names as a non-recursive
    /// watch does, every change below the origin would re-list the whole search — on a search from
    /// `C:\` that is a full walk for each change.
    #[test]
    fn search_watch_rematches_names_below_a_subfolder() {
        assert!(
            !search_event_relists(FsEvent::Added(r"sub\x.txt".into())),
            r"sub\x.txt should be re-matched, not re-listed"
        );
    }

    /// Feeds `event` to the origin watch of a search pane and reports whether draining it fell to a
    /// full re-listing.
    fn search_event_relists(event: FsEvent) -> bool {
        let (mut state, fs) = watchable_state();
        enable_role_resolve_jobs(&mut state);
        let window = HWND(std::ptr::null_mut());
        show_search_listing(&mut state, fs, PathBuf::from(r"C:\base"), r"x in:C:\root1");
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        state.ui.search_watchers[0].as_ref().unwrap().roots[0]
            .events
            .lock()
            .unwrap()
            .push(event);

        DirWatcherController::apply_fs_events(&mut state, window, 0);

        in_flight_listing(&state)
    }

    /// A result whose re-matching failed (`needs_refresh`) falls to a full re-listing (#2250).
    #[test]
    fn a_rematch_that_needs_refresh_relists_the_search() {
        let (mut state, fs) = watchable_state();
        enable_role_resolve_jobs(&mut state);
        let window = HWND(std::ptr::null_mut());
        let listing =
            show_search_listing(&mut state, fs, PathBuf::from(r"C:\base"), r"x in:C:\root1");
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        let mut result = search_rematch_result(&state, listing, Vec::new());
        result.needs_refresh = true;

        DirWatcherController::handle_search_events_rematched(&mut state, window, result);

        assert!(
            in_flight_listing(&state),
            "needs_refresh should fall to a full re-listing"
        );
        assert!(
            !stat_in_flight(&state),
            "the mark should be cleared once applying finishes"
        );
    }

    /// `Remove { subtree: true }` removes all the rows beneath that folder, and keeps a sibling
    /// without a separator boundary (`dx` relative to `d`) (#2250).
    #[test]
    fn a_subtree_removal_drops_descendants_and_keeps_siblings() {
        use crate::domain::FileItem;
        use crate::domain::file_system::FileType;
        use crate::domain::live_search::LiveSearchChange;
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        let listing =
            show_search_listing(&mut state, fs, PathBuf::from(r"C:\base"), r"x in:C:\root1");
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        let file = |p: &str| {
            let path = PathBuf::from(p);
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            FileItem::new(name, path, FileType::File, 0, None, 0)
        };
        let host = attach_real_list_view(
            &mut state,
            vec![
                file(r"C:\root1\d\x.txt"),
                file(r"C:\root1\d\e\x2.txt"),
                file(r"C:\root1\dx\x3.txt"),
            ],
        );
        let changes = vec![LiveSearchChange::Remove {
            path: PathBuf::from(r"C:\root1\d"),
            subtree: true,
        }];
        let result = search_rematch_result(&state, listing, changes);

        DirWatcherController::handle_search_events_rematched(&mut state, window, result);

        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap();
        assert_eq!(
            lv.total_item_count(),
            1,
            "the 2 rows under d should be removed"
        );
        assert_eq!(
            lv.item_at(0).unwrap().path,
            PathBuf::from(r"C:\root1\dx\x3.txt"),
            "the row of the sibling dx should remain"
        );
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// A row that has become an item the listing does not show (hidden attribute) is neither
    /// inserted nor updated by an `Upsert` but removed from the list (#2250. The same rule as the
    /// listing filter #835).
    #[test]
    fn an_upsert_the_listing_would_hide_removes_the_row() {
        use crate::domain::FileItem;
        use crate::domain::file_system::FileType;
        use crate::domain::live_search::LiveSearchChange;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        let listing =
            show_search_listing(&mut state, fs, PathBuf::from(r"C:\base"), r"x in:C:\root1");
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        let path = PathBuf::from(r"C:\root1\x.txt");
        let host = attach_real_list_view(
            &mut state,
            vec![FileItem::new(
                "x.txt".into(),
                path.clone(),
                FileType::File,
                0,
                None,
                0,
            )],
        );
        let hidden = FileItem::new(
            "x.txt".into(),
            path,
            FileType::File,
            0,
            None,
            FILE_ATTRIBUTE_HIDDEN.0,
        );
        let result = search_rematch_result(&state, listing, vec![LiveSearchChange::Upsert(hidden)]);

        DirWatcherController::handle_search_events_rematched(&mut state, window, result);

        let lv = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .unwrap();
        assert_eq!(
            lv.total_item_count(),
            0,
            "a row that became hidden should be removed from the list"
        );
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// A stopped watch (the watch ends when the origin folder disappears, #572) is re-attached
    /// even for the same search and the same origin (#2250). Without checking liveness, even F5
    /// would never follow again.
    #[test]
    fn a_dead_search_watch_is_attached_again() {
        struct DeadWatch;
        impl crate::domain::watcher::DirectoryWatch for DeadWatch {
            fn wait_until_armed(&self, _timeout: std::time::Duration) -> bool {
                false
            }
            fn is_alive(&self) -> bool {
                false
            }
        }

        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        show_search_listing(
            &mut state,
            fs.clone(),
            PathBuf::from(r"C:\base"),
            r"x in:C:\root1",
        );
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        assert_eq!(fs.watch_subtree_requests().len(), 1);

        // It is not re-attached while alive.
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        assert_eq!(
            fs.watch_subtree_requests().len(),
            1,
            "it should not be re-attached if the watch is alive for the same search and the same origin"
        );

        state.ui.search_watchers[0].as_mut().unwrap().roots[0].watcher = Box::new(DeadWatch);
        DirWatcherController::reattach_watcher(&mut state, window, 0);

        assert_eq!(
            fs.watch_subtree_requests().len(),
            2,
            "a stopped watch should be re-attached"
        );
    }

    /// Leaving the search sends a cancellation to the running re-matching (#2250). The re-matching
    /// holds the claim ticket of the same pane's differential application, so without canceling,
    /// the auto-update of the destination would be stalled until the re-matching ends.
    #[test]
    fn leaving_the_search_cancels_its_rematch() {
        let (mut state, fs) = watchable_state();
        let window = HWND(std::ptr::null_mut());
        show_search_listing(&mut state, fs, PathBuf::from(r"C:\base"), r"x in:C:\root1");
        DirWatcherController::reattach_watcher(&mut state, window, 0);
        let cancel = state.ui.search_watchers[0].as_ref().unwrap().cancel.clone();
        assert!(!cancel.load(std::sync::atomic::Ordering::Relaxed));

        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\")));
        DirWatcherController::reattach_watcher(&mut state, window, 0);

        assert!(
            cancel.load(std::sync::atomic::Ordering::Relaxed),
            "once the search watch is detached, the cancel mark of the re-matching should be set"
        );
    }

    /// Events beneath a folder that is not watched (`[watch] excludes`) are not routed to the
    /// re-matching even if the origin is not excluded (#2250). A rename is kept because it follows
    /// the side that moved outside.
    #[test]
    fn search_events_under_an_excluded_folder_are_ignored() {
        let (mut state, _fs) = watchable_state();
        let config = crate::domain::config::AppConfig {
            watch: Some(crate::domain::config::WatchConfig {
                excludes: Some(vec![r"C:\root1\noisy".to_string()]),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(state.ui.watch.apply_config(&config));
        let root = std::path::Path::new(r"C:\root1");
        let w = &state.ui.watch;

        assert!(!search_event_is_watched(
            w,
            root,
            &FsEvent::Added(r"noisy\a.txt".into())
        ));
        assert!(search_event_is_watched(
            w,
            root,
            &FsEvent::Added(r"quiet\a.txt".into())
        ));
        assert!(search_event_is_watched(
            w,
            root,
            &FsEvent::Renamed {
                old_name: r"noisy\a.txt".into(),
                new_name: r"quiet\a.txt".into(),
            }
        ));
    }

    /// The background re-matching hands the received display rule to the search FS's `rematch`
    /// (#2338).
    ///
    /// Fails when: it re-matches without passing the rule (with `None`), and a change that
    /// happened inside a hidden folder enters the list as an `Upsert`.
    #[test]
    fn rematch_search_roots_hands_the_visibility_to_the_rematch() {
        use crate::application::visibility_filter::VisibilityFilter;
        use crate::domain::live_search::LiveSearchChange;
        use crate::domain::virtual_path::SearchQuery;
        use crate::infrastructure::local_filesystem::LocalFileSystem;
        use crate::infrastructure::search_filesystem::SearchFileSystem;
        use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};

        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().to_path_buf();
        let hid = base.join("hid");
        std::fs::create_dir(&hid).unwrap();
        std::fs::write(hid.join("x.txt"), b"x").unwrap();
        let wide: Vec<u16> = hid
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            SetFileAttributesW(windows::core::PCWSTR(wide.as_ptr()), FILE_ATTRIBUTE_HIDDEN)
                .unwrap();
        }
        let search_fs = SearchFileSystem::new(
            std::sync::Arc::new(LocalFileSystem::new()),
            VirtualPath::Physical(base.clone()),
            SearchQuery::new("x"),
        );
        let events = || vec![(base.clone(), vec![FsEvent::Added(r"hid\x.txt".into())])];
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let upserts = |changes: &[LiveSearchChange]| {
            changes
                .iter()
                .filter(|c| matches!(c, LiveSearchChange::Upsert(_)))
                .count()
        };

        let hiding = VisibilityFilter {
            show_hidden: false,
            hide: None,
        };
        let (changes, needs_refresh) = rematch_search_roots(&search_fs, events(), &hiding, &cancel);
        assert!(!needs_refresh);
        assert_eq!(
            upserts(&changes),
            0,
            "a change inside a hidden folder was let in: {changes:?}"
        );

        let showing = VisibilityFilter {
            show_hidden: true,
            hide: None,
        };
        let (changes, _) = rematch_search_roots(&search_fs, events(), &showing, &cancel);
        assert_eq!(
            upserts(&changes),
            1,
            "it is let in under a rule that shows hidden items: {changes:?}"
        );
    }

    /// The re-matching rule looks at the tab's temporary override (the hidden-file display toggle
    /// of search results) (#2338).
    ///
    /// Fails when: it is resolved with `resolve_visibility`, which does not look at the override,
    /// and even in a search listing that shows hidden items through the toggle, only the
    /// re-matching drops what is beneath hidden folders.
    #[test]
    fn search_rematch_visibility_follows_the_tab_override() {
        let (mut state, fs) = watchable_state();
        let listing = show_search_listing(&mut state, fs, PathBuf::from(r"C:\base"), "x");
        assert!(
            !DirWatcherController::search_rematch_visibility(&state, 0, &listing).show_hidden,
            "precondition: with no override, the default (hidden items are not shown)"
        );

        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .show_hidden_override = Some((listing.to_canonical_url(), true));
        assert!(
            DirWatcherController::search_rematch_visibility(&state, 0, &listing).show_hidden,
            "it is not looking at the tab's temporary override"
        );
    }
}
