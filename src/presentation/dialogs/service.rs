use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONQUESTION, MB_YESNO, MessageBoxW};
use windows::core::PCWSTR;

pub trait ProgressDialog: Send + Sync {
    fn show(
        &mut self,
        title: &str,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> anyhow::Result<()>;
    fn set_progress(&self, info: &crate::domain::file_system::ProgressInfo);
    fn close(&mut self);
}

pub trait DialogService: Send + Sync {
    /// エラーメッセージダイアログを表示する
    fn show_error_message(&self, parent: Option<HWND>, title: &str, message: &str);

    /// 確認ダイアログ (Yes/No) を表示し、Yesなら true を返す
    fn show_confirm_dialog(&self, parent: Option<HWND>, title: &str, message: &str) -> bool;

    /// 入力ダイアログを表示する
    #[allow(clippy::too_many_arguments)]
    fn show_input_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>>;

    /// プログレスダイアログを作成する（total_items == 1 のとき単ファイル用ダイアログを返す）
    fn create_progress_dialog(&self, parent: HWND, total_items: usize) -> Box<dyn ProgressDialog>;

    /// リネームダイアログを表示する
    fn show_rename_dialog(
        &self,
        parent: HWND,
        current_name: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>>;

    /// 削除確認ダイアログを表示する（1件はシンプルなメッセージ、複数件はカスタムダイアログ）
    fn show_delete_confirm_dialog(
        &self,
        parent: HWND,
        items: &[String],
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> bool;

    /// 登録フォルダー一覧ダイアログを表示する。
    /// 戻り値: (移動先パス or None, 変更があったか)
    fn show_registered_folder_dialog(
        &self,
        parent: HWND,
        manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> (Option<String>, bool);

    /// 上書き確認ダイアログを表示する（クロスFS コピー・移動用）
    fn show_overwrite_confirm_dialog(
        &self,
        parent: HWND,
        file_name: &str,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        show_all_buttons: bool,
    ) -> crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice;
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
        use crate::utils::windows::to_pcwstr;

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

    fn show_input_dialog(
        &self,
        parent: HWND,
        title: &str,
        initial_value: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>> {
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            parent,
            history_manager,
            registered_folder_manager,
        );
        dialog.show(title, initial_value, history, h_font)
    }

    fn create_progress_dialog(&self, parent: HWND, total_items: usize) -> Box<dyn ProgressDialog> {
        if total_items == 1 {
            Box::new(
                crate::presentation::dialogs::file_progress_dialog::SingleFileProgressDialog::new(
                    parent,
                ),
            )
        } else {
            Box::new(
                crate::presentation::dialogs::file_progress_dialog::MultiFileProgressDialog::new(
                    parent,
                ),
            )
        }
    }

    fn show_rename_dialog(
        &self,
        parent: HWND,
        current_name: &str,
        history: Vec<String>,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>> {
        let title = crate::fl!("toolbar-rename");
        self.show_input_dialog(
            parent,
            &title,
            current_name,
            history,
            h_font,
            history_manager,
            registered_folder_manager,
        )
    }

    fn show_delete_confirm_dialog(
        &self,
        parent: HWND,
        items: &[String],
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> bool {
        match items {
            [] => false,
            [single] => {
                let title = crate::fl!("confirmation-title");
                let message = crate::fl!("confirmation-delete-single", name = single.as_str());
                self.show_confirm_dialog(Some(parent), &title, &message)
            }
            _ => {
                let dialog =
                    crate::presentation::dialogs::delete_confirm_dialog::DeleteConfirmDialog::new(
                        parent,
                    );
                dialog.show(items, h_font)
            }
        }
    }

    fn show_registered_folder_dialog(
        &self,
        parent: HWND,
        manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> (Option<String>, bool) {
        if manager.get().is_empty() {
            return (None, false);
        }
        let dialog =
            crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderDialog::new(
                parent,
            );
        dialog.show(manager, h_font)
    }

    fn show_overwrite_confirm_dialog(
        &self,
        parent: HWND,
        file_name: &str,
        h_font: windows::Win32::Graphics::Gdi::HFONT,
        show_all_buttons: bool,
    ) -> crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice {
        let dialog =
            crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteConfirmDialog::new(
                parent,
            );
        dialog.show(file_name, h_font, show_all_buttons)
    }
}
