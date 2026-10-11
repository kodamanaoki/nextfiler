//! 差分ツールで比較（#1382、`IDM_TOOLS_EXTERNAL_DIFF`）のコマンド本体。
//!
//! 「何をするか」の判定（[`DiffController::plan`]）と実行（[`DiffController::run`]）を分ける。
//! 判定はプロセスを起動せず、副作用も持たないので単体テストで直接見られる（`viewer_action`
//! と同じ形）。
//!
//! # 順序
//!
//! 設定の解決 → 対象の選定 → 行の FS 解決 → 起動。`V` と同じく**未設定を最初に**言う
//! （対象が揃っていても、次に取るべき行動が設定を開くことなら先に案内する）。
//!
//! # 左右
//!
//! 左 = ペイン index 0（画面上の左）。アクティブが右ペインなら、逆ペインの項目が左に来る
//! （選定は [`select_pair`] が持つ）。
//!
//! # ローカルとリモート
//!
//! 外部プロセスへ渡せるのは OS のパスだけ。各項目は [`FileExecuteController::open_target`]
//! （横断集約一覧の行も本来の FS へ引き直す合流点）で (FS, パス) を得て、
//! [`is_same_shell_backend`] でローカル実体かを見る。ローカルでなければ [`DiffSide::Remote`]。

use super::{FileExecuteController, NavigationController, WindowState};
use super::{FileOperationController, OpLabel};
use crate::application::job_manager::DiffFetchTarget;
use crate::domain::FileSystem;
use crate::domain::diff_target::{DiffPairError, PaneSelection, Picked, select_pair_with_origin};
use crate::domain::file_system::{FileItem, FileType, is_same_shell_backend};
use crate::infrastructure::diff_temp::{self, DiffSlot};
use crate::infrastructure::diff_tool;
use crate::presentation::components::toast_notification::ToastOptions;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

/// 比較の片側。ローカル実体ならそのまま渡せるパス、そうでなければ取得が要る項目。
pub(crate) enum DiffSide {
    Local(PathBuf),
    /// 一時ファイルへ取得してから渡す（[`DiffController::request_remote`]）。
    Remote {
        fs: Arc<dyn FileSystem>,
        /// `fs` が受け取る形のパス（`open_target` の戻り値）。
        path: PathBuf,
        /// 一時ファイル名の元にする表示名。
        name: String,
        /// 一覧が持つサイズ（取得の進捗の総量）。
        size: u64,
        is_dir: bool,
    },
}

impl DiffSide {
    fn is_dir(&self) -> bool {
        matches!(self, Self::Remote { is_dir: true, .. })
    }
}

/// 起動せずに断る理由。理由ごとに別のトーストにする（直しに行く先が違う）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiffBlocked {
    NotConfigured,
    TooManyMarked,
    OtherTooManyMarked,
    NeedsTwo,
    KindMismatch,
    /// フォルダー比較はローカル同士だけ（取得して渡す対象はファイルのみ）。
    RemoteFolder,
    TooLong,
    /// ごみ箱の中の項目（#1672）。`E` / `X` と同じ理由・同じ文言で断る。
    InRecycleBin,
    /// 横断集約一覧の行から出所 FS を解決できなかった（サインアウト等）。`E` と同じ扱い。
    Unresolvable,
    /// シェル名前空間（ライブラリ等）の項目。OS のパスを持つとは限らず、`open_read` も
    /// 実装していないので、取得に回すと原因の分からない読み取りエラーで終わる。
    NotFetchable,
}

impl From<DiffPairError> for DiffBlocked {
    fn from(error: DiffPairError) -> Self {
        match error {
            DiffPairError::TooManyMarked => Self::TooManyMarked,
            DiffPairError::OtherTooManyMarked => Self::OtherTooManyMarked,
            DiffPairError::NeedsTwo => Self::NeedsTwo,
            DiffPairError::KindMismatch => Self::KindMismatch,
        }
    }
}

