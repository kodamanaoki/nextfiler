//! A semi-transparent marker that shows the range where a new pane will appear, while a tab is
//! being carried to the right edge of the list (#1497).
//!
//! It must be overlaid **on top of** the child windows of the list and the home view, so it
//! cannot be drawn in the parent's (the main window's) `WM_PAINT` (the children cover it). An
//! owned `WS_POPUP` is made see-through with `WS_EX_LAYERED`, and it does not steal the mouse
//! thanks to `WS_EX_TRANSPARENT` + `HTTRANSPARENT`.
//!
//! **There is only one window per thread, and showing and hiding it are the free functions
//! [`show`] / [`hide`].** The hiding side is every route on which a tab-bar drag ends
//! (`event_handler::abandon_cross_drag`), and among them is a route that is called while the
//! parent has `&mut WindowState` borrowed (`TabControl::forget_press`). If the window were held
//! by `WindowState`, hiding it would require a `SendMessage` to the parent, and the exclusive
//! references would overlap. This module never looks at `WindowState`.
//!
//! In high contrast it does not fill, and draws only the outer frame in the equivalent of
//! `COLOR_HIGHLIGHT` (distinguishing by shape rather than color. The inside is cut out with a
//! color key).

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

/// The opacity in the normal state (0..=255). Made see-through enough that the list underneath
/// can be read.
const FILL_ALPHA: u8 = 0x50;
/// The frame thickness in high contrast (at the 96 DPI baseline).
const HC_FRAME_WIDTH: i32 = 3;
/// The color key that cuts out the inside in high contrast. If it matched the frame color
/// (`COLOR_HIGHLIGHT`), the frame would be cut out too, so [`colors_for`] shifts it by 1 when
/// they match.
const COLOR_KEY: COLORREF = COLORREF(0x00FF00FF);

/// The colors used for drawing. `WM_PAINT` does not look at `WindowState`, so [`show`] stores
/// them here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Look {
    /// The fill color in the normal state, the frame color in high contrast.
    color: COLORREF,
    /// If `Some(px)`, high contrast (the frame only).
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

/// Decides the look of the marker from the theme.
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

/// Shows the marker above `owner` at screen coordinates `rect` (if already shown, it is merely
/// moved).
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

/// Hides the marker. Does nothing if it is not shown. **May be called while `WindowState` is
/// borrowed.**
pub fn hide() {
    if let Some(hwnd) = OVERLAY.with(Cell::get)
        && unsafe { IsWindow(Some(hwnd)) }.as_bool()
    {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

/// Returns the window whose owner is `owner`. If there is none (the first time, the owner was
/// destroyed and it was taken down with it, or it belonged to a different main window), it is
/// recreated.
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
        // Does not steal the mouse. It passes straight through to the list underneath.
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_PAINT => {
            unsafe { paint(hwnd) };
            LRESULT(0)
        }
        // If it is taken down with the destruction of the owner (the main window), discard the
        // stored handle. If it were left, `hide` could hide a different window when the same
        // HWND value is reused for it.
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
