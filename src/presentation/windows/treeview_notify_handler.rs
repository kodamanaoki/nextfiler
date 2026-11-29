//! Handles the custom `WM_NOTIFY` notifications `ILVN_*` from the tree view (the tree mode of the
//! unified owner-draw view `ItemListView`). In #480 Phase G-3 it fully replaced the native
//! TreeView's `TVN_*` / `NM_*` notifications.
//!
//! - `ILVN_TREE_SELECTION_CHANGED` (equivalent to the native `TVN_SELCHANGEDW`): navigate to the
//!   selected node. For a cloud root / placeholder, a sign-in confirmation is shown when not
//!   signed in.
//! - `ILVN_EXPAND_NEEDED` (equivalent to `TVN_ITEMEXPANDINGW`): lazily populate the children of
//!   an expanded, not-yet-loaded node.
//! - `ILVN_GOT_FOCUS` (equivalent to `NM_SETFOCUS`): record the last focused pane as the tree.
//! - `ILVN_VIEWPORT_CHANGED` (scroll/resize): submit the icons of the visible nodes as role
//!   resolution jobs.
//! - `ILVN_TREE_EXPANSION_CHANGED` (expand/collapse): re-follow the tree watching + submit the
//!   visible nodes.
//! - `ILVN_DROP`: the drop commit of an internal D&D (#587). Submits the transfer.
//! - `ILVN_RENAME_COMMIT`: the commit of an in-place edit (#1050). Sends it to the rename job
//!   route.
//! - `ILVN_MIDDLE_CLICK`: open the middle-clicked node in a background new tab (#1418).
//! - `ILVN_TREE_MODIFIER_CLICK`: `Alt+click` opens a new tab, and `Ctrl+click` opens it in the
//!   other pane (#1468).
//! - `ILVN_BACKSPACE` (equivalent to `LVN_KEYDOWN`(VK_BACK)): move to the selected node's parent
//!   (#656). While the tree selection is locked (#1898), only the selection moves to the parent
//!   node.
//! - `ILVN_ITEM_ACTIVATED` (Enter): navigate to the selected node only while locked (#1898).
//!   While locked, `ILVN_TREE_SELECTION_CHANGED` does not navigate.

use crate::domain::auth::ServiceType;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::itemviews::item_list_view::{
    ILVN_BACKSPACE, ILVN_DROP, ILVN_EXPAND_NEEDED, ILVN_GOT_FOCUS, ILVN_ITEM_ACTIVATED,
    ILVN_MIDDLE_CLICK, ILVN_RENAME_COMMIT, ILVN_TREE_EXPANSION_CHANGED, ILVN_TREE_MODIFIER_CLICK,
    ILVN_TREE_SELECTION_CHANGED, ILVN_VIEWPORT_CHANGED,
};
use crate::presentation::windows::main_window::app_message::{
    CloudLoginRequest, PendingAfterLogin,
};
use crate::presentation::windows::window_state::tree_controller::{
    ONEDRIVE_BUSINESS_PATH, ONEDRIVE_PERSONAL_PATH,
};
use crate::presentation::windows::window_state::tree_view_state::OneDrivePending;
use crate::presentation::windows::window_state::{NavigationController, StatusUiController};
use crate::presentation::windows::window_state::{SearchController, TreeController, WindowState};
use windows::Win32::Foundation::{LPARAM, LRESULT};
use windows::Win32::UI::Controls::NMHDR;

