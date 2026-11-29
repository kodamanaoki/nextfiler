use crate::application::roles_updater::ViewId;
use crate::domain::config::{AppConfig, CloseTabFocus};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::panels::PanelHost;
use crate::presentation::windows::window_state::startup_tabs::StartupTab;
use crate::presentation::windows::window_state::tab::TabAttributes;
use crate::presentation::windows::window_state::{
    ClosedTab, DirWatcherController, HomeController, NavigationController, PaneLifecycleController,
    RolesController,
};
use crate::presentation::windows::window_state::{
    LayoutController, SeedOrigin, TabSeed, WindowState,
};
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F4, VK_INSERT, VK_NEXT, VK_PRIOR};

/// # Safety
///
/// This function is unsafe because it performs Win32 window operations for tab management.
pub unsafe fn handle(
    state: &mut WindowState,
    window: HWND,
    vkey: u16,
    ctrl_pressed: bool,
) -> Option<LRESULT> {
    if !ctrl_pressed {
        return None;
    }

    if vkey == VK_INSERT.0 {
        unsafe { open_new_tab(state, window) };
        return Some(LRESULT(0));
    }

    if vkey == VK_F4.0 {
        unsafe { close_active_tab(state, window) };
        return Some(LRESULT(0));
    }

    if vkey == VK_PRIOR.0 || vkey == VK_NEXT.0 {
        unsafe { switch_tab(state, window, vkey == VK_NEXT.0) };
        return Some(LRESULT(0));
    }

    None
}

/// `Ctrl+Insert` ([`menu::IDM_TAB_NEW`](crate::presentation::components::menu::IDM_TAB_NEW)):
/// Opens the current path in a new tab. The route shared with IPC launch (#487).
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn open_new_tab(state: &mut WindowState, window: HWND) {
    let pane_idx = state.ui.pane_manager.active_pane_index();
    unsafe { open_new_tab_in_pane(state, window, pane_idx) };
}

/// Opens a new tab in the pane `pane_index`. Where it opens follows the setting
/// (`window.new_tab_location`, #1261); the default is the current path of that pane.
///
/// The + button at the right end of the tab bar (#679) comes here naming **the pane of the bar
/// that was pressed**. With [`open_new_tab`], which looks at the active pane, the + of the bar on
/// the inactive side would create the tab in the opposite pane. `open_path_in_new_tab` makes the
/// pane that was opened active.
///
/// The entry points for a new tab (`Ctrl+Insert` / the + of the tab bar / the menu `IDM_TAB_NEW`)
/// **all merge here**. Putting the setting's branch in this one place means no entry point is
/// missed even when more are added. Conversely, the routes that open by specifying a path (IPC,
/// "Open in New Tab") call `open_path_in_new_tab` directly, so they are not affected by this
/// setting (naturally, since the place to open is explicit).
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn open_new_tab_in_pane(state: &mut WindowState, window: HWND, pane_index: usize) {
    let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
        return;
    };
    let current_path = pane.get_current_path().clone();
    // The setting is read every time a tab is opened, so that it takes effect from the first new
    // tab right after it was changed in the settings dialog (keeping a copy on the `WindowState`
    // side would manage it twice together with the dialog's save).
    let config = state
        .services
        .config_repository
        .as_ref()
        .map(|repo| repo.load())
        .unwrap_or_default();
    let path = new_tab_path(&config, current_path);
    unsafe {
        NavigationController::open_path_in_new_tab(state, window, pane_index, path, None, None);
    }
}

/// Opens `path` as a **background** new tab of `pane_index` (#1418). The shared route of middle
/// click, the command, and the right-click menus (list / tree / breadcrumb segment (#1714)).
///
/// **When the setting `window.new_tab_find_existing` (#1712) is `"pane"`, if that pane already has
/// a tab at the same place, it switches to it instead of creating a new tab.** The search range is
/// limited to that pane to be symmetric with the rule of #1418 that "tabs increase in the pane
/// that was middle-clicked". For the matching key, see [`find_tab_at`]. `Ctrl+Insert` and the +
/// of the tab bar ([`open_new_tab_in_pane`]) are outside this setting — they mean "one more of
/// the place I am at now" = **it always matches the active tab itself**, so merging would make it
/// impossible ever to duplicate a tab.
///
/// **Where the new tab goes in the tab strip follows the setting (`window.new_tab_position`,
/// #1994).** The default is the end = as before. When "next to the active tab" is chosen, **the
/// ones opened in a row from the same tab line up to the right in the order they were opened**
/// (inserting next to it every time would reverse the order. [`Pane::add_tab_positioned`]).
///
/// [`Pane::add_tab_positioned`]: crate::presentation::components::pane::Pane::add_tab_positioned
///
/// The difference from [`NavigationController::open_path_in_new_tab`] is that it "does not move
/// to the tab that was opened". The active tab, the active pane, the keyboard focus, the directory
/// watching and the Panel notification are **all left untouched** — it is an operation that does
/// not change the place being seen, so changing them would make the hand jump on every middle
/// click.
///
/// **The listing is not submitted here (lazy load).** The routes that activate a tab are three:
/// [`switch_tab`] (`Ctrl+PageUp`/`PageDown`), a click on the tab bar (`on_tab_selected`), and
/// closing a tab ([`close_active_tab`]), and **every one of them calls `refresh_pane` after the
/// switch**. Listing here would only be listed again at the switch and thrown away, so there is no
/// point in running it the moment the tab is opened (even if many tabs of an unreachable NAS are
/// opened with middle clicks, nothing is read until they are looked at). Instead the mark
/// `Tab::deferred_settle` is set, and the first listing at activation is submitted as
/// `NavKind::Settle` (#2054).
///
/// The ListView, however, is **created here**. Each route of tab switching only toggles the
/// visibility on the premise that "the tab already has its view", so postponing creation would
/// leave the tab switched to blank forever. A window right after creation has `WS_VISIBLE`, so it
/// is hidden and given `ViewPlaceholder::Loading` (the first listing is submitted as
/// `NavKind::Settle` (#2054), so `request_navigation` raises "Loading", but when the file system
/// cannot be resolved and it falls to `Replace` ([`NavigationController::refresh_listing_request`])
/// it does not, so the placeholder is also put on at creation).
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn open_path_in_background_tab(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    path: VirtualPath,
) {
    // Merging into an existing tab (#1712). The setting is read every time a tab is opened (the
    // same convention as `open_new_tab_in_pane`, so that it takes effect from the first time right
    // after it was changed in the settings dialog).
    let config = state
        .services
        .config_repository
        .as_ref()
        .map(|repo| repo.load())
        .unwrap_or_default();
    if config.new_tab_finds_existing()
        && let Some(pane) = state.ui.pane_manager.panes.get(pane_index)
        && let Some(found) = find_tab_at(pane, &path)
    {
        // Only the tab is switched. Neither the active pane nor the focus is moved (it is put back
        // only when the list that gets hidden held the focus). If the merge target is already the
        // active tab, `activate_tab` does nothing, so the place being seen stays as it is.
        unsafe { activate_tab(state, window, pane_index, found, TabFocus::KeepUnlessHidden) };
        return;
    }

    let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
        return;
    };
    // Insertion position (#1994). The reference is the tab at hand — a background tab does not move
    // the displayed tab, so the ones opened in quick succession pile up to the right of this tab in
    // the order they were opened.
    let anchor = pane.active_tab_index();
    let new_tab_index = pane.add_tab_positioned(path, config.new_tab_position(), anchor);
    settle_background_tab(state, window, pane_index, new_tab_index);
}

/// Adds one entry of a tab set (`StartupTab`) as a background tab at the **end** of the pane
/// `pane_index` and returns the position it took (#1396). `None` if there is no such pane.
///
/// As with [`open_path_in_background_tab`], the listing is deferred and the ListView is created
/// hidden, but it does **not apply** two of the settings:
///
/// - **Merging into an existing tab (`new_tab_finds_existing`, #1712).** Replacing a tab set runs
///   in the order "add, then close the old tabs", so if it merged into the old tab at the same
///   place, that old tab would be closed right after and the set would lose a tab.
/// - **Insertion position (`new_tab_position`, #1994).** A set reproduces the saved order, and
///   inserting next to the active tab would break the order (#1994 decided that "restoring is not
///   affected by this setting").
///
/// The attributes (the lock of #1395) are put on the tab and then reflected to the tab bar by
/// [`Pane::sync_tab_locks`]. The only writers of `Tab::attrs` are [`set_tab_locked`] and this
/// function (and tests and the restore at startup).
///
/// [`Pane::sync_tab_locks`]: crate::presentation::components::pane::Pane::sync_tab_locks
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn append_tab_with_attrs(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    tab: StartupTab,
) -> Option<usize> {
    let pane = state.ui.pane_manager.panes.get_mut(pane_index)?;
    let new_tab_index = pane.add_tab(tab.path);
    pane.tabs[new_tab_index].attrs = tab.attrs;
    if tab.attrs != TabAttributes::default() {
        pane.sync_tab_locks();
    }
    settle_background_tab(state, window, pane_index, new_tab_index);
    Some(new_tab_index)
}

/// Gives a background tab that was just created the mark of the deferred first listing (#2054) and
/// a hidden ListView. Shared by [`open_path_in_background_tab`] and [`append_tab_with_attrs`] (the
/// reason is in the doc of the former).
fn settle_background_tab(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    new_tab_index: usize,
) {
    use crate::presentation::components::specs::ListViewOperation;
    use crate::presentation::constants::id;
    use crate::presentation::itemviews::item_list_view::{ItemListView, ViewPlaceholder};

    // The mark that makes the first listing a Settle. #2054
    state.ui.pane_manager.panes[pane_index].tabs[new_tab_index].deferred_settle = true;
    let listview_id = if pane_index == 0 {
        id::LIST_VIEW
    } else {
        id::LIST_VIEW_2
    };
    if let Ok(lv) = ItemListView::new(window, listview_id, &state.ui.theme_state.theme) {
        lv.set_visible(false);
        lv.set_placeholder(ViewPlaceholder::loading_for(
            state.ui.pane_manager.panes[pane_index].tabs[new_tab_index]
                .navigator
                .get_current_path(),
        ));
        let boxed_lv: Box<dyn ListViewOperation> = Box::new(lv);
        state.ui.pane_manager.panes[pane_index].tabs[new_tab_index].list_view = Some(boxed_lv);
    }
}

/// Finds, among the tabs of `pane`, the one that has the **same place** as `path` open (#1712).
///
/// The check is `==` between values that both went through [`VirtualPath::normalize`]. **It does
/// not compare canonical URL strings (`to_canonical_url()`)** — the canonical URL is off in both
/// directions:
///
/// - It does not align drive-relative paths (#958) (`W:` and `W:\` remain different strings).
///   Aligning is the job of `normalize_path_buf`.
/// - Google Drive / Box include `file_id:display name` in their spelling, so even for the same
///   folder it becomes a different string on a route that resolved the display name differently.
///   `PartialEq` of `VirtualPath` looks only at the file_id chain, so it does not miss that.
///
/// The grounds are pinned by `test_same_location_identity_uses_normalized_eq` of
/// `domain::virtual_path`.
fn find_tab_at(
    pane: &crate::presentation::components::pane::Pane,
    path: &VirtualPath,
) -> Option<usize> {
    let target = path.normalize();
    pane.tabs
        .iter()
        .position(|tab| tab.navigator.get_current_path().normalize() == target)
}

/// Where to put the keyboard focus after switching tabs ([`activate_tab`]).
pub enum TabFocus {
    /// **Always** bring it to the content view of that pane (list / Home). The behavior as before:
    /// `Ctrl+PageUp`/`PageDown` moves to the list even when pressed from the tree.
    ContentView,
    /// Put it back **only when the side that gets hidden held the focus**. Merging into an
    /// existing tab (#1712) uses this.
    ///
    /// A middle click can be pressed with the hand left on the tree or the address bar, so the
    /// focus is not pulled to the list at every merge (the side that creates a new tab decided in
    /// #1418 not to touch the focus, and if only merging moved it, the result of the same
    /// operation would change with the setting). However, **if a hidden window keeps the focus,
    /// the destination of key input disappears**, so only in that case it moves to the new content
    /// view.
    KeepUnlessHidden,
}

/// Brings the tab `tab_index` of the pane `pane_index` to the front.
///
/// It holds in one place the cleanup that tab switching needs — hide / show, selection on the tab
/// bar, swapping with Home, re-listing, re-attaching the watcher, Panel notification, layout.
/// `Ctrl+PageUp`/`PageDown` ([`switch_tab`]) and merging into an existing tab (#1712) share it.
/// The aim is to **guarantee in code that a merge goes through the same steps as a "real tab
/// switch"**; if they were written separately, a discrepancy could creep in, such as only one of
/// them dropping the watcher re-attachment.
///
/// It does nothing for a tab that is already active or an index out of range.
///
/// `PanelHost::url_changed` is sent **only when that pane is active**. Even if a tab on the
/// inactive side changes, the active URL does not change (the middle click of #1418 also reaches
/// the opposite pane).
///
/// The visibility and the focus of the switch target are decided in two stages,
/// `HomeController::sync` → focus (#681). The list must not be given `set_visible(true)` +
/// `SetFocus` directly here: if the target is `home://`, `sync` only hides that list and shows
/// Home and **does not move the focus**, so the focus would remain on the hidden list and arrows /
/// Enter / Space would no longer reach Home.
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn activate_tab(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    tab_index: usize,
    focus: TabFocus,
) {
    let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
        return;
    };
    if tab_index >= pane.tabs.len() || tab_index == pane.active_tab_index() {
        return;
    }

    // "Whether the side about to be hidden holds the focus" is checked **before hiding**
    // ([`TabFocus`]). The Home view is held by the pane, not by a tab, so when leaving a `home://`
    // tab it is the one that holds the focus.
    let focused = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
    let hiding_the_focus = !focused.0.is_null()
        && (pane
            .active_tab()
            .list_view
            .as_ref()
            .map(|lv| lv.get_handle())
            == Some(focused)
            || pane.home_view.as_ref().map(|hv| hv.handle()) == Some(focused));

    if let Some(lv) = &pane.active_tab().list_view {
        lv.set_visible(false);
    }
    pane.set_active_tab_index(tab_index);
    if let Some(tc) = pane.tab_control.as_mut() {
        tc.set_current_sel(tab_index);
    }

    // This goes before `refresh_pane` because listing is asynchronous, and leaving it only to the
    // sync at completion (`apply_items_to_pane`) would keep the look of the previous tab at the
    // moment of the switch.
    crate::presentation::windows::window_state::HomeController::sync(state, window, pane_index);
    match focus {
        TabFocus::ContentView => {
            LayoutController::focus_content_view(state, pane_index);
        }
        TabFocus::KeepUnlessHidden if hiding_the_focus => {
            LayoutController::focus_content_view(state, pane_index);
        }
        TabFocus::KeepUnlessHidden => {}
    }

    let _ = NavigationController::refresh_pane(state, pane_index, None);
    // Re-attach the watcher to the folder of the tab switched to (#536).
    DirWatcherController::reattach_watcher(state, window, pane_index);
    if pane_index == state.ui.pane_manager.active_pane_index() {
        PanelHost::url_changed(state, window);
    }
    trigger_layout(window, state);
}

/// A file drag dwelled over a tab, so switch to that tab (#1498).
///
/// This is the **tab version** of the spring transition of the list (#902,
/// `handle_spring_navigate`), and it keeps the same two rules:
///
/// - **Do not switch the active pane.** A selection-derived-source drag (#597 / manual internal
///   D&D) reads the selection of the active pane as the source at drop time, so switching here
///   would transfer the selection of another pane. [`activate_tab`] does not touch the active
///   pane, so this is where it merges, instead of the click on the tab bar (`on_tab_selected`).
/// - **Freeze the drag source before the switch.** The switch replaces the list and the selection
///   of that pane, so without freezing, the selection-derived source would be lost. It also
///   freezes when no switch happens (same tab, out of range), but the value frozen then is exactly
///   the same as "the value that is read when there is no freeze", so it has no effect (the
///   freeze is once per drag, and is always discarded when a drag starts).
///
/// The focus is [`TabFocus::KeepUnlessHidden`] — during a drag the pointer is the main actor of
/// the operation, and it is enough to put the focus back only when the list that gets hidden held
/// it.
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn switch_tab_for_drag_hover(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    tab_index: usize,
) {
    crate::presentation::windows::window_state::FileOperationController::freeze_drag_source(state);
    unsafe {
        activate_tab(
            state,
            window,
            pane_index,
            tab_index,
            TabFocus::KeepUnlessHidden,
        )
    };
}

/// Decides where to open a new tab (#1261). If the setting is "Home", `home://`; otherwise
/// (including unset and unknown values) it returns `current_path` as it is.
fn new_tab_path(config: &AppConfig, current_path: VirtualPath) -> VirtualPath {
    if config.new_tab_opens_home() {
        HomeController::home_path()
    } else {
        current_path
    }
}

/// Rewrites the lock state of the tab `tab_index` of `pane_index` (#1395).
///
/// **This is the only place that rewrites `locked` of `Tab::attrs`** (except the restore at
/// startup — `make_pane` of `initialization.rs` puts the attributes read by `startup_tabs` onto
/// the tab —, [`append_tab_with_attrs`], which creates tabs together with their attributes for a
/// tab set (#1396), [`transfer_tab`] for the move between panes (#1417), and tests). The lock
/// display of the tab bar is reflected by [`Pane::sync_tab_locks`] within the same call, so there
/// is no moment when the container and the bar disagree.
///
/// "Lock Tab" in the menu, the command and the right-click menu all merge here. It does nothing
/// for an index out of range.
///
/// [`Pane::sync_tab_locks`]: crate::presentation::components::pane::Pane::sync_tab_locks
pub fn set_tab_locked(state: &mut WindowState, pane_index: usize, tab_index: usize, locked: bool) {
    let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
        return;
    };
    let Some(tab) = pane.tabs.get_mut(tab_index) else {
        return;
    };
    tab.attrs.locked = locked;
    pane.sync_tab_locks();
}

/// Toggles the lock state of the tab `tab_index` of `pane_index` (#1395).
///
/// It only hands the inversion of the current value to [`set_tab_locked`], so there stays a single
/// writer. It does nothing for an index out of range.
pub fn toggle_tab_lock(state: &mut WindowState, pane_index: usize, tab_index: usize) {
    let Some(locked) = state
        .ui
        .pane_manager
        .panes
        .get(pane_index)
        .and_then(|pane| pane.tabs.get(tab_index))
        .map(|tab| tab.attrs.locked)
    else {
        return;
    };
    set_tab_locked(state, pane_index, tab_index, !locked);
}

/// Changes the color band of the path `path` (#1437). The palette and the right-click menu of the
/// tab (`TabMenuCommand`) all merge here. The only writers are this and [`rename_tab`].
///
/// The key of `TabDecorationManager` is per path, so it is reflected to **all** tabs that have
/// the same place open (`apply_decoration` touches only the tabs whose canonical URL matches, an
/// invariant on the `Pane` side).
pub fn set_tab_color(
    state: &mut WindowState,
    path: &VirtualPath,
    color: Option<crate::domain::tag::TagColor>,
) {
    let key = path.to_canonical_url();
    state.services.tab_decoration_manager.set_color(&key, color);
    LayoutController::persist_tab_decorations(state);
    propagate_decorations(state, vec![key], false);
}

/// Reflects the decoration only to the tabs of this window that have a place in `keys` (canonical
/// URLs) open (#1437). It is also the delivery target of [`AppMessage::TabDecorationsChanged`].
///
/// [`AppMessage::TabDecorationsChanged`]:
///     crate::presentation::windows::main_window::app_message::AppMessage::TabDecorationsChanged
pub fn apply_decorations_here(state: &mut WindowState, keys: &[String], text_changed: bool) {
    for pane in state.ui.pane_manager.panes.iter_mut() {
        for key in keys {
            pane.apply_decoration(key, text_changed);
        }
    }
}

/// Delivers a decoration change (#1437) **to all windows**. To this window on the spot, to the
/// other windows by posting [`AppMessage::TabDecorationsChanged`].
///
/// `TabDecorationManager` is one of the `SharedServices` shared by all windows, so another window
/// can also have a tab that has the same place open. The reason this window's share is not posted
/// too is that the caller (and tests) expect the tab bar to be in line by the time it returns (in
/// a test where the window registry is empty there is no one to post to).
///
/// [`AppMessage::TabDecorationsChanged`]:
///     crate::presentation::windows::main_window::app_message::AppMessage::TabDecorationsChanged
pub fn propagate_decorations(state: &mut WindowState, keys: Vec<String>, text_changed: bool) {
    use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
    apply_decorations_here(state, &keys, text_changed);
    let own = state.ui.main_window;
    for hwnd in crate::presentation::windows::window_registry::all() {
        if Some(hwnd) != own {
            post_app_message(
                hwnd,
                AppMessage::TabDecorationsChanged {
                    keys: keys.clone(),
                    text_changed,
                },
            );
        }
    }
}

