//! 条件付き削除（#2240）のコマンド本体。
//!
//! 保存したフィルター（`[[saved_filters]]`）を選び、フォルダーの配下は一致するファイルだけを
//! 階層を保って集め、直接選んだファイルも一致するものだけを対象にする——収集の規則は
//! [`FileOperationController::selection_transfer_sources_filtered_with_tag_keys`]（条件付き
//! コピー / 移動, #1451）と同じ。確認前に対象件数を確定させる走査ジョブ（`FilteredDeleteScanJob`,
//! 読み取りのみ）を投げ、完了後に確認ダイアログを出して**ごみ箱送りのみ**を投入する。フォルダー
//! 自体は決して消さない。
//!
//! 断る理由・文言は [`super::operations::filtered_refusal_message`] を共有する（動詞に依らず
//! 同じ規則）。

use super::FileOperationController;
use super::operations::filtered_refusal_message;
use crate::application::job_manager::FilteredDeleteScan;
use crate::application::job_manager::JobId;
use crate::domain::file_system::{RelativeLocation, TransferPlacement, TransferSource};
use crate::presentation::windows::main_window::app_message::ModalDialogKind;
use crate::presentation::windows::window_state::FocusedPane;
use crate::presentation::windows::window_state::OpLabel;
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::state::WindowState;
use windows::Win32::Foundation::HWND;

/// 走査ジョブの完了で引く情報。
///
/// 登録名・条件は確認ダイアログの見出しに出す（[`FileOperationController::on_filtered_delete_scan_complete`]）。
pub struct PendingFilteredDelete {
    pub collected: std::sync::Arc<std::sync::Mutex<FilteredDeleteScan>>,
    /// 選んだ保存フィルターの登録名。
    pub filter_name: String,
    /// 選んだ保存フィルターの条件式。
    pub query: String,
}

/// 横断集約一覧の行の所在（[`RelativeLocation::display`]）を、確認画面に出す所在の頭として
/// `sources[i].rel_dir` に載せる。`locations` は `sources` と同順・同数であること。
///
/// 境界形のパス（`TransferSource::path`）は使わない——Google Drive / Box では末尾のファイル
/// ID だけで、親を割り出せない（PR#2242 再レビュー）。数が揃わない、または所在の無い行は
/// 何も載せない（確認画面では名前だけになる）。
fn put_absolute_locations(sources: &mut [TransferSource], locations: &[Option<RelativeLocation>]) {
    if locations.len() != sources.len() {
        log::warn!(
            "条件付き削除: 横断集約一覧の行数 {} と転送元 {} が揃わないため所在を載せない",
            locations.len(),
            sources.len()
        );
        return;
    }
    for (source, location) in sources.iter_mut().zip(locations) {
        // ドライブ直下（`C:\`）の区切りは落とす——確認画面で `\` を足すので二重になる。
        source.rel_dir = location
            .as_ref()
            .map(|r| r.display().trim_end_matches(['\\', '/']).to_string())
            .filter(|head| !head.is_empty())
            .map(|head| vec![head])
            .unwrap_or_default();
    }
}

impl FileOperationController {
    /// `delete-filtered` の入口。選んだ保存フィルターの条件 `query` で対象を絞り、確認前走査
    /// ジョブを投入する。実際の削除は走査完了後、確認ダイアログを経て投入する
    /// （[`Self::on_filtered_delete_scan_complete`]）。
    pub fn handle_delete_filtered(
        state: &mut WindowState,
        window: HWND,
        query: &str,
        filter_name: &str,
    ) {
        // 選択が空なら黙って戻る（`handle_transfer_filtered` と同じ規則）。
        if Self::selection_operation_items(state).is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        // ごみ箱の一覧・ピンのレコード・同期フォルダーのルート（ツリーの節の行・`sync://` 一覧の行）は
        // 条件付き削除の対象にならない（`handle_delete_selection` と同じ判定だが、文言は条件付き削除専用——
        // 「削除できません」ではなく「使えません」で、通常削除へ倒れないことを伝える）。
        if Self::is_recycle_bin_list_selection(state)
            || Self::pin_record_selection(state).is_some()
            || Self::synced_root_selection(state)
        {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-filtered-delete-unsupported-location"),
            );
            LayoutController::restore_focus(state);
            return;
        }

