use super::{WindowState, layout_controller::LayoutController};
use crate::domain::error::AppError;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::windows::window_state::NavigationController;
use std::path::Path;
use windows::Win32::Foundation::HWND;

pub struct FileExecuteController;

impl FileExecuteController {
    pub fn handle_edit_file(state: &WindowState, active_idx: usize, window: HWND) {
        if let Some(item) = NavigationController::get_focused_item(state, active_idx)
            && !item.file_type.is_dir()
            && let Some(shell_fs) = state.services.file_system.as_shell_actionable()
        {
            let _ = shell_fs.edit(&item.path, Some(window.0 as isize));
        }
    }

    /// 非ディレクトリ項目を「実行」する（Enter / ダブルクリック共通の唯一の経路、#857 / #858）。
    ///
    /// 判定は**アクティブペインの FS の能力**で行う（従来はペインに関わらずローカル FS を
    /// 使っていたため、クラウド上の項目でもローカル FS の `ShellExecuteW` に落ちていた）:
    ///
    /// 1. [`ShellActionFileSystem`](crate::domain::file_system::ShellActionFileSystem) —
    ///    ローカル / シェル名前空間 / 検索結果。従来どおり OS シェルへ委ねる。
    /// 2. [`WebOpenableFileSystem`](crate::domain::file_system::WebOpenableFileSystem) —
    ///    OS シェルで実行できないクラウド。まず `document_url()` の直リンクを Office URI
    ///    スキームに包めるか試し（＝編集・保存が本体へ反映される）、包めなければ
    ///    `browser_url()` を既定ハンドラー（ブラウザ）へ渡す。
    /// 3. どちらの能力も持たない FS（アーカイブ内など）は開く先が無い旨をトーストで知らせる。
    ///
    /// Office 経路は「Office 対象拡張子」「直リンクである」の両方を満たしたときだけ選ばれる
    /// （判定は [`office_open_uri`](crate::domain::office_uri::office_open_uri) に集約）。
    /// `document_url()` の失敗はブラウザ経路が残っているため通知せず、フォールバックする。
    ///
    /// 起動に失敗したときは無反応にせず、トースト（`ExternalOpen*` は Recoverable）で知らせる。
    pub fn open_file_item(
        state: &mut WindowState,
        pane_index: usize,
        path: &Path,
        name: &str,
        window: HWND,
    ) {
        let Some(fs) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|pane| pane.get_current_fs())
        else {
            return;
        };

        if let Some(shell_fs) = fs.as_shell_actionable() {
            let _ = shell_fs.execute(path, Some(window.0 as isize));
            return;
        }

        let Some(web_fs) = fs.as_web_openable() else {
            Self::notify_error(state, window, &AppError::ExternalOpenUnavailable);
            return;
        };

        // Office 対象拡張子かつ直リンクが取れたときだけ `ms-excel:ofe|u|<url>` 等に包む。
        // 拡張子の判定を先に済ませるのは、直リンクの取得に API 往復を要する FS
        // （個人用 OneDrive）で、Office 対象外のファイルまで UI スレッドを待たせないため。
        let office_uri = crate::domain::office_uri::is_office_document(name)
            .then(|| web_fs.document_url(path).ok())
            .flatten()
            .and_then(|url| crate::domain::office_uri::office_open_uri(name, &url));

        let result = match office_uri {
            Some(uri) => {
                crate::infrastructure::external_open::open_uri(&uri, Some(window.0 as isize))
            }
            None => match web_fs.browser_url(path) {
                Ok(url) => {
                    crate::infrastructure::external_open::open_uri(&url, Some(window.0 as isize))
                }
                // URL を解決できない理由は provider 固有エラー（`GoogleDriveError` 等）で
                // 返ってくるが、それらは `Blocking` 扱いなのでモーダルダイアログになる。
                // ユーザーにとっては「開く先が無い」以上の意味を持たないため、能力を
                // 持たない FS と同じ `ExternalOpenUnavailable`（Recoverable ＝トースト）へ
                // 正規化し、原因はログに残す。`open_uri()` 自体の失敗
                // （`ExternalOpenFailed` ＝対象アプリ未インストール等）とは区別を保つ。
                Err(error) => {
                    log::warn!("browser_url failed for {}: {error}", path.display());
                    Err(AppError::ExternalOpenUnavailable)
                }
            },
        };

