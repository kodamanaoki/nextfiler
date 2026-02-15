use crate::presentation::constants::layout;
use crate::presentation::windows::main_window_layout::MainWindowLayout;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, COLOR_WINDOW, EndPaint, FillRect, HBRUSH, PAINTSTRUCT,
};
use windows::Win32::UI::WindowsAndMessaging::{MINMAXINFO, WM_GETMINMAXINFO, WM_PAINT, WM_SIZE};

/// # Safety
///
/// This function is unsafe because it handles Win32 layout messages and performs window coordinate operations.
pub unsafe fn handle(
    hwnd: HWND,
    msg: u32,
    _wparam: WPARAM,
    lparam: LPARAM,
    state_ptr: *mut WindowState,
) -> Option<LRESULT> {
    match msg {
        WM_SIZE => {
            // The `state` variable is not defined in this scope.
            // Assuming the intention is to pass the dereferenced `state_ptr`
            // and that the `MainWindowLayout::layout` function now handles the null check internally
            // or that `state_ptr` is guaranteed to be valid at this point.
            // The `unsafe` block is still required for dereferencing `state_ptr`.
            unsafe {
                MainWindowLayout::layout(
                    hwnd,
                    &mut *state_ptr,
                    (lparam.0 & 0xFFFF) as i32,
                    ((lparam.0 >> 16) & 0xFFFF) as i32,
                );
            }
            Some(LRESULT(0))
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let brush = HBRUSH((COLOR_WINDOW.0 + 1) as isize as *mut _);
            let _ = unsafe { FillRect(hdc, &ps.rcPaint, brush) };
            let _ = unsafe { EndPaint(hwnd, &ps) };
            Some(LRESULT(0))
        }
        WM_GETMINMAXINFO => {
            let minmax = lparam.0 as *mut MINMAXINFO;
            if !minmax.is_null() {
                unsafe {
                    (*minmax).ptMinTrackSize.x = layout::MIN_WINDOW_WIDTH;
                    (*minmax).ptMinTrackSize.y = layout::MIN_WINDOW_HEIGHT;
                }
            }
            Some(LRESULT(0))
        }
        _ => None,
    }
}
