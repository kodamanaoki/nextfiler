use crate::presentation::dialogs::dialog_helper::DialogHelper;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};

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

        match message {
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as i32;
                return state.on_command(window, id);
            }
            WM_CLOSE => {
                return state.on_close(window);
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
