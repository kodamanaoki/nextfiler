//! DriveBar（#832）のマウス・キーボード処理とドロップダウン。
//!
//! フィールドのクリック（または下矢印 / F4 / Space / Enter）でドライブ一覧の
//! ポップアップメニューを開く。項目が選ばれたら選択を更新し、システム COMBOBOX と同じ
//! `WM_COMMAND(id, CBN_SELCHANGE)` を親へ送って既存のナビゲーション経路（`control.rs`）へ
//! 合流する。表示同期（`select_drive_from_path` 等）はこの通知を送らない。

use super::capacity;
use super::state::DriveBarState;
use crate::presentation::components::menu_builder::MenuBuilder;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, InvalidateRect};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN, VK_F4, VK_RETURN, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CBN_SELCHANGE, DLGC_WANTARROWS, DLGC_WANTCHARS, DefWindowProcW, GetClientRect, GetDlgCtrlID,
    GetParent, SendMessageW, WM_COMMAND,
};

fn invalidate(window: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(window), None, false);
    }
}

/// WM_MOUSEMOVE ハンドラー。hover を立て、離脱通知を購読する。
pub(crate) unsafe fn handle_mouse_move(
    state: &DriveBarState,
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if state.set_hover(window, true) {
            // hover の開始点で空き容量を取り直す（#881）。待たずに投げるだけなので、島を
            // マウスが素通りしてもカクつかない。表示にはキャッシュ（直前の問い合わせ結果）を使う。
            capacity::refresh_tooltip(state, window, true);
        }
        if !state.tracking_mouse.get() {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: window,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut tme);
            state.tracking_mouse.set(true);
        }
        DefWindowProcW(window, message, wparam, lparam)
    }
}

/// WM_MOUSELEAVE ハンドラー。hover を消す。
pub(crate) unsafe fn handle_mouse_leave(state: &DriveBarState, window: HWND) -> LRESULT {
    state.set_hover(window, false);
    state.tracking_mouse.set(false);
    LRESULT(0)
}

/// hover のフェード（#682）のコマ送り（`WM_TIMER`）。
pub(crate) fn on_hover_fade_tick(state: &DriveBarState, window: HWND) -> LRESULT {
    state.tick_hover(window);
    LRESULT(0)
}

/// WM_LBUTTONDOWN ハンドラー。フォーカスを取り、ドロップダウンを開く。
pub(crate) unsafe fn handle_lbutton_down(state: &DriveBarState, window: HWND) -> LRESULT {
    unsafe {
        let _ = SetFocus(Some(window));
        open_dropdown(state, window);
        LRESULT(0)
    }
}

/// WM_GETDLGCODE ハンドラー。矢印・Space/Enter を自前処理すると宣言する。
pub(crate) fn handle_getdlgcode() -> LRESULT {
    LRESULT((DLGC_WANTARROWS | DLGC_WANTCHARS) as isize)
}

/// WM_KEYDOWN ハンドラー。下矢印 / F4 / Space / Enter でドロップダウンを開く。
pub(crate) unsafe fn handle_key_down(
    state: &DriveBarState,
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let vkey = wparam.0 as u16;
    if vkey == VK_DOWN.0 || vkey == VK_F4.0 || vkey == VK_SPACE.0 || vkey == VK_RETURN.0 {
        unsafe { open_dropdown(state, window) };
        LRESULT(0)
    } else {
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }
}

/// WM_SETFOCUS ハンドラー。フォーカス枠を出す。
pub(crate) unsafe fn handle_set_focus(state: &DriveBarState, window: HWND) -> LRESULT {
    state.focused.set(true);
    invalidate(window);
    LRESULT(0)
}

/// WM_KILLFOCUS ハンドラー。フォーカス枠を消す。
pub(crate) unsafe fn handle_kill_focus(state: &DriveBarState, window: HWND) -> LRESULT {
    state.focused.set(false);
    invalidate(window);
    LRESULT(0)
}

