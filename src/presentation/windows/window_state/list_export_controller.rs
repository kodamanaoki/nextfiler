//! 一覧の CSV/TSV エクスポート（#1366）のコマンド本体。
//!
//! 流れ:
//!
//! 1. [`start`](ListExportController::start)（`export-list` の腕）— 押した時点の対象を確定し、
//!    [`ModalDialogKind::ExportList`] を投函する。
//! 2. [`open`](ListExportController::open)（配送先）— オプションダイアログ → 保存先の選択。
//! 3. [`submit`](ListExportController::submit) — `ExportListJob`（Concurrent レーン）を投入する。
//!    走査も書き出しも裏で行う（書き出し先が NAS だと UI スレッドを止めるため、再帰の有無に
//!    かかわらずジョブへ出す）。
//! 4. [`on_complete`](ListExportController::on_complete) — 完了通知で件数をトーストに出す。
//!
//! 行の整形は [`list_export`](crate::application::list_export)、走査と書き出しは
//! `ExportListJob` が持つ。ここは「何を対象にするか」「ダイアログをどう挟むか」だけを担う。

use super::{FileOperationController, OpLabel, WindowState, popup_host};
use crate::application::job_manager::{ExportOutcome, ExportTarget, JobId};
use crate::application::list_export::ExportOptions;
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::FileItem;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::dialogs::export_list_dialog::{ExportDialogRequest, Recursion};
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

/// 押した時点で確定した対象（[`ModalDialogKind::ExportList`] が運ぶ）。
pub struct ExportRequest {
    /// 書き出す行（表示順）。フォルダーの `source` は再帰で降りる手段で、降りられないときは
    /// 全行 `None`（その場合 `dialog.recursion` がその理由）。
    pub targets: Vec<ExportTarget>,
    /// ダイアログに出す対象の素性。
    pub dialog: ExportDialogRequest,
}

/// 実行中の書き出しジョブの結果の受け皿と書き出し先。完了通知でこのエントリを引いて
/// トーストに出す。
pub struct PendingExportList {
    pub outcome: Arc<Mutex<ExportOutcome>>,
    pub dest: PathBuf,
}

pub struct ListExportController;

impl ListExportController {
    /// `IDM_TOOLS_EXPORT_LIST` の本体。書き出すものが 1 件も無ければ開かずトーストで返す
    /// （空のファイルを作るだけの操作になるため。#1467 と同じ判断）。
    ///
    /// **対象はここで確定させる。** 配送先で数え直すと、投函から配送までの間に挟まった列挙の
    /// 完了で**別の一覧**を書き出しうる（#1467 と同じ理由）。
    pub(crate) fn start(state: &mut WindowState, window: HWND, pane_index: usize) {
        match Self::export_modal(state, pane_index) {
            Some(kind) => {
                post_app_message(window, AppMessage::ShowModalDialog(kind));
            }
            None => {
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(ToastOptions::info(crate::fl!("toast-export-list-none")));
                }
            }
        }
    }

    /// 投函する材料を組む。書き出すものが無ければ `None`。
    ///
    /// 配送先は `DialogService` 越しにしか開かないので足場から回せるが、対象の決め方（チェック
    /// か全行か・`..` を落とす）はここで閉じているので、入口のテストはここを叩く。降りる手段の
    /// 決め方は [`build_targets`] が持つ。
    pub(crate) fn export_modal(
        state: &mut WindowState,
        pane_index: usize,
    ) -> Option<ModalDialogKind> {
        let pane = state.ui.pane_manager.panes.get_mut(pane_index)?;
        let (items, from_checked) = pane.active_tab().list_view.as_ref()?.export_targets();
        if items.is_empty() {
            return None;
        }
        let current = pane.get_current_path().clone();
        let mode = DescentMode::of(&current, pane.get_current_fs());
        let navigator = &mut pane.active_tab_mut().navigator;
        let (targets, recursion) =
            build_targets(items, mode, &current, |vpath| navigator.resolve_fs(vpath));
        let has_dirs = targets.iter().any(|t| t.item.is_dir());
        let dialog = ExportDialogRequest {
            item_count: targets.len(),
            from_checked,
            has_dirs,
            recursion,
        };
        Some(ModalDialogKind::ExportList {
            request: Box::new(ExportRequest { targets, dialog }),
        })
    }

    /// オプションダイアログと保存先の選択を出し、確定したらジョブを投入する
    /// （[`ModalDialogKind::ExportList`] の配送先）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）:
    /// 1. **開く前**——フォントとサービスを**値で**取る。
    /// 2. **モーダル中**——借用ゼロ（オプションダイアログと `IFileDialog::Show` の 2 つ）。
    /// 3. **閉じた後**——取り直して投入する。
    ///
    /// # Safety
    ///
    /// `window` はメインウィンドウで、UI スレッドから呼ぶこと。
    pub unsafe fn open(window: HWND, request: ExportRequest) {
        // --- 1. 開く前 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let h_font = state.ui.theme_state.ui_font.unwrap_or_default();
        let dialog_service = state.services.dialog_service.clone();

        // --- 2. モーダル中: `WindowState` の借用はゼロ ---
        let chosen = dialog_service
            .show_export_list_dialog(window, &request.dialog, &ExportOptions::default(), h_font)
            .and_then(|options| {
                dialog_service
                    .choose_export_list_path(window, options.format)
                    .map(|dest| (options, dest))
            });

        // --- 3. 閉じた後: 取り直してから続きをやる ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if let Some((options, dest)) = chosen {
            Self::submit(state, request, options, dest);
        }
        LayoutController::restore_focus(state);
    }

    /// 書き出しジョブを投入し、完了で引く受け皿を控える。
    pub(crate) fn submit(
        state: &mut WindowState,
        request: ExportRequest,
        options: ExportOptions,
        dest: PathBuf,
    ) -> Option<JobId> {
        let outcome = Arc::new(Mutex::new(ExportOutcome::default()));
        let outcome_for_job = outcome.clone();
        let target_label = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-export-list")).with_target(target_label),
        );
        let dest_for_job = dest.clone();
        // Undo 文脈は登録しない（既存の実体は変えず、書き出したファイルは利用者が選んだ成果物）。
        let job_id = FileOperationController::with_job_manager_history(state, None, |jm| {
            Some(jm.request_export_list(
                request.targets,
                options,
                Arc::new(display_path),
                dest_for_job,
                outcome_for_job,
            ))
        });
        if let Some(id) = job_id {
            state
                .ui
                .pending_export_list
                .insert(id, PendingExportList { outcome, dest });
        }
        job_id
    }

    /// 書き出しジョブの完了で件数を知らせる。
    ///
    /// 成功のときだけ出す——失敗はエラー通知（汎用経路）が、キャンセルは利用者の意思が
    /// 表している。読めなかったフォルダーがあれば、その数を添えた警告にする（書き出した
    /// ファイルは読めた分だけの**不完全な一覧**で、それを黙って成功と言ってはいけない）。
    pub fn on_complete(
        state: &mut WindowState,
        pending: PendingExportList,
        result: &Result<(), AppError>,
    ) {
        if let Some(toast) = completion_toast(&pending, result)
            && let Some(manager) = &mut state.ui.toast_manager
        {
            manager.show(toast);
        }
    }
}

