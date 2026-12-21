//! A date-time input field (#996).
//!
//! A replacement for `SysDateTimePick32`. The OS DTP has no dark theme at all (there is no
//! `DarkMode_*` theme class, it does not send `WM_CTLCOLOR*` to its parent, and it does not
//! support `NM_CUSTOMDRAW`), so the common route of #903 could not darken it. Subclassing the
//! DTP and stealing only `WM_PAINT` would lose the highlight, because there is no public API to
//! learn which field is selected.
//!
//! So we provide a child window that holds the value, the format and the selected field itself
//! and draws with the colors of `dialog_theme`. It keeps the DTP operations — moving between
//! fields (←→), incrementing and decrementing (↑↓, the wheel, the spin button), digit entry and
//! click selection — and can follow light and dark (and, in the future, #905's high contrast).
//!
//! The state is referenced through a raw pointer to a `Box<FieldState>` placed in
//! `GWLP_USERDATA`, the same as `tab_control` / `breadcrumb_bar`. Ownership differs from those,
//! however: the box is released to the window with `Box::into_raw`, and freed and the pointer
//! cleared at `WM_NCDESTROY` (there the wrapper struct keeps holding the `Box` and `Drop` only
//! detaches the pointer). What they share is that the pointer is cleared before the free, so
//! that messages arriving after destruction do not touch freed memory (the same reason as
//! #997).

