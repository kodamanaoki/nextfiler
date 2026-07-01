//! Omnibar（統合入力欄）のモード調停層（#644）。
//!
//! アドレスバー行の単一 COMBOBOX（[`AddressBar`](crate::presentation::components::address_bar::AddressBar)）を
//! [`OmnibarMode`] に応じて切り替える。従来はフィルタ用に別コントロール（`filter_input` EDIT）を
//! 重ねていたが、コントロール実体を COMBOBOX 一本へ統一し（#644）、入力の意味・確定挙動・
//! 背景更新可否をモードで切り替える。モード状態は
//! [`UIComponents::omnibar_mode`](crate::presentation::windows::window_state::ui_components::UIComponents)
//! に明示保持する（可視状態からの暗黙導出は廃止）。
//!
//! - `/`（リスト/ツリーにフォーカス時）で [`activate`](OmnibarController::activate)（フィルタモードへ）。
//! - 入力変更（`CBN_EDITCHANGE`）で [`on_query_changed`](OmnibarController::on_query_changed)。
//! - `Escape` で [`deactivate`](OmnibarController::deactivate)（パスモードへ戻る）。
//!
//! フィルタモード中は現在パスの背景 refresh を抑止し、照合語が上書きされないようにする
//! （[`refresh_address_drive_bar`](super::PaneController::refresh_address_drive_bar) の
//! `mode==Filter` ガード。[#531] と同型の再発防止）。
//!
//! [#531]: 自動 refresh がアドレスバー入力中テキストを上書きする問題。

use super::{PaneController, WindowState};
use crate::presentation::components::omnibar::OmnibarMode;
use crate::presentation::components::specs::AddressBarOperation;
use windows::Win32::Foundation::HWND;

pub struct OmnibarController;

impl OmnibarController {
    /// フィルタモードが有効か。
    pub fn is_active(state: &WindowState) -> bool {
        state.ui.ui_components.omnibar_mode == OmnibarMode::Filter
    }

    /// フィルタモードへ入る。Omnibar を空にし、cue banner を出してフォーカスする。
    /// 既にフィルタモードなら入力欄へフォーカスを戻すだけ。
    pub fn activate(state: &mut WindowState, _window: HWND) {
        let already = Self::is_active(state);
        state.ui.ui_components.omnibar_mode = OmnibarMode::Filter;
        // 同一ディレクトリ refresh でフィルタを維持するための基準ディレクトリを記録する。
        if !already {
            state.ui.ui_components.omnibar_filter_origin = Self::active_pane_canonical(state);
        }
        let Some(ab) = state.ui.ui_components.address_bar.as_ref() else {
            return;
        };
        if !already {
            // パス表示を退け、空の照合語入力にする（空クエリ＝未フィルタ）。
            ab.set_path("");
            ab.set_cue_banner(Some(&crate::fl!("omnibar-filter-placeholder")));
            // フィルタ中に履歴ドロップダウンが出ていれば閉じる（意味衝突の抑止）。
            ab.close_dropdown();
        }
        ab.set_focus();
        ab.select_all();
    }

    /// 入力テキストが変わったとき（`CBN_EDITCHANGE`）に呼ぶ。アクティブペインのリストへ
    /// 照合語を適用し、状態バーを更新する。空文字なら解除（全件表示）。
    pub fn on_query_changed(state: &mut WindowState) {
        let query = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .map(|ab| ab.get_path())
            .unwrap_or_default();
        let trimmed = query.trim();
        let arg = (!trimmed.is_empty()).then_some(trimmed);
        if let Some(lv) = Self::active_list_view(state) {
            lv.set_filter(arg);
        }
        // 可視集合が変わったので、絞り込み後の表示リストでロール解決（アイコン）を張り直す。
        // 旧 viewport 前提のままだと、絞り込みで新たに可視化された項目のアイコンが解決されない（#642）。
        let idx = state.ui.pane_manager.active_pane_index;
        PaneController::seed_roles_updater_for_pane(state, idx);
        PaneController::update_status_bar(state);
    }

    /// フィルタモードを抜ける（パスモードへ戻る）。フィルタを解除し、Omnibar へ現在パスを
    /// 復元し、リストへフォーカスを戻す。
    pub fn deactivate(state: &mut WindowState, _window: HWND) {
        // モデルのフィルタを解除（全件表示へ復帰）。
        if let Some(lv) = Self::active_list_view(state) {
            lv.set_filter(None);
        }
        // 全件表示へ戻ったので、旧フィルタ表示リストで seed されたロール解決を全件で張り直す（#642）。
        let idx = state.ui.pane_manager.active_pane_index;
        PaneController::seed_roles_updater_for_pane(state, idx);
        // モードを戻してから Omnibar 表示を現在パスへ復元する（mode==Path なので
        // refresh のパス上書きガードは効かない）。
        state.ui.ui_components.omnibar_mode = OmnibarMode::Path;
        state.ui.ui_components.omnibar_filter_origin = None;
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            ab.set_cue_banner(None);
        }
        PaneController::refresh_address_drive_bar(state, true);
        // リストへフォーカスを戻す。
        if let Some(lv) = Self::active_list_view(state) {
            lv.set_focus();
        }
        PaneController::update_status_bar(state);
    }

    /// フィルタモード中なら無条件でパスモードへ戻す（フィルタ解除済みのモデルに対して呼ぶ用途）。
    /// ナビゲーション等でモデルが差し替わった後、モードの取り残しを防ぐために使う。
    pub fn dismiss_if_active(state: &mut WindowState, window: HWND) {
        if Self::is_active(state) {
            Self::deactivate(state, window);
        }
    }

    /// アクティブペインのモデルが再構築された直後に呼ぶ（#644）。フィルタモード中のとき、
    /// 再構築が「同一ディレクトリの refresh（ファイル操作完了・ファイル監視）」なら照合語を
    /// 未フィルタの新モデルへ再適用してフィルタを維持し、「別ディレクトリへのナビゲーション」なら
    /// フィルタを畳む（#642 の transient 性）。判定は起動時に記録した基準ディレクトリと現在の
    /// ディレクトリ（canonical URL）の一致で行う。
    pub fn on_model_rebuilt(state: &mut WindowState, window: HWND) {
        if !Self::is_active(state) {
            return;
        }
        let current = Self::active_pane_canonical(state);
        if current.is_some() && current == state.ui.ui_components.omnibar_filter_origin {
            // 同一ディレクトリ: 未フィルタで再構築された新モデルへ照合語を再適用する。
            Self::on_query_changed(state);
        } else {
            // 別ディレクトリ（ナビゲーション）: フィルタを畳む。
            Self::deactivate(state, window);
        }
    }

    /// アクティブペインの現在ディレクトリの canonical URL。
    fn active_pane_canonical(state: &WindowState) -> Option<String> {
        state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index)
            .map(|p| p.get_current_path().to_canonical_url())
    }

    /// アクティブペインのアクティブタブのリストビュー。
    fn active_list_view(
        state: &WindowState,
    ) -> Option<&dyn crate::presentation::components::specs::ListViewOperation> {
        state
            .ui
            .pane_manager
            .panes
            .get(state.ui.pane_manager.active_pane_index)?
            .active_tab()
            .list_view
            .as_deref()
    }
}
