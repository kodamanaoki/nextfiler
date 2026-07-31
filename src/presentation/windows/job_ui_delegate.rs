use crate::domain::job_ui::{ConflictInfo, JobUiDelegate, OverwriteChoice};
use crate::presentation::dialogs::service::DialogService;
use std::sync::Arc;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;

/// `JobUiDelegate` の Win32 実装。ワーカースレッドから上書き競合ダイアログを表示する。
///
/// ダイアログ表示は `DialogService` に委譲し、Win32 依存（親 HWND）をここへ隔離する。
/// 親ウィンドウは生成時に確定する（メインウィンドウのハンドルはアプリ生存中不変）ため、
/// `isize` で保持する。
pub struct Win32JobUiDelegate {
    dialog_service: Arc<dyn DialogService>,
    hwnd: isize,
}

impl Win32JobUiDelegate {
    pub fn new(dialog_service: Arc<dyn DialogService>, hwnd: HWND) -> Self {
        Self {
            dialog_service,
            hwnd: hwnd.0 as isize,
        }
    }
}

impl JobUiDelegate for Win32JobUiDelegate {
    fn ask_overwrite(&self, conflict: &ConflictInfo, multiple: bool) -> OverwriteChoice {
        if self.hwnd == 0 {
            // ウィンドウ未確定（ヘッドレス相当）なら確認できないため上書きする
            return OverwriteChoice::Overwrite;
        }
        let parent = HWND(self.hwnd as *mut _);
        // h_font に null を渡すとダイアログ側で既定フォント（Body 14px）を生成する
        self.dialog_service.show_overwrite_confirm_dialog(
            parent,
            conflict,
            HFONT(std::ptr::null_mut()),
            multiple,
        )
    }
}