/// 完了の知らせ（[`ListExportController::on_complete`] の判断部分）。出さないなら `None`。
pub(crate) fn completion_toast(
    pending: &PendingExportList,
    result: &Result<(), AppError>,
) -> Option<ToastOptions> {
    if result.is_err() {
        return None;
    }
    let outcome = pending
        .outcome
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let file = pending
        .dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Some(if outcome.unreadable > 0 {
        ToastOptions::warning(crate::fl!(
            "toast-export-list-partial",
            count = outcome.rows,
            file = file,
            unreadable = outcome.unreadable
        ))
    } else {
        ToastOptions::info(crate::fl!(
            "toast-export-list-done",
            count = outcome.rows,
            file = file
        ))
    })
}

/// 「パス」列の文字列。クリップボードへのパスのコピー（`path_text`）と同じ規則で、
/// ローカルは実パス、アーカイブ内・クラウド・接続型 FS は正規 URL / webUrl になる。
///
/// `location` は**その行の所在**（ジョブが組む。[`DisplayPathFn`](crate::application::list_export::DisplayPathFn)）。
/// 項目の `path` は FS 境界のパスで、SFTP などではスキームが落ちているので、ここでは読まない。
///
/// ジョブのスレッドから呼ばれる（配下の行もこれで作る）。`path_text` は `VirtualPath` を
/// 文字列にするだけで UI の状態に触れない。
pub(crate) fn display_path(location: &VirtualPath, item: &FileItem) -> String {
    crate::presentation::itemviews::clipboard::path_text::path_text(
        location,
        item.is_dir(),
        item.subkind,
    )
}

/// フォルダーの配下へ降りる手段の決め方（一覧の種類で決まる）。
pub(crate) enum DescentMode {
    /// 通常の一覧。ペインの現在 FS で、項目のパスのまま降りる。
    PaneFs(Arc<dyn FileSystem>),
    /// 項目ごとに FS を引く一覧——横断集約一覧（`pinned://` / `tag://{id}`）とセクション
    /// 見出しの一覧（`drives://` / `cloud://` / `wsl://` 等）。後者のペイン FS は自分の
    /// ルート以外を列挙しない（#660 の無限再帰よけ）ので、ペイン FS では必ず失敗する。
    PerItem,
    /// 検索結果。降りない（[`Recursion::SearchResults`]）。
    Search,
}

