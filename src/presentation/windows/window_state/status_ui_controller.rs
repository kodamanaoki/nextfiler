use super::WindowState;
use super::omnibar_controller::OmnibarController;
use super::popup_host::{self, PopupRequest};
use super::{
    disk_space, file_operation_controller::FileOperationController, state::FocusedPane,
    tree_controller::TreeController, view_settings_controller::ViewSettingsController,
};
use crate::domain::config::SidePaneTab;
use crate::domain::file_system::FileType;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::specs::BreadcrumbBarOperation;
use crate::presentation::components::toolbar::CommandContext;
use crate::presentation::itemviews::item_list_view::ViewMode;
use crate::presentation::utils::{
    SelectionSummary, format_disk_free_total, format_size, local_disk_query_path,
    spawn_disk_free_total,
};
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use windows::Win32::Foundation::HWND;

/// The separator between the segments of status bar Part 0 (#680). Because they are composed
/// flat into a single part rather than into a native multi-part with sunken frames (the #670
/// Fluent policy), they are separated by visual spacing.
const STATUS_SEGMENT_SEP: &str = "    ";

/// The information segments laid out in status bar Part 0 (#680).
///
/// The conversion to display text is done by [`render_segment`] with `fl!`; here only "which
/// segments to show" is decided, purely. `fl!` returns the message-id as it is when the loader is
/// not initialized, so the logic that picks the segments is tested on this type (it cannot be
/// verified on the composed string).
#[derive(Debug, Clone, PartialEq, Eq)]
enum StatusSegment {
    Items {
        visible: usize,
    },
    ItemsFiltered {
        visible: usize,
        total: usize,
    },
    Selection {
        count: usize,
        size: u64,
    },
    SelectionSimple {
        count: usize,
    },
    /// The progress and result of the folder size calculation (#39). If `computing` is true, the
    /// scan is in progress. `partial` is the caveat that there were branches that could not be read
    /// or links that were not followed. `mask` is the check term if it was measured with the mask
    /// of the held filter (#1347, #2229).
    FolderSize {
        size: u64,
        computing: bool,
        partial: bool,
        mask: Option<String>,
        /// Only for a calculation that also obtained the disk allocation (#1481):
        /// `Some((total allocated, number of hard links after deduplication))`.
        allocated: Option<(u64, usize)>,
    },
    Disk {
        free: u64,
        total: u64,
    },
    /// Auto-update is paused (#1375). Shown only while paused.
    AutoUpdatePaused,
    /// Continuous path sync (#1432) is on. Shown only while on.
    NavSync,
    /// The tree selection is locked (#1898). Shown only while locked.
    TreeLocked,
    /// The check term of the instant filter is being held (#1347). Shown only while held,
    /// right after the item count.
    HeldFilter {
        query: String,
        /// Whether the setting that also applies the held filter to operations is on (#2229). If
        /// on, it is displayed with a different wording (`status-held-filter-scoped`) to show that
        /// the targets of copy / move are narrowed.
        scoped: bool,
    },
}

/// Decides the sequence of segments to show in Part 0 (#680, pure). The item count always comes
/// first, the selection is added for 1 or more items, the folder size only when it was
/// calculated, and the disk only when it could be obtained.
///
/// The arguments are just the material of each segment lined up in a pure function, and building
/// a struct to bundle them would only add one call site and more test setup, so
/// `too_many_arguments` is allowed.
#[allow(clippy::too_many_arguments)]
fn build_status_segments(
    visible: usize,
    filtered: bool,
    total: usize,
    sel: SelectionSummary,
    folder_size: Option<FolderSizeSegment>,
    disk: Option<(u64, u64)>,
    auto_update_paused: bool,
    held: Option<(&str, bool)>,
) -> Vec<StatusSegment> {
    let mut segments = vec![if filtered {
        StatusSegment::ItemsFiltered { visible, total }
    } else {
        StatusSegment::Items { visible }
    }];
    // The held filter (#1347) is placed right after the item count. Shown only while held.
    if let Some((query, scoped)) = held {
        segments.push(StatusSegment::HeldFilter {
            query: query.to_string(),
            scoped,
        });
    }
    if sel.count > 0 {
        segments.push(if sel.has_file {
            StatusSegment::Selection {
                count: sel.count,
                size: sel.size,
            }
        } else {
            StatusSegment::SelectionSimple { count: sel.count }
        });
    }
    // The folder size (#39) is placed next to the selection segment. The selection's "total size"
    // counts only the files, whereas this is a value that counts everything beneath, so the
    // difference is easier to see when they are side by side.
    if let Some((size, computing, partial, mask, allocated)) = folder_size {
        segments.push(StatusSegment::FolderSize {
            size,
            computing,
            partial,
            mask,
            allocated,
        });
    }
    if let Some((free, total)) = disk {
        segments.push(StatusSegment::Disk { free, total });
    }
    // The pause of auto-update (#1375) is placed at the end. Unlike the item count, selection and
    // free space, it is not "about the current location" but the state of the whole window, so it
    // does not break up the row of location-related segments. It is shown only while paused —
    // if a permanent "running" were shown, it would keep spending width on displaying that
    // nothing is happening by default.
    if auto_update_paused {
        segments.push(StatusSegment::AutoUpdatePaused);
    }
    segments
}

/// Adds [`StatusSegment::NavSync`] at the end only while continuous path sync (#1432) is on.
/// Like the pause of auto-update, it is the state of the whole window, so it does not break up
/// the row of location-related segments.
fn push_nav_sync_segment(segments: &mut Vec<StatusSegment>, nav_sync_on: bool) {
    if nav_sync_on {
        segments.push(StatusSegment::NavSync);
    }
}

/// Adds [`StatusSegment::TreeLocked`] at the end only while the tree selection is locked (#1898).
/// Like continuous path sync, it is the state of the whole window, so it does not break up the
/// row of location-related segments.
fn push_tree_lock_segment(segments: &mut Vec<StatusSegment>, on: bool) {
    if on {
        segments.push(StatusSegment::TreeLocked);
    }
}

/// The material of [`StatusSegment::FolderSize`] (size, whether computing, whether caveated,
/// mask, allocation).
type FolderSizeSegment = (u64, bool, bool, Option<String>, Option<(u64, usize)>);

/// Decides the value to show in the folder size (#39) segment. `None` if it is not to be shown.
///
/// **It is shown only while looking at the pane and tab it was started from.** The other
/// segments of Part 0 (item count, selection, free space) are all about the **active tab of the
/// active pane**, so mixing in the total of another location would put the left pane's folder
/// size next to the right pane's item count. For the same reason it is erased on a move (not
/// letting the value of another location look like the value of the current location), it is not
/// shown on a pane switch or a tab switch either.
///
/// It is **hidden** rather than discarded because it becomes about the same location again when
/// returning. The per-target values remain in that tab's size column, and it would not add up if
/// only the total vanished. A tab switch merely changes `active_tab_index` and does
/// `refresh_pane` (`NavKind::Replace`), so it is not subject to the navigation side's discard
/// (`moves_elsewhere`).
fn folder_size_segment(state: &WindowState) -> Option<FolderSizeSegment> {
    let f = state.ui.folder_size.as_ref()?;
    if f.pane_index != state.ui.pane_manager.active_pane_index() {
        return None;
    }
    let pane = state.ui.pane_manager.panes.get(f.pane_index)?;
    if pane.active_tab().view_id != f.view_id {
        return None;
    }
    // In a calculation that obtained the allocation, entries whose allocation could not be taken
    // and were substituted with the logical size are also a reason for the caveat (#1481). A
    // normal calculation uses only `is_partial`, as before.
    let partial = if f.on_disk {
        f.totals.is_partial() || f.totals.alloc_unknown > 0
    } else {
        f.totals.is_partial()
    };
    let allocated = f
        .on_disk
        .then_some((f.totals.allocated, f.totals.deduped_links));
    Some((
        f.totals.bytes,
        f.running,
        partial,
        f.mask.clone(),
        allocated,
    ))
}

/// Converts one segment into a localized string (#680).
fn render_segment(segment: &StatusSegment) -> String {
    match *segment {
        StatusSegment::Items { visible } => crate::fl!("status-items", count = visible),
        StatusSegment::ItemsFiltered { visible, total } => {
            crate::fl!("status-items-filtered", visible = visible, total = total)
        }
        StatusSegment::Selection { count, size } => {
            crate::fl!("status-selection", count = count, size = format_size(size))
        }
        StatusSegment::SelectionSimple { count } => {
            crate::fl!("status-selection-simple", count = count)
        }
        // While scanning, "computing" is shown and the total so far is shown too (the only cue
        // that it is progressing in a large folder). An incomplete result always carries a note to
        // that effect — showing a small number without the caveat would look like a value that
        // counted even the branches that could not be read.
        StatusSegment::FolderSize {
            size,
            computing,
            partial,
            ref mask,
            allocated,
        } => {
            let size = match allocated {
                None => format_size(size),
                // The allocation (#1481) is attached by wrapping it into the logical size string,
                // and the selection below (mask, computing, caveat) is used as it is. This does
                // not increase the combinations of keys.
                Some((allocated, 0)) => crate::fl!(
                    "folder-size-with-allocated",
                    size = format_size(size),
                    allocated = format_size(allocated)
                ),
                Some((allocated, links)) => crate::fl!(
                    "folder-size-with-allocated-dedup",
                    size = format_size(size),
                    allocated = format_size(allocated),
                    links = links
                ),
            };
            match (mask, computing, partial) {
                // The masked case has dedicated wording that takes priority over the caveat
                // (#2229). "Partly unreadable" is attached to the masked wording — when both
                // hold, the fact of the mask must not be dropped (the part that could not be read
                // is also a matter after passing through the mask's narrowing).
                (Some(mask), true, _) => crate::fl!(
                    "status-folder-size-masked-computing",
                    size = size,
                    mask = crate::domain::suspicious_name::display_safe(mask).into_owned()
                ),
                (Some(mask), false, true) => crate::fl!(
                    "status-folder-size-masked-partial",
                    size = size,
                    mask = crate::domain::suspicious_name::display_safe(mask).into_owned()
                ),
                (Some(mask), false, false) => crate::fl!(
                    "status-folder-size-masked",
                    size = size,
                    mask = crate::domain::suspicious_name::display_safe(mask).into_owned()
                ),
                (None, true, _) => crate::fl!("status-folder-size-computing", size = size),
                (None, false, true) => crate::fl!("status-folder-size-partial", size = size),
                (None, false, false) => crate::fl!("status-folder-size", size = size),
            }
        }
        // The wording is made from the single source shared with the drive bar (#881).
        StatusSegment::Disk { free, total } => format_disk_free_total(free, total),
        StatusSegment::AutoUpdatePaused => crate::fl!("status-auto-update-paused"),
        StatusSegment::NavSync => crate::fl!("status-nav-sync"),
        StatusSegment::TreeLocked => crate::fl!("status-tree-locked"),
        StatusSegment::HeldFilter { ref query, scoped } => {
            if scoped {
                crate::fl!("status-held-filter-scoped", query = query.clone())
            } else {
                crate::fl!("status-held-filter", query = query.clone())
            }
        }
    }
}

/// Composes the sequence of segments into a single string with separators (#680).
fn compose_status_text(segments: &[StatusSegment]) -> String {
    segments
        .iter()
        .map(render_segment)
        .collect::<Vec<_>>()
        .join(STATUS_SEGMENT_SEP)
}

pub struct StatusUiController;

