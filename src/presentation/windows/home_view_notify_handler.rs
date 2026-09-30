//! ホームビュー（#681）からの `WM_NOTIFY` を裁く。
//!
//! 扱うのは 2 つだけ:
//!
//! - `HVN_ITEM_ACTIVATED`（カードのクリック / Enter / Space）→ 行き先を開く
//! - `HVN_GOT_FOCUS`（ビューがフォーカスを得た）→ アクティブペインを切り替える
//!
//! 一覧ビューの通知（`ILVN_*`）と同じく、通知元のコントロール ID からペイン番号を求める。

use crate::presentation::components::home_view::{HVN_GOT_FOCUS, HVN_ITEM_ACTIVATED};
use crate::presentation::constants::id;
use crate::presentation::windows::window_state::{
    FocusedPane, HomeController, SearchController, StatusUiController, WindowState,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT};
use windows::Win32::UI::Controls::NMHDR;

/// 通知元コントロール ID（`idFrom`）からペイン番号を求める。ホームビュー以外は `None`。
fn pane_index_from_id(id_from: i32) -> Option<usize> {
    if id_from == id::HOME_VIEW_1 {
        Some(0)
    } else if id_from == id::HOME_VIEW_2 {
        Some(1)
    } else {
        None
    }
}

/// # Safety
///
/// Win32 の通知（`lparam` は `NMHDR`）を扱う。
pub unsafe fn handle(
    state: &mut WindowState,
    window: HWND,
    lparam: LPARAM,
    code: u32,
) -> Option<LRESULT> {
    let nmhdr = lparam.0 as *const NMHDR;
    if nmhdr.is_null() {
        return None;
    }
    let id_from = unsafe { (*nmhdr).idFrom } as i32;
    let pane_index = pane_index_from_id(id_from)?;

    match code {
        HVN_ITEM_ACTIVATED => {
            HomeController::handle_activation(state, window, pane_index);
            Some(LRESULT(0))
        }
        HVN_GOT_FOCUS => {
            // 二段ストロークの 2 打目待ち（#1351）はフォーカスを得たビューへ持ち越さない。
            crate::presentation::windows::window_state::KeyPrefixController::cancel(state);
            state.ui.pane_manager.set_active_pane_index(pane_index);
            // この経路は `PanelHost::url_changed` を通らないので、検索元ビューから離れたかを
            // ここでも見る（#2296）。
            SearchController::end_search_if_active_view_changed(state, window);
            // 一覧と同じフォーカス追跡へ載せる（#681）。載せないと、`last_focused_pane` が
            // 前のまま／`last_focused_hwnd` が隠れた一覧のままになり、ダイアログを閉じた後の
            // 復元やアドレスバーからの Tab 復帰が**見えない一覧**へ飛ぶ。
            //
            // `FocusedPane` は「ツリーか、ペインのコンテンツか」の 2 択で、ホームは後者。
            // どちらの窓へ戻すかは `LayoutController::focus_content_view` が現在地で決める。
            state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
            state.ui.last_focused_hwnd = Some(unsafe { (*(lparam.0 as *const NMHDR)).hwndFrom });
            StatusUiController::update_ui_state(state);
            Some(LRESULT(0))
        }
        _ => None,
    }
}
