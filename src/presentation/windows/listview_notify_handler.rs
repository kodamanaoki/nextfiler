//! Handles the custom notifications (`ILVN_*`) that the unified owner-draw view [`ItemListView`]
//! sends to its parent.
//!
//! In place of the native ListView's `LVN_*` / `NM_*` notifications, `ItemListView` sends its own
//! codes (such as [`ILVN_SCROLL_BEGIN`]) in `WM_NOTIFY`. This handler branches on the following 16
//! codes, and passes everything else (tree-only codes such as `ILVN_EXPAND_NEEDED`) through by
//! returning `None`:
//!
//! - Visible-range role resolution: `ILVN_SCROLL_BEGIN` (pause) / `ILVN_SCROLL_END` (resume) /
//!   `ILVN_VIEWPORT_CHANGED` (update)
//! - Navigation: `ILVN_ITEM_ACTIVATED` (enter a folder / execute) / `ILVN_BACKSPACE` (move up /
//!   search) / `ILVN_SPRING_NAVIGATE` (entering a folder by dwelling during a drag, #902) /
//!   `ILVN_MIDDLE_CLICK` (middle click opens the folder in a background new tab, #1418) /
//!   `ILVN_BLANK_DBLCLK` (double click on blank space goes to the parent folder, #1506; enabled by
//!   a setting)
//! - Pane / selection: `ILVN_GOT_FOCUS` (switch the active pane) / `ILVN_COMMAND_TARGET_CHANGED`
//!   (command availability, status bar, and preview follow along)
//! - File list operations: `ILVN_DROP` (submitting the transfer of an internal D&D, #587) /
//!   `ILVN_HEADER_CLICK` (sort, #540) / `ILVN_COLUMN_RESIZED` (saving column widths, #834) /
//!   `ILVN_RENAME_COMMIT` (inline rename, #899) / `ILVN_ICON_SIZE_CHANGED` (the display ladder
//!   by Ctrl+wheel, #883) / `ILVN_GROUP_CHANGED` (collapsing a group, #880)
//!
//! [`ItemListView`]: crate::presentation::itemviews::item_list_view::ItemListView

use crate::domain::virtual_path::VirtualPath;
use crate::presentation::constants::id;
use crate::presentation::itemviews::item_list_view::{
    ILVN_BACKSPACE, ILVN_BLANK_DBLCLK, ILVN_COLUMN_RESIZED, ILVN_COMMAND_TARGET_CHANGED, ILVN_DROP,
    ILVN_GOT_FOCUS, ILVN_GROUP_CHANGED, ILVN_HEADER_CLICK, ILVN_ICON_SIZE_CHANGED,
    ILVN_ITEM_ACTIVATED, ILVN_LEFT_ARROW, ILVN_MIDDLE_CLICK, ILVN_RENAME_COMMIT, ILVN_RIGHT_ARROW,
    ILVN_SCROLL_BEGIN, ILVN_SCROLL_END, ILVN_SPRING_NAVIGATE, ILVN_TIP_THUMBNAIL_WANTED,
    ILVN_VIEWPORT_CHANGED,
};
use crate::presentation::keyboard::KeyboardHandler;
use crate::presentation::panels::PanelHost;
use crate::presentation::windows::window_state::{
    DirectoryListingController, NavigationController, RolesController, StatusUiController,
    ViewSettingsController,
};
use crate::presentation::windows::window_state::{
    PendingInlineEdit, SearchController, WindowState,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT};
use windows::Win32::UI::Controls::NMHDR;

/// Derives the pane number from the notification source control ID (`idFrom`).
fn pane_index_from_id(id_from: i32) -> Option<usize> {
    if id_from == id::LIST_VIEW {
        Some(0)
    } else if id_from == id::LIST_VIEW_2 {
        Some(1)
    } else {
        None
    }
}

/// # Safety
///
/// This function is unsafe because it handles Win32 notifications and raw pointer operations.
pub unsafe fn handle(
    state: &mut WindowState,
    window: HWND,
    lparam: LPARAM,
    _nmhdr: *const NMHDR,
    code: u32,
) -> Option<LRESULT> {
    let nmhdr = lparam.0 as *const NMHDR;
    if nmhdr.is_null() {
        return None;
    }
    let id_from = unsafe { (*nmhdr).idFrom } as i32;
    let pane_index = pane_index_from_id(id_from)?;

    match code {
        ILVN_SCROLL_BEGIN => {
            RolesController::pause_roles_for_active_tab(state, pane_index);
            Some(LRESULT(0))
        }
        ILVN_SCROLL_END => {
            RolesController::resume_roles_for_active_tab(state, pane_index);
            Some(LRESULT(0))
        }
        ILVN_VIEWPORT_CHANGED => {
            RolesController::update_roles_viewport_for_active_tab(state, pane_index);
            Some(LRESULT(0))
        }
        ILVN_GROUP_CHANGED => {
            // Collapsing/expanding a group header changed the visible set and the display order
            // (#880). With `update_viewport` alone, `entry.items` would stay in the old order and
            // the visible index would drift from the resolution targets, so the visible set is
            // rebuilt and then submitted again.
            RolesController::resync_role_items_for_pane(state, pane_index);
            Some(LRESULT(0))
        }
        ILVN_GOT_FOCUS => {
            handle_got_focus(state, window, pane_index, unsafe { (*nmhdr).hwndFrom });
            Some(LRESULT(0))
        }
        ILVN_COMMAND_TARGET_CHANGED => {
            // This also arrives on a selection change in an inactive pane, but the availability
            // and the selection summary are decided by looking only at the active pane
            // (`command_context` / `update_status_info`), so recomputing as is is fine.
            StatusUiController::update_command_states(state);
            // The selection changed, so make the status bar's "M selected (size)" follow (#680).
            // It uses the lightweight route that updates only Part 0, and does not run the cloud
            // icons' authentication query.
            StatusUiController::update_status_info(state);
            // The selection (focus) changed, so if the preview is shown, make it follow (#795).
            crate::presentation::windows::window_state::PreviewController::update_for_selection(
                state, pane_index,
            );
            Some(LRESULT(0))
        }
        ILVN_ITEM_ACTIVATED => {
            handle_item_activated(state, window, pane_index);
            Some(LRESULT(0))
        }
        ILVN_MIDDLE_CLICK => {
            handle_middle_click(state, window, pane_index);
            Some(LRESULT(0))
        }
        ILVN_BLANK_DBLCLK => {
            handle_blank_dblclick(state, window, pane_index);
            Some(LRESULT(0))
        }
        ILVN_BACKSPACE => {
            handle_backspace(state, window, pane_index);
            Some(LRESULT(0))
        }
        ILVN_LEFT_ARROW => {
            handle_side_arrow(state, window, pane_index, true);
            Some(LRESULT(0))
        }
        ILVN_RIGHT_ARROW => {
            handle_side_arrow(state, window, pane_index, false);
            Some(LRESULT(0))
        }
        ILVN_DROP => Some(LRESULT(handle_drop(state, window, pane_index) as isize)),
        ILVN_HEADER_CLICK => {
            handle_header_click(state, pane_index);
            Some(LRESULT(0))
        }
        ILVN_COLUMN_RESIZED => {
            handle_column_resized(state, pane_index);
            Some(LRESULT(0))
        }
        ILVN_ICON_SIZE_CHANGED => {
            handle_icon_size_changed(state, pane_index);
            Some(LRESULT(0))
        }
        ILVN_RENAME_COMMIT => {
            handle_rename_commit(state, window, pane_index);
            Some(LRESULT(0))
        }
        ILVN_SPRING_NAVIGATE => {
            handle_spring_navigate(state, window, pane_index);
            Some(LRESULT(0))
        }
        ILVN_TIP_THUMBNAIL_WANTED => {
            // The thumbnail attached to the info chip (#1435). The view has no means of
            // submitting a job.
            RolesController::request_tip_thumbnail(state, pane_index);
            Some(LRESULT(0))
        }
        _ => None,
    }
}