/// # Safety
///
/// This function is unsafe because it handles Win32 notifications and raw pointer operations.
pub unsafe fn handle(
    state: &mut WindowState,
    window: windows::Win32::Foundation::HWND,
    _lparam: LPARAM,
    _nmhdr: *const NMHDR,
    code: u32,
) -> Option<LRESULT> {
    if code == ILVN_TREE_SELECTION_CHANGED {
        handle_selection_changed(state, window);
        Some(LRESULT(0))
    } else if code == ILVN_GOT_FOCUS {
        // Waiting for the 2nd key of a two-stroke sequence (#1351) is not carried over to the
        // view that gained focus.
        crate::presentation::windows::window_state::KeyPrefixController::cancel(state);
        state.ui.layout_state.last_focused_pane =
            crate::presentation::windows::window_state::FocusedPane::TreeView;
        if let Some(tv) = &state.ui.tree_view_state.view {
            state.ui.last_focused_hwnd = Some(tv.get_handle());
        }
        // The operation target is decided by the focused pane (#677). The moment focus moves to
        // the tree, the target changes to the tree's selected node, so the button availability is
        // recomputed even if the selection itself did not move. Relying only on the selection
        // change notification would leave the availability stale when focus merely moves to an
        // already selected node.
        StatusUiController::update_command_states(state);
        Some(LRESULT(0))
    } else if code == ILVN_EXPAND_NEEDED {
        handle_expand_needed(state, window);
        Some(LRESULT(0))
    } else if code == ILVN_TREE_EXPANSION_CHANGED {
        // Re-following of the watcher (#537) and submitting role resolution for visible nodes
        // (#1104).
        TreeController::on_tree_expansion_changed(state, window);
        Some(LRESULT(0))
    } else if code == ILVN_VIEWPORT_CHANGED {
        // The visible range changed by scrolling/resizing. Submit the icons of the newly visible
        // nodes as role resolution jobs, and cancel the in-flight ones that are out of range
        // (#477).
        TreeController::submit_role_resolves_for_visible_tree_nodes(state);
        Some(LRESULT(0))
    } else if code == ILVN_DROP {
        handle_drop(state, window);
        Some(LRESULT(0))
    } else if code == ILVN_RENAME_COMMIT {
        handle_rename_commit(state, window);
        Some(LRESULT(0))
    } else if code == ILVN_MIDDLE_CLICK {
        handle_middle_click(state, window);
        Some(LRESULT(0))
    } else if code == ILVN_TREE_MODIFIER_CLICK {
        handle_modifier_click(state, window);
        Some(LRESULT(0))
    } else if code == ILVN_ITEM_ACTIVATED {
        // Enter (#1898). Normally the move has already happened at the time of selection, so
        // nothing is done. While locked, selection does not drive navigation, so this is the only
        // entry that moves to the selected node.
        if TreeController::is_locked(state) {
            navigate_to_selected_node(state, window);
        }
        Some(LRESULT(0))
    } else if code == ILVN_BACKSPACE && TreeController::is_locked(state) {
        // While locked (#1898), align with "select but do not open", and move only the selection
        // to the parent node on the tree. The parent is the parent in the tree structure, not
        // `VirtualPath::parent` — for a node directly under a section (Pinned, etc.) the path's
        // parent and the tree's parent are different things, and the path's parent may not be in
        // the tree. At a top node (no parent) nothing is done. It is a programmatic selection, so
        // no selection change notification is emitted, and only the command availability is made
        // to follow. Even while narrowing (#1447), the parent does not go out of view — the
        // ancestors of a displayed node always remain (`has_shown_child` of `TreeItemModel`).
        if let Some(tv) = &state.ui.tree_view_state.view
            && let Some(parent) = tv.selected_node().and_then(|n| tv.node_parent(n))
        {
            tv.select_node(parent);
            StatusUiController::update_command_states(state);
        }
        Some(LRESULT(0))
    } else if code == ILVN_BACKSPACE {
        // BackSpace while the tree has focus moves to the parent of the highlighted selected node
        // (#656). By basing it on the selected node rather than current_path, the user can climb
        // correctly from the node being looked at even when current_path and the selection
        // diverge, e.g. when an unauthenticated cloud node is selected (only a sign-in
        // confirmation is shown and no navigation happens). At a top node with no parent (Home /
        // Drives / Network / Recycle Bin, the cloud:// header) nothing is done.
        if let Some(selected) = TreeController::get_tree_selected_vpath(state)
            && let Some(parent) = selected.parent()
        {
            let active_idx = state.ui.pane_manager.active_pane_index();
            NavigationController::navigate_to_path(
                state,
                window,
                active_idx,
                parent,
                selected.file_name(),
            );
        }
        Some(LRESULT(0))
    } else {
        None
    }
}

/// Middle click (`ILVN_MIDDLE_CLICK`, #1418). Opens the node under the cursor in a background
/// new tab of the **active pane**.
///
/// The tree does not move the selection (it does not come with `ILVN_TREE_SELECTION_CHANGED`),
/// so the target is not the selected node but the **middle-clicked node** that the view noted.
/// Any number of tabs can be opened without moving the highlight.
///
/// Unlike the file list side (`listview_notify_handler::handle_middle_click`), there is no need
/// to exclude synthetic listings — the tree holds a settled `VirtualPath` in `item_map`, and has
/// no step that derives one by joining an item name. The destination is the same path the tree
/// would navigate to on a left click.
fn handle_middle_click(state: &mut WindowState, window: windows::Win32::Foundation::HWND) {
    let Some(node) = state
        .ui
        .tree_view_state
        .view
        .as_ref()
        .and_then(|tv| tv.take_pending_middle_click_node())
    else {
        return;
    };
    open_node_in_background_tab(state, window, node);
}