/// Changes the custom name of the path `path` (#1437). It is the delivery target of
/// [`ModalDialogKind::TabRename`]; neither the menu nor the command opens the dialog directly —
/// they post here (#1940).
///
/// The same three-stage structure as [`tab_set_controller::TabSetController::handle_save`]
/// (before opening → zero borrows during the modal loop → after closing). The only writers are
/// [`set_tab_color`] and this one.
///
/// [`ModalDialogKind::TabRename`]:
///     crate::presentation::windows::main_window::app_message::ModalDialogKind::TabRename
/// [`tab_set_controller::TabSetController::handle_save`]:
///     crate::presentation::windows::window_state::tab_set_controller::TabSetController::handle_save
///
/// # Safety
///
/// `window` is the main window, and this must be called from the UI thread.
pub unsafe fn rename_tab(window: HWND, path: VirtualPath) {
    use crate::presentation::windows::window_state::popup_host;

    struct RenamePrep {
        initial_value: String,
        font: windows::Win32::Graphics::Gdi::HFONT,
        dialog_service: std::sync::Arc<dyn crate::presentation::dialogs::service::DialogService>,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager:
            std::sync::Arc<crate::application::registered_folder_manager::RegisteredFolderManager>,
    }

    let key = path.to_canonical_url();

    // --- 1. Before opening ---
    let Some(state) = (unsafe { popup_host::state_of(window) }) else {
        return;
    };
    let existing_label = state
        .services
        .tab_decoration_manager
        .get(&key)
        .and_then(|decoration| decoration.label);
    let had_label = existing_label.is_some();
    let initial_value = match existing_label {
        Some(label) => label,
        None => state
            .ui
            .pane_manager
            .panes
            .iter()
            .find_map(|pane| {
                pane.tabs
                    .iter()
                    .find(|tab| tab.navigator.get_current_path().to_canonical_url() == key)
                    .map(|tab| pane.tab_caption(tab))
            })
            .unwrap_or_default(),
    };
    let prep = RenamePrep {
        initial_value,
        font: state.ui.theme_state.ui_font.unwrap_or_default(),
        dialog_service: state.services.dialog_service.clone(),
        history_manager: state.services.history_manager.clone(),
        registered_folder_manager: state.services.registered_folder_manager.clone(),
    };

    // --- 2. During the modal loop: zero borrows ---
    let name = prep
        .dialog_service
        .show_input_dialog(
            window,
            crate::fl!("tab-rename-title").as_str(),
            &prep.initial_value,
            Vec::new(),
            prep.font,
            prep.history_manager,
            prep.registered_folder_manager,
        )
        .unwrap_or_else(|e| {
            log::error!("show_input_dialog failed: {e}");
            None
        });
    // If canceled (`None`), do nothing. An empty string is an expression of intent to "clear", so
    // pass it to `set_label` as it is (trimming and the empty check are done on the manager side).
    let Some(name) = name else {
        return;
    };
    // If there was no custom name and the initial value (the current display name) is confirmed
    // unchanged, attach nothing. Attaching would pin a locale-dependent heading such as "Home" of
    // `home://` in that language (`relabel_tab_for_locale` skips tabs with a custom name).
    if unchanged_default_name(had_label, &prep.initial_value, &name) {
        return;
    }

    // --- 3. After closing ---
    let Some(state) = (unsafe { popup_host::state_of(window) }) else {
        return;
    };
    state
        .services
        .tab_decoration_manager
        .set_label(&key, Some(name));
    LayoutController::persist_tab_decorations(state);
    propagate_decorations(state, vec![key], true);
}

/// Whether the name input ([`rename_tab`]) "changed nothing". True when there is no custom name
/// and the confirmed value is the same as the initial value (the current display name). If there
/// is a custom name, re-applying the same value does no harm.
fn unchanged_default_name(had_label: bool, initial_value: &str, entered: &str) -> bool {
    !had_label && entered.trim() == initial_value.trim()
}

/// `Ctrl+F4` ([`menu::IDM_TAB_CLOSE`](crate::presentation::components::menu::IDM_TAB_CLOSE)):
/// Closes the active tab.
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn close_active_tab(state: &mut WindowState, window: HWND) {
    use crate::presentation::components::toast_notification::ToastOptions;

    let pane_idx = state.ui.pane_manager.active_pane_index();
    let Some(pane) = state.ui.pane_manager.panes.get(pane_idx) else {
        return;
    };
    let active = pane.active_tab_index();
    // A locked tab (#1395) refuses an explicit close. Range close and auto close (`close_tabs`)
    // merely exclude it silently, but a single close shows a warning that explains "I pressed it
    // and nothing happened".
    if pane.tabs.get(active).is_some_and(|tab| tab.attrs.locked) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(crate::fl!("toast-tab-locked")));
        }
        return;
    }
    unsafe { close_tabs(state, window, pane_idx, &[active]) };
}

/// Reads from the settings where to land after the active tab is closed (#1992).
///
/// **The setting is read every time a tab is closed** (the same convention as
/// `open_new_tab_in_pane`). Keeping a copy on the `WindowState` side would manage it twice
/// together with the change in the settings dialog. It is read **only when the active tab really
/// disappears** — a bulk close that closes only inactive tabs needs no landing.
pub(crate) fn close_tab_focus(state: &WindowState) -> CloseTabFocus {
    state
        .services
        .config_repository
        .as_ref()
        .map(|repo| repo.load())
        .unwrap_or_default()
        .close_tab_focus()
}

/// Which tab becomes active when **the active tab itself disappears** (display index, #1734 /
/// #1992). `None` if no tab remains.
///
/// **Only this function decides the landing of the two closing routes ([`close_tabs`] and
/// [`PaneLifecycleController::close_tab`]).** To avoid a shape in which a change that alters the
/// rule for only one of them gets through, it is a pure function that needs neither `Win32` nor
/// `WindowState`.
///
/// # Arguments
///
/// - `targets`: the display indices about to be closed (duplicates and out-of-range values are
///   allowed).
/// - `view_ids`: the identity of each tab in the order **before** closing. Its length is the tab
///   count.
/// - `active`: the display index of the active tab before closing.
/// - `recent_first`: the activation history of this pane ordered **newest first**
///   ([`Pane::activation_history_recent_first`]). The first is the `active` tab itself.
///
/// # Rules
///
/// Whatever the policy, only a **remaining tab** is chosen. In a bulk close the neighbor of the
/// reference can disappear together with it, so "right" means *the first remaining tab on the
/// right*. Left and right fall back to each other (closing the right end goes around to the left
/// = the behavior from before #1992), and `Recent` falls to the same rule as `Right` if no tab
/// remains in the history (for example when the history has only one entry, right after tabs were
/// restored at startup).
///
/// # Why [`Pane::remove_tab`]'s default cannot be left to do it (PR #1998 review P2)
///
/// `remove_tab` **keeps the active tab by number** (it only clamps to the end when the number
/// goes out of range). When only one tab is removed, that number points directly at "the tab after
/// the closed one", but in a bulk close, **each time an index below the active one decreases, the
/// kept number points one tab further back**. With `[T0, T1(active), T2(pressed), T3]`, choosing
/// "Close Tabs to the Left" on T2: right when T1 is removed, number 1 is T2 and correct, but the
/// following removal of T0 shifts number 1 to T3 — the display, the watcher and the re-listing
/// switch to another folder, jumping over the reference that was pressed.
///
/// [`PaneLifecycleController::close_tab`]:
///     crate::presentation::windows::window_state::PaneLifecycleController::close_tab
/// [`Pane::activation_history_recent_first`]:
///     crate::presentation::components::pane::Pane::activation_history_recent_first
///
/// [`Pane::remove_tab`]: crate::presentation::components::pane::Pane::remove_tab
pub(crate) fn next_active_after_close(
    focus: CloseTabFocus,
    targets: &[usize],
    view_ids: &[ViewId],
    active: usize,
    recent_first: &[ViewId],
) -> Option<usize> {
    let tab_count = view_ids.len();
    let survives = |index: &usize| *index < tab_count && !targets.contains(index);
    let to_right = || (active + 1..tab_count).find(survives);
    let to_left = || (0..active.min(tab_count)).rev().find(survives);

    match focus {
        CloseTabFocus::Right => to_right().or_else(to_left),
        CloseTabFocus::Left => to_left().or_else(to_right),
        CloseTabFocus::First => (0..tab_count).find(survives),
        CloseTabFocus::Last => (0..tab_count).rev().find(survives),
        // The head of the history is the active tab being closed itself, but it is in `targets`,
        // so `survives` drops it. A tab that is not in the history (= never shown) is not a
        // candidate, so when every candidate is gone it falls to the rule of `Right`.
        CloseTabFocus::Recent => recent_first
            .iter()
            .filter_map(|id| view_ids.iter().position(|view_id| view_id == id))
            .find(survives)
            .or_else(|| to_right().or_else(to_left)),
    }
}

/// Closes together the tabs of `pane_index` that are in `indices` (#1428). `true` if even one tab
/// was actually closed.
///
/// **All commands that close tabs merge here** — a single active tab ([`close_active_tab`]) and
/// the bulk closes of others / left / right go through the same steps. The cleanup after closing
/// (swapping with Home, re-listing, re-attaching the watcher, Panel notification, focus restore,
/// layout) needs to run only once regardless of the count, and if written separately one side
/// would drop it. Only [`PaneLifecycleController::close_tab`], which comes from a click on the
/// tab bar, stays a separate route — it has a different responsibility, **folding away the whole
/// pane if it is the last tab**, and after closing it **moves the active pane to that pane** (the
/// side that was clicked becomes the operation target).
///
/// There are four conventions:
///
/// - **`indices` need not be ascending or free of duplicates.** The caller passes a range such as
///   "left of the active tab", so normalization is done here. Out-of-range indices are dropped.
/// - **The last tab is not closed.** If everything is specified, nothing is done (the same rule
///   as [`Pane::remove_tab`]). Rather than choosing here on its own which to keep, it makes the
///   caller's mistake visible.
/// - **The switch cleanup runs only when the active tab was closed.** If only inactive tabs were
///   closed, the place being seen has not changed, so neither re-listing nor re-attaching the
///   watcher is needed. A bulk close from a key / the palette has the active tab as its reference
///   and so does not come here, but **one from the right-click menu (#1734) has the pressed tab
///   as its reference**, so choosing "others / left / right" with an inactive tab as the reference
///   can close the active tab. This branch is reachable.
/// - **The focus is restored only when the active** pane **was touched.** The restore
///   destination of [`LayoutController`] is always `active_pane_index()` and does not look at
///   `pane_index`. The four command-derived entry points always pass the active pane, so it makes
///   no difference, but the auto close of #1991 **is also called for a background pane** — if the
///   focus were restored unconditionally there, a deletion from another machine would steal the
///   focus while the user is in-place renaming with F2 or typing into the address bar in the
///   neighboring pane.
///
/// [`PaneLifecycleController::close_tab`]:
///     crate::presentation::windows::window_state::PaneLifecycleController::close_tab
/// [`Pane::remove_tab`]: crate::presentation::components::pane::Pane::remove_tab
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn close_tabs(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    indices: &[usize],
) -> bool {
    unsafe { close_tabs_inner(state, window, pane_index, indices, true) }
}

/// The same steps as [`close_tabs`], but **does not leave** the tab in the closed-tab history
/// (#1343).
///
/// For removals that did not "close" the tab but merely changed where it lives — used by the move
/// (`transfer_tab`, #1417) and the automatic tab replacement of a tab set (`TabSetController`,
/// #1396). The approach of first pushing with `close_tabs` and then removing with `pop_closed_tab`
/// is not used, because when the history has reached its limit it would push out the oldest real
/// record (the same reason as [`PaneManager::remove_tab_unrecorded`]).
///
/// [`PaneManager::remove_tab_unrecorded`]:
///     crate::presentation::windows::window_state::PaneManager::remove_tab_unrecorded
///
/// # Safety
/// Win32 window operations for tab management.
pub(crate) unsafe fn close_tabs_unrecorded(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    indices: &[usize],
) -> bool {
    unsafe { close_tabs_inner(state, window, pane_index, indices, false) }
}

unsafe fn close_tabs_inner(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    indices: &[usize],
    record: bool,
) -> bool {
    let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
        return false;
    };
    let tab_count = pane.tabs.len();

    // Remove locked tabs (#1395) from the targets. No toast is shown — this is a merge point that
    // is also called from the auto close (dir watcher), and a warning would appear even on routes
    // that are not user operations.
    let mut targets: Vec<usize> = indices
        .iter()
        .copied()
        .filter(|&i| i < tab_count && !pane.tabs[i].attrs.locked)
        .collect();
    targets.sort_unstable();
    targets.dedup();
    if targets.is_empty() || targets.len() >= tab_count {
        return false;
    }

    // **The active tab is followed by identity.** [`Pane::remove_tab`] keeps the active tab by
    // number (it only clamps to the end when the number goes out of range), so closing a tab on
    // the left would, as it stands, swap the displayed list and the selected tab. This pairs with
    // [`Pane::move_tab`] solving the same problem with `follow_index`. When the active tab itself
    // is among the targets (`close_active_tab`, and when "others / left / right" was chosen from
    // the right-click menu with an inactive tab as the reference, #1734), too, it is removed
    // **after the landing is fixed by identity** (`next_active_view_id` below).
    let active = pane.active_tab_index();
    let active_is_closing = targets.contains(&active);
    let closed_before_active = targets.iter().filter(|&&i| i < active).count();

    // **The landing when the active tab itself is among the targets is also fixed by identity
    // before the removal** (#1734, PR #1998 review P2. How it is decided is in
    // [`next_active_after_close`]). The policy is a setting (`window.close_tab_focus`, #1992), and
    // the default is "the tab on the right" as before.
    let next_active_view_id = active_is_closing
        .then(|| {
            let view_ids: Vec<ViewId> = pane.tabs.iter().map(|tab| tab.view_id).collect();
            let recent_first: Vec<ViewId> = pane.activation_history_recent_first().collect();
            next_active_after_close(
                close_tab_focus(state),
                &targets,
                &view_ids,
                active,
                &recent_first,
            )
        })
        .flatten()
        .and_then(|index| pane.tabs.get(index).map(|tab| tab.view_id));

    // Pick up the view_id of the tabs to discard **before the removal** (indices shift after it).
    // Dropping the resolved state of role resolution and the in-flight jobs is the responsibility
    // of every route that removes a tab / pane (#477).
    let removed_view_ids: Vec<_> = targets
        .iter()
        .filter_map(|&i| pane.tabs.get(i).map(|t| t.view_id))
        .collect();

    // The full metadata scan (#1385) is stopped first, because once the tab is removed nobody holds
    // the JobId.
    for &view_id in &removed_view_ids {
        crate::presentation::windows::window_state::MetadataSortController::cancel_for_view(
            state, view_id,
        );
    }

    // **Remove in descending order.** In ascending order the following indices shift each time one
    // is removed. The destruction of the ListView is left to the drop of `Tab` (`Drop` of
    // `ItemListView` calls `DestroyWindow`) — the same form as the tab-bar click route
    // (`PaneLifecycleController::close_tab`). The record (#1343) is made by
    // `PaneManager::remove_tab` only when `record` is true (when false,
    // `PaneManager::remove_tab_unrecorded` removes it without leaving a record).
    for &index in targets.iter().rev() {
        // #1405: Before closing, remember the last cursor position of the folder that tab was
        // showing. Whether to record is independent of the closed-tab history (`record`) — the
        // cursor memory does not depend on what "closed" means, and the chance of coming back to
        // the same folder is the same even for a removal that only changed where the tab lives
        // (`record == false`).
        NavigationController::remember_tab_cursor(state, pane_index, index);
        if record {
            state.ui.pane_manager.remove_tab(pane_index, index);
        } else {
            state
                .ui
                .pane_manager
                .remove_tab_unrecorded(pane_index, index);
        }
    }
    {
        let pane = &mut state.ui.pane_manager.panes[pane_index];
        let followed = if active_is_closing {
            next_active_view_id
                .and_then(|view_id| pane.tabs.iter().position(|tab| tab.view_id == view_id))
        } else {
            Some(active - closed_before_active)
        };
        if let Some(index) = followed {
            pane.set_active_tab_index(index);
            if let Some(tc) = pane.tab_control.as_mut() {
                tc.set_current_sel(index);
            }
        }
    }

    for view_id in removed_view_ids {
        RolesController::cleanup_roles_for_view(state, view_id);
    }

    // **The switch cleanup runs only "when the active tab changed".** A bulk close of others /
    // left / right from a key / the palette has the active tab as its reference and so never closes
    // it, and neither the displayed tab nor the open folder has changed (one from the right-click
    // menu, #1734, has the pressed tab as its reference, so the active tab can be among the
    // targets — then it passes through here). Passing through here unconditionally would fire a
    // re-listing just from tidying a neighboring tab — if `search://` is being displayed, a scan of
    // tens of thousands of items would start over from the beginning, and on NAS / SFTP / cloud one
    // round trip's worth of listing would run needlessly.
    if active_is_closing {
        // Fix the visibility of the new active tab. Do it **before the focus restore** (#681): if
        // the next tab is `home://`, what is shown is the Home view and the list stays hidden. If
        // only the list were made visible here, `HomeView::set_focus` called by
        // `restore_active_pane_focus` below would be a no-op because it is "still hidden", and the
        // keyboard focus would not return anywhere (the refresh is `NavKind::Replace`, so it does
        // not place the focus on completion either).
        crate::presentation::windows::window_state::HomeController::sync(state, window, pane_index);
        let _ = NavigationController::refresh_pane(state, pane_index, None);
        // Closing a tab changes the active tab, so re-attach the watcher to the folder of the new
        // tab right away (#536).
        DirWatcherController::reattach_watcher(state, window, pane_index);
        // Closing a tab changes the URL of the active tab, so notify all Panels.
        PanelHost::url_changed(state, window);
        // Restore focus to the list view in the newly active tab
        // Only when the pane touched is the active pane (the fourth convention above). Even if a
        // tab of a background pane is closed, the focus at hand is not moved.
        if pane_index == state.ui.pane_manager.active_pane_index() {
            LayoutController::restore_active_pane_focus(state);
        }
    }
    // Only the layout is always needed when the count changes (the width distribution of the tab
    // strip and the position of the + button move).
    trigger_layout(window, state);
    true
}

/// Which side to close relative to which tab in a bulk close (#1428 / #1734).
///
/// **The reference is received as an argument.** A call from a key / the palette passes the active
/// tab, but the right-click menu of a tab (#1734) passes **the tab that was pressed** — the pressed
/// tab is not necessarily the active one, and looking at the active tab there would close the
/// neighbors of a tab the user did not point at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseRange {
    /// All tabs except the reference tab ([`menu::IDM_TAB_CLOSE_OTHERS`]).
    ///
    /// [`menu::IDM_TAB_CLOSE_OTHERS`]: crate::presentation::components::menu::IDM_TAB_CLOSE_OTHERS
    Others,
    /// All tabs to the left of the reference tab ([`menu::IDM_TAB_CLOSE_LEFT`]).
    ///
    /// [`menu::IDM_TAB_CLOSE_LEFT`]: crate::presentation::components::menu::IDM_TAB_CLOSE_LEFT
    Left,
    /// All tabs to the right of the reference tab ([`menu::IDM_TAB_CLOSE_RIGHT`]).
    ///
    /// [`menu::IDM_TAB_CLOSE_RIGHT`]: crate::presentation::components::menu::IDM_TAB_CLOSE_RIGHT
    Right,
}

/// Returns the indices that [`CloseRange`] closes, relative to `anchor`, in a tab bar of
/// `tab_count` tabs (#1734).
///
/// **It is a pure function that needs neither Win32 nor `WindowState`.** The right-click menu
/// dims its items depending on whether this result is empty
/// ([`MainWindowActions::show_tab_context_menu`]), so the decision "there is nothing to close" is
/// **one thing shared by the listing side and the execution side**. If written separately, an item
/// that is not dimmed but does nothing when pressed (or the reverse) would be born silently.
///
/// Returns empty if the reference is out of range. The upper limit of how many can be closed (the
/// last tab is not closed) is looked at by [`close_tabs`], so here it is enough to exclude the
/// reference — `anchor` itself always remains, so no range ever covers the whole count.
///
/// [`MainWindowActions::show_tab_context_menu`]:
///     crate::presentation::windows::main_window_actions::MainWindowActions
///
/// `locked` marks the locked tabs (#1395) by display index (an index that is `true` is removed
/// from the targets). An index beyond the length of `locked` is regarded as "not locked". **The
/// exclusion is done silently** — the dimming of the right-click menu
/// ([`MainWindowActions::show_tab_context_menu`]) also consults this, so if everything is locked
/// it returns empty and that item is dimmed.
pub fn close_range_targets(
    range: CloseRange,
    tab_count: usize,
    anchor: usize,
    locked: &[bool],
) -> Vec<usize> {
    if anchor >= tab_count {
        return Vec::new();
    }
    let is_locked = |i: &usize| locked.get(*i).copied().unwrap_or(false);
    match range {
        CloseRange::Others => (0..tab_count)
            .filter(|&i| i != anchor && !is_locked(&i))
            .collect(),
        CloseRange::Left => (0..anchor).filter(|i| !is_locked(i)).collect(),
        CloseRange::Right => (anchor + 1..tab_count).filter(|i| !is_locked(i)).collect(),
    }
}

/// Closes the tabs of `range` in `pane_index`, relative to `anchor` (#1428 / #1734).
///
/// The computation of the targets is in [`close_range_targets`], and the closing steps are in
/// [`close_tabs`]. This only connects the two and holds no decision of its own.
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn close_tabs_in_range(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    anchor: usize,
    range: CloseRange,
) {
    let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
        return;
    };
    let locked: Vec<bool> = pane.tabs.iter().map(|tab| tab.attrs.locked).collect();
    let targets = close_range_targets(range, pane.tabs.len(), anchor, &locked);
    unsafe { close_tabs(state, window, pane_index, &targets) };
}

/// Closes the tabs of `range`, relative to the active tab of the active pane (#1428).
///
/// The entry point from a key / the command palette. **This is the only place** that fixes the
/// reference to "the active tab", and the actual closing is shared with [`close_tabs_in_range`]
/// (the right-click menu of #1734 passes the pressed tab to the same function).
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn close_tabs_around_active(state: &mut WindowState, window: HWND, range: CloseRange) {
    let pane_index = state.ui.pane_manager.active_pane_index();
    let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
        return;
    };
    let anchor = pane.active_tab_index();
    unsafe { close_tabs_in_range(state, window, pane_index, anchor, range) };
}

