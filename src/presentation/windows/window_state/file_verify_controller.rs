//! ファイル検証（#643 / #1240）のコマンド本体。
//!
//! 選択ファイルのハッシュ計算とデジタル署名の検証を行うジョブを投げ、完了通知
//! （`op_type = HASH_FILES`）で結果ダイアログを出す。`FolderSyncController`（#940）と同じ
//! 「投げて戻る → 完了で続き」の形で、計算を UI スレッドで同期実行すると大きいファイルで
//! 固まりキャンセルもできない。署名検証は失効確認でネットワークに出るため、同じ理由で
//! UI スレッドからは呼べない（#1198 / #1206 / #1214）。
//!
//! ハッシュの対象は `open_read` を持つ FS すべて（ローカル / アーカイブ内 / クラウド /
//! 接続型）。ストリーミングで読むだけなので FS ごとの追加コストが無く、「ダウンロードする前に
//! クラウド上のファイルを検証する」「zip の中のファイルのハッシュを取る」が同じ経路で通る。
//! **署名検証だけはローカル限定**（`WinVerifyTrust` が実ファイルパスを要求する）。
//!
//! [`on_hash_complete`]: FileVerifyController::on_hash_complete

use super::{FileOperationController, OpLabel, WindowState, popup_host};
use crate::application::file_hash::{FileHashEntry, HashAlgorithm, HashTarget};
use crate::application::file_signature::SignatureVerifier;
use crate::domain::FileSystem;
use crate::domain::file_system::FileType;
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::authenticode::AuthenticodeVerifier;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

/// 計算ジョブの完了で引く情報。
///
/// `PendingSync` と違って完了後にペインを読み直す必要がないため、パスや FS は抱えない。
pub struct PendingVerify {
    pub collected: Arc<Mutex<Vec<FileHashEntry>>>,
    /// 署名検証を行う対象だったか（#1240）。
    ///
    /// **結果からは導けない。** 署名の欄が空なのは「ローカルでないので検証しなかった」とも
    /// 「読み取りに失敗して検証まで進めなかった」とも取れる。ダイアログはこの区別を
    /// 「署名の検証はローカルのファイルのみ」と添えるかどうかに使う。
    pub signature_checked: bool,
}

pub struct FileVerifyController;