// A port for tests to observe writes to Part 0 (#2315). The status bar is the concrete type
// `StatusBar` and cannot be swapped out, so the last string that `update_status_info` built and
// tried to write is left here. A test that looks only at the composition (`status_part0_text`)
// cannot detect "whether the rewrite was called".
#[cfg(test)]
thread_local! {
    static LAST_PART0_WRITE: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// Takes out [`LAST_PART0_WRITE`] and empties it.
#[cfg(test)]
pub(crate) fn take_last_part0_write() -> Option<String> {
    LAST_PART0_WRITE.with(|w| w.borrow_mut().take())
}

impl StatusUiController {
    pub fn update_ui_state(state: &mut WindowState) {
        // The general UI update route. The automatic refresh that runs on completion of a
        // background file operation and the like also goes through here, so it does not overwrite
        // the address bar while it is being edited (force=false) (#531).
        StatusUiController::refresh_address_drive_bar(state, false);
        StatusUiController::update_status_bar(state);
    }

    /// Synchronizes the address bar string and the drive bar selection to the active pane's
    /// current path. It is also called from [`AddressBarPanel`] as a URL-following element.
    ///
    /// When `force` is `false`, the update is skipped if the user is typing a different path into
    /// the address bar (the edit part of the combo box has focus). This is to prevent the
    /// automatic refresh that runs on completion of a background file operation and the like from
    /// overwriting the input, and the general route [`Self::update_ui_state`] calls it with
    /// `false` (#531). From [`AddressBarPanel`], which fires only when the URL actually changes
    /// (completion of Push/Back/Forward navigation), it is called with `true`, and it reliably
    /// synchronizes the display name and the drive bar even while the input has focus.
    ///
    /// [`AddressBarPanel`]: crate::presentation::panels::AddressBarPanel
    pub fn refresh_address_drive_bar(state: &mut WindowState, force: bool) {
        let pane_index = state.ui.pane_manager.active_pane_index();
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        // During filter / command / search mode (Omnibar #644 / #42 / #649) the COMBOBOX holds the
        // check-term input. Writing the current path would overwrite the check term (the same
        // type as #531), so it is suppressed regardless of force. Command also can have its query
        // overwritten through a force=true sync route (the first streaming batch and the like).
        // The judgment is moved to the single definition on the OmnibarMode side (#676).
        if !state.ui.ui_components.omnibar_mode.allows_path_refresh() {
            return;
        }

        // The breadcrumb's segment sequence and the COMBOBOX text are decided in the same single
        // place (#2415). When they were built separately, only the COMBOBOX became the display
        // name at a Shell location, and the visible breadcrumb stayed as the parsing name, which
        // disagreed. Re-applying the tag name (#1318), the Shell display name and the known folder
        // name (#2429. The same table as the tab name, and no I/O) is also done in here.
        let shell_fs = &state.services.shell_fs;
        let crate::presentation::breadcrumb::AddressBarView {
            segments,
            text: display_name,
        } = crate::presentation::breadcrumb::address_bar_view(
            pane.get_current_path(),
            state.ui.tags.store().map(|s| s.as_ref()),
            |parsing_name| shell_fs.get_display_name(std::path::Path::new(parsing_name)),
            crate::infrastructure::known_folder_names::localized_name,
        );
        // The breadcrumb has no input, so it is outside the skip caused by editing focus (the
        // force judgment below) and always follows the current path (#676).
        if let Some(bc) = state.ui.ui_components.breadcrumb_bar.as_mut() {
            bc.set_segments(segments);
        }
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };

        // Update Address Bar
        if let Some(ab) = &state.ui.ui_components.address_bar {
            if !force {
                let ab_hwnd = ab.get_handle();
                let is_editing = unsafe {
                    use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
                    use windows::Win32::UI::WindowsAndMessaging::IsChild;
                    let focus = GetFocus();
                    ab_hwnd == focus || IsChild(ab_hwnd, focus).as_bool()
                };
                if is_editing {
                    return;
                }
            }

            let path = pane.get_current_path();

            ab.set_path(&display_name);
            // Note the written text and the location as a pair (#2420). A display name does not
            // turn back through from_string, so an Enter that does not change the text returns to
            // the location by this note.
            let origin = (display_name.clone(), path.clone());

            // Synch drive bar
            // Pass the native path (C:\...), not the canonical URL.
            // select_drive_from_path determines the drive from the Prefix::Disk of
            // Path::components(), so it cannot detect the drive from file:///C:/.
            if let Some(tb) = &state.ui.ui_components.toolbar
                && let Some(db) = tb.get_drive_bar()
            {
                db.select_drive_from_path(&path.address_bar_path());
            }
            state.ui.ui_components.address_text_origin = Some(origin);
        }
    }

    /// Rebuilds the items of the drive bar (combo) from the current `list_drives()` and selects the
    /// current path's drive again. Like `build_tree_roots`, the drive bar is also populated
    /// statically at startup, so it is rebuilt here when `WM_DEVICECHANGE` is received on a device
    /// hot-plug (#661). The selection after the items are replaced is left to
    /// `select_drive_from_path` (the same route as `refresh_address_drive_bar`).
    pub fn refresh_drive_bar_items(state: &mut WindowState) {
        let Ok(drives) = state.services.file_system.list_drives() else {
            return;
        };
        let path = state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()]
            .active_tab()
            .navigator
            .get_current_path()
            .address_bar_path();
        if let Some(tb) = &state.ui.ui_components.toolbar
            && let Some(db) = tb.get_drive_bar()
        {
            db.clear_drives();
            for d in &drives {
                db.add_drive(d);
            }
            // Select the current path's drive again.
            db.select_drive_from_path(&path);
            // When the current path is not under a disk (home / section / cloud, etc.), or when
            // the drive that was selected has been removed, the selection dropped by
            // CB_RESETCONTENT remains as an empty display. As the default, return to C: (or the
            // first if there is none) (#661).
            if db.get_selected_drive().is_none() {
                db.select_drive_from_path("C:\\");
                if db.get_selected_drive().is_none() && !drives.is_empty() {
                    db.set_cur_sel(0);
                }
            }
        }
    }

    pub fn update_status_bar(state: &mut WindowState) {
        // The disk free space query is started only here (#680). Not every time the selection
        // moves, but limited to the junctures that go through this route, such as navigation and
        // completion of file operations. The query itself runs on a background thread (#1192), and
        // `update_status_info` merely reads the value at that moment.
        StatusUiController::refresh_disk_space(state);

        // Part 0: item count / selection / disk free space (or processing).
        StatusUiController::update_status_info(state);

        // Part 1: cloud service connection icons (owner-draw)
        if let Some(icons) = &mut state.ui.ui_components.cloud_status_icons {
            icons.update_state(&state.services);
        }

        // Whether the command bar's buttons are enabled (#677). The redraw points after the state
        // has moved, such as completion of navigation and file operations, effectively converge
        // here, so the enabled state also follows here. Only a change of selection and a focus
        // move to the tree do not go through this route, so the side that receives
        // `ILVN_COMMAND_TARGET_CHANGED` from the list and `ILVN_GOT_FOCUS` from the tree also calls
        // `update_command_states` directly.
        StatusUiController::update_command_states(state);
    }

    /// Re-acquires the disk free space of the active pane's current path **on a background
    /// thread** (#680 / #1192). If it is not under a local drive, the display is discarded along
    /// with it (no capacity is shown for UNC / cloud / pseudo file systems).
    ///
    /// **The UI thread never waits here.** `GetDiskFreeSpaceExW` took 5.8 seconds as measured on
    /// a cold mapped network drive, and calling it synchronously freezes the app for that time
    /// (#1192). The result comes back as [`AppMessage::DiskSpaceProbed`], and
    /// [`Self::handle_disk_space_probed`] puts it on the display.
    fn refresh_disk_space(state: &mut WindowState) {
        let query = StatusUiController::disk_query_path(state);
        let hwnd_raw = state.ui.main_window.map(|h| h.0 as isize).unwrap_or(0);
        disk_space::refresh_with(&mut state.ui.disk_space, query, move |ticket| {
            let path = ticket.query().to_path_buf();
            let notify_path = path.clone();
            spawn_disk_free_total(path, move |value| {
                // Lower the mark first. Notify only after making it possible for the UI, having
                // received the result, to start the next query.
                drop(ticket);
                if hwnd_raw != 0 {
                    post_app_message(
                        HWND(hwnd_raw as *mut _),
                        AppMessage::DiskSpaceProbed {
                            query: notify_path,
                            value,
                        },
                    );
                }
            });
        });
    }

    /// The target of the disk capacity query for the active pane's current path (#1192).
    /// It is also used to check whether a result may be adopted, so the fetch and the check draw
    /// from the same single place.
    fn disk_query_path(state: &WindowState) -> Option<std::path::PathBuf> {
        state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .and_then(|pane| local_disk_query_path(pane.get_current_path()))
    }

    /// Receives the result of the background query (#1192).
    ///
    /// **[`Self::refresh_disk_space`] must not be called from here.** Calling it would start a new
    /// query that comes back here again, and the queries would never stop. Re-composing Part 0 is
    /// enough to update the display.
    ///
    /// It may redraw even if it arrives during an incremental search. During a search, Part 0
    /// composes the search display ([`Self::status_part0_text`], #2315), so the display of the
    /// query being typed does not vanish.
    pub fn handle_disk_space_probed(
        state: &mut WindowState,
        query: std::path::PathBuf,
        value: Option<(u64, u64)>,
    ) {
        let current = StatusUiController::disk_query_path(state);
        if disk_space::apply(&mut state.ui.disk_space, &query, value, current.as_deref()) {
            StatusUiController::update_status_info(state);
        }
    }

    /// Updates only status bar Part 0 (item count / selection / disk free space) (#680).
    ///
    /// **Build it only from processing that does not depend on the total number of items.** This
    /// function is called from a selection change (`ILVN_COMMAND_TARGET_CHANGED`), and that
    /// notification is sent synchronously on every focus move such as an arrow-key move. Scanning
    /// the whole list or cloning `FileItem`s in a 100,000-item folder would freeze on every key
    /// operation. Therefore:
    /// - The item count looks only at the first item for the presence of `..` and subtracts it
    ///   from the total (O(1)).
    /// - The selection aggregation is left to the view side's [`selection_summary`], which runs
    ///   only over the number of selected items without cloning.
    /// - The disk capacity is not queried; it merely reads the value that
    ///   [`Self::refresh_disk_space`] updated.
    ///
    /// The update of the cloud icons (Part 1) also includes a query of the authentication state
    /// (which may involve I/O), so it is not placed here and stays on the side of the full update
    /// [`Self::update_status_bar`].
    ///
    /// The search display during an incremental search, the display of waiting for the second
    /// stroke of a two-stroke sequence (#1351), and the processing count during processing (a
    /// background job) are shown in preference to the item count
    /// ([`Self::status_part0_text`]). **Only this function writes Part 0** (#2315) — the search
    /// side does not write it directly either, and calls this.
    ///
    /// [`selection_summary`]: crate::presentation::components::specs::ItemListViewOperation::selection_summary
    pub fn update_status_info(state: &WindowState) {
        let Some(text) = StatusUiController::status_part0_text(state) else {
            return;
        };
        #[cfg(test)]
        LAST_PART0_WRITE.with(|w| *w.borrow_mut() = Some(text.clone()));
        if let Some(sb) = &state.ui.ui_components.status_bar {
            sb.set_text(&text);
        }
    }

    /// Builds the string to show in Part 0 **in the current locale** (#680 / #1667). If there is no
    /// display destination nothing is written, but the building itself is completed here — the
    /// write and the composition are separated, so even a test that cannot hold a real Win32
    /// status bar can go through the composition route.
    ///
    /// A `None` return means only "there is nothing to show" (the active pane cannot be obtained).
    ///
    /// **Do not skip the composition depending on whether there is a write destination.** If it
    /// were skipped, tests would always pass straight through, and it could no longer be verified
    /// from outside whether the composition is called (the gatekeeper of #1667 would stop
    /// working). At run time the status bar is absent only when its creation failed, and the
    /// composition's scan volume is the number of selected items.
    fn status_part0_text(state: &WindowState) -> Option<String> {
        let pane = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())?;

        // During an incremental search the search display has top priority (#2315). Part 0 is also
        // rewritten from routes unrelated to keystrokes, such as selection change notifications,
        // asynchronous completions and language changes, so whether a search is in progress is
        // not left to each writer to hold back; it is checked just once, here. What a user who is
        // typing wants to see is the query, and the processing count returns when the search ends
        // (3 seconds of the reset timer after the last search operation).
        if state.ui.search_state.is_searching {
            return Some(super::SearchController::search_status_text(state));
        }

        // Waiting for the second stroke of a two-stroke sequence (#1351). It has no timeout, so the
        // fact that it is waiting keeps being shown here. It cannot hold at the same time as a
        // search (letters during a search go into the check term, and non-letters are received as
        // a prefix after the search ends), so the order with the branch above does not affect the
        // result.
        if let Some(pending) = state.ui.pending_prefix.get() {
            return Some(crate::fl!(
                "status-key-prefix-pending",
                keys = crate::presentation::keyboard::binding::parse::display_sequence(
                    pending.chord,
                    None
                )
            ));
        }

        if state.ui.processing_tasks_count > 0 {
            return Some(crate::fl!(
                "status-processing",
                count = state.ui.processing_tasks_count
            ));
        }
        // The pause of auto-update (#1375) is the state of the whole window, so it is shown
        // regardless of pane or tab.
        let auto_update_paused = state.ui.watch.is_paused();

        let mut visible = 0usize;
        let mut filtered = false;
        let mut total = 0usize;
        let mut sel = SelectionSummary::default();
        if let Some(lv) = &pane.active_tab().list_view {
            // Single-sourced (#625): the item count is drawn from the model (excluding `..`). If
            // `..` exists it is always first, so subtracting just the first from the total makes a
            // full scan unnecessary (O(1)).
            let n = lv.get_item_count().max(0) as usize;
            let has_parent = lv
                .item_at(0)
                .map(|it| it.file_type == FileType::ParentDir)
                .unwrap_or(false);
            visible = n.saturating_sub(has_parent as usize);
            // When the instant filter is active, "N / M items" is shown (#642). N = visible, M =
            // all items (excluding `..`).
            filtered = lv.filter_active();
            total = lv.total_item_count();
            sel = lv.selection_summary();
        }

        let folder_size = folder_size_segment(state);
        // The held filter (#1347) is per tab. If the active tab holds one, it is shown right after
        // the item count. "(applies to operations)" (#2229) is shown according to **whether there
        // is a mask that actually reaches the operation** — judging by the setting value alone
        // would show the mark even for a held term whose condition does not remain, such as only
        // `content:` (which `held_scope_mask` drops to `None`), and make the scope of an
        // operation that runs without a mask be misunderstood. The judgment shares the same
        // `held_scope_mask` as transfer and folder size. It is read only while a filter is held
        // (paying for the settings load).
        let held = OmnibarController::active_held_filter(state)
            .map(|query| (query, OmnibarController::held_scope_mask(state).is_some()));

        let mut segments = build_status_segments(
            visible,
            filtered,
            total,
            sel,
            folder_size,
            state.ui.disk_space.value,
            auto_update_paused,
            held,
        );
        push_nav_sync_segment(&mut segments, state.ui.nav_sync.is_some());
        push_tree_lock_segment(
            &mut segments,
            TreeController::is_locked(state) && state.ui.layout_state.show_tree_view,
        );
        Some(compose_status_text(&segments))
    }

    /// Updates whether the command bar's buttons are enabled from the active pane's state (#677).
    pub fn update_command_states(state: &mut WindowState) {
        let context = StatusUiController::command_context(state);
        if let Some(tb) = &mut state.ui.ui_components.toolbar {
            tb.set_command_context(context);
        }
    }

    /// Collects the material for judging whether commands can be executed.
    ///
    /// "Whether there is an operation target" is counted by the **same rule** as
    /// `FileOperationController::get_selected_items`. That one targets the tree's nodes when focus
    /// is on the tree, so looking only at the list here would leave the buttons in a state where
    /// "they cannot be pressed, yet it can be executed from the menu". The path and name are not
    /// needed, so only the presence is judged. `..` under the cursor is not a target, as in
    /// `Pane::get_selected_file_items`; that state is reported separately as `parent_dir_focused`
    /// for Execute, which moves up from it (#3049, the documentation of [`CommandContext`]).
    ///
    /// The current state of the toggle items (#1266) is **not filled in** (it stays `false`). This
    /// function is called every time the selected row moves (`update_command_states`), so putting
    /// a resolution that involves reading the config here would run file I/O on the UI thread at
    /// every arrow-key stroke. A menu that needs check marks uses
    /// [`menu_command_context`](Self::menu_command_context).
    pub(crate) fn command_context(state: &WindowState) -> CommandContext {
        let Some(pane) = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
        else {
            return CommandContext::default();
        };
        let list_view = pane.active_tab().list_view.as_ref();

        // The cursor sits on `..` with nothing checked (#3049). `..` is never checked (the view
        // refuses to mark it), so any mark is a real target. `item_at` clones one
        // row, which is cheap enough for this hot path (#1266).
        let parent_dir_focused = state.ui.layout_state.last_focused_pane == FocusedPane::ListView
            && list_view.is_some_and(|lv| {
                !lv.has_any_checked()
                    && lv
                        .get_focused_item_index()
                        .and_then(|i| usize::try_from(i).ok())
                        .and_then(|i| lv.item_at(i))
                        .is_some_and(|item| item.file_type == crate::domain::FileType::ParentDir)
            });
        let has_target = match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => {
                TreeController::get_tree_selected_path_with_name(state).is_some()
            }
            // If the check set is empty, the focused row is the target, except `..`
            // (`Pane::get_selected_file_items`, #1274 / #3049).
            FocusedPane::ListView => {
                !parent_dir_focused
                    && list_view.is_some_and(|lv| {
                        lv.has_any_checked() || lv.get_focused_item_index().is_some()
                    })
            }
        };
        let writable = pane.get_current_fs().as_writable().is_some();

        CommandContext {
            has_target,
            parent_dir_focused,
            has_items: list_view.is_some_and(|lv| lv.get_item_count() > 0),
            // The material for commands that only make sense with a list selection (#1412).
            list_focused: state.ui.layout_state.last_focused_pane == FocusedPane::ListView,
            // The material for commands that only make sense when the destination is fixed to
            // one (paste into the selected folder, #1501). The location of focus is not looked at
            // (it is the predicate side that judges it together with `list_focused`).
            single_folder_target: pane.single_selected_folder().is_some(),
            // A new folder is created in the active pane's current location, so it is decided by
            // whether that FS is writable (it cannot be created in a read-only FS such as an
            // archive).
            writable,
            // Whether commands that rewrite the target itself (delete / rename …) are possible
            // (#1328). The target's FS is decided by **which side has focus**, so `writable` is
            // passed only when it can be said for certain that it matches the current location.
            //
            // - Content pane: the target is an item of the list currently displayed, so its FS is
            //   the current FS.
            // - Tree: the target is a tree node, which can point to a different place from the
            //   active pane (deleting a cloud node while a local folder stays open, and so on).
            //   The node's FS can only be obtained through `Navigator::resolve_fs`, which needs
            //   `&mut` and, for an archive, goes as far as opening the real entity — this is a
            //   hot path that is passed through every time the selection moves (#1266), so it
            //   cannot be put in. It is passed through as true, and the judgment with the FS that
            //   is actually written is left to the execution side's last line of defense
            //   (`FileOperationController::writable_or_warn`).
            target_writable: match state.ui.layout_state.last_focused_pane {
                FocusedPane::ListView => writable,
                FocusedPane::TreeView => true,
            },
            // Cross-FS aggregated listings (#1644) and Shell lists (#2408). The items' FS is not
            // the current one (the read-only section pseudo file system / `ShellFileSystem`), so
            // they can be moved and deleted even if `target_writable` is false. This is the
            // material for handling it like the tree, "when a match is not settled, pass through as
            // true", and the judgment looks only at the form of the path. The predicate is the same
            // single place as the transfer's source resolution.
            rows_resolve_own_fs: FileOperationController::rows_resolve_own_fs(
                pane.get_current_path(),
            ),
            // Of those, only the Shell list (#2414). The material for opening rename and lift. The
            // predicate is the same as the execution side's branch.
            shell_listing: FileOperationController::is_shell_listing(pane.get_current_path()),
            // The root of a synced folder (#2449). It calls the same predicate as the gatekeeper,
            // so the rule is not held in two places. It looks only at the structure and the form
            // of the path, so it does not look up the FS (hot path, #1266).
            synced_root_target: FileOperationController::synced_root_selection(state),
            // A pseudo node of the tree that cannot be renamed (#2461). It calls the same
            // predicate as the rejection at rename's merge point. It looks only at the structure
            // and the form of the path, so it does not look up the FS (hot path, #1266).
            unrenamable_tree_target: FileOperationController::unrenamable_tree_selection(state),
            has_parent: pane.get_current_path().parent().is_some(),
            // Whether pasting (#873) is possible. It is a lightweight format query that does not
            // open the clipboard, so it may be re-fetched every time the menu is opened and on
            // every `WM_CLIPBOARDUPDATE`.
            clipboard_has_files: crate::presentation::itemviews::clipboard::clipboard_has_files(),
            // The material for smart paste (#1367). Likewise a format query that does not open.
            clipboard_has_content:
                crate::presentation::itemviews::clipboard::clipboard_has_pastable_content(),
            // The clipboard history (#1433) has one or more generations.
            clipboard_history_nonempty: !state.ui.clipboard.history().is_empty(),
            // A synthetic view that has no real entity (search #482 / tag aggregation #1318) has no
            // destination. For search, whether writing is possible comes from the base FS and
            // `writable == true`, so without this it would pass straight through. It looks at the
            // same predicate as the rejection condition of `handle_clipboard_paste`.
            has_real_dest: !pane.get_current_path().is_synthetic_view(),
            // Restore / restore all (#1326) only make sense while the Recycle Bin is open. It is a
            // judgment that looks only at the form of the path, so putting it here, which is
            // passed through every time the selection moves, does not touch the FS.
            in_recycle_bin: pane.get_current_path().is_recycle_bin(),
            // Duplicating from search results (#2261). A search based on the Recycle Bin is
            // excluded — the duplicate destination cannot be derived (`search_hit_parent` is
            // `None`), and even if enabled it would end at a toast on the execution side. The
            // judgment looks only at the form of the path (`VirtualPath::Search` /
            // `is_recycle_bin`), so putting it here, which is passed through every time the
            // selection moves, does not touch the FS.
            in_search_view: matches!(pane.get_current_path(), VirtualPath::Search { .. })
                && !pane.get_current_path().is_recycle_bin(),
            // Only a local real folder can be the destination for shortcut creation (#882). The
            // judgment is delegated to the same single place as at execution time and in the
            // context menu (`local_physical_dest_ok`).
            local_dest: FileOperationController::local_physical_dest_ok(
                state,
                state.ui.pane_manager.active_pane_index(),
            ),
            // Safely removing a drive (#1495). Whether the drive letter of a local physical path
            // has already been judged removable in the background. The judgment's I/O does not run
            // here; it only reads the cache.
            drive_ejectable: match pane.get_current_path() {
                VirtualPath::Physical(p) => {
                    crate::application::removable_drives::drive_letter_of_path(p)
                        .is_some_and(crate::application::removable_drives::is_ejectable_drive)
                }
                _ => false,
            },
            // Unmounting (#1414). Whether the current drive letter was set up by `subst`.
            // `QueryDosDeviceW` does no I/O (it only looks up the kernel's namespace), so it can be
            // paid for on the UI thread.
            drive_is_subst: match pane.get_current_path() {
                VirtualPath::Physical(p) => {
                    crate::application::removable_drives::drive_letter_of_path(p).is_some_and(|c| {
                        crate::infrastructure::dos_device::subst_target(c).is_some()
                    })
                }
                _ => false,
            },
            // Disconnecting a network drive (#1378). Whether the current drive letter is connected,
            // or is a persistent assignment that is not connected. `WNetGetConnectionW` only looks
            // up the connection information (for the measurement, see the doc of
            // `network_drive::drive_connection`).
            drive_is_network: match pane.get_current_path() {
                VirtualPath::Physical(p) => {
                    crate::application::removable_drives::drive_letter_of_path(p).is_some_and(|c| {
                        crate::infrastructure::network_drive::drive_connection(c).is_network()
                    })
                }
                _ => false,
            },
            // The history's back / forward (#900) is held by each tab's Navigator. It looks at the
            // active tab, not the pane (switching tabs also switches the history).
            can_go_back: pane.active_tab().navigator.can_go_back(),
            can_go_forward: pane.active_tab().navigator.can_go_forward(),
            // The tree is shown (#1468). **It is the current state of a toggle, but it is filled in
            // here.** Unlike the other toggles it is also used as an `enabled` predicate
            // (`is_tree_visible`), and leaving the default `false` would make
            // `tree-reveal-current` / `tree-collapse-all` / `tree-collapse-others` vanish
            // entirely from the command palette's candidates (the palette looks at
            // `(c.enabled)(ctx)` in `palette_candidates`). **When the tree is filled with rows and
            // the margin menu cannot be opened, the palette is the only way to reach them**, so if
            // they vanished there would be no way left to get there. It is safe to put on the hot
            // path because it merely reads one bool of `LayoutState`, and it touches neither the
            // config nor the FS.
            tree_visible: state.ui.layout_state.show_tree_view,
            // The tree selection lock (#1898). The margin menu's check mark is drawn from
            // `command_context`, so it is filled in here. It merely reads one bool, and there is no
            // I/O.
            tree_locked: TreeController::is_locked(state),
            // The side pane is open (#2611). Like `tree_visible`, the `enabled` predicate
            // (`switch-side-pane-tab`) looks at it, so unless it is filled in here it never appears
            // in the palette.
            side_pane_open: state.ui.layout_state.preview_visible,
            // Pane split (#1496, #3043). Like `tree_visible`, it is both a check mark
            // (`single-pane` / `dual-pane`) and an `enabled` predicate (`move-tab-to-other-pane` /
            // `copy-tab-to-other-pane`), so unless it is filled in here those two never appear in
            // the palette and a command sequence halts on them as disabled. It counts the panes
            // that exist right now (`PaneManager::panes`), so it touches neither the config nor
            // the FS.
            dual_pane: state.ui.pane_manager.panes.len() >= 2,
            // From here down are toggles that are purely check marks (#1266). The `enabled`
            // predicates do not look at them, so they are left at the default (the reason in the
            // comment above). The icon size step (#883) and the group display criterion (#880) are
            // treated the same.
            toolbar_visible: false,
            folder_bar_visible: false,
            status_bar_visible: false,
            grid_view: false,
            icon_size: Default::default(),
            group_role: None,
            sort: None,
            show_hidden: false,
            flattened: false,
            preview_visible: false,
            info_pane_visible: false,
            preview_floating: false,
            preview_window_topmost: false,
            auto_update_paused: false,
            nav_sync_on: false,
            global_hide_suspended: false,
            filter_held: false,
            held_filter_scoped: false,
        }
    }

    /// The context for menus. Returns [`command_context`](Self::command_context) with the current
    /// state of the toggle items (#1266) added. Called from `WM_INITMENUPOPUP`.
    ///
    /// Each state is **re-drawn every time from its own owner** (tree / preview from the window,
    /// the display mode from the active pane's view, hidden files from the current folder's
    /// resolved value). It goes through here every time a menu is opened, so the check marks are
    /// not left behind even when switching pane / tab / folder. The resolution of hidden files
    /// involves reading the config, but at the frequency of opening a menu it is fine to pay for.
    pub(crate) fn menu_command_context(state: &WindowState) -> CommandContext {
        let list_view = state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index())
            .and_then(|p| p.active_tab().list_view.as_ref());
        CommandContext {
            // While the tree is shown, the base `command_context` has already filled it in (#1468).
            // Rewriting it here would split the origin of a value used as an enabling condition
            // into two places.
            // The toolbar / status bar (#1505). Like the tree, the state of the whole window, and
            // reading it touches neither the FS nor the config.
            toolbar_visible: state.ui.layout_state.show_toolbar,
            folder_bar_visible: state.ui.layout_state.show_folder_bar,
            status_bar_visible: state.ui.layout_state.show_status_bar,
            // The display mode is held by the view of the active pane's active tab (#535). When the
            // view is uninitialized (right after the tab is created), it is treated as details =
            // no check mark.
            grid_view: list_view.and_then(|lv| lv.view_mode()) == Some(ViewMode::Grid),
            // The icon size step (#883) is also held by the active pane's view. It is held
            // independently of the display mode, so even in details view the check mark goes on
            // "the size for the next time it is switched to grid".
            icon_size: ViewSettingsController::current_icon_size(state),
            // The group display criterion (#880) is also held by the active pane's view. It is
            // drawn from the view's real state, not the config (to prevent the check mark from not
            // appearing right after a switch).
            group_role: ViewSettingsController::current_group_role(state),
            sort: ViewSettingsController::current_sort(state),
            // Hidden-file display is per folder (#835). It uses the same read as the source of the
            // toggle's inversion.
            show_hidden: ViewSettingsController::current_show_hidden(state),
            // Subfolder flattening (#1424). Whether the active pane's current path is a flatten
            // search is judged by the form of the path alone (no I/O).
            flattened: state
                .ui
                .pane_manager
                .panes
                .get(state.ui.pane_manager.active_pane_index())
                .is_some_and(|p| p.get_current_path().is_flattened_search()),
            // The side pane is a single container opened and closed by two commands (#1507). The
            // check mark goes only on the side that "is open and is showing that tab".
            preview_visible: state.ui.layout_state.preview_visible
                && state.ui.layout_state.side_pane_tab == SidePaneTab::Preview,
            info_pane_visible: state.ui.layout_state.preview_visible
                && state.ui.layout_state.side_pane_tab == SidePaneTab::Details,
            preview_floating: state.ui.layout_state.preview_floating,
            preview_window_topmost: state.ui.layout_state.preview_window_topmost,
            // The pause of auto-update (#1375). The state of the whole window, and reading it
            // touches neither the FS nor the config (it would be safe to put it in the hot-path
            // `command_context`, but like the other toggles it is filled in only when the menu is
            // opened).
            auto_update_paused: state.ui.watch.is_paused(),
            // Continuous path sync (#1432). The state of the whole window, and reading it touches
            // neither the FS nor the config.
            nav_sync_on: state.ui.nav_sync.is_some(),
            // Temporary suspension of the always-hidden patterns (#1457). Like the pause of
            // auto-update, the state of the whole window, and reading it touches neither the FS
            // nor the config.
            global_hide_suspended: state.ui.global_hide.is_suspended(),
            // Holding the instant filter (#1347). It looks only at whether the active tab has a
            // check term, so it touches neither the config nor the FS.
            filter_held: OmnibarController::active_held_filter(state).is_some(),
            // The setting that also applies the held filter to operations (#2229). Read from the
            // config (like hidden-file display, at the frequency of opening a menu it is fine to
            // pay the read cost).
            held_filter_scoped: state
                .services
                .config_repository
                .as_ref()
                .is_some_and(|repo| repo.load().held_filter_scopes_operations()),
            // The pane split (`dual_pane`) is taken over from the base `command_context` (#3043),
            // like `tree_visible`: it is an enabling condition too, so it has one origin.
            ..Self::command_context(state)
        }
    }

    /// Shows the command bar's "…" overflow menu at `(x, y)` (screen coordinates) (#677).
    ///
    /// The chosen item is sent to the main window as `WM_COMMAND` and merged into the same
    /// dispatch as the menu bar and the command palette (because `TPM_RETURNCMD` does not send
    /// automatically).
    ///
    /// It does not take `WindowState` as an argument because an exclusive reference cannot be kept
    /// alive across the popup's modal loop (#1725). The division of the borrow into sections is
    /// held by [`popup_host::with_state`].
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread.
    pub unsafe fn show_command_overflow(window: HWND, x: i32, y: i32) {
        use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
        use crate::presentation::components::toolbar::commands;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    let items = state.ui.ui_components.toolbar.as_ref()?.overflow_items();
                    // User-defined commands (the named band, #2604) are resolved to aliases **with
                    // the table at the moment of opening** and carried over. The menu's modal loop
                    // also pumps messages for other windows, so if a settings change in another
                    // window rebuilds the effective table while it is open, the same slot could
                    // point to a different alias (the same reason as the gesture's `posted_form`,
                    // #1409).
                    let aliases: Vec<(usize, String)> = items
                        .iter()
                        .filter_map(|item| match *item {
                            commands::OverflowItem::Command { id, .. } => {
                                crate::presentation::keyboard::binding::user_command_alias(id)
                                    .map(|alias| (id, alias))
                            }
                            commands::OverflowItem::Separator => None,
                        })
                        .collect();
                    let theme = &state.ui.theme_state.theme;
                    let menu = MenuBuilder::new_popup()
                        .ok()?
                        .with_icon_style(MenuIconStyle::from_tokens(
                            theme.colors(),
                            theme.scale(16),
                        ))
                        .with_style(
                            crate::presentation::components::popup_menu::MenuPopupStyle::from_theme(
                                theme,
                            ),
                        );
                    let menu = append_overflow_items(menu, &items);
                    Some(PopupRequest::new(menu, window, (x, y)).with_data(aliases))
                },
                |_state, cmd, aliases| {
                    let alias = aliases
                        .into_iter()
                        .find(|(id, _)| *id == cmd)
                        .map(|(_, alias)| alias);
                    move || match alias {
                        Some(alias) => {
                            use crate::presentation::windows::main_window::app_message::{
                                AppMessage, post_app_message,
                            };
                            post_app_message(window, AppMessage::RunUserCommandAlias { alias });
                        }
                        None => popup_host::forward_as_command(window, cmd),
                    }
                },
            );
        }
    }
}

