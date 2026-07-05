//! 「ピン留め」セクション（#657）の追加/解除ハンドラ。
//!
//! 登録フォルダー（[`folder_registration`](super::folder_registration)）と同型で、対象は
//! `PinnedFolderManager`。追加/解除のたびに config へ即保存し、ピン留めセクションのノードだけ
//! を差分追加/削除して即時反映する（ツリー全体の再構築は行わない＝展開状態・選択を保つ, #657）。

use super::FileOperationController;
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::state::WindowState;
use crate::presentation::windows::window_state::tree_controller::TreeController;
use windows::Win32::Foundation::HWND;

impl FileOperationController {
    /// `^`（VK_OEM_7）: アクティブペインのカレントフォルダーをピン留めにトグル追加/解除する。
    /// シェルパス・セクション疑似ルート（pinned:// 等）はピン留め対象外。
    pub fn handle_toggle_pinned_folder(state: &mut WindowState, _window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index;
        let current_path = state.ui.pane_manager.panes[active_idx].get_current_path();

        if !is_pinnable(current_path) {
            LayoutController::restore_focus(state);
            return;
        }
        let path_str = current_path.to_canonical_url();
        Self::toggle_pin(state, path_str);
        LayoutController::restore_focus(state);
    }

    /// 右クリック: リストビューで選択中のフォルダーをピン留めにトグル追加/解除する。
    /// 選択がディレクトリでない場合や、対象がピン留め不可の場合は何もしない。
    pub fn handle_toggle_pinned_item(state: &mut WindowState, _window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index;

        let Some(path_str) = pinned_target_for_selection(state, active_idx) else {
            LayoutController::restore_focus(state);
            return;
        };
        Self::toggle_pin(state, path_str);
        LayoutController::restore_focus(state);
    }

    /// ツリーのピンノードを右クリック→「ピン留めを解除」。ノードの実体パス（正規 URL）で解除する。
    pub fn handle_unpin_tree_node(state: &mut WindowState, _window: HWND) {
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
        let path_str = vpath.to_canonical_url();
        let Some(mgr) = state.services.cloud_fs.pinned_folder_manager() else {
            return;
        };
        if mgr.remove(&path_str) {
            persist_pins(state);
            TreeController::remove_pin_from_tree(state, &path_str);
            show_pin_toast(state, false);
        }
    }

    /// 指定パス（正規 URL）のピン留めをトグルし、config 保存・ツリー差分反映・toast まで行う。
    fn toggle_pin(state: &mut WindowState, path_str: String) {
        let Some(mgr) = state.services.cloud_fs.pinned_folder_manager() else {
            return;
        };
        let added = !mgr.contains(&path_str);
        if added {
            mgr.add(path_str.clone());
        } else {
            mgr.remove(&path_str);
        }
        persist_pins(state);
        // ツリー全体を再構築せず、ピン留めセクションのノードだけ差分更新する
        // （現在の選択・他セクションの展開状態を保つ, #657）。
        if added {
            TreeController::add_pin_to_tree(state, &path_str);
        } else {
            TreeController::remove_pin_from_tree(state, &path_str);
        }
        show_pin_toast(state, added);
    }
}

/// パスがピン留め可能か（シェルパス・セクション疑似ルートを除外）。
fn is_pinnable(vpath: &crate::domain::virtual_path::VirtualPath) -> bool {
    use crate::presentation::utils;
    !vpath.is_shell()
        && !utils::is_pinned_root(vpath)
        && !utils::is_drives_root(vpath)
        && !utils::is_cloud_root(vpath)
}

/// 現在の選択（またはピン一覧表示中のピン）からトグル対象の正規 URL を求める。
fn pinned_target_for_selection(state: &WindowState, active_idx: usize) -> Option<String> {
    let tab = state.ui.pane_manager.panes[active_idx].active_tab();
    let lv = tab.list_view.as_ref()?;
    let index = lv.get_focused_item_index()?;
    let item = lv.item_at(index as usize)?;
    if item.file_type != crate::domain::FileType::Directory {
        return None;
    }
    let current = state.ui.pane_manager.panes[active_idx].get_current_path();
    // ピン一覧表示中（pinned://）は item.path が既に正規 URL。それ以外はカレント+名前を結合。
    if crate::presentation::utils::is_pinned_root(current) {
        return Some(item.path.to_string_lossy().to_string());
    }
    if !is_pinnable(current) {
        return None;
    }
    Some(current.join(&item.name).to_canonical_url())
}

/// ピン一覧を config へ即保存する（クラッシュ耐性・登録フォルダーと同じ即時保存方針）。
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
