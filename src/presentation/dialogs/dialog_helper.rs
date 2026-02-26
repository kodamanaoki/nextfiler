use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, DestroyWindow, DispatchMessageW, GetMessageW, GetWindowRect, IsWindow, MSG,
    SendMessageW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_KEYDOWN, WM_SETFONT,
    WS_CHILD, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

pub struct DialogHelper;

pub struct WindowCreateParams<'a> {
    pub parent: HWND,
    pub class_name: PCWSTR,
    pub title: &'a str,
    pub width: i32,
    pub height: i32,
    pub style: WINDOW_STYLE,
    pub ex_style: WINDOW_EX_STYLE,
    pub wnd_proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    pub state_ptr: *mut core::ffi::c_void,
}

impl DialogHelper {
    /// 親ウィンドウの中央に配置するための座標を計算する
    pub fn center_in_parent(parent: HWND, width: i32, height: i32) -> (i32, i32) {
        let mut rect = RECT::default();
        unsafe {
            let _ = GetWindowRect(parent, &mut rect);
        }
        let p_width = rect.right - rect.left;
        let p_height = rect.bottom - rect.top;

        (
            rect.left + (p_width - width) / 2,
            rect.top + (p_height - height) / 2,
        )
    }

    /// ウィンドウのスタイルと拡張スタイルに基づいて、クライアント領域を確保するためのウィンドウサイズを計算する
    pub fn calculate_window_size(
        client_width: i32,
        client_height: i32,
        style: WINDOW_STYLE,
        ex_style: WINDOW_EX_STYLE,
    ) -> (i32, i32) {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: client_width,
            bottom: client_height,
        };
        unsafe {
            let _ = AdjustWindowRectEx(&mut rect, style, false, ex_style);
        }
        (rect.right - rect.left, rect.bottom - rect.top)
    }

    /// ダイアログウィンドウを登録して作成する
    pub fn register_and_create_window(params: WindowCreateParams) -> anyhow::Result<HWND> {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, IDC_ARROW, LoadCursorW, RegisterClassW, WNDCLASSW,
        };

        unsafe {
            let instance = GetModuleHandleW(None).map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-get-module-handle-failed",
                    message = e.to_string()
                ))
            })?;

            let wc = WNDCLASSW {
                hCursor: LoadCursorW(None, IDC_ARROW).map_err(|e| {
                    anyhow::anyhow!(crate::fl!(
                        "error-load-cursor-failed",
                        message = e.to_string()
                    ))
                })?,
                hInstance: instance.into(),
                lpszClassName: params.class_name,
                lpfnWndProc: Some(params.wnd_proc),
                hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(
                    (windows::Win32::Graphics::Gdi::COLOR_WINDOW.0 + 1) as *mut core::ffi::c_void,
                ),
                ..Default::default()
            };

            RegisterClassW(&wc);

            let (real_width, real_height) = Self::calculate_window_size(
                params.width,
                params.height,
                params.style,
                params.ex_style,
            );
            let (x, y) = Self::center_in_parent(params.parent, real_width, real_height);

            let title_wide: Vec<u16> = params
                .title
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();

            CreateWindowExW(
                params.ex_style,
                params.class_name,
                PCWSTR(title_wide.as_ptr()),
                params.style,
                x,
                y,
                real_width,
                real_height,
                Some(params.parent),
                None,
                Some(instance.into()),
                Some(params.state_ptr),
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-create-window-failed",
                    message = e.to_string()
                ))
            })
        }
    }

    /// 親ウィンドウの状態を復帰させてダイアログを閉じる
    pub fn restore_parent_and_close(window: HWND) {
        use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
        use windows::Win32::UI::WindowsAndMessaging::GetParent;

        unsafe {
            let parent = GetParent(window);
            if let Ok(p) = parent {
                let _ = EnableWindow(p, true);
                let _ = SetFocus(Some(p));
            }
            let _ = DestroyWindow(window);
        }
    }

    /// OK/Cancelボタンを作成する
    pub fn create_ok_cancel_buttons(
        window: HWND,
        ok_x: i32,
        ok_y: i32,
        cancel_x: i32,
        cancel_y: i32,
        h_font: HFONT,
    ) -> anyhow::Result<()> {
        use crate::presentation::constants::id;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{BS_DEFPUSHBUTTON, CreateWindowExW, HMENU};

        unsafe {
            let instance = GetModuleHandleW(None).map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-get-module-handle-failed",
                    message = e.to_string()
                ))
            })?;

            // OK Button
            let _ = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(windows::core::HSTRING::from(&crate::fl!("common-ok")).as_ptr()),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
                ok_x,
                ok_y,
                80,
                30,
                Some(window),
                Some(HMENU(id::ID_OK as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-failed-to-create",
                    name = crate::fl!("label-ok-button"),
                    message = e.to_string()
                ))
            })?;

            // Cancel Button
            let _ = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(windows::core::HSTRING::from(&crate::fl!("common-cancel")).as_ptr()),
                WS_CHILD | WS_VISIBLE,
                cancel_x,
                cancel_y,
                80,
                30,
                Some(window),
                Some(HMENU(id::ID_CANCEL as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-failed-to-create",
                    name = crate::fl!("label-cancel-button"),
                    message = e.to_string()
                ))
            })?;

            Self::apply_font_to_controls(window, &[id::ID_OK, id::ID_CANCEL], h_font);
        }
        Ok(())
    }

    /// WM_CREATE時に状態ポインタを保存する
    pub fn store_state_ptr(window: HWND, lparam: LPARAM) -> *const core::ffi::c_void {
        use windows::Win32::UI::WindowsAndMessaging::{
            CREATESTRUCTW, GWLP_USERDATA, SetWindowLongPtrW,
        };
        unsafe {
            let create_struct = lparam.0 as *mut CREATESTRUCTW;
            let state_ptr = (*create_struct).lpCreateParams;
            SetWindowLongPtrW(window, GWLP_USERDATA, state_ptr as isize);
            state_ptr
        }
    }

    /// ウィンドウから状態ポインタを取得する
    pub fn get_state_ptr<T>(window: HWND) -> *const std::cell::RefCell<T> {
        use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetWindowLongPtrW};
        unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) as *const std::cell::RefCell<T> }
    }

    /// モーダルメッセージループを実行する
    pub fn run_modal_loop(parent: HWND, handle: HWND) {
        unsafe {
            // 親ウィンドウを無効化
            let _ = EnableWindow(parent, false);

            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).into() {
                // ESCキーで閉じる
                if message.message == WM_KEYDOWN && message.wParam.0 == VK_ESCAPE.0 as usize {
                    let _ = DestroyWindow(handle);
                }

                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);

                // ウィンドウが破棄されたらループを抜ける
                if !IsWindow(Some(handle)).as_bool() {
                    break;
                }
            }

            // 親ウィンドウを再度有効化してフォーカスを戻す
            let _ = EnableWindow(parent, true);
        }
    }

    /// 指定したコントロールID群にフォントを適用する
    pub fn apply_font_to_controls(hwnd: HWND, ids: &[i32], h_font: HFONT) {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::GetDlgItem;

        for &id in ids {
            unsafe {
                if let Ok(ctrl) = GetDlgItem(Some(hwnd), id) {
                    let _ = SendMessageW(
                        ctrl,
                        WM_SETFONT,
                        Some(WPARAM(h_font.0 as usize)),
                        Some(LPARAM(1)),
                    );
                }
            }
        }
    }
    /// エラーメッセージボックスを表示する
    pub fn show_error_message(parent: HWND, title: &str, message: &str) {
        use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

        let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let msg_wide: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();

        unsafe {
            let _ = MessageBoxW(
                Some(parent),
                windows::core::PCWSTR(msg_wide.as_ptr()),
                windows::core::PCWSTR(title_wide.as_ptr()),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}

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
        if let Some(state_ref) = unsafe { state_ptr.as_ref() } {
            if let Ok(mut state) = state_ref.try_borrow_mut() {
                return state.on_create(window);
            }
        }
        return LRESULT(-1);
    }

    let state_ptr =
        unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const std::cell::RefCell<T>;
    if !state_ptr.is_null() {
        if let Ok(mut state) = unsafe { (*state_ptr).try_borrow_mut() } {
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
    }

    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

pub(crate) fn to_pcwstr(s: &str) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    v
}
