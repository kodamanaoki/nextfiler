//! Add/remove handlers for the "Pinned" section (#657).
//!
//! The shape is the same as for bookmarks ([`folder_registration`](super::folder_registration)),
//! and the target is `PinnedFolderManager`. Every add/remove is saved to the config immediately,
//! and only the nodes of the Pinned section are added/removed incrementally, so the change shows
//! at once (the whole tree is not rebuilt, i.e. the expansion state and the selection are kept,
//! #657).

use super::FileOperationController;
use crate::presentation::windows::window_state::NavigationController;
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::state::WindowState;
use crate::presentation::windows::window_state::tree_controller::TreeController;
use windows::Win32::Foundation::HWND;

impl FileOperationController {
    /// `^` (VK_OEM_7; the default on a US layout is `=`, #1529): toggles the active pane's current
    /// folder in Pinned (adds or removes it).
    /// Shell paths and section pseudo roots (pinned:// etc.) cannot be pinned.
    pub fn handle_toggle_pinned_folder(state: &mut WindowState, _window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let current_path = state.ui.pane_manager.panes[active_idx].get_current_path();

        if !crate::application::navigator::is_real_location(current_path) {
            LayoutController::restore_focus(state);
            return;
        }
        let path_str = current_path.to_canonical_url();
        Self::toggle_pin(state, path_str);
        LayoutController::restore_focus(state);
    }

    /// Right click: toggles the folder selected in the list view in Pinned (adds or removes it).
    /// Nothing happens if the selection is not a directory or the target cannot be pinned.
    pub fn handle_toggle_pinned_item(state: &mut WindowState, _window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index();

        // Canonical URL of the focused item (the ID mapping of pinned:// and GD/Box listings,
        // #657 review). It uses the same derivation as the menu-label check (main_window_actions),
        // so the display and the behavior agree.
        let Some(path_str) = NavigationController::focused_dir_canonical_url(state, active_idx)
        else {
            LayoutController::restore_focus(state);
            return;
        };
        Self::toggle_pin(state, path_str);
        LayoutController::restore_focus(state);
    }

    /// Right-click a pin node in the tree, then "Remove Pin". Unpins by the node's real path
    /// (canonical URL). The node is the menu's target (#3044) — the right-clicked node is only
    /// highlighted while the menu is open, not selected.
    ///
    /// From the menu the place comes carried (`TreeViewState::menu_target`): the node may have
    /// been rebuilt while the menu was open, so it is not re-resolved.
    pub fn handle_unpin_tree_node(state: &mut WindowState, _window: HWND) {
        let carried = state.ui.tree_view_state.menu_target.take();
        let vpath = carried.or_else(|| {
            let tv = state.ui.tree_view_state.view.as_ref()?;
            let node = tv.menu_target_node()?;
            state.ui.tree_view_state.item_map.get(&node).cloned()
        });
        let Some(vpath) = vpath else {
            return;
        };
        Self::unpin_paths(state, &[vpath.to_canonical_url()]);
    }

    /// Unpins the given paths (canonical URLs) and returns how many could be unpinned (#1755).
    ///
    /// The **only execution point** of unpinning. The right-click "Remove Pin", the `^` toggle,
    /// and `Delete` on the `pinned://` listing and on a pin node in the tree all merge here. There
    /// is exactly one cleanup (immediate config save, jump list, tree diff, following of the
    /// listings and Home, toast).
    ///
    /// The real entity is not touched. A pin is a **registration record**, not the folder it points
    /// to — Explorer's Quick access likewise has no Delete verb on a pinned item and offers only
    /// "Unpin from Quick access" (measurement).
    pub(super) fn unpin_paths(state: &mut WindowState, paths: &[String]) -> usize {
        let Some(mgr) = state.services.cloud_fs.pinned_folder_manager() else {
            return 0;
        };
        // Only the pins that could be removed get the cleanup (do not touch the tree for a pin that
        // is already gone).
        let removed: Vec<String> = paths.iter().filter(|p| mgr.remove(p)).cloned().collect();
        if removed.is_empty() {
            return 0;
        }
        persist_pins(state);
        publish_jump_list(state);
        // Do not rebuild the whole tree; update only the nodes of the Pinned section incrementally
        // (this keeps the current selection and the expansion state of the other sections, #657).
        for path_str in &removed {
            TreeController::remove_pin_from_tree(state, path_str);
        }
        refresh_pinned_listings(state);
        show_unpin_toast(state, removed.len());
        removed.len()
    }