/// The commit of an inline rename (#899) (`ILVN_RENAME_COMMIT`). Takes `(display index, new
/// name)` from the view of the notification source pane and sends it to the same rename job
/// submission (including Undo registration) as the dialog route.
///
/// When committed with `Tab` / `Shift+Tab` (#1453), the view also attaches the display index of
/// the neighboring row. It is **not opened on the spot** but queued in the tab's pending value —
/// when the submitted rename lands, the re-enumeration / watch diff rebuilds the model and would
/// fold the edit that was opened first. It is opened by
/// [`FileOperationController::try_begin_pending_inline_rename`] at the point where the file list
/// has settled, the same route as new creation (#884).
///
/// A display index points to a different row across a re-enumeration, so it is resolved **here**
/// to a name and a real-entity path before being queued. The path is noted as well because a
/// cross-source aggregated list (`search://` / tags) can have rows of the same name side by side.
fn handle_rename_commit(state: &mut WindowState, window: HWND, pane_index: usize) {
    let Some((index, new_name, advance)) = ({
        let lv = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .list_view
            .as_ref();
        // The neighboring row is taken in **the same borrow** as the committed content. If it were
        // missed here, it would stay until the next commit and an edit would open after an
        // unrelated rename.
        lv.and_then(|lv| {
            lv.take_pending_rename().map(|(index, name)| {
                let advance = lv
                    .take_pending_advance()
                    .and_then(|next| lv.item_at(next))
                    .map(|item| PendingInlineEdit::by_item(item.name, item.path));
                (index, name, advance)
            })
        })
    }) else {
        return;
    };
    let submitted =
        crate::presentation::windows::window_state::FileOperationController::commit_inline_rename(
            state, window, pane_index, index, new_name,
        );
    // When the submission failed, no re-enumeration happens. If it stayed queued, a
    // re-enumeration that ran later for an unrelated reason (watch diff, manual refresh, tab
    // return) would unexpectedly start the in-place edit.
    if let (true, Some(next)) = (submitted, advance) {
        state.ui.pane_manager.panes[pane_index]
            .active_tab_mut()
            .pending_inline_rename = Some(next);
    }
}

/// The commit of a column width change by dragging a column header (`ILVN_COLUMN_RESIZED`,
/// #834). Takes the committed column width map (column config key → 96dpi logical px) from the
/// view of the notification source pane, and saves it immediately to the active folder's
/// `ViewProperties.column_widths` (the #478 route).
///
/// It is `pub(crate)` because it is also called from the auto-fit (#1499) menu route. That route
/// does not go through the view's `WM_NOTIFY` — sending a synchronous notification to the parent
/// while the modal menu is being cleaned up with `WindowState` still borrowed re-enters (#1725),
/// so only the taking is called directly.
pub(crate) fn handle_column_resized(state: &mut WindowState, pane_index: usize) {
    let Some(widths) = ({
        let tab = state.ui.pane_manager.panes[pane_index].active_tab();
        tab.list_view
            .as_ref()
            .and_then(|lv| lv.take_pending_column_widths())
    }) else {
        return;
    };
    DirectoryListingController::persist_column_widths_for_pane(state, pane_index, widths);
}

/// The display ladder change by Ctrl+wheel (`ILVN_ICON_SIZE_CHANGED`, #883). Takes the committed
/// `(display mode, icon size)` from the view of the notification source pane, and merges it into
/// the same post-processing as the menu route ([`ViewSettingsController::set_display_ladder`]).
///
/// The view side has already updated the geometry and the thumbnail LRU, so it is passed with
/// `already_applied = true`. What remains is updating the resolution gate, resubmitting roles at
/// the new size, and saving to `ViewProperties`; these are not written per entry point but are
/// always consolidated in this one place.
///
/// The target is **the notification source pane** (`pane_index`), not the active pane. In practice
/// the wheel reaches the focused view, and acquiring focus also switches the active pane, so the
/// two usually coincide, but assuming they coincide would leave a half-done state when they do not:
/// "the view is at the new ladder step, but the save and resubmission go to a different pane".
fn handle_icon_size_changed(state: &mut WindowState, pane_index: usize) {
    let Some((mode, size)) = ({
        let tab = state.ui.pane_manager.panes[pane_index].active_tab();
        tab.list_view
            .as_ref()
            .and_then(|lv| lv.take_pending_icon_size())
    }) else {
        return;
    };
    ViewSettingsController::set_display_ladder(state, pane_index, mode, size, true);
}

/// A column header click (`ILVN_HEADER_CLICK`, #540 Phase 2). Takes the committed sort request
/// `SortSpec` from the view of the notification source pane, and passes it to the same entry
/// point as the sort command (#1480), [`ViewSettingsController::request_sort`] (the dispatch
/// between synchronous and background according to the item count is done there).
fn handle_header_click(state: &mut WindowState, pane_index: usize) {
    let Some(spec) = state.ui.pane_manager.panes[pane_index]
        .active_tab()
        .list_view
        .as_ref()
        .and_then(|lv| lv.take_pending_sort())
    else {
        return;
    };
    ViewSettingsController::request_sort(state, pane_index, spec);
}

/// The drop commit of an internal D&D (#587) (`ILVN_DROP`). Takes the commit information from
/// the view of the notification source pane and submits the transfer.
///
/// The return value becomes the LRESULT of `ILVN_DROP` (1 = accepted). The drag source view uses
/// it for cleaning up the noted marks (#2463).
fn handle_drop(state: &mut WindowState, window: HWND, pane_index: usize) -> bool {
    let Some(drop) = state.ui.pane_manager.panes[pane_index]
        .active_tab()
        .list_view
        .as_ref()
        .and_then(|lv| lv.take_pending_drop())
    else {
        return false;
    };
    crate::presentation::windows::window_state::FileOperationController::handle_internal_drop(
        state, window, drop,
    )
}

/// Focus acquisition (`ILVN_GOT_FOCUS`): switches the active pane and updates the focus tracking.
/// Equivalent to the native ListView's `NM_SETFOCUS` + `NM_CLICK` (making the pane active).
fn handle_got_focus(state: &mut WindowState, window: HWND, pane_index: usize, hwnd_from: HWND) {
    // Waiting for the 2nd key of a two-stroke sequence (#1351) is not carried over to the view
    // that gained focus.
    crate::presentation::windows::window_state::KeyPrefixController::cancel(state);
    state.ui.pane_manager.set_active_pane_index(pane_index);
    state.ui.layout_state.last_focused_pane =
        crate::presentation::windows::window_state::FocusedPane::ListView;
    state.ui.last_focused_hwnd = Some(hwnd_from);
    // Switching panes is also a change of the active URL. Notify all Panels (address bar / tree).
    // This flows through to `update_status_bar`, so the command bar's button availability (#677)
    // follows here as well (the tree side has no such route, so it updates explicitly).
    PanelHost::url_changed(state, window);
    // When pane focus moves from A to B, B's selection summary does not change and
    // `ILVN_COMMAND_TARGET_CHANGED` is not emitted, so the focus acquisition route also updates
    // the preview with the selection of the new active pane (#795).
    crate::presentation::windows::window_state::PreviewController::update_for_selection(
        state, pane_index,
    );
}

/// The kind of synthetic listing of a pseudo root. An item's `path` cannot be resolved by a
/// `join` with the current path, and a dedicated route per kind is needed (including the
/// sign-in confirmation for a service that is not signed in).
///
/// The single source that lets activation (double click / Enter) and the spring transition
/// (#902) share the same determination. The spring side only does "nothing if `Some(_)`", so even
/// when a kind is added it never falls into a route that shows a modal during a drag.
enum SyntheticListing {
    /// The OneDrive top node (`onedrive-root://`, #608).
    OneDriveRoot,
    /// The SharePoint top / site node (`sharepoint-root://` / `sharepoint-site://`, #609).
    SharePoint,
    /// The Pinned section (`pinned://`, #657).
    Pinned,
    /// The cloud section (`cloud://`, #656).
    Cloud,
    /// The Tags section (`tag://`, #1318). The children are the aggregate locations of each tag
    /// (`tag://{id}`), and cannot be assembled with a `join` onto the current path (it would
    /// string the display names together).
    Tags,
}

