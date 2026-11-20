use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, PopupMenuKind, post_app_message,
};
use crate::presentation::windows::window_state::NavigationController;
use crate::presentation::windows::window_state::tab_set_menu::TabSetPurpose;
use crate::presentation::windows::window_state::{
    WindowState, file_execute_controller::FileExecuteController,
    search_controller::SearchController,
};
use windows::Win32::Foundation::{HWND, LRESULT};

pub struct NavigationHandler;

dispatch_commands! {
    /// Exit, navigation and tab operations.
    NavigationHandler(window, state, id_val);

    // New window (#798). Builds it with the active tab's current location as the first tab of the
    // left pane. **Build it only after posting** — we are holding `&mut WindowState` here, and
    // `CreateWindowExW` delivers messages synchronously to this window from the new window's
    // `WM_CREATE` (the doc of `AppMessage::OpenWindow`).
    menu::IDM_FILE_NEW_WINDOW => {
        use crate::presentation::windows::window_state::startup_tabs::StartupTabs;
        let active_idx = state.ui.pane_manager.active_pane_index();
        let here = state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();
        crate::presentation::windows::main_window::app_message::post_app_message(
            window,
            crate::presentation::windows::main_window::app_message::AppMessage::OpenWindow(
                crate::presentation::windows::window_state::WindowOpen::Tabs(
                    StartupTabs::single(here),
                ),
            ),
        );
    }

    // "Exit" ends the process = closes **all windows** (#798). Closing only this window is the
    // side of the Esc confirmation, the × button and Alt+F4. It uses the same merge point as the
    // tray's "Exit", `resident::quit_all` (#1441) — it sets the exit mark and then **posts**
    // `WM_CLOSE` to the windows of the ledger. We are holding `&mut WindowState` here, and calling
    // `DestroyWindow` synchronously would make `WM_DESTROY` drop this state with `Box::from_raw`.
    // Even when the ledger is empty (tests), it closes itself.
    menu::IDM_FILE_EXIT => {
        crate::presentation::windows::resident::quit_all(Some(window));
    }

    // ===== Navigation (#878 keyboard bindings) =====
    // Goto (L) and root (\) share their route with Enter's handle_return_key, so the
    // implementation lives on the keyboard module side and is delegated to from here.
    menu::IDM_NAV_GOTO => {
        crate::presentation::keyboard::KeyboardHandler::request_goto_dialog(window);
    }
    menu::IDM_NAV_ROOT => {
        crate::presentation::keyboard::KeyboardHandler::navigate_to_drive_root(state, window);
    }

    // ===== Navigation history (#900) =====
    // The main entry point is the mouse side button (`WM_APPCOMMAND`, `main_window/input.rs`).
    // If the history is empty, `prepare_go_back` / `prepare_go_forward` fall back to a re-listing.
    menu::IDM_NAV_BACK => {
        let active_idx = state.ui.pane_manager.active_pane_index();
        NavigationController::navigate_go_back(state, window, active_idx);
    }
    menu::IDM_NAV_FORWARD => {
        let active_idx = state.ui.pane_manager.active_pane_index();
        NavigationController::navigate_go_forward(state, window, active_idx);
    }
    // Go to place (#1425). Like the tab list, it is a mode switch of the Omnibar with no modal
    // loop, so it may be opened here while holding `&mut WindowState`.
    menu::IDM_NAV_GO_TO_PLACE => {
        crate::presentation::windows::window_state::OmnibarController::activate_go(state, window);
    }
    // The history list popup (#1389). **Open it only after posting** (#1725) — we are holding
    // `&mut WindowState` here, and the popup's modal loop would overlap that borrow.
    menu::IDM_NAV_HISTORY_LIST => {
        crate::presentation::windows::main_window::app_message::post_app_message(
            window,
            crate::presentation::windows::main_window::app_message::AppMessage::ShowPopupMenu(
                crate::presentation::windows::main_window::app_message::PopupMenuKind::NavHistory,
            ),
        );
    }

    // ===== Cycling to the previous / next available drive (#1491) =====
    menu::IDM_NAV_PREV_DRIVE => {
        NavigationController::cycle_drive(state, window, false);
    }
    menu::IDM_NAV_NEXT_DRIVE => {
        NavigationController::cycle_drive(state, window, true);
    }

    // ===== Path sync between the 2 panes (#869) =====
    menu::IDM_PANE_SYNC_TO_OTHER => {
        NavigationController::sync_pane_path(state, window, true);
    }
    menu::IDM_PANE_SYNC_FROM_OTHER => {
        NavigationController::sync_pane_path(state, window, false);
    }

    // ===== Continuous path sync (#1432) =====
    menu::IDM_VIEW_NAV_SYNC => {
        NavigationController::toggle_nav_sync(state, window);
    }

    // ===== Swapping what the 2 panes show (#1393) =====
    menu::IDM_PANE_SWAP => {
        NavigationController::swap_pane_paths(state, window);
    }

    // ===== Open the folder under the cursor in the other pane (#1496) =====
    menu::IDM_PANE_OPEN_IN_OTHER => {
        Self::open_focused_folder_in_other_pane(state, window);
    }

    // ===== One-touch focus switch to the opposite pane (#1404) =====
    menu::IDM_PANE_FOCUS_OTHER => {
        let active = state.ui.pane_manager.active_pane_index();
        let other = if active == 0 { 1 } else { 0 };
        Self::focus_pane_command(state, other, window);
    }
    menu::IDM_PANE_FOCUS_LEFT => {
        Self::focus_pane_command(state, 0, window);
    }
    menu::IDM_PANE_FOCUS_RIGHT => {
        Self::focus_pane_command(state, 1, window);
    }

    // ===== Tab operations (#878 keyboard bindings) =====
    menu::IDM_TAB_NEW => {
        unsafe { crate::presentation::keyboard::tab_ops::open_new_tab(state, window) };
    }
    menu::IDM_TAB_CLOSE => {
        unsafe { crate::presentation::keyboard::tab_ops::close_active_tab(state, window) };
    }
    menu::IDM_TAB_PREV => {
        unsafe { crate::presentation::keyboard::tab_ops::switch_tab(state, window, false) };
    }
    menu::IDM_TAB_NEXT => {
        unsafe { crate::presentation::keyboard::tab_ops::switch_tab(state, window, true) };
    }
    menu::IDM_TAB_OPEN_IN_NEW_TAB => {
        Self::open_focused_folder_in_new_tab(state, window);
    }

    // ===== Extended tab operations (#1428) =====
    menu::IDM_TAB_DUPLICATE => {
        unsafe { crate::presentation::keyboard::tab_ops::duplicate_active_tab(state, window) };
    }
    menu::IDM_TAB_MOVE_TO_OTHER_PANE => {
        unsafe {
            crate::presentation::keyboard::tab_ops::transfer_active_tab(
                state,
                window,
                crate::presentation::keyboard::tab_ops::TransferMode::Move,
            )
        };
    }
    menu::IDM_TAB_COPY_TO_OTHER_PANE => {
        unsafe {
            crate::presentation::keyboard::tab_ops::transfer_active_tab(
                state,
                window,
                crate::presentation::keyboard::tab_ops::TransferMode::Copy,
            )
        };
    }
    menu::IDM_TAB_CLOSE_OTHERS => {
        unsafe {
            crate::presentation::keyboard::tab_ops::close_tabs_around_active(
                state,
                window,
                crate::presentation::keyboard::tab_ops::CloseRange::Others,
            )
        };
    }
    menu::IDM_TAB_CLOSE_LEFT => {
        unsafe {
            crate::presentation::keyboard::tab_ops::close_tabs_around_active(
                state,
                window,
                crate::presentation::keyboard::tab_ops::CloseRange::Left,
            )
        };
    }
    menu::IDM_TAB_CLOSE_RIGHT => {
        unsafe {
            crate::presentation::keyboard::tab_ops::close_tabs_around_active(
                state,
                window,
                crate::presentation::keyboard::tab_ops::CloseRange::Right,
            )
        };
    }
    menu::IDM_TAB_REOPEN_CLOSED => {
        unsafe {
            crate::presentation::keyboard::tab_ops::reopen_closed_tab_in_active_pane(state, window)
        };
    }
    // Tab list (#1392). The Omnibar's mode switch is synchronous and has no modal loop, so it may
    // be opened here while holding `&mut WindowState` (the same as `:` of the command palette).
    menu::IDM_TAB_LIST => {
        crate::presentation::windows::window_state::OmnibarController::activate_tabs(state, window);
    }
    menu::IDM_TAB_MOVE_LEFT => {
        crate::presentation::keyboard::tab_ops::move_active_tab(state, false);
    }
    menu::IDM_TAB_MOVE_RIGHT => {
        crate::presentation::keyboard::tab_ops::move_active_tab(state, true);
    }
    // Selection by number is converted to 0-based before being passed (the `1` in the command
    // name is the "first" from the user's point of view).
    menu::IDM_TAB_SELECT_1 => {
        unsafe { crate::presentation::keyboard::tab_ops::select_tab_at(state, window, 0) };
    }
    menu::IDM_TAB_SELECT_2 => {
        unsafe { crate::presentation::keyboard::tab_ops::select_tab_at(state, window, 1) };
    }
    menu::IDM_TAB_SELECT_3 => {
        unsafe { crate::presentation::keyboard::tab_ops::select_tab_at(state, window, 2) };
    }
    menu::IDM_TAB_SELECT_4 => {
        unsafe { crate::presentation::keyboard::tab_ops::select_tab_at(state, window, 3) };
    }
    menu::IDM_TAB_SELECT_5 => {
        unsafe { crate::presentation::keyboard::tab_ops::select_tab_at(state, window, 4) };
    }
    menu::IDM_TAB_SELECT_6 => {
        unsafe { crate::presentation::keyboard::tab_ops::select_tab_at(state, window, 5) };
    }
    menu::IDM_TAB_SELECT_7 => {
        unsafe { crate::presentation::keyboard::tab_ops::select_tab_at(state, window, 6) };
    }
    menu::IDM_TAB_SELECT_8 => {
        unsafe { crate::presentation::keyboard::tab_ops::select_tab_at(state, window, 7) };
    }
    menu::IDM_TAB_SELECT_LAST => {
        unsafe { crate::presentation::keyboard::tab_ops::select_last_tab(state, window) };
    }
    // ===== Toggling the tab lock (#1395) =====
    menu::IDM_TAB_TOGGLE_LOCK => {
        let pane_index = state.ui.pane_manager.active_pane_index();
        if let Some(tab_index) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|pane| pane.active_tab_index())
        {
            crate::presentation::keyboard::tab_ops::toggle_tab_lock(state, pane_index, tab_index);
        }
    }

    // ===== Tab sets (#1396) =====
    // No arm opens a dialog or popup directly here (#1940 / #1725) — we are holding
    // `&mut WindowState`, and the modal loop would overlap that borrow.
    menu::IDM_TAB_SET_SAVE => {
        post_app_message(window, AppMessage::ShowModalDialog(ModalDialogKind::TabSetSave));
    }
    menu::IDM_TAB_SET_OPEN => {
        post_app_message(window, AppMessage::ShowPopupMenu(PopupMenuKind::TabSet(TabSetPurpose::Open)));
    }
    menu::IDM_TAB_SET_APPEND => {
        post_app_message(window, AppMessage::ShowPopupMenu(PopupMenuKind::TabSet(TabSetPurpose::Append)));
    }
    menu::IDM_TAB_SET_DELETE => {
        post_app_message(window, AppMessage::ShowPopupMenu(PopupMenuKind::TabSet(TabSetPurpose::Delete)));
    }

    // ===== Renaming a tab (#1437) =====
    // The dialog is not opened directly here (#1940) — only the active tab's path is fixed, and
    // the dialog is opened at the delivery destination of the modal post (`tab_ops::rename_tab`).
    menu::IDM_TAB_RENAME => {
        let pane_index = state.ui.pane_manager.active_pane_index();
        if let Some(path) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|pane| pane.tabs.get(pane.active_tab_index()))
            .map(|tab| tab.navigator.get_current_path().clone())
        {
            post_app_message(window, AppMessage::ShowModalDialog(ModalDialogKind::TabRename { path }));
        }
    }

    menu::IDM_FILE_OPEN => {
        Self::open_focused_item(state, window);
    }

    // ===== Cursor jump to the first / last item (#1390) =====
    // `Ctrl+Home`/`Ctrl+End`/`Ctrl+Shift+Home`/`Ctrl+Shift+End` are bound with `Scope::Any`, so
    // the target is dispatched by the side that has the focus (`last_focused_pane`).
    menu::IDM_CURSOR_FIRST => {
        Self::navigate_to_edge(state, false, false);
    }
    menu::IDM_CURSOR_LAST => {
        Self::navigate_to_edge(state, true, false);
    }
    menu::IDM_EXTEND_TO_FIRST => {
        Self::navigate_to_edge(state, false, true);
    }
    menu::IDM_EXTEND_TO_LAST => {
        Self::navigate_to_edge(state, true, true);
    }
}

