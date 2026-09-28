//! 入力欄（EDIT）の直下に出すサブフォルダー補完の候補リスト（#2317）。
//!
//! アドレスバーの補完（#1377）は COMBOBOX のドロップダウンをそのまま使うが、移動先・宛先
//! ダイアログの入力欄は EDIT なので、候補を並べる窓をここで持つ。中身は LISTBOX 1 枚で、
//! 状態（何を並べ・どれを選んでいるか）は持たない——並びと選択は
//! [`PathCompletionSession`](crate::presentation::components::path_completion_session::PathCompletionSession)
//! が決め、ここはその効果を画面へ写すだけ。
//!
//! # フォーカスを取らない
//!
//! 打鍵は入力欄が受け続ける。窓は `WS_EX_NOACTIVATE`（＋`WM_MOUSEACTIVATE` に
//! `MA_NOACTIVATE`）で活性化せず、LISTBOX のクリックは既定処理（フォーカスを LISTBOX へ移す）へ
//! 渡さずに、指した行を [`WM_NF_PATH_COMPLETION_PICK`] で持ち主のダイアログへ知らせる。
//! フォーカスが入力欄から動かないので、入力欄の `WM_KILLFOCUS` で候補を閉じる規則と衝突しない。

use crate::presentation::dialogs::dialog_theme;
use std::sync::Once;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HFONT, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GW_OWNER, GetClientRect, GetWindow,
    GetWindowRect, HWND_TOP, IsWindow, IsWindowVisible, LB_ADDSTRING, LB_GETITEMHEIGHT,
    LB_ITEMFROMPOINT, LB_RESETCONTENT, LB_SETCURSEL, LBS_NOINTEGRALHEIGHT, MA_NOACTIVATE,
    MoveWindow, RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SendMessageW,
    SetWindowPos, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CTLCOLORLISTBOX,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_NCDESTROY, WM_SETFONT, WM_SETREDRAW,
    WNDCLASSW, WS_BORDER, WS_CHILD, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
    WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

/// 候補の行がクリックされた（ポップアップ → 持ち主のダイアログ, 同期）。`WPARAM` は行番号。
///
/// 値は持ち主のダイアログのクラス内でだけ意味を持つ（`WM_APP` 帯は窓ごとの名前空間）。
/// 列挙結果の転送（`WM_NF_PATH_COMPLETION_LISTING`）と隣り合う値にしてある。
pub const WM_NF_PATH_COMPLETION_PICK: u32 = WM_APP + 0x2318;

/// 一度に見せる行数の上限。超えた分は LISTBOX のスクロールで見る。
const VISIBLE_ROWS: usize = 10;

const POPUP_CLASS: PCWSTR = w!("NextFilerPathCompletionPopup");
static POPUP_CLASS_ONCE: Once = Once::new();
const LIST_SUBCLASS_ID: usize = 0x2317;

/// 候補リストの窓。持ち主（ダイアログ）と基準の入力欄を覚え、初めて出すときに窓を作る。
pub struct CandidatePopup {
    owner: HWND,
    anchor: HWND,
    window: Option<HWND>,
    list: HWND,
}

impl CandidatePopup {
    pub fn new(owner: HWND, anchor: HWND) -> Self {
        Self {
            owner,
            anchor,
            window: None,
            list: HWND::default(),
        }
    }

    /// 候補を並べ直して入力欄の直下へ出す（入らなければ上へ）。
    pub fn show(&mut self, items: &[String], selected: Option<usize>, font: HFONT) {
        let Some(window) = self.ensure_window() else {
            return;
        };
        let list = self.list;
        unsafe {
            let _ = SendMessageW(list, WM_SETREDRAW, Some(WPARAM(0)), None);
            let _ = SendMessageW(list, WM_SETFONT, Some(WPARAM(font.0 as usize)), None);
            let _ = SendMessageW(list, LB_RESETCONTENT, None, None);
            for item in items {
                let wide: Vec<u16> = item.encode_utf16().chain(std::iter::once(0)).collect();
                let _ = SendMessageW(
                    list,
                    LB_ADDSTRING,
                    None,
                    Some(LPARAM(wide.as_ptr() as isize)),
                );
            }
            let _ = SendMessageW(list, WM_SETREDRAW, Some(WPARAM(1)), None);
        }
        self.select_row(selected);

        let row_h = unsafe { SendMessageW(list, LB_GETITEMHEIGHT, None, None) }.0 as i32;
        let mut anchor = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.anchor, &mut anchor);
        }
        // 外枠（`WS_BORDER`）の 1px ずつを足す。
        let height = row_h.max(1) * items.len().clamp(1, VISIBLE_ROWS) as i32 + 2;
        let (x, y) = place(anchor, height, work_area(self.anchor));
        unsafe {
            let _ = SetWindowPos(
                window,
                Some(HWND_TOP),
                x,
                y,
                anchor.right - anchor.left,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let mut client = RECT::default();
            let _ = GetClientRect(window, &mut client);
            let _ = MoveWindow(list, 0, 0, client.right, client.bottom, true);
        }
    }

    /// 選択行だけを変える（見えていなければ LISTBOX が行を見える位置まで送る）。
    pub fn select(&self, index: usize) {
        self.select_row(Some(index));
    }

    pub fn hide(&self) {
        if let Some(window) = self.window {
            unsafe {
                let _ = ShowWindow(window, SW_HIDE);
            }
        }
    }

    pub fn is_visible(&self) -> bool {
        self.window
            .is_some_and(|window| unsafe { IsWindowVisible(window) }.as_bool())
    }

    fn select_row(&self, index: Option<usize>) {
        // `LB_SETCURSEL` は通知を出さない（`LBN_SELCHANGE` は利用者の操作だけ）。
        let wparam = index.map_or(usize::MAX, |i| i);
        unsafe {
            let _ = SendMessageW(self.list, LB_SETCURSEL, Some(WPARAM(wparam)), None);
        }
    }

    fn ensure_window(&mut self) -> Option<HWND> {
        if let Some(window) = self.window
            && unsafe { IsWindow(Some(window)) }.as_bool()
        {
            return Some(window);
        }
        ensure_class_registered();
        let window = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                POPUP_CLASS,
                w!(""),
                WS_POPUP | WS_BORDER,
                0,
                0,
                0,
                0,
                Some(self.owner),
                None,
                None,
                None,
            )
        }
        .ok()?;
        let list = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("LISTBOX"),
                w!(""),
                WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(LBS_NOINTEGRALHEIGHT as u32),
                0,
                0,
                0,
                0,
                Some(window),
                None,
                None,
                None,
            )
        };
        let Ok(list) = list else {
            unsafe {
                let _ = DestroyWindow(window);
            }
            return None;
        };
        unsafe {
            let _ = SetWindowSubclass(
                list,
                Some(list_subclass_proc),
                LIST_SUBCLASS_ID,
                self.owner.0 as usize,
            );
        }
        // ダイアログと同じ配色（ダークなら LISTBOX の地・枠・スクロールバー）を焼き付ける。
        // ポップアップはダイアログの子ではないので、ダイアログ側の配布（`WM_CREATE`）は届かない。
        dialog_theme::apply_to_dialog(window);
        self.window = Some(window);
        self.list = list;
        Some(window)
    }
}