/// The kind of synthetic listing if the current path of pane `pane_index` is one of a pseudo
/// root.
fn synthetic_listing(state: &WindowState, pane_index: usize) -> Option<SyntheticListing> {
    let current = state.ui.pane_manager.panes[pane_index]
        .active_tab()
        .navigator
        .get_current_path();
    if matches!(
        current,
        VirtualPath::Physical(p)
            if p.to_string_lossy()
                == crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH
    ) {
        return Some(SyntheticListing::OneDriveRoot);
    }
    if matches!(
        current,
        VirtualPath::Physical(p)
            if {
                let s = p.to_string_lossy();
                s == crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_ROOT_PATH
                    || s.starts_with(
                        crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_SITE_PREFIX,
                    )
            }
    ) {
        return Some(SyntheticListing::SharePoint);
    }
    if crate::presentation::utils::is_pinned_root(current) {
        return Some(SyntheticListing::Pinned);
    }
    if crate::presentation::utils::is_cloud_root(current) {
        return Some(SyntheticListing::Cloud);
    }
    if crate::presentation::utils::is_tag_root(current) {
        return Some(SyntheticListing::Tags);
    }
    None
}

/// Enters an ordinary (non-pseudo-root) directory item. The common route of activation and the
/// spring transition (#902).
///
/// A row of search results (`search://`) uses the row's own location, a shell path (`::{...}`) /
/// absolute path is used as is, an ID-based cloud (GDrive/Box) uses the file_id chain, and
/// anything else is joined by display name. The derivation rule is consolidated on the
/// `VirtualPath` side (the single source for getting the same key as the scan of applying to a
/// whole subtree, #485). Drawing, history registration, and tree sync are consolidated in
/// `handle_list_dir_complete`.
///
/// `drive_entry` is whether to apply the drive memory (#1350) when the row points to a drive
/// root. It is `true` for activation and `false` for the spring transition — what opens by
/// dwelling during a drag is an operation of looking for a drop target, and opening a folder
/// other than the place the row points to (the root) would mix up the drop target.
fn navigate_into_directory_item(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    item: &crate::domain::FileItem,
    drive_entry: bool,
) {
    let current = state.ui.pane_manager.panes[pane_index]
        .active_tab()
        .navigator
        .get_current_path();
    let target_path = current.child_for_listing_item(&item.path.to_string_lossy(), &item.name);
    // When a row of the drive list (`drives://`) points to the drive root itself, it is entry
    // into the drive (#1350). The destination is swapped depending on whether a remembered
    // destination exists. Other ordinary child folders are as before.
    if drive_entry
        && NavigationController::drive_memory_key(&target_path).is_some()
        && target_path.is_root_location()
    {
        NavigationController::navigate_to_drive(state, window, pane_index, target_path);
    } else {
        NavigationController::navigate_to_path(
            state,
            window,
            pane_index,
            target_path,
            Some(String::new()),
        );
    }
}

/// The spring transition by dwelling during a drag (`ILVN_SPRING_NAVIGATE`, #902). Takes the
/// display index of the destination from the view of the notification source pane and sends it
/// to the same folder-entry route as a double click.
///
/// It differs from activation ([`handle_item_activated`]) in 3 points:
///
/// - **It does not switch the active pane.** A drag with a selection-derived source (#597 /
///   manual internal D&D) reads the active pane's selection as the source at drop time, so
///   switching here would transfer the selection of a different pane.
/// - **It does not spring under a pseudo root or in search results.** The former has a route that
///   falls to a sign-in confirmation (a modal) for a service that is not signed in, and showing
///   a modal during a drag jams the operation. The latter is a location with no real entity, and
///   leaving the search during a drag would be a big surprise.
/// - **It freezes the drag source before the transition**
///   ([`FileOperationController::freeze_drag_source`]). The transition rebuilds this pane's file
///   list and selection, so without freezing, the selection-derived source would be lost.
fn handle_spring_navigate(state: &mut WindowState, window: HWND, pane_index: usize) {
    let Some(index) = state.ui.pane_manager.panes[pane_index]
        .active_tab()
        .list_view
        .as_ref()
        .and_then(|lv| lv.take_pending_spring())
    else {
        return;
    };
    // Do not spring on a list that has no real entity (search results #482 / tag aggregation
    // #1318 / a pseudo root's synthetic listing).
    if state.ui.pane_manager.panes[pane_index]
        .get_current_path()
        .is_synthetic_view()
        || synthetic_listing(state, pane_index).is_some()
    {
        return;
    }
    let Some(item) = state.ui.pane_manager.panes[pane_index]
        .active_tab()
        .list_view
        .as_ref()
        .and_then(|lv| lv.item_at(index))
    else {
        return;
    };
    // Freeze the drag source before the transition rebuilds the file list and selection.
    crate::presentation::windows::window_state::FileOperationController::freeze_drag_source(state);
    match item.file_type {
        crate::domain::FileType::ParentDir => {
            // Always move even while a filter is active (#1442). If this fell to the side of
            // clearing it, the only way to go back up without aborting the drag would disappear.
            NavigationController::navigate_go_up_ignoring_filter(state, window, pane_index);
        }
        crate::domain::FileType::Directory => {
            navigate_into_directory_item(state, window, pane_index, &item, false);
        }
        // The view side makes only `is_dir` rows candidates, so this is never reached.
        _ => {}
    }
}

/// Middle click (`ILVN_MIDDLE_CLICK`, #1418). Opens the folder under the cursor in a background
/// new tab of **that pane**.
///
/// The rule that narrows the target consults [`synthetic_listing`], the same as the spring
/// transition ([`handle_spring_navigate`]). The items of a pseudo root's synthetic listing
/// (`cloud://` / `pinned://` / the top of OneDrive / SharePoint) cannot have their item paths
/// resolved with an ordinary join, and there is a route that falls to a sign-in confirmation
/// modal if not signed in — a modal popping out of an operation that is supposed not to change
/// the visible place would be a big surprise. In search results (#482) an item has a real
/// location and `child_for_listing_item` uses it as is, so a found folder can be made a new tab
/// as it is.
///
/// **It does not switch the active pane** (the same as the spring transition). A middle click is
/// an operation that does not change the visible place, so it would be surprising if middle
/// clicking the opposite pane once moved the target of later commands. The tab is added to the
/// pane that was middle-clicked, so the target cannot be mixed up either.
fn handle_middle_click(state: &mut WindowState, window: HWND, pane_index: usize) {
    let Some(index) = state.ui.pane_manager.panes[pane_index]
        .active_tab()
        .list_view
        .as_ref()
        .and_then(|lv| lv.take_pending_middle_click())
    else {
        return;
    };
    let Some(target) = new_tab_target_at(state, pane_index, index) else {
        return;
    };
    unsafe {
        crate::presentation::keyboard::tab_ops::open_path_in_background_tab(
            state, window, pane_index, target,
        );
    }
}

/// Resolves the row at display `index` of the file list as the target of "Open in New Tab"
/// (#1418). `None` if it cannot be opened.
///
/// **The middle click and the command (`IDM_TAB_OPEN_IN_NEW_TAB`) share this one place.** If it
/// were written per entry point, adding an exclusion condition would be fixed on only one side
/// and the two would disagree.
///
/// The target is only `Directory` rows. `..` (`ParentDir`) is a move operation, not "a place to
/// open", and an archive (`Archive`) needs the `enter_archive` resolution to enter, so neither
/// is put on this one-row derivation. The path is derived by
/// `VirtualPath::child_for_listing_item` (the single source consolidated in #485). That a row of
/// search results (`search://`) is a real entity at an arbitrary place rather than "a child of
/// the current location" is also taken on by that one place (#1715. If an individual branch were
/// written here, it would scatter over 3 places with activation and `IDM_FILE_OPEN`, and only one
/// would get fixed).
pub(crate) fn new_tab_target_at(
    state: &WindowState,
    pane_index: usize,
    index: usize,
) -> Option<VirtualPath> {
    if synthetic_listing(state, pane_index).is_some() {
        return None;
    }
    let item = state
        .ui
        .pane_manager
        .panes
        .get(pane_index)?
        .active_tab()
        .list_view
        .as_ref()?
        .item_at(index)?;
    if item.file_type != crate::domain::FileType::Directory {
        return None;
    }
    let current = state.ui.pane_manager.panes[pane_index]
        .active_tab()
        .navigator
        .get_current_path();
    let raw = item.path.to_string_lossy();
    Some(current.child_for_listing_item(&raw, &item.name))
}