/// ドライブ一覧のポップアップメニューを島の直下へ出し、選択を反映して親へ通知する。
///
/// `TrackPopupMenu(TPM_RETURNCMD)` は選択 ID を同期で返し `WM_COMMAND` を自動送出しない
/// （`menu_builder` 参照）。ここで自前に `CBN_SELCHANGE` を組み立てて親へ送り、システム
/// COMBOBOX と同じ経路でナビゲートさせる。
unsafe fn open_dropdown(state: &DriveBarState, window: HWND) {
    unsafe {
        let drives = state.drives.borrow().clone();
        if drives.is_empty() {
            return;
        }
        let Ok(mut builder) = MenuBuilder::new_popup() else {
            return;
        };
        if let Some(style) = state.menu_style.get() {
            builder = builder.with_style(style);
        }
        let selected = state.selected.get();
        // 各ドライブの空き容量を併記する（#881）。問い合わせは背景スレッドへ出し、上限時間だけ
        // 待って間に合ったぶんを使う（`capacity` のモジュールコメント参照。実機のマップネット
        // ワークドライブはコールドで 5.8 秒かかり、同期で回すとここでアプリが固まる）。
        let caps = capacity::probe(&drives, &state.capacities, capacity::PROBE_BUDGET);
        let labels: Vec<String> = drives
            .iter()
            .map(|d| capacity::menu_item_text(d, capacity::capacity_text(&caps, d).as_deref()))
            .collect();

        // 項目 ID は 0 を「キャンセル」に使うため 1 始まり。
        for (i, label) in labels.iter().enumerate() {
            builder = builder.add_check_item(i + 1, label, selected == Some(i), true);
        }
        let mut rc = RECT::default();
        let _ = GetClientRect(window, &mut rc);
        let mut pt = POINT {
            x: rc.left,
            y: rc.bottom,
        };
        let _ = ClientToScreen(window, &mut pt);

        // ポップアップはモーダルループなので、開くのは `popup_host` へ通す（#1725）。ここは
        // `WindowState` を一切持たない経路（バー自身の状態しか触らない）。
        let cmd = crate::presentation::windows::window_state::popup_host::open(
            builder,
            window,
            (pt.x, pt.y),
        );

        if cmd == 0 {
            return; // キャンセル
        }
        choose_drive(state, window, cmd - 1);
    }
}

/// `index` のドライブを選び、親へ通知してそのドライブルートへ移動させる。
///
/// ドロップダウンからの選択と、支援技術からの実行（[`accessible`](super::accessible)）の
/// 共通の出口。
///
/// 明示的に項目が選ばれた以上、選択が同じでも必ず親へ通知する。選択は現在パスのドライブへ
/// 追随する（#972）ため、`C:\Windows` から `C:` を選ぶ操作は「同じ選択」になるが、ユーザーの
/// 意図はドライブ直下へ戻ること。ここで早期 return するとその導線が無反応になる。再描画だけは
/// 選択が変わったときに限る。
pub(crate) unsafe fn choose_drive(state: &DriveBarState, window: HWND, index: usize) {
    if state.selected.get() != Some(index) {
        state.selected.set(Some(index));
        invalidate(window);
    }
    unsafe { notify_parent(window) };
}

/// システム COMBOBOX と同じ `WM_COMMAND(id, CBN_SELCHANGE)` を親へ送る。
unsafe fn notify_parent(window: HWND) {
    unsafe {
        let Ok(parent) = GetParent(window) else {
            return;
        };
        let id = GetDlgCtrlID(window) as u32 & 0xFFFF;
        let wparam = ((CBN_SELCHANGE as usize) << 16) | id as usize;
        SendMessageW(
            parent,
            WM_COMMAND,
            Some(WPARAM(wparam)),
            Some(LPARAM(window.0 as isize)),
        );
    }
}
