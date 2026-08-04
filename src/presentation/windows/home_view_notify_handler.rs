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
use crate::presentation::windows::window_state::{HomeController, StatusUiController, WindowState};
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
            state.ui.pane_manager.active_pane_index = pane_index;
            StatusUiController::update_ui_state(state);
            Some(LRESULT(0))
        }
        _ => None,
    }
}
