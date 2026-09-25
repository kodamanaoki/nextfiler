//! 「ピン留め」セクション（#657）の追加/解除ハンドラー。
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
    /// `^`（VK_OEM_7。US 配列の既定は `=`、#1529）: アクティブペインのカレントフォルダーを
    /// ピン留めにトグル追加/解除する。
    /// シェルパス・セクション疑似ルート（pinned:// 等）はピン留め対象外。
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

    /// 右クリック: リストビューで選択中のフォルダーをピン留めにトグル追加/解除する。
    /// 選択がディレクトリでない場合や、対象がピン留め不可の場合は何もしない。
    pub fn handle_toggle_pinned_item(state: &mut WindowState, _window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index();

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
        Self::unpin_paths(state, &[vpath.to_canonical_url()]);
    }

    /// 指定パス群（正規 URL）のピン留めを解除し、解除できた件数を返す（#1755）。
    ///
    /// 解除の**唯一の実行点**。右クリックの「ピン留めを解除」・`^` のトグル・`pinned://` 一覧と
    /// ツリーのピンノードの `Delete` が、いずれもここへ合流する。後始末（config 即保存・
    /// ジャンプリスト・ツリー差分・一覧とホームの追従・トースト）は 1 つずつしか無い。
    ///
    /// 実体には触れない。ピンは**登録レコード**で、参照先のフォルダーではない——Explorer の
    /// クイックアクセスもピン項目に `削除` verb を持たず「ピン留めを外す」だけを出す（実測）。
    pub(super) fn unpin_paths(state: &mut WindowState, paths: &[String]) -> usize {
        let Some(mgr) = state.services.cloud_fs.pinned_folder_manager() else {
            return 0;
        };
        // 解除できたものだけを後始末の対象にする（既に消えているピンでツリーを触らない）。
        let removed: Vec<String> = paths.iter().filter(|p| mgr.remove(p)).cloned().collect();
        if removed.is_empty() {
            return 0;
        }
        persist_pins(state);
        publish_jump_list(state);
        // ツリー全体を再構築せず、ピン留めセクションのノードだけ差分更新する
        // （現在の選択・他セクションの展開状態を保つ, #657）。
        for path_str in &removed {
            TreeController::remove_pin_from_tree(state, path_str);
        }
        refresh_pinned_listings(state);
        show_unpin_toast(state, removed.len());
        removed.len()
    }

    /// ピン `path`（正規 URL）を、現在の並びで `slot` 番目の手前へ移す（#1899）。並びが
    /// 変わったら `true`。
    ///
    /// 並べ替えの**唯一の実行点**。後始末（config 即保存・ジャンプリスト・ツリー差分・
    /// `pinned://` 一覧とホームの追従）はピンの増減とまったく同じものを共有する——散らすと
    /// 「ツリーだけ動いて config は古い」が入口ごとに再発する。
    ///
    /// トーストは出さない。増減と違い、**並びが動いたこと自体が目に見える**フィードバック
    /// なので、ドラッグのたびに通知を積むと邪魔になるだけ。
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

    /// 指定パス（正規 URL）のピン留めをトグルし、config 保存・ツリー差分反映・toast まで行う。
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

/// ピンを表示している場所——`pinned://` のペインと**ホーム画面**——を追従させる（#657 / #681）。
///
/// ピン一覧は疑似 FS の合成ビューでファイル監視が効かない（`pinned://` は絶対パスでないため
/// watcher 登録対象外）ので、追加/解除のたびにツリーの差分更新と同時にこちらも明示的に
/// 追従させる。ホーム（#681）はピンをカードで持つので同じ扱いが要る——呼ばないと、
/// `home://` を開いたまま別ペインやツリーからピンを増減してもカードが古いままになる。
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

/// ピンの増減をタスクバーのジャンプリスト「ピン留め」へ反映する（#799）。
///
/// ツリーと ListView の追従と同じ場所で行う。ジャンプリストはプロセスの外（シェル）に
/// 永続化されるので、config 保存と同じく変更のたびに即時反映しておく。
fn publish_jump_list(state: &mut WindowState) {
    crate::presentation::windows::window_state::JumpListController::refresh(state);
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

/// 解除のトースト。複数件は件数を出す（`pinned://` 一覧では一度に何件でも解除できる, #1755）。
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