/// `Ctrl+PageUp` / `Ctrl+PageDown`
/// ([`menu::IDM_TAB_PREV`](crate::presentation::components::menu::IDM_TAB_PREV) /
/// [`IDM_TAB_NEXT`](crate::presentation::components::menu::IDM_TAB_NEXT)): switches tabs.
/// `forward=true` goes to the next tab (PageDown), `false` to the previous tab (PageUp).
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn switch_tab(state: &mut WindowState, window: HWND, forward: bool) {
    let pane_idx = state.ui.pane_manager.active_pane_index();

    let pane = &state.ui.pane_manager.panes[pane_idx];
    let tab_count = pane.tabs.len();
    if tab_count > 1 {
        let next = if forward {
            // Next (Ctrl+PageDown)
            (pane.active_tab_index() + 1) % tab_count
        } else {
            // Previous (Ctrl+PageUp)
            (pane.active_tab_index() + tab_count - 1) % tab_count
        };
        // The switch itself is done by [`activate_tab`]. A key switch brings the focus to the list
        // even when pressed from the tree (as before), so `ContentView`.
        unsafe { activate_tab(state, window, pane_idx, next, TabFocus::ContentView) };
    }
}

/// Opens the same place as the active tab in a new tab and switches to it
/// ([`menu::IDM_TAB_DUPLICATE`](crate::presentation::components::menu::IDM_TAB_DUPLICATE), #1428).
///
/// The difference from [`open_new_tab`] is that it **does not look at the setting "New tabs open
/// at" (#1261)**. With the Home setting, that one opens `home://`, so it would not be a
/// duplicate. For the same reason that the routes where the place to open is explicit (IPC, "Open
/// in New Tab") call [`NavigationController::open_path_in_new_tab`] directly, this calls it
/// directly too.
///
/// The position of the added tab **follows the setting (`window.new_tab_position`, #1994)** (the
/// default is the end). Switching to it once opened is the same as [`open_new_tab`]. When "next to
/// the active tab" is chosen, the reference is **the tab being duplicated**, and for a duplicate
/// that comes from here the active tab itself is the reference ([`duplicate_tab`] via the
/// right-click menu uses the pressed tab). For the state that is carried over (cursor, marks,
/// scroll, navigation history), see [`duplicate_tab`].
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn duplicate_active_tab(state: &mut WindowState, window: HWND) {
    let pane_index = state.ui.pane_manager.active_pane_index();
    let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
        return;
    };
    let tab_index = pane.active_tab_index();
    unsafe { duplicate_tab(state, window, pane_index, tab_index) };
}

/// Duplicates the tab `tab_index` of `pane_index` (#1734).
///
/// The difference from [`duplicate_active_tab`] is that it **receives the source explicitly**. The
/// right-click menu passes the pressed tab, so it must not look at `pane.get_current_path()` (=
/// the place of the active tab) — when an inactive tab is pressed, a different tab that is visible
/// would be duplicated. **The same holds for everything that is taken**, so both the history and
/// the display state are taken from the tab `tab_index` (#1993).
///
/// Three things are carried over (#1993):
///
/// - **The cursor row, the marks (check set) and the scroll position.** The new tab right after
///   duplication has not been listed yet, so `SelectionRestore` is carried over as "a hint to
///   restore after the listing completes" (the mechanism of #1049 / #1407 is used as it is). The
///   restore uses the real path as its first candidate, so it points at the same row even if the
///   order differs between the source and the copy.
/// - **The navigation history.** Back / forward (#1037) can be used as they are right after
///   duplication.
/// - The expansion state of the tree has **nothing to carry over** — there is one tree per window,
///   not one per tab (see the explanation of [`TabSeed`]).
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn duplicate_tab(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    tab_index: usize,
) {
    let Some(tab) = state
        .ui
        .pane_manager
        .panes
        .get(pane_index)
        .and_then(|pane| pane.tabs.get(tab_index))
    else {
        return;
    };
    let path = tab.navigator.get_current_path().clone();
    let (history, history_index) = tab.navigator.get_history();
    let history = history.to_vec();
    let seed = TabSeed {
        origin: SeedOrigin::Duplicate {
            source_index: tab_index,
        },
        history,
        history_index,
        selection: NavigationController::capture_tab_selection(state, pane_index, tab_index),
    };
    unsafe {
        NavigationController::open_path_in_new_tab(
            state,
            window,
            pane_index,
            path,
            None,
            Some(seed),
        );
    }
}

/// The kind of tab move / duplicate between panes (#1417).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferMode {
    /// Move. The source tab is closed (the lock is carried too).
    Move,
    /// Duplicate. The source tab stays as it is and the attributes are not carried (the same
    /// convention as the existing [`duplicate_tab`]).
    Copy,
}

/// Whether a tab move / duplicate between panes can be executed (#1417). **The single source of
/// both the listing (dimming) of the right-click menu and whether it can be executed.** The reason
/// it is a pure function that needs neither Win32 nor `WindowState` is to guarantee that the
/// listing and the execution on the right-click menu side do not give different answers — if
/// written separately, "not dimmed but does nothing when pressed" would be born silently (the same
/// design as [`close_range_targets`]).
///
/// **The `enabled` of `move-tab-to-other-pane` / `copy-tab-to-other-pane` in the command palette /
/// menu bar does not use this** (`is_dual_pane` in `command_registry.rs`). It looks only at the
/// single-pane decision and does not narrow by the tab count of the source pane on the command
/// side — because `CommandContext` has no tab count of the source pane (the trap where the `0` of
/// `Default` removes the candidate). That condition is explained by `toast-tab-move-last` on the
/// execution side.
///
/// - A single pane (`pane_count < 2`) allows neither.
/// - A move needs two or more tabs in the source pane (moving the only tab is refused because
///   "the pane would become empty").
/// - A duplicate needs only one tab in the source pane.
///
/// **While the decision that refuses "moving the last tab" is here, the toast to the user
/// (`toast-tab-move-last`) is shown by [`transfer_tab`]** — this returns a plain bool and does not
/// distinguish "not allowed because it is a single pane" from "not allowed because it is the last
/// tab". The caller (`transfer_tab`) tells those two apart from different inputs (`pane_count` and
/// `source_tab_count`) and chooses whether a toast is needed.
pub fn transfer_availability(
    pane_count: usize,
    source_tab_count: usize,
    mode: TransferMode,
) -> bool {
    if pane_count < 2 {
        return false;
    }
    match mode {
        TransferMode::Move => source_tab_count >= 2,
        TransferMode::Copy => source_tab_count >= 1,
    }
}

/// A pure function that builds the arguments to [`transfer_tab`] from the landing of a drag and
/// drop (#1417).
///
/// So that the listing side (the drag display of the tab bar) and the execution side do not give
/// different answers, the handler of `AppMessage::TabDroppedOnPane` decides by looking only at
/// this function.
///
/// - If `to_pane` disagrees with "the other pane" that `transfer_tab` hard-codes (the same pane,
///   or a number outside the two-pane premise), `None` — the pane the tab bar answered with is
///   put outside of trust.
/// - [`TabDropTarget::Slot`] is a move that inserts at that index.
/// - [`TabDropTarget::NewTab`] (the + button) is a duplicate, and the insertion position follows
///   the same default as a new tab (`insert_at` is `None`).
pub fn drop_transfer(
    from_pane: usize,
    to_pane: usize,
    target: crate::presentation::components::tab_control::TabDropTarget,
) -> Option<(TransferMode, Option<usize>)> {
    use crate::presentation::components::tab_control::TabDropTarget;

    if to_pane == from_pane || to_pane >= 2 || from_pane >= 2 {
        return None;
    }
    Some(match target {
        TabDropTarget::Slot(slot) => (TransferMode::Move, Some(slot)),
        TabDropTarget::NewTab => (TransferMode::Copy, None),
    })
}

/// Moves / duplicates the active tab of the active pane to the other pane (#1417).
///
/// All entry points (command / right-click menu / drag) merge into [`transfer_tab`].
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn transfer_active_tab(state: &mut WindowState, window: HWND, mode: TransferMode) {
    let from_pane = state.ui.pane_manager.active_pane_index();
    let Some(pane) = state.ui.pane_manager.panes.get(from_pane) else {
        return;
    };
    let tab_index = pane.active_tab_index();
    unsafe { transfer_tab(state, window, from_pane, tab_index, mode, None) };
}

/// Moves / duplicates the tab `tab_index` of `from_pane` to the other pane (`1 - from_pane`,
/// on the two-pane premise) (#1417).
///
/// The **merge point of all entry points**: 2 commands, 2 right-click menus and 1 drag. The steps
/// are in the following order, and the order itself is the convention:
///
/// 1. **First create the new tab in the other pane, then close the source tab.** In the opposite
///    order, if creation on the other pane's side fails for some reason (the new tab count has not
///    increased), the source tab that was already closed would be lost. This check of the change
///    in tab count is a comparison that `duplicate_tab` does not have; a move is careful to the
///    extent that it has the guarantee that "one tab always remains somewhere".
/// 2. **Only for a move, remove it from the closed-tab record (#1343).** `close_tabs` knows only
///    "closed" and so always pushes to the record, but a move did not close the tab, it merely
///    changed where it lives, so it would be wrong for the moved tab to line up in the "Reopen
///    Closed Tab" menu (there is a precedent in the tab set replacement of #1396, which does the
///    same with `pop_closed_tab`).
/// 3. **The lock is carried together with the container of tab attributes, `TabAttributes`.** A
///    duplicate does not carry it (the same convention as `duplicate_tab` — the lock is a mark of
///    "do not close this tab by mistake", and there is no reason to give the same meaning to
///    another tab that was duplicated).
///
/// With a single pane (`panes.len() < 2`) it does nothing (no toast). Moving a tab that is the only
/// one in the source pane is refused and `toast-tab-move-last` is shown as a warning (a duplicate
/// is not subject to this constraint). For the decision, see [`transfer_availability`].
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn transfer_tab(
    state: &mut WindowState,
    window: HWND,
    from_pane: usize,
    tab_index: usize,
    mode: TransferMode,
    insert_at: Option<usize>,
) {
    use crate::presentation::components::toast_notification::ToastOptions;

    let pane_count = state.ui.pane_manager.panes.len();
    let Some(source_pane) = state.ui.pane_manager.panes.get(from_pane) else {
        return;
    };
    if tab_index >= source_pane.tabs.len() {
        return;
    }
    let source_tab_count = source_pane.tabs.len();

    if pane_count < 2 {
        // With a single pane neither move nor duplicate does anything. There is nothing to explain
        // a mistaken press with, so no toast is shown either (the proper way is for the caller to
        // prevent it by dimming).
        return;
    }
    if !transfer_availability(pane_count, source_tab_count, mode) {
        // Only the case of "move" with "the source pane has just one tab" comes here (a single
        // pane was rejected above, and a duplicate is always allowed).
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(crate::fl!("toast-tab-move-last")));
        }
        return;
    }

    // State the two-pane premise explicitly. `pane_count >= 2` was checked above, but if
    // `from_pane` itself is 2 or more (a mix-up when a third pane or later is added, etc.),
    // `1 - from_pane` would point at an index that does not come, so it is rejected here.
    if from_pane >= 2 {
        return;
    }
    let to_pane = 1 - from_pane;
    if to_pane >= state.ui.pane_manager.panes.len() {
        return;
    }

    // The place, the history and the display state are taken from the same one tab as in a
    // duplicate (the same convention as #1993).
    let Some(tab) = state
        .ui
        .pane_manager
        .panes
        .get(from_pane)
        .and_then(|pane| pane.tabs.get(tab_index))
    else {
        return;
    };
    let path = tab.navigator.get_current_path().clone();
    let (history, history_index) = tab.navigator.get_history();
    let history = history.to_vec();
    let selection = NavigationController::capture_tab_selection(state, from_pane, tab_index);
    let attrs = tab.attrs;
    let seed = TabSeed {
        origin: SeedOrigin::Transfer { index: insert_at },
        history,
        history_index,
        selection,
    };

    // Identifying the new tab that was created does not rely on `active_tab_index()` —
    // `open_path_in_new_tab` making the new tab active is only the current state of the
    // implementation, so that nothing breaks if that premise collapses, it looks for the tab that
    // is not in the set of `view_id`s of the other pane before creation.
    let before_view_ids: Vec<ViewId> = state
        .ui
        .pane_manager
        .panes
        .get(to_pane)
        .map(|pane| pane.tabs.iter().map(|tab| tab.view_id).collect())
        .unwrap_or_default();

    unsafe {
        NavigationController::open_path_in_new_tab(state, window, to_pane, path, None, Some(seed));
    }

    let Some(to_pane_ref) = state.ui.pane_manager.panes.get(to_pane) else {
        return;
    };
    let Some(new_tab_index) = to_pane_ref
        .tabs
        .iter()
        .position(|tab| !before_view_ids.contains(&tab.view_id))
    else {
        // The tab was not inserted into the other pane, for example because there is no pane
        // (`open_path_in_new_tab` always inserts a tab if the pane exists, so reaching here is that
        // defense). The source tab has not been closed yet, so it leaves without doing anything —
        // there is nothing to lose.
        return;
    };

    if mode == TransferMode::Move {
        // Put the lock on the new tab. If it is not the default value, reflect it to the tab bar
        // (the same convention as `append_tab_with_attrs`).
        if attrs != TabAttributes::default()
            && let Some(to_pane_mut) = state.ui.pane_manager.panes.get_mut(to_pane)
        {
            if let Some(new_tab) = to_pane_mut.tabs.get_mut(new_tab_index) {
                new_tab.attrs = attrs;
            }
            to_pane_mut.sync_tab_locks();
        }

        // Clear the lock of the source tab and then close it (`close_tabs` excludes locked tabs
        // from the targets, so in a move that carried the lock, not clearing it would leave the
        // source tab unclosed).
        if let Some(source_pane_mut) = state.ui.pane_manager.panes.get_mut(from_pane)
            && let Some(source_tab) = source_pane_mut.tabs.get_mut(tab_index)
        {
            source_tab.attrs.locked = false;
        }
        // The tab was not "closed" but only changed where it lives, so it is not left in the
        // closed-tab history (#1343) (the same treatment as the tab set replacement of #1396; see
        // the doc of `close_tabs_unrecorded`).
        if !unsafe { close_tabs_unrecorded(state, window, from_pane, &[tab_index]) }
            && let Some(source_pane_mut) = state.ui.pane_manager.panes.get_mut(from_pane)
            && let Some(source_tab) = source_pane_mut.tabs.get_mut(tab_index)
        {
            // Put the lock back on a source tab that could not be closed (if it were left cleared,
            // the lock the user set would silently vanish because the move failed).
            //
            // This is a defense that is unreachable from the preconditions (two or more tabs in
            // the source, the lock was just cleared) — a failure of `close_tabs_unrecorded` happens
            // only when "the targets are empty" (locked, or the last tab), and both were already
            // excluded by the lock cleared just before and by the check of this
            // `transfer_availability`. If it were reached, the source tab would remain without the
            // lock while a locked copy exists in the other pane (a duplicated state).
            source_tab.attrs.locked = attrs.locked;
        }
    }
}

/// How to carry the tab when it is dropped on the right end of the list to make two panes (#1497).
///
/// A move if there are two or more tabs, a duplicate if it is the last one. A move would leave the
/// source pane empty ([`transfer_availability`] refuses it), so the last tab falls to "make two
/// panes and open the same place" — so that the operation of making two panes does not become a
/// dead end where nothing happens although the tab was dropped.
pub fn split_transfer_mode(source_tab_count: usize) -> TransferMode {
    if source_tab_count >= 2 {
        TransferMode::Move
    } else {
        TransferMode::Copy
    }
}

/// If the screen coordinate `screen_pt` is a drop target for making two panes (#1497), returns the
/// range (in screen coordinates) where the new pane will appear. The display of the marker
/// (`AppMessage::TabSplitHover`) and the execution (`AppMessage::TabDroppedToSplit`) **look only
/// at this** — if written separately, "the marker appeared but nothing happens on release" would
/// be born silently (the same design as [`transfer_availability`]).
///
/// Only for a single pane. The zone and the range are `MainWindowLayout::split_drop_zone` /
/// `split_preview_rect` (derived from `pane_content_rect`, the same number as the layout).
pub fn split_drop_preview(
    state: &WindowState,
    window: HWND,
    screen_pt: windows::Win32::Foundation::POINT,
) -> Option<windows::Win32::Foundation::RECT> {
    use crate::presentation::windows::main_window_layout::MainWindowLayout;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};

    if window.0.is_null() {
        return None;
    }
    let mut pt = screen_pt;
    unsafe {
        let _ = ScreenToClient(window, &mut pt);
    }
    let rect = split_drop_preview_client(
        state.ui.pane_manager.panes.len(),
        state.ui.layout_state.pane_content_rect,
        state.ui.layout_state.pane_splitter_pos,
        MainWindowLayout::pane_gap(state),
        pt,
    )?;
    let mut top_left = POINT {
        x: rect.left,
        y: rect.top,
    };
    let mut bottom_right = POINT {
        x: rect.right,
        y: rect.bottom,
    };
    unsafe {
        let _ = ClientToScreen(window, &mut top_left);
        let _ = ClientToScreen(window, &mut bottom_right);
    }
    Some(windows::Win32::Foundation::RECT {
        left: top_left.x,
        top: top_left.y,
        right: bottom_right.x,
        bottom: bottom_right.y,
    })
}

/// The core of the decision of [`split_drop_preview`] (client coordinates, no Win32 needed). Only
/// for a single pane and when `pt` is in the right quarter of the list area `area`, returns the
/// range that the list of the new pane will occupy.
pub(crate) fn split_drop_preview_client(
    pane_count: usize,
    area: windows::Win32::Foundation::RECT,
    pane_splitter_pos: f32,
    gap: i32,
    pt: windows::Win32::Foundation::POINT,
) -> Option<windows::Win32::Foundation::RECT> {
    use crate::presentation::windows::main_window_layout::MainWindowLayout;

    (pane_count == 1 && MainWindowLayout::split_drop_zone(area, pt))
        .then(|| MainWindowLayout::split_preview_rect(area, pane_splitter_pos, gap))
}

/// Creates the second pane from the tab `tab_index` of `from_pane` in a single pane and carries
/// the tab there (#1497).
///
/// The merge point of the right-end drop of a tab drag (`AppMessage::TabDroppedToSplit`). Steps:
///
/// 1. If it is not a single pane, do nothing (a move between panes in two-pane mode is between
///    tab bars, #1417).
/// 2. Make two panes with [`LayoutController::set_pane_mode`]. Give up if the count did not
///    increase.
/// 3. **Note the temporary tab that `set_dual_mode` created (the current location of the left
///    pane) by `view_id`**, and after carrying with [`transfer_tab`] close it without recording —
///    if left, one tab that nobody asked for would remain in the new pane. It is something that was
///    "not created" rather than closed, so it is not pushed to the closed-tab history (#1343)
///    (`close_tabs_unrecorded`).
///
/// How to carry is [`split_transfer_mode`]. The handling of attributes such as the lock, the
/// history and the cursor is exactly the convention of [`transfer_tab`].
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn split_tab_to_new_pane(
    state: &mut WindowState,
    window: HWND,
    from_pane: usize,
    tab_index: usize,
) {
    if state.ui.pane_manager.panes.len() != 1 {
        return;
    }
    let Some(source_tab_count) = state
        .ui
        .pane_manager
        .panes
        .get(from_pane)
        .map(|pane| pane.tabs.len())
    else {
        return;
    };
    if tab_index >= source_tab_count {
        return;
    }
    let mode = split_transfer_mode(source_tab_count);

    LayoutController::set_pane_mode(state, window, true);
    let Some(new_pane) = state.ui.pane_manager.panes.get(1) else {
        // The container could not be created (view creation failed, etc.). `set_dual_mode`
        // expresses failure as the pane count not increasing, so give up silently here (the same as
        // `open_path_in_other_pane`).
        return;
    };
    let placeholders: Vec<ViewId> = new_pane.tabs.iter().map(|tab| tab.view_id).collect();

    unsafe { transfer_tab(state, window, from_pane, tab_index, mode, None) };

    let Some(new_pane) = state.ui.pane_manager.panes.get(1) else {
        return;
    };
    let indices: Vec<usize> = new_pane
        .tabs
        .iter()
        .enumerate()
        .filter(|(_, tab)| placeholders.contains(&tab.view_id))
        .map(|(index, _)| index)
        .collect();
    // When it could not be carried (it was not inserted into the other pane), the temporary tab is
    // the only tab, so `close_tabs_unrecorded` refuses it as "the last tab" and the two panes
    // remain.
    unsafe { close_tabs_unrecorded(state, window, 1, &indices) };
}

/// Reopens the most recently closed tab into `pane_index` (#1343). Does nothing if the history is
/// empty.
///
/// **If the pane no longer exists, it touches no record and does nothing** — via the right-click
/// menu it is a post (`AppMessage::ReopenClosedTab`), so the pane may have been folded away before
/// delivery. If it popped first, a record with nowhere to be restored to would vanish silently.
///
/// The taking out of the record (the LIFO [`PaneManager::pop_closed_tab`]) and the restore body
/// ([`reopen_closed_entry`]) are separated so that a record the tab list popup (#1392) took out by
/// index also goes through the same restore body.
///
/// [`PaneManager::pop_closed_tab`]:
///     crate::presentation::windows::window_state::PaneManager::pop_closed_tab
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn reopen_closed_tab(state: &mut WindowState, window: HWND, pane_index: usize) {
    if state.ui.pane_manager.panes.get(pane_index).is_none() {
        return;
    }
    let Some(closed) = state.ui.pane_manager.pop_closed_tab() else {
        return;
    };
    unsafe { reopen_closed_entry(state, window, pane_index, closed) };
}

