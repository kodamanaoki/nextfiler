use crate::presentation::dialogs::dialog_helper::DialogHelper;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};

const WM_DPICHANGED: u32 = 0x02E0;

pub trait DialogHandler: Sized {
    fn on_create(&mut self, _window: HWND) -> LRESULT {
        LRESULT(0)
    }
    fn on_command(&mut self, _window: HWND, _id: i32) -> LRESULT {
        LRESULT(0)
    }
    fn on_close(&mut self, _window: HWND) -> LRESULT {
        DialogHelper::restore_parent_and_close(_window);
        LRESULT(0)
    }
    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        LRESULT(0)
    }
    fn on_message(
        &mut self,
        _window: HWND,
        _message: u32,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        None
    }

    /// Returns true if the dialog is modal. If false, the state pointer
    /// in `GWLP_USERDATA` will be re-acquired and dropped automatically
    /// during `WM_DESTROY`.
    fn is_modal(&self) -> bool {
        true
    }

    fn on_dpi_changed(&mut self, _window: HWND, _new_dpi: u32, _suggested_rect: &RECT) -> LRESULT {
        LRESULT(0)
    }

    /// Returns the top y-coordinate of the button area.
    /// If `Some(y)` is returned, the area below y will be painted with
    /// `COLOR_BTNFACE` background and a separator line will be drawn at y.
    /// If `None` (default), no custom painting is performed.
    fn button_area_top(&self) -> Option<i32> {
        None
    }
}

/// # Safety
///
/// This function is intended to be used as a Win32 window procedure.
/// It assumes that `GWLP_USERDATA` contains a valid pointer to `RefCell<T>`,
/// where `T` implements `DialogHandler`. This pointer must have been
/// correctly initialized during `WM_CREATE`.
pub unsafe extern "system" fn dialog_wnd_proc<T: DialogHandler>(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, GWLP_USERDATA, GetWindowLongPtrW, WM_CLOSE, WM_COMMAND, WM_CREATE,
        WM_DESTROY,
    };

    if message == WM_CREATE {
        let state_ptr =
            DialogHelper::store_state_ptr(window, lparam) as *const std::cell::RefCell<T>;
        if let Some(state_ref) = unsafe { state_ptr.as_ref() }
            && let Ok(mut state) = state_ref.try_borrow_mut()
        {
            return state.on_create(window);
        }
        return LRESULT(-1);
    }

    // WM_CTLCOLORSTATIC: ラベル等の静的コントロールの背景をダイアログ背景色と統一する
    if message == windows::Win32::UI::WindowsAndMessaging::WM_CTLCOLORSTATIC {
        use windows::Win32::Graphics::Gdi::{
            COLOR_WINDOW, GetSysColorBrush, HDC, SetBkMode, TRANSPARENT,
        };
        let hdc = HDC(wparam.0 as *mut _);
        unsafe {
            let _ = SetBkMode(hdc, TRANSPARENT);
            return LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize);
        }
    }

    let state_ptr =
        unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const std::cell::RefCell<T>;
    if !state_ptr.is_null()
        && let Ok(mut state) = unsafe { (*state_ptr).try_borrow_mut() }
    {
        if let Some(res) = state.on_message(window, message, wparam, lparam) {
            return res;
        }

        if message == WM_DPICHANGED {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            let suggested = unsafe { &*(lparam.0 as *const RECT) };
            return state.on_dpi_changed(window, new_dpi, suggested);
        }

        match message {
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as i32;
                return state.on_command(window, id);
            }
            WM_CLOSE => {
                return state.on_close(window);
            }
            windows::Win32::UI::WindowsAndMessaging::WM_PAINT => {
                if let Some(area_top) = state.button_area_top() {
                    use windows::Win32::Foundation::{COLORREF, RECT};
                    use windows::Win32::Graphics::Gdi::{
                        BeginPaint, COLOR_BTNFACE, COLOR_BTNSHADOW, CreatePen, DeleteObject,
                        EndPaint, FillRect, GetSysColor, GetSysColorBrush, LineTo, MoveToEx,
                        PAINTSTRUCT, PS_SOLID, SelectObject,
                    };
                    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = unsafe { BeginPaint(window, &mut ps) };
                    let mut client_rect = RECT::default();
                    unsafe {
                        let _ = GetClientRect(window, &mut client_rect);
                    }

                    // ボタンエリアをCOLOR_BTNFACEで塗りつぶす
                    let button_rect = RECT {
                        left: client_rect.left,
                        top: area_top,
                        right: client_rect.right,
                        bottom: client_rect.bottom,
                    };
                    unsafe {
                        let _ = FillRect(hdc, &button_rect, GetSysColorBrush(COLOR_BTNFACE));
                    }

                    // 区切り線を描画する
                    let shadow_color = COLORREF(unsafe { GetSysColor(COLOR_BTNSHADOW) });
                    let pen = unsafe { CreatePen(PS_SOLID, 1, shadow_color) };
                    let old_pen = unsafe { SelectObject(hdc, pen.into()) };
                    unsafe {
                        let _ = MoveToEx(hdc, client_rect.left, area_top, None);
                        let _ = LineTo(hdc, client_rect.right, area_top);
                        SelectObject(hdc, old_pen);
                        let _ = DeleteObject(pen.into());
                    }

                    unsafe {
                        let _ = EndPaint(window, &ps);
                    };
                    return LRESULT(0);
                }
            }
            WM_DESTROY => {
                let res = state.on_destroy(window);
                let is_modal = state.is_modal();
                drop(state);
                if !is_modal {
                    unsafe {
                        let _ = Rc::from_raw(state_ptr as *mut std::cell::RefCell<T>);
                    }
                }
                return res;
            }
            _ => {}
        }
    }

    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}
