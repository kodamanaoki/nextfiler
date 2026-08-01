//! DriveBar（#832）のマウス・キーボード処理とドロップダウン。
//!
//! フィールドのクリック（または下矢印 / F4 / Space / Enter）でドライブ一覧の
//! ポップアップメニューを開く。項目が選ばれたら選択を更新し、システム COMBOBOX と同じ
//! `WM_COMMAND(id, CBN_SELCHANGE)` を親へ送って既存のナビゲーション経路（`control.rs`）へ
//! 合流する。表示同期（`select_drive_from_path` 等）はこの通知を送らない。

use super::capacity;
use super::state::DriveBarState;
use crate::infrastructure::drives_root_filesystem::with_fail_critical_errors;
use crate::presentation::components::menu_builder::MenuBuilder;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, InvalidateRect};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN, VK_F4, VK_RETURN, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CBN_SELCHANGE, DLGC_WANTARROWS, DLGC_WANTCHARS, DefWindowProcW, DestroyMenu, GetClientRect,
    GetDlgCtrlID, GetParent, SendMessageW, WM_COMMAND,
};

fn invalidate(window: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(window), None, false);
    }
}

/// WM_MOUSEMOVE ハンドラ。hover を立て、離脱通知を購読する。
pub(crate) unsafe fn handle_mouse_move(
    state: &DriveBarState,
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if !state.hovered.get() {
            state.hovered.set(true);
            invalidate(window);
            // hover の開始点で空き容量を取り直す（#881）。ツールチップは表示までに初期遅延が
            // あるため、ここで張り替えれば常に最新の値が出る。常時ポーリングは不要。
            capacity::refresh_tooltip(state, window);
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

/// WM_MOUSELEAVE ハンドラ。hover を消す。
pub(crate) unsafe fn handle_mouse_leave(state: &DriveBarState, window: HWND) -> LRESULT {
    if state.hovered.get() {
        state.hovered.set(false);
        invalidate(window);
    }
    state.tracking_mouse.set(false);
    LRESULT(0)
}

/// WM_LBUTTONDOWN ハンドラ。フォーカスを取り、ドロップダウンを開く。
pub(crate) unsafe fn handle_lbutton_down(state: &DriveBarState, window: HWND) -> LRESULT {
    unsafe {
        let _ = SetFocus(Some(window));
        open_dropdown(state, window);
        LRESULT(0)
    }
}

/// WM_GETDLGCODE ハンドラ。矢印・Space/Enter を自前処理すると宣言する。
pub(crate) fn handle_getdlgcode() -> LRESULT {
    LRESULT((DLGC_WANTARROWS | DLGC_WANTCHARS) as isize)
}

/// WM_KEYDOWN ハンドラ。下矢印 / F4 / Space / Enter でドロップダウンを開く。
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

/// WM_SETFOCUS ハンドラ。フォーカス枠を出す。
pub(crate) unsafe fn handle_set_focus(state: &DriveBarState, window: HWND) -> LRESULT {
    state.focused.set(true);
    invalidate(window);
    LRESULT(0)
}

/// WM_KILLFOCUS ハンドラ。フォーカス枠を消す。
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
        let selected = state.selected.get();
        // 各ドライブの空き容量を併記する（#881）。開いた時点で毎回取り直すので値は常に最新。
        // `list_drives()` は `GetLogicalDrives()` の全ドライブ（メディア無しの光学ドライブ・
        // 切断済みマップドライブを含む）を返すため、一括問い合わせはまとめて
        // `with_fail_critical_errors` で包む。包まないと「ディスクを挿入してください」
        // ダイアログが出たり、ドロップダウンが開くまで長時間ブロックする。
        let labels: Vec<String> = with_fail_critical_errors(|| {
            drives
                .iter()
                .map(|d| {
                    let cap = capacity::drive_capacity_text(d);
                    capacity::menu_item_text(d, cap.as_deref())
                })
                .collect()
        });

        // 項目 ID は 0 を「キャンセル」に使うため 1 始まり。
        for (i, label) in labels.iter().enumerate() {
            builder = builder.add_check_item(i + 1, label, selected == Some(i), true);
        }
        let menu = builder.h_menu;

        let mut rc = RECT::default();
        let _ = GetClientRect(window, &mut rc);
        let mut pt = POINT {
            x: rc.left,
            y: rc.bottom,
        };
        let _ = ClientToScreen(window, &mut pt);

        let cmd = builder.show_popup(window, pt.x, pt.y).unwrap_or(0);
        let _ = DestroyMenu(menu);

        if cmd == 0 {
            return; // キャンセル
        }
        let idx = cmd - 1;
        // 明示的に項目が選ばれた以上、選択が同じでも必ず親へ通知してドライブルートへ移動する。
        // 選択は現在パスのドライブへ追随する（#972）ため、`C:\Windows` から `C:` を選ぶ操作は
        // 「同じ選択」になるが、ユーザーの意図はドライブ直下へ戻ること。ここで早期 return すると
        // その導線が無反応になる。再描画だけは選択が変わったときに限る。
        if selected != Some(idx) {
            state.selected.set(Some(idx));
            invalidate(window);
        }
        notify_parent(window);
    }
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
