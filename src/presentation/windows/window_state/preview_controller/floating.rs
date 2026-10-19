//! サイドペインのフローティング表示（#1443）。
//!
//! 器（[`PreviewWindow`]）の開閉と、ホスト（`ui_components.preview_host`）の付け替えをここ
//! 1 か所に集める。**出ているべきか**は 1 つの式で決まる——`preview_visible` かつ
//! `preview_floating` かつホスト生成済み（[`PreviewController::sync_window`]）。開閉の入口
//! （`F3`・詳細ペインのコマンド・`×`・別窓内の `Esc`・`toggle-preview-window`・起動時の復元）は
//! どれも状態を書き換えてからこれを呼ぶだけで、器を直接作ったり壊したりしない。

use super::PreviewController;
use crate::presentation::components::preview_window::{
    PreviewWindow, caption_on_screen, resolve_bounds,
};
use crate::presentation::windows::main_window::app_message::PreviewWindowEvent;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, RECT};

impl PreviewController {
    /// サイドペインを別窓 ⇄ 右ドックで切り替える（`IDM_VIEW_PREVIEW_WINDOW`）。
    ///
    /// 閉じているときは別窓で開く（映すタブは閉じたときのまま）。開いているときは器だけを
    /// 入れ替え、内容は作り直さない（同じホストを付け替えるので、画像の倍率・検索・本文の
    /// スクロール位置もそのまま残る）。
    pub fn toggle_window(state: &mut WindowState, window: HWND) {
        if !state.ui.layout_state.preview_visible {
            state.ui.layout_state.preview_floating = true;
            let tab = state.ui.layout_state.side_pane_tab;
            Self::show(state, window, tab);
            return;
        }
        state.ui.layout_state.preview_floating = !state.ui.layout_state.preview_floating;
        Self::sync_window(state, window);
        Self::relayout(state, window);
    }

    /// 別窓を常に最前面にするかを切り替える（`IDM_VIEW_PREVIEW_WINDOW_TOPMOST`）。閉じていても
    /// 設定は変わり、次に開くときに効く。
    pub fn toggle_window_topmost(state: &mut WindowState) {
        let topmost = !state.ui.layout_state.preview_window_topmost;
        state.ui.layout_state.preview_window_topmost = topmost;
        if let Some(w) = state.ui.ui_components.preview_window.as_ref() {
            w.set_topmost(topmost);
        }
    }

    /// 別窓を閉じる（`×` と、別窓内の `Esc`）。**トグルではない**: 既に閉じていれば何もせず、
    /// 詳細タブを映していてもタブの切り替えに化けない（`F3` の [`super::side_pane_command`] は
    /// 「映していないタブなら切り替える」ので、`×` をそちらへ流すと閉じない）。
    pub fn close_window(state: &mut WindowState, window: HWND) {
        if state.ui.layout_state.preview_visible && state.ui.layout_state.preview_floating {
            Self::hide(state, window);
        }
    }