        if let Some(message) = filtered_refusal_message(query) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &message,
            );
            LayoutController::restore_focus(state);
            return;
        }

        if Self::selection_contains_root(state) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-root-not-deletable"),
            );
            LayoutController::restore_focus(state);
            return;
        }

        // 配置は `KeepFolders` で解決する——削除に宛先は無いが、一覧が載せた所在
        // （再帰検索・検索結果の `FileItem::relative_dir`）を `rel_dir` へ写させるため。確認画面は
        // `rel_dir\name` を並べるので、別フォルダーにある同名ファイルを直接選んでも見分けられる
        // （PR#2242 レビュー P2）。`DeleteJob` は `rel_dir` を見ない。
        let cross_listing = state.ui.layout_state.last_focused_pane != FocusedPane::TreeView
            && crate::application::navigator::is_cross_fs_listing(
                state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()]
                    .get_current_path(),
            );
        let (mut sources, _tag_keys) = match Self::selection_transfer_sources_filtered_with_tag_keys(
            state,
            TransferPlacement::KeepFolders,
            query,
        ) {
            Ok(sources_and_keys) => sources_and_keys,
            Err(failure) => {
                Self::notify_source_resolve_failure(state, window, &failure);
                return;
            }
        };
        // 横断集約一覧（`tag://{id}` 等）は起点を持たず、配置は必ず `Flat` へ倒れる（所在が
        // `rel_dir` に載らない——`placement_segments` は絶対所在を捨てる）。一覧の行が持つ
        // **絶対所在の表示**（`RelativeLocation::display`, #1772。「場所」列と同じ文字列）を
        // 所在の頭として載せ、確認画面ではフルパスで見せる。走査の展開はこの `rel_dir` を土台に
        // `[フォルダー名, サブ…]` を積むので、フォルダー配下のファイルも同じ形になる。
        //
        // 境界形のパス（`source.path`）から親を割り出してはいけない——Google Drive / Box の
        // 境界形は末尾のファイル ID だけで、親を復元できない（PR#2242 再レビュー）。
        //
        // 行は `selection_sources_inner` が条件付きの転送元として選んだのと同じ関数・同じ順で
        // 引き直す（横断集約一覧は解決できない行が 1 つでもあれば全体を `Err` にするので、
        // 数も揃う）。揃わなければ所在を載せない側へ倒す。
        if cross_listing {
            let entries = Self::pane_selection_entries_matching(state, query);
            let locations: Vec<Option<RelativeLocation>> =
                entries.into_iter().map(|(_, _, rel, _)| rel).collect();
            put_absolute_locations(&mut sources, &locations);
        }
        // `..`（`ParentDir`）は対象にしない（`delete_paths_inner` と同じガード）。
        sources.retain(|s| s.name != "..");
        if sources.is_empty() {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-filtered-transfer-no-match"),
            );
            LayoutController::restore_focus(state);
            return;
        }

        if !Self::sources_writable_or_warn(state, &sources) {
            return;
        }

        let pending = PendingFilteredDelete {
            collected: std::sync::Arc::new(std::sync::Mutex::new(FilteredDeleteScan::default())),
            filter_name: filter_name.to_string(),
            query: query.to_string(),
        };
        let collected = pending.collected.clone();

        state.ui.current_op_label = Some(OpLabel::new(crate::fl!(
            "progress-operation-filtered-delete-scan"
        )));
        let mut submitted: Option<JobId> = None;
        Self::with_job_manager_history(state, None, |jm| {
            let id = jm.request_filtered_delete_scan(sources, collected);
            submitted = Some(id);
            Some(id)
        });
        if let Some(id) = submitted {
            state.ui.pending_filtered_delete.insert(id, pending);
        }
    }

    /// 走査ジョブの完了で結果を確かめ、対象があれば確認ダイアログへ進む。
    ///
    /// 呼び出し側（完了通知の汎用経路）が走査の進捗ダイアログを閉じたあとに呼ぶ——走査は
    /// `GenericNoRefresh` で進捗ダイアログとキャンセルを持つので、閉じる前に確認を出すと
    /// 進捗の上に重なる（重複ファイル検索 #879 と同じ）。確認は**開かず投函する**（#1942）。
    ///
    /// 確認は削除確認の設定（#1484）を見ずに常に出す。見出しには条件と、走査で確定した
    /// 実際に消すファイル数を載せる。
    pub fn on_filtered_delete_scan_complete(
        state: &mut WindowState,
        window: HWND,
        pending: PendingFilteredDelete,
    ) {
        let PendingFilteredDelete {
            collected,
            filter_name,
            query,
        } = pending;
        let scan = collected.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut files = scan.files;
        files.retain(|s| s.name != "..");

        if files.is_empty() {
            if let Some(toast) = &mut state.ui.toast_manager {
                use crate::presentation::components::toast_notification::ToastOptions;
                let message = crate::fl!(
                    "toast-filtered-delete-none",
                    skipped = scan.unfinished_count
                );
                toast.show(ToastOptions::info(message));
            }
            LayoutController::restore_focus(state);
            return;
        }

        // ごみ箱へ送れない異常名（#1706）は確認より前に外す（外した分はトーストで知らせる）。
        // 件数は外した後で数える——承認した数と実際に消える数をずらさない。
        let Some(files) = Self::split_off_untrashable(window, files) else {
            LayoutController::restore_focus(state);
            return;
        };

        let names: Vec<String> = files
            .iter()
            .map(|s| {
                if s.rel_dir.is_empty() {
                    s.name.clone()
                } else {
                    format!("{}\\{}", s.rel_dir.join("\\"), s.name)
                }
            })
            .collect();

        // 条件の名前は利用者入力なので、見出しに出す前に双方向制御文字を開く（#1987 と同じ理由。
        // 消す物を確かめる最後の画面で `<U+202E>` を含む登録名を開かず出すと、混同を招く名前を
        // 見せたまま「はい」を押させてしまう）。
        // 条件式も利用者入力なので同じく開く。
        let safe_filter_name = crate::domain::suspicious_name::display_safe(&filter_name);
        let safe_query = crate::domain::suspicious_name::display_safe(&query);
        let summary = crate::fl!(
            "confirmation-delete-filtered",
            name = safe_filter_name.as_ref(),
            query = safe_query.as_ref(),
            count = files.len(),
            skipped = scan.unfinished_count
        );

        Self::post_modal(
            window,
            ModalDialogKind::DeleteConfirm {
                sources: files,
                names,
                permanent: false,
                tag_keys: crate::application::tag_follow::TagSourceKeys::default(),
                summary: Some(summary),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::put_absolute_locations;
    use crate::domain::FileSystem;
    use crate::domain::file_system::{RelativeLocation, TransferSource};
    use crate::tests::mocks::MockFileSystem;
    use std::path::PathBuf;
    use std::sync::Arc;

    /// 横断集約一覧の同名ファイルは、行の絶対所在で見分ける（PR#2242 再レビュー）。
    ///
    /// Google Drive / Box の境界形パスは末尾のファイル ID だけなので、`path.parent()` から
    /// 所在を割り出す形だと空になって `\a.log` が 2 行並ぶ。所在の表示を使えば区別できる。
    ///
    /// 落ちる条件: 境界形のパスから親を割り出す（ID 形のパスで所在が空になる）。
    #[test]
    fn cross_listing_rows_use_the_location_display_not_the_boundary_path() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let mut sources = TransferSource::all_from(
            vec![PathBuf::from("1AbCdEf"), PathBuf::from("C:\\a.log")],
            vec!["a.log".to_string(), "a.log".to_string()],
            &fs,
        );
        let locations = vec![
            RelativeLocation::absolute(
                "gdrive://",
                vec![Arc::from("Projects"), Arc::from("2026")],
                '/',
            ),
            // ドライブ直下は区切りを二重にしない。
            RelativeLocation::absolute("C:\\", vec![], '\\'),
        ];

        put_absolute_locations(&mut sources, &locations);

        let heads: Vec<Vec<String>> = sources.iter().map(|s| s.rel_dir.clone()).collect();
        assert!(
            heads[0].len() == 1 && heads[0][0].ends_with("Projects/2026"),
            "ID 形のパスでも所在の表示が載る: {heads:?}"
        );
        assert_eq!(heads[1], vec!["C:".to_string()]);
    }

    /// 行数が揃わなければ何も載せない（別の行の所在を取り違えない）。
    #[test]
    fn mismatched_rows_leave_the_location_empty() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let mut sources = TransferSource::all_from(
            vec![PathBuf::from("C:\\x\\a.log")],
            vec!["a.log".to_string()],
            &fs,
        );
        put_absolute_locations(&mut sources, &[]);
        assert!(sources[0].rel_dir.is_empty());
    }
}
