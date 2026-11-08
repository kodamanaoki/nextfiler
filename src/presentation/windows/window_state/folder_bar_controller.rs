//! Syncing the contents of the permanent bookmark bar (#1431), and handling requests from the bar.
//!
//! # Syncing the contents
//!
//! All windows share a single [`RegisteredFolderManager`] for the bookmarks (#798), and there are
//! many routes by which they change (`register-folder`, right-clicking an item, the settings
//! dialog, cloud connection, SharePoint, importing settings). Instead of making each route
//! remember to update the bar, the manager advances a generation every time its contents change
//! ([`RegisteredFolderManager::generation`]), and this side checks the generation and re-lays the
//! bar only when they disagree. The check is cheap, so overlapping calls do no harm. The triggers
//! are `AppMessage::RegisteredFoldersChanged` (the side that made the change broadcasts it to all
//! windows), `SettingsChanged` (the settings dialog applies its bookmarks on OK, #3002) and
//! `WM_ACTIVATE` (a safety net for a route that changes the list without broadcasting).
//!
//! # Checking the destination
//!
//! A request from the bar arrives as a pair of "the bookmark's index" and "the generation in which
//! that index was counted". If the list changes between the post and the processing, the same
//! index can point at a different folder. [`Self::resolve`] returns the path only when the
//! generations match, and when they disagree it discards the request and re-lays the bar (one
//! wasted action does less harm than moving to a different folder). The drop destination
//! (`DropDestination::RegisteredFolder`) is checked by the same function.
//!
//! [`RegisteredFolderManager`]: crate::application::registered_folder_manager::RegisteredFolderManager
//! [`RegisteredFolderManager::generation`]: crate::application::registered_folder_manager::RegisteredFolderManager::generation

use super::WindowState;
use super::popup_host::{self, PopupRequest};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::specs::FolderBarItem;
use crate::presentation::windows::window_state::NavigationController;
use windows::Win32::Foundation::HWND;

pub struct FolderBarController;

impl FolderBarController {
    /// Called by the side that changed the bookmarks. Posts `RegisteredFoldersChanged` to all
    /// windows, and each window re-lays with [`Self::sync`] (the own window also receives it by
    /// the post — the caller is usually in the middle of holding `&mut WindowState`, so it is not
    /// re-laid on the spot but only after returning to the message loop).
    pub fn notify_changed() {
        crate::presentation::windows::window_registry::broadcast(|| {
            crate::presentation::windows::main_window::app_message::AppMessage::RegisteredFoldersChanged
        });
    }

    /// Matches the bar's contents to the current list of bookmarks. If the generation is the same,
    /// it does nothing.
    pub fn sync(state: &mut WindowState) {
        let manager = state.services.registered_folder_manager.clone();
        let Some(bar) = state.ui.ui_components.folder_bar.as_mut() else {
            return;
        };
        if bar.generation() == Some(manager.generation()) {
            return;
        }
        let (generation, folders) = manager.snapshot();
        let items = folders
            .iter()
            .map(|f| FolderBarItem {
                label: f.display_label(),
                path: f.path.clone(),
            })
            .collect();
        bar.set_folders(generation, items);
    }

    /// The path of bookmark `index`. If `generation` disagrees with the current list's generation,
    /// `None` (and it syncs again).
    pub fn resolve(state: &mut WindowState, index: usize, generation: u64) -> Option<VirtualPath> {
        let (current, folders) = state.services.registered_folder_manager.snapshot();
        if current != generation {
            Self::sync(state);
            return None;
        }
        folders
            .get(index)
            .map(|f| VirtualPath::from_string(&f.path))
    }

    /// The display name of bookmark `index` (`display_label()`). If the generation disagrees,
    /// `None` (it does not sync — it is called every time during a drag, so the re-laying is left
    /// to the trigger on the `resolve` side).
    pub fn label(state: &WindowState, index: usize, generation: u64) -> Option<String> {
        let (current, folders) = state.services.registered_folder_manager.snapshot();
        (current == generation)
            .then(|| folders.get(index).map(|f| f.display_label()))
            .flatten()
    }

    /// A button was pressed. If `new_tab`, a new tab; otherwise it navigates in the active pane.
    pub fn on_activated(
        state: &mut WindowState,
        window: HWND,
        index: usize,
        generation: u64,
        new_tab: bool,
    ) {
        let Some(path) = Self::resolve(state, index, generation) else {
            return;
        };
        Self::open(state, window, path, new_tab);
    }