/// Adds the rows of the command bar's "…" (#677) to `menu`.
///
/// Each command row carries the glyph its bar button would draw (`commands::glyph_for`, #3001):
/// the "…" holds the commands that did not get a button, so the picture is what ties a row to the
/// bar. A disabled row keeps its glyph in the disabled color, as the bar's disabled button does.
fn append_overflow_items(
    mut menu: crate::presentation::components::menu_builder::MenuBuilder,
    items: &[crate::presentation::components::toolbar::commands::OverflowItem],
) -> crate::presentation::components::menu_builder::MenuBuilder {
    use crate::presentation::components::toolbar::commands::{self, OverflowItem};
    for item in items {
        menu = match *item {
            OverflowItem::Separator => menu.add_separator(),
            OverflowItem::Command { id, enabled } => {
                let text = commands::display_name(id);
                let glyph = commands::glyph_for(id);
                if enabled {
                    menu.add_icon_item(id, &text, glyph)
                } else {
                    menu.add_disabled_icon_item(id, &text, glyph)
                }
            }
        };
    }
    menu
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::roles_updater::ViewId;
    use crate::domain::FileItem;
    use crate::presentation::components::specs::TreeViewOperation;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, create_test_state_with_fs, push_second_pane,
    };
    use crate::tests::mocks::{
        MockAddressBar, MockDriveBar, MockFileSystem, MockToolbar, MockTreeView,
    };
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use windows::Win32::Foundation::HWND;

    /// Creates a state where the tree has a selected node and the list side has no operation
    /// target. The list is not yet created at the time of `create_test_state` (`list_view` is
    /// `None`), so `has_target` is decided by the location of focus alone.
    fn with_selected_tree_node(state: &mut WindowState) -> Arc<Mutex<Vec<CommandContext>>> {
        let tv = MockTreeView::new(vec![FileItem::new(
            "test".to_string(),
            PathBuf::from("C:\\test"),
            crate::domain::file_system::FileType::Directory,
            0,
            None,
            0,
        )]);
        TreeViewOperation::select_node(&tv, 0);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(0, VirtualPath::from_physical(PathBuf::from("C:\\test")));

        let toolbar = MockToolbar::new();
        let contexts = toolbar.contexts.clone();
        state.ui.ui_components.toolbar = Some(Box::new(toolbar));
        contexts
    }

    /// The side pane's check mark goes only on the side that "is open and is showing that tab"
    /// (#1507). If closed, both are off; on the Details tab only Details gets it; on the Preview
    /// tab only Preview gets it.
    #[test]
    fn the_side_pane_check_follows_the_tab_it_shows() {
        let mut state = create_test_state();
        let ctx = |s: &WindowState| {
            let c = StatusUiController::menu_command_context(s);
            (c.preview_visible, c.info_pane_visible)
        };

        state.ui.layout_state.preview_visible = false;
        state.ui.layout_state.side_pane_tab = SidePaneTab::Details;
        assert_eq!(ctx(&state), (false, false), "if closed, both are off");

        state.ui.layout_state.preview_visible = true;
        assert_eq!(ctx(&state), (false, true));

        state.ui.layout_state.side_pane_tab = SidePaneTab::Preview;
        assert_eq!(ctx(&state), (true, false));
    }

    /// Only the menu context carries the toggle states (#1266) that are **used only for check
    /// marks**, and the `command_context` that runs on every selection does not fill them in.
    ///
    /// The resolution of hidden files involves reading the config, so if it got mixed into the hot
    /// path, file I/O would run on the UI thread at every arrow-key stroke. Unless "it is set in
    /// the menu" and "it is not taken on the hot path" are pinned down at the same time, it would
    /// revert to an implementation with only one of them.
    ///
    /// **`tree_visible` is out of scope** (#1468). It is also used as an `enabled` predicate, so it
    /// is filled in on the hot path side too — because it had been pinned down, the tree commands
    /// had vanished from the command palette. The boundary is "does it read the config / FS", not
    /// "is it a toggle". The pinning on the tree side is held by
    /// `command_context_reports_whether_the_tree_is_visible`. `side_pane_open` (#2611) and
    /// `dual_pane` (#3043, `both_contexts_report_the_pane_split`) are the same kind of exception;
    /// the classification of every field is made explicit by
    /// `command_registry::tests::enabled_never_reads_check_only_fields`.
    #[test]
    fn only_the_menu_context_carries_check_only_toggle_states() {
        let mut state = create_test_state();
        state.ui.layout_state.preview_visible = true;

        let hot = StatusUiController::command_context(&state);
        assert!(
            !hot.preview_visible,
            "the context that runs on every selection does not fill in the check-only toggle states"
        );

        let menu = StatusUiController::menu_command_context(&state);
        assert!(
            menu.preview_visible,
            "the menu context carries the current toggle state"
        );
        assert_eq!(
            menu.has_parent, hot.has_parent,
            "the material for judging executability is the same for both (the menu side is based on command_context)"
        );
    }

    /// The display state of the toolbar / status bar is carried into the menu context (#1505).
    ///
    /// **Both directions are checked.** The default is ON, so checking only "true when ON" would
    /// let an implementation that forgot to fill it in and left `true` written pass green
    /// (`view_toggles_check_only_their_own_state` looks at a hand-built ctx, so it does not cover
    /// this wiring). It also pins down that the hot path side stays `false` in either direction.
    #[test]
    fn the_menu_context_carries_the_bar_visibility_both_ways() {
        for on in [true, false] {
            let mut state = create_test_state();
            state.ui.layout_state.show_toolbar = on;
            state.ui.layout_state.show_status_bar = on;

            let hot = StatusUiController::command_context(&state);
            assert!(
                !hot.toolbar_visible && !hot.status_bar_visible,
                "on={on}: the context that runs on every selection does not fill in toggle states"
            );

            let menu = StatusUiController::menu_command_context(&state);
            assert_eq!(
                menu.toolbar_visible, on,
                "on={on}: display state of the toolbar"
            );
            assert_eq!(
                menu.status_bar_visible, on,
                "on={on}: display state of the status bar"
            );
        }
    }

    /// Whether the tree is shown is carried into the context (#1468). **It is needed in the hot
    /// path's `command_context` too.**
    ///
    /// If this is a hard-coded `false`, the commands with `enabled: is_tree_visible` vanish
    /// entirely from the command palette's candidates — because the palette draws on
    /// `command_context`, and `palette_candidates` narrows the candidates with
    /// `(c.enabled)(ctx)`. `tree-reveal-current` / `tree-collapse-all` of #1752 had never shown up
    /// since they were filed.
    ///
    /// The current state of a toggle is not taken here in order to avoid reading the config / FS
    /// (the division of roles with `menu_command_context`), but this merely reads one bool of
    /// `LayoutState`, and it is used as **an enabling condition, not a check mark**.
    #[test]
    fn command_context_reports_whether_the_tree_is_visible() {
        let mut state = create_test_state();

        state.ui.layout_state.show_tree_view = true;
        assert!(
            StatusUiController::command_context(&state).tree_visible,
            "the context says the tree is hidden although it is shown"
        );
        assert!(
            StatusUiController::menu_command_context(&state).tree_visible,
            "the menu context is the same (it is based on `command_context`)"
        );

        state.ui.layout_state.show_tree_view = false;
        assert!(
            !StatusUiController::command_context(&state).tree_visible,
            "the context says the tree is shown although it is hidden"
        );
    }

    /// While the tree is shown, the tree commands appear among the command palette's candidates
    /// (#1468).
    ///
    /// This is the very symptom users saw — the margin menu "runs out of margin when the tree is
    /// filled with rows", so there are situations where the palette is the only way to reach them
    /// (they are registered in the registry for the same type of reason as #1530). This watches
    /// that **merely registering them does not make them reachable**.
    ///
    /// The registry is scanned rather than looking them up one by one by name so that a command
    /// with `enabled: is_tree_visible` is automatically included when one is added.
    #[test]
    fn tree_commands_reach_the_command_palette_while_the_tree_is_shown() {
        use crate::presentation::command_registry::{self, PaletteTarget};

        let mut state = create_test_state();
        state.ui.layout_state.show_tree_view = true;
        let ctx = StatusUiController::command_context(&state);

        // Pick out the commands that are "enabled only while the tree is shown" using two contexts
        // that differ in **only** `tree_visible`. If narrowed with the real context (`ctx`), then
        // when its `tree_visible` is broken the targets become 0, and the check runs in a vacuum
        // and stays green.
        let mut on = ctx;
        on.tree_visible = true;
        let mut off = ctx;
        off.tree_visible = false;
        let tree_only: Vec<&command_registry::Command> = command_registry::COMMANDS
            .iter()
            .filter(|c| c.in_palette && (c.enabled)(&on) && !(c.enabled)(&off))
            .collect();
        assert!(
            tree_only.len() >= 3,
            "only {} palette-listed commands enabled solely while the tree is shown were picked up",
            tree_only.len()
        );

        for command in tree_only {
            let hits = command_registry::palette_candidates(command.name, &ctx, &[]);
            assert!(
                hits.iter()
                    .any(|e| e.target == PaletteTarget::Builtin(command.id)),
                "'{}' does not appear among the command palette's candidates ({} candidates)",
                command.name,
                hits.len()
            );
        }
    }

    /// `switch-side-pane-tab` (#2611) appears among the command palette's candidates in the hot
    /// path's context while the side pane is open (and does not when it is closed). If
    /// `side_pane_open` were forgotten in `command_context`, this command, which has no default
    /// key, would become unreachable from anywhere other than `[keybindings]`.
    #[test]
    fn switch_side_pane_tab_reaches_the_palette_only_while_the_pane_is_open() {
        use crate::presentation::command_registry::{self, PaletteTarget};
        use crate::presentation::components::menu::IDM_VIEW_SWITCH_SIDE_PANE_TAB;

        let listed = |state: &WindowState| {
            let ctx = StatusUiController::command_context(state);
            command_registry::palette_candidates("switch-side-pane-tab", &ctx, &[])
                .iter()
                .any(|e| e.target == PaletteTarget::Builtin(IDM_VIEW_SWITCH_SIDE_PANE_TAB))
        };
        let mut state = create_test_state();
        state.ui.layout_state.preview_visible = false;
        assert!(
            !listed(&state),
            "it does not appear among the candidates when closed"
        );
        for tab in [SidePaneTab::Preview, SidePaneTab::Details] {
            state.ui.layout_state.preview_visible = true;
            state.ui.layout_state.side_pane_tab = tab;
            assert!(
                listed(&state),
                "it appears among the candidates when open ({tab:?})"
            );
        }
    }

    /// Whether the Recycle Bin is open is carried into the context (#1326). The enabling
    /// condition of the restore commands rides on this one flag, so forgetting to fill it in
    /// makes "restore grayed out even inside the Recycle Bin" (unreachable in a different sense
    /// from before the fix). Both the hot path's `command_context` and the menu one are checked.
    #[test]
    fn command_context_reports_whether_the_recycle_bin_is_open() {
        let mut state = create_test_state();
        assert!(
            !StatusUiController::command_context(&state).in_recycle_bin,
            "it is judged to be the Recycle Bin while a local folder is open"
        );

        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_shell(
                crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
            ));

        assert!(StatusUiController::command_context(&state).in_recycle_bin);
        assert!(
            StatusUiController::menu_command_context(&state).in_recycle_bin,
            "the menu context carries the Recycle Bin too (it is based on `command_context`)"
        );
    }

    /// The state of the pane split is carried into **both** contexts (#1496, #3043).
    ///
    /// The check marks of "single pane view / dual pane view" are drawn from this one field. If
    /// it were forgotten in the menu context, **even after switching to dual pane the menu would
    /// keep putting the check mark on the single-pane side** (a hole of the same shape as #1266).
    ///
    /// It is also an `enabled` predicate (`move-tab-to-other-pane` / `copy-tab-to-other-pane`),
    /// so the hot path's `command_context` must fill it too. It used to stay `false` there, and
    /// the two commands never appeared in the palette (#3043).
    #[test]
    fn both_contexts_report_the_pane_split() {
        let mut state = create_test_state();
        assert_eq!(
            state.ui.pane_manager.panes.len(),
            1,
            "the premise is a single pane"
        );
        assert!(
            !StatusUiController::menu_command_context(&state).dual_pane,
            "with a single pane, the dual pane side must not get the check mark"
        );

        push_second_pane(&mut state);

        assert!(
            StatusUiController::menu_command_context(&state).dual_pane,
            "once there are two panes, the menu context must report two panes too"
        );
        assert!(
            StatusUiController::command_context(&state).dual_pane,
            "once there are two panes, the hot path context must report two panes too (it is an enabling condition)"
        );
    }

    /// `move-tab-to-other-pane` / `copy-tab-to-other-pane` appear among the command palette's
    /// candidates in dual-pane view, and not in single-pane view (#3043).
    ///
    /// This is the very symptom of #3043: the commands worked from the tab's right-click menu but
    /// had never been listed in the palette, because the palette draws on `command_context`.
    #[test]
    fn tab_to_other_pane_commands_reach_the_palette_only_in_dual_pane() {
        use crate::presentation::command_registry::{self, PaletteTarget};
        use crate::presentation::components::menu::{
            IDM_TAB_COPY_TO_OTHER_PANE, IDM_TAB_MOVE_TO_OTHER_PANE,
        };

        let listed = |state: &WindowState, name: &str, id: usize| {
            let ctx = StatusUiController::command_context(state);
            command_registry::palette_candidates(name, &ctx, &[])
                .iter()
                .any(|c| c.target == PaletteTarget::Builtin(id))
        };
        let commands = [
            ("move-tab-to-other-pane", IDM_TAB_MOVE_TO_OTHER_PANE),
            ("copy-tab-to-other-pane", IDM_TAB_COPY_TO_OTHER_PANE),
        ];

        let mut state = create_test_state();
        for (name, id) in commands {
            assert!(
                !listed(&state, name, id),
                "'{name}' must not be offered in single-pane view"
            );
        }

        push_second_pane(&mut state);
        for (name, id) in commands {
            assert!(
                listed(&state, name, id),
                "'{name}' must be offered in the palette in dual-pane view"
            );
        }
    }

    /// The context is the Recycle Bin even for a search result based on the Recycle Bin (#1586).
    ///
    /// The current location of a search result is `VirtualPath::Search`, and **the real path of
    /// an item is `C:\$Recycle.Bin\…\$R…`** (measured in #1564). The item side cannot be judged to
    /// be the Recycle Bin, so if this goes back to false it reverts to "an item found by
    /// searching inside the Recycle Bin cannot be restored".
    #[test]
    fn command_context_reports_the_recycle_bin_for_a_search_over_it() {
        let mut state = create_test_state();
        let bin = VirtualPath::from_shell(
            crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
        );

        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Search {
                base: Box::new(bin),
                query: Box::new(crate::domain::virtual_path::SearchQuery::new("report")),
            });

        assert!(StatusUiController::command_context(&state).in_recycle_bin);
        assert!(StatusUiController::menu_command_context(&state).in_recycle_bin);

        // It stays false for a search result based on an ordinary folder (it is not loosened too
        // far).
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Search {
                base: Box::new(VirtualPath::from_physical(std::path::PathBuf::from(
                    r"C:\work",
                ))),
                query: Box::new(crate::domain::virtual_path::SearchQuery::new("report")),
            });
        assert!(!StatusUiController::command_context(&state).in_recycle_bin);
    }

    /// For a search result (`VirtualPath::Search`) the material that enables duplication is set,
    /// but it is not set for a search based on the Recycle Bin (#2261) — because the duplicate
    /// destination cannot be derived (`search_hit_parent` is `None`).
    #[test]
    fn command_context_reports_in_search_view_except_over_the_recycle_bin() {
        let mut state = create_test_state();

        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Search {
                base: Box::new(VirtualPath::from_physical(std::path::PathBuf::from(
                    r"C:\work",
                ))),
                query: Box::new(crate::domain::virtual_path::SearchQuery::new("report")),
            });
        assert!(StatusUiController::command_context(&state).in_search_view);

        let bin = VirtualPath::from_shell(
            crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
        );
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Search {
                base: Box::new(bin),
                query: Box::new(crate::domain::virtual_path::SearchQuery::new("report")),
            });
        assert!(!StatusUiController::command_context(&state).in_search_view);

        // It stays false for an ordinary folder that is not a search result.
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(std::path::PathBuf::from(
                r"C:\work",
            )));
        assert!(!StatusUiController::command_context(&state).in_search_view);
    }

    /// While a read-only FS (such as an archive) is open, whether the commands that rewrite the
    /// target are possible **changes with the location of focus** (#1328).
    ///
    /// If the list has focus, the target is an item of that list, so it can be said that the
    /// target's FS = the current FS (= blocked). When it is on the tree, the target can point to a
    /// place different from the active pane, so it is passed through as true. Unless both sides
    /// are pinned down, it would revert to an implementation with only one of "blocking too much"
    /// and "not blocking".
    #[test]
    fn target_writable_follows_the_focused_pane_on_a_read_only_fs() {
        use crate::tests::mocks::MockReadOnlyFs;

        let mut state = create_test_state();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_fs_for_test(Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![]))));

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        let list = StatusUiController::command_context(&state);
        assert!(
            !list.writable,
            "nothing can be written to the current location on a read-only FS"
        );
        assert!(
            !list.target_writable,
            "the target under list focus is in the current FS, so the target cannot be written either"
        );

        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        let tree = StatusUiController::command_context(&state);
        assert!(
            !tree.writable,
            "whether the current location is writable does not change with focus"
        );
        assert!(
            tree.target_writable,
            "the tree's target can point to a different FS, so it is not blocked here"
        );
    }

    /// The rows of a Shell list (such as `shell:Desktop`) are carried by the local FS, so move and
    /// delete are enabled without being dragged down by the current FS (`ShellFileSystem`, not
    /// writable) (#2408). Rename and batch rename are also opened (#2414). Commands with no
    /// per-item route, such as duplicate, stay grayed out. The Recycle Bin is out of scope.
    ///
    /// With the old form where the context's material looked only at `is_cross_fs_listing`,
    /// `rows_resolve_own_fs` is false, and move and delete, which would succeed if executed, fall
    /// through unable to be pressed in the menu, palette and right-click.
    #[test]
    fn move_and_delete_open_up_inside_a_shell_listing() {
        use crate::presentation::command_registry::enabled;
        use crate::presentation::components::menu;
        use crate::tests::mocks::MockReadOnlyFs;

        let mut state = create_test_state();
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        let tab = state.ui.pane_manager.panes[0].active_tab_mut();
        tab.navigator
            .set_current_path_for_test(VirtualPath::from_shell(
                "::{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}".to_string(),
            ));
        tab.navigator
            .set_current_fs_for_test(Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![]))));

        let ctx = StatusUiController::command_context(&state);
        assert!(
            !ctx.target_writable,
            "precondition: the current FS is not writable"
        );
        assert!(
            ctx.rows_resolve_own_fs,
            "the rows of a Shell list look up the real FS"
        );
        assert!(
            ctx.shell_listing,
            "the material that opens rename and lift (#2414)"
        );
        // Whether there is a target is decided by the list view's selection (the test state has no
        // list), so it is set here.
        let ctx = crate::presentation::command_registry::CommandContext {
            has_target: true,
            ..ctx
        };
        for id in [
            menu::IDM_EDIT_MOVE,
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_DELETE_PERMANENT,
        ] {
            assert!(
                enabled(id, &ctx),
                "id={id} stays grayed out in a Shell list"
            );
        }
        // Rename and batch rename are also opened because the execution side resolves them to the
        // local FS (#2414). Duplicate and timestamps, which have no per-item route, stay grayed
        // out.
        for id in [menu::IDM_EDIT_RENAME, menu::IDM_BATCH_RENAME] {
            assert!(
                enabled(id, &ctx),
                "id={id} stays grayed out in a Shell list"
            );
        }
        for id in [menu::IDM_FILE_DUPLICATE, menu::IDM_FILE_TIMESTAMP] {
            assert!(
                !enabled(id, &ctx),
                "id={id} is even enabled in a Shell list"
            );
        }

        // The Recycle Bin is not included (deletion has a dedicated route on the `in_recycle_bin`
        // side, and a move does not originate there).
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_shell(
                crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
            ));
        assert!(!StatusUiController::command_context(&state).rows_resolve_own_fs);
        assert!(!StatusUiController::command_context(&state).shell_listing);
    }

    /// For the synced folder list (`sync://`, #2440), the transfer's source is indeed resolved per
    /// row (`is_cross_fs_listing`), but the command-availability material `rows_resolve_own_fs`
    /// **stays false**, and move and delete are grayed out when the current location is read-only.
    /// Pins (`pinned://`) are true by contrast.
    ///
    /// **Fails when**: `rows_resolve_own_fs` returns `is_cross_fs_listing` as it is (a state where
    /// it can be pressed in the menu but the execution side's gatekeeper refuses it).
    #[test]
    fn move_and_delete_stay_closed_inside_the_synced_listing() {
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::infrastructure::synced_folders_filesystem::SYNCED_ROOT_PATH;
        use crate::presentation::command_registry::{CommandContext, enabled};
        use crate::presentation::components::menu;
        use crate::tests::mocks::MockReadOnlyFs;

        let mut state = create_test_state();
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        let tab = state.ui.pane_manager.panes[0].active_tab_mut();
        tab.navigator
            .set_current_path_for_test(VirtualPath::Physical(std::path::PathBuf::from(
                SYNCED_ROOT_PATH,
            )));
        tab.navigator
            .set_current_fs_for_test(Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![]))));

        let ctx = StatusUiController::command_context(&state);
        assert!(
            !ctx.target_writable,
            "precondition: the current FS is not writable"
        );
        assert!(
            !ctx.rows_resolve_own_fs,
            "the synced folder list is not included in per-row resolution"
        );
        let ctx = CommandContext {
            has_target: true,
            ..ctx
        };
        for id in [
            menu::IDM_EDIT_MOVE,
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_DELETE_PERMANENT,
        ] {
            assert!(
                !enabled(id, &ctx),
                "id={id} is enabled in the synced folder list"
            );
        }

        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Physical(std::path::PathBuf::from(
                PINNED_ROOT_PATH,
            )));
        assert!(
            StatusUiController::command_context(&state).rows_resolve_own_fs,
            "contrast: the pinned list is resolved per row (move and delete are enabled)"
        );
    }

    /// Even when focus merely moves to the tree (the selection does not move), the command
    /// availability follows to "the target is a tree node" (#677).
    #[test]
    fn tree_focus_gain_refreshes_command_states() {
        let mut state = create_test_state();
        let contexts = with_selected_tree_node(&mut state);

        // Precondition: while the list has focus there is no target (the list is not created).
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        StatusUiController::update_command_states(&mut state);
        assert_eq!(
            contexts.lock().unwrap().last().map(|c| c.has_target),
            Some(false),
            "list focus with no list target means nothing to operate on"
        );

        // Send only the notification that the tree gained focus (the selection is not moved).
        let result = unsafe {
            crate::presentation::windows::treeview_notify_handler::handle(
                &mut state,
                HWND(std::ptr::null_mut()),
                windows::Win32::Foundation::LPARAM(0),
                std::ptr::null(),
                crate::presentation::itemviews::item_list_view::ILVN_GOT_FOCUS,
            )
        };
        assert!(
            result.is_some(),
            "the tree handler must consume ILVN_GOT_FOCUS"
        );

        assert_eq!(
            state.ui.layout_state.last_focused_pane,
            FocusedPane::TreeView
        );
        assert_eq!(
            contexts.lock().unwrap().last().map(|c| c.has_target),
            Some(true),
            "the target is now the selected tree node, so the buttons must come back"
        );
    }

    /// When focus returns from the tree to the list, the target also returns to the list side's
    /// rule (#677).
    #[test]
    fn list_focus_gain_refreshes_command_states() {
        let mut state = create_test_state();
        let contexts = with_selected_tree_node(&mut state);

        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        StatusUiController::update_command_states(&mut state);
        assert_eq!(
            contexts.lock().unwrap().last().map(|c| c.has_target),
            Some(true)
        );

        // The notification that the list gained focus. Even if the tree's selection remains, the
        // target moves to the list.
        let mut nmhdr = windows::Win32::UI::Controls::NMHDR {
            hwndFrom: HWND(std::ptr::null_mut()),
            idFrom: crate::presentation::constants::id::LIST_VIEW as usize,
            code: crate::presentation::itemviews::item_list_view::ILVN_GOT_FOCUS,
        };
        let lparam = windows::Win32::Foundation::LPARAM(&mut nmhdr as *mut _ as isize);
        let result = unsafe {
            crate::presentation::windows::listview_notify_handler::handle(
                &mut state,
                HWND(std::ptr::null_mut()),
                lparam,
                &nmhdr,
                crate::presentation::itemviews::item_list_view::ILVN_GOT_FOCUS,
            )
        };
        assert!(
            result.is_some(),
            "the list handler must consume ILVN_GOT_FOCUS"
        );

        assert_eq!(
            state.ui.layout_state.last_focused_pane,
            FocusedPane::ListView
        );
        assert_eq!(
            contexts.lock().unwrap().last().map(|c| c.has_target),
            Some(false),
            "the target follows the focus back to the (empty) list"
        );
    }

    // ─── refresh_drive_bar_items (hot-plug rebuild #661 / route wiring #976) ───────

    /// Creates a state with an FS that returns `drives` and a `MockToolbar` with a DriveBar set up,
    /// and with the current path set to `current`. The returned `MockDriveBar` is an observation
    /// handle that shares its contents even after being boxed.
    fn state_with_drive_bar(
        drives: Vec<&str>,
        current: VirtualPath,
    ) -> (WindowState, MockDriveBar) {
        let fs = Arc::new(MockFileSystem::new(vec![]).with_drives(drives));
        let mut state = create_test_state_with_fs(fs);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(current);

        let toolbar = MockToolbar::new();
        let drive_bar = toolbar.drive_bar.clone();
        state.ui.ui_components.toolbar = Some(Box::new(toolbar));
        (state, drive_bar)
    }

    /// After the rebuild, the current path's drive is selected. It also pins down that the items
    /// are the strings of `list_drives()` **as they are** (with the trailing `\`). Inserting
    /// normalization here would change both the display string and what `select_drive_from_path`
    /// checks against (#972 was caused by mixing up this supply format).
    #[test]
    fn refresh_drive_bar_items_selects_current_drive() {
        let (mut state, drive_bar) = state_with_drive_bar(
            vec!["C:\\", "D:\\"],
            VirtualPath::from_physical(PathBuf::from("D:\\work")),
        );

        StatusUiController::refresh_drive_bar_items(&mut state);

        assert_eq!(
            drive_bar.added_drives(),
            vec!["C:\\".to_string(), "D:\\".to_string()],
            "items must be the strings list_drives() returned, verbatim"
        );
        assert_eq!(
            drive_bar.selected_drive(),
            Some("D:\\".to_string()),
            "the current path is on D:, so D: must be the selected item"
        );
    }

    /// Items do not pile up even when the rebuild is repeated (`clear_drives` comes **before** the
    /// `add_drive` loop). Hot-plug runs any number of times, once per `WM_DEVICECHANGE`.
    #[test]
    fn refresh_drive_bar_items_rebuilds_without_duplicating() {
        let (mut state, drive_bar) = state_with_drive_bar(
            vec!["C:\\", "D:\\"],
            VirtualPath::from_physical(PathBuf::from("D:\\work")),
        );

        StatusUiController::refresh_drive_bar_items(&mut state);
        StatusUiController::refresh_drive_bar_items(&mut state);

        assert_eq!(
            drive_bar.added_drives(),
            vec!["C:\\".to_string(), "D:\\".to_string()],
            "a rebuild must clear the old items instead of appending"
        );
        assert_eq!(drive_bar.selected_drive(), Some("D:\\".to_string()));
    }

    /// When the current path is not under a disk (section / home / cloud), it falls back to `C:`.
    /// The default that prevents the display from staying empty with the selection dropped by
    /// `clear_drives` (#661).
    #[test]
    fn refresh_drive_bar_items_falls_back_to_c_for_non_disk_path() {
        let (mut state, drive_bar) = state_with_drive_bar(
            vec!["C:\\", "D:\\"],
            VirtualPath::from_physical(PathBuf::from(
                crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH,
            )),
        );

        StatusUiController::refresh_drive_bar_items(&mut state);

        assert_eq!(
            drive_bar.selected_drive(),
            Some("C:\\".to_string()),
            "a non-disk path must fall back to C:"
        );
    }

    /// In a configuration where `C:` is not in the list, it falls back to the first drive
    /// (`set_cur_sel(0)`).
    #[test]
    fn refresh_drive_bar_items_falls_back_to_first_drive_without_c() {
        let (mut state, drive_bar) = state_with_drive_bar(
            vec!["D:\\", "E:\\"],
            VirtualPath::from_physical(PathBuf::from(
                crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH,
            )),
        );

        StatusUiController::refresh_drive_bar_items(&mut state);

        assert_eq!(drive_bar.selected_index(), Some(0));
        assert_eq!(
            drive_bar.selected_drive(),
            Some("D:\\".to_string()),
            "without C: the first drive is the default"
        );
    }

    // ─── refresh_address_drive_bar (the drive following on navigation #983) ─────────────
    //
    // The DriveBar sync here is **inside** the address bar update, so it never runs without an
    // `address_bar`. The real `AddressBar` requires a real HWND through `CreateWindowExW`, so it
    // is verified after making it possible to plug in `MockAddressBar` (a trait object).
    //
    // Every test calls with `force = true`. For the `force = false` "skip while editing", on the
    // test thread `GetFocus()` returns NULL and `MockAddressBar::get_handle()` is also NULL, so it
    // is always judged to be "editing", and it cannot be told whether it stopped as intended or
    // because of the mock. It is not a verification target here.

    /// Creates a state where `MockAddressBar` is added to `state_with_drive_bar` and items have
    /// been put into the drive bar. `refresh_address_drive_bar` does not create items and only
    /// reselects, so the static population at startup (the equivalent of
    /// `refresh_drive_bar_items`) is done here in advance.
    fn state_with_address_and_drive_bar(
        drives: Vec<&str>,
        current: VirtualPath,
    ) -> (WindowState, MockAddressBar, MockDriveBar) {
        use crate::presentation::components::specs::DriveBarOperation;

        let (mut state, drive_bar) = state_with_drive_bar(drives.clone(), current);
        for d in &drives {
            drive_bar.add_drive(d);
        }
        let address_bar = MockAddressBar::new();
        state.ui.ui_components.address_bar = Some(Box::new(address_bar.clone()));
        (state, address_bar, drive_bar)
    }

    /// Swaps the active pane's path (creates the state after navigation has completed).
    fn navigate_to(state: &mut WindowState, path: VirtualPath) {
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(path);
    }

    /// When moving to another drive, not only the address bar display but also the drive bar's
    /// selection follows. This is the main route where the symptom of #972 (the DriveBar does not
    /// follow the current drive) appears as it is.
    ///
    /// What is passed to `select_drive_from_path` must be the **native path**, not the canonical
    /// URL. If it is swapped for `&path.to_canonical_url()`, `file:///D:/work` has no disk prefix,
    /// so the selection does not move and this test fails.
    #[test]
    fn refresh_address_drive_bar_follows_navigation_to_another_drive() {
        let (mut state, address_bar, drive_bar) = state_with_address_and_drive_bar(
            vec!["C:\\", "D:\\"],
            VirtualPath::from_physical(PathBuf::from("C:\\")),
        );

        StatusUiController::refresh_address_drive_bar(&mut state, true);
        assert_eq!(drive_bar.selected_drive(), Some("C:\\".to_string()));

        navigate_to(
            &mut state,
            VirtualPath::from_physical(PathBuf::from("D:\\work")),
        );
        StatusUiController::refresh_address_drive_bar(&mut state, true);

        assert_eq!(
            address_bar.path(),
            "D:\\work",
            "the address bar shows the native path of the new location"
        );
        assert_eq!(
            drive_bar.selected_drive(),
            Some("D:\\".to_string()),
            "the drive bar must follow the current path onto D:"
        );
    }

    /// For a non-disk path (such as `drives://`) the selection is **not changed**. On this route,
    /// which does not clear the items, the selection never drops and leaves an empty display, so
    /// there is no fallback to `C:` like in `refresh_drive_bar_items` (this corresponds to the
    /// production `DriveBar::select_drive_from_path`'s "the selection is not changed for a path
    /// that is not under a disk").
    #[test]
    fn refresh_address_drive_bar_keeps_selection_for_non_disk_path() {
        let (mut state, _address_bar, drive_bar) = state_with_address_and_drive_bar(
            vec!["C:\\", "D:\\"],
            VirtualPath::from_physical(PathBuf::from("D:\\work")),
        );

        StatusUiController::refresh_address_drive_bar(&mut state, true);
        assert_eq!(drive_bar.selected_drive(), Some("D:\\".to_string()));

        navigate_to(
            &mut state,
            VirtualPath::from_physical(PathBuf::from(
                crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH,
            )),
        );
        StatusUiController::refresh_address_drive_bar(&mut state, true);

        assert_eq!(
            drive_bar.selected_drive(),
            Some("D:\\".to_string()),
            "a non-disk path leaves the previous selection in place (no C: fallback here)"
        );
    }

    /// #2415: At a Shell current location, the display name from `services.shell_fs` reaches the
    /// address field.
    ///
    /// The breadcrumb and the COMBOBOX are fed from the same result of
    /// `breadcrumb::address_bar_view`, so the agreement of the two and the re-applying of the Shell
    /// segments are seen by the tests there. What is seen here is **the production-side wiring**
    /// — whether `shell_fs.get_display_name` is passed (if it turned into `|_| None`, `デスクトップ`
    /// would vanish and fall back to `shell:Desktop`). The breadcrumb itself is a concrete type
    /// (`BreadcrumbBar`) that needs a real HWND and cannot be swapped, so it is observed through
    /// the COMBOBOX, which receives the same result.
    #[test]
    fn refresh_address_drive_bar_shows_the_shell_display_name() {
        let fs = Arc::new(
            MockFileSystem::new(vec![]).with_display_name("shell:Desktop", "デスクトップ"),
        );
        let mut state = create_test_state_with_fs(fs);
        navigate_to(&mut state, VirtualPath::from_string("shell:Desktop"));
        let address_bar = MockAddressBar::new();
        state.ui.ui_components.address_bar = Some(Box::new(address_bar.clone()));

        StatusUiController::refresh_address_drive_bar(&mut state, true);

        assert_eq!(address_bar.path(), "デスクトップ");
    }

    /// The text written to the COMBOBOX and the location it points to are noted as a pair (#2420).
    /// A Shell display name or a section's localized name does not turn back to the original
    /// location through `from_string`, so without the note (or if it disagrees with the written
    /// text), an unchanged Enter becomes "Path not found". If the recording of the note is removed,
    /// `address_text_origin` stays `None` and this fails.
    #[test]
    fn refresh_address_drive_bar_records_the_origin_of_the_text() {
        let (mut state, address_bar, _drive_bar) = state_with_address_and_drive_bar(
            vec!["C:\\"],
            VirtualPath::from_physical(PathBuf::from("C:\\")),
        );

        let shell = VirtualPath::from_string("shell:Desktop");
        let pinned = VirtualPath::from_physical(PathBuf::from("pinned://"));
        for current in [shell, pinned] {
            navigate_to(&mut state, current.clone());
            StatusUiController::refresh_address_drive_bar(&mut state, true);

            assert_eq!(
                state.ui.ui_components.address_text_origin,
                Some((address_bar.path(), current.clone())),
                "{current:?}"
            );
        }
    }

    /// During filter mode, the whole thing is suppressed regardless of `force`, and the DriveBar
    /// sync does not run either. This pins down the current specification that the drive bar is
    /// also caught up in the suppression (the same type as #531) that keeps the current path from
    /// overwriting the check term held by the COMBOBOX.
    #[test]
    fn refresh_address_drive_bar_suppressed_in_filter_mode() {
        use crate::presentation::components::omnibar::OmnibarMode;

        let (mut state, address_bar, drive_bar) = state_with_address_and_drive_bar(
            vec!["C:\\", "D:\\"],
            VirtualPath::from_physical(PathBuf::from("C:\\")),
        );

        StatusUiController::refresh_address_drive_bar(&mut state, true);
        assert_eq!(address_bar.path(), "C:\\");
        assert_eq!(drive_bar.selected_drive(), Some("C:\\".to_string()));

        state.ui.ui_components.omnibar_mode = OmnibarMode::Filter;
        navigate_to(
            &mut state,
            VirtualPath::from_physical(PathBuf::from("D:\\work")),
        );
        StatusUiController::refresh_address_drive_bar(&mut state, true);

        assert_eq!(
            address_bar.path(),
            "C:\\",
            "the filter query must not be overwritten by the current path"
        );
        assert_eq!(
            drive_bar.selected_drive(),
            Some("C:\\".to_string()),
            "the drive bar sync sits behind the same guard, so it stays put too"
        );
    }

    // ─── Status bar information segments (#680) ─────────────────────────────────
    //
    // The selection aggregation itself (`summarize_selection`) is tested on the
    // `presentation::utils` side. Here only the choice of which segments to show is pinned down.

    /// With no selection, no filter and no disk, only the item count segment.
    #[test]
    fn build_segments_items_only_when_nothing_else() {
        let segs = build_status_segments(
            5,
            false,
            5,
            SelectionSummary::default(),
            None,
            None,
            false,
            None,
        );
        assert_eq!(segs, vec![StatusSegment::Items { visible: 5 }]);
    }

    /// While a filter is held (#1347), `HeldFilter` is shown right after the item count segment.
    #[test]
    fn build_segments_adds_held_filter_right_after_items() {
        let segs = build_status_segments(
            5,
            false,
            5,
            SelectionSummary::default(),
            None,
            None,
            false,
            Some(("*.txt", false)),
        );
        assert_eq!(
            segs[1],
            StatusSegment::HeldFilter {
                query: "*.txt".to_string(),
                scoped: false,
            }
        );
    }

    /// Even if the setting is on, if the held term does not become a mask passed to operations (no
    /// condition remains, as with `content:` alone), "applies to operations" is not shown (PR#2232
    /// review P2). Transfer and folder size run without a mask because `held_scope_mask` returns
    /// `None`, so showing only the mark would make the scope be misunderstood.
    ///
    /// Fails when: the status bar sets `scoped` from the setting value alone.
    #[test]
    fn the_scoped_mark_follows_the_mask_actually_applied_to_operations() {
        use crate::domain::config::{AppConfig, FilterConfig};
        use crate::presentation::windows::window_state::pane_test_support::FixedConfigStore;

        crate::tests::i18n::init_i18n();
        let scoped_on = || {
            Some(Arc::new(FixedConfigStore(AppConfig {
                filter: Some(FilterConfig {
                    clear_on_go_up: None,
                    hide_patterns: None,
                    held_scopes_operations: Some(true),
                }),
                ..Default::default()
            }))
                as Arc<dyn crate::domain::config::ConfigStore>)
        };

        let mut state = create_test_state();
        state.services.config_repository = scoped_on();
        state.ui.pane_manager.panes[0].active_tab_mut().held_filter =
            Some("content:foo".to_string());
        let text = StatusUiController::status_part0_text(&state).unwrap_or_default();
        assert!(
            !text.contains(&crate::fl!(
                "status-held-filter-scoped",
                query = "content:foo".to_string()
            )),
            "\"applies to operations\" must not be shown for a held term that does not become a mask: {text}"
        );
        assert!(
            text.contains(&crate::fl!(
                "status-held-filter",
                query = "content:foo".to_string()
            )),
            "the hold itself is shown: {text}"
        );

        // Contrast: for a held term that becomes a mask, the mark is shown.
        let mut state = create_test_state();
        state.services.config_repository = scoped_on();
        state.ui.pane_manager.panes[0].active_tab_mut().held_filter = Some("*.jpg".to_string());
        let text = StatusUiController::status_part0_text(&state).unwrap_or_default();
        assert!(
            text.contains(&crate::fl!(
                "status-held-filter-scoped",
                query = "*.jpg".to_string()
            )),
            "\"applies to operations\" is shown for a held term that becomes a mask: {text}"
        );
    }

    /// If the setting that also applies to operations is on, it carries `scoped: true` and goes to
    /// the key of the dedicated wording (`status-held-filter-scoped`).
    #[test]
    fn build_segments_held_filter_carries_the_scoped_flag() {
        let segs = build_status_segments(
            5,
            false,
            5,
            SelectionSummary::default(),
            None,
            None,
            false,
            Some(("*.txt", true)),
        );
        assert_eq!(
            segs[1],
            StatusSegment::HeldFilter {
                query: "*.txt".to_string(),
                scoped: true,
            }
        );
    }

    /// When nothing is held, `HeldFilter` is not shown.
    #[test]
    fn build_segments_omits_held_filter_when_none() {
        let segs = build_status_segments(
            5,
            false,
            5,
            SelectionSummary::default(),
            None,
            None,
            false,
            None,
        );
        assert!(
            !segs
                .iter()
                .any(|s| matches!(s, StatusSegment::HeldFilter { .. }))
        );
    }

    /// While filtering, the item count segment becomes "N / M".
    #[test]
    fn build_segments_uses_filtered_count() {
        let segs = build_status_segments(
            2,
            true,
            5,
            SelectionSummary::default(),
            None,
            None,
            false,
            None,
        );
        assert_eq!(
            segs[0],
            StatusSegment::ItemsFiltered {
                visible: 2,
                total: 5
            }
        );
    }

    /// A selection that includes files adds the segment with a size.
    #[test]
    fn build_segments_adds_selection_with_size() {
        let sel = SelectionSummary {
            count: 2,
            size: 2048,
            has_file: true,
        };
        let segs = build_status_segments(5, false, 5, sel, None, None, false, None);
        assert_eq!(
            segs[1],
            StatusSegment::Selection {
                count: 2,
                size: 2048
            }
        );
    }

    /// A selection of folders only adds the segment without a size.
    #[test]
    fn build_segments_adds_simple_selection_for_folders_only() {
        let sel = SelectionSummary {
            count: 3,
            size: 0,
            has_file: false,
        };
        let segs = build_status_segments(5, false, 5, sel, None, None, false, None);
        assert_eq!(segs[1], StatusSegment::SelectionSimple { count: 3 });
    }

    // ─── Which pane/tab the folder size is shown for (#39, review finding P2) ───────
    //
    // The other segments of Part 0 are all about "the active tab of the active pane", so the
    // total of another location must not be mixed in. This closes the hole where it is discarded
    // on a move but remains on a switch.

    /// Installs a scanning / calculated state, belonging to the given pane and tab.
    fn with_measurement(state: &mut WindowState, pane_index: usize, view_id: ViewId) {
        use crate::presentation::windows::window_state::FolderSizeState;
        state.ui.folder_size = Some(FolderSizeState {
            job_id: crate::application::job_manager::JobId::from_raw(1),
            pane_index,
            view_id,
            collected: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            totals: crate::application::folder_size::FolderSizeTotals {
                bytes: 4_096,
                ..Default::default()
            },
            running: false,
            mask: None,
            on_disk: false,
        });
    }

    /// It is shown while looking at the pane and tab it was started from (the baseline normal
    /// case).
    #[test]
    fn folder_size_segment_shows_for_the_originating_pane_and_tab() {
        let mut state = create_test_state();
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        with_measurement(&mut state, 0, view_id);

        assert_eq!(
            folder_size_segment(&state),
            Some((4_096, false, false, None, None))
        );
    }

    /// It is not shown once another pane is made active. This is so as not to create a mix where
    /// the item count, selection and free space are the right pane's values but only the folder
    /// size is the left pane's value. A move in another pane is deliberately not discarded (the
    /// same treatment as #1106), so unless it is stopped here it really would get mixed.
    #[test]
    fn folder_size_segment_is_hidden_while_another_pane_is_active() {
        let mut state = create_test_state();
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        with_measurement(&mut state, 0, view_id);
        push_second_pane(&mut state);
        state.ui.pane_manager.set_active_pane_index(1);

        assert_eq!(folder_size_segment(&state), None);
    }

    /// Even in the same pane, it is not shown once switched to another tab. A tab switch merely
    /// changes `active_tab_index` and does `refresh_pane` (`NavKind::Replace`), so it is not
    /// subject to the navigation side's discard.
    #[test]
    fn folder_size_segment_is_hidden_after_a_tab_switch() {
        let mut state = create_test_state();
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        with_measurement(&mut state, 0, view_id);

        let switched = state.ui.pane_manager.panes[0]
            .add_tab(VirtualPath::from_physical(PathBuf::from("C:\\")));
        state.ui.pane_manager.panes[0].set_active_tab_index(switched);
        assert_ne!(
            state.ui.pane_manager.panes[0].active_tab().view_id,
            view_id,
            "after the switch it should point to a different tab"
        );

        assert_eq!(folder_size_segment(&state), None);

        // Going back returns to being about the same location, so it is shown again (a guarantee
        // that it is hidden, not discarded).
        state.ui.pane_manager.panes[0].set_active_tab_index(0);
        assert_eq!(
            folder_size_segment(&state),
            Some((4_096, false, false, None, None))
        );
    }

    /// The folder size (#39) is shown only when it was calculated. Scanning versus result, and
    /// whether a caveat is needed, are distinguished as the segment's value — the choice of
    /// wording is decided at this single point, and if it collapses, an interrupted or incomplete
    /// result looks the same as a settled value.
    #[test]
    fn build_segments_distinguishes_folder_size_states() {
        let none = build_status_segments(
            5,
            false,
            5,
            SelectionSummary::default(),
            None,
            None,
            false,
            None,
        );
        assert!(
            !none
                .iter()
                .any(|s| matches!(s, StatusSegment::FolderSize { .. })),
            "it is not shown until a calculation has been made"
        );

        let computing = build_status_segments(
            5,
            false,
            5,
            SelectionSummary::default(),
            Some((1024, true, false, None, None)),
            None,
            false,
            None,
        );
        assert_eq!(
            computing[1],
            StatusSegment::FolderSize {
                size: 1024,
                computing: true,
                partial: false,
                mask: None,
                allocated: None,
            }
        );

        let partial = build_status_segments(
            5,
            false,
            5,
            SelectionSummary::default(),
            Some((1024, false, true, None, None)),
            None,
            false,
            None,
        );
        assert_eq!(
            partial[1],
            StatusSegment::FolderSize {
                size: 1024,
                computing: false,
                partial: true,
                mask: None,
                allocated: None,
            }
        );
    }

    /// A calculation with a mask (narrowed by the held filter's check term) gets dedicated wording
    /// that includes the mask, not the normal wording (#2229). If it were mistaken for no mask,
    /// the narrowed value would be shown under the guise of "the size of the whole folder".
    #[test]
    fn build_segments_uses_the_masked_wording_when_a_mask_was_applied() {
        crate::tests::i18n::init_i18n();
        let masked = build_status_segments(
            5,
            false,
            5,
            SelectionSummary::default(),
            Some((1024, false, false, Some("*.jpg".to_string()), None)),
            None,
            false,
            None,
        );
        assert_eq!(
            masked[1],
            StatusSegment::FolderSize {
                size: 1024,
                computing: false,
                partial: false,
                mask: Some("*.jpg".to_string()),
                allocated: None,
            }
        );

        // The expected value is also built with `fl!` (it gives the same value whether or not the
        // loader is initialized).
        let rendered = render_segment(&masked[1]);
        assert_eq!(
            rendered,
            crate::fl!(
                "status-folder-size-masked",
                size = format_size(1024),
                mask = "*.jpg".to_string()
            )
        );
        assert_ne!(
            rendered,
            render_segment(&StatusSegment::FolderSize {
                size: 1024,
                computing: false,
                partial: false,
                mask: None,
                allocated: None,
            }),
            "the masked one should be distinguished from the normal wording (status-folder-size)"
        );
    }

    /// Installs a state measured with allocation (#1481).
    fn with_on_disk_measurement(
        state: &mut WindowState,
        on_disk: bool,
        allocated: u64,
        deduped_links: usize,
        alloc_unknown: usize,
    ) {
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        with_measurement(state, 0, view_id);
        let f = state.ui.folder_size.as_mut().unwrap();
        f.on_disk = on_disk;
        f.totals.allocated = allocated;
        f.totals.deduped_links = deduped_links;
        f.totals.alloc_unknown = alloc_unknown;
    }

    /// A normal calculation (on_disk=false) gives wording identical to before, even if allocation
    /// values are in the totals.
    #[test]
    fn plain_folder_size_ignores_allocation_fields() {
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();
        with_on_disk_measurement(&mut state, false, 1_000, 2, 3);
        let seg = folder_size_segment(&state).unwrap();
        assert_eq!(seg, (4_096, false, false, None, None));
        let (size, computing, partial, mask, allocated) = seg;
        assert_eq!(
            render_segment(&StatusSegment::FolderSize {
                size,
                computing,
                partial,
                mask,
                allocated
            }),
            crate::fl!("status-folder-size", size = format_size(4_096))
        );
    }

    /// Allocation mode attaches the allocation. If the number of excluded hard links is 0, the
    /// wording has no count; otherwise it includes the count.
    #[test]
    fn on_disk_folder_size_shows_allocated_and_dedup_count() {
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();
        with_on_disk_measurement(&mut state, true, 2_048, 0, 0);
        let (size, computing, partial, mask, allocated) = folder_size_segment(&state).unwrap();
        assert_eq!(allocated, Some((2_048, 0)));
        let text = render_segment(&StatusSegment::FolderSize {
            size,
            computing,
            partial,
            mask,
            allocated,
        });
        let combined = crate::fl!(
            "folder-size-with-allocated",
            size = format_size(4_096),
            allocated = format_size(2_048)
        );
        assert_eq!(text, crate::fl!("status-folder-size", size = combined));

        with_on_disk_measurement(&mut state, true, 2_048, 5, 0);
        let (size, computing, partial, mask, allocated) = folder_size_segment(&state).unwrap();
        assert_eq!(allocated, Some((2_048, 5)));
        let text = render_segment(&StatusSegment::FolderSize {
            size,
            computing,
            partial,
            mask,
            allocated,
        });
        let combined = crate::fl!(
            "folder-size-with-allocated-dedup",
            size = format_size(4_096),
            allocated = format_size(2_048),
            links = 5usize
        );
        assert_eq!(text, crate::fl!("status-folder-size", size = combined));
    }

    /// Entries whose allocation could not be taken and were substituted (alloc_unknown) are a
    /// reason for the caveat only in allocation mode.
    #[test]
    fn alloc_unknown_makes_only_the_on_disk_result_partial() {
        let mut state = create_test_state();
        with_on_disk_measurement(&mut state, true, 2_048, 0, 1);
        assert!(!state.ui.folder_size.as_ref().unwrap().totals.is_partial());
        assert!(folder_size_segment(&state).unwrap().2);

        with_on_disk_measurement(&mut state, false, 2_048, 0, 1);
        assert!(!folder_size_segment(&state).unwrap().2);
    }

    /// The folder size is placed after the selection segment and before the disk capacity (#39).
    /// The order is "item count → selection → calculation result → free space", and it matters
    /// that it sits next to the selection's total size (files only).
    #[test]
    fn build_segments_places_folder_size_between_selection_and_disk() {
        let sel = SelectionSummary {
            count: 2,
            size: 2048,
            has_file: true,
        };
        let segs = build_status_segments(
            5,
            false,
            5,
            sel,
            Some((4096, false, false, None, None)),
            Some((1, 2)),
            false,
            None,
        );

        assert!(matches!(segs[0], StatusSegment::Items { .. }));
        assert!(matches!(segs[1], StatusSegment::Selection { .. }));
        assert!(matches!(segs[2], StatusSegment::FolderSize { .. }));
        assert!(matches!(segs[3], StatusSegment::Disk { .. }));
    }

    /// The continuous path sync (#1432) segment is shown only while on.
    #[test]
    fn nav_sync_segment_only_when_on() {
        let mut on = vec![StatusSegment::AutoUpdatePaused];
        push_nav_sync_segment(&mut on, true);
        assert_eq!(on.last(), Some(&StatusSegment::NavSync));

        let mut off = vec![StatusSegment::AutoUpdatePaused];
        push_nav_sync_segment(&mut off, false);
        assert!(!off.contains(&StatusSegment::NavSync));
    }

    /// The tree selection lock (#1898) segment is shown only while locked.
    #[test]
    fn tree_lock_segment_only_when_locked() {
        let mut on = vec![StatusSegment::AutoUpdatePaused];
        push_tree_lock_segment(&mut on, true);
        assert_eq!(on.last(), Some(&StatusSegment::TreeLocked));

        let mut off = vec![StatusSegment::AutoUpdatePaused];
        push_tree_lock_segment(&mut off, false);
        assert!(!off.contains(&StatusSegment::TreeLocked));
    }

    /// The disk capacity is appended at the end only when it could be obtained, and is not shown
    /// for None (hidden on an unsupported FS).
    #[test]
    fn build_segments_disk_only_when_available() {
        let with = build_status_segments(
            5,
            false,
            5,
            SelectionSummary::default(),
            None,
            Some((100, 200)),
            false,
            None,
        );
        assert_eq!(
            with.last(),
            Some(&StatusSegment::Disk {
                free: 100,
                total: 200
            })
        );

        let without = build_status_segments(
            5,
            false,
            5,
            SelectionSummary::default(),
            None,
            None,
            false,
            None,
        );
        assert!(
            !without
                .iter()
                .any(|s| matches!(s, StatusSegment::Disk { .. }))
        );
    }

    // ─── Making the disk free space asynchronous (#1192) ────────────────────────

    /// Even on a local drive, `refresh_disk_space` **does not fill in the value on the spot**.
    ///
    /// This is the heart of this Issue. With an implementation that calls `GetDiskFreeSpaceExW`
    /// synchronously, on a local fixed disk (measured 0ms) the value is already in by the time it
    /// returns, so this would be `Some`. Conversely, this assertion directly pins down that "the UI
    /// thread does not make the query" (the route that freezes for 5.8 seconds on a cold mapped
    /// network drive, made detectable even on a fast drive).
    #[test]
    fn refresh_disk_space_does_not_query_on_the_ui_thread() {
        let mut state = create_test_state();
        navigate_to(
            &mut state,
            VirtualPath::from_physical(PathBuf::from("C:\\")),
        );

        StatusUiController::refresh_disk_space(&mut state);

        assert_eq!(
            state.ui.disk_space.value, None,
            "the capacity is being queried on the UI thread (the result came in synchronously)"
        );
    }

    /// The result of the background query lands on the display only when it matches the current
    /// path.
    #[test]
    fn probe_result_lands_on_the_status_bar_when_we_are_still_there() {
        let mut state = create_test_state();
        navigate_to(
            &mut state,
            VirtualPath::from_physical(PathBuf::from("C:\\")),
        );
        StatusUiController::refresh_disk_space(&mut state);

        StatusUiController::handle_disk_space_probed(
            &mut state,
            PathBuf::from("C:\\"),
            Some((100, 200)),
        );

        assert_eq!(state.ui.disk_space.value, Some((100, 200)));
    }

    /// If the user moved to another drive during the query, the late-returning result is
    /// discarded. On a drive in the 5.8-second class, "by the time it returns I am somewhere else"
    /// happens routinely.
    #[test]
    fn probe_result_is_discarded_after_moving_to_another_drive() {
        let mut state = create_test_state();
        navigate_to(
            &mut state,
            VirtualPath::from_physical(PathBuf::from("L:\\work")),
        );
        StatusUiController::refresh_disk_space(&mut state);

        navigate_to(
            &mut state,
            VirtualPath::from_physical(PathBuf::from("C:\\")),
        );
        StatusUiController::handle_disk_space_probed(
            &mut state,
            PathBuf::from("L:\\work"),
            Some((100, 200)),
        );

        assert_eq!(
            state.ui.disk_space.value, None,
            "the capacity of a location the user is no longer at is being displayed"
        );
    }

    /// A result that arrives late during an incremental search does not erase Part 0's query
    /// display.
    ///
    /// `is_searching` stays true until the reset timer or the end key. On a drive in the 5.8-second
    /// class, "the result arrives a few seconds after navigation" = it cuts in right while the
    /// user is typing. The value is taken in, and even when redrawn, Part 0's composition returns
    /// the search display (#2315 replaced the "do not redraw" restraint with a priority order on
    /// the composition side).
    #[test]
    fn a_late_probe_does_not_overwrite_the_incremental_search_query() {
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();
        navigate_to(
            &mut state,
            VirtualPath::from_physical(PathBuf::from("C:\\")),
        );
        StatusUiController::refresh_disk_space(&mut state);
        start_searching(&mut state, "a");

        StatusUiController::handle_disk_space_probed(
            &mut state,
            PathBuf::from("C:\\"),
            Some((100, 200)),
        );
        assert_eq!(
            state.ui.disk_space.value,
            Some((100, 200)),
            "the value is taken in even during a search"
        );
        assert_eq!(
            StatusUiController::status_part0_text(&state),
            Some(crate::fl!("status-search", query = "a".to_string())),
            "the query display vanished on re-composition from the late-arriving result"
        );
    }

    /// Puts it into the searching state (set up the same way as `start_search`; the timer is not
    /// armed).
    fn start_searching(state: &mut WindowState, query: &str) {
        state.ui.search_state.is_searching = true;
        state.ui.search_state.set_query(query, None);
    }

    /// During a search, Part 0 becomes the search display (#2315).
    ///
    /// Part 0 is also rewritten by `update_status_info` from a selection change notification
    /// (`ILVN_COMMAND_TARGET_CHANGED`; the list view sends selection changes together at the exit
    /// of the next `WM_PAINT`, so it arrives **after** the search has written `Search: a`), an
    /// asynchronous completion and a language change. If the composition did not look at whether a
    /// search is in progress, the query display would vanish into the item count display only for
    /// a search whose cursor moved to a matching item.
    #[test]
    fn part0_shows_the_search_query_while_searching() {
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();
        start_searching(&mut state, "a");
        assert_eq!(
            StatusUiController::status_part0_text(&state),
            Some(crate::fl!("status-search", query = "a".to_string())),
            "Part 0's composition returns the item count display although a search is in progress"
        );
    }

    /// While the match mode or marked search is temporarily switched, a tag saying so is attached
    /// (kept even after moving #2293's display into the composition).
    #[test]
    fn part0_search_display_carries_mode_tags() {
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();
        start_searching(&mut state, "kes");
        state.ui.search_state.toggle_match_mode();
        state.ui.search_state.set_marked_only(true);

        let tags = [
            crate::fl!("status-search-tag-substring"),
            crate::fl!("status-search-tag-marked"),
        ]
        .join(&crate::fl!("status-search-tag-separator"));
        assert_eq!(
            StatusUiController::status_part0_text(&state),
            Some(crate::fl!(
                "status-search-tagged",
                tags = tags,
                query = "kes".to_string()
            )),
        );
    }

    /// During a search, the search display takes priority over the processing count. The
    /// completion of a background job also rewrites Part 0 through `update_status_bar`, so if the
    /// processing count won here, the query being typed would vanish.
    #[test]
    fn part0_search_display_wins_over_processing() {
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();
        state.ui.processing_tasks_count = 2;
        start_searching(&mut state, "a");
        assert_eq!(
            StatusUiController::status_part0_text(&state),
            Some(crate::fl!("status-search", query = "a".to_string())),
        );
    }

    /// `end_search` itself rewrites Part 0 back to the item count display (#2315).
    ///
    /// What is looked at is not the composition result but **the write** (`take_last_part0_write`).
    /// The composition looks only at `is_searching`, so even if `update_status_info` were removed
    /// from `end_search`, a test of the composition alone would stay green, and the query display
    /// would remain on exit routes that do not rewrite it themselves, such as launching the
    /// Omnibar (`/`, `:`).
    #[test]
    fn end_search_rewrites_part0_back_to_counts() {
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();
        start_searching(&mut state, "a");
        let _ = super::take_last_part0_write();
        super::super::SearchController::end_search(
            &mut state,
            windows::Win32::Foundation::HWND::default(),
        );
        let written = super::take_last_part0_write()
            .expect("end_search did not rewrite Part 0 (the search display remains)");
        assert!(
            !written.is_empty() && written != crate::fl!("status-search", query = "a".to_string()),
            "the search display was written although the search ended: {written:?}"
        );
    }

    /// Waiting for the second stroke of a two-stroke sequence (#1351) is shown in Part 0 and takes
    /// priority over the processing count. It has no timeout, so unless the fact that it is
    /// waiting is visible, it is unclear what the next keystroke will do.
    #[test]
    fn part0_shows_the_pending_prefix_over_processing() {
        use crate::presentation::keyboard::binding::{Chord, Scope};
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();
        state.ui.processing_tasks_count = 2;
        let x = Chord {
            key: b'X' as u16,
            ctrl: false,
            shift: false,
            alt: false,
        };
        super::super::KeyPrefixController::begin(&state, x, Scope::List);
        let expected = crate::fl!("status-key-prefix-pending", keys = "X".to_string());
        assert_eq!(
            StatusUiController::status_part0_text(&state),
            Some(expected.clone())
        );
        assert_eq!(
            super::take_last_part0_write(),
            Some(expected),
            "begin did not write Part 0"
        );
    }

    /// The cancellation itself rewrites Part 0 (#1351). The cancellation is also called from
    /// routes that do not rewrite Part 0, such as `WM_ACTIVATE` and focus gain, so leaving it to
    /// the caller's cleanup would leave the display behind.
    #[test]
    fn cancelling_the_prefix_rewrites_part0() {
        use crate::presentation::keyboard::binding::{Chord, Scope};
        crate::tests::i18n::init_i18n();
        let state = create_test_state();
        let x = Chord {
            key: b'X' as u16,
            ctrl: false,
            shift: false,
            alt: false,
        };
        super::super::KeyPrefixController::begin(&state, x, Scope::List);
        let _ = super::take_last_part0_write();
        super::super::KeyPrefixController::cancel(&state);
        let written = super::take_last_part0_write().expect("cancel did not rewrite Part 0");
        assert_ne!(
            written,
            crate::fl!("status-key-prefix-pending", keys = "X".to_string())
        );
        // A cancellation while not waiting does not write (Part 0 is not rewritten by the cancel
        // check on every keystroke).
        super::super::KeyPrefixController::cancel(&state);
        assert_eq!(super::take_last_part0_write(), None);
    }

    /// #3001: every command row of the "…" carries the glyph of its bar button, enabled or
    /// disabled, and the separators stay where they were. Fails if the overflow falls back to
    /// text-only rows (the miss #677 left behind), or picks a picture other than the bar's.
    #[test]
    fn overflow_rows_carry_the_bar_glyph() {
        use crate::presentation::command_registry;
        use crate::presentation::components::menu;
        use crate::presentation::components::menu_builder::MenuBuilder;
        use crate::presentation::components::popup_menu::PopupItemKind;
        use crate::presentation::components::toolbar::commands::OverflowItem;
        use crate::presentation::glyph_icon::{self, glyph};

        // A custom icon (#2607) goes through the same `u16` as a font glyph; include one so the
        // row is pinned to the bar's picture even where the font has nothing.
        let custom = command_registry::COMMANDS
            .iter()
            .find(|c| c.glyph.is_some_and(glyph_icon::is_custom))
            .expect("a command with a custom icon exists");
        let items = [
            OverflowItem::Command {
                id: menu::IDM_FILE_PROPERTIES,
                enabled: true,
            },
            OverflowItem::Separator,
            OverflowItem::Command {
                id: custom.id,
                enabled: false,
            },
            OverflowItem::Command {
                id: menu::USER_ALIAS_CMD_FIRST,
                enabled: true,
            },
        ];
        let expected = [
            Some((menu::IDM_FILE_PROPERTIES, glyph::PROPERTIES, true)),
            None,
            Some((custom.id, custom.glyph.unwrap(), false)),
            Some((menu::USER_ALIAS_CMD_FIRST, glyph::TERMINAL, true)),
        ];

        let builder = append_overflow_items(
            MenuBuilder::new_popup().expect("the HMENU can be allocated"),
            &items,
        );
        let model = builder.items();
        assert_eq!(model.len(), expected.len(), "row count");
        for (index, (row, want)) in model.iter().zip(expected).enumerate() {
            match want {
                None => assert!(
                    matches!(row.kind, PopupItemKind::Separator),
                    "row {index}: separator"
                ),
                Some((id, want_glyph, enabled)) => {
                    assert!(
                        matches!(row.kind, PopupItemKind::Command { id: got } if got == id),
                        "row {index}: id"
                    );
                    assert_eq!(row.glyph, Some(want_glyph), "row {index}: glyph");
                    assert_eq!(row.enabled, enabled, "row {index}: availability");
                }
            }
        }

        let h_menu = builder.h_menu;
        drop(builder);
        // SAFETY: Destroy the HMENU created above, since it is not referenced afterwards.
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyMenu(h_menu);
        }
    }
}