/// Left click with a modifier key (`ILVN_TREE_MODIFIER_CLICK`, #1468). Opens the clicked node in
/// a background new tab of the **active pane** for `Alt`, or in **the other pane** for `Ctrl`.
///
/// As with the middle click ([`handle_middle_click`]), the target is not the selected node but
/// the **clicked node** that the view noted — a click with a modifier key does not move the
/// selection, so deriving it from the selected node would open a place that was not clicked.
///
/// The `Alt` side merges into the same [`open_node_in_background_tab`] as the middle click. Only
/// the way of pressing differs, and "that folder into a background tab" is the same operation,
/// so no branch is created where the setting `new_tab_find_existing` (#1712) or the lazy-load
/// convention differs on only one side.
fn handle_modifier_click(state: &mut WindowState, window: windows::Win32::Foundation::HWND) {
    use crate::presentation::itemviews::item_list_view::ModifierClickAction;

    let Some((node, action)) = state
        .ui
        .tree_view_state
        .view
        .as_ref()
        .and_then(|tv| tv.take_pending_modifier_click_node())
    else {
        return;
    };
    match action {
        ModifierClickAction::BackgroundTab => open_node_in_background_tab(state, window, node),
        ModifierClickAction::OtherPane => {
            let Some(path) = state.ui.tree_view_state.item_map.get(&node).cloned() else {
                return;
            };
            // Creating the 2 panes when in single-pane display is the responsibility of the merge
            // point (#1496). From the clicking side it is only "created if there is no place to
            // open it", and no branch is needed here.
            NavigationController::open_path_in_other_pane(state, window, path);
        }
    }
}

/// Opens the folder that node `node` points to in a background new tab of the active pane.
/// The common route of the middle click (#1418) and `Alt+click` (#1468).
fn open_node_in_background_tab(
    state: &mut WindowState,
    window: windows::Win32::Foundation::HWND,
    node: usize,
) {
    let Some(path) = state.ui.tree_view_state.item_map.get(&node).cloned() else {
        return;
    };
    let pane_index = state.ui.pane_manager.active_pane_index();
    unsafe {
        crate::presentation::keyboard::tab_ops::open_path_in_background_tab(
            state, window, pane_index, path,
        );
    }
}

/// The drop commit of an internal D&D (#587) (`ILVN_DROP`, the tree is the source). Takes the
/// commit information from the tree view and submits the transfer.
fn handle_drop(state: &mut WindowState, window: windows::Win32::Foundation::HWND) {
    let Some(drop) = state
        .ui
        .tree_view_state
        .view
        .as_ref()
        .and_then(|tv| tv.take_pending_drop())
    else {
        return;
    };
    crate::presentation::windows::window_state::FileOperationController::handle_internal_drop(
        state, window, drop,
    );
}

/// The commit of the tree's inline rename (#1050) (`ILVN_RENAME_COMMIT`). Takes
/// `(node handle, new name)` from the view and sends it to the same rename job submission
/// (including Undo registration) as the dialog route.
fn handle_rename_commit(state: &mut WindowState, window: windows::Win32::Foundation::HWND) {
    let Some((node, new_name)) = state
        .ui
        .tree_view_state
        .view
        .as_ref()
        .and_then(|tv| tv.take_pending_rename_node())
    else {
        return;
    };
    crate::presentation::windows::window_state::FileOperationController::commit_inline_rename_tree(
        state, window, node, new_name,
    );
}

/// Navigates to the selected node. A container / cloud root is not navigated to; a sign-in
/// confirmation, etc. is done instead.
fn handle_selection_changed(state: &mut WindowState, window: windows::Win32::Foundation::HWND) {
    if state.ui.tree_view_state.ignore_selection_change {
        return;
    }
    // While locked (#1898), moving the selection does not navigate. The target (= the selected
    // node) did change, so only the command availability (e.g. rename is not enabled on a pseudo
    // node) is made to follow. Normally the completion of the destination's enumeration takes
    // care of this, but no move happens while locked, so it is called here directly.
    if TreeController::is_locked(state) {
        StatusUiController::update_command_states(state);
        return;
    }
    navigate_to_selected_node(state, window);
}

