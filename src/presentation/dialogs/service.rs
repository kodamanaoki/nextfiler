use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONQUESTION, MB_YESNO, MessageBoxW};
use windows::core::PCWSTR;

pub trait DialogService: Send + Sync {
    /// エラーメッセージダイアログを表示する
    fn show_error_message(&self, parent: Option<HWND>, title: &str, message: &str);

    /// 確認ダイアログ (Yes/No) を表示し、Yesなら true を返す
    fn show_confirm_dialog(&self, parent: Option<HWND>, title: &str, message: &str) -> bool;
}

pub struct WindowsDialogService;

impl DialogService for WindowsDialogService {
    fn show_error_message(&self, parent: Option<HWND>, title: &str, message: &str) {
        crate::presentation::dialogs::dialog_helper::DialogHelper::show_error_message(
            parent.unwrap_or_default(),
            title,
            message,
        );
    }

    fn show_confirm_dialog(&self, parent: Option<HWND>, title: &str, message: &str) -> bool {
        use crate::presentation::dialogs::dialog_helper::to_pcwstr;

        let title_w = to_pcwstr(title);
        let message_w = to_pcwstr(message);

        unsafe {
            let result = MessageBoxW(
                parent,
                PCWSTR(message_w.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                MB_YESNO | MB_ICONQUESTION,
            );
            result == IDYES
        }
    }
}
