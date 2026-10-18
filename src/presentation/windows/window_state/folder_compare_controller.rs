//! フォルダー比較マーク（#861）のコマンド本体。
//!
//! アクティブペインの一覧を逆ペインと突き合わせ、条件ダイアログで選ばれた差分に該当する行を
//! まとめてマークする。マーク後は既存のコピー / 移動 / 削除がそのまま使えるため、これで差分
//! コピーが成立する。
//!
//! 判定は [`folder_compare`](crate::application::folder_compare) が持ち、ここは
//! 「どのペインを比較相手にするか」「ダイアログをどう挟むか」だけを担う。
//!
//! 「内容が一致」（#1349）を選んだときだけは読み取りを伴うので、同名・同サイズの組を
//! `ContentCompareJob` へ投げて戻り、完了通知（`op_type = COMPARE_CONTENT`）で続きをやる
//! （[`FolderCompareController::on_content_compare_complete`]）。結果は索引へ記録してから
//! 同期の条件と同じ 1 本のマーク経路（[`FolderCompareController::apply_marks`]）を通す。

use super::{FileOperationController, OpLabel, StatusUiController, WindowState, popup_host};
use crate::application::folder_compare::{
    CompareCriteria, ContentComparePair, ContentCompareResult, FolderIndex,
};
use crate::application::roles_updater::ViewId;
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::FileType;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::dialogs::service::DialogService;
use crate::presentation::utils::is_non_folder_listing;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;

pub struct FolderCompareController;

/// 内容比較ジョブ（#1349）の完了で引く情報。
///
/// マークは**投入した時点の 2 つの一覧**を見比べた結果なので、両方の一覧を指し示す材料を
/// 抱えておき、完了時に照合する（[`ShownListing`]）。
///
/// - 自ペインが別のフォルダーへ移っていたら、同じ名前の別物へマークが付く。
/// - 逆ペインだけが移っていても、`index`（と比べた中身）は旧フォルダーのもので、いま画面に
///   出ている相手とは違う。両ペインを見比べる操作なので、どちらが変わっても付けない。
pub struct PendingCompareMark {
    /// ジョブの収集先（内容が一致した自ペイン側の実パスと、読めなかった組の数）。
    pub collected: Arc<Mutex<ContentCompareResult>>,
    /// 逆ペインを畳んだ索引。完了時に一致した行を記録してからマークに使う。
    pub index: FolderIndex,
    pub criteria: CompareCriteria,
    /// マークを付ける側（自ペイン）の一覧。組を集めた時点のもの。
    pub own: ShownListing,
    /// 比較相手（逆ペイン）の一覧。索引を畳んだ時点のもの。
    pub other: ShownListing,
}

/// ある時点でペインに表示されていた一覧の同一性（#1349）。
///
/// タブの `view_id` とパスの組で見る。タブを切り替えれば `view_id` が、同じタブで別の
/// フォルダーへ移ればパスが変わる。
#[derive(Clone, Debug, PartialEq)]
pub struct ShownListing {
    pub pane: usize,
    pub view_id: ViewId,
    pub path: VirtualPath,
}

impl ShownListing {
    fn capture(state: &WindowState, pane: usize) -> Option<Self> {
        let p = state.ui.pane_manager.panes.get(pane)?;
        Some(Self {
            pane,
            view_id: p.active_tab().view_id,
            path: p.get_current_path().clone(),
        })
    }