/// [`DiffController::plan`] の結果。
pub(crate) enum DiffPlan {
    Warn(DiffBlocked),
    /// 両方ローカル実体。そのまま差分ツールへ渡す。
    Local {
        command: String,
        left: PathBuf,
        right: PathBuf,
    },
    /// どちらかがリモートのファイル。
    Remote {
        command: String,
        left: DiffSide,
        right: DiffSide,
    },
}

/// 取得ジョブの完了を待つ間の控え（`pending_diff_fetch`）。完了通知は起動に要る材料を
/// 運ばないので、投入時にここへ残す。
pub struct PendingDiffFetch {
    command: String,
    left: PathBuf,
    right: PathBuf,
    /// このセッションの一時ディレクトリ（失敗・キャンセル時に消す）。
    session: PathBuf,
}

pub struct DiffController;

impl DiffController {
    /// `IDM_TOOLS_EXTERNAL_DIFF` の本体。
    ///
    /// `window` は起動失敗を他の外部起動と同じ体裁で出すために要る
    /// （[`FileExecuteController::notify_error`]）。
    pub fn run(state: &mut WindowState, window: HWND) {
        match Self::plan(state, diff_tool::detect_winmerge) {
            // ごみ箱と解決できない行は `E` / `X` と同じ通知にする（同じ項目に別の操作をして
            // 別のことを言われる状態を作らない）。
            DiffPlan::Warn(DiffBlocked::InRecycleBin) => FileExecuteController::notify_error(
                window,
                &crate::domain::error::AppError::RecycleBinItemNotOpenable,
            ),
            DiffPlan::Warn(DiffBlocked::Unresolvable) => FileExecuteController::notify_error(
                window,
                &crate::domain::error::AppError::ExternalOpenUnavailable,
            ),
            DiffPlan::Warn(reason) => Self::show_warning(state, Self::message(reason)),
            DiffPlan::Local {
                command,
                left,
                right,
            } => {
                // 失敗の通知は `launch` が済ませる。ローカル同士は後始末するものが無い。
                Self::launch(window, &command, &left, &right);
            }
            DiffPlan::Remote {
                command,
                left,
                right,
            } => Self::request_remote(state, command, left, right),
        }
    }

    /// 判定本体。プロセスは起動せず、何をすべきかだけを返す。`detect` は WinMerge の検出
    /// （テストで差し替える）。
    pub(crate) fn plan(
        state: &mut WindowState,
        detect: impl FnOnce() -> Option<PathBuf>,
    ) -> DiffPlan {
        // 設定の読みは 1 回（`ConfigRepository::load` はキャッシュを持たない）。
        let config = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();
        let Some(command) = diff_tool::resolve_diff_command(config.diff_command(), detect) else {
            return DiffPlan::Warn(DiffBlocked::NotConfigured);
        };

        let active = state.ui.pane_manager.active_pane_index();
        let other = (state.ui.pane_manager.panes.len() > 1).then(|| usize::from(active == 0));
        let active_sel = Self::pane_selection(state, active);
        let other_sel = other.map(|index| Self::pane_selection(state, index));

        let (left, right) =
            match select_pair_with_origin(&active_sel, other_sel.as_ref(), active == 0) {
                Ok(pair) => pair,
                Err(error) => return DiffPlan::Warn(error.into()),
            };
        // 各項目は**出所のペイン**で解決する（左右の FS が違うことがある）。出所は選定が返す
        // ——ここで規則から再導出すると、規則を変えたときにクラウドの項目をローカルのペインで
        // 解いてしまう。反対側から来た項目があるなら `other` は必ず `Some`。
        let pane_of = |picked: &Picked<FileItem>| {
            if picked.from_active {
                active
            } else {
                other.unwrap_or(active)
            }
        };
        let (left_pane, right_pane) = (pane_of(&left), pane_of(&right));

        // ごみ箱の項目は開かない（#1672）。行のパスは実在するローカルパスなので、塞がないと
        // 削除済みファイルが差分ツールで開く。`E` / `X` と同じ述語。
        if [&left.item, &right.item]
            .iter()
            .any(|item| crate::domain::virtual_path::is_recycle_bin_internal_path(&item.path))
        {
            return DiffPlan::Warn(DiffBlocked::InRecycleBin);
        }

        let left_side = match Self::resolve_side(state, left_pane, &left.item) {
            Ok(side) => side,
            Err(reason) => return DiffPlan::Warn(reason),
        };
        let right_side = match Self::resolve_side(state, right_pane, &right.item) {
            Ok(side) => side,
            Err(reason) => return DiffPlan::Warn(reason),
        };

        match (left_side, right_side) {
            (DiffSide::Local(left), DiffSide::Local(right)) => {
                if !diff_tool::fits(&command, &left, &right) {
                    return DiffPlan::Warn(DiffBlocked::TooLong);
                }
                DiffPlan::Local {
                    command,
                    left,
                    right,
                }
            }
            (left, right) => {
                if left.is_dir() || right.is_dir() {
                    return DiffPlan::Warn(DiffBlocked::RemoteFolder);
                }
                DiffPlan::Remote {
                    command,
                    left,
                    right,
                }
            }
        }
    }

