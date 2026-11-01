//! The candidate list of subfolder completion, shown right below an input field (EDIT) (#2317).
//!
//! The address bar's completion (#1377) uses a COMBOBOX drop-down as is, but the input field of
//! the move-destination / destination dialogs is an EDIT, so this module owns the window that
//! lists the candidates. Its content is a single LISTBOX, and it holds no state (what is listed
//! and which one is selected) — the order and the selection are decided by
//! [`PathCompletionSession`](crate::presentation::components::path_completion_session::PathCompletionSession),
//! and this module only mirrors the result onto the screen.
//!
//! # It does not take focus
//!
//! The input field keeps receiving keystrokes. The window does not activate, thanks to
//! `WS_EX_NOACTIVATE` (plus `MA_NOACTIVATE` for `WM_MOUSEACTIVATE`), and a click on the LISTBOX is
//! not passed to the default handling (which would move focus to the LISTBOX); instead the clicked
//! row is reported to the owning dialog with [`WM_NF_PATH_COMPLETION_PICK`]. Focus never leaves
//! the input field, so it does not collide with the rule that the input field's `WM_KILLFOCUS`
//! closes the candidates.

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
    GetWindowRect, HWND_TOP, IsWindow, LB_ADDSTRING, LB_GETITEMHEIGHT, LB_ITEMFROMPOINT,
    LB_RESETCONTENT, LB_SETCURSEL, LBS_NOINTEGRALHEIGHT, MA_NOACTIVATE, MoveWindow, RegisterClassW,
    SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SendMessageW, SetWindowPos, ShowWindow,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CTLCOLORLISTBOX, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_MOUSEACTIVATE, WM_NCDESTROY, WM_SETFONT, WM_SETREDRAW, WNDCLASSW, WS_BORDER, WS_CHILD,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

/// A candidate row was clicked (popup → owning dialog, synchronous). `WPARAM` is the row number.
///
/// The value means something only within the owning dialog's class (the `WM_APP` band is a
/// per-window namespace). It is placed next to the value used to forward the enumeration result
/// (`WM_NF_PATH_COMPLETION_LISTING`).
pub const WM_NF_PATH_COMPLETION_PICK: u32 = WM_APP + 0x2318;

/// The upper limit of rows shown at a time. The rest is seen by scrolling the LISTBOX.
const VISIBLE_ROWS: usize = 10;

const POPUP_CLASS: PCWSTR = w!("NextFilerPathCompletionPopup");
static POPUP_CLASS_ONCE: Once = Once::new();
const LIST_SUBCLASS_ID: usize = 0x2317;

/// The candidate list window. It remembers the owner (the dialog) and the anchor input field, and
/// creates the window the first time it is shown.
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

    /// Re-lists the candidates and shows them right below the input field (above it if they do
    /// not fit).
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
        // Add 1px on each side for the outer border (`WS_BORDER`).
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

    /// Changes only the selected row (if it is not visible, the LISTBOX scrolls it into view).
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

    fn select_row(&self, index: Option<usize>) {
        // `LB_SETCURSEL` sends no notification (`LBN_SELCHANGE` comes only from user actions).
        let wparam = index.unwrap_or(usize::MAX);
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
        // Bake in the same colors as the dialog (in dark mode, the LISTBOX's background, border and
        // scroll bar). The popup is not a child of the dialog, so the dialog side's distribution
        // (`WM_CREATE`) does not reach it.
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

/// Places a height of `height` right below the anchor rectangle `anchor` (screen coordinates). If
/// it would cross the bottom edge of the work area, it goes above (and if it does not fit above
/// either, whichever side overflows less).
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
        // The LISTBOX's `WM_CTLCOLORLISTBOX` comes to its parent, i.e. this window. Paint it by the
        // same decision as the dialog.
        WM_CTLCOLORLISTBOX => dialog_theme::on_ctl_color(window, message, wparam, lparam)
            .unwrap_or_else(|| unsafe { DefWindowProcW(window, message, wparam, lparam) }),
        WM_NCDESTROY => {
            dialog_theme::release(window);
            unsafe { DefWindowProcW(window, message, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// Reports a click on the LISTBOX to the owner without moving focus. `ref_data` is the owner's
/// HWND.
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
            // In `LB_ITEMFROMPOINT` the low word is the row number; a non-zero high word means
            // outside the rows.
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

    /// If it fits, right below the input field; if it does not fit below, above; if it fits
    /// neither, the side that overflows less.
    #[test]
    fn the_list_goes_below_the_edit_unless_it_does_not_fit() {
        let work = rect(0, 0, 1000, 800);
        assert_eq!(place(rect(10, 100, 300, 124), 200, work), (10, 124));
        assert_eq!(place(rect(10, 700, 300, 724), 200, work), (10, 500));
        // Overflows 124 below / 860 above → below.
        assert_eq!(place(rect(10, 20, 300, 44), 880, work), (10, 44));
    }
}