    /// Moves the pin `path` (canonical URL) to just before position `slot` in the current order
    /// (#1899). Returns `true` if the order changed.
    ///
    /// The **only execution point** of reordering. Its cleanup (immediate config save, jump list,
    /// tree diff, following of the `pinned://` listing and Home) is exactly the one shared with
    /// adding and removing pins — if it were scattered, "only the tree moved and the config is
    /// stale" would come back at every entry point.
    ///
    /// No toast is shown. Unlike adding or removing, **the fact that the order moved is itself
    /// visible** as feedback, so queuing a notification on every drag would only get in the way.
    pub(super) fn reorder_pin(state: &mut WindowState, path: &str, slot: usize) -> bool {
        let Some(mgr) = state.services.cloud_fs.pinned_folder_manager() else {
            return false;
        };
        if !mgr.reorder(path, slot) {
            return false;
        }
        persist_pins(state);
        publish_jump_list(state);
        TreeController::move_pin_in_tree(state, path, slot);
        refresh_pinned_listings(state);
        true
    }

    /// Toggles the pin of the given path (canonical URL), through the config save, the tree diff
    /// and the toast.
    fn toggle_pin(state: &mut WindowState, path_str: String) {
        let Some(mgr) = state.services.cloud_fs.pinned_folder_manager() else {
            return;
        };
        if mgr.contains(&path_str) {
            Self::unpin_paths(state, &[path_str]);
            return;
        }
        mgr.add(path_str.clone());
        persist_pins(state);
        publish_jump_list(state);
        TreeController::add_pin_to_tree(state, &path_str);
        refresh_pinned_listings(state);
        show_pin_toast(state, true);
    }
}

/// Makes the places that show pins — the `pinned://` pane and the **Home screen** — follow the
/// change (#657 / #681).
///
/// The pin listing is a synthetic view of a pseudo file system and file watching does not work on
/// it (`pinned://` is not an absolute path, so it is not registered with the watcher), so on every
/// add/remove this is made to follow explicitly, together with the incremental tree update. Home
/// (#681) holds pins as cards and needs the same treatment — without this call, adding or removing
/// a pin from another pane or the tree while `home://` stays open leaves the cards stale.
fn refresh_pinned_listings(state: &mut WindowState) {
    let targets: Vec<usize> = (0..state.ui.pane_manager.panes.len())
        .filter(|&i| {
            crate::presentation::utils::is_pinned_root(
                state.ui.pane_manager.panes[i].get_current_path(),
            )
        })
        .collect();
    for i in targets {
        let _ = NavigationController::refresh_pane(state, i, None);
    }
    let window = state.ui.main_window.unwrap_or(HWND(std::ptr::null_mut()));
    crate::presentation::windows::window_state::HomeController::request_reload(state, window);
}

/// Reflects adding and removing pins in the taskbar jump list "Pinned" (#799).
///
/// This is done at the same place as the following of the tree and the ListView. The jump list is
/// persisted outside the process (in the shell), so, like the config save, it is updated
/// immediately on every change.
fn publish_jump_list(state: &mut WindowState) {
    crate::presentation::windows::window_state::JumpListController::refresh(state);
}

/// Saves the pin list to the config immediately (crash resilience; the same immediate-save policy
/// as bookmarks).
fn persist_pins(state: &WindowState) {
    let Some(mgr) = state.services.cloud_fs.pinned_folder_manager() else {
        return;
    };
    if let Some(repo) = &state.services.config_repository {
        let mut config = repo.load();
        config.pinned_folders = Some(mgr.to_vec());
        let _ = repo.save(&config);
    }
}

fn show_pin_toast(state: &mut WindowState, added: bool) {
    use crate::presentation::components::toast_notification::ToastOptions;
    if let Some(toast) = &mut state.ui.toast_manager {
        let key = if added {
            crate::fl!("toast-pinned-added")
        } else {
            crate::fl!("toast-pinned-removed")
        };
        toast.show(ToastOptions::success(key));
    }
}

/// The toast for unpinning. For several pins it shows the count (the `pinned://` listing can
/// unpin any number at once, #1755).
fn show_unpin_toast(state: &mut WindowState, count: usize) {
    use crate::presentation::components::toast_notification::ToastOptions;
    if count > 1 {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::success(crate::fl!(
                "toast-pinned-removed-count",
                count = count
            )));
        }
        return;
    }
    show_pin_toast(state, false);
}
