//! フォルダーサイズのオンデマンド計算（#39）のコマンド本体と結果の反映。
//!
//! 選択項目の合計サイズを求めるジョブを投げ、途中経過と結果を
//! [`AppMessage::FolderSizeUpdate`] で受け取る。走査を UI スレッドで回すと、ネットワーク越しの
//! フォルダーでアプリが数十秒固まる（#1198 の轍）。
//!
//! **進捗ダイアログは出さない**（`FOLDER_SIZE` は `Dedicated`）。オンデマンドで気軽に押す操作
//! なので、押すたびにダイアログが開いては閉じるのでは使い物にならない。代わりに途中経過を
//! ステータスバーへ出し、中断は「別の場所へ移動する」「もう一度計算する」で起こす。
//!
//! 結果の出し先は 2 つある。
//!
//! - **ステータスバー**: 全対象の合計。直前に何を計算したかの読み取り口で、移動か次の計算まで残る。
//!   ただし出るのは**投入元のペイン・タブを見ているとき**だけ（`folder_size_segment`）。他の
//!   セグメントはアクティブペインのアクティブタブの話なので、そこへ別の場所の合計は混ぜない。
//! - **サイズ列**: 対象 1 件ごとの値。行に紐づくので、カーソルを動かしても残り、複数のフォルダーを
//!   順に測って見比べられる（フォルダーの行は通常 `<dir>` のまま）。
//!
//! [`AppMessage::FolderSizeUpdate`]: crate::presentation::windows::main_window::app_message::AppMessage::FolderSizeUpdate

use super::WindowState;
use crate::application::folder_size::{FolderSizeEntry, FolderSizeTarget, FolderSizeTotals};
use crate::application::item_model::format_with_commas;
use crate::application::job_manager::{FolderSizePhase, FolderSizeUpdate, JobId};
use crate::application::roles_updater::ViewId;
use crate::domain::FileSystem;
use crate::domain::file_system::FileType;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::itemviews::columns;
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use std::sync::{Arc, Mutex};

/// 進行中／直前のフォルダーサイズ計算（#39）。
///
/// ステータスバーはこれを読んで表示を組み立て、`None` なら何も出さない。
pub struct FolderSizeState {
    pub job_id: JobId,
    /// 投入元のペイン。結果をサイズ列へ載せる先。
    pub pane_index: usize,
    /// 投入元のタブ。完了までにタブを切り替えていたら列へは載せない（タブ切替は
    /// `NavKind::Replace` でナビゲーション側のキャンセル対象外のため、これが無いと
    /// **同じペインの別のタブ**へ数字を書いてしまう。#1054 / #1087 と同じ二段構え）。
    pub view_id: ViewId,
    /// 対象ごとの結果。完了通知を受けた時点で揃っている。
    pub collected: Arc<Mutex<Vec<FolderSizeEntry>>>,
    /// ここまでの合計。走査中は途中経過。
    pub totals: FolderSizeTotals,
    /// まだ走査中か。ステータスバーが「計算中」と「結果」を出し分けるのに使う。
    pub running: bool,
}

pub struct FolderSizeController;

impl FolderSizeController {
    /// `IDM_TOOLS_FOLDER_SIZE` の本体。選択項目の合計サイズ計算を投入する。
    pub fn start(state: &mut WindowState, pane_index: usize) {
        let (fs, targets) = Self::collect_targets(state, pane_index);
        if targets.is_empty() {
            Self::toast_warn(state, crate::fl!("toast-folder-size-no-target"));
            return;
        }
        let Some(view_id) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.active_tab().view_id)
        else {
            return;
        };

        // 走らせられるのは 1 本だけ。押し直しは前の計算の取り消しでもある（結果の出し先が
        // ステータスバー 1 か所しか無いので、2 本走ると数字が交互に書き換わる）。
        Self::cancel_in_flight(state);

        let collected = Arc::new(Mutex::new(Vec::new()));
        let Some(job_id) = state
            .services
            .job_manager
            .as_ref()
            .and_then(|jm| jm.request_folder_size(targets, fs, collected.clone()))
        else {
            return;
        };