/// Reopens the closed-tab record `closed` into `pane_index` (#1343 / #1392).
///
/// The restore position follows the same convention as the duplicate of #1993 — **if restoring
/// into the same pane, the original display index** (clamped to the end if out of range), **if
/// restoring into another pane, the end**. What is carried over is also the same three as in a
/// duplicate (the navigation history, the current position in the history, the display state), and
/// it is enough to pass a `TabSeed` of `SeedOrigin::Reopen` to
/// [`NavigationController::open_path_in_new_tab`] — the branch that bypasses the setting
/// `window.new_tab_position` (#1994) is held by that side.
///
/// "The same pane" is judged by [`PaneId`](crate::presentation::components::pane::PaneId) — a pane
/// number can point at a different pane after promotion or re-creation (PR #2213 review P2).
///
/// Does nothing if the pane no longer exists. The caller has already taken out the record, so the
/// caller is responsible for checking beforehand whether the pane exists ([`reopen_closed_tab`]
/// does so. The tab list #1392 always restores into the active pane, so it cannot be absent).
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn reopen_closed_entry(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    closed: ClosedTab,
) {
    let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
        return;
    };
    let pane_id = pane.id;
    let pane_len = pane.tabs.len();
    let index = if closed.pane_id == pane_id {
        closed.tab_index
    } else {
        pane_len
    };
    let seed = TabSeed {
        origin: SeedOrigin::Reopen { index },
        history: closed.history,
        history_index: closed.history_index,
        selection: closed.selection,
    };
    unsafe {
        NavigationController::open_path_in_new_tab(
            state,
            window,
            pane_index,
            closed.path,
            None,
            Some(seed),
        );
    }
}

/// Reopens the most recently closed tab into the active pane (the body of the command
/// `reopen-closed-tab`, #1343).
///
/// A tab closed in the same pane goes to its original position, and one closed in another pane goes
/// to the end (see [`reopen_closed_tab`] for details). The setting `window.new_tab_position`
/// (#1994) is bypassed — unlike tab duplication (#1993) there is no reference such as "next to the
/// source", and it is meaningful to return to the original position. The limit is
/// [`ClosedTabHistory`](crate::presentation::windows::window_state::ClosedTabHistory)'s
/// [`CLOSED_TAB_HISTORY_LIMIT`](crate::presentation::windows::window_state::closed_tabs::CLOSED_TAB_HISTORY_LIMIT).
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn reopen_closed_tab_in_active_pane(state: &mut WindowState, window: HWND) {
    let pane_index = state.ui.pane_manager.active_pane_index();
    unsafe { reopen_closed_tab(state, window, pane_index) };
}

/// Switches to the `tab_index`-th tab (0-based) of the active pane (#1428).
///
/// The body of the number selection commands (`IDM_TAB_SELECT_1` to `IDM_TAB_SELECT_8` and
/// `IDM_TAB_SELECT_LAST`). For an out-of-range index or the same tab, [`activate_tab`] does
/// nothing — pressing "go to the 5th" when there are 3 tabs gets no reaction and does not move to
/// the end (the display jumping on a mistaken press does more harm).
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn select_tab_at(state: &mut WindowState, window: HWND, tab_index: usize) {
    let pane_index = state.ui.pane_manager.active_pane_index();
    unsafe { activate_tab(state, window, pane_index, tab_index, TabFocus::ContentView) };
}

/// Switches to the last tab of the active pane
/// ([`menu::IDM_TAB_SELECT_LAST`](crate::presentation::components::menu::IDM_TAB_SELECT_LAST),
/// #1428). It points at the end regardless of the count.
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn select_last_tab(state: &mut WindowState, window: HWND) {
    let pane_index = state.ui.pane_manager.active_pane_index();
    let Some(last) = state
        .ui
        .pane_manager
        .panes
        .get(pane_index)
        .and_then(|p| p.tabs.len().checked_sub(1))
    else {
        return;
    };
    unsafe { activate_tab(state, window, pane_index, last, TabFocus::ContentView) };
}

/// Jumps to the `tab_index`-th tab of `pane_index` (Enter in the tab list popup, #1392).
///
/// Unlike a click on the tab bar (`on_tab_selected`), **the switch body merges into
/// [`activate_tab`]**. When the specification crosses panes, the active pane is switched first —
/// `activate_tab` switches only within a pane, so specifying the **displayed tab** of the opposite
/// pane (`tab_index` equal to that pane's `active_tab_index`) makes `activate_tab` return early as
/// "already active", and the pane switch itself would be passed through. Only in that case the
/// cleanup of the pane switch is done by [`LayoutController::focus_pane`] (activation + tab bar
/// notification + focus to the content view, all in the one place that aligns them, #1404).
///
/// Does nothing if `pane_index` / `tab_index` is out of range.
///
/// # Safety
/// Win32 window operations for tab management.
pub unsafe fn jump_to_tab(
    state: &mut WindowState,
    window: HWND,
    pane_index: usize,
    tab_index: usize,
) {
    let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
        return;
    };
    if tab_index >= pane.tabs.len() {
        return;
    }
    let active_tab_index = pane.active_tab_index();
    let pane_changed = pane_index != state.ui.pane_manager.active_pane_index();
    if tab_index != active_tab_index {
        if pane_changed {
            state.ui.pane_manager.set_active_pane_index(pane_index);
        }
        unsafe { activate_tab(state, window, pane_index, tab_index, TabFocus::ContentView) };
    } else if pane_changed {
        LayoutController::focus_pane(state, window, pane_index);
    }
}

/// Moves the active tab one position left (`forward=false`) / right (`forward=true`) (#1428).
/// `true` if it moved.
///
/// This is the keyboard version of drag reordering (#901), so the reflection also merges into the
/// same [`PaneLifecycleController::reorder_tab`] — only the order changes and **the displayed tab
/// does not change**, so none of re-listing, re-attaching the watcher, Panel notification or
/// layout recalculation is needed (`Pane::move_tab` makes the active tab follow by identity, and
/// `set_current_sel` brings in a tab that went out of the window).
///
/// **At the ends it does nothing.** [`switch_tab`] cycles forward and backward, but this one does
/// not — if pressing right on the last tab jumped to the head each time, the whole strip would spin
/// in the middle of reordering.
///
/// [`PaneLifecycleController::reorder_tab`]:
///     crate::presentation::windows::window_state::PaneLifecycleController::reorder_tab
pub fn move_active_tab(state: &mut WindowState, forward: bool) -> bool {
    let pane_index = state.ui.pane_manager.active_pane_index();
    let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
        return false;
    };
    let from = pane.active_tab_index();
    let to = if forward {
        if from + 1 >= pane.tabs.len() {
            return false;
        }
        from + 1
    } else {
        if from == 0 {
            return false;
        }
        from - 1
    };
    PaneLifecycleController::reorder_tab(state, pane_index, from, to);
    true
}