    /// Opens `path`. Navigation goes through the same merge point as the bookmarks dialog
    /// (`file_ops.rs`).
    fn open(state: &mut WindowState, window: HWND, path: VirtualPath, new_tab: bool) {
        let pane_index = state.ui.pane_manager.active_pane_index();
        if new_tab {
            // The merge point of #1418. The `new_tab_find_existing` setting (#1712) also takes
            // effect as it is.
            // SAFETY: `window` is the main window (every caller is a `wnd_proc` delivery or the
            // after-closing section of `popup_host`). The same call as the breadcrumb's
            // right-click.
            unsafe {
                crate::presentation::keyboard::tab_ops::open_path_in_background_tab(
                    state, window, pane_index, path,
                );
            }
        } else {
            NavigationController::navigate_to_path(
                state,
                window,
                pane_index,
                path,
                Some(String::new()),
            );
        }
    }

    /// The context menu of button `index` ([Open in New Tab, Open in Other Pane]). The same order
    /// and the same merge point as the breadcrumb's right-click (#1714).
    ///
    /// # Safety
    ///
    /// `window` is the main window. The caller must not be holding `&mut WindowState` (because it
    /// runs the popup's modal loop; the division of the borrow into sections is in
    /// [`popup_host::with_state`]).
    pub unsafe fn on_context_menu_requested(
        window: HWND,
        index: usize,
        generation: u64,
        x: i32,
        y: i32,
    ) {
        use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
        use crate::presentation::components::popup_menu::MenuPopupStyle;
        use crate::presentation::glyph_icon::glyph;

        /// id 0 means "nothing was chosen", so these start at 1.
        const CMD_OPEN: usize = 1;
        const CMD_NEW_TAB: usize = 2;
        const CMD_OTHER_PANE: usize = 3;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    let target = Self::resolve(state, index, generation)?;
                    let theme = &state.ui.theme_state.theme;
                    let builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_icon_style(MenuIconStyle::from_tokens(
                            theme.colors(),
                            theme.scale(16),
                        ))
                        .with_style(MenuPopupStyle::from_theme(theme))
                        .add_icon_item(CMD_OPEN, &crate::fl!("menu-file-open"), glyph::FOLDER)
                        .add_icon_item(
                            CMD_NEW_TAB,
                            &crate::fl!("menu-open-in-new-tab"),
                            glyph::FOLDER,
                        )
                        .add_icon_item(
                            CMD_OTHER_PANE,
                            &crate::fl!("menu-open-in-other-pane"),
                            glyph::DUAL_PANE,
                        );
                    Some(PopupRequest::new(builder, window, (x, y)).with_data(target))
                },
                |state, cmd, target| {
                    match cmd {
                        CMD_OPEN => Self::open(state, window, target, false),
                        CMD_NEW_TAB => Self::open(state, window, target, true),
                        CMD_OTHER_PANE => {
                            NavigationController::open_path_in_other_pane(state, window, target);
                        }
                        _ => {}
                    }
                    || {}
                },
            );
        }
    }

    /// "»": the list of bookmarks that did not fit. Choosing one navigates in the active pane.
    ///
    /// # Safety
    ///
    /// The same as [`Self::on_context_menu_requested`].
    pub unsafe fn on_overflow_requested(window: HWND, generation: u64, x: i32, y: i32) {
        use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
        use crate::presentation::components::popup_menu::MenuPopupStyle;
        use crate::presentation::glyph_icon::glyph;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    let (current, folders) = state.services.registered_folder_manager.snapshot();
                    if current != generation {
                        Self::sync(state);
                        return None;
                    }
                    let hidden = state
                        .ui
                        .ui_components
                        .folder_bar
                        .as_ref()
                        .map(|b| b.hidden_indices())
                        .unwrap_or_default();
                    if hidden.is_empty() {
                        return None;
                    }
                    let theme = &state.ui.theme_state.theme;
                    let mut builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_icon_style(MenuIconStyle::from_tokens(
                            theme.colors(),
                            theme.scale(16),
                        ))
                        .with_style(MenuPopupStyle::from_theme(theme));
                    for &i in &hidden {
                        if let Some(f) = folders.get(i) {
                            // id 0 means "nothing was chosen", so index + 1.
                            builder =
                                builder.add_icon_item(i + 1, &f.display_label(), glyph::FOLDER);
                        }
                    }
                    Some(PopupRequest::new(builder, window, (x, y)).with_data(generation))
                },
                |state, cmd, generation| {
                    if cmd > 0
                        && let Some(path) = Self::resolve(state, cmd - 1, generation)
                    {
                        Self::open(state, window, path, false);
                    }
                    || {}
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::mocks::ui_mock::MockFolderBar;

    /// Re-laying happens only when the generation changes. The contents are in registration order,
    /// and the label is `display_label()`.
    #[test]
    fn sync_follows_the_generation() {
        let mut state = create_test_state();
        let bar = MockFolderBar::default();
        let seen = bar.folders.clone();
        state.ui.ui_components.folder_bar = Some(Box::new(bar));
        let manager = state.services.registered_folder_manager.clone();
        manager.add(r"C:\Work".to_string());
        manager.add_with_label(r"D:\Data".to_string(), Some("データ".to_string()));

        FolderBarController::sync(&mut state);
        let (g1, items) = seen.lock().unwrap().clone().expect("it is re-laid");
        assert_eq!(g1, manager.generation());
        let labels: Vec<_> = items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["Work", "データ"]);

        manager.remove(r"C:\Work");
        FolderBarController::sync(&mut state);
        let (g2, items) = seen.lock().unwrap().clone().unwrap();
        assert!(g2 > g1);
        assert_eq!(items.len(), 1);
    }

    /// Pressing the button moves the active pane to that folder. If the generation disagrees it
    /// does not move (the same index, shifted up by a deletion, may point at a different folder).
    #[test]
    fn activation_navigates_only_with_the_current_generation() {
        let mut state = create_test_state();
        let manager = state.services.registered_folder_manager.clone();
        manager.add(r"D:\first".to_string());
        manager.add(r"D:\second".to_string());
        let window = HWND(std::ptr::null_mut());
        // Ordinary navigation changes the current location on the completion of the listing
        // (asynchronous). To observe the destination synchronously, lock the tab and use the
        // detour of `navigate_to_path` (#1395; the destination is opened in a new tab).
        state.ui.pane_manager.panes[0].active_tab_mut().attrs.locked = true;

        let stale = manager.generation();
        manager.remove(r"D:\first");
        FolderBarController::on_activated(&mut state, window, 0, stale, false);
        assert_eq!(
            state.ui.pane_manager.panes[0].tabs.len(),
            1,
            "a request of an old generation must not navigate"
        );

        FolderBarController::on_activated(&mut state, window, 0, manager.generation(), false);
        let pane = &state.ui.pane_manager.panes[0];
        assert_eq!(
            pane.tabs.len(),
            2,
            "it navigated (detoured to a new tab because it is locked)"
        );
        assert_eq!(
            pane.active_tab().navigator.get_current_path(),
            &VirtualPath::from_string(r"D:\second"),
            "index 0 of the current generation is D:\\second"
        );
    }

    /// `new_tab` (middle-click, or "Open in New Tab" of the right-click) adds a tab and does not
    /// move the original tab.
    #[test]
    fn activation_with_new_tab_opens_a_tab() {
        let mut state = create_test_state();
        let manager = state.services.registered_folder_manager.clone();
        manager.add(r"D:\first".to_string());
        let before = state.ui.pane_manager.panes[0].get_current_path().clone();

        FolderBarController::on_activated(
            &mut state,
            HWND(std::ptr::null_mut()),
            0,
            manager.generation(),
            true,
        );
        let pane = &state.ui.pane_manager.panes[0];
        assert_eq!(pane.tabs.len(), 2, "a new tab is added");
        assert_eq!(pane.tabs[0].navigator.get_current_path(), &before);
        assert_eq!(
            pane.tabs[1].navigator.get_current_path(),
            &VirtualPath::from_string(r"D:\first")
        );
    }

    /// If the list changes between the post and the processing (a generation mismatch), the index
    /// is not used, because the same index can point at a different folder.
    #[test]
    fn stale_generation_resolves_to_nothing() {
        let mut state = create_test_state();
        let manager = state.services.registered_folder_manager.clone();
        manager.add(r"C:\A".to_string());
        manager.add(r"C:\B".to_string());
        let g = manager.generation();
        assert_eq!(
            FolderBarController::resolve(&mut state, 1, g),
            Some(VirtualPath::from_string(r"C:\B"))
        );
        assert_eq!(FolderBarController::resolve(&mut state, 5, g), None);

        manager.remove(r"C:\A");
        assert_eq!(
            FolderBarController::resolve(&mut state, 0, g),
            None,
            "after the generation changed, index 0 would point at C:\\B"
        );
    }
}