impl FileVerifyController {
    /// `IDM_TOOLS_FILE_VERIFY` の本体。選択ファイルのハッシュ計算を投入する。
    pub fn start(state: &mut WindowState, pane_index: usize) {
        let Some((fs, targets)) = Self::collect_targets(state, pane_index) else {
            return;
        };

        // 「`open_read` を持つか」の事前判定はしない。`FileSystem` にその能力述語は無く
        // （`as_writable` のような分岐点が読み取りには無い）、`open_read` を実装しない疑似 FS
        // （`drives://` / `wsl://` / `pinned://`）が持つのはディレクトリだけなので、下の
        // 「対象のファイルが無い」で先に落ちる。万一ファイルを持つ FS が非対応だった場合は
        // ジョブが 1 件ずつ理由付きで失敗を返し、一覧にその理由が出る（黙って消えない）。
        if targets.is_empty() {
            // フォルダーだけを選んでいる場合もここへ来る。「選択が無い」ではなく
            // 「対象のファイルが無い」と言う（フォルダーは対象外だと伝わる）。
            Self::toast_warn(state, crate::fl!("toast-file-verify-no-files"));
            return;
        }

        let verifier = Self::signature_verifier(state, pane_index);
        let pending = PendingVerify {
            collected: Arc::new(Mutex::new(Vec::new())),
            signature_checked: verifier.is_some(),
        };
        let collected = pending.collected.clone();

        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("progress-operation-hash-files")));
        let mut submitted = None;
        FileOperationController::with_job_manager_history(state, None, |jm| {
            let id = jm.request_file_hashes(
                targets,
                fs,
                HashAlgorithm::ALL.to_vec(),
                verifier,
                collected,
            );
            submitted = id;
            id
        });
        if let Some(id) = submitted {
            state.ui.pending_file_verify.insert(id, pending);
        }
    }

    /// 計算ジョブの完了を受け、結果ダイアログを投函する。
    ///
    /// 呼び出し側（`FileOperationController`）が進捗ダイアログを閉じたあとに呼ぶ。閉じる前に
    /// 呼ぶと計算の進捗ダイアログの上に結果が重なる（#940 と同じ）。
    ///
    /// **ここでは開かず投函する**（#1942）。呼び出し元は `&mut WindowState` を握っており、
    /// ダイアログのモーダルループはその借用と重なる。結果は完了時点で確定しているので、
    /// `pending` をそのまま連れていく。
    pub fn on_hash_complete(window: HWND, pending: PendingVerify) {
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::FileVerify {
                pending: Box::new(pending),
            }),
        );
    }

    /// 検証結果を出す（[`ModalDialogKind::FileVerify`] の配送先, #1942）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）:
    /// 1. **開く前**——フォントとサービスを**値で**取る。
    /// 2. **モーダル中**——借用ゼロ。
    /// 3. **閉じた後**——取り直してフォーカスを戻す（持ち帰る結果は無い）。
    ///
    /// [`ModalDialogKind::FileVerify`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::FileVerify
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open_result(window: HWND, pending: PendingVerify) {
        let entries = pending
            .collected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // 1 件も集まらなかった（＝投入直後にキャンセルされた等）ときは、空の一覧を閉じるだけの
        // ダイアログになるので出さない。
        if entries.is_empty() {
            return;
        }
        // 区間 1。
        let Some((h_font, dialog_service)) =
            (unsafe { popup_host::state_of(window) }).map(|state| {
                (
                    state.ui.theme_state.ui_font.unwrap_or_default(),
                    state.services.dialog_service.clone(),
                )
            })
        else {
            return;
        };
        // 区間 2。
        dialog_service.show_file_verify_dialog(window, entries, pending.signature_checked, h_font);
        // 区間 3。
        if let Some(state) = unsafe { popup_host::state_of(window) } {
            LayoutController::restore_focus(state);
        }
    }

    /// 署名検証器を作る（対象がローカルのときだけ）。
    ///
    /// ローカルかどうかは**ペインの表示位置**で決める。項目のパスで判定してはいけない——
    /// アーカイブ内の項目も `C:\...` から始まる絶対パスに見えるため、`WinVerifyTrust` に
    /// 実在しないパスを渡すことになる。
    fn signature_verifier(
        state: &WindowState,
        pane_index: usize,
    ) -> Option<Arc<dyn SignatureVerifier>> {
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        let current = pane.active_tab().navigator.get_current_path();
        supports_signature_check(current)
            .then(|| Arc::new(AuthenticodeVerifier) as Arc<dyn SignatureVerifier>)
    }

    /// 対象ペインの現在 FS と、検証対象のファイル群を取り出す。
    ///
    /// ディレクトリと `..` は落とす。`..` の `FileItem` は path が親フォルダー自身なので、
    /// フォーカスフォールバックで拾うと親フォルダーを対象にしてしまう（#1113 / #939 と同じ
    /// 入口ガード）。ディレクトリを落とすのは、中身の再帰ハッシュという別の機能に化けるため
    /// （それが要るなら重複ファイル検索 #879 の領分）。
    ///
    /// 範囲外の `pane_index` は `None`（`NavigationController::get_focused_item` と同じ規則,
    /// #2181 / #2184）。添字で引くと panic するが、呼び出し元は「対象なし」として畳めばよい。
    pub(super) fn collect_targets(
        state: &WindowState,
        pane_index: usize,
    ) -> Option<(Arc<dyn FileSystem>, Vec<HashTarget>)> {
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        let targets = pane
            .get_selected_file_items()
            .into_iter()
            .filter(|item| item.file_type != FileType::ParentDir && !item.is_dir())
            .map(|item| HashTarget {
                path: item.path,
                name: item.name,
                size: item.size,
            })
            .collect();
        Some((pane.get_current_fs(), targets))
    }

    fn toast_warn(state: &mut WindowState, message: String) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
        LayoutController::restore_focus(state);
    }
}