/// Navigates the active pane to the selected node. Shared by a normal selection change and by
/// Enter while locked (#1898). For a cloud node that is not signed in, a sign-in confirmation is
/// shown and no move is made.
fn navigate_to_selected_node(state: &mut WindowState, window: windows::Win32::Foundation::HWND) {
    let Some(node) = state
        .ui
        .tree_view_state
        .view
        .as_ref()
        .and_then(|tv| tv.selected_node())
    else {
        return;
    };
    let Some(vpath) = state.ui.tree_view_state.item_map.get(&node).cloned() else {
        return;
    };

    let active_idx = state.ui.pane_manager.active_pane_index();

    // A cloud root / placeholder shows a sign-in confirmation when not signed in.
    if let VirtualPath::Physical(p) = &vpath {
        let s = p.to_string_lossy();
        // sharepoint-root:// / sharepoint-site:// are pseudo file systems that enumerate the
        // registered sites / libraries in the ListView (#609). The top node shows the libraries
        // of the registered sites + the default site, and a site node shows that site's document
        // libraries. If authenticated, it does not return and flows to navigate_to_path at the
        // end. If not authenticated, as before, it shows the sign-in confirmation dialog and
        // returns.
        // onedrive-root:// likewise is a pseudo file system that enumerates Personal/Business
        // (#608).
        if s == "sharepoint-root://" || s.starts_with("sharepoint-site://") {
            let is_authed = state
                .services
                .auth_services
                .get(ServiceType::SharePoint)
                .as_ref()
                .and_then(|a| a.is_authenticated().ok())
                .unwrap_or(false);
            if !is_authed {
                confirm_login_if_needed(state, window, LoginTarget::SharePointRoot);
                return;
            }
            // Authenticated: fall through and enumerate into the ListView with navigate_to_path.
        }
        if s == ONEDRIVE_PERSONAL_PATH {
            confirm_login_if_needed(state, window, LoginTarget::OneDrivePersonal);
            return;
        }
        if s == ONEDRIVE_BUSINESS_PATH {
            confirm_login_if_needed(state, window, LoginTarget::OneDriveBusiness);
            return;
        }
    }
    if let VirtualPath::Dropbox { .. } = &vpath
        && confirm_dropbox_login_if_needed(state, window)
    {
        return;
    }
    if let VirtualPath::PCloud { .. } = &vpath
        && confirm_pcloud_login_if_needed(state, window)
    {
        return;
    }
    if let VirtualPath::GoogleDrive { .. } = &vpath
        && confirm_google_drive_login_if_needed(state, window)
    {
        return;
    }
    if let VirtualPath::Box { .. } = &vpath
        && confirm_box_login_if_needed(state, window)
    {
        return;
    }

    // Even for a UNC share root, the SMB preparation (`preflight_unc`) is **not applied**
    // (#1489). A selection change happens even when the arrow keys merely pass over a node, so
    // for every unconnected share a reachability check (up to the budget) and a connection would
    // run on the UI thread, and for a share that needs credentials a connection dialog would
    // appear every time it is passed. The enumeration is a background job, so if it cannot
    // connect it only becomes an error in the file list. Credentials are entered by opening the
    // row in the file list (Enter / double click) or from the address bar.

    // Using the VirtualPath from item_map directly keeps the display name (name).
    // Drawing and history registration are consolidated in handle_list_dir_complete.
    if state.ui.search_state.is_searching {
        SearchController::end_search(state, window);
    }
    NavigationController::navigate_to_path(state, window, active_idx, vpath, None);
}

/// Lazily populates the children of an expanded, not-yet-loaded node.
fn handle_expand_needed(state: &mut WindowState, window: windows::Win32::Foundation::HWND) {
    let Some(node) = state
        .ui
        .tree_view_state
        .view
        .as_ref()
        .and_then(|tv| tv.take_pending_expand())
    else {
        return;
    };
    let Some(vpath) = state.ui.tree_view_state.item_map.get(&node).cloned() else {
        return;
    };
    let path_buf = vpath.to_path_buf();
    TreeController::populate_tree_children(state, window, node, &path_buf);
    // Programmatic expansion does not come here, so this load is the user's (#3330).
    TreeController::note_user_expansion(state, node);
}

/// The kind of target for a sign-in confirmation.
pub(crate) enum LoginTarget {
    SharePointRoot,
    OneDrivePersonal,
    OneDriveBusiness,
}

/// For each SharePoint / OneDrive root that is not signed in, **posts** a sign-in confirmation
/// dialog, and starts the sign-in flow on confirmation (#1957).
///
/// The gatekeeper for whether to ask (whether it is unauthenticated) stays here, and everything
/// from asking onward is handled by [`AuthenticationOrchestrator::confirm_and_login`].
/// `MessageBoxW` also dispatches an already posted `AppMessage` to the `wnd_proc` of the same
/// thread inside the OS, so showing it while holding `&mut WindowState` would overlap exclusive
/// references.
pub(crate) fn confirm_login_if_needed(
    state: &WindowState,
    window: windows::Win32::Foundation::HWND,
    target: LoginTarget,
) {
    use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;

    let request = login_request(target);
    let authed = state
        .services
        .auth_services
        .get(request.auth_service)
        .as_ref()
        .and_then(|a| a.is_authenticated().ok())
        .unwrap_or(false);
    if authed {
        return;
    }
    AuthenticationOrchestrator::post_login_confirm(window, request);
}