impl NavigationHandler {
    /// Opens the folder under the cursor in a new tab in the background
    /// ([`menu::IDM_TAB_OPEN_IN_NEW_TAB`], #1418). It merges into the same
    /// [`tab_ops::open_path_in_background_tab`] as the middle click and the right-click menu.
    ///
    /// The target is resolved by [`focused_folder_target`] (shared with "Open in the Other Pane").
    /// If it is not a folder, nothing happens.
    ///
    /// The tab is added to **the active pane by either route**. There is only one tree, and the
    /// destination of a tab opened from it cannot be decided as anything but "the pane being
    /// operated now".
    ///
    /// [`tab_ops::open_path_in_background_tab`]:
    ///     crate::presentation::keyboard::tab_ops::open_path_in_background_tab
    /// [`focused_folder_target`]: Self::focused_folder_target
    fn open_focused_folder_in_new_tab(state: &mut WindowState, window: HWND) {
        let pane_index = state.ui.pane_manager.active_pane_index();
        let Some(target) = Self::take_tree_menu_target(state)
            .or_else(|| Self::focused_folder_target(state, pane_index))
        else {
            return;
        };
        unsafe {
            crate::presentation::keyboard::tab_ops::open_path_in_background_tab(
                state, window, pane_index, target,
            );
        }
    }

