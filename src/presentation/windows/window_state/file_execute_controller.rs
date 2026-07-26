use super::{WindowState, layout_controller::LayoutController};
use crate::domain::error::AppError;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::shortcut::ShortcutTarget;
use crate::presentation::windows::window_state::NavigationController;
use std::path::Path;
use windows::Win32::Foundation::HWND;

/// リンク項目（`.lnk`）を実行したときの行き先（#1054）。
///
/// 参照先の解決（Win32 依存）と、解決結果に対する UI の振る舞いを分けるための中間表現。
/// `.url` のリンク先解決（#1055）も同じ表現に載る想定で、遷移先は物理パスではなく
/// [`VirtualPath`] で持つ。
#[derive(Debug)]
enum LinkOpen {
    /// アクティブペインをこの場所へ遷移させる。
    Navigate(VirtualPath),
    /// 従来経路（リンク項目自体をシェルへ委譲）を続行する。
    ShellExecute,
    /// 開く先へ到達できない旨を通知して終わる。
    Report(AppError),
}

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
    ///
    /// シェル経路にはもう一段、**ショートカット（`.lnk`）の参照先解決**が挟まる（#1054）。
    /// 参照先がフォルダーの `.lnk` をシェルへ丸投げするとエクスプローラーが別プロセスで
    /// 起動してしまうため、ファイラーとして自分のペインで遷移する。
    pub fn open_file_item(
        state: &mut WindowState,
        pane_index: usize,
        path: &Path,
        name: &str,
        window: HWND,
    ) {
        Self::open_file_item_with(
            state,
            pane_index,
            path,
            name,
            window,
            crate::infrastructure::shortcut::resolve_shortcut,
        );
    }

    /// [`open_file_item`](Self::open_file_item) の本体。`.lnk` の解決は `IShellLinkW`
    /// （Win32 依存）なので、テストから差し替えられるよう関数として注入する。
    fn open_file_item_with(
        state: &mut WindowState,
        pane_index: usize,
        path: &Path,
        name: &str,
        window: HWND,
        resolve_shortcut: impl Fn(&Path) -> ShortcutTarget,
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
            // シェルへ渡す前にリンク項目を解決する。クラウド FS はそもそもシェル能力を
            // 持たないため、この枝に入るのはローカル／シェル名前空間／検索結果に限られる。
            match Self::resolve_link_open(path, resolve_shortcut) {
                Some(LinkOpen::Navigate(target)) => {
                    NavigationController::navigate_to_path(
                        state,
                        window,
                        pane_index,
                        target,
                        Some(String::new()),
                    );
                    return;
                }
                Some(LinkOpen::Report(error)) => {
                    Self::notify_error(state, window, &error);
                    return;
                }
                Some(LinkOpen::ShellExecute) | None => {}
            }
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

    /// リンク項目（`.lnk`）なら参照先を解決して行き先を決める。リンク項目でなければ `None`
    /// を返し、呼び出し側は従来経路をそのまま続ける。
    ///
    /// 拡張子ごとの分岐はここに集約する（`.url` のリンク先解決 #1055 も同じ位置に並ぶ）。
    /// `.lnk` の扱いは次の 3 通り:
    ///
    /// - ディレクトリ参照先 → ペイン内で遷移する（エクスプローラーを起動しない）。
    /// - 参照先が読めない（`.lnk` でない／シェル名前空間項目）→ 従来経路へフォールバック。
    ///   無反応にはしない。
    /// - リンク切れ → シェルへ渡すと修復ダイアログが出るので、こちらでトースト通知する。
    ///
    /// ファイル参照先も**従来経路**（＝`.lnk` 自体をシェルで実行）。`.lnk` は引数・作業
    /// ディレクトリ・表示状態を保持しており、それらを効かせるには解決後のパスではなく
    /// ショートカット自体を実行する必要がある。
    fn resolve_link_open(
        path: &Path,
        resolve_shortcut: impl Fn(&Path) -> ShortcutTarget,
    ) -> Option<LinkOpen> {
        let is_lnk = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"));
        if !is_lnk {
            return None;
        }
        Some(match resolve_shortcut(path) {
            ShortcutTarget::Directory(target) => {
                LinkOpen::Navigate(VirtualPath::from_physical(target))
            }
            ShortcutTarget::Broken(shown) => {
                LinkOpen::Report(AppError::ShortcutTargetNotFound(shown))
            }
            ShortcutTarget::File | ShortcutTarget::Unresolved => LinkOpen::ShellExecute,
        })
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
    use crate::application::job_manager::{JobManager, ListDirCompletion, ListDirectoryNotifier};
    use crate::tests::mocks::MockFileSystem;
    use crate::tests::mocks::file_system_mock::CallLog;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    fn null_window() -> HWND {
        HWND(std::ptr::null_mut())
    }

    /// `.lnk` を実行したときの解決結果を固定し、解決を求められたパスを記録する差し替え。
    fn stub_resolver(
        target: ShortcutTarget,
    ) -> (impl Fn(&Path) -> ShortcutTarget, Arc<Mutex<Vec<PathBuf>>>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let recorder = asked.clone();
        let resolver = move |path: &Path| {
            recorder.lock().unwrap().push(path.to_path_buf());
            target.clone()
        };
        (resolver, asked)
    }

    struct CapturingListNotifier {
        tx: Mutex<mpsc::Sender<VirtualPath>>,
    }

    impl ListDirectoryNotifier for CapturingListNotifier {
        fn notify_list_complete(&self, completion: ListDirCompletion) {
            let _ = self.tx.lock().unwrap().send(completion.path);
        }
    }

    /// 列挙ジョブを実行する `JobManager` を据え、投入パスの受信口を返す（#977 の定型）。
    ///
    /// テスト用 `WindowState` は `job_manager: None` で始まるため、これが無いと
    /// `request_navigation` がジョブ投入前に return してしまい遷移を観測できない。
    fn attach_job_manager(state: &mut WindowState) -> mpsc::Receiver<VirtualPath> {
        let (tx, rx) = mpsc::channel();
        state.services.job_manager = Some(JobManager::new_with_ui_delegate(
            Arc::new(crate::tests::mocks::CapturingFileOperationNotifier::new()),
            Arc::new(crate::domain::job_ui::NoopJobUiDelegate),
            Arc::new(CapturingListNotifier { tx: Mutex::new(tx) }),
            Arc::new(crate::application::job_manager::NoopTreeExpansionNotifier),
            Arc::new(crate::application::job_manager::NoopRoleResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
            Arc::new(crate::application::job_manager::NoopPreviewReadyNotifier),
        ));
        rx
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

    /// フォルダーを指す `.lnk` は**シェルへ渡さず**、アクティブペインを参照先へ遷移させる
    /// （#1054）。シェルに丸投げするとエクスプローラーが別プロセスで起動してしまう。
    #[test]
    fn open_file_item_navigates_to_directory_shortcut_target() {
        let target = PathBuf::from("C:\\link_target");
        let pane_fs =
            Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\link_target"]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let requested_paths = attach_job_manager(&mut state);
        let (resolver, _asked) = stub_resolver(ShortcutTarget::Directory(target.clone()));

        let lnk = PathBuf::from("C:\\folder.lnk");
        FileExecuteController::open_file_item_with(
            &mut state,
            0,
            &lnk,
            "folder.lnk",
            null_window(),
            resolver,
        );

        let requested = requested_paths
            .recv_timeout(Duration::from_secs(5))
            .expect("参照先フォルダーへの列挙が投入されるべき");
        assert_eq!(
            requested,
            VirtualPath::from_physical(target),
            "解決した参照先へ遷移するべき"
        );
        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "フォルダー参照先ではシェル実行に落ちないべき: {:?}",
            pane_fs.get_calls()
        );
    }

    /// ファイルを指す `.lnk` は従来どおりシェルへ委ねる。実行対象は解決後のパスではなく
    /// **`.lnk` 自体**（引数・作業ディレクトリ・表示状態を効かせるため）。
    #[test]
    fn open_file_item_executes_shortcut_itself_for_file_target() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let (resolver, _asked) = stub_resolver(ShortcutTarget::File);

        let lnk = PathBuf::from("C:\\app.lnk");
        FileExecuteController::open_file_item_with(
            &mut state,
            0,
            &lnk,
            "app.lnk",
            null_window(),
            resolver,
        );

        assert!(
            pane_fs.get_calls().contains(&CallLog::Execute(lnk)),
            "`.lnk` 自体が実行されるべき: {:?}",
            pane_fs.get_calls()
        );
    }

    /// 参照先を判定できない `.lnk`（シェル名前空間項目など）は従来経路へフォールバックする。
    /// 無反応にしてはいけない。
    #[test]
    fn open_file_item_falls_back_when_shortcut_unresolved() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let (resolver, _asked) = stub_resolver(ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("C:\\control-panel.lnk");
        FileExecuteController::open_file_item_with(
            &mut state,
            0,
            &lnk,
            "control-panel.lnk",
            null_window(),
            resolver,
        );

        assert!(
            pane_fs.get_calls().contains(&CallLog::Execute(lnk)),
            "解決できない `.lnk` はシェルへ委ねるべき: {:?}",
            pane_fs.get_calls()
        );
    }

    /// リンク切れの `.lnk` はシェルへ渡さない（渡すとシェルの修復ダイアログが出る）。
    /// 代わりに参照先パスつきで通知する。
    #[test]
    fn open_file_item_reports_broken_shortcut_without_shell_execute() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let (mut state, dialog) = create_test_state_observing_dialogs(pane_fs.clone());
        let (resolver, _asked) =
            stub_resolver(ShortcutTarget::Broken("C:\\gone\\target.txt".to_string()));

        // 参照先パスが文言へ差し込まれることを見るので i18n を実際に読み込む
        // （未初期化だとメッセージキーがそのまま返り、差し込みを検証できない）。
        static INIT_I18N: std::sync::Once = std::sync::Once::new();
        INIT_I18N.call_once(|| {
            let _ = crate::infrastructure::i18n::init(None);
        });

        let lnk = PathBuf::from("C:\\broken.lnk");
        FileExecuteController::open_file_item_with(
            &mut state,
            0,
            &lnk,
            "broken.lnk",
            null_window(),
            resolver,
        );

        assert!(
            !pane_fs
                .get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::Execute(_))),
            "リンク切れをシェルへ渡すべきではない: {:?}",
            pane_fs.get_calls()
        );
        let errors = dialog.error_calls.lock().unwrap();
        assert_eq!(errors.len(), 1, "リンク切れは無反応にせず通知するべき");
        assert!(
            errors[0].1.contains("C:\\gone\\target.txt"),
            "どの参照先が見つからないのかを示すべき: {}",
            errors[0].1
        );
    }

    /// リンク切れの通知はトースト（Recoverable）で、モーダルにはしない。
    #[test]
    fn broken_shortcut_error_is_recoverable() {
        use crate::domain::error::ErrorSeverity;
        assert_eq!(
            AppError::ShortcutTargetNotFound("C:\\x".into()).severity(),
            ErrorSeverity::Recoverable
        );
    }

    /// `.lnk` 以外は解決を試みない。無関係な拡張子で COM 呼び出しを走らせない。
    #[test]
    fn open_file_item_skips_shortcut_resolution_for_other_extensions() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs.clone());
        let (resolver, asked) = stub_resolver(ShortcutTarget::Unresolved);

        let path = PathBuf::from("C:\\a.txt");
        FileExecuteController::open_file_item_with(
            &mut state,
            0,
            &path,
            "a.txt",
            null_window(),
            resolver,
        );

        assert!(
            asked.lock().unwrap().is_empty(),
            "`.lnk` 以外では解決を呼ばないべき: {:?}",
            asked.lock().unwrap()
        );
        assert!(
            pane_fs.get_calls().contains(&CallLog::Execute(path)),
            "従来どおりシェル実行されるべき: {:?}",
            pane_fs.get_calls()
        );
    }

    /// 拡張子の判定は大文字小文字を区別しない（`SHORTCUT.LNK` も対象）。
    #[test]
    fn open_file_item_resolves_shortcut_case_insensitively() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(pane_fs);
        let (resolver, asked) = stub_resolver(ShortcutTarget::Unresolved);

        let lnk = PathBuf::from("C:\\SHORTCUT.LNK");
        FileExecuteController::open_file_item_with(
            &mut state,
            0,
            &lnk,
            "SHORTCUT.LNK",
            null_window(),
            resolver,
        );

        assert_eq!(
            *asked.lock().unwrap(),
            vec![lnk],
            "大文字の `.LNK` も解決対象にするべき"
        );
    }
}