/// Builds the sign-in confirmation request from a [`LoginTarget`] (#1957).
///
/// **`auth_service` and `login_service` differ only for OneDrive Business** — `AuthService` is
/// looked up with the `OneDriveBusiness` key, and the authentication itself runs as SharePoint
/// (paired with the premise on the `app_messages.rs` side that `AppMessage::
/// LoginSuccess(OneDriveBusiness)` never comes). Mixing up the order of the arguments does not
/// fail on types, so the correspondence is pinned directly by
/// [`the_login_request_keeps_the_business_split`].
///
/// [`the_login_request_keeps_the_business_split`]: tests::the_login_request_keeps_the_business_split
fn login_request(target: LoginTarget) -> CloudLoginRequest {
    match target {
        LoginTarget::SharePointRoot => CloudLoginRequest {
            auth_service: ServiceType::SharePoint,
            login_service: ServiceType::SharePoint,
            label: "SharePoint".to_string(),
            log_name: "SharePoint/OneDrive Business",
            pending: PendingAfterLogin::SharepointRootExpand,
        },
        LoginTarget::OneDrivePersonal => CloudLoginRequest {
            auth_service: ServiceType::OneDrivePersonal,
            login_service: ServiceType::OneDrivePersonal,
            label: "OneDrive Personal".to_string(),
            log_name: "OneDrive Personal",
            pending: PendingAfterLogin::OneDrive(OneDrivePending::Personal),
        },
        LoginTarget::OneDriveBusiness => CloudLoginRequest {
            auth_service: ServiceType::OneDriveBusiness,
            login_service: ServiceType::SharePoint,
            label: "OneDrive Business".to_string(),
            log_name: "SharePoint/OneDrive Business",
            pending: PendingAfterLogin::OneDrive(OneDrivePending::Business),
        },
    }
}

/// If the Dropbox root is not signed in, posts a sign-in confirmation and starts the sign-in
/// flow on confirmation. Returns `true` if not signed in (it should not be navigated to).
pub(crate) fn confirm_dropbox_login_if_needed(
    state: &WindowState,
    window: windows::Win32::Foundation::HWND,
) -> bool {
    use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
    use crate::presentation::windows::main_window::app_message::PendingAfterLogin;

    let is_authed = state
        .services
        .auth_services
        .get(ServiceType::Dropbox)
        .as_ref()
        .and_then(|a| a.is_authenticated().ok())
        .unwrap_or(false);
    if is_authed {
        return false;
    }
    AuthenticationOrchestrator::post_login_confirm(
        window,
        CloudLoginRequest {
            auth_service: ServiceType::Dropbox,
            login_service: ServiceType::Dropbox,
            label: "Dropbox".to_string(),
            log_name: "Dropbox",
            pending: PendingAfterLogin::None,
        },
    );
    true
}

/// If the pCloud root is not signed in, posts a sign-in confirmation and starts the sign-in flow
/// on confirmation (#2534). Returns `true` if not signed in (it should not be navigated to).
/// Registering credentials is not needed, so there is no "not configured" guidance like Box has,
/// and it has the same form as Dropbox (decided by the authentication state).
pub(crate) fn confirm_pcloud_login_if_needed(
    state: &WindowState,
    window: windows::Win32::Foundation::HWND,
) -> bool {
    use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
    use crate::presentation::windows::main_window::app_message::PendingAfterLogin;

    let is_authed = state
        .services
        .auth_services
        .get(ServiceType::PCloud)
        .as_ref()
        .and_then(|a| a.is_authenticated().ok())
        .unwrap_or(false);
    if is_authed {
        return false;
    }
    AuthenticationOrchestrator::post_login_confirm(
        window,
        CloudLoginRequest {
            auth_service: ServiceType::PCloud,
            login_service: ServiceType::PCloud,
            label: "pCloud".to_string(),
            log_name: "pCloud",
            pending: PendingAfterLogin::None,
        },
    );
    true
}

/// If the Google Drive root is not signed in, posts a sign-in confirmation and starts the sign-in
/// flow on confirmation. Returns `true` if not signed in (it should not be navigated to). To
/// match the behavior on expansion (`populate_tree_children`), the not-signed-in determination
/// is made by whether `cloud_fs.google_drive()` exists.
pub(crate) fn confirm_google_drive_login_if_needed(
    state: &WindowState,
    window: windows::Win32::Foundation::HWND,
) -> bool {
    use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
    use crate::presentation::windows::main_window::app_message::PendingAfterLogin;

    if state.services.cloud_fs.google_drive().is_some() {
        return false;
    }
    AuthenticationOrchestrator::post_login_confirm(
        window,
        CloudLoginRequest {
            auth_service: ServiceType::GoogleDrive,
            login_service: ServiceType::GoogleDrive,
            label: "Google Drive".to_string(),
            log_name: "Google Drive",
            pending: PendingAfterLogin::None,
        },
    );
    true
}