    /// Opens the folder under the cursor in **the other pane** ([`menu::IDM_PANE_OPEN_IN_OTHER`],
    /// #1496). Used by the right-click menu of the list / tree and by the command palette.
    ///
    /// The target is chosen in the same single place as "Open in new tab"
    /// ([`focused_folder_target`]). Including creating the 2 panes when in single-pane view, the
    /// transition is taken over by the merge point of #1714,
    /// [`NavigationController::open_path_in_other_pane`] — it opens under the same convention as
    /// the right-click on a breadcrumb segment (the focus and the active pane do not move).
    ///
    /// [`focused_folder_target`]: Self::focused_folder_target
    fn open_focused_folder_in_other_pane(state: &mut WindowState, window: HWND) {
        let pane_index = state.ui.pane_manager.active_pane_index();
        let Some(target) = Self::take_tree_menu_target(state)
            .or_else(|| Self::focused_folder_target(state, pane_index))
        else {
            return;
        };
        NavigationController::open_path_in_other_pane(state, window, target);
    }

    /// Takes the place a tree right-click menu carried to the chosen item (#3044,
    /// `TreeViewState::menu_target`). `None` when the command came from anywhere else (the list's
    /// menu, the palette, a key), which then resolves "the folder under the cursor" as before.
    fn take_tree_menu_target(state: &mut WindowState) -> Option<VirtualPath> {
        state.ui.tree_view_state.menu_target.take()
    }

