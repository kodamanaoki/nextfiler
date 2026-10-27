use crate::domain::error::{AppError, ErrorDetail, ErrorSeverity};
use crate::presentation::components::toast_notification::{ToastManager, ToastOptions};
use crate::presentation::dialogs::service::DialogService;
use windows::Win32::Foundation::HWND;

/// UI へのエラー通知を担当するプレゼンター
pub struct ErrorPresenter;

impl ErrorPresenter {
    /// `AppError` をローカライズ済みメッセージへ変換する。
    /// バリアント→(キー, 引数) の写像は `AppError::message_key()` / `message_args()` を
    /// 唯一の源とし、ここでは再列挙しない。
    ///
    /// ダイアログ／トースト以外の見せ方（ビュー内プレースホルダーの要因表示, #897）でも
    /// 同じ文言を使うため公開している。
    pub fn localize(error: &AppError) -> String {
        Self::localize_parts(error.message_key(), &error.message_args())
    }

    /// メッセージキーと引数を**現在のロケールで**解決する（#1652）。
    ///
    /// `AppError` そのものを保持できない消費先——[`ViewPlaceholder`] は `Clone + PartialEq` を
    /// 要求するが `AppError` は `io::Error` を含むため満たせない——が、描画のたびにこれを
    /// 呼んで追随する。解決を**表示のたびに**行うのが要点で、結果の文字列を持ち回ると
    /// 言語切り替えに追随しなくなる。
    ///
    /// [`ViewPlaceholder`]: crate::presentation::itemviews::item_list_view::ViewPlaceholder
    pub fn localize_parts(key: &str, args: &[(&'static str, ErrorDetail)]) -> String {
        let resolved: Vec<(&str, String)> = args
            .iter()
            .map(|(name, detail)| (*name, Self::localize_detail(detail)))
            .collect();
        crate::infrastructure::i18n::tr_args(key, &resolved)
    }

    /// 詳細文を現在のロケールで解決する。`Raw` は OS／外部由来で訳せないのでそのまま。
    /// 引数に入れ子の詳細文（包まれたエラーの文言, #2363）があれば、それも同じロケールで解決する。
    pub fn localize_detail(detail: &ErrorDetail) -> String {
        match detail {
            ErrorDetail::Raw(text) => text.clone(),
            ErrorDetail::Localized { key, args } => Self::localize_parts(key, args),
        }
    }

    /// severity に基づき通知経路（トースト / モーダルダイアログ）を選択して知らせる。
    ///
    /// - `Notice`（キャンセル等）: 情報トースト。
    /// - `Recoverable`（別名再試行・非対応等）: エラートースト。
    /// - `Blocking`（続行不能）: モーダルダイアログ。
    /// - `None`（`AppError` を持たない通知）: 常にモーダルダイアログ。
    ///
    /// トースト経路でも `toast_manager` が未設定なら、通知を落とさずダイアログにフォールバックする。
    /// `title` はダイアログ経路でのみ使われる。
    ///
    /// **`AppError` ではなく解決済みの文言と深刻度を受ける。** `AppError` は `io::Error` を
    /// 含むので `Clone` でも `Send` でもなく、[`AppMessage::NotifyUser`] に載せて投函できない
    /// （#1957）。投函する側もその受信側も、この形まで落としてからここへ来る——`AppError` を
    /// 受ける版を別に置くと、**経路の選び方が 2 本**になる。
    ///
    /// [`AppMessage::NotifyUser`]: crate::presentation::windows::main_window::app_message::AppMessage::NotifyUser
    pub fn notify_parts(
        dialog_service: &dyn DialogService,
        toast_manager: Option<&mut ToastManager>,
        parent: Option<HWND>,
        title: &str,
        message: &str,
        severity: Option<ErrorSeverity>,
    ) {
        if Self::routes_to_toast(severity, toast_manager.is_some())
            && let Some(toast) = toast_manager
        {
            let options = match severity {
                Some(ErrorSeverity::Notice) => ToastOptions::info(message.to_string()),
                _ => ToastOptions::error(message.to_string()),
            };
            toast.show(options);
            return;
        }
        dialog_service.show_error_message(parent, title, message);
    }

    /// この通知がトーストで出るか（＝モーダルループを回さないか, #1957）。
    ///
    /// [`notify_parts`](Self::notify_parts) の分岐と、投函の配送先が「借用を閉じる必要が
    /// あるか」を決めるのに使う。**判定を 2 か所に書くと片方だけ直したときに配送先が
    /// 借用を握ったままモーダルを開く**ので、述語をここへ出してある。
    pub fn routes_to_toast(severity: Option<ErrorSeverity>, has_toast_manager: bool) -> bool {
        has_toast_manager
            && matches!(
                severity,
                Some(ErrorSeverity::Notice | ErrorSeverity::Recoverable)
            )
    }

    /// `WindowState` を借用している最中の通知を**投函**する（#1957）。
    ///
    /// `MessageBoxW` も OS の中で投函済みの `AppMessage` を同じスレッドの `wnd_proc` へ配送
    /// するので、`&mut WindowState` を握ったまま `notify` を呼ぶと、再入した `wnd_proc` が
    /// `GWLP_USERDATA` から作る `&mut WindowState` と排他参照が重なる。ここは `state` を
    /// **引数に取らない**——取った時点で呼び出し元が握ったままになり閉じない
    /// （`popup_host` のモジュールコメント）。
    ///
    /// トーストで済む深刻度でも投函するのは、出す側が「今どちらになるか」を知らずに済ませる
    /// ため（`toast_manager` の有無は `WindowState` を見ないと分からない）。トーストが
    /// 1 メッセージ遅れて出ることに実害は無い。
    pub fn post_notify(window: HWND, title: &str, error: &AppError) {
        Self::post_notification(window, title, Self::localize(error), Some(error.severity()));
    }

    /// `AppError` を持たない通知を投函する（#1957）。常にモーダルで出る。
    pub fn post_message(window: HWND, title: &str, message: &str) {
        Self::post_notification(window, title, message.to_string(), None);
    }

    fn post_notification(
        window: HWND,
        title: &str,
        message: String,
        severity: Option<ErrorSeverity>,
    ) {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, UserNotification, post_app_message,
        };
        post_app_message(
            window,
            AppMessage::NotifyUser(UserNotification {
                title: title.to_string(),
                message,
                severity,
            }),
        );
    }

    /// エラーダイアログを表示する（severity を問わず常にモーダル）。
    pub fn show_error(
        dialog_service: &dyn DialogService,
        parent: Option<HWND>,
        title: &str,
        error: &AppError,
    ) {
        let message = Self::localize(error);
        dialog_service.show_error_message(parent, title, &message);
    }

    /// エラーダイアログを表示する（タイトルも自動生成）
    pub fn show_error_with_default_title(
        dialog_service: &dyn DialogService,
        parent: Option<HWND>,
        error: &AppError,
    ) {
        let title = crate::fl!("error-title-default");
        Self::show_error(dialog_service, parent, &title, error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::service::ProgressDialog;
    use std::sync::{Arc, Mutex};

    fn setup() {
        crate::tests::i18n::init_i18n();
    }

    /// モックが記録する `(title, message)`。
    ///
    /// 親 `HWND` は記録しない（#2044）。どのテストも読まないうえ、`HWND` は生ポインタなので
    /// 持つと `DialogService: Send + Sync` を満たすために `unsafe impl` が要る。検査だけを
    /// 黙らせる `unsafe` を、読まれない値のために置かない。
    type ErrorCall = (String, String);

    struct MockProgressDialog;
    impl ProgressDialog for MockProgressDialog {
        fn show(
            &mut self,
            _title: &str,
            _operation: &str,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> anyhow::Result<()> {
            Ok(())
        }
        fn set_progress(&self, _info: &crate::domain::file_system::ProgressInfo) {}
        fn set_operation_label(&self, _text: &str) {}
        fn set_rate(&self, _text: &str) {}
        fn reveal(&self) {}
        fn close(&mut self) {}
    }

    struct MockDialogService {
        last_error: Arc<Mutex<Option<ErrorCall>>>,
    }

    impl MockDialogService {
        fn new() -> (Self, Arc<Mutex<Option<ErrorCall>>>) {
            let last_error = Arc::new(Mutex::new(None));
            (
                Self {
                    last_error: last_error.clone(),
                },
                last_error,
            )
        }
    }

    impl DialogService for MockDialogService {
        fn show_error_message(&self, _parent: Option<HWND>, title: &str, message: &str) {
            *self.last_error.lock().unwrap() = Some((title.to_string(), message.to_string()));
        }

        fn show_confirm_dialog(&self, _parent: Option<HWND>, _title: &str, _message: &str) -> bool {
            false
        }

        fn show_file_verify_dialog(
            &self,
            _parent: HWND,
            _entries: Vec<crate::application::file_hash::FileHashEntry>,
            _signature_checked: bool,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) {
        }

        fn show_bulk_create_dialog(
            &self,
            _parent: HWND,
            _request: &crate::presentation::dialogs::bulk_create_dialog::BulkCreateRequest,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> Option<crate::presentation::dialogs::bulk_create_dialog::BulkCreateChoice> {
            None
        }

        fn show_checksum_create_dialog(
            &self,
            _parent: HWND,
            _request: &crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateRequest,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> Option<crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateChoice>
        {
            None
        }

        fn show_text_convert_dialog(
            &self,
            _parent: HWND,
            _request: &crate::presentation::dialogs::text_convert_dialog::TextConvertRequest,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> Option<crate::presentation::dialogs::text_convert_dialog::TextConvertChoice> {
            None
        }

        fn show_similar_sort_dialog(
            &self,
            _parent: HWND,
            _request: &crate::presentation::dialogs::similar_sort_dialog::SimilarSortRequest,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> Option<crate::presentation::dialogs::similar_sort_dialog::SimilarSortChoice> {
            None
        }

        fn show_checksum_verify_dialog(
            &self,
            _parent: HWND,
            _outcome: crate::application::checksum_file::ChecksumVerifyOutcome,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) {
        }

        fn show_duplicate_dialog(
            &self,
            _parent: HWND,
            _scan: crate::application::duplicate_finder::DuplicateScan,
            _root_label: &str,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> Option<Vec<crate::presentation::dialogs::duplicate_dialog::DeleteTarget>> {
            None
        }

        fn show_input_dialog(
            &self,
            _parent: HWND,
            _title: &str,
            _initial_value: &str,
            _history: Vec<String>,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
            _registered_folder_manager: std::sync::Arc<
                crate::application::registered_folder_manager::RegisteredFolderManager,
            >,
        ) -> anyhow::Result<Option<String>> {
            Ok(None)
        }

        fn show_create_dir_dialog(
            &self,
            _parent: HWND,
            _title: &str,
            _history: Vec<String>,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
            _registered_folder_manager: std::sync::Arc<
                crate::application::registered_folder_manager::RegisteredFolderManager,
            >,
            _offer_move: bool,
            _move_initially_checked: bool,
            _enter_initially_checked: bool,
        ) -> anyhow::Result<Option<(String, bool, bool)>> {
            Ok(None)
        }

        fn show_compress_dialog(
            &self,
            _parent: HWND,
            _title: &str,
            _initial_name: &str,
            _initial_format: crate::domain::archive_format::ArchiveFormat,
            _initial_level: crate::domain::archive_format::CompressionLevel,
            _history: Vec<String>,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
            _registered_folder_manager: std::sync::Arc<
                crate::application::registered_folder_manager::RegisteredFolderManager,
            >,
        ) -> anyhow::Result<
            Option<crate::presentation::dialogs::file_operation_dialog::CompressChoice>,
        > {
            Ok(None)
        }

        fn show_extract_dialog(
            &self,
            _parent: HWND,
            _title: &str,
            _initial_value: &str,
            _initially_checked: bool,
            _history: Vec<String>,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
            _registered_folder_manager: std::sync::Arc<
                crate::application::registered_folder_manager::RegisteredFolderManager,
            >,
        ) -> anyhow::Result<Option<(String, bool)>> {
            Ok(None)
        }

        fn show_transfer_dest_dialog(
            &self,
            _parent: HWND,
            _title: &str,
            _initial_value: &str,
            _initial_policy: Option<crate::domain::job_ui::UnattendedPolicy>,
            _rename_from: Option<&str>,
            _initial_verify: Option<
                crate::presentation::dialogs::file_operation_dialog::TransferVerifyRow,
            >,
            _history: Vec<String>,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
            _registered_folder_manager: std::sync::Arc<
                crate::application::registered_folder_manager::RegisteredFolderManager,
            >,
        ) -> anyhow::Result<
            Option<crate::presentation::dialogs::file_operation_dialog::TransferDestChoice>,
        > {
            Ok(None)
        }

        fn show_exclude_pattern_dialog(
            &self,
            _parent: HWND,
            _is_move: bool,
            _initial: &str,
            _history: &[String],
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> Option<String> {
            None
        }

        fn show_export_list_dialog(
            &self,
            _parent: HWND,
            _request: &crate::presentation::dialogs::export_list_dialog::ExportDialogRequest,
            _initial: &crate::application::list_export::ExportOptions,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> Option<crate::application::list_export::ExportOptions> {
            None
        }

        fn choose_export_list_path(
            &self,
            _parent: HWND,
            _format: crate::application::list_export::ExportFormat,
        ) -> Option<std::path::PathBuf> {
            None
        }

        fn show_create_link_dialog(
            &self,
            _parent: HWND,
            _title: &str,
            _initial_value: &str,
            _initial_mode: crate::domain::link::LinkMode,
            _history: Vec<String>,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
            _registered_folder_manager: std::sync::Arc<
                crate::application::registered_folder_manager::RegisteredFolderManager,
            >,
        ) -> anyhow::Result<
            Option<crate::presentation::dialogs::file_operation_dialog::CreateLinkChoice>,
        > {
            Ok(None)
        }

        fn show_archive_password_dialog(
            &self,
            _parent: HWND,
            _archive_name: &str,
            _prompt: crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> Option<String> {
            None
        }

        fn show_split_dialog(
            &self,
            _parent: HWND,
            _title: &str,
            _initial_name: &str,
            _initial_size: &str,
            _size_choices: &[String],
            _history: Vec<String>,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
            _registered_folder_manager: std::sync::Arc<
                crate::application::registered_folder_manager::RegisteredFolderManager,
            >,
        ) -> anyhow::Result<Option<(String, String)>> {
            Ok(None)
        }

        fn create_progress_dialog(
            &self,
            _parent: HWND,
            _total_items: usize,
            _job_id: crate::application::job_manager::JobId,
            _slot: usize,
        ) -> Box<dyn ProgressDialog> {
            Box::new(MockProgressDialog)
        }

        fn show_rename_dialog(
            &self,
            _parent: HWND,
            _current_name: &str,
            _history: Vec<String>,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
            _registered_folder_manager: std::sync::Arc<
                crate::application::registered_folder_manager::RegisteredFolderManager,
            >,
        ) -> anyhow::Result<Option<String>> {
            Ok(None)
        }

        fn show_batch_rename_dialog(
            &self,
            _parent: HWND,
            _items: Vec<(std::path::PathBuf, String)>,
            _fs: std::sync::Arc<dyn crate::domain::FileSystem>,
            _presets: Vec<crate::domain::config::BatchRenamePresetConfig>,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _metadata_resolver: Option<
                std::sync::Arc<dyn crate::application::roles_updater::RoleResolver>,
            >,
        ) -> crate::presentation::dialogs::batch_rename_dialog::BatchRenameDialogOutcome {
            Default::default()
        }

        fn show_folder_compare_dialog(
            &self,
            _parent: HWND,
            _other_path: &str,
            _initial: crate::application::folder_compare::CompareCriteria,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> Option<crate::application::folder_compare::CompareCriteria> {
            None
        }

        fn show_duplicate_options_dialog(
            &self,
            _parent: HWND,
            _request: crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptionsRequest,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> Option<crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptions>
        {
            None
        }

        fn show_sync_preview_dialog(
            &self,
            _parent: HWND,
            _request: crate::presentation::dialogs::sync_preview_dialog::SyncPreviewRequest<'_>,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
        ) -> crate::presentation::dialogs::sync_preview_dialog::SyncPreviewOutcome {
            Default::default()
        }

        fn show_delete_confirm_dialog(
            &self,
            _parent: HWND,
            _items: &[String],
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _permanent: bool,
            _summary: Option<&str>,
        ) -> bool {
            false
        }

        fn show_overwrite_confirm_dialog(
            &self,
            _parent: HWND,
            _conflict: &crate::domain::job_ui::ConflictInfo,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _show_all_buttons: bool,
        ) -> crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice {
            crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice::Overwrite
        }

        fn show_registered_folder_dialog(
            &self,
            _parent: HWND,
            _manager: std::sync::Arc<
                crate::application::registered_folder_manager::RegisteredFolderManager,
            >,
            _h_font: windows::Win32::Graphics::Gdi::HFONT,
            _action_label: Option<String>,
        ) -> (
            Option<crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick>,
            bool,
        ) {
            (None, false)
        }
    }

    /// 包み型の `cause` に訳す文言が入れ子になっていても、内側まで同じロケールで解決する（#2363）。
    /// 以前はログ用の `Display`（`Authentication error: error-detail-not-signed-in`）が差し込まれていた。
    #[test]
    fn localize_resolves_nested_detail() {
        setup();
        let inner = AppError::AuthenticationError(ErrorDetail::key("error-detail-not-signed-in"));
        let resolved_inner = ErrorPresenter::localize(&inner);
        let log_inner = inner.to_string();
        let wrapped = AppError::TextNotConverted {
            names: "a.txt".into(),
            cause: Arc::new(inner),
            mixed: false,
        };

        let message = ErrorPresenter::localize(&wrapped);
        assert!(
            message.contains(&resolved_inner),
            "入れ子の原因が解決されていない: {message}"
        );
        assert!(
            !message.contains(&log_inner) && !message.contains("error-detail-"),
            "ログ用の文言（生のキー）が出ている: {message}"
        );
    }

    #[test]
    fn test_show_error_with_default_title() {
        setup();
        let (service, last_error) = MockDialogService::new();
        let error = AppError::PathNotFound("C:\\test".to_string());

        ErrorPresenter::show_error_with_default_title(&service, None, &error);

        let (title, message) = last_error.lock().unwrap().clone().unwrap();
        // Title should be the default one
        assert_eq!(title, crate::fl!("error-title-default"));
        // Message should contain the path
        assert!(message.contains("C:\\test"));
    }

    #[test]
    fn test_show_error_mapping() {
        setup();
        let (service, last_error) = MockDialogService::new();

        let test_cases: Vec<(AppError, &str)> = vec![
            (
                AppError::Io(std::io::Error::other("test io error")),
                "test io error",
            ),
            (AppError::PermissionDenied("denied".to_string()), "denied"),
            (AppError::PathNotFound("notfound".to_string()), "notfound"),
            (AppError::AlreadyExists("exists".to_string()), "exists"),
            (
                AppError::InvalidPath("invalid".to_string().into()),
                "invalid",
            ),
            (AppError::InvalidFileName("badname".to_string()), "badname"),
            (
                AppError::ArchiveError("archive".to_string().into()),
                "archive",
            ),
            (AppError::ConfigError("config".to_string()), "config"),
            (AppError::Unknown("unknown".to_string().into()), "unknown"),
            (
                AppError::SharePointError("sharepoint".to_string()),
                "sharepoint",
            ),
            (
                AppError::AuthenticationError("auth failed".to_string().into()),
                "auth failed",
            ),
            (AppError::AuthenticationCancelled, ""),
            (
                AppError::OperationCancelled,
                "", // No dynamic content for cancelled
            ),
        ];

        for (error, expected_snippet) in test_cases {
            ErrorPresenter::show_error(&service, None, "Title", &error);
            let (_, message) = last_error.lock().unwrap().clone().unwrap();
            assert!(
                message.contains(expected_snippet),
                "Failed for error: {:?}",
                error
            );
        }
    }

    /// 経路の判定（トーストか、モーダルか）を直に固定する（#1957）。
    ///
    /// この述語は [`ErrorPresenter::notify_parts`] と、投函の配送先
    /// （`app_messages::notify_user` の区間 1）の**両方**が引く。配送先はここが偽を返す
    /// ときだけ借用を閉じてからモーダルへ行くので、**反転すると借用を握ったまま
    /// `MessageBoxW` を開く**——`tests/modal_dialog_borrow_test.rs` は関数のシグネチャしか
    /// 見ないので、そちらでは捕まらない。
    ///
    /// 通し（`notify_parts` 越し）で測れないのは、テスト用の `WindowState` が
    /// `toast_manager: None` 固定だから（載せるのは `main_window.rs` の 1 か所だけ）。
    /// **トーストへ行く枝はどのテストも通らない**ので、述語の側を直に見る。
    #[test]
    fn routes_to_toast_only_for_non_blocking_with_a_toast_manager() {
        for severity in [ErrorSeverity::Notice, ErrorSeverity::Recoverable] {
            assert!(
                ErrorPresenter::routes_to_toast(Some(severity), true),
                "{severity:?} はトーストで出す"
            );
            assert!(
                !ErrorPresenter::routes_to_toast(Some(severity), false),
                "{severity:?} でも `ToastManager` が無ければダイアログへ落とす"
            );
        }
        assert!(
            !ErrorPresenter::routes_to_toast(Some(ErrorSeverity::Blocking), true),
            "続行不能はトーストで流さない"
        );
        assert!(
            !ErrorPresenter::routes_to_toast(None, true),
            "深刻度を持たない通知（生の `show_error_message` 由来）は常にモーダル"
        );
    }

    /// 投函する側と同じ落とし方（`localize` + `severity`）で `notify_parts` を呼ぶ。
    fn notify(service: &dyn DialogService, title: &str, error: &AppError) {
        ErrorPresenter::notify_parts(
            service,
            None,
            None,
            title,
            &ErrorPresenter::localize(error),
            Some(error.severity()),
        );
    }

    #[test]
    fn notify_routes_blocking_to_dialog() {
        setup();
        let (service, last_error) = MockDialogService::new();
        // Blocking かつ toast_manager 未設定 → ダイアログへ。
        notify(
            &service,
            "Title",
            &AppError::PathNotFound("C:\\x".to_string()),
        );
        let (title, message) = last_error.lock().unwrap().clone().unwrap();
        assert_eq!(title, "Title");
        assert!(message.contains("C:\\x"));
    }

    #[test]
    fn notify_falls_back_to_dialog_when_no_toast_manager() {
        setup();
        let (service, last_error) = MockDialogService::new();
        // Recoverable でも toast_manager 未設定なら通知を落とさずダイアログへフォールバック。
        notify(
            &service,
            "Title",
            &AppError::AlreadyExists("dup".to_string()),
        );
        let (_, message) = last_error.lock().unwrap().clone().unwrap();
        assert!(message.contains("dup"));
    }
}
