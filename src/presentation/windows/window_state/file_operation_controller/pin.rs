//! 「ピン留め」セクション（#657）の追加/解除ハンドラ。
//!
//! 登録フォルダー（[`folder_registration`](super::folder_registration)）と同型で、対象は
//! `PinnedFolderManager`。追加/解除のたびに config へ即保存し、ピン留めセクションのノードだけ
//! を差分追加/削除して即時反映する（ツリー全体の再構築は行わない＝展開状態・選択を保つ, #657）。

use super::FileOperationController;
use crate::presentation::windows::window_state::NavigationController;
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

        // フォーカス項目の正規 URL（pinned:// 一覧・GD/Box 一覧の ID 対応, #657 レビュー）。
        // メニューラベル判定（main_window_actions）と同一の導出で、表示と動作を一致させる。
        let Some(path_str) = NavigationController::focused_dir_canonical_url(state, active_idx)
        else {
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
            refresh_pinned_listings(state);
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
        refresh_pinned_listings(state);
        show_pin_toast(state, added);
    }
}

/// `pinned://` を表示中のペインを再列挙する（#657 レビュー）。
///
/// ピン一覧は疑似 FS の合成ビューでファイル監視が効かない（`pinned://` は絶対パスでないため
/// watcher 登録対象外）ので、追加/解除のたびにツリーの差分更新と同時に ListView 側も
/// 明示的に追従させる。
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
}

/// パスがピン留め可能か（シェルパス・セクション疑似ルートを除外）。
///
/// セクションの判定はスキームレジストリ（`is_section_root`）へ委ねるので、セクションが増えても
/// ここは変更不要（#658）。除外対象は**見出しそのもの**だけで、その配下の実体
/// （ドライブ `C:\`・WSL の `\\wsl.localhost\Ubuntu` 等）は通常どおりピン留めできる。
fn is_pinnable(vpath: &crate::domain::virtual_path::VirtualPath) -> bool {
    use crate::domain::virtual_path::VirtualPath;
    if vpath.is_shell() {
        return false;
    }
    !matches!(vpath, VirtualPath::Physical(p)
        if crate::application::navigator::is_section_root(&p.to_string_lossy()))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::VirtualPath;
    use std::path::PathBuf;

    /// **登録済みの全セクション見出し**がピン留め対象外であること。個別列挙のままだと
    /// セクション追加時に取りこぼす（#658 で `wsl://` を足したときに実際にすり抜けた）。
    #[test]
    fn section_roots_are_not_pinnable() {
        let sections = crate::application::navigator::section_specs();
        assert!(!sections.is_empty(), "セクションが 1 つも登録されていない");
        for spec in sections {
            assert!(
                !is_pinnable(&VirtualPath::Physical(PathBuf::from(spec.root_path))),
                "section root={}",
                spec.root_path
            );
        }
        // シェル名前空間（ごみ箱等）も対象外。
        assert!(!is_pinnable(&VirtualPath::Shell(
            "::{645FF040-5081-101B-9F08-00AA002F954E}".to_string()
        )));
    }

    /// 見出し配下の**実体**はピン留めできる（除外はセクション見出しそのものに限る）。
    #[test]
    fn real_locations_under_sections_are_pinnable() {
        for p in [r"C:\", r"C:\Users\foo", r"\\wsl.localhost\Ubuntu"] {
            assert!(is_pinnable(&VirtualPath::Physical(PathBuf::from(p))), "{p}");
        }
        assert!(is_pinnable(&VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        }));
    }
}