impl Drop for CandidatePopup {
    fn drop(&mut self) {
        if let Some(window) = self.window.take()
            && unsafe { IsWindow(Some(window)) }.as_bool()
        {
            unsafe {
                let _ = DestroyWindow(window);
            }
        }
    }
}

/// 基準の矩形 `anchor`（画面座標）の直下に高さ `height` を置く。作業領域の下端を越えるなら
/// 上に置く（上にも入らなければ、はみ出しの少ない方）。
fn place(anchor: RECT, height: i32, work: RECT) -> (i32, i32) {
    let below = anchor.bottom;
    if below + height <= work.bottom {
        return (anchor.left, below);
    }
    let above = anchor.top - height;
    if above >= work.top {
        return (anchor.left, above);
    }
    let overflow_below = below + height - work.bottom;
    let overflow_above = work.top - above;
    if overflow_below <= overflow_above {
        (anchor.left, below)
    } else {
        (anchor.left, above)
    }
}

fn work_area(window: HWND) -> RECT {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        let _ = GetMonitorInfoW(monitor, &mut info);
    }
    info.rcWork
}

fn ensure_class_registered() {
    POPUP_CLASS_ONCE.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(popup_wnd_proc),
            hInstance: instance.into(),
            lpszClassName: POPUP_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });
}

unsafe extern "system" fn popup_wnd_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // LISTBOX の `WM_CTLCOLORLISTBOX` は親＝この窓へ来る。ダイアログと同じ判定で塗る。
        WM_CTLCOLORLISTBOX => dialog_theme::on_ctl_color(window, message, wparam, lparam)
            .unwrap_or_else(|| unsafe { DefWindowProcW(window, message, wparam, lparam) }),
        WM_NCDESTROY => {
            dialog_theme::release(window);
            unsafe { DefWindowProcW(window, message, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// LISTBOX のクリックを、フォーカスを動かさずに持ち主へ知らせる。`ref_data` は持ち主の HWND。
unsafe extern "system" fn list_subclass_proc(
    list: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    ref_data: usize,
) -> LRESULT {
    match message {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            // `LB_ITEMFROMPOINT` は下位語が行番号、上位語が非 0 なら行の外。
            let hit = unsafe { SendMessageW(list, LB_ITEMFROMPOINT, None, Some(lparam)) }.0;
            if (hit >> 16) & 0xFFFF == 0 {
                let owner = HWND(ref_data as *mut std::ffi::c_void);
                let owner = if owner.0.is_null() {
                    unsafe { GetWindow(list, GW_OWNER) }.unwrap_or_default()
                } else {
                    owner
                };
                unsafe {
                    let _ = SendMessageW(
                        owner,
                        WM_NF_PATH_COMPLETION_PICK,
                        Some(WPARAM(hit as usize & 0xFFFF)),
                        None,
                    );
                }
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            unsafe {
                let _ = RemoveWindowSubclass(list, Some(list_subclass_proc), id);
            }
            unsafe { DefSubclassProc(list, message, wparam, lparam) }
        }
        _ => unsafe { DefSubclassProc(list, message, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    /// 入れば入力欄の直下、下に入らなければ上、どちらにも入らなければはみ出しの少ない方。
    #[test]
    fn the_list_goes_below_the_edit_unless_it_does_not_fit() {
        let work = rect(0, 0, 1000, 800);
        assert_eq!(place(rect(10, 100, 300, 124), 200, work), (10, 124));
        assert_eq!(place(rect(10, 700, 300, 724), 200, work), (10, 500));
        // 下へ 124 はみ出す／上へ 860 はみ出す → 下。
        assert_eq!(place(rect(10, 20, 300, 44), 880, work), (10, 44));
    }
}