    /// Moves the focus to `pane_index` ([`menu::IDM_PANE_FOCUS_OTHER`] /
    /// [`menu::IDM_PANE_FOCUS_LEFT`] / [`menu::IDM_PANE_FOCUS_RIGHT`], #1404).
    ///
    /// When there is no target pane (for example the right pane was pointed at in single-pane
    /// view), it shows a warning toast and does nothing, like `sync_pane_path` /
    /// `swap_pane_paths`. **It does not create the container of 2 panes out of single-pane view
    /// here** — "Open in the Other Pane" (#1496) creates the container because a right-click is an
    /// explicit intent, and a mistyped focus key must not change the layout.
    ///
    /// Before moving, it folds away the Omnibar's input modes that are **not bound to a pane**
    /// (the command palette / the tab list #1392) — it does not move only the active pane while
    /// leaving the candidate dropdown on the address bar. The instant filter / search / mark are
    /// **not folded away** (#2216). They are bound to the list they were started in
    /// (`OmnibarOrigin`), and an `Esc` after moving to the opposite side also clears the origin
    /// side, so the opposite side can be operated while looking at the filtered list (the same as
    /// when moving by `Tab` cycling or a mouse click). `F6` is picked up by `GlobalKeyHandler`
    /// before the mode-specific handlers, so it arrives even during input, but the focus of the
    /// input field only moves to the list and the matching word remains. Path edit mode need not be
    /// folded away (`SetFocus` triggers `CBN_KILLFOCUS`, and `on_edit_focus_lost` returns to the
    /// breadcrumb. The same route as `Tab`).
    fn focus_pane_command(state: &mut WindowState, pane_index: usize, window: HWND) {
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::windows::window_state::{LayoutController, OmnibarController};

        if pane_index >= state.ui.pane_manager.panes.len() {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-pane-focus-needs-dual"
                )));
            }
            return;
        }
        OmnibarController::dismiss_pane_unbound_modes(state, window);
        LayoutController::focus_pane(state, window, pane_index);
    }

    /// Resolves "the folder under the cursor" (#1418 / #1496). `None` if it is not a folder.
    ///
    /// **Decided by the side that has the focus** (`last_focused_pane`; the same way of choosing as
    /// commands that "take a target", such as delete and copy). For the tree it is the menu target's
    /// `VirtualPath` as it is (the right-clicked node while its menu is open, otherwise the
    /// selected node — #3044); otherwise the focused row of the active pane is resolved by
    /// [`focused_new_tab_target`] (the same single place as the middle click on the list).
    ///
    /// Shared by "Open in new tab" and "Open in the Other Pane" — if the 2 items lined up in the
    /// same right-click menu derived their target separately, adding an exclusion condition would
    /// fix only one of them and leave a state where "it points at the same row but only one of them
    /// can open it".
    ///
    /// [`focused_new_tab_target`]:
    ///     crate::presentation::windows::listview_notify_handler::focused_new_tab_target
    fn focused_folder_target(state: &WindowState, pane_index: usize) -> Option<VirtualPath> {
        use crate::presentation::windows::window_state::FocusedPane;

        if state.ui.layout_state.last_focused_pane == FocusedPane::TreeView {
            // The menu's target, not the selection (#3044): from the tree's mouse menu the
            // right-clicked node is only highlighted, and the selection stays on the current
            // location.
            crate::presentation::windows::window_state::TreeController::get_tree_menu_target_vpath(
                state,
            )
        } else {
            crate::presentation::windows::listview_notify_handler::focused_new_tab_target(
                state, pane_index,
            )
        }
    }

    /// Opens the focused item ([`menu::IDM_FILE_OPEN`]). A directory / archive is entered, and
    /// anything else is sent to execution by file association.
    ///
    /// **Where a directory goes is the same single place as activation of the list (double click
    /// / Enter) and `X`** ([`open_directory_listing_item`]). That place holds both the dedicated
    /// route for the synthetic listings of pseudo roots (`onedrive-root://` /
    /// `sharepoint-root://` / `sharepoint-site://` / `cloud://` / `pinned://`) and
    /// [`VirtualPath::child_for_listing_item`] for ordinary locations (#485 / #1715). Adding a
    /// branch here would bring back the mismatch of the type where a row that activation can open
    /// is an error in "Open" (#1718).
    ///
    /// [`open_directory_listing_item`]:
    ///     crate::presentation::windows::listview_notify_handler::open_directory_listing_item
    fn open_focused_item(state: &mut WindowState, window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let Some(item) = NavigationController::get_focused_item(state, active_idx) else {
            return;
        };

        match item.file_type {
            crate::domain::FileType::Directory => {
                if state.ui.search_state.is_searching {
                    SearchController::end_search(state, window);
                }
                crate::presentation::windows::listview_notify_handler::open_directory_listing_item(
                    state, window, active_idx, &item,
                );
            }
            crate::domain::FileType::Archive => {
                let target = {
                    let current = state.ui.pane_manager.panes[active_idx]
                        .active_tab()
                        .navigator
                        .get_current_path();
                    VirtualPath::enter_archive(current, item.path.clone())
                };
                if state.ui.search_state.is_searching {
                    SearchController::end_search(state, window);
                }
                NavigationController::navigate_to_path(
                    state,
                    window,
                    active_idx,
                    target,
                    Some(String::new()),
                );
            }
            _ => {
                FileExecuteController::handle_execute_file(state, active_idx, window);
            }
        }
    }

    /// Moves the focused item to the first / last (#1390). **Decided by the side that has the
    /// focus** (`last_focused_pane`; the same way of choosing as
    /// [`focused_folder_target`](Self::focused_folder_target)). For the tree it delegates to
    /// [`TreeViewOperation::navigate_to_edge`]; otherwise to the list of the active tab of the
    /// active pane. Both only `PostMessage` asynchronously to their own view, so there is no need
    /// to call `update_roles_viewport` again here (see the doc on the implementation side).
    ///
    /// [`TreeViewOperation::navigate_to_edge`]:
    ///     crate::presentation::components::specs::TreeViewOperation::navigate_to_edge
    fn navigate_to_edge(state: &mut WindowState, to_end: bool, extend: bool) {
        use crate::presentation::windows::window_state::FocusedPane;

        if state.ui.layout_state.last_focused_pane == FocusedPane::TreeView {
            if let Some(tv) = state.ui.tree_view_state.view.as_ref() {
                tv.navigate_to_edge(to_end, extend);
            }
            return;
        }
        let active_idx = state.ui.pane_manager.active_pane_index();
        if let Some(lv) = state
            .ui
            .pane_manager
            .panes
            .get(active_idx)
            .and_then(|pane| pane.active_tab().list_view.as_ref())
        {
            lv.navigate_to_edge(to_end, extend);
        }
    }
}
