use windows::core::{PCWSTR, w};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, LoadCursorW, PostQuitMessage,
    RegisterClassW, TranslateMessage, CW_USEDEFAULT, IDC_ARROW, MSG, WINDOW_EX_STYLE,
    WM_DESTROY, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

pub struct MainWindow {
    handle: HWND,
}

impl MainWindow {
    pub fn new(title: &str) -> Result<Self, windows::core::Error> {
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class_name = w!("NextFilerWindow");

            let wc = WNDCLASSW {
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                hInstance: instance.into(),
                lpszClassName: class_name,
                lpfnWndProc: Some(Self::wnd_proc),
                ..Default::default()
            };

            RegisterClassW(&wc);

            // Convert Rust string to UTF-16 null-terminated vector for Windows API
            let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            let title_pcwstr = PCWSTR(title_wide.as_ptr());

            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class_name,
                title_pcwstr,
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                None,
                None,
                instance,
                None,
            );

            if handle.0 == 0 {
                return Err(windows::core::Error::from_win32());
            }

            Ok(Self { handle })
        }
    }

    pub fn run(&self) -> Result<(), windows::core::Error> {
        unsafe {
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).into() {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        Ok(())
    }

    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        const ID_LISTVIEW: i32 = 1;

        match message {
            windows::Win32::UI::WindowsAndMessaging::WM_CREATE => {
                let listview = super::listview::ListView::new(window, ID_LISTVIEW);
                if let Ok(lv) = listview {
                    lv.set_columns();
                    lv.add_item(0, "Note.txt", "12 KB", "Text File", "2026-01-11 12:00");
                    lv.add_item(1, "Image.png", "2 MB", "PNG Image", "2026-01-10 09:30");
                    lv.add_item(2, "Budget.xlsx", "45 KB", "Spreadsheet", "2026-01-05 16:45");
                }
                LRESULT(0)
            }
            windows::Win32::UI::WindowsAndMessaging::WM_SIZE => {
                let mut rect = windows::Win32::Foundation::RECT::default();
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
                }
                
                let width = rect.right - rect.left;
                let height = rect.bottom - rect.top;
                
                use windows::Win32::UI::WindowsAndMessaging::GetDlgItem;
                unsafe {
                    let listview_handle = GetDlgItem(window, ID_LISTVIEW);
                    if listview_handle.0 != 0 {
                        use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOZORDER};
                        let _ = SetWindowPos(
                            listview_handle,
                            HWND(0),
                            0, 0,
                            width, height,
                            SWP_NOZORDER
                        );
                    }
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
        }
    }
}