/// Resolves the focused row of the active tab as the target of "Open in New Tab" (#1418).
/// Used by the command (`IDM_TAB_OPEN_IN_NEW_TAB`) and the file list's right-click menu.
pub(crate) fn focused_new_tab_target(
    state: &WindowState,
    pane_index: usize,
) -> Option<VirtualPath> {
    let index = state
        .ui
        .pane_manager
        .panes
        .get(pane_index)?
        .active_tab()
        .list_view
        .as_ref()?
        .get_focused_item_index()?;
    if index < 0 {
        return None;
    }
    new_tab_target_at(state, pane_index, index as usize)
}

/// Row activation (`ILVN_ITEM_ACTIVATED` = double click / Enter in the List).
/// Equivalent to the native ListView's `NM_DBLCLK` / `NM_RETURN`.
fn handle_item_activated(state: &mut WindowState, window: HWND, pane_index: usize) {
    if state.ui.search_state.is_searching {
        SearchController::end_search(state, window);
        StatusUiController::update_ui_state(state);
    }

    state.ui.pane_manager.set_active_pane_index(pane_index);
    let active_idx = pane_index;

    let Some(item) = state.ui.pane_manager.panes[active_idx]
        .active_tab()
        .list_view
        .as_ref()
        .and_then(|lv| {
            lv.get_focused_item_index()
                .and_then(|index| lv.item_at(index as usize))
        })
    else {
        return;
    };

    match item.file_type {
        crate::domain::FileType::ParentDir => {
            // This is an operation of selecting a row and opening it, so it moves as is even while
            // a filter is active (#1442). `..` is always visible regardless of the matching term,
            // so even if "up" during a filter were made 2 steps, the route would remain.
            NavigationController::navigate_go_up_ignoring_filter(state, window, active_idx);
        }
        crate::domain::FileType::Directory => {
            open_directory_listing_item(state, window, active_idx, &item);
        }
        crate::domain::FileType::Archive => {
            // Enter the archive. Whether the current location is physical or inside an archive,
            // enter_archive resolves it, including nesting (an archive inside an archive).
            let current = state.ui.pane_manager.panes[active_idx]
                .active_tab()
                .navigator
                .get_current_path();
            let new_path = VirtualPath::enter_archive(current, item.path.clone());
            NavigationController::navigate_to_path(
                state,
                window,
                active_idx,
                new_path,
                Some(String::new()),
            );
        }
        _ => {
            // Executing a file. It merges into the same capability-based dispatch as the Enter key
            // route (`handle_execute_file`) (local uses the shell, cloud uses an Office URI /
            // Web URL, #857).
            crate::presentation::windows::window_state::FileExecuteController::open_non_directory_item(
                state, active_idx, &item, window,
            );
        }
    }
}

/// Opens a folder row (`FileType::Directory`) of the file list. The single route from resolving
/// the destination to the transition.
///
/// **The entry points share this** — activation of the file list (double click / Enter),
/// `IDM_FILE_OPEN` (right-click "Open" / command palette Open), and `IDM_FILE_EXECUTE` (`X`). A
/// row of a pseudo root's synthetic listing points to each service's real entity rather than to
/// "a child of the current location", so a join with the current location produces a junk path
/// beginning with a pseudo scheme and stops at `UnsupportedScheme`. **If a branch is written per
/// entry point, misses recur as many times as there are entry points** (#1718: activation
/// branched on 4 kinds, but `IDM_FILE_OPEN` handled only Pinned, so on the same row of
/// `onedrive-root://` Enter could open it while "Open" produced a modal saying
/// `This scheme is not supported: onedrive-root://`).
///
/// For a non-synthetic place it goes through [`navigate_into_directory_item`] to
/// [`VirtualPath::child_for_listing_item`] — the rules for search results and ID-based clouds are
/// held there (#485 / #1715).
///
/// Only the spring transition that runs during a drag (#902) does not go through here. A
/// synthetic listing has a route that falls to a sign-in confirmation (a modal) for a service
/// that is not signed in, and showing it during a drag jams the operation, so the spring side
/// consults the same [`synthetic_listing`] and falls to the **do not transition** side.
pub(crate) fn open_directory_listing_item(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    item: &crate::domain::FileItem,
) {
    let item_path = item.path.to_string_lossy();
    // A UNC share root (the server's share list, a row of Pinned, etc., #1489) goes through the
    // same SMB preparation as the address bar. Moving there bare would end a share that needs
    // credentials in an enumeration error instead of a connection dialog.
    if crate::domain::virtual_path::unc_share_root(&item.path).is_some() {
        use crate::presentation::keyboard::navigation::UncPreflight;
        if let UncPreflight::Proceed =
            crate::presentation::keyboard::KeyboardHandler::preflight_unc(window, &item_path)
        {
            NavigationController::navigate_to_path(
                state,
                window,
                pane_index,
                VirtualPath::Physical(item.path.clone()),
                Some(String::new()),
            );
        }
        return;
    }
    match synthetic_listing(state, pane_index) {
        Some(SyntheticListing::OneDriveRoot) => {
            handle_onedrive_root_child_activated(state, window, pane_index, &item_path);
        }
        Some(SyntheticListing::SharePoint) => {
            let target = VirtualPath::from_string(&item_path);
            NavigationController::navigate_to_path(
                state,
                window,
                pane_index,
                target,
                Some(String::new()),
            );
        }
        Some(SyntheticListing::Pinned) => {
            open_pinned_listing_item(state, window, pane_index, &item_path);
        }
        Some(SyntheticListing::Cloud) => {
            handle_cloud_root_child_activated(state, window, pane_index, &item_path);
        }
        Some(SyntheticListing::Tags) => {
            // What the row holds is `tag://{id}` itself. Restore it and navigate as is (#1318).
            let target = VirtualPath::from_string(&item_path);
            NavigationController::navigate_to_path(
                state,
                window,
                pane_index,
                target,
                Some(String::new()),
            );
        }
        None => navigate_into_directory_item(state, window, pane_index, item, true),
    }
}

/// The transition when a Personal / Business item is executed (double click / Enter) in the
/// ListView enumeration of the OneDrive top node (#608). A real URL navigates to that URL, and
/// a placeholder that is not signed in shows the sign-in confirmation dialog (the same as
/// selecting a leaf in the tree).
fn handle_onedrive_root_child_activated(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    item_path: &str,
) {
    use crate::infrastructure::onedrive_root_filesystem::{
        ONEDRIVE_BUSINESS_PATH, ONEDRIVE_PERSONAL_PATH,
    };
    use crate::presentation::windows::treeview_notify_handler::{
        LoginTarget, confirm_login_if_needed,
    };

    if item_path == ONEDRIVE_PERSONAL_PATH {
        confirm_login_if_needed(state, window, LoginTarget::OneDrivePersonal);
        return;
    }
    if item_path == ONEDRIVE_BUSINESS_PATH {
        confirm_login_if_needed(state, window, LoginTarget::OneDriveBusiness);
        return;
    }
    let target = VirtualPath::from_string(item_path);
    NavigationController::navigate_to_path(state, window, pane_index, target, Some(String::new()));
}

/// Double click on an item under the cloud section (`cloud://`) (#656).
/// A service that is not signed in shows the same sign-in confirmation as on tree selection
/// (`treeview_notify_handler`), and anything else navigates to each service root resolved by
/// from_string.
/// Opens an item of the `pinned://` list (#657 review). The single route shared by the
/// double click / Enter activation, the right-click "Open" (`IDM_FILE_OPEN`), execute (`X`), and
/// the command palette Open.
///
/// A pin item's `item.path` is the real-entity location (an absolute path for local, a canonical
/// URL for cloud), and a `join` with the current location (the pseudo root `pinned://`) becomes a
/// junk path. A pin of a service root is merged into the same
/// [`handle_cloud_root_child_activated`] as `cloud://` and goes through the sign-in confirmation
/// when not signed in, and anything else restores `item.path` to the real entity and navigates.
///
/// The caller calls it when the current location is `pinned://` ([`utils::is_pinned_root`]), or
/// when a pin row of Go to Location (#1425) is committed (in both cases `item_path` is the pin's
/// value itself).
pub(crate) fn open_pinned_listing_item(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    item_path: &str,
) {
    // A pin of a cloud service root goes to the same launch route as the cloud:// list (with the
    // sign-in confirmation).
    if crate::application::navigator::service_svg_id(item_path).is_some() {
        handle_cloud_root_child_activated(state, window, pane_index, item_path);
        return;
    }
    let target = VirtualPath::from_string(item_path);
    // The root of a pinned drive (#1350) also goes to the same entry route. Other pin items
    // transition directly to the real-entity location as before.
    if NavigationController::drive_memory_key(&target).is_some() && target.is_root_location() {
        NavigationController::navigate_to_drive(state, window, pane_index, target);
    } else {
        NavigationController::navigate_to_path(
            state,
            window,
            pane_index,
            target,
            Some(String::new()),
        );
    }
}

