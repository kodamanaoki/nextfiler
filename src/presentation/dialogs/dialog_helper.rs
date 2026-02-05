use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, DestroyWindow, DispatchMessageW, GetMessageW, GetWindowRect, IsWindow, MSG,
    SendMessageW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_KEYDOWN, WM_SETFONT,
};

pub struct DialogHelper;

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
            let _ = SetFocus(Some(parent));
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
}