/// 表示中の位置が Authenticode 署名を検証できる場所か（#1240）。
///
/// `WinVerifyTrust` は**実ファイルパス**を要求するため、実体を持つローカルパスだけが対象。
/// クラウド・アーカイブ内・接続型 FS・検索結果は対象外になる。
///
/// `is_absolute()` を落としてはいけない——疑似 Physical パス（`onedrive-root://` 等）は
/// `Physical` として持たれているが実ローカルパスではない（`DirWatcherController` の
/// `watched_local_path` と同じガード）。
fn supports_signature_check(current: &VirtualPath) -> bool {
    current.as_physical_path().is_some_and(|p| p.is_absolute())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::components::specs::ListViewOperation;
    use std::path::PathBuf;

    /// 実体のあるローカルパスだけが署名検証の対象。
    #[test]
    fn local_paths_support_signature_check() {
        for path in [r"C:\work\setup.exe", r"\\server\share\setup.exe"] {
            assert!(
                supports_signature_check(&VirtualPath::from_physical(PathBuf::from(path))),
                "{path}"
            );
        }
    }

    /// **疑似 Physical パスは `Physical` だがローカルではない。** `is_absolute()` の判定を
    /// 落とすと、`onedrive-root://` のような実体の無いパスを `WinVerifyTrust` へ渡すことになる。
    #[test]
    fn pseudo_physical_paths_are_not_local() {
        for path in ["onedrive-root://", "drives://", "pinned://"] {
            assert!(
                !supports_signature_check(&VirtualPath::from_physical(PathBuf::from(path))),
                "{path} は実ローカルパスではない"
            );
        }
    }

    /// アーカイブ内・クラウド・接続型は対象外。
    #[test]
    fn non_physical_locations_are_excluded() {
        let archive = VirtualPath::from_archive(
            PathBuf::from(r"C:\work\dist.zip"),
            PathBuf::from("bin/setup.exe"),
        );
        assert!(!supports_signature_check(&archive));

        let cloud = VirtualPath::from_string("gdrive://root/setup.exe");
        assert!(!supports_signature_check(&cloud));

        let sftp = VirtualPath::from_string("sftp://user@host:22/srv/setup.exe");
        assert!(!supports_signature_check(&sftp));
    }

    // ---- collect_targets（#2184。#2181 の FilePropertiesController と同型）----

    /// ペインの FS と `services.file_system` を**別物**にした state を作る。戻り値は
    /// `(state, ローカル FS)`。
    ///
    /// `create_test_state_with_fs` は両方に同じモックを据えるため、そのままではローカル固定を
    /// 返す退行（#1123 の形）がテストを素通りしてしまう。
    fn state_with_distinct_local_fs(
        pane_fs: Arc<crate::tests::mocks::MockFileSystem>,
    ) -> (WindowState, Arc<crate::tests::mocks::MockFileSystem>) {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        let mut state = create_test_state_with_fs(pane_fs);
        let local_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]));
        state.services.file_system = local_fs.clone();
        (state, local_fs)
    }

    fn file_item(name: &str, size: u64) -> crate::domain::FileItem {
        crate::domain::FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\{name}")),
            FileType::File,
            size,
            None,
            0,
        )
    }

    /// 指定した 1 件だけを載せたリストビューを差し込み、その行にカーソルを置く。
    fn focus_single_item(state: &mut WindowState, item: crate::domain::FileItem) {
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        mock_lv.set_model(Box::new(
            crate::application::item_model::FileItemModel::new(vec![item]),
        ));
        mock_lv.selected_index.lock().unwrap().replace(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(mock_lv);
    }

    /// 範囲外の `pane_index` は `None`（添字で引いていた頃は index out of bounds で panic）。
    #[test]
    fn collect_targets_is_none_for_an_out_of_range_pane() {
        let pane_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![r"C:\a.txt"]));
        let (mut state, _local_fs) = state_with_distinct_local_fs(pane_fs);
        focus_single_item(&mut state, file_item("a.txt", 3));
        assert_eq!(state.ui.pane_manager.panes.len(), 1);

        assert!(FileVerifyController::collect_targets(&state, 1).is_none());
    }

    /// `Some` 側は従来どおり——そのペインの現在 FS と選択項目（フォーカス行フォールバック）。
    #[test]
    fn collect_targets_keeps_the_pane_fs_and_targets() {
        let pane_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![r"C:\a.txt"]));
        let (mut state, local_fs) = state_with_distinct_local_fs(pane_fs.clone());
        focus_single_item(&mut state, file_item("a.txt", 3));

        let (got_fs, targets) =
            FileVerifyController::collect_targets(&state, 0).expect("範囲内のペインは Some");

        assert!(
            std::ptr::addr_eq(Arc::as_ptr(&got_fs), Arc::as_ptr(&pane_fs)),
            "ペインの現在 FS を返すこと"
        );
        assert!(
            !std::ptr::addr_eq(Arc::as_ptr(&got_fs), Arc::as_ptr(&local_fs)),
            "services.file_system（ローカル固定）を返してはならない"
        );
        assert_eq!(
            targets
                .iter()
                .map(|t| (t.name.as_str(), t.size))
                .collect::<Vec<_>>(),
            vec![("a.txt", 3)]
        );
    }

    /// ジョブを投入できる state（`enable_role_resolve_jobs` の `JobManager`）で、ファイル 1 件に
    /// カーソルを置く。ペインは**書庫内**に置く——`C:\` のままだと `signature_verifier` が
    /// `AuthenticodeVerifier` を返し、ワーカースレッドが実パスへ `WinVerifyTrust` を掛けに行く。
    fn state_ready_to_submit() -> WindowState {
        use crate::presentation::windows::window_state::pane_test_support::enable_role_resolve_jobs;
        let pane_fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![r"C:\a.txt"]));
        let (mut state, _local_fs) = state_with_distinct_local_fs(pane_fs);
        enable_role_resolve_jobs(&mut state);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_archive(
                PathBuf::from(r"C:\work\dist.zip"),
                PathBuf::new(),
            ));
        focus_single_item(&mut state, file_item("a.txt", 3));
        state
    }

    /// 呼び出し元は `None` を「対象なし」へ畳む——ジョブを投入しない。
    /// 添字で引いていた頃は入口ごと panic していた。
    #[test]
    fn start_with_an_out_of_range_pane_does_nothing() {
        let mut state = state_ready_to_submit();

        FileVerifyController::start(&mut state, 1);

        assert!(state.ui.pending_file_verify.is_empty());
    }

    /// 対照：範囲内で対象ありなら投入され、完了待ちに載る。これが通らないと上のテストは
    /// 「素通り」でも緑になる。
    #[test]
    fn start_within_range_submits_the_job() {
        let mut state = state_ready_to_submit();

        FileVerifyController::start(&mut state, 0);

        assert_eq!(state.ui.pending_file_verify.len(), 1);
        assert!(
            state
                .ui
                .pending_file_verify
                .values()
                .all(|p| !p.signature_checked),
            "書庫内なので署名検証は行わない"
        );
    }
}