fn handle_cloud_root_child_activated(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    item_path: &str,
) {
    use crate::presentation::windows::treeview_notify_handler::{
        LoginTarget, confirm_box_login_if_needed, confirm_dropbox_login_if_needed,
        confirm_google_drive_login_if_needed, confirm_login_if_needed,
        confirm_pcloud_login_if_needed,
    };

    // The SharePoint pseudo root shows the sign-in confirmation if unauthenticated, and navigates
    // to the pseudo file system if authenticated.
    if item_path == crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_ROOT_PATH {
        let is_authed = state
            .services
            .auth_services
            .get(crate::domain::auth::ServiceType::SharePoint)
            .as_ref()
            .and_then(|a| a.is_authenticated().ok())
            .unwrap_or(false);
        if !is_authed {
            confirm_login_if_needed(state, window, LoginTarget::SharePointRoot);
            return;
        }
    }

    let target = VirtualPath::from_string(item_path);
    // onedrive-root:// needs no confirmation because the pseudo file system enumerates regardless
    // of the sign-in state.
    if matches!(target, VirtualPath::Dropbox { .. })
        && confirm_dropbox_login_if_needed(state, window)
    {
        return;
    }
    if matches!(target, VirtualPath::GoogleDrive { .. })
        && confirm_google_drive_login_if_needed(state, window)
    {
        return;
    }
    if matches!(target, VirtualPath::Box { .. }) && confirm_box_login_if_needed(state, window) {
        return;
    }
    if matches!(target, VirtualPath::PCloud { .. }) && confirm_pcloud_login_if_needed(state, window)
    {
        return;
    }
    NavigationController::navigate_to_path(state, window, pane_index, target, Some(String::new()));
}

/// Backspace (`ILVN_BACKSPACE`). Equivalent to the native ListView's `LVN_KEYDOWN`(VK_BACK).
/// While searching it deletes the end of the query, and otherwise moves to the parent folder.
fn handle_backspace(state: &mut WindowState, window: HWND, pane_index: usize) {
    if state.ui.search_state.is_searching {
        // While searching: delete the last 1 character of the query, and end the search if only 1
        // character remains. When deleting, the matcher must also be rebuilt, so it goes through
        // `pop_char` (#864).
        let dict = state.ui.migemo.dictionary();
        if state.ui.search_state.pop_char(dict) {
            state.ui.search_state.last_match_index = None;
            KeyboardHandler::perform_search_and_jump(state, false);
        } else {
            SearchController::end_search(state, window);
            StatusUiController::update_ui_state(state);
        }
    } else {
        // Backspace - Go up (at a root, to `drives://` depending on the setting, #1482)
        // The original folder name (target_name) is set automatically by prepare_go_up.
        // Drawing, history registration, and tree sync are executed in handle_list_dir_complete.
        NavigationController::navigate_go_up_from_backspace(state, window, pane_index);
    }
}

/// ←/→ (`ILVN_LEFT_ARROW` / `ILVN_RIGHT_ARROW`, #1482). When the setting is on, **only ← in the
/// left pane and → in the right pane** move to the parent folder (the opposite arrow points
/// toward the neighboring pane, so it does nothing). Nothing is done while searching (so as not
/// to conflict with the search's input and movement).
fn handle_side_arrow(state: &mut WindowState, window: HWND, pane_index: usize, left: bool) {
    if !state.ui.ui_components.side_arrow_go_up
        || state.ui.search_state.is_searching
        || !side_arrow_goes_up(pane_index, left)
    {
        return;
    }
    // Do nothing at a place with no parent. `navigate_go_up` falls there to "re-read that
    // place", so holding an arrow key would re-enumerate an SMB share or a cloud root as many
    // times as there are keystrokes. The arrow keys are pressed incidentally while moving the
    // cursor, so if there is no destination, it is kept as a no-op.
    let has_parent = state
        .ui
        .pane_manager
        .panes
        .get(pane_index)
        .is_some_and(|pane| pane.get_current_path().parent().is_some());
    if !has_parent {
        return;
    }
    state.ui.pane_manager.set_active_pane_index(pane_index);
    NavigationController::navigate_go_up(state, window, pane_index);
}

/// Whether this is a pane where ←/→ means "to the parent folder". ← for the left pane (0), → for
/// the right pane (1).
fn side_arrow_goes_up(pane_index: usize, left: bool) -> bool {
    (pane_index == 0 && left) || (pane_index == 1 && !left)
}

