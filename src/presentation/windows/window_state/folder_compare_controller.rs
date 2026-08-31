//! フォルダー比較マーク（#861）のコマンド本体。
//!
//! アクティブペインの一覧を逆ペインと突き合わせ、条件ダイアログで選ばれた差分に該当する行を
//! まとめてマークする。マーク後は既存のコピー / 移動 / 削除がそのまま使えるため、これで差分
//! コピーが成立する。
//!
//! 判定は [`folder_compare`](crate::application::folder_compare) が持ち、ここは
//! 「どのペインを比較相手にするか」「ダイアログをどう挟むか」だけを担う。

use super::{StatusUiController, WindowState, popup_host};
use crate::application::folder_compare::{CompareCriteria, FolderIndex};
use crate::domain::file_system::FileType;
use crate::presentation::dialogs::service::DialogService;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;

pub struct FolderCompareController;

/// 条件ダイアログを開く前（区間 1）に揃えた材料（#1942）。
///
/// `WindowState` を借りたものは 1 つも入らない——[`FolderIndex`] は畳んだ時点で独立した値に
/// なっているので、モーダルループを跨いで持てる。
struct CompareRequest {
    /// マークを付ける側のペイン（押した時点のアクティブ）。
    active_index: usize,
    /// 逆ペインを畳んだ索引。
    index: FolderIndex,
    /// ダイアログに出す比較相手のパス。
    other_path: String,
    /// チェックボックスの初期値（前回選んだ条件）。
    initial: CompareCriteria,
    font: HFONT,
    dialog_service: Arc<dyn DialogService>,
    window: HWND,
}