    /// 別窓からの知らせ（`AppMessage::PreviewWindow`）。
    pub fn on_window_event(state: &mut WindowState, window: HWND, event: PreviewWindowEvent) {
        match event {
            PreviewWindowEvent::Close => Self::close_window(state, window),
            PreviewWindowEvent::DpiChanged => {
                let dpi = Self::host_dpi(state, window);
                if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
                    host.update_dpi(dpi);
                }
            }
            // 主窓が出た（起動・トレイからの復帰）。主窓が見えない間は開くのを待っていたので
            // ここで開き、トレイ格納で隠した別窓は出し直す。
            PreviewWindowEvent::OwnerShown => {
                let had_window = state.ui.ui_components.preview_window.is_some();
                Self::sync_window(state, window);
                match state.ui.ui_components.preview_window.as_ref() {
                    Some(w) if had_window => w.show(),
                    // 開けなかった（右ドックへ落ちた）か、今開いた。どちらもドックの幅が変わる。
                    _ => Self::relayout(state, window),
                }
            }
        }
    }

    /// ホストへ配る DPI。別窓の中なら別窓のモニター、右ドックなら主窓のもの。
    ///
    /// `LayoutController::apply_theme_all`（主窓の `WM_DPICHANGED` も通る）はここを引く。主窓の
    /// DPI を無条件に配ると、主窓だけを別のモニターへ動かしたときに別窓の中の文字が
    /// 縮む／膨らむ。
    pub(crate) fn host_dpi(state: &WindowState, window: HWND) -> u32 {
        match state.ui.ui_components.preview_window.as_ref() {
            Some(w) => w.dpi(),
            None => unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(window) }.max(96),
        }
    }

    /// 別窓のキャプションに出す対象名を控え、出ていれば載せる。
    pub(super) fn set_window_title(state: &mut WindowState, title: String) {
        if let Some(w) = state.ui.ui_components.preview_window.as_ref() {
            w.set_title(&title);
        }
        state.ui.layout_state.preview_window_title = title;
    }

    /// 別窓の有無を状態へ合わせる。開閉の入口はすべて状態を書き換えてからここを呼ぶ。
    pub(super) fn sync_window(state: &mut WindowState, window: HWND) {
        let want = state.ui.layout_state.preview_visible
            && state.ui.layout_state.preview_floating
            && state.ui.ui_components.preview_host.is_some();
        let has = state.ui.ui_components.preview_window.is_some();
        if want && !has {
            Self::open_window(state, window);
        } else if !want && has {
            Self::dismiss_window(state, window);
        }
    }

    /// 別窓を作ってホストを付け替える。作れなければ右ドックへ落とす（器が無いまま
    /// `preview_floating` を残すと、ドックは幅 0・別窓は無しで何も見えなくなる）。
    ///
    /// **主窓が見えていない間は開かない**（起動中の `WM_CREATE`・`--tray` 起動・トレイ格納中）。
    /// オーナー付きの窓はオーナーの非表示に従わないので、ここで開くと別窓だけが画面に出る。
    /// また `WM_CREATE` の時点の主窓の矩形・DPI は配置の復元前の値で、既定位置（主窓の中央）が
    /// ずれる。主窓が出たとき（`PreviewWindowEvent::OwnerShown`）に改めてここへ来る。
    fn open_window(state: &mut WindowState, window: HWND) {
        if !unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(window) }.as_bool() {
            return;
        }
        let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(window) }.max(96);
        let owner = Self::owner_rect(window);
        let bounds = resolve_bounds(
            state.ui.layout_state.preview_window_bounds,
            owner,
            dpi,
            |r| caption_on_screen(r, dpi),
        );
        let topmost = state.ui.layout_state.preview_window_topmost;
        let dark = state.ui.theme_state.theme.is_dark();
        let Some(host) = state.ui.ui_components.preview_host.as_mut() else {
            return;
        };
        // 右ドックの本文にフォーカスがあったまま付け替えると、フォーカスはアクティブでない
        // 別窓の中に取り残される（`SW_SHOWNA` なので別窓はアクティブにならない）。開いた後で
        // 一覧へ返す。
        let focus = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
        let had_focus = host.focus_kind(focus).is_some();
        match PreviewWindow::create(window, host, bounds, topmost, dark) {
            Ok(w) => {
                w.set_title(&state.ui.layout_state.preview_window_title);
                state.ui.ui_components.preview_window = Some(w);
                if had_focus {
                    crate::presentation::windows::window_state::LayoutController::restore_listview_focus(
                        state,
                    );
                }
            }
            Err(e) => {
                // ログだけだと利用者には「押しても何も変わらない」にしか見えない。
                log::warn!("フローティングプレビューを開けないので右ドックへ戻す: {e}");
                state.ui.layout_state.preview_floating = false;
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(
                        crate::presentation::components::toast_notification::ToastOptions::warning(
                            crate::fl!("toast-preview-window-open-failed"),
                        ),
                    );
                }
            }
        }
    }

    /// 別窓を閉じてホストを主窓（右ドック）へ戻す。表示はこの後の `relayout` が決める。
    ///
    /// **フォーカスが別窓の中にあったら一覧へ返す。** 別窓が壊れると Windows はオーナーを
    /// アクティブにするが、フォーカスは戻した先のホスト（隠れている）か誰でもない窓に残り、
    /// 次にどこかをクリックするまでキーが届かない（右ドックで `MainWindowLayout::layout` が
    /// 隠すときに引き取るのと同じ理由）。
    fn dismiss_window(state: &mut WindowState, window: HWND) {
        let Some(w) = state.ui.ui_components.preview_window.take() else {
            return;
        };
        let focus = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
        let had_focus = focus == w.hwnd()
            || state
                .ui
                .ui_components
                .preview_host
                .as_ref()
                .is_some_and(|h| h.focus_kind(focus).is_some());
        if let Some(bounds) = w.bounds() {
            state.ui.layout_state.preview_window_bounds = Some(bounds);
        }
        // drop で窓が壊れ、`WM_DESTROY` がホストを主窓へ戻して隠す。ここで改めて docked に
        // 付け直すのは、区切り線の旗（`docked`）と表示フラグを実態へ揃えるため。
        drop(w);
        let dpi = Self::host_dpi(state, window);
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_parent(window, true);
            host.set_visible(false);
            host.update_dpi(dpi);
        }
        if had_focus {
            crate::presentation::windows::window_state::LayoutController::restore_listview_focus(
                state,
            );
        }
    }

    /// 主窓の窓矩形。最小化中は位置が `(-32000, -32000)` になるので使わない。
    fn owner_rect(window: HWND) -> Option<RECT> {
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic};
        if window.is_invalid() || unsafe { IsIconic(window) }.as_bool() {
            return None;
        }
        let mut rect = RECT::default();
        unsafe { GetWindowRect(window, &mut rect) }
            .is_ok()
            .then_some(rect)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::SidePaneTab;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;

    fn null() -> HWND {
        HWND::default()
    }

    #[test]
    fn toggling_the_window_while_hidden_opens_the_preview_floating() {
        let mut state = create_test_state();
        state.ui.layout_state.side_pane_tab = SidePaneTab::Details;
        PreviewController::toggle_window(&mut state, null());
        assert!(state.ui.layout_state.preview_visible);
        assert!(state.ui.layout_state.preview_floating);
        // 映すタブは閉じたときのまま（プレビューへ戻さない）。
        assert_eq!(state.ui.layout_state.side_pane_tab, SidePaneTab::Details);
    }

    #[test]
    fn toggling_the_window_while_open_keeps_the_preview_open() {
        let mut state = create_test_state();
        state.ui.layout_state.preview_visible = true;
        PreviewController::toggle_window(&mut state, null());
        assert!(state.ui.layout_state.preview_visible);
        assert!(state.ui.layout_state.preview_floating);
        PreviewController::toggle_window(&mut state, null());
        assert!(state.ui.layout_state.preview_visible);
        assert!(!state.ui.layout_state.preview_floating);
    }

    /// `×` が 2 通届いても開き直さない（#40 の P2 はトグルを投げていたために起きた）。
    #[test]
    fn closing_the_preview_window_twice_stays_closed() {
        let mut state = create_test_state();
        state.ui.layout_state.preview_visible = true;
        state.ui.layout_state.preview_floating = true;
        PreviewController::on_window_event(&mut state, null(), PreviewWindowEvent::Close);
        PreviewController::on_window_event(&mut state, null(), PreviewWindowEvent::Close);
        assert!(!state.ui.layout_state.preview_visible);
        // 器の選択は保つ（次に F3 で開くと別窓で開く）。
        assert!(state.ui.layout_state.preview_floating);
    }

    /// 詳細タブで `×` を押しても閉じる（`F3` の規則へ流すとプレビュータブへの切り替えに化ける）。
    #[test]
    fn closing_the_preview_window_on_the_details_tab_does_not_switch_tabs() {
        let mut state = create_test_state();
        state.ui.layout_state.preview_visible = true;
        state.ui.layout_state.preview_floating = true;
        state.ui.layout_state.side_pane_tab = SidePaneTab::Details;
        PreviewController::close_window(&mut state, null());
        assert!(!state.ui.layout_state.preview_visible);
        assert_eq!(state.ui.layout_state.side_pane_tab, SidePaneTab::Details);
    }

    /// 右ドックで出しているときの「閉じる」は別窓の知らせではないので何もしない。
    #[test]
    fn a_stale_close_does_not_hide_the_docked_pane() {
        let mut state = create_test_state();
        state.ui.layout_state.preview_visible = true;
        PreviewController::close_window(&mut state, null());
        assert!(state.ui.layout_state.preview_visible);
    }

    #[test]
    fn the_topmost_toggle_flips_the_setting_even_while_closed() {
        let mut state = create_test_state();
        assert!(state.ui.layout_state.preview_window_topmost);
        PreviewController::toggle_window_topmost(&mut state);
        assert!(!state.ui.layout_state.preview_window_topmost);
    }
}