/// Double click on the blank space of the file list (`ILVN_BLANK_DBLCLK` = a double click in
/// List/Grid that does not hit a row, #1506). Moves to the parent folder only when the setting
/// `[navigation] blank_double_click_go_up` is on.
///
/// **It goes through the same [`NavigationController::navigate_go_up`] as "up", not the
/// activation of the `..` row.** Blank space is not a target that was visually picked, so it is
/// only right that the 2 steps of the instant filter (#1442) apply as they are (if it were wired
/// to `navigate_go_up_ignoring_filter`, merely hitting the blank space while narrowing with a
/// filter would change the place together with the narrowing).
///
/// The setting is read at every press — going through `ConfigStore::load` is the same convention
/// as #1712 (Open in New Tab), so that it takes effect from the first time right after it was
/// changed in the settings dialog. Unlike `ILVN_BACKSPACE`, which runs on every keystroke, a
/// double click is infrequent enough that the TOML parsing is not noticeable, so no cache is
/// kept.
fn handle_blank_dblclick(state: &mut WindowState, window: HWND, pane_index: usize) {
    let enabled = state
        .services
        .config_repository
        .as_ref()
        .map(|repo| repo.load())
        .unwrap_or_default()
        .blank_double_click_goes_up();
    if !enabled {
        return;
    }
    state.ui.pane_manager.set_active_pane_index(pane_index);
    NavigationController::navigate_go_up(state, window, pane_index);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::presentation::itemviews::item_list_view::ILVN_MIDDLE_CLICK;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::mocks::MockListView;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use windows::Win32::UI::Controls::NMHDR;

    fn item(name: &str, file_type: FileType) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\{name}")),
            file_type,
            0,
            None,
            0,
        )
    }

    /// Plugs a `MockListView` loaded with `items` into the active tab, and returns a handle for
    /// planting the pending middle-click value (because once it is put into a `Box<dyn ...>` its
    /// inside cannot be peeked at).
    fn attach_list(state: &mut WindowState, items: Vec<FileItem>) -> Arc<Mutex<Option<usize>>> {
        let mock = MockListView::new();
        *mock.item_count.lock().unwrap() = items.len() as i32;
        *mock.model_items.lock().unwrap() = items;
        let pending = mock.pending_middle_click.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
        pending
    }

    /// Sends a notification through the real `WM_NOTIFY` route (the handler is not called
    /// directly, so that the wiring of the entry point is covered too).
    fn send(state: &mut WindowState, code: u32) {
        let nmhdr = NMHDR {
            hwndFrom: HWND(std::ptr::null_mut()),
            idFrom: crate::presentation::constants::id::LIST_VIEW as usize,
            code,
        };
        let lparam = LPARAM(&nmhdr as *const NMHDR as isize);
        unsafe {
            handle(state, HWND(std::ptr::null_mut()), lparam, &nmhdr, code);
        }
    }

    fn tab_urls(state: &WindowState) -> Vec<String> {
        state.ui.pane_manager.panes[0]
            .tabs
            .iter()
            .map(|t| t.navigator.get_current_path().to_canonical_url())
            .collect()
    }

    /// A middle click on a folder row opens a background new tab (#1418).
    #[test]
    fn middle_clicking_a_folder_opens_a_background_tab() {
        let mut state = create_test_state();
        let pending = attach_list(&mut state, vec![item("docs", FileType::Directory)]);
        *pending.lock().unwrap() = Some(0);

        send(&mut state, ILVN_MIDDLE_CLICK);

        let urls = tab_urls(&state);
        assert_eq!(urls.len(), 2, "one tab should be added: {urls:?}");
        assert!(
            urls[1].to_lowercase().contains("docs"),
            "the added tab should point to the middle-clicked folder: {urls:?}"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            0,
            "the displayed tab does not switch"
        );
    }

    /// Nothing happens for anything other than a folder (a file, `..`, an archive). Without
    /// limiting it to folders, a middle click on a file would add a tab for a place that cannot
    /// be opened.
    #[test]
    fn middle_clicking_a_non_folder_row_opens_nothing() {
        for file_type in [FileType::File, FileType::ParentDir, FileType::Archive] {
            let mut state = create_test_state();
            let pending = attach_list(&mut state, vec![item("x", file_type)]);
            *pending.lock().unwrap() = Some(0);

            send(&mut state, ILVN_MIDDLE_CLICK);

            assert_eq!(
                state.ui.pane_manager.panes[0].tabs.len(),
                1,
                "no tab is added for a {file_type:?} row"
            );
        }
    }

    /// A pseudo root's synthetic listing (`cloud://`, etc.) is out of scope. The item path cannot
    /// be resolved by an ordinary concatenation, and there is a route that falls to a sign-in
    /// confirmation modal if not signed in (it shares the same [`synthetic_listing`] as the
    /// spring transition #902).
    #[test]
    fn middle_clicking_inside_a_synthetic_listing_opens_nothing() {
        let mut state = create_test_state();
        let cloud_root = VirtualPath::from_physical(PathBuf::from(
            crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH,
        ));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(cloud_root);
        let pending = attach_list(&mut state, vec![item("OneDrive", FileType::Directory)]);
        *pending.lock().unwrap() = Some(0);

        send(&mut state, ILVN_MIDDLE_CLICK);

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            1,
            "no tab is added in a synthetic listing"
        );
    }

    // ===== Double click on blank space goes "up" (#1506) =====

    /// Sets the blank-space double click (#1506) `on` / `off`, and creates a state with
    /// `C:\Work\Sub` open. The return value is the receiver of the submitted enumeration request.
    fn setup_blank_dblclick(on: bool) -> (WindowState, std::sync::mpsc::Receiver<VirtualPath>) {
        use crate::domain::config::{AppConfig, NavigationConfig};
        use crate::presentation::windows::window_state::pane_test_support::{
            FixedConfigStore, attach_listing_job_manager,
        };

        let mut state = create_test_state();
        let config = AppConfig {
            navigation: Some(NavigationConfig {
                blank_double_click_go_up: Some(on),
                double_click: None,
                remember_drive_dirs: None,
                remember_cursor_positions: None,
                ..Default::default()
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\Work\Sub")));
        attach_list(&mut state, vec![item("child", FileType::Directory)]);
        let requested = attach_listing_job_manager(&mut state);
        (state, requested)
    }

    /// Observes **synchronously** whether "the move has started". The submission of the
    /// enumeration job itself is asynchronous, so looking for "has not arrived" with
    /// `Receiver::try_recv` would be a mere race (#1690). `in_flight_listing` is set before the
    /// navigation returns, so the negative assertion is made with it.
    fn listing_in_flight(state: &WindowState) -> bool {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
            .is_some()
    }

    /// With the setting on, a double click on blank space moves to the parent folder (#1506).
    #[test]
    fn a_blank_dblclick_goes_up_when_enabled() {
        let (mut state, requested) = setup_blank_dblclick(true);

        send(&mut state, ILVN_BLANK_DBLCLK);

        assert!(listing_in_flight(&state), "the move should start");
        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("an enumeration request for the parent folder should be submitted");
        assert_eq!(path, VirtualPath::from_physical(PathBuf::from(r"C:\Work")));
    }

    /// **Nothing happens by default (setting off).** Blank space is also a place pressed to
    /// clear the selection, so unless this is opt-in, the place changes under the feet of a user
    /// who presses it as before.
    #[test]
    fn a_blank_dblclick_does_nothing_when_disabled() {
        let (mut state, _requested) = setup_blank_dblclick(false);

        send(&mut state, ILVN_BLANK_DBLCLK);

        assert!(
            !listing_in_flight(&state),
            "no move starts with the setting off"
        );
    }

    /// A double click on blank space is **"up", not the activation of the `..` row** (#1506).
    ///
    /// What tells them apart is the handling during an instant filter (#1442): if it were
    /// rewired to `navigate_go_up_ignoring_filter`, merely hitting the blank space while
    /// narrowing would change the place together with the narrowing. Blank space is not a
    /// target that was visually picked, so it is not put on the "always move" side like the `..`
    /// row.
    #[test]
    fn a_blank_dblclick_takes_the_filter_aware_go_up() {
        let (mut state, _requested) = setup_blank_dblclick(true);
        state.ui.ui_components.filter_clear_on_go_up = true;
        let list_view = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_deref()
            .expect("the file list view has been installed");
        list_view.set_filter(Some("child"));
        assert!(list_view.filter_active(), "premise: narrowing is applied");

        send(&mut state, ILVN_BLANK_DBLCLK);

        assert!(
            !listing_in_flight(&state),
            "the 1st press during narrowing is spent on clearing the filter (no move)"
        );
        assert!(
            !state.ui.pane_manager.panes[0]
                .active_tab()
                .list_view
                .as_deref()
                .expect("the file list view has been installed")
                .filter_active(),
            "it is spent on clearing"
        );
    }

    // ===== ←/→ go to the parent folder; Backspace at a root goes to the drive list (#1482) =====

    /// ←/→ go to the parent only for ← in the left pane and → in the right pane (it fails if
    /// inverted).
    #[test]
    fn side_arrow_goes_up_only_left_arrow_on_left_pane_and_right_arrow_on_right_pane() {
        assert!(side_arrow_goes_up(0, true));
        assert!(!side_arrow_goes_up(0, false));
        assert!(side_arrow_goes_up(1, false));
        assert!(!side_arrow_goes_up(1, true));
    }

    /// Sends a notification to the pane of `ctrl_id` (`send` is fixed to the left pane).
    fn send_to(state: &mut WindowState, ctrl_id: i32, code: u32) {
        let nmhdr = NMHDR {
            hwndFrom: HWND(std::ptr::null_mut()),
            idFrom: ctrl_id as usize,
            code,
        };
        let lparam = LPARAM(&nmhdr as *const NMHDR as isize);
        unsafe {
            handle(state, HWND(std::ptr::null_mut()), lparam, &nmhdr, code);
        }
    }

    fn in_flight(state: &WindowState, pane: usize) -> bool {
        state.ui.pane_manager.panes[pane]
            .active_tab()
            .in_flight_listing
            .is_some()
    }

    /// Sets `C:\Work\Sub` / `D:\Work\Sub` in the two panes, and connects the enumeration job
    /// receiver.
    fn setup_two_panes(
        side_arrow: bool,
        root_backspace: bool,
        left_path: VirtualPath,
    ) -> (WindowState, std::sync::mpsc::Receiver<VirtualPath>) {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let mut state = create_test_state();
        crate::presentation::windows::window_state::pane_test_support::push_second_pane(&mut state);
        state.ui.ui_components.side_arrow_go_up = side_arrow;
        state.ui.ui_components.root_backspace_drives = root_backspace;
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(left_path);
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"D:\Work\Sub")));
        attach_list(&mut state, vec![item("child", FileType::Directory)]);
        let requested = attach_listing_job_manager(&mut state);
        (state, requested)
    }

    fn work_sub() -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from(r"C:\Work\Sub"))
    }

    /// In the left pane with the setting on, ← goes to the parent and → does nothing.
    #[test]
    fn left_arrow_goes_up_in_the_left_pane_when_enabled() {
        use crate::presentation::constants::id;
        use crate::presentation::itemviews::item_list_view::ILVN_LEFT_ARROW;

        let (mut state, requested) = setup_two_panes(true, false, work_sub());
        send_to(&mut state, id::LIST_VIEW, ILVN_LEFT_ARROW);
        assert!(
            in_flight(&state, 0),
            "← in the left pane should start a move"
        );
        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("an enumeration request for the parent folder should be submitted");
        assert_eq!(path, VirtualPath::from_physical(PathBuf::from(r"C:\Work")));
    }

    #[test]
    fn right_arrow_does_nothing_in_the_left_pane() {
        use crate::presentation::constants::id;
        use crate::presentation::itemviews::item_list_view::ILVN_RIGHT_ARROW;

        let (mut state, _requested) = setup_two_panes(true, false, work_sub());
        send_to(&mut state, id::LIST_VIEW, ILVN_RIGHT_ARROW);
        assert!(!in_flight(&state, 0), "→ in the left pane does not move");
        assert!(!in_flight(&state, 1));
    }

    /// In the right pane, → goes to the parent and ← does nothing.
    #[test]
    fn right_arrow_goes_up_in_the_right_pane_and_left_arrow_does_not() {
        use crate::presentation::constants::id;
        use crate::presentation::itemviews::item_list_view::{ILVN_LEFT_ARROW, ILVN_RIGHT_ARROW};

        let (mut state, _requested) = setup_two_panes(true, false, work_sub());
        send_to(&mut state, id::LIST_VIEW_2, ILVN_LEFT_ARROW);
        assert!(!in_flight(&state, 1), "← in the right pane does not move");
        send_to(&mut state, id::LIST_VIEW_2, ILVN_RIGHT_ARROW);
        assert!(
            in_flight(&state, 1),
            "→ in the right pane should start a move"
        );
        assert!(!in_flight(&state, 0), "the left pane is not moved");
    }

    /// By default (setting off), ← does nothing either.
    #[test]
    fn side_arrows_do_nothing_when_disabled() {
        use crate::presentation::constants::id;
        use crate::presentation::itemviews::item_list_view::ILVN_LEFT_ARROW;

        let (mut state, _requested) = setup_two_panes(false, false, work_sub());
        send_to(&mut state, id::LIST_VIEW, ILVN_LEFT_ARROW);
        assert!(!in_flight(&state, 0), "no move with the setting off");
    }

    /// Even with the setting on, ← at a place with no parent does nothing (it does not fall to
    /// the re-read of "up"). If it fell, holding the arrow key would re-enumerate the root as
    /// many times as there are keystrokes.
    #[test]
    fn side_arrow_does_nothing_at_a_location_without_parent() {
        use crate::presentation::constants::id;
        use crate::presentation::itemviews::item_list_view::ILVN_LEFT_ARROW;

        let (mut state, _requested) =
            setup_two_panes(true, false, VirtualPath::from_string("cloud://"));
        send_to(&mut state, id::LIST_VIEW, ILVN_LEFT_ARROW);
        assert!(
            !in_flight(&state, 0),
            "no re-read starts at a place with no parent"
        );
    }

    /// With the setting on, Backspace at a place with no parent moves to `drives://`.
    #[test]
    fn backspace_at_a_root_opens_the_drive_list_when_enabled() {
        let (mut state, requested) =
            setup_two_panes(false, true, VirtualPath::from_string("cloud://"));
        send(&mut state, ILVN_BACKSPACE);
        assert!(in_flight(&state, 0), "the move should start");
        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("an enumeration request for drives:// should be submitted");
        assert_eq!(path, VirtualPath::from_string("drives://"));
    }

    /// With the setting off (default), Backspace at a root is as before (there is no parent, so
    /// it reloads the current location) and does not move to `drives://`.
    #[test]
    fn backspace_at_a_root_does_not_open_the_drive_list_when_disabled() {
        let root = VirtualPath::from_string("cloud://");
        let (mut state, requested) = setup_two_panes(false, false, root.clone());
        send(&mut state, ILVN_BACKSPACE);
        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("an enumeration request for the reload should be submitted");
        assert_eq!(
            path, root,
            "with the setting off, the destination must not become drives://"
        );
    }

    /// Even with the setting on, Backspace at a place that has a parent moves to the parent as
    /// usual.
    #[test]
    fn backspace_below_a_root_still_goes_up_when_enabled() {
        let (mut state, requested) = setup_two_panes(false, true, work_sub());
        send(&mut state, ILVN_BACKSPACE);
        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("an enumeration request for the parent folder should be submitted");
        assert_eq!(path, VirtualPath::from_physical(PathBuf::from(r"C:\Work")));
    }

    /// Sets the file list's current location and one folder row that has `path` (for verifying
    /// search results).
    fn attach_listing_at(
        state: &mut WindowState,
        current: VirtualPath,
        name: &str,
        path: &str,
    ) -> Arc<Mutex<Option<usize>>> {
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(current);
        let hit = FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::Directory,
            0,
            None,
            0,
        );
        attach_list(state, vec![hit])
    }

    /// **For search results with a cloud base (#652), the row's real-entity path is used as is**
    /// (PR#1710 review P2).
    ///
    /// `child_for_listing_item`'s "an absolute path is used as is" is a `Path::is_absolute()`
    /// check, so a URL-form row is treated as a relative name and falls to `Search::join` →
    /// `base.join(display name)`. This is the kind of mix-up where a search from the base `/Work`
    /// finds `/Work/Sub/Hit` but opens `/Work/Hit`.
    #[test]
    fn middle_clicking_a_cloud_search_hit_opens_the_row_location() {
        use crate::domain::virtual_path::SearchQuery;

        let mut state = create_test_state();
        let base = VirtualPath::from_string("https://www.dropbox.com/home/Work");
        let pending = attach_listing_at(
            &mut state,
            VirtualPath::Search {
                base: Box::new(base.clone()),
                query: Box::new(SearchQuery::new("Hit")),
            },
            "Hit",
            "https://www.dropbox.com/home/Work/Sub/Hit",
        );
        *pending.lock().unwrap() = Some(0);

        send(&mut state, ILVN_MIDDLE_CLICK);

        let opened = state.ui.pane_manager.panes[0].tabs[1]
            .navigator
            .get_current_path()
            .clone();
        assert_eq!(
            opened,
            VirtualPath::from_string("https://www.dropbox.com/home/Work/Sub/Hit"),
            "it should open the real entity the search result row points to (under the subfolder). \
             Falling to a join onto base would give `.../Work/Hit`"
        );
        assert_ne!(
            opened,
            base.join("Hit").expect("a place that has children"),
            "it fell to the join onto the base (`Search::join`)"
        );
    }

    /// A search with a local base also goes through the same single rule (before, it went through
    /// the `Path::is_absolute()` side).
    #[test]
    fn middle_clicking_a_local_search_hit_opens_the_row_location() {
        use crate::domain::virtual_path::SearchQuery;

        let mut state = create_test_state();
        let pending = attach_listing_at(
            &mut state,
            VirtualPath::Search {
                base: Box::new(VirtualPath::from_physical(PathBuf::from(r"C:\Work"))),
                query: Box::new(SearchQuery::new("Hit")),
            },
            "Hit",
            r"C:\Work\Sub\Hit",
        );
        *pending.lock().unwrap() = Some(0);

        send(&mut state, ILVN_MIDDLE_CLICK);

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs[1]
                .navigator
                .get_current_path(),
            &VirtualPath::from_physical(PathBuf::from(r"C:\Work\Sub\Hit"))
        );
    }

    /// Sets one search result row, and returns the path of the enumeration request submitted when
    /// that row is activated (`ILVN_ITEM_ACTIVATED`). For a cloud, the caller sets `base`'s FS.
    fn activate_search_hit(state: &mut WindowState, base: VirtualPath, path: &str) -> VirtualPath {
        use crate::domain::virtual_path::SearchQuery;

        let requested = crate::presentation::windows::window_state::pane_test_support::
            attach_listing_job_manager(state);
        attach_listing_at(
            state,
            VirtualPath::Search {
                base: Box::new(base),
                query: Box::new(SearchQuery::new("Hit")),
            },
            "Hit",
            path,
        );
        // The target of activation is the focused row (`get_focused_item_index`).
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_deref()
            .expect("the file list view has been installed")
            .set_selected_item(0);

        send(state, ILVN_ITEM_ACTIVATED);

        requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("an enumeration request for the activated row should be submitted")
    }

    // ===== Entry points of the drive memory (#1350) =====

    /// Puts `D:\Projects` in the drive memory, and sets one row `D:` in `drives://`. The return
    /// value is the receiver of the submitted enumeration request.
    fn setup_drives_listing(state: &mut WindowState) -> std::sync::mpsc::Receiver<VirtualPath> {
        state
            .services
            .history_manager
            .record_drive_dir('D', r"D:\Projects".to_string())
            .unwrap();
        let requested =
            crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager(
                state,
            );
        attach_listing_at(
            state,
            VirtualPath::from_physical(PathBuf::from(
                crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH,
            )),
            "D:",
            r"D:\",
        );
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_deref()
            .expect("the file list view has been installed")
            .set_selected_item(0);
        requested
    }

    /// **Activating a row of the drive list (`drives://`) enters the remembered destination**
    /// (#1350).
    ///
    /// If the dispatch (`navigate_to_drive` when the row is a drive root) is lost and it goes
    /// back to `navigate_to_path`, all the other tests stay green with the previous behavior of
    /// entering the root.
    #[test]
    fn activating_a_drive_row_enters_the_remembered_folder() {
        let mut state = create_test_state();
        let requested = setup_drives_listing(&mut state);

        send(&mut state, ILVN_ITEM_ACTIVATED);

        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("an enumeration request for the remembered destination should be submitted");
        assert_eq!(
            path,
            VirtualPath::from_physical(PathBuf::from(r"D:\Projects"))
        );
    }

    /// **The spring transition (#902) does not use the memory and enters the root** (#1350).
    /// Dwelling during a drag is an operation of looking for a drop target, and if a folder
    /// other than the place the row points to opens, the drop target is mixed up.
    ///
    /// `ILVN_SPRING_NAVIGATE` needs the real view's dwell state (`take_pending_spring`), so the
    /// merge point of the same route is called directly with `drive_entry = false`.
    #[test]
    fn spring_navigation_onto_a_drive_row_enters_the_root() {
        let mut state = create_test_state();
        let requested = setup_drives_listing(&mut state);
        let row = FileItem::new(
            "D:".to_string(),
            PathBuf::from(r"D:\"),
            FileType::Directory,
            0,
            None,
            0,
        );

        navigate_into_directory_item(&mut state, HWND(std::ptr::null_mut()), 0, &row, false);

        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("an enumeration request for the root should be submitted");
        assert_eq!(path, VirtualPath::from_physical(PathBuf::from(r"D:\")));
    }

    /// **The drive card of Pinned / Home (a drive root) also enters the remembered destination**
    /// (#1350). A pin item other than a root enters that place as before.
    #[test]
    fn opening_a_pinned_drive_root_enters_the_remembered_folder() {
        for (pinned, expected) in [(r"D:\", r"D:\Projects"), (r"D:\Music", r"D:\Music")] {
            let mut state = create_test_state();
            state
                .services
                .history_manager
                .record_drive_dir('D', r"D:\Projects".to_string())
                .unwrap();
            let requested =
                crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager(
                    &mut state,
                );

            open_pinned_listing_item(&mut state, HWND(std::ptr::null_mut()), 0, pinned);

            let path = requested
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .expect("an enumeration request should be submitted");
            assert_eq!(
                path,
                VirtualPath::from_physical(PathBuf::from(expected)),
                "{pinned}"
            );
        }
    }

    /// **Activating a search result with a cloud base (#652) opens the row's real entity**
    /// (#1715).
    ///
    /// The derivation is the one place `child_for_listing_item`, the same as the middle click
    /// (`new_tab_target_at`). If that place does not take on search results, it falls to
    /// `Search::join` → `base.join(display name)`, and a search from the base `/Work` finds
    /// `/Work/Sub/Hit` but opens `/Work/Hit`.
    #[test]
    fn activating_a_cloud_search_hit_navigates_to_the_row_location() {
        let mut state = create_test_state();
        // Equivalent to signed in (without setting the resolution target of `dropbox://`, the FS
        // resolution fails and no request is sent).
        state.services.cloud_fs.set_dropbox(Some(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        )));
        let base = VirtualPath::from_string("https://www.dropbox.com/home/Work");

        let requested = activate_search_hit(
            &mut state,
            base.clone(),
            "https://www.dropbox.com/home/Work/Sub/Hit",
        );

        assert_eq!(
            requested,
            VirtualPath::from_string("https://www.dropbox.com/home/Work/Sub/Hit"),
            "it should open the real entity the search result row points to (under the subfolder)"
        );
        assert_ne!(
            requested,
            base.join("Hit").expect("a place that has children"),
            "it fell to the join onto the base (`Search::join`)"
        );
    }

    /// A search with a local base also goes through the same single rule (before, it went through
    /// the `Path::is_absolute()` side).
    #[test]
    fn activating_a_local_search_hit_navigates_to_the_row_location() {
        let mut state = create_test_state();

        let requested = activate_search_hit(
            &mut state,
            VirtualPath::from_physical(PathBuf::from(r"C:\Work")),
            r"C:\Work\Sub\Hit",
        );

        assert_eq!(
            requested,
            VirtualPath::from_physical(PathBuf::from(r"C:\Work\Sub\Hit"))
        );
    }

    /// A middle click that did not hit a row (no pending value) does nothing.
    #[test]
    fn middle_click_without_a_target_row_opens_nothing() {
        let mut state = create_test_state();
        attach_list(&mut state, vec![item("docs", FileType::Directory)]);

        send(&mut state, ILVN_MIDDLE_CLICK);

        assert_eq!(state.ui.pane_manager.panes[0].tabs.len(), 1);
    }

    /// A commit with `Tab` (#1453) submits the rename and then **queues the name of the
    /// neighboring row in the tab's pending slot**.
    ///
    /// The point is that it does not open on the spot. When the submitted rename lands, the
    /// re-enumeration / watch diff rebuilds the model, and the edit that was opened first would
    /// be folded by the `cancel` of that route. It is opened by
    /// [`FileOperationController::try_begin_pending_inline_rename`] at the point where the file
    /// list has settled (the same route as new creation #884).
    ///
    /// A commit with `Enter` / focus loss has no neighboring row attached by the view, so nothing
    /// is queued. Nothing is queued either when the rename submission itself was a no-op — no
    /// re-enumeration happens, so the pending value is not consumed, and a re-enumeration that
    /// ran later for an unrelated reason would unexpectedly start the in-place edit.
    #[test]
    fn tab_commit_hands_the_next_row_to_the_pending_slot() {
        // (the row to rename, the display index of the neighboring row the view attaches, the
        // expected pending name, whether the rename was submitted, description)
        type Case = (
            usize,
            Option<usize>,
            Option<&'static str>,
            bool,
            &'static str,
        );
        let cases: &[Case] = &[
            (
                0,
                Some(1),
                Some("next.txt"),
                true,
                "a `Tab` commit queues the neighboring row",
            ),
            (
                0,
                None,
                None,
                true,
                "an `Enter` / focus-loss commit queues nothing",
            ),
            (
                // An index whose row cannot be looked up = the rename is not submitted. Queuing a
                // pending value would go off later.
                99,
                Some(1),
                None,
                false,
                "if the rename was a no-op, the continuation is not queued either",
            ),
        ];
        for (rename_at, advance, expected, submitted, why) in cases {
            let mut state = create_test_state();
            let mock = MockListView::new();
            *mock.item_count.lock().unwrap() = 2;
            *mock.model_items.lock().unwrap() = vec![
                item("old.txt", FileType::File),
                item("next.txt", FileType::File),
            ];
            *mock.pending_rename.lock().unwrap() = Some((*rename_at, "renamed.txt".to_string()));
            *mock.pending_advance.lock().unwrap() = *advance;
            state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));

            send(&mut state, ILVN_RENAME_COMMIT);

            let tab = state.ui.pane_manager.panes[0].active_tab();
            let pending = tab.pending_inline_rename.as_ref();
            assert_eq!(pending.map(|p| p.name.as_str()), *expected, "{why}");
            // It is resolved and queued down to the **real-entity path**, not the display index (so
            // that a different file is not edited in a cross-source aggregated list where rows of
            // the same name sit side by side).
            assert_eq!(
                pending.and_then(|p| p.path.clone()),
                expected.map(|name| PathBuf::from(format!("C:\\{name}"))),
                "the continuation target keeps the path too: {why}"
            );
            assert_eq!(
                tab.select_after_op.is_some(),
                *submitted,
                "whether the rename was submitted: {why}"
            );
        }
    }
}