/// If the Box root is not signed in, posts a sign-in confirmation and starts the sign-in flow on
/// confirmation. Returns `true` if not signed in (it should not be navigated to). To match the
/// behavior on expansion (`populate_tree_children`), the not-signed-in determination is made by
/// whether `cloud_fs.box_storage()` exists.
pub(crate) fn confirm_box_login_if_needed(
    state: &WindowState,
    window: windows::Win32::Foundation::HWND,
) -> bool {
    use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
    use crate::presentation::windows::main_window::app_message::PendingAfterLogin;

    if state.services.cloud_fs.box_storage().is_some() {
        return false;
    }
    AuthenticationOrchestrator::post_login_confirm(
        window,
        CloudLoginRequest {
            auth_service: ServiceType::Box,
            login_service: ServiceType::Box,
            label: "Box".to_string(),
            log_name: "Box",
            pending: PendingAfterLogin::None,
        },
    );
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::mocks::MockTreeView;
    use std::path::PathBuf;
    use windows::Win32::Foundation::HWND;

    /// Pins down that in a sign-in confirmation request, **the key used to look up `AuthService`
    /// and the kind that runs the authentication are different** (#1957).
    ///
    /// They differ only for OneDrive Business — `AuthService` is looked up with the
    /// `OneDriveBusiness` key, and the authentication itself runs as SharePoint. Both are
    /// `ServiceType`, so mixing up the two in [`login_request`] **does not fail on types**. If
    /// they are mixed up, `AppMessage::LoginSuccess(OneDriveBusiness)` is sent, the premise in
    /// `app_messages.rs` that "the SharePoint sign-in also covers Business" breaks, and nothing
    /// opens even though the user accepted.
    ///
    /// The label (the dialog body) and the log name are also **different things**, so they are
    /// checked together. The SharePoint root asks with "SharePoint" while its log name is
    /// "SharePoint/OneDrive Business".
    #[test]
    fn the_login_request_keeps_the_business_split() {
        let sp = login_request(LoginTarget::SharePointRoot);
        assert_eq!(sp.auth_service, ServiceType::SharePoint);
        assert_eq!(sp.login_service, ServiceType::SharePoint);
        assert_eq!(sp.label, "SharePoint");
        assert_eq!(sp.log_name, "SharePoint/OneDrive Business");
        assert!(matches!(
            sp.pending,
            PendingAfterLogin::SharepointRootExpand
        ));

        let personal = login_request(LoginTarget::OneDrivePersonal);
        assert_eq!(personal.auth_service, ServiceType::OneDrivePersonal);
        assert_eq!(personal.login_service, ServiceType::OneDrivePersonal);
        assert_eq!(personal.label, "OneDrive Personal");
        assert!(matches!(
            personal.pending,
            PendingAfterLogin::OneDrive(OneDrivePending::Personal)
        ));

        let business = login_request(LoginTarget::OneDriveBusiness);
        assert_eq!(
            business.auth_service,
            ServiceType::OneDriveBusiness,
            "`AuthService` is looked up with the Business key"
        );
        assert_eq!(
            business.login_service,
            ServiceType::SharePoint,
            "authentication runs as SharePoint (`LoginSuccess(OneDriveBusiness)` never comes)"
        );
        assert_eq!(business.label, "OneDrive Business");
        assert!(matches!(
            business.pending,
            PendingAfterLogin::OneDrive(OneDrivePending::Business)
        ));
    }

    /// Sets up a tree with node 0 = `C:\dir`, and plants the pending middle-click value.
    fn setup(pending: Option<usize>) -> WindowState {
        let mut state = create_test_state();
        let node = FileItem::new(
            "dir".to_string(),
            PathBuf::from(r"C:\dir"),
            FileType::Directory,
            0,
            None,
            0,
        );
        let tv = MockTreeView::new(vec![node]);
        *tv.pending_middle_click.lock().unwrap() = pending;
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(0, VirtualPath::Physical(PathBuf::from(r"C:\dir")));
        state
    }

    fn send_middle_click(state: &mut WindowState) {
        unsafe {
            handle(
                state,
                HWND(std::ptr::null_mut()),
                LPARAM(0),
                std::ptr::null(),
                ILVN_MIDDLE_CLICK,
            );
        }
    }

    /// A middle click in the tree opens a background new tab in the active pane (#1418).
    /// **The target is the middle-clicked node, not the selected node** — the tree does not move
    /// the selection on a middle click, so looking at the selection would always open the
    /// highlighted row.
    #[test]
    fn middle_clicking_a_node_opens_a_background_tab_in_the_active_pane() {
        let mut state = setup(Some(0));
        // The selection stays elsewhere (unselected). We check that the middle-clicked node is
        // the one that opens.
        assert_eq!(
            state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .and_then(|tv| tv.selected_node()),
            None,
            "premise: a middle click does not move the selection"
        );

        send_middle_click(&mut state);

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            2,
            "one tab should be added to the active pane"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].tabs[1]
                .navigator
                .get_current_path(),
            &VirtualPath::Physical(PathBuf::from(r"C:\dir")),
            "the added tab should point to the path in `item_map`"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            0,
            "the displayed tab does not switch"
        );
    }

    /// A middle click that did not hit a row (no pending value) does nothing.
    #[test]
    fn middle_click_without_a_target_node_opens_nothing() {
        let mut state = setup(None);

        send_middle_click(&mut state);

        assert_eq!(state.ui.pane_manager.panes[0].tabs.len(), 1);
    }

    /// The notification-side convention of the tree selection lock (#1898). The tree has one
    /// `C:\dir\sub` under `C:\dir` (node 0), and starts with `sub` selected.
    mod tree_lock {
        use super::*;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::presentation::windows::window_state::tree_view_state::NodeHandle;

        const SUB: &str = r"C:\dir\sub";

        /// Returns: `(state, receiver of enumeration requests, the node of sub)`.
        fn setup_locked(
            locked: bool,
        ) -> (
            WindowState,
            std::sync::mpsc::Receiver<VirtualPath>,
            NodeHandle,
        ) {
            let mut state = setup(None);
            let sub = {
                let tv = state.ui.tree_view_state.view.as_ref().unwrap();
                tv.expand_node(0);
                let kids = tv.set_children(
                    0,
                    vec![FileItem::new(
                        "sub".to_string(),
                        PathBuf::from(SUB),
                        FileType::Directory,
                        0,
                        None,
                        0,
                    )],
                );
                tv.select_node(kids[0]);
                kids[0]
            };
            state
                .ui
                .tree_view_state
                .item_map
                .insert(sub, VirtualPath::Physical(PathBuf::from(SUB)));
            state.ui.tree_view_state.locked = locked;
            let rx = attach_listing_job_manager(&mut state);
            (state, rx, sub)
        }

        fn send(state: &mut WindowState, code: u32) {
            let consumed = unsafe {
                handle(
                    state,
                    HWND(std::ptr::null_mut()),
                    LPARAM(0),
                    std::ptr::null(),
                    code,
                )
            };
            assert!(
                consumed.is_some(),
                "the tree handler should consume it: {code:#x}"
            );
        }

        fn active_pane_moving(state: &WindowState) -> bool {
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some()
        }

        fn selected(state: &WindowState) -> Option<NodeHandle> {
            state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .and_then(|tv| tv.selected_node())
        }

        /// While locked, a selection change does not navigate.
        ///
        /// **Fails when**: the lock check in `handle_selection_changed` is missing. As a control,
        /// it also checks that, when not locked, the same notification moves to the selected
        /// node.
        #[test]
        fn locked_tree_selection_does_not_navigate() {
            let (mut state, rx, _) = setup_locked(true);
            send(&mut state, ILVN_TREE_SELECTION_CHANGED);
            assert!(
                !active_pane_moving(&state),
                "the pane should not move while locked"
            );
            assert!(
                rx.try_recv().is_err(),
                "no enumeration request should be issued either"
            );

            let (mut control, rx, _) = setup_locked(false);
            send(&mut control, ILVN_TREE_SELECTION_CHANGED);
            assert_eq!(
                rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                    .expect("control: when not locked, it moves to the selected node"),
                VirtualPath::Physical(PathBuf::from(SUB))
            );
            assert!(active_pane_moving(&control));
        }

        /// Enter while locked moves to the selected node. Without the lock, Enter does nothing
        /// (the move already happened at selection time; navigating again would re-show the
        /// confirmation for a cloud that is not signed in).
        ///
        /// **Fails when**: `ILVN_ITEM_ACTIVATED` is not handled (the entry that moves while
        /// locked disappears) / it moves without checking whether the lock is on.
        #[test]
        fn enter_on_locked_tree_opens_the_selected_node() {
            let (mut state, rx, _) = setup_locked(true);
            send(&mut state, ILVN_ITEM_ACTIVATED);
            assert_eq!(
                rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                    .expect("Enter while locked should submit an enumeration of the selected node"),
                VirtualPath::Physical(PathBuf::from(SUB))
            );
            assert!(active_pane_moving(&state));

            let (mut unlocked, rx, _) = setup_locked(false);
            send(&mut unlocked, ILVN_ITEM_ACTIVATED);
            assert!(
                !active_pane_moving(&unlocked),
                "without the lock, Enter does nothing"
            );
            assert!(rx.try_recv().is_err());
        }

        /// BackSpace while locked moves only the selection to the parent node on the tree. At a
        /// top node it does nothing.
        ///
        /// **Fails when**: it navigates to the parent folder as before / it does not move the
        /// selection.
        #[test]
        fn backspace_on_locked_tree_selects_the_parent_without_navigating() {
            let (mut state, rx, _) = setup_locked(true);

            send(&mut state, ILVN_BACKSPACE);
            assert_eq!(
                selected(&state),
                Some(0),
                "the selection should move to the parent node C:\\dir"
            );
            assert!(!active_pane_moving(&state), "it should not navigate");
            assert!(rx.try_recv().is_err());

            send(&mut state, ILVN_BACKSPACE);
            assert_eq!(selected(&state), Some(0), "nothing happens at a top node");
            assert!(!active_pane_moving(&state));
        }
    }

    /// Modifier-key click (#1468). The pending value is planted as a `(node, intent)` pair.
    mod modifier_click {
        use super::*;
        use crate::presentation::itemviews::item_list_view::ModifierClickAction;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, push_second_pane,
        };

        /// Sets up a tree with node 0 = `C:\dir`, and plants the pending modifier-click value.
        fn setup_modifier(pending: Option<(usize, ModifierClickAction)>) -> WindowState {
            // The contents of `item_map` can be the same as in `setup`. Only the tree is
            // replaced with one that has the pending modifier-click value set (once it is put
            // into a `Box<dyn TreeViewOperation>`, its inside cannot be touched).
            let mut state = setup(None);
            let node = FileItem::new(
                "dir".to_string(),
                PathBuf::from(r"C:\dir"),
                FileType::Directory,
                0,
                None,
                0,
            );
            let tv = MockTreeView::new(vec![node]);
            *tv.pending_modifier_click.lock().unwrap() = pending;
            state.ui.tree_view_state.view = Some(Box::new(tv));
            state
        }

        fn send_modifier_click(state: &mut WindowState) {
            unsafe {
                handle(
                    state,
                    HWND(std::ptr::null_mut()),
                    LPARAM(0),
                    std::ptr::null(),
                    ILVN_TREE_MODIFIER_CLICK,
                );
            }
        }

        /// `Alt+click` is, like the middle click, a **background** new tab of the active pane. The
        /// displayed tab does not switch.
        #[test]
        fn alt_click_opens_a_background_tab_in_the_active_pane() {
            let mut state = setup_modifier(Some((0, ModifierClickAction::BackgroundTab)));

            send_modifier_click(&mut state);

            assert_eq!(
                state.ui.pane_manager.panes[0].tabs.len(),
                2,
                "one tab should be added to the active pane"
            );
            assert_eq!(
                state.ui.pane_manager.panes[0].tabs[1]
                    .navigator
                    .get_current_path(),
                &VirtualPath::Physical(PathBuf::from(r"C:\dir")),
                "the added tab should point to the path in `item_map`"
            );
            assert_eq!(
                state.ui.pane_manager.panes[0].active_tab_index(),
                0,
                "the displayed tab does not switch"
            );
        }

        /// `Ctrl+click` moves **the other pane**. Neither the tab nor the displayed destination of
        /// the active pane moves (the same convention as #869 / #1714). If this were reversed, the
        /// display on the clicked side would jump.
        #[test]
        fn ctrl_click_navigates_the_other_pane() {
            let mut state = setup_modifier(Some((0, ModifierClickAction::OtherPane)));
            push_second_pane(&mut state);
            let rx = attach_listing_job_manager(&mut state);

            send_modifier_click(&mut state);

            let requested = rx
                .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
                .expect("an enumeration request to the opposite pane should be submitted");
            assert_eq!(
                requested,
                VirtualPath::Physical(PathBuf::from(r"C:\dir")),
                "it should go to the path of the clicked node"
            );
            assert!(
                state.ui.pane_manager.panes[1]
                    .active_tab()
                    .in_flight_listing
                    .is_some(),
                "the opposite pane should move"
            );
            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .in_flight_listing
                    .is_none(),
                "the active pane should not move"
            );
            assert_eq!(
                state.ui.pane_manager.panes[0].tabs.len(),
                1,
                "no tab should be added (the new tab is the Alt side)"
            );
        }

        /// A modifier-key click that did not hit a row (no pending value) does nothing.
        #[test]
        fn modifier_click_without_a_target_node_does_nothing() {
            let mut state = setup_modifier(None);
            push_second_pane(&mut state);
            let rx = attach_listing_job_manager(&mut state);

            send_modifier_click(&mut state);

            assert_eq!(state.ui.pane_manager.panes[0].tabs.len(), 1);
            assert!(
                rx.try_recv().is_err(),
                "no enumeration request to the opposite pane should be issued either"
            );
        }
    }
}