        state.ui.folder_size = Some(FolderSizeState {
            job_id,
            pane_index,
            view_id,
            collected,
            totals: FolderSizeTotals::default(),
            running: true,
        });
        super::StatusUiController::update_status_info(state);
    }

    /// 走査ジョブからの通知（途中経過・完了・中断）を受ける。
    ///
    /// in-flight の `JobId` と一致しないものは、キャンセル済みの古い要求が投函した残り。
    /// 捨てないと、新しい計算の表示を古い数字が上書きする。
    pub fn handle_update(state: &mut WindowState, payload: FolderSizeUpdate) {
        let Some(current) = state.ui.folder_size.as_mut() else {
            return;
        };
        if current.job_id != payload.job_id {
            return;
        }

        match payload.phase {
            FolderSizePhase::Running => {
                current.totals = payload.totals;
            }
            FolderSizePhase::Finished => {
                current.totals = payload.totals;
                current.running = false;
                Self::apply_to_size_column(state);
            }
            // 中断は表示ごと畳む。途中までの合計を残すと、実際より小さい数字が最終値の顔で
            // 残り続ける。
            FolderSizePhase::Cancelled => {
                state.ui.folder_size = None;
            }
        }
        super::StatusUiController::update_status_info(state);
    }

    /// 進行中の計算を捨てる（移動・再計算時）。
    ///
    /// 表示も一緒に消す。移動先で前の場所の合計が残っていると、今いる場所の数字に見える。
    pub fn cancel_in_flight(state: &mut WindowState) {
        let Some(previous) = state.ui.folder_size.take() else {
            return;
        };
        if previous.running
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(previous.job_id);
        }
    }

    /// 対象ペインの現在 FS と、集計対象の項目を取り出す。
    ///
    /// フォルダーだけでなく選択中のファイルも対象にする（「選択したものは合わせて何バイトか」に
    /// 答えるため）。`..` は落とす——その `FileItem` の path は親フォルダー自身なので、
    /// フォーカスフォールバックで拾うと親フォルダー全体を測ってしまう（#1113 / #939 と同じ入口ガード）。
    fn collect_targets(
        state: &WindowState,
        pane_index: usize,
    ) -> (Arc<dyn FileSystem>, Vec<FolderSizeTarget>) {
        let pane = &state.ui.pane_manager.panes[pane_index];
        let targets = pane
            .get_selected_file_items()
            .into_iter()
            .filter(|item| item.file_type != FileType::ParentDir)
            .map(|item| FolderSizeTarget {
                path: pane
                    .get_current_path()
                    .child_for_listing_item(&item.path.to_string_lossy(), &item.name),
                is_dir: item.file_type.is_dir(),
                name: item.name,
                size: item.size,
            })
            .collect();
        (pane.get_current_fs(), targets)
    }

    /// 対象ごとの結果をサイズ列へ載せる。
    ///
    /// 行の特定は**表示 index ではなく名前**で行い、書き込みキーは安定 ID にする。走査中に
    /// 並べ替えや差分更新が入って行が動いていても、正しい行へ載せるため（#548 が避けた誤適用）。
    /// 読めなかった対象には何も書かない——0 バイトと書くと「空のフォルダー」に見える。
    fn apply_to_size_column(state: &mut WindowState) {
        let Some(current) = state.ui.folder_size.as_ref() else {
            return;
        };
        let Some(pane) = state.ui.pane_manager.panes.get(current.pane_index) else {
            return;
        };
        // 投入時と別のタブを見ているなら載せない（そのタブの行ではない）。
        if pane.active_tab().view_id != current.view_id {
            return;
        }
        let Some(list_view) = pane.active_tab().list_view.as_ref() else {
            return;
        };

        let measured: Vec<(String, u64)> = current
            .collected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(|entry| {
                entry
                    .outcome
                    .as_ref()
                    .ok()
                    .map(|totals| (entry.target.name.clone(), totals.bytes))
            })
            .collect();

        let mut updates: Vec<(usize, String)> = Vec::new();
        list_view.for_each_item(&mut |_index, stable_id, item| {
            if let Some((_, bytes)) = measured.iter().find(|(name, _)| *name == item.name) {
                updates.push((stable_id, format_with_commas(*bytes)));
            }
        });
        for (stable_id, text) in updates {
            list_view.apply_resolved_cell_text(stable_id, columns::SIZE, text);
        }
    }

    fn toast_warn(state: &mut WindowState, message: String) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
        LayoutController::restore_focus(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::FileItem;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, seed_list_with_viewport_observing_cells,
    };
    use std::path::PathBuf;

    fn dir_item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\{name}")),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn file_item(name: &str, size: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\{name}")),
            crate::domain::FileType::File,
            size,
            None,
            0,
        )
    }

    fn target(name: &str, is_dir: bool) -> FolderSizeTarget {
        FolderSizeTarget {
            path: crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from(format!(
                r"C:\{name}"
            ))),
            name: name.to_string(),
            size: 0,
            is_dir,
        }
    }

    fn entry(name: &str, bytes: u64) -> FolderSizeEntry {
        FolderSizeEntry {
            target: target(name, true),
            outcome: Ok(FolderSizeTotals {
                bytes,
                files: 1,
                ..Default::default()
            }),
        }
    }

    /// 一覧に `items` を載せ、`entries` を測り終えた状態の in-flight を据える。返すのは
    /// セルテキストの観測ハンドル。
    fn state_with_measurement(
        items: Vec<FileItem>,
        entries: Vec<FolderSizeEntry>,
    ) -> (
        WindowState,
        crate::presentation::windows::window_state::pane_test_support::CellTextsHandle,
    ) {
        let mut state = create_test_state();
        let cells = seed_list_with_viewport_observing_cells(&mut state, items, 10);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        state.ui.folder_size = Some(FolderSizeState {
            job_id: JobId::from_raw(1),
            pane_index: 0,
            view_id,
            collected: Arc::new(Mutex::new(entries)),
            totals: FolderSizeTotals::default(),
            running: true,
        });
        (state, cells)
    }

    fn finished(bytes: u64) -> FolderSizeUpdate {
        FolderSizeUpdate {
            job_id: JobId::from_raw(1),
            totals: FolderSizeTotals {
                bytes,
                files: 1,
                ..Default::default()
            },
            phase: FolderSizePhase::Finished,
        }
    }

    /// 完了で、測った対象の行のサイズ列へ値が載る。**測っていない行には何も書かない**
    /// （書くと、一覧が持つファイルサイズを計算結果で塗り替えることになる）。
    #[test]
    fn finishing_writes_the_measured_size_into_the_size_column() {
        let (mut state, cells) = state_with_measurement(
            vec![dir_item("sub"), file_item("a.txt", 10)],
            vec![entry("sub", 12_345)],
        );

        FolderSizeController::handle_update(&mut state, finished(12_345));

        let cells = cells.lock().unwrap();
        assert_eq!(
            cells.get(&(0, columns::SIZE)).map(String::as_str),
            Some("12,345"),
            "測ったフォルダーの行にカンマ区切りで載るべき: {cells:?}"
        );
        assert!(
            !cells.contains_key(&(1, columns::SIZE)),
            "測っていない行には書かない: {cells:?}"
        );
    }

    /// 読めなかった対象には何も書かない。`0` と書くと「空のフォルダー」に見え、
    /// 読めなかったことが表示から消える。
    #[test]
    fn an_unreadable_target_gets_no_cell_text() {
        let failed = FolderSizeEntry {
            target: target("sub", true),
            outcome: Err("アクセスが拒否されました".to_string()),
        };
        let (mut state, cells) = state_with_measurement(vec![dir_item("sub")], vec![failed]);

        FolderSizeController::handle_update(&mut state, finished(0));

        assert!(
            cells.lock().unwrap().is_empty(),
            "読めなかった対象のセルは空のままにすべき"
        );
    }

    /// 投入時と別のタブを見ていたら列へは載せない。載せると**同じペインの別のタブ**の行へ
    /// 数字を書く（タブ切替はナビゲーション側のキャンセル対象外なので現実に起こる）。
    #[test]
    fn a_result_for_another_tab_does_not_touch_the_column() {
        let (mut state, cells) =
            state_with_measurement(vec![dir_item("sub")], vec![entry("sub", 999)]);
        // 完了までに別のタブへ切り替わった状況を作る。
        state.ui.folder_size.as_mut().unwrap().view_id = ViewId(u64::MAX);

        FolderSizeController::handle_update(&mut state, finished(999));

        assert!(
            cells.lock().unwrap().is_empty(),
            "別タブの行へ書いてはならない"
        );
        assert!(
            !state.ui.folder_size.as_ref().unwrap().running,
            "列へ載せられなくても計算自体は終わっている"
        );
    }

    /// 古い要求の通知は捨てる。捨てないと、押し直した新しい計算の表示を前の数字が上書きする。
    #[test]
    fn an_update_from_a_stale_job_is_ignored() {
        let (mut state, _cells) =
            state_with_measurement(vec![dir_item("sub")], vec![entry("sub", 10)]);

        FolderSizeController::handle_update(
            &mut state,
            FolderSizeUpdate {
                job_id: JobId::from_raw(2),
                totals: FolderSizeTotals {
                    bytes: 999,
                    ..Default::default()
                },
                phase: FolderSizePhase::Finished,
            },
        );

        let current = state.ui.folder_size.as_ref().expect("in-flight は残るべき");
        assert_eq!(current.totals.bytes, 0, "古い通知で数字が動いてはならない");
        assert!(current.running, "古い通知で完了扱いにしてはならない");
    }

    /// 中断は表示ごと畳む。途中までの合計を残すと、実際より小さい数字が最終値の顔で残る。
    #[test]
    fn cancellation_clears_the_display() {
        let (mut state, _cells) =
            state_with_measurement(vec![dir_item("sub")], vec![entry("sub", 10)]);

        FolderSizeController::handle_update(
            &mut state,
            FolderSizeUpdate {
                job_id: JobId::from_raw(1),
                totals: FolderSizeTotals {
                    bytes: 10,
                    ..Default::default()
                },
                phase: FolderSizePhase::Cancelled,
            },
        );

        assert!(state.ui.folder_size.is_none());
    }

    // ─── ナビゲーションでの破棄（配線。`NavigationController::request_navigation` 側） ────
    //
    // 上のテスト群は `FolderSizeController` 単体の振る舞いで、「移動したら捨てる」がナビゲーションの
    // 唯一の入口に**結線されているか**は別物（#708）。ここが抜けると、移動先で前の場所の合計が
    // 「今いる場所の数字」として残り続ける。#1054 の
    // `navigation_cancels_pending_shortcut_resolution` と同型。

    /// 進行中の計算と、その in-flight `JobId` を持つ state を作る（走査は実際には走らせない）。
    fn state_with_pending_measurement() -> (WindowState, JobId) {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state_with_fs, enable_role_resolve_jobs,
        };

        let fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![
            "C:\\",
            "C:\\elsewhere",
        ]));
        let mut state = create_test_state_with_fs(fs);
        // ナビゲーションは `JobManager` が無いと列挙投入の手前で return するので、破棄の配線まで
        // 到達しない（付けないとテストが「素通りして緑」になる）。
        enable_role_resolve_jobs(&mut state);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let job_id = JobId::from_raw(7);
        state.ui.folder_size = Some(FolderSizeState {
            job_id,
            pane_index: 0,
            view_id,
            collected: Arc::new(Mutex::new(Vec::new())),
            totals: FolderSizeTotals {
                bytes: 4_096,
                ..Default::default()
            },
            running: true,
        });
        (state, job_id)
    }

    fn null_window() -> windows::Win32::Foundation::HWND {
        windows::Win32::Foundation::HWND(std::ptr::null_mut())
    }

    /// 別の場所へ移動したら計算も表示も捨てる。残すと、移動先で前の場所の合計が今いる場所の
    /// 数字に見える。
    #[test]
    fn navigation_discards_the_measurement() {
        let (mut state, _job_id) = state_with_pending_measurement();

        super::super::NavigationController::navigate_to_path(
            &mut state,
            null_window(),
            0,
            crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from("C:\\elsewhere")),
            None,
        );

        assert!(
            state.ui.folder_size.is_none(),
            "移動したら計算結果は捨てるべき"
        );
    }

    /// 同一パスの再列挙（`NavKind::Replace` ＝ `F5`・ファイル操作完了・監視由来の refresh）では
    /// 残す。ここで捨てると、**背景の自動 refresh が走っただけで数字が消える**。
    #[test]
    fn a_same_path_refresh_keeps_the_measurement() {
        let (mut state, job_id) = state_with_pending_measurement();

        let _ = super::super::NavigationController::refresh_pane(&mut state, 0, None);

        let current = state
            .ui
            .folder_size
            .as_ref()
            .expect("同一パスの再列挙で捨ててはいけない");
        assert_eq!(current.job_id, job_id);
        assert_eq!(current.totals.bytes, 4_096);
    }

    /// 捨てるのは**投入元ペインが移動したときだけ**。ペインを見ずに捨てると、別ペインを
    /// 動かしただけで走査中の計算が消える（#1106 / #1087 と同じ扱い）。
    #[test]
    fn other_panes_navigation_keeps_the_measurement() {
        use crate::presentation::windows::window_state::pane_test_support::push_second_pane;

        let (mut state, job_id) = state_with_pending_measurement();
        push_second_pane(&mut state);

        super::super::NavigationController::navigate_to_path(
            &mut state,
            null_window(),
            1,
            crate::domain::virtual_path::VirtualPath::from_physical(PathBuf::from("C:\\elsewhere")),
            None,
        );

        assert_eq!(
            state.ui.folder_size.as_ref().map(|f| f.job_id),
            Some(job_id),
            "別ペインの移動で投入元ペインの計算を捨ててはいけない"
        );
    }

    /// 走査中は途中経過を取り込み、完了扱いにはしない（ステータスバーの「計算中」表示の根拠）。
    #[test]
    fn a_running_update_advances_the_total_without_finishing() {
        let (mut state, _cells) =
            state_with_measurement(vec![dir_item("sub")], vec![entry("sub", 10)]);

        FolderSizeController::handle_update(
            &mut state,
            FolderSizeUpdate {
                job_id: JobId::from_raw(1),
                totals: FolderSizeTotals {
                    bytes: 4_096,
                    ..Default::default()
                },
                phase: FolderSizePhase::Running,
            },
        );

        let current = state.ui.folder_size.as_ref().unwrap();
        assert_eq!(current.totals.bytes, 4_096);
        assert!(current.running);
    }
}