    /// 1 ペイン分の選択状態。カーソルの `..` は除く（[`select_pair`] は `..` を知らない）。
    fn pane_selection(state: &WindowState, pane_index: usize) -> PaneSelection<FileItem> {
        PaneSelection {
            marked: state
                .ui
                .pane_manager
                .panes
                .get(pane_index)
                .map(|pane| pane.get_marked_file_items())
                .unwrap_or_default(),
            cursor: NavigationController::get_focused_item(state, pane_index)
                .filter(|item| item.file_type != FileType::ParentDir),
        }
    }

    /// 行を比較の片側へ解決する。
    ///
    /// - ローカル実体の FS → そのまま渡す。
    /// - OS シェルの名前空間（ローカル実体とは別の `as_shell_actionable` を持つ FS）→ 断る。
    ///   取得に使う `open_read` を実装していない。
    /// - それ以外（クラウド・接続型・書庫）→ 取得して渡す。
    /// - FS を引けなかった（ログは `open_target` が出す）→ 断る。
    fn resolve_side(
        state: &mut WindowState,
        pane_index: usize,
        item: &FileItem,
    ) -> Result<DiffSide, DiffBlocked> {
        let (fs, path) = FileExecuteController::open_target(state, pane_index, &item.path)
            .ok_or(DiffBlocked::Unresolvable)?;
        if is_same_shell_backend(fs.as_ref(), state.services.file_system.as_ref()) {
            Ok(DiffSide::Local(path))
        } else if fs.as_shell_actionable().is_some() {
            Err(DiffBlocked::NotFetchable)
        } else {
            Ok(DiffSide::Remote {
                fs,
                path,
                name: item.name.clone(),
                size: item.size,
                is_dir: item.is_dir(),
            })
        }
    }

    /// 差分ツールを起動する（ローカル同士の唯一の起動点）。長さの検査は [`plan`](Self::plan) 済み。
    /// 起動できたら真。失敗はここで通知する。
    fn launch(window: HWND, command: &str, left: &Path, right: &Path) -> bool {
        match diff_tool::launch_diff(command, left, right) {
            Ok(()) => true,
            Err(error) => {
                FileExecuteController::notify_error(window, &error);
                false
            }
        }
    }

