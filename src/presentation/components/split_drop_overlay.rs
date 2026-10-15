//! タブを一覧の右端へ運んでいる間（#1497）、新しいペインが現れる範囲を示す半透明の目印。
//!
//! 一覧・ホームビューの子窓の**上**に重ねる必要があるので、親（メインウィンドウ）の
//! `WM_PAINT` では描けない（子が覆う）。所有者付きの `WS_POPUP` を `WS_EX_LAYERED` で
//! 透かし、`WS_EX_TRANSPARENT` ＋ `HTTRANSPARENT` でマウスを奪わない。
//!
//! **窓はスレッドに 1 つだけで、出し入れは [`show`] / [`hide`] の自由関数。** 消す側は
//! タブバーのドラッグが終わる全経路（`event_handler::abandon_cross_drag`）で、そこには
//! 親が `&mut WindowState` を借りている最中に呼ばれる経路（`TabControl::forget_press`）が
//! ある。`WindowState` に窓を持たせると消すために親へ `SendMessage` することになり、
//! 排他参照が重なる。ここは `WindowState` を一切見ない。
//!
//! ハイコントラストでは塗らず、外周の枠だけを `COLOR_HIGHLIGHT` 相当で描く（色ではなく形で
//! 区別する。内側はカラーキーで抜く）。

use std::cell::Cell;
use std::sync::Once;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GW_OWNER, GetClientRect, GetWindow,
    HTTRANSPARENT, IsWindow, LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA, LWA_COLORKEY,
    RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetLayeredWindowAttributes,
    SetWindowPos, ShowWindow, WM_DESTROY, WM_NCHITTEST, WM_PAINT, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

use crate::presentation::theme::Theme;

static CLASS_ONCE: Once = Once::new();
const CLASS_NAME: windows::core::PCWSTR = w!("NextFilerSplitDropOverlay");

/// 通常時の不透明度（0..=255）。下の一覧が読める程度に透かす。
const FILL_ALPHA: u8 = 0x50;
/// ハイコントラストの枠の太さ（96 DPI 基準）。
const HC_FRAME_WIDTH: i32 = 3;
/// ハイコントラストで内側を抜くカラーキー。枠の色（`COLOR_HIGHLIGHT`）と一致すると枠まで
/// 抜けるので、[`colors_for`] は一致したら 1 だけずらす。
const COLOR_KEY: COLORREF = COLORREF(0x00FF00FF);

/// 描画に使う色。`WM_PAINT` は `WindowState` を見ないので、[`show`] がここへ控える。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Look {
    /// 通常時は塗り色、ハイコントラストでは枠の色。
    color: COLORREF,
    /// `Some(px)` ならハイコントラスト（枠だけ）。
    frame: Option<i32>,
}

thread_local! {
    static OVERLAY: Cell<Option<HWND>> = const { Cell::new(None) };
    static LOOK: Cell<Look> = const {
        Cell::new(Look {
            color: COLORREF(0),
            frame: None,
        })
    };
}

/// テーマから目印の見た目を決める。
fn look_for(theme: &Theme) -> Look {
    let colors = theme.colors();
    if colors.high_contrast {
        let mut color = colors.accent_fill_default;
        if color == COLOR_KEY {
            color = COLORREF(COLOR_KEY.0 ^ 1);
        }
        Look {
            color,
            frame: Some(theme.scale(HC_FRAME_WIDTH).max(1)),
        }
    } else {
        Look {
            color: colors.accent_fill_default,
            frame: None,
        }
    }
}

/// `owner` の上、スクリーン座標 `rect` に目印を出す（既に出ていれば動かすだけ）。
pub fn show(owner: HWND, rect: RECT, theme: &Theme) {
    if owner.0.is_null() || rect.right <= rect.left || rect.bottom <= rect.top {
        hide();
        return;
    }
    let look = look_for(theme);
    let changed = LOOK.with(|cell| cell.replace(look)) != look;
    let Some(hwnd) = ensure_window(owner) else {
        return;
    };
    unsafe {
        let (key, alpha, flags) = match look.frame {
            Some(_) => (COLOR_KEY, 255, LWA_COLORKEY | LWA_ALPHA),
            None => (COLORREF(0), FILL_ALPHA, LWA_ALPHA),
        };
        let _ =
            SetLayeredWindowAttributes(hwnd, key, alpha, LAYERED_WINDOW_ATTRIBUTES_FLAGS(flags.0));
        let _ = SetWindowPos(
            hwnd,
            None,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        if changed {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

/// 目印を消す。出ていなければ何もしない。**`WindowState` を借りている最中から呼んでよい。**
pub fn hide() {
    if let Some(hwnd) = OVERLAY.with(Cell::get)
        && unsafe { IsWindow(Some(hwnd)) }.as_bool()
    {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

/// 所有者が `owner` の窓を返す。無ければ（初回・所有者が破棄されて道連れになった・別の
/// メインウィンドウだった）作り直す。
fn ensure_window(owner: HWND) -> Option<HWND> {
    if let Some(hwnd) = OVERLAY.with(Cell::get) {
        if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            if unsafe { GetWindow(hwnd, GW_OWNER) }.ok() == Some(owner) {
                return Some(hwnd);
            }
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        OVERLAY.with(|cell| cell.set(None));
    }
    let hinstance = unsafe { GetModuleHandleW(None) }.ok()?;
    CLASS_ONCE.call_once(|| {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }
    });
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            CLASS_NAME,
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            Some(owner),
            None,
            Some(hinstance.into()),
            None,
        )
    }
    .ok()?;
    OVERLAY.with(|cell| cell.set(Some(hwnd)));
    Some(hwnd)
}

extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        // マウスを奪わない。下の一覧へ素通しする。
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_PAINT => {
            unsafe { paint(hwnd) };
            LRESULT(0)
        }
        // 所有者（メインウィンドウ）の破棄で道連れになったら控えを捨てる。残すと、同じ HWND
        // 値が別の窓に再利用されたとき `hide` がその窓を隠しうる。
        WM_DESTROY => {
            OVERLAY.with(|cell| {
                if cell.get() == Some(hwnd) {
                    cell.set(None);
                }
            });
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe fn paint(hwnd: HWND) {
    let look = LOOK.with(Cell::get);
    let mut ps = PAINTSTRUCT::default();
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
        let fill = CreateSolidBrush(look.color);
        FillRect(hdc, &rc, fill);
        if let Some(frame) = look.frame {
            let inner = RECT {
                left: rc.left + frame,
                top: rc.top + frame,
                right: rc.right - frame,
                bottom: rc.bottom - frame,
            };
            if inner.right > inner.left && inner.bottom > inner.top {
                let key = CreateSolidBrush(COLOR_KEY);
                FillRect(hdc, &inner, key);
                let _ = DeleteObject(key.into());
            }
        }
        let _ = DeleteObject(fill.into());
        let _ = EndPaint(hwnd, &ps);
    }
}