use crate::presentation::components::specs::DateTimeFieldOperation;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, SYSTEMTIME, WPARAM};
use windows::Win32::Graphics::Gdi::{HBRUSH, HFONT, InvalidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_RIGHT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DLGC_WANTARROWS, DLGC_WANTCHARS, DefWindowProcW, GWLP_USERDATA,
    GetWindowLongPtrW, HMENU, IDC_IBEAM, LoadCursorW, RegisterClassExW, SWP_NOZORDER, SendMessageW,
    SetWindowLongPtrW, SetWindowPos, WINDOW_EX_STYLE, WM_CAPTURECHANGED, WM_CHAR, WM_ENABLE,
    WM_ERASEBKGND, WM_GETDLGCODE, WM_GETFONT, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT, WM_SETFOCUS, WM_SETFONT, WNDCLASSEXW,
    WS_CHILD, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::w;

pub(crate) mod model;
mod renderer;
mod state;

use model::DateTimeParts;
use state::FieldState;

/// The default format. It is used for drawing until `set_format` arrives.
const DEFAULT_FORMAT: &str = "yyyy-MM-dd HH:mm:ss";

const CLASS_NAME: windows::core::PCWSTR = w!("NextFilerDateTimeField");

/// A self-drawn date-time input field.
pub struct DateTimeField {
    handle: HWND,
}

impl DateTimeField {
    pub fn new(
        parent: HWND,
        id: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> Result<Self, windows::core::Error> {
        unsafe {
            let h_instance = GetModuleHandleW(None)?;
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_DBLCLKS,
                lpfnWndProc: Some(Self::wnd_proc),
                hInstance: h_instance.into(),
                hCursor: LoadCursorW(None, IDC_IBEAM)?,
                // The background is painted in WM_PAINT, so no brush is given.
                hbrBackground: HBRUSH(std::ptr::null_mut()),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            RegisterClassExW(&wc); // Ignore the already-registered error (creation of the second and later fields)

            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS_NAME,
                None,
                WS_CHILD | WS_VISIBLE | WS_TABSTOP,
                x,
                y,
                width,
                height,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                Some(h_instance.into()),
                None,
            )?;

            let state = Box::new(FieldState::new(DEFAULT_FORMAT));
            SetWindowLongPtrW(handle, GWLP_USERDATA, Box::into_raw(state) as isize);

            Ok(Self { handle })
        }
    }

    /// Accesses the state. `None` after the window is destroyed.
    fn with_state<R>(&self, f: impl FnOnce(&mut FieldState) -> R) -> Option<R> {
        unsafe {
            let ptr = GetWindowLongPtrW(self.handle, GWLP_USERDATA) as *mut FieldState;
            if ptr.is_null() {
                return None;
            }
            Some(f(&mut *ptr))
        }
    }

    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe {
            let ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut FieldState;
            if ptr.is_null() {
                return DefWindowProcW(window, message, wparam, lparam);
            }
            if message == WM_NCDESTROY {
                // Detach the raw pointer first, then free it. Later messages pass straight through.
                SetWindowLongPtrW(window, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
                return DefWindowProcW(window, message, wparam, lparam);
            }
            let state = &mut *ptr;

            match message {
                WM_ERASEBKGND => LRESULT(1),
                WM_PAINT => renderer::paint(window, state),
                // This control uses ←→↑↓ and the digits. TAB / ENTER / ESC are left to the
                // dialog manager (DLGC_WANTALLKEYS is not returned).
                WM_GETDLGCODE => LRESULT((DLGC_WANTARROWS | DLGC_WANTCHARS) as isize),
                WM_SETFOCUS => {
                    state.focused = true;
                    state.editor.reset_typing();
                    redraw(window);
                    LRESULT(0)
                }
                WM_KILLFOCUS => {
                    state.focused = false;
                    state.editor.reset_typing();
                    state.wheel.reset();
                    redraw(window);
                    LRESULT(0)
                }
                WM_ENABLE => {
                    state.enabled = wparam.0 != 0;
                    redraw(window);
                    LRESULT(0)
                }
                WM_SETFONT => {
                    state.font = HFONT(wparam.0 as *mut _);
                    if lparam.0 != 0 {
                        redraw(window);
                    }
                    LRESULT(0)
                }
                WM_GETFONT => LRESULT(state.font.0 as isize),
                WM_KEYDOWN => on_key_down(window, state, wparam),
                WM_CHAR => on_char(window, state, wparam),
                WM_LBUTTONDOWN => on_lbutton_down(window, state, lparam),
                WM_LBUTTONUP => on_lbutton_up(window, state),
                // If the capture is taken away elsewhere, WM_LBUTTONUP never arrives. Release
                // here too, so that the pressed display does not stay stuck.
                WM_CAPTURECHANGED => {
                    if state.spin_pressed.take().is_some() {
                        redraw(window);
                    }
                    LRESULT(0)
                }
                WM_MOUSEWHEEL => on_mouse_wheel(window, state, wparam),
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }
}

fn redraw(window: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(window), None, false);
    }
}

fn on_key_down(window: HWND, state: &mut FieldState, wparam: WPARAM) -> LRESULT {
    if !state.enabled {
        return LRESULT(0);
    }
    let key = wparam.0 as u16;
    let changed = match key {
        k if k == VK_LEFT.0 => state.editor.move_selection(-1),
        k if k == VK_RIGHT.0 => state.editor.move_selection(1),
        k if k == VK_UP.0 => state.editor.step(1),
        k if k == VK_DOWN.0 => state.editor.step(-1),
        k if k == VK_HOME.0 => state.editor.jump_to_bound(false),
        k if k == VK_END.0 => state.editor.jump_to_bound(true),
        _ => return LRESULT(0),
    };
    if changed {
        redraw(window);
    }
    LRESULT(0)
}

fn on_char(window: HWND, state: &mut FieldState, wparam: WPARAM) -> LRESULT {
    if !state.enabled {
        return LRESULT(0);
    }
    let c = wparam.0 as u32;
    if let Some(digit) = char::from_u32(c).and_then(|c| c.to_digit(10))
        && state.editor.type_digit(digit as u8)
    {
        redraw(window);
    }
    LRESULT(0)
}

fn on_lbutton_down(window: HWND, state: &mut FieldState, lparam: LPARAM) -> LRESULT {
    unsafe {
        let _ = SetFocus(Some(window));
    }
    if !state.enabled {
        return LRESULT(0);
    }
    let (x, y) = point_of(lparam);
    let layout = renderer::compute(window, state);

    if layout.hits_spin(x, y) {
        let middle = (layout.spin.top + layout.spin.bottom) / 2;
        let direction = if y < middle { 1 } else { -1 };
        state.spin_pressed = Some(direction);
        state.editor.step(direction);
        unsafe {
            SetCapture(window);
        }
        redraw(window);
        return LRESULT(0);
    }

    if let Some(index) = layout.segment_at(x, y)
        && state.editor.select_index(index)
    {
        redraw(window);
    }
    LRESULT(0)
}

fn on_lbutton_up(window: HWND, state: &mut FieldState) -> LRESULT {
    if state.spin_pressed.take().is_some() {
        unsafe {
            let _ = ReleaseCapture();
        }
        redraw(window);
    }
    LRESULT(0)
}

fn on_mouse_wheel(window: HWND, state: &mut FieldState, wparam: WPARAM) -> LRESULT {
    if !state.enabled {
        return LRESULT(0);
    }
    let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
    // delta is not necessarily ±WHEEL_DELTA, so move only once a full step has accumulated.
    let steps = state.wheel.accumulate(delta);
    if steps != 0 && state.editor.step(steps) {
        redraw(window);
    }
    LRESULT(0)
}

fn point_of(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

impl DateTimeFieldOperation for DateTimeField {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn set_focus(&self) {
        unsafe {
            let _ = SetFocus(Some(self.handle));
        }
    }

    fn invalidate(&self) {
        redraw(self.handle);
    }

    fn resize(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = SetWindowPos(self.handle, None, x, y, width, height, SWP_NOZORDER);
        }
        redraw(self.handle);
    }

    fn set_format(&self, format: &str) {
        self.with_state(|s| s.editor.set_format(format));
        redraw(self.handle);
    }

    fn set_system_time(&self, st: SYSTEMTIME) {
        self.with_state(|s| s.editor.set_parts(DateTimeParts::from_system_time(st)));
        redraw(self.handle);
    }

    fn get_system_time(&self) -> Option<SYSTEMTIME> {
        self.with_state(|s| s.editor.parts().to_system_time())
    }

    fn apply_font(&self, font: HFONT) {
        unsafe {
            SendMessageW(
                self.handle,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
    }
}