    /// リモート側を含む比較。リモートの側を一時ファイルへ取得するジョブを投入し、完了通知
    /// （`op_type = FETCH_FOR_DIFF`）で [`on_fetch_complete`](Self::on_fetch_complete) が起動する。
    ///
    /// 置き場所は 1 回の比較ごとに新しいセッション（[`diff_temp`]）。ローカル実体の側は
    /// そのまま渡し、取得しない。コマンドラインの長さは一時パスが決まった時点で測る——
    /// 取得してから「長すぎる」と断ると、待たせた分が無駄になる。
    fn request_remote(state: &mut WindowState, command: String, left: DiffSide, right: DiffSide) {
        // 古いセッションの掃除は起動時だけでは足りない。常駐運用（#1441）では窓を閉じても
        // プロセスが残り、何日も「次の起動」が来ない。取得のたびにも掃除する（消すのは
        // 24 時間より古いものだけなので、これから作るセッションや開いている比較には触れない）。
        std::thread::spawn(|| {
            diff_temp::sweep_stale(
                &diff_temp::root(),
                std::time::SystemTime::now(),
                diff_temp::STALE_AFTER,
            );
        });
        let session = diff_temp::new_session_dir(&diff_temp::root());
        let mut targets = Vec::new();
        let left = Self::local_path_for(left, &session, DiffSlot::Left, &mut targets);
        let right = Self::local_path_for(right, &session, DiffSlot::Right, &mut targets);
        if !diff_tool::fits(&command, &left, &right) {
            Self::show_warning(state, Self::message(DiffBlocked::TooLong));
            return;
        }

        state.ui.current_op_label = Some(OpLabel::new(crate::fl!(
            "progress-operation-fetch-for-diff"
        )));
        // 採番された JobId に待ち情報を紐付けるため、投入したものをクロージャの外へ持ち出す
        // （ファイル検証と同じ）。Undo 文脈は登録しない（表示中の実体は何も変えない）。
        let mut submitted = None;
        FileOperationController::with_job_manager_history(state, None, |jm| {
            let id = jm.request_diff_fetch(targets);
            submitted = Some(id);
            Some(id)
        });
        if let Some(id) = submitted {
            state.ui.pending_diff_fetch.insert(
                id,
                PendingDiffFetch {
                    command,
                    left,
                    right,
                    session,
                },
            );
        }
    }

    /// 片側を差分ツールへ渡すパスにする。リモートなら取得の対象へ積み、一時パスを返す。
    fn local_path_for(
        side: DiffSide,
        session: &Path,
        slot: DiffSlot,
        targets: &mut Vec<DiffFetchTarget>,
    ) -> PathBuf {
        match side {
            DiffSide::Local(path) => path,
            DiffSide::Remote {
                fs,
                path,
                name,
                size,
                ..
            } => {
                let dest = diff_temp::slot_path(session, slot, &name);
                targets.push(DiffFetchTarget {
                    fs,
                    path,
                    name,
                    size,
                    dest: dest.clone(),
                    digest: None,
                });
                dest
            }
        }
    }

    /// 取得ジョブの完了。成功なら差分ツールを起動し、それ以外（失敗・キャンセル）なら
    /// 一時ディレクトリを消す（差分ツールへは渡っていないので、残す理由が無い）。
    ///
    /// 呼び出し側（`FileOperationController`）が進捗ダイアログを閉じた後に呼ぶ。失敗の
    /// 通知は汎用経路が済ませているので、ここでは出さない。
    pub fn on_fetch_complete(
        window: HWND,
        pending: PendingDiffFetch,
        result: &Result<(), crate::domain::error::AppError>,
    ) {
        // 起動に失敗した（`[diff] command` の誤り等）ときも、差分ツールへは渡っていないので消す。
        let launched =
            result.is_ok() && Self::launch(window, &pending.command, &pending.left, &pending.right);
        if !launched
            && let Err(e) = diff_temp::remove_session(&pending.session)
            && pending.session.exists()
        {
            log::warn!(
                "差分ツール用の一時ディレクトリを消せない（24 時間後の掃除で消える）: {:?}: {e}",
                pending.session
            );
        }
    }

    fn message(reason: DiffBlocked) -> String {
        match reason {
            DiffBlocked::NotConfigured => crate::fl!("toast-diff-not-configured"),
            DiffBlocked::TooManyMarked => crate::fl!("toast-diff-too-many"),
            DiffBlocked::OtherTooManyMarked => crate::fl!("toast-diff-other-too-many"),
            DiffBlocked::NeedsTwo => crate::fl!("toast-diff-needs-two"),
            DiffBlocked::KindMismatch => crate::fl!("toast-diff-kind-mismatch"),
            DiffBlocked::RemoteFolder => crate::fl!("toast-diff-remote-folder"),
            DiffBlocked::TooLong => crate::fl!("toast-diff-too-long"),
            DiffBlocked::NotFetchable => crate::fl!("toast-diff-not-fetchable"),
            // `run` がエラー通知へ振り分けるので、ここへは来ない（来ても案内として成り立つ
            // 文言を返す）。
            DiffBlocked::InRecycleBin | DiffBlocked::Unresolvable => {
                crate::fl!("toast-diff-not-fetchable")
            }
        }
    }