impl FolderCompareController {
    /// 更新日時を「同時刻」とみなす許容差を設定から解く（#1485）。
    ///
    /// **比較の許容差を読む場所はここ 1 か所**。マーク（#861）とフォルダー同期（#940）は同じ
    /// [`FolderIndex`] を通るので、片方だけ別の窓口から読むと、同じ 2 つのフォルダーを見比べた
    /// 結果がマークと同期プレビューで食い違う。`config_repository` 未設定（テスト）は既定。
    pub fn timestamp_tolerance(
        state: &WindowState,
    ) -> crate::domain::timestamp_tolerance::TimestampTolerance {
        state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load().timestamp_tolerance())
            .unwrap_or_default()
    }

    /// `compare-mark`（`IDM_COMPARE_MARK`）の入口。
    ///
    /// ダイアログは投函して開く（#1942）。ここで開くと `run_modal_loop` の中へ
    /// `&mut WindowState` を持ち込むことになる。**材料は載せない**——比較する 2 ペインも
    /// 索引も `WindowState` から取り直せる。
    pub fn mark_differences(window: HWND) {
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::FolderCompare),
        );
    }

    /// 条件ダイアログを開く前（区間 1）に、逆ペインの索引と表示材料を値で揃える。
    ///
    /// 2 ペイン表示でなければ toast で知らせて `None`（比較相手が無いため）。
    fn compare_request(state: &mut WindowState, window: HWND) -> Option<CompareRequest> {
        use crate::presentation::components::toast_notification::ToastOptions;

        if state.ui.pane_manager.panes.len() < 2 {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-compare-needs-dual"
                )));
            }
            return None;
        }
        let active_index = state.ui.pane_manager.active_pane_index();
        let other_index = if active_index == 0 { 1 } else { 0 };

        // 逆ペインの一覧を索引へ畳む。走査はモデル上の参照を渡すため、大きなフォルダーでも
        // `FileItem` の全件クローンは起きない。畳んだ [`FolderIndex`] は `WindowState` を
        // **借りていない**ので、そのままモーダルを跨いで持てる。
        let other_pane = &state.ui.pane_manager.panes[other_index];
        let other_view = other_pane.active_tab().list_view.as_ref()?;
        // 名前照合の同一性規則は両ペインの FS 能力から決める（#970 の規約に従い、判定側で
        // 独自に小文字化しない）。ペインごとに別の FS を開いていることがあるため両方見る。
        let case = state.ui.pane_manager.panes[active_index]
            .get_current_fs()
            .name_equivalence()
            .stricter(other_pane.get_current_fs().name_equivalence());
        let mut index = FolderIndex::new(case, Self::timestamp_tolerance(state));
        // 相手側は**フィルターを無視した全項目**で索引する。逆ペインで `*.jpg` を絞り込んだまま
        // 比較すると、隠れているだけの `a.txt` が索引に無く「逆ペインに無い」と誤マークされ、
        // そのまま差分コピーへ進んでしまうため（自ペイン側は逆に、見えている行だけをマークする
        // ＝操作対象が画面から読み取れる状態を保つ）。
        other_view.for_each_unfiltered_item(&mut |item| index.add(item));

        Some(CompareRequest {
            active_index,
            index,
            other_path: other_pane.get_current_path().address_bar_path(),
            initial: state.ui.ui_components.compare_criteria.unwrap_or_default(),
            font: state.ui.theme_state.ui_font.unwrap_or_default(),
            dialog_service: state.services.dialog_service.clone(),
            window,
        })
    }

    /// フォルダー比較マークの本体（[`ModalDialogKind::FolderCompare`] の配送先, #1942）。
    ///
    /// 借用を「開く前 / モーダル中 / 閉じた後」の 3 区間へ割る（`popup_host` と同じ形）。
    /// ダイアログをキャンセルした場合もマークは変えない。付与は加算的で、該当しなかった行の
    /// 既存マークは外さない（[`ItemListController::on_mark_by_compare`] 参照）。
    ///
    /// [`ItemListController::on_mark_by_compare`]: crate::presentation::itemviews::controller::ItemListController::on_mark_by_compare
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn open_compare_dialog(window: HWND) {
        use crate::presentation::components::toast_notification::ToastOptions;

        // --- 1. 開く前: 必要な値を取り出して借用を閉じる ---
        let Some(request) = (unsafe { popup_host::state_of(window) })
            .and_then(|state| Self::compare_request(state, window))
        else {
            return;
        };
        let CompareRequest {
            active_index,
            index,
            other_path,
            initial,
            font,
            dialog_service,
            window,
        } = request;

        // --- 2. モーダル中: `WindowState` の借用はゼロ ---
        let criteria =
            dialog_service.show_folder_compare_dialog(window, &other_path, initial, font);

        // --- 3. 閉じた後: 取り直してから続きをやる ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(criteria) = criteria else {
            return;
        };
        // 選んだ条件は次回の初期値として覚える（同じ条件で別フォルダーを見ていく用途が主）。
        state.ui.ui_components.compare_criteria = Some(criteria);

        let Some(active_view) = state
            .ui
            .pane_manager
            .panes
            .get(active_index)
            .and_then(|pane| pane.active_tab().list_view.as_ref())
        else {
            return;
        };
        active_view.mark_by_compare(&index, criteria);

        // 該当 0 件のときは画面が何も変わらず「効いていない」ように見えるため、件数を必ず出す。
        let mut matched = 0usize;
        active_view.for_each_item(&mut |_, _, item| {
            if item.file_type != FileType::ParentDir && index.diff_of(item).matches(criteria) {
                matched += 1;
            }
        });
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::info(crate::fl!(
                "toast-compare-marked",
                count = matched
            )));
        }
        StatusUiController::update_status_bar(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{AppConfig, FileOperationsConfig};
    use crate::domain::timestamp_tolerance::TimestampTolerance;
    use crate::presentation::windows::window_state::pane_test_support::{
        FixedConfigStore, create_test_state,
    };
    use std::sync::Arc;

    fn state_with_tolerance(secs: Option<u32>) -> WindowState {
        let mut state = create_test_state();
        state.services.config_repository = Some(Arc::new(FixedConfigStore(AppConfig {
            file_operations: Some(FileOperationsConfig {
                copy_acl: None,
                move_acl: None,
                preserve_dir_timestamps: None,
                unattended: None,
                timestamp_tolerance_secs: secs,
            }),
            ..Default::default()
        })));
        state
    }

    /// 比較の許容差は設定から解かれてこの窓口に出る（#1485）。
    ///
    /// **既定でない値で測る**——既定（2 秒）で測ると、設定を読まずに `Default::default()` を
    /// 返す実装でも緑のまま通る。マーク（#861）と同期（#940）はどちらもこの 1 か所を読むので、
    /// ここが設定に届いていなければ両方が黙って既定で動く。
    #[test]
    fn the_tolerance_comes_from_the_config() {
        assert_eq!(
            FolderCompareController::timestamp_tolerance(&state_with_tolerance(Some(0))),
            TimestampTolerance::STRICT
        );
        assert_eq!(
            FolderCompareController::timestamp_tolerance(&state_with_tolerance(Some(3600))),
            TimestampTolerance::from_secs(3600)
        );
        // 未設定は既定。
        assert_eq!(
            FolderCompareController::timestamp_tolerance(&state_with_tolerance(None)),
            TimestampTolerance::default()
        );
    }

    /// `config_repository` を持たない状態（テスト・ヘッドレス）でも既定で動く。
    #[test]
    fn a_state_without_a_config_repository_falls_back_to_the_default() {
        let state = create_test_state();
        assert!(state.services.config_repository.is_none());
        assert_eq!(
            FolderCompareController::timestamp_tolerance(&state),
            TimestampTolerance::default()
        );
    }
}