fn trigger_layout(window: HWND, state: &mut WindowState) {
    unsafe {
        let mut rect = windows::Win32::Foundation::RECT::default();
        let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
        crate::presentation::windows::main_window_layout::MainWindowLayout::layout(
            window,
            state,
            rect.right - rect.left,
            rect.bottom - rect.top,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{
        CLOSE_TAB_FOCUS_FIRST, CLOSE_TAB_FOCUS_LAST, CLOSE_TAB_FOCUS_LEFT, CLOSE_TAB_FOCUS_RECENT,
        CLOSE_TAB_FOCUS_RIGHT, NEW_TAB_LOCATION_CURRENT, NEW_TAB_LOCATION_HOME, WindowConfig,
    };

    fn config_with(location: Option<&str>) -> AppConfig {
        AppConfig {
            window: WindowConfig {
                new_tab_location: location.map(str::to_string),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn current() -> VirtualPath {
        VirtualPath::Physical(std::path::PathBuf::from("C:\\Users\\foo"))
    }

    /// The default (unset) stays at the current path = the behavior as before (#1261).
    #[test]
    fn test_new_tab_path_defaults_to_current_path() {
        let path = new_tab_path(&config_with(None), current());
        assert_eq!(path, current());
        assert!(!HomeController::is_home(&path));
    }

    /// The "Home" setting opens `home://`. It also checks that the form makes `is_home` true (even
    /// if the strings match, a different wrapper does not switch to the Home view).
    #[test]
    fn test_new_tab_path_home_setting_opens_home() {
        let path = new_tab_path(&config_with(Some(NEW_TAB_LOCATION_HOME)), current());
        assert!(HomeController::is_home(&path));
        assert_eq!(path, HomeController::home_path());
    }

    /// A background new tab (#1418). **That opening it does not change the displayed tab** is the
    /// reason this route exists, so the fact that a tab was added and the fact that nothing moved
    /// are pinned as a pair.
    ///
    /// `ItemListView::new` fails in a test with no parent window and leaves `list_view` as `None`,
    /// but what is looked at here is how the tabs grow and that the active tab is kept, so it has
    /// no effect.
    #[test]
    fn opening_a_background_tab_keeps_the_visible_tab_and_pane() {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, push_second_pane,
        };

        let mut state = create_test_state();
        push_second_pane(&mut state);
        state.ui.pane_manager.set_active_pane_index(0);
        let before = state.ui.pane_manager.panes[0].get_current_path().clone();
        let target = VirtualPath::from_physical(std::path::PathBuf::from("D:\\work"));

        // Open into the inactive pane 1 (equivalent to a middle click in the opposite pane).
        unsafe {
            open_path_in_background_tab(&mut state, HWND(std::ptr::null_mut()), 1, target.clone());
        }

        assert_eq!(
            state.ui.pane_manager.panes[1].tabs.len(),
            2,
            "the specified pane should gain one tab"
        );
        assert_eq!(
            state.ui.pane_manager.panes[1].tabs[1]
                .navigator
                .get_current_path(),
            &target,
            "the added tab should point at the specified path"
        );
        assert_eq!(
            state.ui.pane_manager.panes[1].active_tab_index(),
            0,
            "the active tab is not moved (not moving to the opened tab is the requirement of this route)"
        );
        assert_eq!(
            state.ui.pane_manager.active_pane_index(),
            0,
            "the active pane is not moved either (it would be surprising if one middle click in the opposite pane moved the operation target)"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].get_current_path(),
            &before,
            "the place being seen does not change"
        );
    }

    /// A background tab **does not submit a listing** (lazy load, #1418). Every route of switching
    /// calls `refresh_pane` after the switch, so running it here would only be thrown away. If a
    /// submission were added, every middle click would go read a place that is slow to reach.
    #[test]
    fn opening_a_background_tab_does_not_start_listing() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        unsafe {
            open_path_in_background_tab(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                VirtualPath::from_physical(std::path::PathBuf::from("D:\\work")),
            );
        }

        assert!(
            state.ui.pane_manager.panes[0]
                .tabs
                .iter()
                .all(|t| t.in_flight_listing.is_none()),
            "no listing job is attached at the moment it is opened"
        );
    }

    /// A background tab sets `deferred_settle` at the moment it is opened, and the mark is
    /// consumed as soon as the first listing is submitted by activation (`switch_tab` →
    /// `refresh_pane`) (#2054).
    #[test]
    fn a_background_tab_settles_on_its_first_activation() {
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state,
        };

        let mut state = create_test_state();
        let _rx = attach_listing_job_manager(&mut state);

        unsafe {
            open_path_in_background_tab(&mut state, null_hwnd(), 0, vpath("D:\\work"));
        }

        assert!(
            state.ui.pane_manager.panes[0].tabs[1].deferred_settle,
            "the new tab should get the mark"
        );
        assert!(
            !state.ui.pane_manager.panes[0].tabs[0].deferred_settle,
            "the mark must not spread to the existing tab"
        );

        unsafe {
            switch_tab(&mut state, null_hwnd(), true);
        }

        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            1,
            "the tab activated should be the new tab"
        );
        let job = state.ui.pane_manager.panes[0].tabs[1]
            .in_flight_listing
            .expect("the first listing is submitted by the activation route (refresh_pane)");
        assert!(
            state.ui.pane_manager.panes[0].tabs[1].deferred_settle,
            "the mark is not cleared by submission alone (if the listing fails, the next re-listing retries)"
        );

        // Deliver the success of the listing (the worker's completion notification does not reach
        // the state, so feed it by hand).
        let target = vpath("D:\\work");
        let canonical = target.to_canonical_url();
        let fs = state.services.file_system.clone();
        crate::presentation::windows::window_state::DirectoryListingController::handle_list_dir_complete(
            &mut state,
            null_hwnd(),
            crate::application::job_manager::ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: target.clone(),
                result: Ok(crate::application::navigator::PreparedListing {
                    path: target,
                    fs,
                    items: vec![],
                    kind: crate::application::navigator::NavKind::Settle,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert!(
            !state.ui.pane_manager.panes[0].tabs[1].deferred_settle,
            "once the listing is settled the mark is cleared (later F5 is Replace)"
        );
        assert!(
            state
                .services
                .history_manager
                .get_history()
                .unwrap()
                .contains(&canonical),
            "the place opened in the background tab appears in the address history (the subject of #2054)"
        );
    }

    /// Even if the user **goes back to the original tab** while the first listing (Settle) is
    /// running after activating a background tab, the completion that arrives puts that place into
    /// the history (PR#2058 review).
    ///
    /// A switch discards only the in-flight job of the destination tab, so the Settle job survives
    /// and its completion reaches the hidden tab. If it is not registered there, the mark is
    /// cleared but the place is not in the history, and re-activation is `Replace` and never
    /// registers it.
    #[test]
    fn a_background_tab_is_registered_even_if_the_user_switches_away_before_it_lands() {
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state,
        };

        let mut state = create_test_state();
        let _rx = attach_listing_job_manager(&mut state);
        let target = vpath("D:\\work");
        unsafe {
            open_path_in_background_tab(&mut state, null_hwnd(), 0, target.clone());
            switch_tab(&mut state, null_hwnd(), true);
        }
        let job = state.ui.pane_manager.panes[0].tabs[1]
            .in_flight_listing
            .expect("premise: the first listing was submitted by the activation");

        // Go back to the original tab without waiting for completion. The job of the background tab
        // is not discarded.
        unsafe { switch_tab(&mut state, null_hwnd(), false) };
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 0);
        assert_eq!(
            state.ui.pane_manager.panes[0].tabs[1].in_flight_listing,
            Some(job),
            "premise: a switch discards only the in-flight job of the destination, so the job of the background tab survives"
        );

        let fs = state.services.file_system.clone();
        crate::presentation::windows::window_state::DirectoryListingController::handle_list_dir_complete(
            &mut state,
            null_hwnd(),
            crate::application::job_manager::ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: target.clone(),
                result: Ok(crate::application::navigator::PreparedListing {
                    path: target.clone(),
                    fs,
                    items: vec![],
                    kind: crate::application::navigator::NavKind::Settle,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert!(
            state
                .services
                .history_manager
                .get_history()
                .unwrap()
                .contains(&target.to_canonical_url()),
            "even a completion that reached a hidden tab puts that place into the address history"
        );
        assert!(
            !state.ui.pane_manager.panes[0].tabs[1].deferred_settle,
            "registration is done, so the mark is cleared"
        );
    }

    /// A `ConfigStore` that returns a fixed `AppConfig`. Used to swap only the setting values.
    struct FixedConfigStore(AppConfig);

    impl crate::domain::config::ConfigStore for FixedConfigStore {
        fn load(&self) -> AppConfig {
            self.0.clone()
        }
        fn save(&self, _config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    /// A test state with merging into an existing tab (#1712) set `on` / `off`.
    fn state_with_find_existing(on: bool) -> WindowState {
        use crate::domain::config::NEW_TAB_FIND_EXISTING_PANE;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        let config = AppConfig {
            window: WindowConfig {
                new_tab_find_existing: on.then(|| NEW_TAB_FIND_EXISTING_PANE.to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        state.services.config_repository = Some(std::sync::Arc::new(FixedConfigStore(config)));
        state
    }

    fn vpath(path: &str) -> VirtualPath {
        VirtualPath::from_physical(std::path::PathBuf::from(path))
    }

    /// [`set_tab_locked`] rewrites both `Tab::attrs.locked` and the lock display of the tab bar
    /// (#1395). If only one of them changed, there would be a moment when the container and the
    /// bar disagree.
    #[test]
    fn set_tab_locked_updates_tab_and_bar() {
        use crate::presentation::components::specs::TabControlOperation;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockTabControl;

        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].add_tab(vpath("D:\\work"));

        let mut mock_tc = Box::new(MockTabControl::new());
        mock_tc.insert_tab(0, "C", None);
        mock_tc.insert_tab(1, "D", None);
        let locked_bar = mock_tc.locked.clone();
        state.ui.pane_manager.panes[0].tab_control = Some(mock_tc);

        set_tab_locked(&mut state, 0, 1, true);

        assert!(
            state.ui.pane_manager.panes[0].tabs[1].attrs.locked,
            "locked on the model side should be set"
        );
        assert!(
            !state.ui.pane_manager.panes[0].tabs[0].attrs.locked,
            "it must not spread to other tabs"
        );
        assert_eq!(
            *locked_bar.lock().unwrap(),
            vec![false, true],
            "the lock display of the tab bar should be reflected too"
        );

        set_tab_locked(&mut state, 0, 1, false);
        assert!(
            !state.ui.pane_manager.panes[0].tabs[1].attrs.locked,
            "clearing should be reflected too"
        );
        assert_eq!(*locked_bar.lock().unwrap(), vec![false, false]);
    }

    /// Nothing happens for an out-of-range index (no panic).
    #[test]
    fn set_tab_locked_ignores_out_of_range_index() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        set_tab_locked(&mut state, 0, 5, true);
        set_tab_locked(&mut state, 5, 0, true);
        assert!(!state.ui.pane_manager.panes[0].tabs[0].attrs.locked);
    }

    /// [`toggle_tab_lock`] inverts the current value and hands it to the writer
    /// ([`set_tab_locked`]).
    #[test]
    fn toggle_tab_lock_flips_current_value() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        assert!(!state.ui.pane_manager.panes[0].tabs[0].attrs.locked);

        toggle_tab_lock(&mut state, 0, 0);
        assert!(state.ui.pane_manager.panes[0].tabs[0].attrs.locked);

        toggle_tab_lock(&mut state, 0, 0);
        assert!(!state.ui.pane_manager.panes[0].tabs[0].attrs.locked);
    }

    /// [`set_tab_color`] writes to `TabDecorationManager` per key (canonical URL) and applies
    /// `apply_decoration` to **the tabs of all panes that have the same place open** (#1437).
    #[test]
    fn set_tab_color_applies_to_all_tabs_with_same_path() {
        use crate::domain::tag::TagColor;
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, push_second_pane,
        };
        use crate::tests::mocks::ui_mock::MockTabControl;

        let mut state = create_test_state();
        push_second_pane(&mut state);
        // The default tab of both panes is "C:\\" (the initial path of `pane_test_support`), and
        // they point at the same key.
        let mut calls_per_pane = Vec::new();
        for pane in state.ui.pane_manager.panes.iter_mut() {
            let mock_tc = Box::new(MockTabControl::new());
            calls_per_pane.push(mock_tc.calls.clone());
            pane.tab_control = Some(mock_tc);
            pane.sync_tabs();
        }

        let path = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();
        for calls in &calls_per_pane {
            calls.lock().unwrap().clear();
        }
        set_tab_color(&mut state, &path, Some(TagColor::Red));

        let key = path.to_canonical_url();
        assert_eq!(
            state
                .services
                .tab_decoration_manager
                .get(&key)
                .and_then(|d| d.color),
            Some(TagColor::Red),
            "it should be saved in the manager"
        );

        for (i, calls) in calls_per_pane.iter().enumerate() {
            let calls = calls.lock().unwrap();
            assert!(
                calls
                    .iter()
                    .any(|c: &String| c == &format!("set_tab_color(0, {:?})", Some(TagColor::Red))),
                "the color was not reflected to the tab bar of pane {i}: {calls:?}"
            );
        }
    }

    /// `color: None` removes the entry of `TabDecorationManager` (deleted if there is no label).
    #[test]
    fn set_tab_color_none_clears_entry() {
        use crate::domain::tag::TagColor;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        let path = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();
        let key = path.to_canonical_url();

        set_tab_color(&mut state, &path, Some(TagColor::Blue));
        assert!(state.services.tab_decoration_manager.get(&key).is_some());

        set_tab_color(&mut state, &path, None);
        assert!(
            state.services.tab_decoration_manager.get(&key).is_none(),
            "removing the color should remove the whole entry if there is no label"
        );
    }

    /// Confirming the initial value unchanged without a custom name is "no change" (#1437). If it
    /// were applied, the heading of `home://` would be pinned in that language. If there is a
    /// custom name, re-applying the same value is fine.
    #[test]
    fn confirming_the_default_name_unchanged_is_a_no_op() {
        assert!(unchanged_default_name(false, "ホーム", "ホーム"));
        assert!(unchanged_default_name(false, "ホーム", " ホーム "));
        assert!(!unchanged_default_name(false, "ホーム", "作業"));
        assert!(!unchanged_default_name(true, "作業", "作業"));
    }

    /// With merging ON, opening the same place does not add a tab and **switches to that tab**
    /// (#1712).
    #[test]
    fn find_existing_switches_to_the_tab_instead_of_adding_one() {
        let mut state = state_with_find_existing(true);
        state.ui.pane_manager.panes[0].add_tab(vpath("D:\\work"));
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 0);

        unsafe {
            open_path_in_background_tab(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                vpath("D:\\work"),
            );
        }

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            2,
            "do not add one if a tab at the same place already exists"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            1,
            "switch to the tab that was found (the observation point of merging)"
        );
    }

    /// The target of a merge (#1712) is an existing tab, so `deferred_settle` must not be set
    /// (setting it would make the next activation replace the history with Settle).
    #[test]
    fn joining_an_existing_tab_does_not_mark_it() {
        let mut state = state_with_find_existing(true);
        state.ui.pane_manager.panes[0].add_tab(vpath("D:\\work"));

        unsafe {
            open_path_in_background_tab(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                vpath("D:\\work"),
            );
        }

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            2,
            "the merge target is already listed. Making it Settle would replace the history"
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .tabs
                .iter()
                .all(|t| !t.deferred_settle),
            "the merge target is already listed. Making it Settle would replace the history"
        );
    }

    /// The identity for merging is **a comparison through `normalize()`** (#1712). Even when opened
    /// with a drive-relative path (`W:`, #958), it merges into the tab of the drive root.
    ///
    /// With a plain `==` or with canonical URL strings, this form does not match and a tab would be
    /// added (neither aligns drive-relative paths. It is pinned by
    /// `test_same_location_identity_uses_normalized_eq` of `domain::virtual_path`).
    #[test]
    fn find_existing_matches_drive_relative_spelling() {
        let mut state = state_with_find_existing(true);
        state.ui.pane_manager.panes[0].add_tab(vpath("W:\\"));

        unsafe {
            open_path_in_background_tab(&mut state, HWND(std::ptr::null_mut()), 0, vpath("W:"));
        }

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            2,
            "`W:` and `W:\\` are the same place, so do not add one"
        );
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 1);
    }

    /// With merging OFF (the default), even the same place gets a new tab, and the displayed tab is
    /// not moved. **The difference from an implementation that ignores the setting and always
    /// merges** shows up here.
    #[test]
    fn without_find_existing_the_same_path_opens_another_tab() {
        let mut state = state_with_find_existing(false);
        state.ui.pane_manager.panes[0].add_tab(vpath("D:\\work"));

        unsafe {
            open_path_in_background_tab(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                vpath("D:\\work"),
            );
        }

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            3,
            "the default is always a new tab, as before"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            0,
            "it opens in the background, so the displayed tab does not move"
        );
    }

    /// The search range is **only the tabs of that pane** (symmetric with "tabs increase in the
    /// pane that was middle-clicked" of #1418). Even if the opposite pane has a tab at the same
    /// place, a new tab is added to this pane.
    #[test]
    fn find_existing_does_not_look_at_the_other_pane() {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let mut state = state_with_find_existing(true);
        push_second_pane(&mut state);
        state.ui.pane_manager.set_active_pane_index(0);
        state.ui.pane_manager.panes[1].add_tab(vpath("D:\\work"));

        unsafe {
            open_path_in_background_tab(
                &mut state,
                HWND(std::ptr::null_mut()),
                0,
                vpath("D:\\work"),
            );
        }

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            2,
            "a tab in the opposite pane does not become a merge target"
        );
        assert_eq!(
            state.ui.pane_manager.panes[1].active_tab_index(),
            0,
            "the display of the opposite pane is not moved"
        );
    }

    /// Merging into the opposite pane (a middle click in the opposite pane) switches only the tab
    /// of that pane. **The active pane is not moved** — the rule of #1418 that "one middle click
    /// does not move the operation target" is kept on the merge route too.
    #[test]
    fn merging_into_the_other_pane_keeps_the_active_pane() {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let mut state = state_with_find_existing(true);
        push_second_pane(&mut state);
        state.ui.pane_manager.set_active_pane_index(0);
        state.ui.pane_manager.panes[1].add_tab(vpath("D:\\work"));

        unsafe {
            open_path_in_background_tab(
                &mut state,
                HWND(std::ptr::null_mut()),
                1,
                vpath("D:\\work"),
            );
        }

        assert_eq!(
            state.ui.pane_manager.panes[1].tabs.len(),
            2,
            "it merged, so no tab is added"
        );
        assert_eq!(
            state.ui.pane_manager.panes[1].active_tab_index(),
            1,
            "the tab of that pane is switched"
        );
        assert_eq!(
            state.ui.pane_manager.active_pane_index(),
            0,
            "the active pane is not moved"
        );
    }

    /// Nothing happens if the merge target is already the active tab (the place being seen is that
    /// place, so there is nothing to switch to).
    #[test]
    fn find_existing_on_the_active_tab_changes_nothing() {
        let mut state = state_with_find_existing(true);
        let current = state.ui.pane_manager.panes[0].get_current_path().clone();

        unsafe {
            open_path_in_background_tab(&mut state, HWND(std::ptr::null_mut()), 0, current.clone());
        }

        assert_eq!(state.ui.pane_manager.panes[0].tabs.len(), 1);
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 0);
        assert_eq!(state.ui.pane_manager.panes[0].get_current_path(), &current);
    }

    /// A test state with a pane that has one selection (equivalent to a drag source).
    fn state_with_selection() -> WindowState {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::FocusedPane;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockListView;

        let mut state = create_test_state();
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        let lv = MockListView::new();
        lv.model_items.lock().unwrap().push(FileItem::new(
            "dragged.txt".to_string(),
            std::path::PathBuf::from("C:\\src\\dragged.txt"),
            FileType::File,
            0,
            None,
            0,
        ));
        *lv.item_count.lock().unwrap() = 1;
        lv.checked_indices.lock().unwrap().push(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state
    }

    /// A switch by drag dwell (#1498) **freezes the drag source before switching**.
    ///
    /// The switch hides that list and brings the list of another tab to the front, so without the
    /// freeze the selection-derived source (#597 / manual internal D&D) would be lost and the drop
    /// would read a "nothing selected" state. Exactly the same reason that the spring transition of
    /// the list (#902) freezes before the transition.
    #[test]
    fn drag_hover_switch_freezes_the_source_before_switching() {
        let mut state = state_with_selection();
        state.ui.pane_manager.panes[0].add_tab(vpath("D:\\work"));

        unsafe {
            switch_tab_for_drag_hover(&mut state, HWND(std::ptr::null_mut()), 0, 1);
        }

        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            1,
            "it switches to the tab that was dwelled on"
        );
        let frozen = state
            .ui
            .frozen_drag_source
            .as_ref()
            .expect("the source should be frozen before the switch");
        assert_eq!(
            frozen.sources.as_ref().map(|s| s.len()),
            Some(1),
            "what is frozen is the selection **before** the switch (the list after it is empty)"
        );
    }

    /// **The active pane is not moved** (the same reason as #902). A selection-derived-source drag
    /// reads the selection of the active pane at drop time, so if the active pane moved just
    /// because the drag dwelled on a tab of the opposite pane, the selection of another pane would
    /// be transferred.
    #[test]
    fn drag_hover_switch_keeps_the_active_pane() {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let mut state = state_with_selection();
        push_second_pane(&mut state);
        state.ui.pane_manager.set_active_pane_index(0);
        state.ui.pane_manager.panes[1].add_tab(vpath("D:\\work"));

        unsafe {
            switch_tab_for_drag_hover(&mut state, HWND(std::ptr::null_mut()), 1, 1);
        }

        assert_eq!(
            state.ui.pane_manager.panes[1].active_tab_index(),
            1,
            "the tab on the side that was dwelled on is switched"
        );
        assert_eq!(
            state.ui.pane_manager.active_pane_index(),
            0,
            "the active pane is not moved"
        );
    }

    /// An explicit `"current"` and an unknown value both fall to the current path.
    #[test]
    fn test_new_tab_path_current_and_unknown_stay_on_current_path() {
        for value in [NEW_TAB_LOCATION_CURRENT, "somewhere-else"] {
            let path = new_tab_path(&config_with(Some(value)), current());
            assert_eq!(path, current(), "{value:?} should keep the current path");
        }
    }

    // ===== Expansion of tab operations (#1428) =====

    /// Builds one pane with 4 tabs and makes the `active`-th one active. The second return value is
    /// **the selection index held by the tab bar (`MockTabControl`)**.
    ///
    /// **The point is to always attach the tab bar.** If `tab_control` stays `None`, the line of
    /// `set_current_sel` is never executed, and all tests stay green even if the tab bar's
    /// selection following is removed altogether. On a real machine this shows up as a mismatch
    /// such as "the list shows `D:\two` but the tab bar has `D:\three` selected".
    ///
    /// **Give each tab a different path.** If, after closing or reordering, "is the same tab still
    /// selected" is checked by index, a mix-up where the numbers merely moved up is missed
    /// (`remove_tab` keeps the active tab by number, so that is exactly what breaks). The check is
    /// done by path.
    fn state_with_tabs(active: usize) -> (WindowState, std::sync::Arc<std::sync::Mutex<usize>>) {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::ui_mock::MockTabControl;

        let mut state = create_test_state();
        let tab_control = Box::new(MockTabControl::new());
        let selected = tab_control.current_sel.clone();
        state.ui.pane_manager.panes[0].tab_control = Some(tab_control);
        // The initial tab of `Pane::new` was created before the tab bar was attached, so first copy
        // the current state to the tab bar.
        state.ui.pane_manager.panes[0].sync_tabs();
        for name in ["D:\\one", "D:\\two", "D:\\three"] {
            state.ui.pane_manager.panes[0].add_tab(vpath(name));
        }
        state.ui.pane_manager.panes[0].switch_tab(active);
        (state, selected)
    }

    /// Inserts the landing policy into `state` (#1992). The closing route **reads the setting every
    /// time it closes**, so just inserting it into `state` makes the policy take effect.
    fn set_close_tab_focus(state: &mut WindowState, value: &str) {
        let config = AppConfig {
            window: WindowConfig {
                close_tab_focus: Some(value.to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        state.services.config_repository = Some(std::sync::Arc::new(FixedConfigStore(config)));
    }

    fn tab_paths(state: &WindowState) -> Vec<VirtualPath> {
        state.ui.pane_manager.panes[0]
            .tabs
            .iter()
            .map(|t| t.navigator.get_current_path().clone())
            .collect()
    }

    fn active_path(state: &WindowState) -> VirtualPath {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone()
    }

    fn null_hwnd() -> HWND {
        HWND(std::ptr::null_mut())
    }

    /// The configured policy **actually takes effect on the command route (`Ctrl+F4`)** (#1992).
    ///
    /// The table of pure functions (`each_close_tab_focus_picks_its_own_survivor`) alone would stay
    /// green even if `close_tabs` passed the default without reading the setting — so this runs it
    /// all the way through **setting → displayed tab**. The scaffold is
    /// `[one, two, three(active), four]` (the initial tab of `state_with_tabs` + 3 tabs), an
    /// arrangement chosen so that the answer differs per policy.
    #[test]
    fn the_configured_focus_decides_which_tab_shows_after_ctrl_f4() {
        for (value, expected) in [
            (CLOSE_TAB_FOCUS_RIGHT, r"D:\three"),
            (CLOSE_TAB_FOCUS_LEFT, r"D:\one"),
            (CLOSE_TAB_FOCUS_FIRST, "C:\\"),
            (CLOSE_TAB_FOCUS_LAST, r"D:\three"),
        ] {
            let (mut state, selected) = state_with_tabs(2);
            set_close_tab_focus(&mut state, value);

            unsafe { close_active_tab(&mut state, null_hwnd()) };

            assert_eq!(active_path(&state), vpath(expected), "{value}");
            assert_eq!(
                *selected.lock().unwrap(),
                state.ui.pane_manager.panes[0].active_tab_index(),
                "{value}: the tab bar's selection also points at the same position as the model"
            );
        }
    }

    /// "The most recently active tab" (#1992). **The only policy that cannot be decided from
    /// the index**, so it is measured by building a history that lands on a tab that is neither an
    /// neighbor nor an end.
    ///
    /// The scaffold is `[C:\, one, two, three]`. Display `three` → `one` → `two`, and close `two`.
    /// None of the 4 index-derived policies picks `one` (right = `three` / left = `one`
    /// coincides, so **only left cannot be avoided** — instead "right" is placed as the control).
    #[test]
    fn the_recent_focus_lands_on_the_previously_shown_tab() {
        let (mut state, _) = state_with_tabs(3);
        {
            let pane = &mut state.ui.pane_manager.panes[0];
            pane.switch_tab(1); // one
            pane.switch_tab(2); // two (this one is closed)
        }
        set_close_tab_focus(&mut state, CLOSE_TAB_FOCUS_RECENT);

        unsafe { close_active_tab(&mut state, null_hwnd()) };

        assert_eq!(
            active_path(&state),
            vpath(r"D:\one"),
            "it does not go back to the tab that was displayed just before"
        );

        // Control: with the default (right) on the same scaffold, it lands on a different tab
        // (`three`). Without this, an arrangement that happens to coincide could be misread as
        // "it is looking at the history".
        let (mut state, _) = state_with_tabs(3);
        {
            let pane = &mut state.ui.pane_manager.panes[0];
            pane.switch_tab(1);
            pane.switch_tab(2);
        }
        unsafe { close_active_tab(&mut state, null_hwnd()) };
        assert_eq!(
            active_path(&state),
            vpath(r"D:\three"),
            "control: the default is the tab on the right"
        );
    }

    /// Closing with `Recent` right after startup (right after a session restore) **falls to the
    /// default (right)** (#1992).
    ///
    /// The history is state within a session, so right after a restore there is only the one active
    /// tab. If the first tab that `Pane::new` pushed remains here, it lands on a **tab that has
    /// never been displayed in this session** — `state_with_tabs` always goes through `switch_tab`
    /// and so does not take that form, so the same assembly as the startup route (`make_pane` of
    /// `initialization.rs`) is reproduced here.
    #[test]
    fn recent_falls_back_to_the_default_right_after_a_session_restore() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        for name in [r"D:\one", r"D:\two", r"D:\three"] {
            state.ui.pane_manager.panes[0].add_tab(vpath(name));
        }
        // The same placement as the restore at startup (it does not go through `switch_tab`).
        state.ui.pane_manager.panes[0].restore_active_tab_index(2);
        set_close_tab_focus(&mut state, CLOSE_TAB_FOCUS_RECENT);

        unsafe { close_active_tab(&mut state, null_hwnd()) };

        assert_eq!(
            active_path(&state),
            vpath(r"D:\three"),
            "if the history has only the one restored active tab, it falls to the tab on the right"
        );
    }

    /// **Closing the left tabs does not change the displayed tab.** `Pane::remove_tab` keeps the
    /// active tab by number, so called as it is, the active tab is swapped for another tab at the
    /// moment two tabs are gone. That is why it is checked by path (looking only at the index, `0`
    /// looks correct).
    #[test]
    fn closing_left_tabs_keeps_the_active_tab() {
        let (mut state, selected) = state_with_tabs(2);
        let before = active_path(&state);

        unsafe { close_tabs_around_active(&mut state, null_hwnd(), CloseRange::Left) };

        assert_eq!(
            tab_paths(&state).len(),
            2,
            "the 2 tabs on the left should be closed"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            0,
            "it moves up and the active tab becomes the first"
        );
        assert_eq!(
            active_path(&state),
            before,
            "the displayed tab does not change"
        );
        assert_eq!(
            *selected.lock().unwrap(),
            0,
            "the tab bar's selection also points at the same position as the model (if this is off, the click position and the display disagree)"
        );
    }

    /// The side that closes the right. Tabs left of the active one do not move, so the index also
    /// stays.
    #[test]
    fn closing_right_tabs_keeps_the_active_tab() {
        let (mut state, selected) = state_with_tabs(1);
        let before = active_path(&state);

        unsafe { close_tabs_around_active(&mut state, null_hwnd(), CloseRange::Right) };

        assert_eq!(
            tab_paths(&state).len(),
            2,
            "the 2 tabs on the right should be closed"
        );
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 1);
        assert_eq!(
            active_path(&state),
            before,
            "the displayed tab does not change"
        );
        assert_eq!(
            *selected.lock().unwrap(),
            1,
            "the tab bar's selection is also kept"
        );
    }

    /// "Close Other Tabs" leaves only the one active tab.
    #[test]
    fn closing_other_tabs_leaves_only_the_active_one() {
        let (mut state, selected) = state_with_tabs(2);
        let before = active_path(&state);

        unsafe { close_tabs_around_active(&mut state, null_hwnd(), CloseRange::Others) };

        assert_eq!(
            tab_paths(&state),
            vec![before],
            "only the active tab remains"
        );
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 0);
        assert_eq!(
            *selected.lock().unwrap(),
            0,
            "the tab bar's selection also moves up to the first"
        );
    }

    /// **Closing only inactive tabs does not re-list** (#1428). This is because neither the
    /// displayed tab nor the open folder has changed, and passing through here unconditionally
    /// would make the scan of `search://` start over from the beginning just from tidying a
    /// neighboring tab.
    ///
    /// Setting up a listing job is essential for the observation — if `job_manager` stays `None`,
    /// `request_navigation` returns before submitting, so even with the gate removed
    /// `in_flight_listing` stays `None` and the test is green. **Placing the side that closes the
    /// active tab itself as the control** is for the same reason; without a control, "a scaffold in
    /// which no listing ever runs" would be misread as "it is being suppressed".
    #[test]
    fn closing_inactive_tabs_does_not_re_enumerate() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let (mut state, _) = state_with_tabs(1);
        let _rx = attach_listing_job_manager(&mut state);

        unsafe { close_tabs_around_active(&mut state, null_hwnd(), CloseRange::Right) };

        assert!(
            state.ui.pane_manager.panes[0]
                .tabs
                .iter()
                .all(|t| t.in_flight_listing.is_none()),
            "closing only inactive tabs does not submit a listing"
        );

        unsafe { close_active_tab(&mut state, null_hwnd()) };

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "control: closing the active tab causes a switch, so the new tab is listed"
        );
    }

    /// `Ctrl+F4` delegates to [`close_tabs`]. **The branch that closes the active tab itself**
    /// (`active_is_closing`) is not stepped on by any of the bulk close tests, so the rule is
    /// pinned here — the default (`CloseTabFocus::Right`) of "the tab after the closed position;
    /// the left if there is none on the right".
    #[test]
    fn closing_the_active_tab_lands_on_the_next_one() {
        let (mut state, selected) = state_with_tabs(1);

        unsafe { close_active_tab(&mut state, null_hwnd()) };

        assert_eq!(tab_paths(&state).len(), 3, "only one tab is closed");
        assert_eq!(
            active_path(&state),
            vpath("D:\\two"),
            "to the tab after the closed one"
        );
        assert_eq!(*selected.lock().unwrap(), 1);
    }

    /// Only when the last tab is closed does it land on the previous tab (the fallback to the left
    /// of the default).
    #[test]
    fn closing_the_last_tab_lands_on_the_previous_one() {
        let (mut state, selected) = state_with_tabs(3);

        unsafe { close_active_tab(&mut state, null_hwnd()) };

        assert_eq!(tab_paths(&state).len(), 3);
        assert_eq!(
            active_path(&state),
            vpath("D:\\two"),
            "at the end, to the previous tab"
        );
        assert_eq!(*selected.lock().unwrap(), 2);
    }

    /// Nothing happens at the ends. "Close Other Tabs" in a pane with only one tab is the same
    /// (aligned with "the last tab is not closed" of `remove_tab`).
    #[test]
    fn closing_at_the_edges_does_nothing() {
        for (active, range) in [(0, CloseRange::Left), (3, CloseRange::Right)] {
            let (mut state, _) = state_with_tabs(active);
            let before = tab_paths(&state);
            unsafe { close_tabs_around_active(&mut state, null_hwnd(), range) };
            assert_eq!(tab_paths(&state), before, "no tab is closed at the ends");
        }

        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        let mut single = create_test_state();
        let before = tab_paths(&single);
        unsafe { close_tabs_around_active(&mut single, null_hwnd(), CloseRange::Others) };
        assert_eq!(
            tab_paths(&single),
            before,
            "nothing is closed if there is only one tab"
        );
    }

    /// **Closing a tab in a background pane does not move the focus** (#1991).
    ///
    /// The destination of [`LayoutController::restore_active_pane_focus`] is always
    /// `active_pane_index()`, and it does not look at the `pane_index` passed to
    /// [`close_tabs`]. The four command-derived entry points always pass the active pane, so it
    /// makes no difference, but the auto close of #1991 is also called for a background pane.
    ///
    /// **Place a control** — aiming the same steps at the active pane restores the focus. Looking
    /// at only one side would stay green even for the mutation "the restore was removed
    /// altogether".
    ///
    /// [`LayoutController::restore_active_pane_focus`]:
    ///     crate::presentation::windows::window_state::LayoutController::restore_active_pane_focus
    #[test]
    fn closing_a_tab_in_a_background_pane_does_not_move_focus() {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;
        use crate::tests::mocks::MockListView;

        /// Sets up lists in both panes and, when the second tab of `target_pane` is closed, returns
        /// **whether the lists of pane 0 received `set_focus`**.
        fn focus_restored_when_closing_in(target_pane: usize) -> bool {
            use crate::presentation::windows::window_state::pane_test_support::create_test_state;

            let mut state = create_test_state();
            push_second_pane(&mut state);
            state.ui.pane_manager.set_active_pane_index(0);

            // **Set lists in all tabs of pane 0 and observe all of them.** The restore destination
            // is the list of the tab that is active at that time, which changes with what is
            // closed — if the second tab of pane 0 was closed, the remaining first tab is the
            // destination; if the background pane was closed, the second tab of pane 0 is. Setting
            // only one would make the control side green with "it was not called because there
            // was no list".
            let mut watched = Vec::new();
            for pane_index in [0, 1] {
                let pane = &mut state.ui.pane_manager.panes[pane_index];
                pane.add_tab(vpath("D:\\one"));
                pane.switch_tab(1);
                for tab_index in 0..pane.tabs.len() {
                    let lv = MockListView::new();
                    if pane_index == 0 {
                        watched.push(lv.calls.clone());
                    }
                    pane.tabs[tab_index].list_view = Some(Box::new(lv));
                }
            }
            assert_eq!(
                watched.len(),
                2,
                "premise: both tabs of pane 0 are observed"
            );

            // What is closed is the active tab of the target pane (= the branch where the switch
            // cleanup runs).
            let active = state.ui.pane_manager.panes[target_pane].active_tab_index();
            assert!(
                unsafe { close_tabs(&mut state, null_hwnd(), target_pane, &[active]) },
                "premise: there are two tabs, so one can be closed"
            );

            watched
                .iter()
                .any(|calls| calls.lock().unwrap().iter().any(|c| c == "set_focus"))
        }

        assert!(
            !focus_restored_when_closing_in(1),
            "closing a tab in the background pane (1) does not move the focus to the active pane (0)"
        );
        assert!(
            focus_restored_when_closing_in(0),
            "control: when a tab of the active pane itself is closed, it is restored as before"
        );
    }

    /// The table of [`close_range_targets`]. The reference tab **always remains in every range**,
    /// so it never returns the whole count (it does not hit "the last tab is not closed" of
    /// [`close_tabs`]).
    ///
    /// The combinations that return empty are exactly the condition under which the right-click
    /// menu dims the item (#1734. The shared point so that the decision is not split into two
    /// places).
    #[test]
    fn close_range_targets_are_relative_to_the_anchor() {
        let cases: [(CloseRange, usize, usize, Vec<usize>); 9] = [
            (CloseRange::Others, 4, 1, vec![0, 2, 3]),
            (CloseRange::Left, 4, 1, vec![0]),
            (CloseRange::Right, 4, 1, vec![2, 3]),
            // The ends and a single tab — these become empty = dimmed in the menu.
            (CloseRange::Left, 4, 0, vec![]),
            (CloseRange::Right, 4, 3, vec![]),
            (CloseRange::Others, 1, 0, vec![]),
            (CloseRange::Left, 1, 0, vec![]),
            (CloseRange::Right, 1, 0, vec![]),
            // A reference out of range (when the tab bar and the model briefly disagree) returns
            // nothing.
            (CloseRange::Others, 3, 5, vec![]),
        ];
        for (range, count, anchor, expected) in cases {
            assert_eq!(
                close_range_targets(range, count, anchor, &vec![false; count]),
                expected,
                "{range:?} / {count} tabs / reference {anchor}"
            );
        }
    }

    /// Locked tabs (#1395) are silently excluded from the targets of a range close. If all are
    /// locked, it is empty (= dimmed in the menu; the premise of [`TabMenuEffect::is_enabled`],
    /// which shares the decision).
    #[test]
    fn close_range_targets_skip_locked() {
        // `[locked, plain, locked, plain]`. The reference is index 1 (plain).
        let locked = vec![true, false, true, false];
        assert_eq!(
            close_range_targets(CloseRange::Others, 4, 1, &locked),
            vec![3],
            "Close Other Tabs: the locked 0 and 2 remain"
        );
        assert_eq!(
            close_range_targets(CloseRange::Left, 4, 1, &locked),
            Vec::<usize>::new(),
            "Close Tabs to the Left: the only left tab (0) is locked, so empty"
        );
        assert_eq!(
            close_range_targets(CloseRange::Right, 4, 1, &locked),
            vec![3],
            "Close Tabs to the Right: 2 is locked and so excluded; only 3 remains"
        );

        // Empty if everything other than the reference is locked.
        let all_locked = vec![false, true, true, true];
        assert_eq!(
            close_range_targets(CloseRange::Others, 4, 0, &all_locked),
            Vec::<usize>::new(),
            "empty if all the others are locked"
        );
    }

    /// **The reference is decided by the argument, not by the active tab** (#1734). With "Close
    /// Others" relative to an inactive tab, what remains is that **pressed tab**, not the active
    /// tab.
    ///
    /// A control relative to the active tab (`D:\\three`) is placed alongside — without a control,
    /// a scaffold in which the two happen to coincide would be misread as "the reference is being
    /// carried".
    #[test]
    fn closing_around_an_explicit_anchor_spares_that_tab() {
        let (mut state, selected) = state_with_tabs(3);

        unsafe { close_tabs_in_range(&mut state, null_hwnd(), 0, 1, CloseRange::Others) };

        assert_eq!(
            tab_paths(&state),
            vec![vpath("D:\\one")],
            "what remains is the pressed tab (not D:\\three, which was active)"
        );
        assert_eq!(*selected.lock().unwrap(), 0);

        let (mut state, _) = state_with_tabs(3);
        unsafe { close_tabs_around_active(&mut state, null_hwnd(), CloseRange::Others) };
        assert_eq!(
            tab_paths(&state),
            vec![vpath("D:\\three")],
            "control: an entry point that passes no reference leaves the active tab"
        );
    }

    /// Dummy view_ids for `tab_count` tabs (sequential from `ViewId(0)`). The table-driven check
    /// requires only "index → identity", so the content needs no meaning.
    fn view_ids(tab_count: usize) -> Vec<ViewId> {
        (0..tab_count as u64).map(ViewId).collect()
    }

    /// The table of [`next_active_after_close`] (#1734, PR #1998 review P2). It looks only at the
    /// default [`CloseTabFocus::Right`] (the other policies are in
    /// `each_close_tab_focus_picks_its_own_survivor`).
    ///
    /// **The fallback to the previous one coincides in result with the clamping of `remove_tab`**,
    /// so a check through `close_tabs` stayed green even with the branch removed (measured). Now
    /// that the rule is confined to one place, both branches are measured directly here.
    #[test]
    fn the_next_active_tab_is_the_nearest_survivor() {
        // (description, targets, count, active, expected)
        let cases = [
            (
                "to the next remaining tab (close just one)",
                &[1usize][..],
                4,
                1,
                Some(2),
            ),
            (
                "even in a bulk close that also removes those below the active one, the next remaining tab (the shape of #1998 P2)",
                &[0, 1][..],
                4,
                1,
                Some(2),
            ),
            (
                "Close Other Tabs: the one remaining tab is the pressed one",
                &[0, 1, 2][..],
                4,
                1,
                Some(3),
            ),
            ("last closed → previous", &[3][..], 4, 3, Some(2)),
            (
                "if everything behind is gone, the nearest survivor in front",
                &[2, 3][..],
                4,
                2,
                Some(1),
            ),
            (
                "if no tab remains, there is no landing either",
                &[0, 1][..],
                2,
                0,
                None,
            ),
        ];
        for (desc, targets, count, active, expected) in cases {
            assert_eq!(
                next_active_after_close(
                    CloseTabFocus::Right,
                    targets,
                    &view_ids(count),
                    active,
                    &[],
                ),
                expected,
                "{desc}"
            );
        }
    }

    /// The landing per policy (#1992). **The same scaffold goes through all 5 policies**, so
    /// removing any one arm makes the expected value of another policy fail — if a separate
    /// scaffold were built for each arm, a mix-up would be hidden by "both give the same answer".
    ///
    /// The scaffold is `[T0, T1, T2(active), T3, T4]` and only T2 is closed. The arrangement is
    /// chosen so that left and right return different answers and the first / last are also
    /// different indices. The activation history is, newest first, **T2 (active, being closed) → T4
    /// → T0**, and it checks that `Recent` picks "T4, the next newest after skipping the one being
    /// closed".
    #[test]
    fn each_close_tab_focus_picks_its_own_survivor() {
        let ids = view_ids(5);
        let targets = [2usize];
        let recent_first = [ids[2], ids[4], ids[0]];
        let cases = [
            (CloseTabFocus::Right, Some(3)),
            (CloseTabFocus::Left, Some(1)),
            (CloseTabFocus::First, Some(0)),
            (CloseTabFocus::Last, Some(4)),
            (CloseTabFocus::Recent, Some(4)),
        ];
        for (focus, expected) in cases {
            assert_eq!(
                next_active_after_close(focus, &targets, &ids, 2, &recent_first),
                expected,
                "{focus:?}"
            );
        }
    }

    /// The fallback when closing at an end (#1992). `Right` goes around to the left if every tab on
    /// the right is gone, and `Left` goes around to the right if every tab on the left is gone —
    /// **that a user who chose "the tab on the right" does not lose the landing when closing the
    /// last tab** is the key of the default (the behavior as before).
    #[test]
    fn the_left_and_right_policies_fall_back_to_each_other_at_the_ends() {
        let ids = view_ids(3);
        assert_eq!(
            next_active_after_close(CloseTabFocus::Right, &[2], &ids, 2, &[]),
            Some(1),
            "closing the last tab leaves none on the right, so go left"
        );
        assert_eq!(
            next_active_after_close(CloseTabFocus::Left, &[0], &ids, 0, &[]),
            Some(1),
            "closing the first tab leaves none on the left, so go right"
        );
    }

    /// `Recent` **falls to the default (right) if no tab remains in the history** (#1992). The
    /// history is state within a session, so right after tabs were restored at startup there is
    /// only one entry — returning `None` there would lose the landing and fall back to leaving it
    /// to the clamping of `remove_tab`.
    #[test]
    fn recent_falls_back_to_the_default_rule_when_the_history_is_empty() {
        let ids = view_ids(4);
        assert_eq!(
            next_active_after_close(CloseTabFocus::Recent, &[1], &ids, 1, &[]),
            Some(2),
            "the tab on the right if the history is empty"
        );
        assert_eq!(
            next_active_after_close(CloseTabFocus::Recent, &[1], &ids, 1, &[ids[1]]),
            Some(2),
            "the tab on the right also when the history holds only the one being closed"
        );
    }

    /// **When the active tab itself is included in a bulk close, the next active tab is followed by
    /// identity** (#1734. PR review P2).
    ///
    /// [`Pane::remove_tab`] **keeps the active tab by number**, so if the indices below the active
    /// one decrease in the middle of removing in descending order, the kept number points one tab
    /// further back each time. With `[T0, T1(active), T2(pressed), T3]`, choosing "Close Tabs to
    /// the Left" on T2: right when T1 is removed, number 1 points at T2 and is correct, but the
    /// following removal of T0 shifts number 1 to T3 — **the display, the watcher and the
    /// re-listing switch to another folder, jumping over the reference that was pressed**.
    ///
    /// The scaffold must have the form "there are targets below the active one too". In an
    /// arrangement where the active tab is the first of the targets (`close_active_tab` or "Close
    /// Others") the shift does not occur, and fixing or breaking it gives the same result.
    #[test]
    fn closing_across_the_active_tab_lands_on_the_anchor() {
        let (mut state, selected) = state_with_tabs(1);
        let anchor_path = state.ui.pane_manager.panes[0].tabs[2]
            .navigator
            .get_current_path()
            .clone();

        // The pressed one is the third (index 2). The targets are the 2 tabs 0 (inactive) and 1
        // (active).
        unsafe { close_tabs_in_range(&mut state, null_hwnd(), 0, 2, CloseRange::Left) };

        assert_eq!(
            tab_paths(&state).len(),
            2,
            "the 2 tabs on the left are closed"
        );
        assert_eq!(
            active_path(&state),
            anchor_path,
            "when the active tab disappears it lands on the pressed tab (not the one behind it)"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            0,
            "it moves up and becomes the first"
        );
        assert_eq!(
            *selected.lock().unwrap(),
            0,
            "the tab bar's selection also points at the same position as the model"
        );
    }

    /// **A duplicate copies the place of the pressed tab.** If it looked at
    /// `pane.get_current_path()` (the place of the active tab), pressing an inactive tab would
    /// duplicate another tab that is visible.
    #[test]
    fn duplicating_copies_the_given_tab_not_the_active_one() {
        let (mut state, _) = state_with_tabs(3);

        unsafe { duplicate_tab(&mut state, null_hwnd(), 0, 1) };

        assert_eq!(
            tab_paths(&state).last(),
            Some(&vpath("D:\\one")),
            "the tab added at the end is at the same place as the pressed tab"
        );
    }

    /// The normalization of [`close_tabs`]. Out-of-range values are dropped, duplicates are counted
    /// once, and **if everything is specified, nothing is done** (it does not choose on its own
    /// which to keep).
    #[test]
    fn close_tabs_normalizes_the_given_indices() {
        let (mut state, _) = state_with_tabs(0);
        let all: Vec<usize> = (0..4).collect();
        assert!(
            !unsafe { close_tabs(&mut state, null_hwnd(), 0, &all) },
            "if everything is specified, no tab is closed"
        );
        assert_eq!(tab_paths(&state).len(), 4);

        // Even when duplicates and out-of-range values are mixed in, only the one tab at index 1
        // disappears.
        assert!(unsafe { close_tabs(&mut state, null_hwnd(), 0, &[1, 1, 99]) });
        assert_eq!(tab_paths(&state).len(), 3);
        assert_eq!(
            tab_paths(&state)[1],
            vpath("D:\\two"),
            "only the one tab `D:\\\\one` was closed"
        );
    }

    /// A locked tab (#1395) does not disappear even when passed to `close_tabs`. The callers
    /// include the dir watcher, so here it is merely excluded silently (no toast is shown).
    #[test]
    fn close_tabs_leaves_locked_target() {
        let (mut state, _) = state_with_tabs(0);
        state.ui.pane_manager.panes[0].tabs[1].attrs.locked = true;
        let before = tab_paths(&state)[1].clone();

        assert!(
            unsafe { close_tabs(&mut state, null_hwnd(), 0, &[1, 2]) },
            "2, which is not locked, can be closed"
        );

        assert_eq!(tab_paths(&state).len(), 3, "the one locked tab remains");
        assert!(
            tab_paths(&state).contains(&before),
            "the locked tab still exists"
        );
    }

    /// Before a tab is closed, the last cursor position of the folder it was showing is remembered
    /// (#1405).
    #[test]
    fn closing_a_tab_records_its_cursor() {
        let (mut state, _) = state_with_tabs(0);
        seed_view_on_tab(&mut state, 1, &["a.txt", "b.txt", "c.txt"], 1, &[], 0);
        let closing_path = tab_paths(&state)[1].clone();

        assert!(unsafe { close_tabs(&mut state, null_hwnd(), 0, &[1]) });

        let pos = state
            .services
            .history_manager
            .remembered_cursor(&closing_path.to_canonical_url())
            .expect("it should be remembered from the display of the closed tab");
        assert_eq!(pos.name, "b.txt");
    }

    /// The number selection is converted to 0-based before being passed (`select-tab-3` is the 3rd
    /// = index 2). For an out-of-range number it **does nothing** — moving to the end would make
    /// the display jump on a mistaken press.
    #[test]
    fn selecting_a_tab_by_number_lands_on_that_tab() {
        let (mut state, _) = state_with_tabs(0);

        unsafe { select_tab_at(&mut state, null_hwnd(), 2) };
        assert_eq!(active_path(&state), vpath("D:\\two"), "to the 3rd tab");

        unsafe { select_tab_at(&mut state, null_hwnd(), 9) };
        assert_eq!(
            active_path(&state),
            vpath("D:\\two"),
            "a number that does not exist does not move (it does not go to the end)"
        );

        unsafe { select_last_tab(&mut state, null_hwnd()) };
        assert_eq!(active_path(&state), vpath("D:\\three"), "to the last tab");
    }

    /// Reordering **follows with the moved tab still selected**. That the order of the strip
    /// changed and that the displayed tab has not changed are pinned as a pair (looking at only
    /// one, a state where the order changed but a different tab is selected would be missed).
    #[test]
    fn moving_the_active_tab_carries_the_selection() {
        let (mut state, selected) = state_with_tabs(1);

        assert!(move_active_tab(&mut state, true), "it should move right");

        assert_eq!(
            tab_paths(&state)[1],
            vpath("D:\\two"),
            "the tab one position to the right swaps to the front"
        );
        assert_eq!(tab_paths(&state)[2], vpath("D:\\one"));
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            2,
            "the active tab follows the moved tab"
        );
        assert_eq!(active_path(&state), vpath("D:\\one"));
        assert_eq!(
            *selected.lock().unwrap(),
            2,
            "the tab bar's selection also follows the moved tab"
        );
    }

    /// **It does not cycle at the ends** (unlike switching to the previous / next tab). If pressing
    /// right on the last tab jumped to the head each time, the whole strip would spin in the middle
    /// of reordering.
    #[test]
    fn moving_the_active_tab_stops_at_the_edges() {
        let (mut head, _) = state_with_tabs(0);
        let before = tab_paths(&head);
        assert!(
            !move_active_tab(&mut head, false),
            "left at the first does not move"
        );
        assert_eq!(tab_paths(&head), before);

        let (mut tail, _) = state_with_tabs(3);
        let before = tab_paths(&tail);
        assert!(
            !move_active_tab(&mut tail, true),
            "right at the last does not move"
        );
        assert_eq!(tab_paths(&tail), before);
    }

    /// A duplicate **does not look at the setting "New tabs open at"** (the only difference
    /// from `new-tab`). It pins that even with the Home setting, the same place as the active tab
    /// is added — if this merged into the same route as `open_new_tab`, a user with the Home
    /// setting could not duplicate at all.
    #[test]
    fn duplicating_a_tab_ignores_the_new_tab_location_setting() {
        let (mut state, _) = state_with_tabs(1);
        state.services.config_repository = Some(std::sync::Arc::new(FixedConfigStore(
            config_with(Some(NEW_TAB_LOCATION_HOME)),
        )));
        let before = active_path(&state);
        let count = state.ui.pane_manager.panes[0].tabs.len();

        unsafe { duplicate_active_tab(&mut state, null_hwnd()) };

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            count + 1,
            "one tab is added"
        );
        let paths = tab_paths(&state);
        assert_eq!(
            paths[paths.len() - 1],
            before,
            "it is added at the end, at the same place"
        );
        assert!(
            !HomeController::is_home(&paths[paths.len() - 1]),
            "it is not dragged along by the Home setting"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            count,
            "it switches to the duplicated tab"
        );
    }

    // ===== Display state and navigation history carried over by a duplicate (#1993) =====

    /// Plugs a `MockListView` into the tab `tab_idx` and sets up the cursor, marks and scroll
    /// position. `set_model` resets the selection, marks and scroll all to the first / empty / 0,
    /// so it is assembled in the order that overwrites the target state **after** the model is fed.
    fn seed_view_on_tab(
        state: &mut WindowState,
        tab_idx: usize,
        names: &[&str],
        focused: i32,
        checked: &[i32],
        scroll_top: usize,
    ) {
        use crate::application::item_model::FileItemModel;
        use crate::presentation::components::specs::ListViewOperation;
        use crate::presentation::windows::window_state::pane_test_support::mk_item;
        use crate::tests::mocks::ui_mock::MockListView;

        let lv = MockListView::new();
        let items: Vec<_> = names.iter().map(|n| mk_item(n)).collect();
        lv.set_model(Box::new(FileItemModel::new(items)));
        *lv.selected_index.lock().unwrap() = Some(focused);
        *lv.checked_indices.lock().unwrap() = checked.to_vec();
        lv.set_viewport(scroll_top, scroll_top + 5);
        state.ui.pane_manager.panes[0].tabs[tab_idx].list_view = Some(Box::new(lv));
    }

    /// When the source is in the middle of the navigation history, the duplicate also sits at the
    /// **same position**, and the "forward" side remains (#1993).
    ///
    /// Placing it with `push` could regress so that only the back side remains and the forward side
    /// disappears, so it is detected by looking not only at `can_go_back()` but also at
    /// `can_go_forward()`.
    #[test]
    fn duplicating_a_tab_carries_the_navigation_history() {
        let (mut state, _) = state_with_tabs(1);
        let current = active_path(&state);
        assert!(
            state.ui.pane_manager.panes[0].tabs[1]
                .navigator
                .adopt_history(vec![vpath("D:\\a"), current.clone(), vpath("D:\\c")], 1,),
            "history[1] should satisfy the convention of matching the current location"
        );

        unsafe { duplicate_active_tab(&mut state, null_hwnd()) };

        let duplicated = &state.ui.pane_manager.panes[0].tabs[4];
        let (history, index) = duplicated.navigator.get_history();
        assert_eq!(
            history.to_vec(),
            vec![vpath("D:\\a"), vpath("D:\\one"), vpath("D:\\c")],
            "the history stack is carried over as it is"
        );
        assert_eq!(index, 1, "the position is carried over too");
        assert!(
            duplicated.navigator.can_go_forward(),
            "the forward side should remain (placing it with push would lose it)"
        );
    }

    /// The duplicate also carries over the cursor row, marks and scroll position (#1993).
    ///
    /// It pins the very value that `capture_tab_selection` takes — if this breaks, it cannot be
    /// detected even when the display state of the duplicate is replaced by the empty view of the
    /// new tab.
    #[test]
    fn duplicating_a_tab_carries_the_cursor_marks_and_scroll() {
        use crate::presentation::windows::window_state::pane_test_support::mk_item;

        let (mut state, _) = state_with_tabs(1);
        seed_view_on_tab(&mut state, 1, &["a.txt", "b.txt", "c.txt"], 1, &[0, 2], 3);

        let restore = NavigationController::capture_tab_selection(&state, 0, 1);

        assert_eq!(restore.path, Some(mk_item("b.txt").path));
        assert_eq!(restore.name, Some("b.txt".to_string()));
        assert_eq!(restore.index, Some(1));
        assert_eq!(
            restore.checked_paths,
            [mk_item("a.txt").path, mk_item("c.txt").path]
                .into_iter()
                .collect::<std::collections::HashSet<_>>(),
        );
        assert_eq!(restore.scroll_offset, Some(3));
    }

    /// A duplicate is relative to **the pressed tab** (#1993). The right-click menu (#1734) can
    /// target a tab that is not necessarily the active one, so hard-coding the active tab here
    /// would carry the place, history and selection of another visible tab to the duplicate.
    #[test]
    fn duplicating_an_inactive_tab_reads_that_tab_not_the_active_one() {
        let (mut state, _) = state_with_tabs(2);
        seed_view_on_tab(&mut state, 1, &["a.txt", "b.txt"], 1, &[], 0);
        seed_view_on_tab(&mut state, 2, &["y.txt", "z.txt"], 1, &[], 0);
        assert!(
            state.ui.pane_manager.panes[0].tabs[1]
                .navigator
                .adopt_history(vec![vpath("D:\\a"), vpath("D:\\one"), vpath("D:\\c")], 1,)
        );

        unsafe { duplicate_tab(&mut state, null_hwnd(), 0, 1) };

        let duplicated = &state.ui.pane_manager.panes[0].tabs[4];
        assert_eq!(
            duplicated.navigator.get_current_path(),
            &vpath("D:\\one"),
            "it should be the place of the pressed tab (tabs[1]) (the active one is D:\\two)"
        );
        let (history, index) = duplicated.navigator.get_history();
        assert_eq!(
            (history.to_vec(), index),
            (vec![vpath("D:\\a"), vpath("D:\\one"), vpath("D:\\c")], 1),
            "it should be the history of the pressed tab"
        );

        // Control: the selections of the two tabs are different. If these become the same value,
        // the taking side has gone back to hard-coding the active tab.
        assert_eq!(
            NavigationController::capture_tab_selection(&state, 0, 1).name,
            Some("b.txt".to_string())
        );
        assert_eq!(
            NavigationController::capture_tab_selection(&state, 0, 2).name,
            Some("z.txt".to_string())
        );
    }

    /// The restore hint tied to the first listing of the duplicate is bound to **the job that was
    /// submitted**, with the cursor of **the source** (#1993).
    ///
    /// The placeholder (`ViewPlaceholder::Loading`) is not verified —
    /// `ItemListView::new(null_hwnd())` of the new tab can fail in a test and leave `list_view` as
    /// `None`.
    #[test]
    fn the_duplicate_binds_the_selection_hint_to_the_submitted_listing_job() {
        let (mut state, _) = state_with_tabs(1);
        seed_view_on_tab(&mut state, 1, &["a.txt", "b.txt", "c.txt"], 1, &[], 0);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        unsafe { duplicate_active_tab(&mut state, null_hwnd()) };

        let duplicated = &state.ui.pane_manager.panes[0].tabs[4];
        let job = duplicated
            .in_flight_listing
            .expect("the first listing should be submitted");
        let pending = duplicated
            .pending_selection
            .as_ref()
            .expect("the restore hint should be bound");
        assert_eq!(pending.job, job, "it should be bound to the same job");
        assert_eq!(
            pending.restore.name,
            Some("b.txt".to_string()),
            "it should be the cursor of the source (not from the empty view of the new tab)"
        );
    }

    /// If the source has a cursor, it takes priority over the remembered cursor position of that
    /// folder (#1405). The memory is a substitute for "when no selection can be taken from the
    /// source" (`navigate_seeded`), and must not be allowed to interrupt when the display state of
    /// the source can be carried over.
    #[test]
    fn the_duplicate_prefers_the_source_tabs_selection_over_remembered_cursor() {
        let (mut state, _) = state_with_tabs(1);
        seed_view_on_tab(&mut state, 1, &["a.txt", "b.txt", "c.txt"], 1, &[], 0);
        let key = vpath("D:\\one").to_canonical_url();
        state.services.history_manager.record_cursor(
            key,
            crate::domain::config::SavedCursorPosition {
                name: "remembered.txt".to_string(),
                index: None,
                scroll_offset: None,
            },
        );
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        unsafe { duplicate_tab(&mut state, null_hwnd(), 0, 1) };

        let duplicated = &state.ui.pane_manager.panes[0].tabs[4];
        let pending = duplicated
            .pending_selection
            .as_ref()
            .expect("the restore hint should be bound");
        assert_eq!(
            pending.restore.name,
            Some("b.txt".to_string()),
            "the cursor of the source should take priority over the memory"
        );
    }

    // -----------------------------------------------------------------------
    // Insertion position of a new tab (#1994)
    // -----------------------------------------------------------------------

    use crate::domain::config::NEW_TAB_POSITION_ADJACENT;

    /// Inserts the insertion position policy into `state`. The opening routes **read the setting
    /// every time they open**, so just inserting it into `state` makes it take effect.
    fn set_new_tab_position(state: &mut WindowState, value: &str) {
        let config = AppConfig {
            window: WindowConfig {
                new_tab_position: Some(value.to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        state.services.config_repository = Some(std::sync::Arc::new(FixedConfigStore(config)));
    }

    /// With the default (end), a background tab is added at the end. **The difference from an
    /// implementation that always inserts next to the active tab without reading the setting**
    /// shows up here.
    #[test]
    fn a_background_tab_appends_at_the_end_by_default() {
        let (mut state, selected) = state_with_tabs(1);

        unsafe { open_path_in_background_tab(&mut state, null_hwnd(), 0, vpath(r"E:\new")) };

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"D:\one"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
                vpath(r"E:\new"),
            ]
        );
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 1);
        assert_eq!(
            *selected.lock().unwrap(),
            1,
            "the tab bar's selection does not move either"
        );
    }

    /// With `"adjacent"`, a background tab goes to the right of the active tab. **The tab at hand
    /// is not moved** (the rule of #1418), so both the displayed tab and the tab bar's selection
    /// stay as they are.
    #[test]
    fn a_background_tab_lands_next_to_the_active_tab_when_configured() {
        let (mut state, selected) = state_with_tabs(1);
        set_new_tab_position(&mut state, NEW_TAB_POSITION_ADJACENT);

        unsafe { open_path_in_background_tab(&mut state, null_hwnd(), 0, vpath(r"E:\new")) };

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"D:\one"),
                vpath(r"E:\new"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
            ]
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            1,
            "a background tab does not move the displayed tab"
        );
        assert_eq!(*selected.lock().unwrap(), 1);
    }

    /// **Even when opened in a row, they line up to the right in the order they were opened** (the
    /// real target of #1994). An implementation that inserts next to the active tab every time
    /// would give the reverse order `[C, B, A]`.
    #[test]
    fn background_tabs_opened_in_a_row_keep_their_order() {
        let (mut state, _) = state_with_tabs(0);
        set_new_tab_position(&mut state, NEW_TAB_POSITION_ADJACENT);

        for name in [r"E:\a", r"E:\b", r"E:\c"] {
            unsafe { open_path_in_background_tab(&mut state, null_hwnd(), 0, vpath(name)) };
        }

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"E:\a"),
                vpath(r"E:\b"),
                vpath(r"E:\c"),
                vpath(r"D:\one"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
            ],
            "they line up to the right in the order they were opened"
        );
    }

    /// Duplicating a tab (#1993) also follows the insertion position setting — **uniform regardless
    /// of the entry point** is the convention of #1994. **The reference is the pressed tab**, not
    /// the displayed tab (the right-click menu, #1734, can press an inactive tab). The scaffold
    /// must have the form "pressed tab ≠ active tab, and neither is at the end" — if the end is
    /// pressed, the neighbor and the end are the same position, and it is green whether fixed or
    /// broken.
    #[test]
    fn a_duplicated_tab_lands_next_to_its_source_when_configured() {
        let (mut state, _) = state_with_tabs(3);
        set_new_tab_position(&mut state, NEW_TAB_POSITION_ADJACENT);

        // The pressed one is the second (index 1, inactive). The displayed one is the fourth.
        unsafe { duplicate_tab(&mut state, null_hwnd(), 0, 1) };

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"D:\one"),
                vpath(r"D:\one"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
            ],
            "the duplicate goes to the right of the pressed tab (not next to the active tab = not the end)"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            2,
            "the duplicate becomes active"
        );
    }

    /// The foreground opening routes (`Ctrl+Insert` / the + of the tab bar) also follow the setting
    /// and **move to the opened tab**.
    #[test]
    fn a_new_tab_lands_next_to_the_active_tab_when_configured() {
        let (mut state, selected) = state_with_tabs(1);
        set_new_tab_position(&mut state, NEW_TAB_POSITION_ADJACENT);

        unsafe { open_new_tab_in_pane(&mut state, null_hwnd(), 0) };

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"D:\one"),
                vpath(r"D:\one"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
            ],
            "one more of the current path, to the right of the active tab"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            2,
            "it moves to the opened tab"
        );
        // It is correct that the tab bar's selection **does not point at the new tab**. On the
        // foreground opening route `Pane::set_active_tab_index` does not touch the tab bar, and
        // `update_active_tab_text` (at the completion of the first listing) sets it. What is looked
        // at here is that it **does not slip to another tab** because of the insertion; if it still
        // points at the original tab (`D:\one`), the shifting rule of `insert_tab` is working.
        assert_eq!(
            *selected.lock().unwrap(),
            1,
            "the insertion did not happen in front, so the tab bar still points at the original tab"
        );
    }

    /// After a foreground open, **that tab becomes the reference** (because it moves to the opened
    /// tab). The chain stays tied to the previous reference (the first tab), so here it is not
    /// carried over and starts again.
    #[test]
    fn opening_from_the_new_tab_restarts_the_chain() {
        let (mut state, _) = state_with_tabs(0);
        set_new_tab_position(&mut state, NEW_TAB_POSITION_ADJACENT);

        // One in the foreground from the first tab. The opened tab (index 1) becomes active.
        unsafe { open_new_tab_in_pane(&mut state, null_hwnd(), 0) };
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 1);

        // The tab at hand stays = the reference moved to the new tab, so it goes next to it.
        unsafe { open_path_in_background_tab(&mut state, null_hwnd(), 0, vpath(r"E:\bg")) };

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"C:\"),
                vpath(r"E:\bg"),
                vpath(r"D:\one"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
            ],
        );
    }

    /// **Even when background, foreground and duplicate are mixed, the ones opened from the same
    /// tab line up to the right in the order they were opened** (self-review high). If there is a
    /// route that "reads the chain but does not update it", the `E:\bg2` opened last cuts in to the
    /// left of the duplicate opened earlier.
    #[test]
    fn mixing_background_and_foreground_opens_keeps_the_order() {
        let (mut state, _) = state_with_tabs(0);
        set_new_tab_position(&mut state, NEW_TAB_POSITION_ADJACENT);

        // One in the background from the first tab.
        unsafe { open_path_in_background_tab(&mut state, null_hwnd(), 0, vpath(r"E:\bg1")) };
        // Duplicate the same first tab from the right-click menu (foreground). It moves to the
        // opened tab, so put the tab at hand back.
        unsafe { duplicate_tab(&mut state, null_hwnd(), 0, 0) };
        state.ui.pane_manager.panes[0].switch_tab(0);
        // Another one in the background from the same first tab.
        unsafe { open_path_in_background_tab(&mut state, null_hwnd(), 0, vpath(r"E:\bg2")) };

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"E:\bg1"),
                vpath(r"C:\"),
                vpath(r"E:\bg2"),
                vpath(r"D:\one"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
            ],
            "even with a duplicate in between, bg2, opened later, comes to the right of the duplicate"
        );
    }

    // ===== Restoring closed tabs (#1343) =====

    /// The command that closes a tab (`Ctrl+F4`) records it in the closed-tab history.
    #[test]
    fn closing_a_tab_by_command_records_it_for_reopening() {
        let (mut state, _) = state_with_tabs(1);

        unsafe { close_active_tab(&mut state, null_hwnd()) };

        assert_eq!(state.ui.pane_manager.closed_tabs().len(), 1);
        let closed = state
            .ui
            .pane_manager
            .pop_closed_tab()
            .expect("it should be recorded");
        assert_eq!(closed.path, vpath(r"D:\one"));
        assert_eq!(closed.tab_index, 1);
        assert_eq!(closed.pane_id, state.ui.pane_manager.panes[0].id);
    }

    /// A restore returns to the original position, and the restored tab becomes active.
    #[test]
    fn reopening_puts_the_tab_back_where_it_was_and_activates_it() {
        let (mut state, _) = state_with_tabs(1);

        unsafe { close_active_tab(&mut state, null_hwnd()) };
        assert_eq!(
            tab_paths(&state),
            vec![vpath(r"C:\"), vpath(r"D:\two"), vpath(r"D:\three")],
            "premise: the arrangement with one gone"
        );

        unsafe { reopen_closed_tab_in_active_pane(&mut state, null_hwnd()) };

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"D:\one"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
            ],
            "it returns to the original position (index 1)"
        );
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 1);
        assert!(state.ui.pane_manager.closed_tabs().is_empty());
    }

    /// A restore bypasses the setting "insertion position of a new tab" (#1994) — it returns to the
    /// position it was at (index 0) and does not go to the position the "adjacent" setting points
    /// at (next to the active tab).
    #[test]
    fn reopening_ignores_the_new_tab_position_setting() {
        let (mut state, _) = state_with_tabs(3);
        set_new_tab_position(&mut state, NEW_TAB_POSITION_ADJACENT);
        unsafe { close_tabs(&mut state, null_hwnd(), 0, &[0]) };

        unsafe { reopen_closed_tab_in_active_pane(&mut state, null_hwnd()) };

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"D:\one"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
            ],
            "it returns to the original position (index 0), not the neighbor (index 3)"
        );
    }

    /// A restore also carries over the navigation history and the display state (cursor, marks,
    /// scroll), and the selection restore hint is bound to the job that was submitted (the same
    /// convention as #1993).
    #[test]
    fn reopening_carries_the_history_and_binds_the_selection_hint() {
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, mk_item,
        };

        let (mut state, _) = state_with_tabs(1);
        assert!(
            state.ui.pane_manager.panes[0].tabs[1]
                .navigator
                .adopt_history(vec![vpath("D:\\a"), vpath("D:\\one"), vpath("D:\\c")], 1),
            "history[1] should satisfy the convention of matching the current location"
        );
        seed_view_on_tab(&mut state, 1, &["a.txt", "b.txt", "c.txt"], 1, &[0, 2], 3);
        let _rx = attach_listing_job_manager(&mut state);

        unsafe { close_active_tab(&mut state, null_hwnd()) };
        unsafe { reopen_closed_tab_in_active_pane(&mut state, null_hwnd()) };

        let restored = &state.ui.pane_manager.panes[0].tabs[1];
        let (history, index) = restored.navigator.get_history();
        assert_eq!(
            history.to_vec(),
            vec![vpath("D:\\a"), vpath("D:\\one"), vpath("D:\\c")],
            "the history stack is carried over"
        );
        assert_eq!(index, 1, "the position is carried over too");
        assert!(
            restored.navigator.can_go_forward(),
            "the forward side should remain"
        );

        let job = restored
            .in_flight_listing
            .expect("the first listing should be submitted");
        let pending = restored
            .pending_selection
            .as_ref()
            .expect("the restore hint should be bound");
        assert_eq!(pending.job, job, "it should be bound to the same job");
        assert_eq!(pending.restore.path, Some(mk_item("b.txt").path));
        assert_eq!(
            pending.restore.checked_paths,
            [mk_item("a.txt").path, mk_item("c.txt").path]
                .into_iter()
                .collect::<std::collections::HashSet<_>>(),
        );
        assert_eq!(pending.restore.scroll_offset, Some(3));
    }

    /// Tabs removed by a bulk close (Close Other Tabs) return to their original order when restored
    /// repeatedly.
    ///
    /// **Because they are removed in descending order and pushed, a pop (LIFO) returns them in
    /// ascending order** — this order is the contract.
    #[test]
    fn bulk_closed_tabs_reopen_in_their_original_order() {
        let (mut state, _) = state_with_tabs(1);

        unsafe { close_tabs_around_active(&mut state, null_hwnd(), CloseRange::Others) };
        assert_eq!(state.ui.pane_manager.closed_tabs().len(), 3);

        for _ in 0..3 {
            unsafe { reopen_closed_tab_in_active_pane(&mut state, null_hwnd()) };
        }

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"D:\one"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
            ],
        );
    }

    /// Restoring into a pane different from the one it was closed in puts it at the end, not at the
    /// original position.
    #[test]
    fn reopening_into_another_pane_appends_at_the_end() {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let (mut state, _) = state_with_tabs(1);
        push_second_pane(&mut state);
        state.ui.pane_manager.panes[1].add_tab(vpath("E:\\x"));

        unsafe { close_tabs(&mut state, null_hwnd(), 0, &[1]) };
        unsafe { reopen_closed_tab(&mut state, null_hwnd(), 1) };

        let pane1_paths: Vec<_> = state.ui.pane_manager.panes[1]
            .tabs
            .iter()
            .map(|t| t.navigator.get_current_path().clone())
            .collect();
        assert_eq!(
            pane1_paths.last(),
            Some(&vpath(r"D:\one")),
            "it goes to the end (not the original position, index 1)"
        );
        assert_eq!(
            state.ui.pane_manager.panes[1].active_tab_index(),
            pane1_paths.len() - 1,
            "the restored tab becomes active"
        );
    }

    /// Nothing is done if the history is empty.
    #[test]
    fn reopening_with_an_empty_history_does_nothing() {
        let (mut state, _) = state_with_tabs(1);

        unsafe { reopen_closed_tab_in_active_pane(&mut state, null_hwnd()) };

        assert_eq!(
            tab_paths(&state),
            vec![
                vpath(r"C:\"),
                vpath(r"D:\one"),
                vpath(r"D:\two"),
                vpath(r"D:\three"),
            ],
        );
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 1);
    }

    /// If the pane to restore into no longer exists, **it touches no record**. Via the right-click
    /// menu it is a post, so the pane may have been folded away before delivery — with a form that
    /// pops first, a record with nowhere to be restored to would vanish silently (self-review
    /// medium).
    #[test]
    fn reopening_into_a_missing_pane_keeps_the_record() {
        let (mut state, _) = state_with_tabs(1);
        unsafe { close_active_tab(&mut state, null_hwnd()) };
        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            1,
            "premise: one record"
        );

        unsafe { reopen_closed_tab(&mut state, null_hwnd(), 7) };

        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            1,
            "it does not restore into a pane that does not exist, and does not delete the record"
        );
        assert_eq!(tab_paths(&state).len(), 3, "no tab is added either");
    }

    /// When the last tab of the left pane is closed and the whole pane is folded away, the right
    /// pane is promoted to number 0. The old implementation that looked at "the same pane" by
    /// number alone could not tell this apart, and would insert the record of a tab closed in the
    /// left pane before the promotion at its original position as "the same pane" (PR #2213
    /// review P2).
    #[test]
    fn reopening_after_the_left_pane_collapsed_treats_the_promoted_pane_as_another_pane() {
        use crate::presentation::windows::window_state::PaneLifecycleController;
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;
        use windows::Win32::Foundation::LPARAM;

        let (mut state, _) = state_with_tabs(1);
        push_second_pane(&mut state);
        state.ui.pane_manager.panes[1].add_tab(vpath(r"E:\x"));
        state.ui.pane_manager.panes[1].add_tab(vpath(r"E:\y"));

        // Close D:\one of the left pane (0) at index 1 → it is recorded.
        unsafe { close_tabs(&mut state, null_hwnd(), 0, &[1]) };
        assert_eq!(state.ui.pane_manager.closed_tabs().len(), 1);

        // Close all the remaining 3 tabs of the left pane through the tab bar click route, and fold
        // away the whole pane. At the 3rd time the last tab disappears and the former pane 1 is
        // promoted to number 0.
        for _ in 0..3 {
            PaneLifecycleController::close_tab(&mut state, null_hwnd(), 0, LPARAM(0));
        }
        assert_eq!(
            state.ui.pane_manager.panes.len(),
            1,
            "premise: the former pane 0 is folded away and the former pane 1 is promoted to number 0"
        );
        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            4,
            "premise: the record of D:\\one + the 3 from the folding process are pushed"
        );

        // Discard the 3 pushed in the folding process, and bring the first record of D:\one back to
        // the head.
        for _ in 0..3 {
            state.ui.pane_manager.pop_closed_tab();
        }
        assert_eq!(state.ui.pane_manager.closed_tabs().len(), 1);

        let paths_before_reopen: Vec<_> = state.ui.pane_manager.panes[0]
            .tabs
            .iter()
            .map(|t| t.navigator.get_current_path().clone())
            .collect();
        assert_eq!(
            paths_before_reopen,
            vec![vpath(r"C:\"), vpath(r"E:\x"), vpath(r"E:\y")],
            "premise: the arrangement of the promoted former pane 1"
        );

        unsafe { reopen_closed_tab(&mut state, null_hwnd(), 0) };

        let paths_after_reopen: Vec<_> = state.ui.pane_manager.panes[0]
            .tabs
            .iter()
            .map(|t| t.navigator.get_current_path().clone())
            .collect();
        assert_eq!(
            paths_after_reopen,
            vec![
                vpath(r"C:\"),
                vpath(r"E:\x"),
                vpath(r"E:\y"),
                vpath(r"D:\one"),
            ],
            "it is a promoted, different pane, so it goes to the end (the old implementation that looks only at the pane number inserts at index 1)"
        );
    }

    /// If the right pane is closed and then 1 pane → 2 panes is rebuilt, the new pane 1 is a
    /// different pane (because `Pane::new` issues a new `PaneId` each time it is created). The old
    /// implementation that looked at "the same pane" by number alone would insert at the original
    /// index (PR #2213 review P2).
    #[test]
    fn reopening_into_a_recreated_second_pane_appends_at_the_end() {
        use crate::presentation::windows::window_state::PaneLifecycleController;
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let (mut state, _) = state_with_tabs(1);
        push_second_pane(&mut state);
        state.ui.pane_manager.panes[1].add_tab(vpath(r"E:\x"));

        // Close the first tab (C:\) of the right pane (1) at index 0 → it is recorded.
        unsafe { close_tabs(&mut state, null_hwnd(), 1, &[0]) };
        assert_eq!(state.ui.pane_manager.closed_tabs().len(), 1);

        let old_pane1_id = state.ui.pane_manager.panes[1].id;

        // Rebuild with 1 pane → 2 panes. The new pane 1 is a different pane.
        PaneLifecycleController::set_dual_mode(&mut state, false, null_hwnd());
        assert_eq!(
            state.ui.pane_manager.panes.len(),
            1,
            "premise: folded down to 1 pane"
        );
        PaneLifecycleController::set_dual_mode(&mut state, true, null_hwnd());
        assert_eq!(
            state.ui.pane_manager.panes.len(),
            2,
            "premise: back to 2 panes"
        );
        assert_ne!(
            state.ui.pane_manager.panes[1].id, old_pane1_id,
            "premise: the rebuilt pane 1 is a different pane"
        );

        state.ui.pane_manager.panes[1].add_tab(vpath(r"E:\z"));
        let pane_len_before_reopen = state.ui.pane_manager.panes[1].tabs.len();
        assert_eq!(
            pane_len_before_reopen, 2,
            "premise: the rebuilt pane 1 has 2 tabs"
        );

        unsafe { reopen_closed_tab(&mut state, null_hwnd(), 1) };

        let pane1_paths: Vec<_> = state.ui.pane_manager.panes[1]
            .tabs
            .iter()
            .map(|t| t.navigator.get_current_path().clone())
            .collect();
        assert_eq!(pane1_paths.len(), pane_len_before_reopen + 1);
        assert_eq!(
            pane1_paths.last(),
            Some(&vpath(r"C:\")),
            "it goes to the end (not the original position, index 0. The old implementation that inserts into a different pane by number inserts at the head)"
        );
    }

    // ===== Jump from the tab list popup (#1392) =====

    /// Jumping to a background tab of the opposite pane switches both the active pane and that tab.
    #[test]
    fn jumping_to_the_other_pane_switches_the_active_pane() {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, push_second_pane,
        };

        let mut state = create_test_state();
        push_second_pane(&mut state);
        state.ui.pane_manager.set_active_pane_index(0);
        unsafe {
            open_path_in_background_tab(&mut state, null_hwnd(), 1, vpath(r"D:\work"));
        }

        unsafe { jump_to_tab(&mut state, null_hwnd(), 1, 1) };

        assert_eq!(
            state.ui.pane_manager.active_pane_index(),
            1,
            "the specified pane should become active"
        );
        assert_eq!(
            state.ui.pane_manager.panes[1].active_tab_index(),
            1,
            "the specified tab should become the active tab of that pane"
        );
    }

    /// Even when jumping to the **displayed tab** of the opposite pane (the target for which
    /// `activate_tab` returns early), the pane switch itself is not passed through.
    #[test]
    fn jumping_to_the_visible_tab_of_the_other_pane_still_switches_panes() {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, push_second_pane,
        };

        let mut state = create_test_state();
        push_second_pane(&mut state);
        state.ui.pane_manager.set_active_pane_index(0);

        unsafe { jump_to_tab(&mut state, null_hwnd(), 1, 0) };

        assert_eq!(
            state.ui.pane_manager.active_pane_index(),
            1,
            "even if the target tab is already the active tab of that pane, the pane switch should happen"
        );
    }

    /// An out-of-range `pane_index` / `tab_index` does nothing in either case.
    #[test]
    fn jumping_out_of_range_does_nothing() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        let active_pane_before = state.ui.pane_manager.active_pane_index();
        let active_tab_before = state.ui.pane_manager.panes[0].active_tab_index();

        unsafe { jump_to_tab(&mut state, null_hwnd(), 5, 0) };
        unsafe { jump_to_tab(&mut state, null_hwnd(), 0, 5) };

        assert_eq!(
            state.ui.pane_manager.active_pane_index(),
            active_pane_before
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            active_tab_before
        );
    }

    // ===== Moving / duplicating tabs between panes (#1417) =====

    /// Adds one more pane to the one-pane state of `state_with_tabs`. The other pane has only the
    /// one `C:\` tab, as the default of `push_second_pane` (aligned with the premise of the tests
    /// "the source pane has only one tab").
    fn state_with_tabs_and_second_pane(
        active: usize,
    ) -> (WindowState, std::sync::Arc<std::sync::Mutex<usize>>) {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let (mut state, selected) = state_with_tabs(active);
        push_second_pane(&mut state);
        (state, selected)
    }

    /// Even when a tab is moved while the closed-tab history (#1343) is filled to its limit, not a
    /// single existing record is pushed out. A move did not "close" the tab but only changed where
    /// it lives, so with an implementation that pushes to the history and then removes (push →
    /// pop), while the history has reached its limit the oldest real record would be dropped by
    /// `remove(0)` at the moment of the push — an implementation that does not record from the
    /// start with `close_tabs_unrecorded` does not have that.
    #[test]
    fn moving_a_tab_keeps_existing_closed_tab_records_even_when_full() {
        use crate::presentation::windows::window_state::closed_tabs::CLOSED_TAB_HISTORY_LIMIT;

        let (mut state, _) = state_with_tabs_and_second_pane(1);

        // Fill the history of pane 0 to the limit: repeat adding a tab and closing it right away.
        for i in 0..CLOSED_TAB_HISTORY_LIMIT {
            let index = state.ui.pane_manager.panes[0].add_tab(vpath(&format!("D:\\filler{i}")));
            assert!(state.ui.pane_manager.remove_tab(0, index));
        }
        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            CLOSED_TAB_HISTORY_LIMIT,
            "premise: the history is filled to its limit"
        );
        let before: Vec<_> = state
            .ui
            .pane_manager
            .closed_tabs()
            .iter_recent_first()
            .map(|(_, closed)| closed.path.clone())
            .collect();

        unsafe { transfer_tab(&mut state, null_hwnd(), 0, 1, TransferMode::Move, None) };

        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            CLOSED_TAB_HISTORY_LIMIT,
            "a move is not treated as \"closed\", so the count does not change"
        );
        let after: Vec<_> = state
            .ui
            .pane_manager
            .closed_tabs()
            .iter_recent_first()
            .map(|(_, closed)| closed.path.clone())
            .collect();
        assert_eq!(
            before, after,
            "no existing record, including the oldest and the newest, should have been replaced"
        );
    }

    /// A move carries the same history, cursor, marks and scroll position as the source to the new
    /// tab of the other pane (the same way of carrying as the duplicate of #1993).
    #[test]
    fn moving_a_tab_carries_history_and_cursor_to_the_other_pane() {
        use crate::presentation::windows::window_state::pane_test_support::mk_item;

        let (mut state, _) = state_with_tabs_and_second_pane(1);
        seed_view_on_tab(&mut state, 1, &["a.txt", "b.txt", "c.txt"], 1, &[0, 2], 3);
        assert!(
            state.ui.pane_manager.panes[0].tabs[1]
                .navigator
                .adopt_history(vec![vpath("D:\\a"), vpath("D:\\one"), vpath("D:\\c")], 1,)
        );
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        unsafe { transfer_tab(&mut state, null_hwnd(), 0, 1, TransferMode::Move, None) };

        assert_eq!(
            state.ui.pane_manager.active_pane_index(),
            1,
            "the other pane becomes active"
        );
        let new_tab = state.ui.pane_manager.panes[1].active_tab();
        assert_eq!(
            new_tab.navigator.get_current_path(),
            &vpath("D:\\one"),
            "it should be the place of the move source"
        );
        let (history, index) = new_tab.navigator.get_history();
        assert_eq!(
            (history.to_vec(), index),
            (vec![vpath("D:\\a"), vpath("D:\\one"), vpath("D:\\c")], 1),
            "the history should be carried over"
        );
        let job = new_tab
            .in_flight_listing
            .expect("the first listing should be submitted");
        let pending = new_tab
            .pending_selection
            .as_ref()
            .expect("the selection hint should be bound");
        assert_eq!(pending.job, job);
        assert_eq!(
            pending.restore.name,
            Some("b.txt".to_string()),
            "the cursor row should be carried over"
        );
        assert_eq!(
            pending.restore.checked_paths,
            [mk_item("a.txt").path, mk_item("c.txt").path]
                .into_iter()
                .collect::<std::collections::HashSet<_>>(),
            "the marks should be carried over"
        );
        assert_eq!(
            pending.restore.scroll_offset,
            Some(3),
            "the scroll position should be carried over"
        );
    }

    /// A move removes that tab from the source pane (the count decreases by 1).
    #[test]
    fn moving_a_tab_removes_it_from_the_source_pane() {
        let (mut state, _) = state_with_tabs_and_second_pane(1);
        let before = state.ui.pane_manager.panes[0].tabs.len();

        unsafe { transfer_tab(&mut state, null_hwnd(), 0, 1, TransferMode::Move, None) };

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            before - 1,
            "the source pane should lose one tab"
        );
    }

    /// A duplicate leaves the source tab as it is, and only the other pane grows.
    #[test]
    fn copying_a_tab_keeps_the_source() {
        let (mut state, _) = state_with_tabs_and_second_pane(1);
        let before_source = state.ui.pane_manager.panes[0].tabs.len();
        let before_target = state.ui.pane_manager.panes[1].tabs.len();

        unsafe { transfer_tab(&mut state, null_hwnd(), 0, 1, TransferMode::Copy, None) };

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            before_source,
            "the count of the source should not change"
        );
        assert_eq!(
            state.ui.pane_manager.panes[1].tabs.len(),
            before_target + 1,
            "the other pane should gain one tab"
        );
    }

    /// A move did not "close" the tab but only changed where it lives, so it is not left in the
    /// closed-tab history (#1343) (the same treatment as the tab set replacement of #1396).
    #[test]
    fn moving_a_tab_does_not_record_a_closed_tab() {
        let (mut state, _) = state_with_tabs_and_second_pane(1);

        unsafe { transfer_tab(&mut state, null_hwnd(), 0, 1, TransferMode::Move, None) };

        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            0,
            "a move should not be left in the closed-tab history"
        );
    }

    /// A move carries the lock (the whole `TabAttributes`).
    #[test]
    fn moving_a_locked_tab_carries_the_lock() {
        let (mut state, _) = state_with_tabs_and_second_pane(1);
        set_tab_locked(&mut state, 0, 1, true);

        unsafe { transfer_tab(&mut state, null_hwnd(), 0, 1, TransferMode::Move, None) };

        assert!(
            state.ui.pane_manager.panes[1].active_tab().attrs.locked,
            "the tab at the destination should be locked"
        );
    }

    /// A duplicate does not carry the lock (the same convention as the existing `duplicate_tab`).
    #[test]
    fn copying_does_not_carry_the_lock() {
        let (mut state, _) = state_with_tabs_and_second_pane(1);
        set_tab_locked(&mut state, 0, 1, true);

        unsafe { transfer_tab(&mut state, null_hwnd(), 0, 1, TransferMode::Copy, None) };

        assert!(
            !state.ui.pane_manager.panes[1].active_tab().attrs.locked,
            "the tab of the duplicate should not be locked"
        );
        assert!(
            state.ui.pane_manager.panes[0].tabs[1].attrs.locked,
            "the lock of the source should remain as it is"
        );
    }

    /// Moving a tab that is the only one in the source pane is refused, and the counts of both
    /// panes do not change.
    #[test]
    fn moving_the_last_tab_of_a_pane_is_refused() {
        let (mut state, _) = state_with_tabs_and_second_pane(1);
        // The other pane (1) has just one tab by `push_second_pane`. Try to move that one.
        let before_source = state.ui.pane_manager.panes[1].tabs.len();
        let before_target = state.ui.pane_manager.panes[0].tabs.len();
        assert_eq!(before_source, 1, "premise: the other pane has just one tab");

        unsafe { transfer_tab(&mut state, null_hwnd(), 1, 0, TransferMode::Move, None) };

        assert_eq!(
            state.ui.pane_manager.panes[1].tabs.len(),
            before_source,
            "it is refused, so the count should not change"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            before_target,
            "the other side should not grow either"
        );
    }

    /// With a single pane neither move nor duplicate does anything.
    #[test]
    fn transfer_does_nothing_in_single_pane_mode() {
        for mode in [TransferMode::Move, TransferMode::Copy] {
            let (mut state, _) = state_with_tabs(1);
            let before = state.ui.pane_manager.panes[0].tabs.len();

            unsafe { transfer_active_tab(&mut state, null_hwnd(), mode) };

            assert_eq!(
                state.ui.pane_manager.panes[0].tabs.len(),
                before,
                "{mode:?}: nothing should happen with a single pane"
            );
        }
    }

    /// `insert_at: Some(0)` inserts into that slot without going through the setting (a drop target
    /// specification).
    #[test]
    fn a_dropped_tab_lands_at_the_given_slot() {
        let (mut state, _) = state_with_tabs_and_second_pane(1);
        set_new_tab_position(&mut state, NEW_TAB_POSITION_ADJACENT);
        state.ui.pane_manager.panes[1].add_tab(vpath("E:\\x"));

        unsafe { transfer_tab(&mut state, null_hwnd(), 0, 1, TransferMode::Copy, Some(0)) };

        assert_eq!(
            state.ui.pane_manager.panes[1].tabs[0]
                .navigator
                .get_current_path(),
            &vpath("D:\\one"),
            "it should go into the specified slot (0) (ignoring the Adjacent setting)"
        );
    }

    /// Moving the active tab makes the source pane follow the default landing (`Right` of #1992).
    #[test]
    fn moving_the_active_tab_activates_the_next_per_close_tab_focus() {
        let (mut state, _) = state_with_tabs_and_second_pane(1);

        unsafe { transfer_tab(&mut state, null_hwnd(), 0, 1, TransferMode::Move, None) };

        assert_eq!(
            state.ui.pane_manager.panes[0].get_current_path(),
            &vpath("D:\\two"),
            "the default (Right) should pick the neighbor to the right of the removed tab"
        );
        assert_eq!(state.ui.pane_manager.panes[0].active_tab_index(), 1);
    }

    /// [`transfer_availability`] decides by the combination of single pane, source count and kind.
    #[test]
    fn test_transfer_availability() {
        assert!(
            !transfer_availability(1, 5, TransferMode::Move),
            "a single pane cannot move"
        );
        assert!(
            !transfer_availability(1, 5, TransferMode::Copy),
            "a single pane cannot duplicate either"
        );
        assert!(
            !transfer_availability(2, 1, TransferMode::Move),
            "moving when the source pane has only one tab is not allowed"
        );
        assert!(
            transfer_availability(2, 1, TransferMode::Copy),
            "duplicating is allowed even if the source pane has one tab"
        );
        assert!(
            transfer_availability(2, 2, TransferMode::Move),
            "moving is allowed if the source pane has two or more tabs"
        );
    }

    /// [`drop_transfer`] rejects a drop onto the same pane and an out-of-range pane number with
    /// `None`.
    #[test]
    fn drop_transfer_rejects_same_or_out_of_range_pane() {
        use crate::presentation::components::tab_control::TabDropTarget;

        assert_eq!(
            drop_transfer(0, 0, TabDropTarget::Slot(0)),
            None,
            "the same pane"
        );
        assert_eq!(
            drop_transfer(1, 1, TabDropTarget::NewTab),
            None,
            "the same pane"
        );
        assert_eq!(
            drop_transfer(0, 2, TabDropTarget::Slot(0)),
            None,
            "a destination outside the two-pane premise"
        );
        assert_eq!(
            drop_transfer(2, 0, TabDropTarget::Slot(0)),
            None,
            "a source pane outside the two-pane premise"
        );
    }

    /// [`drop_transfer`] maps [`TabDropTarget::Slot`] to a move + that index, and
    /// [`TabDropTarget::NewTab`] to a duplicate + the default position.
    #[test]
    fn drop_transfer_maps_target_to_mode_and_insert_at() {
        use crate::presentation::components::tab_control::TabDropTarget;

        assert_eq!(
            drop_transfer(0, 1, TabDropTarget::Slot(3)),
            Some((TransferMode::Move, Some(3)))
        );
        assert_eq!(
            drop_transfer(1, 0, TabDropTarget::NewTab),
            Some((TransferMode::Copy, None))
        );
    }

    // ===== Making two panes by dropping a tab on the right end (#1497) =====

    /// The last tab is a duplicate, two or more are a move. Making the last tab a move would leave
    /// the source pane empty (`transfer_tab` refuses, and the tab is not carried although it was
    /// dropped).
    #[test]
    fn split_transfer_mode_copies_the_last_tab() {
        assert_eq!(split_transfer_mode(1), TransferMode::Copy);
        assert_eq!(split_transfer_mode(2), TransferMode::Move);
        assert_eq!(split_transfer_mode(5), TransferMode::Move);
    }

    /// A right pane with just the one carried tab is created, and the left pane loses one tab. If
    /// the temporary tab of `set_dual_mode` (the current location of the left) remained, the right
    /// pane would have two tabs.
    #[test]
    fn split_tab_to_new_pane_moves_tab_into_a_fresh_right_pane() {
        let (mut state, _) = state_with_tabs(0);
        let before = state.ui.pane_manager.panes[0].tabs.len();

        unsafe { split_tab_to_new_pane(&mut state, null_hwnd(), 0, 2) };

        assert_eq!(
            state.ui.pane_manager.panes.len(),
            2,
            "it should become two panes"
        );
        let right: Vec<VirtualPath> = state.ui.pane_manager.panes[1]
            .tabs
            .iter()
            .map(|t| t.navigator.get_current_path().clone())
            .collect();
        assert_eq!(
            right,
            vec![vpath("D:\\two")],
            "the right pane has just the one carried tab"
        );
        assert_eq!(
            tab_paths(&state),
            vec![vpath("C:\\"), vpath("D:\\one"), vpath("D:\\three")],
            "only that tab should disappear from the left pane"
        );
        assert_eq!(state.ui.pane_manager.panes[0].tabs.len(), before - 1);
    }

    /// Neither the temporary tab nor the carried tab was "closed", so the closed-tab history
    /// (#1343) does not grow.
    #[test]
    fn split_tab_to_new_pane_keeps_closed_tab_history() {
        let (mut state, _) = state_with_tabs(0);

        unsafe { split_tab_to_new_pane(&mut state, null_hwnd(), 0, 1) };

        assert_eq!(state.ui.pane_manager.panes.len(), 2);
        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            0,
            "nothing should be pushed to the closed-tab history"
        );
    }

    /// A move carries the lock (`TabAttributes`) to the new pane.
    #[test]
    fn split_tab_to_new_pane_carries_lock() {
        let (mut state, _) = state_with_tabs(0);
        set_tab_locked(&mut state, 0, 1, true);

        unsafe { split_tab_to_new_pane(&mut state, null_hwnd(), 0, 1) };

        let right = &state.ui.pane_manager.panes[1];
        assert_eq!(right.tabs.len(), 1);
        assert!(right.tabs[0].attrs.locked, "the lock should be carried");
        assert_eq!(
            right.tabs[0].navigator.get_current_path(),
            &vpath("D:\\one")
        );
    }

    /// With a single pane of one tab it falls to a duplicate: the left tab remains and the same
    /// place opens on the right.
    #[test]
    fn split_tab_to_new_pane_duplicates_the_only_tab() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            1,
            "premise: one tab"
        );

        unsafe { split_tab_to_new_pane(&mut state, null_hwnd(), 0, 0) };

        assert_eq!(state.ui.pane_manager.panes.len(), 2);
        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            1,
            "the left remains"
        );
        assert_eq!(
            state.ui.pane_manager.panes[1].tabs.len(),
            1,
            "the right has one tab"
        );
        assert_eq!(
            state.ui.pane_manager.panes[1].tabs[0]
                .navigator
                .get_current_path(),
            state.ui.pane_manager.panes[0].tabs[0]
                .navigator
                .get_current_path(),
            "the right is at the same place as the left"
        );
    }

    /// The drop target (the single decision for the marker and the execution) is only when it is a
    /// single pane and in the right quarter. If the marker appeared in two-pane mode, it would be
    /// "it appeared but has no effect", where `split_tab_to_new_pane` does nothing on release.
    #[test]
    fn split_drop_preview_client_requires_single_pane_and_right_quarter() {
        use windows::Win32::Foundation::{POINT, RECT};

        let area = RECT {
            left: 0,
            top: 40,
            right: 400,
            bottom: 440,
        };
        let inside = POINT { x: 350, y: 200 };
        let left = POINT { x: 250, y: 200 };

        let rect = split_drop_preview_client(1, area, 0.5, 2, inside)
            .expect("the right end is a drop target");
        assert_eq!(
            (rect.left, rect.top, rect.right, rect.bottom),
            (202, 40, 400, 440)
        );
        assert_eq!(split_drop_preview_client(1, area, 0.5, 2, left), None);
        assert_eq!(
            split_drop_preview_client(2, area, 0.5, 2, inside),
            None,
            "it is not a drop target in two-pane mode"
        );
    }

    /// Nothing is done in two-pane mode (a move between panes is the job of #1417, between tab
    /// bars).
    #[test]
    fn split_tab_to_new_pane_is_noop_in_dual_pane() {
        let (mut state, _) = state_with_tabs_and_second_pane(0);
        let left = tab_paths(&state);
        let right = state.ui.pane_manager.panes[1].tabs.len();

        unsafe { split_tab_to_new_pane(&mut state, null_hwnd(), 0, 1) };

        assert_eq!(tab_paths(&state), left);
        assert_eq!(state.ui.pane_manager.panes[1].tabs.len(), right);
    }
}