    /// 警告トーストを出す（トーストマネージャーが無いヘッドレス経路では何もしない）。
    fn show_warning(state: &mut WindowState, message: String) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state_with_fs, mk_item, push_second_pane,
    };
    use crate::tests::mocks::{MockFileSystem, MockListView};

    struct FixedConfigStore(crate::domain::config::AppConfig);

    impl crate::domain::config::ConfigStore for FixedConfigStore {
        fn load(&self) -> crate::domain::config::AppConfig {
            self.0.clone()
        }
        fn save(
            &self,
            _config: &crate::domain::config::AppConfig,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    fn state_with_cursor(command: Option<&str>) -> WindowState {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        let mut state = create_test_state_with_fs(fs);
        let config = crate::domain::config::AppConfig {
            diff: command.map(|c| crate::domain::config::DiffConfig {
                command: Some(c.to_string()),
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));
        let mock = MockListView::new();
        mock.model_items.lock().unwrap().push(mk_item("a.txt"));
        *mock.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
        state
    }

    /// 1 ペイン表示ではカーソル 1 件だけでは比較できない。起動せず「2 件要る」と断る。
    #[test]
    fn single_pane_with_one_cursor_item_needs_two() {
        let mut state = state_with_cursor(Some(r#""C:\tools\diff.exe""#));
        assert_eq!(state.ui.pane_manager.panes.len(), 1);
        assert!(matches!(
            DiffController::plan(&mut state, || None),
            DiffPlan::Warn(DiffBlocked::NeedsTwo)
        ));
    }

    /// 未設定かつ WinMerge も見つからなければ、対象の過不足より先に設定の案内を出す
    /// （`V` と同じ「未設定を最初に」）。
    #[test]
    fn not_configured_is_reported_before_the_selection() {
        let mut state = state_with_cursor(None);
        assert!(matches!(
            DiffController::plan(&mut state, || None),
            DiffPlan::Warn(DiffBlocked::NotConfigured)
        ));
    }

    /// 未設定でも WinMerge が検出できれば設定の案内ではなく選定へ進む。
    #[test]
    fn detected_winmerge_stands_in_for_the_setting() {
        let mut state = state_with_cursor(None);
        assert!(matches!(
            DiffController::plan(&mut state, || Some(PathBuf::from(
                r"C:\WinMerge\WinMergeU.exe"
            ))),
            DiffPlan::Warn(DiffBlocked::NeedsTwo)
        ));
    }

    /// 取得が失敗・キャンセルで終わったら一時ディレクトリを消す（差分ツールへは渡っていない）。
    #[test]
    fn failed_fetch_removes_the_session() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("session");
        let file = diff_temp::slot_path(&session, DiffSlot::Left, "a.txt");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"x").unwrap();
        diff_temp::mark_read_only(&file).unwrap();

        DiffController::on_fetch_complete(
            HWND::default(),
            PendingDiffFetch {
                command: "unused".to_string(),
                left: file.clone(),
                right: file.clone(),
                session: session.clone(),
            },
            &Err(crate::domain::error::AppError::OperationCancelled),
        );
        assert!(
            !session.exists(),
            "キャンセルした取得の一時ディレクトリが残っている"
        );
    }

    // ---- 2 ペイン（#1382 の再レビュー指摘: `plan` の 2 ペイン経路を固める） ----

    fn file(name: &str) -> FileItem {
        mk_item(name)
    }

    fn folder(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            std::path::PathBuf::from(format!("C:\\{name}")),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// カーソルだけを持つ一覧（マーク 0 件）をペインへ据える。
    fn put_cursor(state: &mut WindowState, pane_index: usize, item: FileItem) {
        let mock = MockListView::new();
        mock.model_items.lock().unwrap().push(item);
        *mock.item_count.lock().unwrap() = 1;
        *mock.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[pane_index]
            .active_tab_mut()
            .list_view = Some(Box::new(mock));
    }

    /// ペインのカレントの FS を差し替える（ローカル以外の場所を開いた状態）。
    fn open_fs(state: &mut WindowState, pane_index: usize, fs: Arc<dyn FileSystem>) {
        use crate::application::navigator::{NavCommit, NavKind};
        state.ui.pane_manager.panes[pane_index]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: crate::domain::virtual_path::VirtualPath::from_physical(
                    std::path::PathBuf::from("C:\\"),
                ),
                fs,
                kind: NavKind::Push,
                target_name: None,
            });
    }

    /// 左右にカーソル項目を置いた 2 ペイン。両ペインともローカル実体 FS、アクティブは右。
    fn dual(left: FileItem, right: FileItem) -> WindowState {
        let mut state = state_with_cursor(Some(r#""C:\tools\diff.exe""#));
        push_second_pane(&mut state);
        put_cursor(&mut state, 0, left);
        put_cursor(&mut state, 1, right);
        state.ui.pane_manager.set_active_pane_index(1);
        state
    }

    fn plan(state: &mut WindowState) -> DiffPlan {
        DiffController::plan(state, || None)
    }

    #[test]
    fn local_pair_in_two_panes_is_planned_as_local_left_pane_first() {
        let mut state = dual(file("a.txt"), file("b.txt"));
        let DiffPlan::Local { left, right, .. } = plan(&mut state) else {
            panic!("ローカル同士はそのまま渡すはず");
        };
        assert_eq!(left, std::path::PathBuf::from("C:\\a.txt"));
        assert_eq!(right, std::path::PathBuf::from("C:\\b.txt"));
    }

    /// アクティブが右のとき、左の項目は**左ペインの FS** で解く。取り違えるとクラウドの
    /// 項目をローカルとして渡す（または逆）。
    #[test]
    fn right_active_resolves_the_left_item_on_the_left_pane_fs() {
        let mut state = dual(file("remote.txt"), file("b.txt"));
        let remote: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        open_fs(&mut state, 0, remote.clone());

        let DiffPlan::Remote { left, right, .. } = plan(&mut state) else {
            panic!("左がリモートなら取得に回すはず");
        };
        let DiffSide::Remote { fs, name, .. } = left else {
            panic!("左はリモート側として解かれるはず");
        };
        assert_eq!(name, "remote.txt");
        assert!(
            std::ptr::eq(
                Arc::as_ptr(&fs) as *const (),
                Arc::as_ptr(&remote) as *const ()
            ),
            "左の項目は左ペインの FS で解くこと"
        );
        assert!(matches!(right, DiffSide::Local(ref p) if p == std::path::Path::new("C:\\b.txt")));
    }

    #[test]
    fn remote_folder_is_refused() {
        let mut state = dual(folder("dir"), folder("other"));
        open_fs(&mut state, 0, Arc::new(MockFileSystem::new(vec![])));
        assert!(matches!(
            plan(&mut state),
            DiffPlan::Warn(DiffBlocked::RemoteFolder)
        ));
    }

    /// ごみ箱の項目は、削除済みファイルを開かないよう事前に断る（`E` / `X` と同じ, #1672）。
    #[test]
    fn recycle_bin_item_is_refused() {
        let mut recycled = file("x.txt");
        recycled.path = std::path::PathBuf::from("C:\\$Recycle.Bin\\S-1-5-21\\$R1.txt");
        let mut state = dual(recycled, file("b.txt"));
        assert!(matches!(
            plan(&mut state),
            DiffPlan::Warn(DiffBlocked::InRecycleBin)
        ));
    }

    /// ローカル実体とは別のシェル名前空間は取得に回さない（`open_read` が無く、進捗の後に
    /// 原因の分からない読み取りエラーになる）。
    #[test]
    fn shell_namespace_item_is_not_fetched() {
        let mut state = dual(file("lib.txt"), file("b.txt"));
        open_fs(
            &mut state,
            0,
            Arc::new(MockFileSystem::new(vec![]).shell_actionable()),
        );
        assert!(matches!(
            plan(&mut state),
            DiffPlan::Warn(DiffBlocked::NotFetchable)
        ));
    }
}
