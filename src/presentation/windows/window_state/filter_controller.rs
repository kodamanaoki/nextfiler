//! 即時フィルタ（#642）の調停層。
//!
//! 表示中リストを入力文字列で絞り込む「フィルタモード」を制御する。Omnibar シェル（#644）の
//! フィルタモードの先行実装で、入力状態（表示中かどうか・照合語）はこの層と
//! [`FilterInput`](crate::presentation::components::filter_input::FilterInput) で一元管理する。
//! 既存アドレスバー COMBOBOX は流用せず、モード時はアドレスバーを隠して入力欄を重ねる
//! （履歴ドロップダウンとモードの意味衝突・[#531] の入力上書きを避ける）。
//!
//! - `/`（リスト/ツリーにフォーカス時）で [`activate`](FilterController::activate)。
//! - 入力変更（`EN_CHANGE`）で [`on_query_changed`](FilterController::on_query_changed)。
//! - `Escape` で [`deactivate`](FilterController::deactivate)（パスモードへ戻る）。
//!
//! [#531]: ナビゲーション中の自動 refresh が入力中テキストを上書きする問題。

use super::{PaneController, WindowState};
use crate::presentation::components::specs::AddressBarOperation;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOW, ShowWindow};

pub struct FilterController;

impl FilterController {
    /// フィルタモードが有効（入力欄が表示中）か。
    pub fn is_active(state: &WindowState) -> bool {
        state
            .ui
            .ui_components
            .filter_input
            .as_ref()
            .is_some_and(|fi| fi.is_visible())
    }

    /// フィルタモードへ入る。入力欄を表示・空にしてフォーカスし、アドレスバーを隠す。
    /// 既に有効なら入力欄へフォーカスを戻すだけ。
    pub fn activate(state: &mut WindowState, _window: HWND) {
        let Some(fi) = state.ui.ui_components.filter_input.as_ref() else {
            return;
        };
        // アドレスバーを隠して入力欄を重ねる。
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            unsafe {
                let _ = ShowWindow(ab.get_handle(), SW_HIDE);
            }
        }
        if !fi.is_visible() {
            fi.set_text("");
        }
        fi.set_visible(true);
        fi.set_focus();
        fi.select_all();
        // 空クエリは「未フィルタ」と同義。表示件数は現状のまま。
    }

    /// 入力テキストが変わったとき（`EN_CHANGE`）に呼ぶ。アクティブペインのリストへ
    /// 照合語を適用し、状態バーを更新する。空文字なら解除（全件表示）。
    pub fn on_query_changed(state: &mut WindowState) {
        let query = state
            .ui
            .ui_components
            .filter_input
            .as_ref()
            .map(|fi| fi.get_text())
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

    /// フィルタモードを抜ける（パスモードへ戻る）。フィルタを解除し、入力欄を隠して
    /// アドレスバーを戻し、リストへフォーカスを戻す。
    pub fn deactivate(state: &mut WindowState, _window: HWND) {
        // モデルのフィルタを解除（全件表示へ復帰）。
        if let Some(lv) = Self::active_list_view(state) {
            lv.set_filter(None);
        }
        // 全件表示へ戻ったので、旧フィルタ表示リストで seed されたロール解決を全件で張り直す（#642）。
        let idx = state.ui.pane_manager.active_pane_index;
        PaneController::seed_roles_updater_for_pane(state, idx);
        if let Some(fi) = state.ui.ui_components.filter_input.as_ref() {
            fi.set_visible(false);
            fi.set_text("");
        }
        if let Some(ab) = state.ui.ui_components.address_bar.as_ref() {
            unsafe {
                let _ = ShowWindow(ab.get_handle(), SW_SHOW);
            }
        }
        // リストへフォーカスを戻す。
        if let Some(lv) = Self::active_list_view(state) {
            lv.set_focus();
        }
        PaneController::update_status_bar(state);
    }

    /// フィルタモード中なら無条件で UI を畳む（フィルタ解除済みのモデルに対して呼ぶ用途）。
    /// ナビゲーション等でモデルが差し替わった後、入力欄の取り残しを防ぐために使う。
    pub fn dismiss_if_active(state: &mut WindowState, window: HWND) {
        if Self::is_active(state) {
            Self::deactivate(state, window);
        }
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