    /// いまも同じ一覧がそのペインに出ているか。
    fn is_still_shown(&self, state: &WindowState) -> bool {
        Self::capture(state, self.pane).as_ref() == Some(self)
    }
}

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
    /// 内容比較（#1349）で逆ペイン側を開く FS。**索引を畳んだのと同じ時点**で取る——相手の
    /// パスは索引から出るので、モーダル中にペインが動いても索引の中身と食い違わない。
    /// 自ペイン側の FS は組（行）を集めるのと同じ時点で取る（`start_content_compare`）。
    other_fs: Arc<dyn FileSystem>,
    /// 索引を畳んだ時点の逆ペインの一覧。内容比較の完了時に、まだ同じものが出ているかを見る。
    other_listing: ShownListing,
    /// ダイアログを開く時点の自ペインの一覧。閉じた後にまだ同じものが出ているかを見る（#2283）。
    own_listing: ShownListing,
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
    fn compare_request(state: &mut WindowState) -> Option<CompareRequest> {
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

        // 実体のフォルダーでない一覧（合成ビュー `search://` / `tag://{id}`・セクション見出し
        // `pinned://` 等・合成ルート・ごみ箱・PC のようなファイルシステムでない Shell 名前空間、
        // `is_non_folder_listing`）はどちら側でも比較しない（#2283 / #2289 / #2298）。
        //
        // 比較は逆ペインの相手を**名前**で引く。自ペインが合成ビューだと、別フォルダーの同名
        // ファイル（`x\readme.txt` と `y\readme.txt`）がすべて逆ペインの同じ 1 件と突き合わされる。
        // 逆ペインが合成ビューだと、同名が索引で後勝ちに 1 件へ畳まれる。セクション見出しは
        // 別々の場所にあるフォルダーを並べただけで、その名前を実フォルダーの名前と突き合わせる
        // 意味が無い。フォルダーの同期（#2256）と同じ述語で断り、両者の対象を揃える。
        if is_non_folder_listing(state.ui.pane_manager.panes[active_index].get_current_path())
            || is_non_folder_listing(state.ui.pane_manager.panes[other_index].get_current_path())
        {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-compare-synthetic-view"
                )));
            }
            return None;
        }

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
        let other_listing = ShownListing::capture(state, other_index)?;
        let own_listing = ShownListing::capture(state, active_index)?;

        Some(CompareRequest {
            active_index,
            index,
            other_path: other_pane.get_current_path().address_bar_path(),
            initial: state.ui.ui_components.compare_criteria.unwrap_or_default(),
            font: state.ui.theme_state.ui_font.unwrap_or_default(),
            dialog_service: state.services.dialog_service.clone(),
            other_fs: other_pane.get_current_fs(),
            other_listing,
            own_listing,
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
        // --- 1. 開く前: 必要な値を取り出して借用を閉じる ---
        let Some(request) =
            (unsafe { popup_host::state_of(window) }).and_then(Self::compare_request)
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
            other_fs,
            other_listing,
            own_listing,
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

        // モーダル中に非同期のペイン遷移が完了していたら付けない（#2283）。開く前の判定
        // （合成ビューでない・索引は逆ペインのもの）は開いた時点の一覧についてのもので、
        // 自ペインが検索結果へ変わっていれば同名の別ファイルへ、逆ペインが変わっていれば
        // 旧索引との比較でマークが付く。理由は内容比較の完了時（[`PendingCompareMark`]）と同じ。
        if !(own_listing.is_still_shown(state) && other_listing.is_still_shown(state)) {
            Self::toast(
                state,
                ToastOptions::warning(crate::fl!("toast-compare-view-changed")),
            );
            return;
        }

        // 「内容が一致」は比べる組が 1 つでもあればジョブへ回し、マークは完了時にまとめて
        // 付ける（同期の条件だけ先に付けると、件数のトーストが 2 回に割れ、途中で中止したときに
        // 半分だけマークされた状態が残る）。組が無ければ読むものが無いので、この場で付ける。
        let index = if criteria.content_equal {
            match Self::start_content_compare(
                state,
                ContentCompareStart {
                    active_index,
                    index,
                    criteria,
                    other_fs,
                    other_listing,
                },
            ) {
                Ok(()) => return,
                Err(index) => index,
            }
        } else {
            index
        };
        Self::apply_marks(state, active_index, &index, criteria, 0);
    }

    /// 内容比較（#1349）の組を集めてジョブを投入する。
    ///
    /// 組は**自ペインで見えている行**のうち、逆ペインに同名・同サイズのファイルがあるもの
    /// （[`FolderIndex::content_counterpart`]）。マークと同じく即時フィルターで隠れた行は
    /// 対象にしない——読まずに済むものを読まない。
    ///
    /// 投入したら `Ok(())`。組が 0 件・ビューが無い・投入できなかったときは索引を返し
    /// （`Err(index)`）、呼び出し側がその場でマークする。
    fn start_content_compare(
        state: &mut WindowState,
        start: ContentCompareStart,
    ) -> Result<(), FolderIndex> {
        let ContentCompareStart {
            active_index,
            index,
            criteria,
            other_fs,
            other_listing,
        } = start;
        let Some(pane) = state.ui.pane_manager.panes.get(active_index) else {
            return Err(index);
        };
        // 自ペイン側の FS は**行を集めるのと同じ時点**で取る。モーダル中に一覧が変わった場合は
        // 呼び出し側が先に断っている（#2283）が、行と FS の出どころを同じ時点に揃えておけば、
        // 片方だけ古い（行は新しい一覧・FS は旧フォルダー）組み合わせにはならない。
        let own_fs = pane.get_current_fs();
        let tab = pane.active_tab();
        let Some(view) = tab.list_view.as_ref() else {
            return Err(index);
        };
        let mut pairs = Vec::new();
        view.for_each_item(&mut |_, _, item| {
            if let Some(other) = index.content_counterpart(item) {
                pairs.push(ContentComparePair {
                    name: item.name.clone(),
                    own_path: item.path.clone(),
                    other_path: other.path.to_path_buf(),
                    size: item.size,
                });
            }
        });
        if pairs.is_empty() {
            return Err(index);
        }
        let Some(own_listing) = ShownListing::capture(state, active_index) else {
            return Err(index);
        };

        let collected = Arc::new(Mutex::new(ContentCompareResult::default()));
        let job_collected = collected.clone();
        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("op-compare-content-title")));
        // 採番された JobId に待ち情報を紐付けるため、投入したものをクロージャの外へ持ち出す
        // （重複ファイル検索と同じ）。Undo 文脈は登録しない（読むだけで何も変えない）。
        let mut submitted = None;
        FileOperationController::with_job_manager_history(state, None, |jm| {
            let id = jm.request_content_compare(pairs, own_fs, other_fs, job_collected);
            submitted = Some(id);
            Some(id)
        });
        let Some(id) = submitted else {
            return Err(index);
        };
        state.ui.pending_compare_mark.insert(
            id,
            PendingCompareMark {
                collected,
                index,
                criteria,
                own: own_listing,
                other: other_listing,
            },
        );
        Ok(())
    }

    /// 内容比較ジョブ（#1349）の完了で、一致した組を索引へ記録してからマークする。
    ///
    /// 呼び出し側（`FileOperationController`）が進捗ダイアログを閉じたあとに呼ぶ。
    ///
    /// - **中止**: 何もマークしない（トーストで知らせる）。途中までの結果で付けると、調べて
    ///   いない組が「一致しない」側に紛れる。
    /// - **その他の失敗**: エラー通知は汎用経路が出すので、ここは何もしない。
    /// - **投入後にどちらかのペインの一覧が変わった**（タブ・フォルダー）: 付けない。理由は
    ///   [`PendingCompareMark`]。
    pub fn on_content_compare_complete(
        state: &mut WindowState,
        pending: PendingCompareMark,
        result: &Result<(), AppError>,
    ) {
        match result {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => {
                Self::toast(
                    state,
                    ToastOptions::info(crate::fl!("toast-compare-cancelled")),
                );
                return;
            }
            Err(_) => return,
        }
        let PendingCompareMark {
            collected,
            mut index,
            criteria,
            own,
            other,
        } = pending;
        if !(own.is_still_shown(state) && other.is_still_shown(state)) {
            Self::toast(
                state,
                ToastOptions::warning(crate::fl!("toast-compare-view-changed")),
            );
            return;
        }
        let outcome = std::mem::take(&mut *collected.lock().unwrap_or_else(|e| e.into_inner()));
        // 行（自ペイン側の実パス）で記録する。名前で記録すると、検索結果の同名の別の行へ
        // 判定が乗り移る（`FolderIndex::record_content_equal`）。
        for own_path in &outcome.equal {
            index.record_content_equal(own_path);
        }
        Self::apply_marks(state, own.pane, &index, criteria, outcome.unreadable.len());
    }

    /// 条件に該当する行をマークし、件数を知らせる。同期の条件だけのときも、内容比較の完了後も
    /// ここを通る（判定の分岐を 1 本に保つ）。
    ///
    /// `unreadable` は内容比較で読めなかった組の数。0 でなければ別のトーストで知らせる——
    /// それらは「一致しない」と確かめたのではなく、確かめられなかっただけなので。
    fn apply_marks(
        state: &mut WindowState,
        active_index: usize,
        index: &FolderIndex,
        criteria: CompareCriteria,
        unreadable: usize,
    ) {
        let Some(active_view) = state
            .ui
            .pane_manager
            .panes
            .get(active_index)
            .and_then(|pane| pane.active_tab().list_view.as_ref())
        else {
            return;
        };
        active_view.mark_by_compare(index, criteria);

        // 該当 0 件のときは画面が何も変わらず「効いていない」ように見えるため、件数を必ず出す。
        let mut matched = 0usize;
        active_view.for_each_item(&mut |_, _, item| {
            if item.file_type != FileType::ParentDir && index.diff_of(item).matches(criteria) {
                matched += 1;
            }
        });
        Self::toast(
            state,
            ToastOptions::info(crate::fl!("toast-compare-marked", count = matched)),
        );
        if unreadable > 0 {
            Self::toast(
                state,
                ToastOptions::warning(crate::fl!("toast-compare-unreadable", count = unreadable)),
            );
        }
        StatusUiController::update_status_bar(state);
    }

    fn toast(state: &mut WindowState, options: ToastOptions) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(options);
        }
    }
}

/// [`FolderCompareController::start_content_compare`] の材料。
struct ContentCompareStart {
    active_index: usize,
    index: FolderIndex,
    criteria: CompareCriteria,
    other_fs: Arc<dyn FileSystem>,
    other_listing: ShownListing,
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
                flatten_separator: None,
                copy_acl: None,
                move_acl: None,
                preserve_dir_timestamps: None,
                parallel_transfers: None,
                verify_after_copy: None,
                verify_after_move: None,
                attention_flash_taskbar: None,
                attention_restore_minimized: None,
                paste_name_format: None,
                clipboard_history_size: None,
                unattended: None,
                timestamp_tolerance_secs: secs,
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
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