impl DescentMode {
    pub(crate) fn of(current: &VirtualPath, pane_fs: Arc<dyn FileSystem>) -> Self {
        if current.is_search() {
            return Self::Search;
        }
        let section = matches!(current, VirtualPath::Physical(p)
            if crate::application::navigator::is_section_root(&p.to_string_lossy()));
        if section || crate::application::navigator::is_cross_fs_listing(current) {
            Self::PerItem
        } else {
            Self::PaneFs(pane_fs)
        }
    }
}

/// 対象の行に、フォルダーなら配下へ降りる手段（FS とその FS 上のパス）を付ける。
///
/// **項目ごとに引く一覧で 1 件でも引けなければ、再帰そのものを無効にする**（全行の手段を
/// 外す）——引けた分だけ降りると、利用者が選んだうちの一部のフォルダーだけが黙って中身抜きに
/// なる。`resolve` は `Navigator::resolve_fs`（テストでは差し替える）。
///
/// 各行の所在（[`ExportTarget::location`]）もここで確定する。`PerItem` の行は正規 URL を
/// 持つのでそれを読み、それ以外は `current`（検索なら基点）から組む——行の `path` は FS 境界の
/// パスで、接続型 FS・アーカイブでは `from_string` で読むとスキームが落ちる（#2434）。
pub(crate) fn build_targets(
    items: Vec<FileItem>,
    mode: DescentMode,
    current: &VirtualPath,
    mut resolve: impl FnMut(&VirtualPath) -> Result<Arc<dyn FileSystem>, AppError>,
) -> (Vec<ExportTarget>, Recursion) {
    let mut recursion = match mode {
        DescentMode::Search => Recursion::SearchResults,
        _ => Recursion::Available,
    };
    let mut targets = Vec::with_capacity(items.len());
    for item in items {
        let location = match &mode {
            DescentMode::PerItem => VirtualPath::from_string(&item.path.to_string_lossy()),
            DescentMode::PaneFs(_) | DescentMode::Search => {
                crate::application::navigator::row_location_of(current, &item.path)
            }
        };
        let source = match &mode {
            _ if !item.is_dir() => None,
            DescentMode::Search => None,
            DescentMode::PaneFs(fs) => Some((fs.clone(), item.path.clone())),
            DescentMode::PerItem => match resolve(&location) {
                Ok(fs) => Some((fs, location.fs_boundary_path())),
                Err(e) => {
                    log::warn!(
                        "一覧エクスポート: 項目 {} の FS を解決できない: {e}",
                        item.name
                    );
                    recursion = Recursion::Unresolvable;
                    None
                }
            },
        };
        targets.push(ExportTarget {
            item,
            location,
            source,
        });
    }
    if recursion != Recursion::Available {
        for target in &mut targets {
            target.source = None;
        }
    }
    (targets, recursion)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileType;
    use crate::tests::mocks::MockFileSystem;

    fn item(path: &str, file_type: FileType) -> FileItem {
        let name = path.rsplit(['\\', '/']).next().unwrap_or(path).to_string();
        FileItem::new(name, PathBuf::from(path), file_type, 1, None, 0)
    }

    fn local_current() -> VirtualPath {
        VirtualPath::from_string(r"C:\work")
    }

    fn mock_fs() -> Arc<dyn FileSystem> {
        Arc::new(MockFileSystem::new(vec![]))
    }

    /// 項目ごとに引く一覧で 1 件でも引けなければ、引けた行の手段も外して再帰を無効にする。
    #[test]
    fn one_unresolvable_folder_disables_recursion_for_every_row() {
        let (targets, recursion) = build_targets(
            vec![
                item(r"C:\ok", FileType::Directory),
                item("gdrive://zzz:missing", FileType::Directory),
            ],
            DescentMode::PerItem,
            &local_current(),
            |vpath| {
                if vpath.to_canonical_url().starts_with("gdrive") {
                    Err(AppError::PathNotFound("unresolvable".to_string()))
                } else {
                    Ok(mock_fs())
                }
            },
        );
        assert_eq!(recursion, Recursion::Unresolvable);
        assert!(
            targets.iter().all(|t| t.source.is_none()),
            "引けた行だけ降りると一部のフォルダーが黙って中身抜きになる"
        );
    }

    /// 項目ごとに引く一覧で全部引ければ、フォルダーにだけ手段が付く。ファイルは引かない。
    #[test]
    fn per_item_listing_resolves_only_folders() {
        let mut asked = Vec::new();
        let (targets, recursion) = build_targets(
            vec![
                item(r"C:\dir", FileType::Directory),
                item(r"C:\a.txt", FileType::File),
            ],
            DescentMode::PerItem,
            &local_current(),
            |vpath| {
                asked.push(vpath.to_canonical_url());
                Ok(mock_fs())
            },
        );
        assert_eq!(recursion, Recursion::Available);
        assert_eq!(asked.len(), 1, "ファイルの FS は引かない: {asked:?}");
        assert!(targets[0].source.is_some());
        assert!(targets[1].source.is_none());
    }

    /// 検索結果では降りない（ヒットした配下の行と重複するため）。
    #[test]
    fn search_results_never_descend() {
        let (targets, recursion) = build_targets(
            vec![item(r"C:\dir", FileType::Directory)],
            DescentMode::Search,
            &local_current(),
            |_| panic!("検索結果で FS を引いてはならない"),
        );
        assert_eq!(recursion, Recursion::SearchResults);
        assert!(targets[0].source.is_none());
    }

    /// セクション見出しの一覧（`drives://`）は項目ごとに引く側へ入る。ペイン FS
    /// （`SectionRootFileSystem`）は自分のルート以外を列挙しないので、そのまま降りると
    /// 全行が「読めなかった」になる。
    #[test]
    fn section_listing_resolves_per_item() {
        let drives = VirtualPath::from_string("drives://");
        assert!(matches!(
            DescentMode::of(&drives, mock_fs()),
            DescentMode::PerItem
        ));
        let local = VirtualPath::from_string(r"C:\work");
        assert!(matches!(
            DescentMode::of(&local, mock_fs()),
            DescentMode::PaneFs(_)
        ));
    }

    fn sftp_current() -> VirtualPath {
        VirtualPath::from_string("sftp://alice@host:22/home/alice")
    }

    /// 通常の一覧（SFTP）: 行の `path` は境界パスだが、所在はカレントから組まれて Sftp になる
    /// （`from_string` で読むと Physical に化けてスキームが落ちる、#2434）。
    #[test]
    fn pane_fs_row_location_is_built_from_the_current_location() {
        let (targets, _) = build_targets(
            vec![item("/home/alice/dir", FileType::Directory)],
            DescentMode::PaneFs(mock_fs()),
            &sftp_current(),
            |_| panic!("PaneFs では FS を引かない"),
        );
        assert_eq!(
            targets[0].location,
            VirtualPath::from_string("sftp://alice@host:22/home/alice/dir")
        );
        assert!(matches!(targets[0].location, VirtualPath::Sftp { .. }));
    }

    /// 検索結果（基点が SFTP）: 所在は基点から組まれる。
    #[test]
    fn search_row_location_is_built_from_the_search_base() {
        let current = VirtualPath::Search {
            base: Box::new(sftp_current()),
            query: Box::new(crate::domain::virtual_path::SearchQuery::new("x")),
        };
        let (targets, _) = build_targets(
            vec![item("/home/alice/dir/a.txt", FileType::File)],
            DescentMode::Search,
            &current,
            |_| panic!("検索結果で FS を引いてはならない"),
        );
        assert_eq!(
            targets[0].location,
            VirtualPath::from_string("sftp://alice@host:22/home/alice/dir/a.txt")
        );
    }

    /// 項目ごとに引く一覧: 行の `path` は正規 URL なので、そのまま所在になる。
    #[test]
    fn per_item_row_location_is_the_row_url() {
        let url = "sftp://alice@host:22/home/alice/dir";
        let (targets, _) = build_targets(
            vec![item(url, FileType::Directory)],
            DescentMode::PerItem,
            &local_current(),
            |_| Ok(mock_fs()),
        );
        assert_eq!(targets[0].location, VirtualPath::from_string(url));
        assert!(matches!(targets[0].location, VirtualPath::Sftp { .. }));
    }

    /// 完了の知らせ: 成功は info、読めない枝があれば warning、失敗・キャンセルは出さない。
    #[test]
    fn completion_toast_reflects_the_outcome() {
        use crate::presentation::components::toast_notification::ToastKind;

        let pending = |rows, unreadable| PendingExportList {
            outcome: Arc::new(Mutex::new(ExportOutcome { rows, unreadable })),
            dest: PathBuf::from(r"C:\out\list.csv"),
        };
        let ok = completion_toast(&pending(3, 0), &Ok(())).expect("成功は知らせる");
        assert!(matches!(ok.kind, ToastKind::Info));
        let partial = completion_toast(&pending(3, 2), &Ok(())).expect("部分成功も知らせる");
        assert!(
            matches!(partial.kind, ToastKind::Warning),
            "読めなかったフォルダーがあるのに成功と言ってはならない"
        );
        assert!(completion_toast(&pending(3, 0), &Err(AppError::OperationCancelled)).is_none());
    }
}
