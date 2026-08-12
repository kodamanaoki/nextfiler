//! Quick Look ポップアップの開閉（#40）。
//!
//! 器（[`QuickLookWindow`]）の生成・破棄と、開閉に伴うプレビュー描画先の切り替えだけを担う。
//! 内容の生成・投入は [`PreviewController`] が引き受け、そちらは「今どこへ描くか」を
//! [`PreviewController::target_host`] 経由で解決するので、このコントローラは内容を一切知らない。
//!
//! 開いているかどうかは `ui_components.quick_look` の `Option` そのもの（別フラグを持たない）。
//! 右ペイン（#796）の `preview_visible` のような永続化はせず、セッションを跨いで復元もしない。

use crate::presentation::components::preview_host::PreviewColors;
use crate::presentation::components::quick_look_window::QuickLookWindow;
use crate::presentation::windows::window_state::{PreviewController, WindowState};
use windows::Win32::Foundation::HWND;

pub struct QuickLookController;

impl QuickLookController {
    /// Quick Look の表示/非表示をトグルする（`IDM_VIEW_QUICK_LOOK`・`F3`）。
    pub fn toggle(state: &mut WindowState, window: HWND) {
        if state.ui.ui_components.quick_look.is_some() {
            Self::close(state);
        } else {
            Self::open(state, window);
        }
    }

    /// 開いていれば閉じる（フォルダー移動・ウィンドウ破棄からも呼ぶ）。閉じていれば何もしない。
    ///
    /// 描画先が右ペインへ戻るため、右ペインが可視なら現在の選択で内容を作り直す。可視でなければ
    /// 生成そのものが不要なので、走っているジョブを止める。
    pub fn close(state: &mut WindowState) {
        if state.ui.ui_components.quick_look.take().is_none() {
            return;
        }
        if state.ui.layout_state.preview_visible {
            PreviewController::update_for_selection(
                state,
                state.ui.pane_manager.active_pane_index(),
            );
        } else {
            PreviewController::invalidate(state);
        }
    }

    /// ポップアップを開き、現在の選択で初回内容を投入する。
    ///
    /// 配色は生成時点のテーマから導出して渡す（右ペインのホストと同じ理由 #1109。以降のテーマ変更は
    /// `LayoutController::apply_theme_all` が配る）。ウィンドウ生成に失敗した場合は開かなかった
    /// ものとして扱う（描画先は右ペインのまま）。
    fn open(state: &mut WindowState, window: HWND) {
        let colors = PreviewColors::from_tokens(state.ui.theme_state.theme.colors());
        let Ok(quick_look) = QuickLookWindow::create(window, colors) else {
            return;
        };
        state.ui.ui_components.quick_look = Some(quick_look);
        // 描画先がこちらへ移るので、右ペインが可視なら休止中の断りへ差し替える。
        PreviewController::show_side_pane_standby(state);
        PreviewController::update_for_selection(state, state.ui.pane_manager.active_pane_index());
    }
}