        if let Err(error) = result {
            Self::notify_error(state, window, &error);
        }
    }

    fn notify_error(state: &mut WindowState, window: HWND, error: &AppError) {
        let title = crate::fl!("error-title-default");
        crate::presentation::error_notification::ErrorPresenter::notify(
            state.services.dialog_service.as_ref(),
            state.ui.toast_manager.as_mut(),
            Some(window),
            &title,
            error,
        );
    }

    pub fn handle_execute_file(state: &mut WindowState, active_idx: usize, window: HWND) {
        let item_data = NavigationController::get_focused_item(state, active_idx).map(|item| {
            (
                item.path.clone(),
                item.name.clone(),
                item.file_type.is_dir(),
            )
        });

        if let Some((path, name, is_dir)) = item_data {
            if is_dir {
                // Google Drive の場合: current_path を先に取得して segments 付き VirtualPath を生成する
                let current_path = state
                    .ui
                    .pane_manager
                    .panes
                    .get(active_idx)
                    .map(|pane| pane.active_tab().navigator.get_current_path().clone());

                if let Some(current_path) = current_path {
                    // ピン留め一覧（pinned://, #657）は項目が各ピンの実体。疑似ルートは
                    // Physical 化できないため、activation と同一の共有経路へ合流する
                    // （サービスルートのピンはログイン確認も経る）。
                    if crate::presentation::utils::is_pinned_root(&current_path) {
                        crate::presentation::windows::listview_notify_handler::open_pinned_listing_item(
                            state,
                            window,
                            &path.to_string_lossy(),
                        );
                        return;
                    }
                    let virtual_path = match &current_path {
                        VirtualPath::GoogleDrive { .. } => {
                            let file_id_cow = path.to_string_lossy();
                            let file_id = file_id_cow
                                .strip_prefix("gdrive://")
                                .unwrap_or(&file_id_cow)
                                .to_string();
                            current_path
                                .google_drive_child(&file_id, &name)
                                .unwrap_or_else(|| {
                                    VirtualPath::from_string(&path.to_string_lossy())
                                })
                        }
                        // Box も ID チェーン方式のため、box://{id} を親 segments に表示名つきで
                        // 連結する（ダブルクリック経路と同じ変換。Physical に落とすと id 喪失）。
                        VirtualPath::Box { .. } => {
                            let file_id_cow = path.to_string_lossy();
                            let file_id = file_id_cow
                                .strip_prefix("box://")
                                .unwrap_or(&file_id_cow)
                                .to_string();
                            current_path.box_child(&file_id, &name).unwrap_or_else(|| {
                                VirtualPath::from_string(&path.to_string_lossy())
                            })
                        }
                        _ => VirtualPath::from_physical(path.clone()),
                    };
                    // 非同期ナビゲーション（旧 set_path + refresh_pane を 1 回で）。
                    NavigationController::navigate_to_path(
                        state,
                        window,
                        active_idx,
                        virtual_path,
                        None,
                    );
                }
            } else {
                Self::open_file_item(state, active_idx, &path, &name, window);
                LayoutController::restore_focus(state);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state_observing_dialogs, create_test_state_with_fs,
    };
    use crate::tests::mocks::MockFileSystem;
    use crate::tests::mocks::file_system_mock::CallLog;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn null_window() -> HWND {
        HWND(std::ptr::null_mut())
    }

    /// 実行の分岐は **アクティブペインの FS** で決まる（#857）。従来はペインに関わらず
    /// `services.file_system`（＝常にローカル FS）を使っており、クラウド上の項目でも
    /// ローカル FS の `ShellExecuteW` へ落ちていた。
    #[test]
    fn open_file_item_dispatches_to_active_pane_fs() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let global_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        state.services.file_system = global_fs.clone();

        let path = PathBuf::from("C:\\a.txt");
        FileExecuteController::open_file_item(&mut state, 0, &path, "a.txt", null_window());

        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::Execute(path.clone())),
            "ペインの FS で実行されるべき: {:?}",
            pane_fs.get_calls()
        );
        assert!(
            !global_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "グローバル FS は使われないべき: {:?}",
            global_fs.get_calls()
        );
    }

    /// シェル能力が無い FS（クラウド）は Web URL 能力へフォールバックする。
    ///
    /// Office 対象拡張子なのでまず `document_url()` を試し、取れなければ `browser_url()`
    /// へ落ちる（#858）。どちらも失敗したら無反応にせずエラーを通知する
    /// （トースト未設定時はダイアログ）。
    #[test]
    fn open_file_item_falls_back_to_web_openable_and_reports_failure() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());

        let path = PathBuf::from("https://contoso.sharepoint.com/sites/T/Docs/a.xlsx");
        FileExecuteController::open_file_item(&mut state, 0, &path, "a.xlsx", null_window());

        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::DocumentUrl(path.clone())),
            "Office 対象拡張子はまず直リンクを試すべき: {:?}",
            pane_fs.get_calls()
        );
        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::BrowserUrl(path.clone())),
            "直リンクが取れなければブラウザ URL へ落ちるべき: {:?}",
            pane_fs.get_calls()
        );
        assert_eq!(
            dialog.error_calls.lock().unwrap().len(),
            1,
            "失敗は無反応にせず通知するべき"
        );
    }

    /// Office 対象外の拡張子では直リンクを問い合わせず、ブラウザ経路へ直行する（#858）。
    ///
    /// `document_url()` は API 往復を伴う FS（個人用 OneDrive）があるため、結果を捨てると
    /// 分かっている呼び出しで UI スレッドを待たせてはいけない。
    #[test]
    fn open_file_item_skips_document_url_for_non_office_extension() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let (mut state, _dialog) = create_test_state_observing_dialogs(pane_fs.clone());

        let path = PathBuf::from("https://contoso.sharepoint.com/sites/T/Docs/a.pdf");
        FileExecuteController::open_file_item(&mut state, 0, &path, "a.pdf", null_window());

        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::DocumentUrl(_))),
            "Office 対象外では直リンクを問い合わせないべき: {:?}",
            pane_fs.get_calls()
        );
        assert!(
            pane_fs
                .get_calls()
                .contains(&CallLog::BrowserUrl(path.clone())),
            "ブラウザ URL を使うべき: {:?}",
            pane_fs.get_calls()
        );
    }

    /// どちらの能力も持たない FS（アーカイブ内など）は開く先が無いので、無反応にせず
    /// その旨を通知する（#858 の受け入れ条件）。
    #[test]
    fn open_file_item_reports_when_no_capability() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());

        let path = PathBuf::from("archive://a.zip/a.xlsx");
        FileExecuteController::open_file_item(&mut state, 0, &path, "a.xlsx", null_window());

        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "能力が無ければ実行はされないべき: {:?}",
            pane_fs.get_calls()
        );
        assert_eq!(
            dialog.error_calls.lock().unwrap().len(),
            1,
            "開く先が無いことを通知するべき"
        );
    }

    /// URL 解決の失敗は、能力を持たない FS と**同じ**「開く先が無い」通知にする（#858）。
    ///
    /// provider 固有エラー（`GoogleDriveError` 等）のまま通知すると `severity()` が
    /// `Blocking` になり、URL を引けなかっただけでモーダルダイアログが出てしまう
    /// （受け入れ条件は「トーストが出る」）。生のエラー文言を見せないことも併せて押さえる。
    #[test]
    fn open_file_item_normalizes_url_resolution_failure() {
        // URL 未登録の web_openable FS ＝ browser_url() が provider エラーで失敗する状況。
        let resolving_fs = Arc::new(MockFileSystem::new(vec![]).web_openable());
        let (mut state, resolving_dialog) =
            create_test_state_observing_dialogs(resolving_fs.clone());
        let path = PathBuf::from("gdrive://abc123");
        FileExecuteController::open_file_item(&mut state, 0, &path, "a.pdf", null_window());

        // 能力そのものが無い場合（＝確実に ExternalOpenUnavailable）の文言。
        let no_capability_fs = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, no_capability_dialog) =
            create_test_state_observing_dialogs(no_capability_fs);
        FileExecuteController::open_file_item(&mut state, 0, &path, "a.pdf", null_window());

        let resolving = resolving_dialog.error_calls.lock().unwrap();
        let no_capability = no_capability_dialog.error_calls.lock().unwrap();
        assert_eq!(resolving.len(), 1, "URL 解決失敗は通知するべき");
        assert_eq!(
            resolving[0].1, no_capability[0].1,
            "URL を解決できない場合も『開く先が無い』と同じ通知にするべき"
        );
        assert!(
            !resolving[0].1.contains("gdrive://abc123"),
            "provider 固有エラーの生文言を見せるべきではない: {}",
            resolving[0].1
        );
    }
}
