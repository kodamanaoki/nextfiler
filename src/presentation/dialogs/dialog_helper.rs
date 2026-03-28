use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::HiDpi::AdjustWindowRectExForDpi;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, DestroyWindow, DispatchMessageW, GetMessageW, GetWindowRect,
    IsDialogMessageW, IsWindow, MSG, STM_SETICON, SendMessageW, TranslateMessage, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_SETFONT, WS_CHILD, WS_VISIBLE,
};
use windows::core::PCWSTR;

const BUTTON_WIDTH: i32 = 96;
const BUTTON_HEIGHT: i32 = 30;
const BUTTON_GAP: i32 = 12;
const MARGIN_RIGHT: i32 = 12;

pub struct DialogHelper;

pub struct WindowCreateParams<'a> {
    pub parent: HWND,
    pub class_name: PCWSTR,
    pub title: &'a str,
    pub width: i32,
    pub height: i32,
    pub style: WINDOW_STYLE,
    pub ex_style: WINDOW_EX_STYLE,
    pub wnd_proc:
        unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> windows::Win32::Foundation::LRESULT,
    pub state_ptr: *mut core::ffi::c_void,
    /// DPIスケーリング対応のウィンドウサイズ計算に使用するDPI。
    /// 0の場合はDPI非対応の `AdjustWindowRectEx` を使用する（後方互換）。
    pub dpi: u32,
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

    /// ウィンドウのスタイルと拡張スタイルに基づいて、クライアント領域を確保するためのウィンドウサイズを計算する。
    /// `dpi` が 0 の場合は DPI 非対応の `AdjustWindowRectEx` を使用する。
    pub fn calculate_window_size(
        client_width: i32,
        client_height: i32,
        style: WINDOW_STYLE,
        ex_style: WINDOW_EX_STYLE,
        dpi: u32,
    ) -> (i32, i32) {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: client_width,
            bottom: client_height,
        };
        unsafe {
            if dpi > 0 {
                let _ = AdjustWindowRectExForDpi(&mut rect, style, false, ex_style, dpi);
            } else {
                let _ = AdjustWindowRectEx(&mut rect, style, false, ex_style);
            }
        }
        (rect.right - rect.left, rect.bottom - rect.top)
    }

    /// ダイアログウィンドウを登録して作成する
    pub fn register_and_create_window(params: WindowCreateParams) -> anyhow::Result<HWND> {
        use crate::utils::windows::to_pcwstr;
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
                params.dpi,
            );
            let (x, y) = Self::center_in_parent(params.parent, real_width, real_height);

            let title_wide = to_pcwstr(params.title);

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

    /// システムアイコンを表示するSTATICコントロールを作成する
    ///
    /// `icon_id` には `IDI_WARNING` / `IDI_QUESTION` 等のシステムアイコン識別子を渡す。
    /// コントロールはダイアログの左上（x=12, y=12 を dpi スケール済み）に配置される。
    /// アイコンサイズは `GetSystemMetricsForDpi(SM_CXICON, dpi)` に基づく。
    /// 戻り値は (コントロールHWND, アイコンサイズpx)。
    pub fn create_icon_control(
        window: HWND,
        icon_id: PCWSTR,
        dpi: u32,
    ) -> anyhow::Result<(HWND, i32)> {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::System::SystemServices::SS_ICON;
        use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
        use windows::Win32::UI::WindowsAndMessaging::{
            CopyImage, CreateWindowExW, HICON, IMAGE_ICON, LR_COPYDELETEORG, LR_SHARED, LoadImageW,
            SM_CXICON,
        };
        use windows::core::w;

        unsafe {
            let instance = GetModuleHandleW(None).map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-get-module-handle-failed",
                    message = e.to_string()
                ))
            })?;

            let icon_size = GetSystemMetricsForDpi(SM_CXICON, dpi);
            let pos = 12 * dpi as i32 / 96;
            log::debug!(
                "[create_icon_control] dpi={} icon_size(SM_CXICON)={} pos={}",
                dpi,
                icon_size,
                pos,
            );

            // LoadImageW でアイコンを現在のモニターの DPI に合わせた明示的なサイズで読み込む。
            // LoadIconW はシステム DPI（プライマリモニター）固定のサイズを返すため、
            // マルチモニター環境で DPI が異なるとアイコンサイズがレイアウトと一致しない。
            // LR_SHARED でシステムアイコンをロード（サイズはシステムデフォルト）
            let shared_handle =
                LoadImageW(None, icon_id, IMAGE_ICON, 0, 0, LR_SHARED).map_err(|e| {
                    anyhow::anyhow!(crate::fl!(
                        "error-load-icon-failed",
                        message = e.to_string()
                    ))
                })?;
            // CopyImage で指定サイズにリサイズ（LR_COPYDELETEORG で元ハンドルを解放）
            let icon_handle = CopyImage(
                shared_handle,
                IMAGE_ICON,
                icon_size,
                icon_size,
                LR_COPYDELETEORG,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-load-icon-failed",
                    message = e.to_string()
                ))
            })?;
            let hicon = HICON(icon_handle.0);

            let ctrl = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                PCWSTR::null(),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_ICON.0),
                pos,
                pos,
                icon_size,
                icon_size,
                Some(window),
                None,
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-create-window-failed",
                    message = e.to_string()
                ))
            })?;

            SendMessageW(ctrl, STM_SETICON, Some(WPARAM(hicon.0 as usize)), None);

            // ロードされたアイコンの実際のビットマップサイズを確認
            {
                use windows::Win32::Graphics::Gdi::{BITMAP, DeleteObject, GetObjectW};
                use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};
                let mut info = ICONINFO::default();
                if GetIconInfo(hicon, &mut info).is_ok() {
                    let mut bmp = BITMAP::default();
                    GetObjectW(
                        info.hbmMask.into(),
                        std::mem::size_of::<BITMAP>() as i32,
                        Some(&mut bmp as *mut _ as *mut _),
                    );
                    log::debug!(
                        "[create_icon_control] actual bitmap: {}x{} (requested {}x{})",
                        bmp.bmWidth,
                        bmp.bmHeight,
                        icon_size,
                        icon_size,
                    );
                    let _ = DeleteObject(info.hbmMask.into());
                    if !info.hbmColor.is_invalid() {
                        let _ = DeleteObject(info.hbmColor.into());
                    }
                }
            }

            Ok((ctrl, icon_size))
        }
    }

    /// ダイアログ幅とボタン数から右揃えのボタンX座標リストを計算する
    ///
    /// 戻り値は左端ボタンから順に各ボタンの左上X座標を格納したVec。
    /// ボタン幅・ギャップ・右マージンは `dpi` でスケーリングされる（96 を渡すとスケーリングなし）。
    pub fn calc_right_aligned_buttons(dialog_width: i32, button_count: i32, dpi: u32) -> Vec<i32> {
        let s = |v: i32| v * dpi as i32 / 96;
        (0..button_count)
            .map(|i| {
                let k = button_count - i; // 右端からの順位（1=最右）
                dialog_width - s(MARGIN_RIGHT) - k * s(BUTTON_WIDTH) - (k - 1) * s(BUTTON_GAP)
            })
            .collect()
    }

    /// OK/Cancelボタンを作成する
    ///
    /// ボタン幅・高さは `dpi` でスケーリングされる（96 を渡すとスケーリングなし）。
    pub fn create_ok_cancel_buttons(
        window: HWND,
        ok_x: i32,
        ok_y: i32,
        cancel_x: i32,
        cancel_y: i32,
        h_font: HFONT,
        dpi: u32,
    ) -> anyhow::Result<()> {
        use crate::presentation::constants::id;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{BS_DEFPUSHBUTTON, CreateWindowExW, HMENU};
        use windows::core::w;

        unsafe {
            let instance = GetModuleHandleW(None).map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-get-module-handle-failed",
                    message = e.to_string()
                ))
            })?;

            let btn_w = BUTTON_WIDTH * dpi as i32 / 96;
            let btn_h = BUTTON_HEIGHT * dpi as i32 / 96;

            // OK Button
            let _ = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(windows::core::HSTRING::from(&crate::fl!("common-ok")).as_ptr()),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
                ok_x,
                ok_y,
                btn_w,
                btn_h,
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
                btn_w,
                btn_h,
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
                // IsDialogMessage でTAB/Shift+TABフォーカス移動・ESC・Enterを処理する
                if !IsDialogMessageW(handle, &message).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }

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
        use windows::Win32::UI::WindowsAndMessaging::GetDlgItem;

        for &id in ids {
            unsafe {
                if let Ok(ctrl) = GetDlgItem(Some(hwnd), id) {
                    let _ = SendMessageW(
                        ctrl,
                        WM_SETFONT,
                        Some(windows::Win32::Foundation::WPARAM(h_font.0 as usize)),
                        Some(windows::Win32::Foundation::LPARAM(1)),
                    );
                }
            }
        }
    }

    /// エラーメッセージボックスを表示する
    pub fn show_error_message(parent: HWND, title: &str, message: &str) {
        use crate::utils::windows::to_pcwstr;
        use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

        let title_wide = to_pcwstr(title);
        let msg_wide = to_pcwstr(message);

        unsafe {
            let _ = MessageBoxW(
                Some(parent),
                PCWSTR(msg_wide.as_ptr()),
                PCWSTR(title_wide.as_ptr()),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}
