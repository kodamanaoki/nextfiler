mod context;
mod copy_dir_tree;
mod dedicated_panic;
pub(super) mod filtered_delete;
mod folder_registration;
mod operations;
mod pin;
mod similar_sort;

/// 条件付き削除（#2240）の走査待ち情報。`WindowState` のフィールド型として外からも見える
/// 必要がある。
pub use filtered_delete::PendingFilteredDelete;
/// ダイアログを開く前に確定させた材料（#1942）。`AppMessage::ShowModalDialog` が運ぶので、
/// `operations` の外からも見える必要がある。
pub use operations::{
    CompressRequest, ExtractRequest, PasteFollowUp, SplitRequest, TransferConfirmRequest,
};
/// 自動仕分け（#1368）のプレビューへ連れていく材料。`ModalDialogKind::SimilarSort` が運ぶ。
pub use similar_sort::SimilarSortModal;

use super::file_operation_logic::FileOperationLogic;
use super::undo_controller::UndoController;
use super::{WindowState, layout_controller::LayoutController};
use crate::application::job_manager::file_op::{self, CompletionRoute};
use crate::domain::error::AppError;
use crate::domain::file_system::ProgressInfo;
use crate::presentation::windows::file_operation_notifier::{CompletePayload, ProgressPayload};
use crate::presentation::windows::main_window::app_message::ModalDialogKind;
use crate::presentation::windows::window_state::{NavigationController, StatusUiController};
use windows::Win32::Foundation::HWND;

/// 設定から解いた「転送の振る舞い」（#1583 / #1486）。
///
/// **投入の直前に 1 回だけ引く**。前向きの転送（[`operations`]）と Redo（[`UndoController`]）が
/// 同じこの 1 本を通るので、片方だけが古い設定や違う倒し方を使うことがない。Undo の戻し転送で
/// アクセス権はここを通らない——あちらは設定ではなく、前向きのときに控えたスナップショットに
/// 従う。フォルダーの更新日時にスナップショットは無く、戻し転送でも設定どおりに振る舞う。
///
/// 項目を足すときも**設定を読む場所はこの 1 か所**にする。読む場所を増やすと、同じ操作の
/// 途中で 2 つの世代の設定が混ざる。
pub(super) struct TransferPolicy {
    /// コピー / 複製先のアクセス権の調整（#1583）。
    pub(super) copy_acl: crate::domain::acl::AclAction,
    /// 移動先のアクセス権の調整（#1583）。
    pub(super) move_acl: crate::domain::acl::AclAction,
    /// 作られたフォルダーの更新日時を出所へ揃えるか（#1486）。
    pub(super) preserve_dir_timestamps: bool,
    /// 無人モードの既定動作（#1448）。`None` は衝突のたびに確認する現行挙動。
    ///
    /// **前向きの転送にだけ効かせる**。Undo の戻し転送はここを読まず常に `None` を渡す——
    /// 戻し先に何かあるのは「取り消したい操作が上書きしていた」ときで、その既存を無人の
    /// 方針で黙って処理すると、取り消しが 2 度目の破壊になる。
    ///
    /// 宛先入力ダイアログを通る転送では、ここが**コンボの初期値**になり、確定時の選択で
    /// **この 1 件だけ**上書きされる（#2017）。設定には書き戻さないので、次の転送も Redo も
    /// また設定の値から始まる。
    pub(super) unattended: Option<crate::domain::job_ui::UnattendedPolicy>,
    /// 更新日時を「同時刻」とみなす許容差（#1485）。上書き確認ダイアログの「新しい」印に効く。
    ///
    /// **Undo の戻し転送でも設定どおり**（`unattended` と違う）。無人モードは「何をするか」を
    /// 決めるので戻し転送では黙らせるが、こちらは「何を新しいと表示するか」で、書き換える
    /// ものを増やさない。
    pub(super) timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    /// コピー後に出所と宛先を読み直して照合するか（#1387）。コピーにだけ効く（移動は
    /// [`verify_move`](Self::verify_move)）。
    ///
    /// 宛先入力ダイアログでは初期値になり、確定時の選択で 1 件だけ上書きされる。設定には
    /// 書き戻さない。
    pub(super) verify: bool,
    /// 移動で出所を消す前に出所と宛先を照合するか（#2621）。移動にだけ効く。規約は
    /// [`verify`](Self::verify) と同じ。
    pub(super) verify_move: bool,
}

impl TransferPolicy {
    /// 設定 1 世代から解く。**綴りの解釈は `AppConfig` 側の窓口が持つ**ので、ここは
    /// 「どのキーを見るか」だけを決める。
    ///
    /// [`transfer_policy`] から切り出してあるのは、`WindowState` を組まずに写像を測れる
    /// ようにするため——設定が届いていないことは、届いた先を見るテストでは分からない。
    pub(super) fn from_config(config: &crate::domain::config::AppConfig) -> Self {
        Self {
            copy_acl: config.copy_acl_action(),
            move_acl: config.move_acl_action(),
            preserve_dir_timestamps: config.preserve_dir_timestamps(),
            unattended: config.unattended_policy(),
            timestamp_tolerance: config.timestamp_tolerance(),
            verify: config.verify_after_copy(),
            verify_move: config.verify_after_move(),
        }
    }

    /// ジョブ投入用の [`TransferBehavior`] を組む。`acl` だけは転送の向き（コピー / 移動）と
    /// Undo の戻し転送で変わるので、呼び出し側が渡す。`is_move` は検証の旗をどちらの設定から
    /// 取るか（移動なら `verify_move`、コピーなら `verify`）を決める。
    ///
    /// [`TransferBehavior`]: crate::application::job_manager::TransferBehavior
    pub(super) fn behavior(
        &self,
        acl: crate::domain::acl::AclAction,
        is_move: bool,
    ) -> crate::application::job_manager::TransferBehavior {
        crate::application::job_manager::TransferBehavior {
            acl,
            preserve_dir_timestamps: self.preserve_dir_timestamps,
            unattended: self.unattended,
            timestamp_tolerance: self.timestamp_tolerance,
            verify: if is_move {
                self.verify_move
            } else {
                self.verify
            },
        }
    }
}

/// 設定から [`TransferPolicy`] を解く。規約は同型のドキュメントを参照。
pub(super) fn transfer_policy(state: &WindowState) -> TransferPolicy {
    let config = state
        .services
        .config_repository
        .as_ref()
        .map(|repo| repo.load())
        .unwrap_or_default();
    TransferPolicy::from_config(&config)
}

/// 集中複写 / 集中移動（#1479）で所在を名前へ畳むときの区切り文字。
///
/// [`TransferPolicy`] へ入れていないのは、あれが**ジョブへ渡す方針**（`TransferBehavior`）に
/// 落ちる値の束だから。区切り文字はジョブより手前——選択を [`TransferSource`] へ組む時点で
/// 名前に畳まれて消える——ので、同じ器へ入れると「ジョブまで運ばれる値」に見えてしまう。
///
/// [`TransferSource`]: crate::domain::file_system::TransferSource
pub(super) fn flatten_separator(state: &WindowState) -> char {
    state
        .services
        .config_repository
        .as_ref()
        .map(|repo| repo.load())
        .unwrap_or_default()
        .flatten_separator()
}

/// スマートペースト（#1367）の名前書式。未設定は `None`（既定への倒しは
/// [`paste_file_stem`](crate::application::smart_paste::paste_file_stem) が持つ）。
pub(super) fn paste_name_format(state: &WindowState) -> Option<String> {
    state
        .services
        .config_repository
        .as_ref()
        .map(|repo| repo.load())
        .unwrap_or_default()
        .paste_name_format()
        .map(str::to_string)
}

/// クリップボード履歴（#1433）の保持世代数。設定が読めなければ既定。
pub(super) fn clipboard_history_size(state: &WindowState) -> usize {
    state
        .services
        .config_repository
        .as_ref()
        .map(|repo| repo.load())
        .unwrap_or_default()
        .clipboard_history_size()
}

pub struct FileOperationController;

impl FileOperationController {
    /// 単独リネームの完了時、カーソルの追従先（`select_after_op`）を**実際の宛先の名前**へ
    /// 差し替える（#2353）。
    ///
    /// 投入時に積むのは利用者が打った名前（計画）だが、ローカルは衝突回避でシェルが `b (2).txt`
    /// のような別名を付けることがある。計画の名前のままだと再列挙後のカーソルが、衝突した
    /// **他人のファイル**（`b.txt`）へ乗る。実宛先は完了通知の実績（`transfer_undo`）でしか
    /// 分からず、再列挙（`refresh_ui_after_op`）はこの後に走るので、その前に差し替える。
    ///
    /// 対象は「計画の名前を追従先に持ち、いま計画の親フォルダーを見ている」アクティブタブ
    /// だけ（別フォルダーへ移ったタブや別の追従先を持つタブには触れない）。
    fn retarget_rename_cursor(
        state: &mut WindowState,
        job_id: crate::application::job_manager::JobId,
        transfer_undo: Option<&crate::application::job_manager::TransferUndoInfo>,
    ) {
        use crate::presentation::windows::window_state::undo_controller::{
            JobHistoryContext, OperationRecord,
        };
        let Some(JobHistoryContext::Forward(OperationRecord::Rename {
            new_name: planned,
            new_path: planned_path,
            ..
        })) = state.ui.undo.pending.get(&job_id)
        else {
            return;
        };
        let Some((old, new)) = transfer_undo.and_then(|i| i.items.first()) else {
            return;
        };
        // 改名しても境界パスが変わらない FS（MEGA のハンドル連鎖・Google Drive の ID, #2536）では、
        // 着地パスの末尾は名前でなく ID。それを追従先の名前にすると、改名した行ではなく「ID という
        // 名前の行」を探してカーソルが外れる。名前はパスに現れないので計画の名前のままにする。
        if old == new {
            return;
        }
        let Some(actual) = new.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            return;
        };
        if actual == *planned {
            return;
        }
        let planned = planned.clone();
        let Some(parent) = planned_path.parent().map(|p| p.to_path_buf()) else {
            return;
        };
        for pane in &mut state.ui.pane_manager.panes {
            let tab = pane.active_tab_mut();
            // 現在地は計画の親そのものか、その祖先（平坦化表示は祖先から配下の項目を並べる。
            // self-review low）。空の現在地（疑似ルート）は何の祖先とも見なさない。
            let here = tab.navigator.get_current_path().to_fs_path();
            if tab.select_after_op.as_deref() == Some(planned.as_str())
                && !here.as_os_str().is_empty()
                && parent.starts_with(&here)
            {
                tab.select_after_op = Some(actual.clone());
            }
        }
    }

    pub fn handle_file_op_complete(
        state: &mut WindowState,
        window: HWND,
        payload: CompletePayload,
    ) {
        let CompletePayload {
            job_id,
            op_type,
            result,
            transfer_undo,
            transfer_report,
            subjects,
        } = payload;

        // 結果データを専用の `AppMessage` バリアントで運ぶジョブ（`CompletionRoute::Dedicated`）は
        // 汎用の進捗ダイアログ・processing カウント・`refresh_ui_after_op`
        // (= refresh_all_panes + sync_tree) には載せない。`run_job` が全ジョブについて必ず
        // `notify_complete` を呼ぶため、ここが無視ガードになる。
        //
        // ここを抜けると各ジョブの完了で全ペイン再列挙が走り、その再列挙がさらに読み取り系ジョブを
        // 投入する無限ループに陥る（#477 で `ROLE_RESOLVE` の漏れによりフリッカが発生。プレビューも
        // refresh→選択リセット→再投入→完了→refresh のループになり得るため #795 で追加）。ループに
        // ならなくても、背景ソート（#540）は完了ごとに全ペイン再列挙を招き、重いソートを UI
        // スレッドから外した意図をその再列挙が相殺していた（#1098）。
        //
        // どの操作種別がどちら扱いかは `define_file_ops!`（application 層）が定数と同じ入力から
        // 宣言する。ここに列挙を持たないので、新しいジョブを足したときの載せ忘れは起きない。
        //
        // ただし**ジョブ本体が panic した**ときだけは、専用メッセージが出ないので待ちが誰にも
        // 外されない（`in_flight_listing` などが残る, #2646）。そのときも汎用経路へは載せない。
        // 種別ごとの解き方は `release_dedicated_wait` が持ち、Dedicated の全種別が腕を持つことは
        // テストで表明する。作り直せる種別は専用メッセージの失敗版を投函し、作り直せない種別は
        // そこで待ちを直接外す。panic 以外の `Err`（キャンセル等）と `Ok` は従来どおり何もしない。
        if file_op::completion_route(op_type) == CompletionRoute::Dedicated {
            if let Err(err) = &result
                && crate::application::job_manager::is_job_panic(err)
            {
                match Self::release_dedicated_wait(state, job_id, op_type, err) {
                    Some(release) => {
                        if let Some(message) = release.post {
                            crate::presentation::windows::main_window::app_message::post_app_message(
                                window, message,
                            );
                        }
                        if release.notify {
                            Self::handle_error(window, op_type, err);
                        }
                    }
                    None => log::warn!(
                        "job {} (op_type={op_type}) panicked but no panic release is defined; \
                         its UI wait is not released",
                        job_id.to_raw()
                    ),
                }
            }
            return;
        }

        // 内蔵コマンドの列（#1536）へ結末を渡す。次へ進むかの判断はここではしない——完了処理の
        // 残り（再列挙の投入）が済んでから、配送の出口が見直しを投函する。
        super::CommandSequenceController::on_job_complete(state, job_id, &result);

        // ツリー由来の操作元の控え（#1306）は**このジョブのぶんだけ**を取り出す。ここで
        // 必ず取り除くので、再列挙しない完了経路（`GenericNoRefresh`）でもエントリは残らない。
        let operated_parent = state
            .ui
            .tree_view_state
            .pending_parent_reloads
            .remove(&job_id);

        // サブツリー一括適用（#485）: 走査ジョブが集めた子孫 URL 群へスナップショットを
        // この UI スレッドで適用・保存する（config 書き込みを UI スレッド単独に保つ）。成功時のみ
        // 適用し、キャンセル・エラー時は部分適用を避ける。ダイアログ close・processing カウント
        // デクリメント・refresh は以降の汎用完了経路に委ねる（早期 return しない）。
        //
        // 保存失敗は `result` とは別の失敗なので、履歴（#2020）へは**こちらを実効結果として**
        // 渡す。走査ジョブ自体は `Ok` で返っているため、`result` だけを見ると 1 件も保存されず
        // 失敗ダイアログが出た操作が履歴で「成功」になる（PR#2065 レビュー P2）。
        let mut save_failure: Option<AppError> = None;
        if op_type == file_op::APPLY_VIEW_PROPS
            && let Some((collected, snapshot)) = state.ui.pending_apply_view_props.remove(&job_id)
            && result.is_ok()
            && let Err(save_err) = Self::apply_collected_view_props(state, &collected, &snapshot)
        {
            // 保存失敗（権限不足・ディスク障害・シリアライズ失敗）を握り潰さず明示する。
            // 握り潰すと 1 件も永続化されていないのに成功扱いで進捗ダイアログが閉じ、ユーザーが
            // 適用できたと誤認する（#485 レビュー P2）。
            Self::handle_error(window, op_type, &save_err);
            save_failure = Some(save_err);
        }

        // フォルダー同期（#940）の走査完了。プレビューはこの関数の末尾（進捗ダイアログを
        // 閉じたあと）で出すため、ここでは待ち情報を取り出すだけにする。取り出しはどの結末
        // （成功・失敗・キャンセル）でも行い、エントリを残さない。
        let scanned = state.ui.pending_folder_sync.remove(&job_id);

        // ファイル検証（#643）の計算完了。結果ダイアログも同期プレビューと同じ理由で、
        // 進捗ダイアログを閉じたあと（この関数の末尾）に出す。取り出しはどの結末でも行う。
        let hashed = state.ui.pending_file_verify.remove(&job_id);

        // チェックサムファイルの作成・検証（#1391）。トーストと結果ダイアログは進捗ダイアログを
        // 閉じたあと（この関数の末尾）。取り出しはどの結末でも行い、エントリを残さない。
        let checksum_created = state.ui.pending_create_checksum.remove(&job_id);
        let checksum_verified = state.ui.pending_verify_checksum.remove(&job_id);

        // テキストの文字コード変換（#1369）の判定・変換。ダイアログとトーストは進捗ダイアログを
        // 閉じたあと（この関数の末尾）。取り出しはどの結末でも行い、エントリを残さない。
        let text_analyzed = state.ui.pending_analyze_text.remove(&job_id);
        let text_converted = state.ui.pending_convert_text.remove(&job_id);

        // 画像の回転（#2016）。トーストと再エンコードの確認は進捗ダイアログを閉じたあと
        // （この関数の末尾）。取り出しはどの結末でも行い、エントリを残さない。
        let images_rotated = state.ui.pending_rotate_images.remove(&job_id);

        // 転送で運ばれなかった項目の一覧（#1904）。**取り出しはどの結末でも行い、エントリを
        // 残さない**——失敗・キャンセルで終わった転送にも一覧は要る（むしろそこでこそ要る）。
        // 一覧を出すかどうかは完了通知が `transfer_report` を載せてきたかで決まる。
        let transfer_pending = state.ui.pending_transfer_report.remove(&job_id);

        // 重複ファイル検索（#879）の走査完了。同上。
        let duplicates = state.ui.pending_duplicate_scan.remove(&job_id);

        // 条件付き削除（#2240）の確認前走査の完了。取り出しはどの結末でも行い、エントリを
        // 残さない。`FilteredDeleteScanJob` が `Err` を返すのはキャンセルだけ（読めなかった
        // 起点や枝は `unfinished_count` へ数えて `Ok`）で、確認を出す状況ではない。
        let filtered_delete = state.ui.pending_filtered_delete.remove(&job_id);

        // ブロックの解除（#1373）が実際に消した件数。取り出しはどの結末でも行い、エントリを
        // 残さない。トーストは進捗ダイアログを閉じた後（この関数の末尾）。
        let unblocked = state.ui.pending_unblock.remove(&job_id);

        // 一覧エクスポート（#1366）の書き出しの完了。取り出しはどの結末でも行い、エントリを
        // 残さない。トーストは進捗ダイアログを閉じた後（この関数の末尾）。
        let exported = state.ui.pending_export_list.remove(&job_id);

        // 一括フォルダー作成（#1365）の結果。取り出しはどの結末でも行い、エントリを残さない。
        // トーストは進捗ダイアログを閉じた後（この関数の末尾）。
        let create_dirs = state.ui.pending_create_dirs.remove(&job_id).map(|outcome| {
            outcome
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        });

        // ファイル一括作成（#2678）の結果。取り出しはどの結末でも行い、エントリを残さない。
        // トーストは進捗ダイアログを閉じた後（この関数の末尾）。
        let create_files = state
            .ui
            .pending_create_files
            .remove(&job_id)
            .map(|outcome| {
                outcome
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone()
            });

        // フォルダー構造のコピー（#1365）の結果。取り出しはどの結末でも行い、エントリを残さない。
        // クリップボードへの設定とトーストは進捗ダイアログを閉じた後（この関数の末尾）。
        let dir_tree = state
            .ui
            .pending_copy_dir_tree
            .remove(&job_id)
            .map(|outcome| {
                outcome
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone()
            });

        // フォルダー比較の内容比較（#1349）の完了。取り出しはどの結末でも行い、エントリを
        // 残さない。マークは進捗ダイアログを閉じた後（この関数の末尾）。
        let compared = state.ui.pending_compare_mark.remove(&job_id);

        // 差分ツール用の取得（#1382）の完了。取り出しはどの結末でも行い、エントリを残さない。
        // 起動（または一時ディレクトリの後始末）は進捗ダイアログを閉じた後（この関数の末尾）。
        let diff_fetched = state.ui.pending_diff_fetch.remove(&job_id);

        // リモート編集（#1458）の取得と書き戻しの完了。取り出しはどの結末でも行い、エントリを
        // 残さない。エディターの起動と判定への受け渡しは進捗ダイアログを閉じた後（この関数の末尾）。
        let edit_fetched = state.ui.remote_edits.take_fetch(job_id);
        let edit_uploaded = state.ui.remote_edits.take_upload(job_id);

        // 新規フォルダー作成に続く move（#1412）。**実際に作られた場所**が要るので、
        // 完了通知が運ぶ生成物のパスをここで取り出す（`transfer_undo` は下の
        // `UndoController::handle_completion` へ渡すときに消費されるため、その前に読む）。
        // 取り出しはどの結末でも行い、エントリを残さない。投入は進捗ダイアログを閉じた後
        // （この関数の末尾）——ここで投入すると、閉じる処理が新しいジョブのダイアログを掴む。
        //
        // 宛先は**各段の実パスの列**（親に近い順、末尾が作ったフォルダー）。1 項目の階層入力
        // （#1365）は一括作成のジョブで作り、列は結果が運ぶ。`transfer_undo` の方は Undo の根
        // （最上位の新しい段）で別物——`a\b` の `a` が既にあれば根は `a\b` だが、`a\b` 自体が
        // 既にあれば根は無い。単一作成は段が 1 つなので、実績の 1 件がそのまま列になる。
        let created_dir: Option<Vec<std::path::PathBuf>> = match &create_dirs {
            Some(outcome) => outcome.chain.clone(),
            None => transfer_undo
                .as_ref()
                .and_then(|i| i.items.first())
                .map(|(_, created)| vec![created.clone()]),
        };
        let move_into_new_dir = state
            .ui
            .pending_move_into_new_dir
            .remove(&job_id)
            .map(|p| (p, created_dir.clone()));

        // 新規フォルダー作成に続く進入（#1483）。生成物のパスが要る理由も、`transfer_undo` を
        // 消費される前に読む理由も、遷移を末尾まで遅らせる理由も 1 つ上と同じ。移動と違って
        // **どちらか片方だけでも両方でも成立する**——両方なら移動を投入してからそのフォルダーへ
        // 入る（中で移動の完了を見る形になる）。
        let enter_created_dir = state
            .ui
            .pending_enter_created_dir
            .remove(&job_id)
            .map(|p| (p, created_dir));

        // クリップボード貼り付け（#873）の move 完了。**全トップレベル項目が実際に move された**
        // と実績（`transfer_undo`）から確認できたときだけ切り取り元アプリへ
        // `CFSTR_PERFORMEDDROPEFFECT` を申告する。失敗・キャンセルはもちろん、ジョブ結果が `Ok`
        // でも競合スキップや部分コピーで残った項目があれば申告しない（元アプリの切り取り状態を
        // 残し、ユーザーが貼り直せるようにする）。エントリはどの結末でも取り除く。
        if let Some(pending) = state.ui.pending_paste_move.remove(&job_id)
            && result.is_ok()
            && operations::paste_move_completed(pending.top_level, transfer_undo.as_ref())
        {
            Self::finish_paste_move(state, &pending.data, &pending.paths);
        }

        // 他アプリの仮想ファイルの貼り付け（#874）で使った一時ディレクトリを片付ける。転送の
        // 成否に依らず消す（失敗した転送の残骸を temp に積み上げない）。
        if let Some(temp_dir) = state.ui.pending_paste_temp.remove(&job_id)
            && let Err(e) = std::fs::remove_dir_all(&temp_dir)
        {
            log::warn!(
                "failed to remove paste temp dir {}: {e}",
                temp_dir.display()
            );
        }

        // 単独リネームの実宛先へカーソルの追従先を差し替える（#2353）。再列挙はこの後なので
        // 間に合う。Undo 文脈（pending）を読むので、それを消費する履歴の解決より前に置く。
        Self::retarget_rename_cursor(state, job_id, transfer_undo.as_ref());

        // 永続操作ログ（#1449）の出どころ（通常 / 取り消し / やり直し）。Undo 文脈は次の
        // `handle_completion` が取り除くので、その前に読む。
        let log_origin = crate::presentation::components::operation_log::origin_of(
            state.ui.undo.pending.get(&job_id),
        );

        // Undo 履歴の解決（#541, #560）。前向き/Undo/Redo のスタック移動に加え、copy/move は
        // `transfer_undo`（実際に作られた宛先）から可逆なら Copy/Move レコードを、不可逆なら
        // Opaque を記録し、全操作の厳密逆順を保つ。
        UndoController::handle_completion(state, job_id, op_type, result.is_ok(), transfer_undo);

        state.ui.processing_tasks_count = state.ui.processing_tasks_count.saturating_sub(1);
        // 完了時アクション（#1460）の台帳へ。全窓が落ち着けば見直しを**投函**する——この後に
        // 続く投入（新規フォルダーへの移動・同期の実行）や列の次のステップより先に判定しない。
        crate::presentation::windows::finish_action::sync_window(state);
        let label = state.ui.pending_op_labels.remove(&job_id);
        // 完了したジョブをセッション内履歴へ（#2020）。registry は notify_complete の前に消えて
        // いるので、ここで受けた材料（ラベル・結果・報告）が履歴の全てになる。UI 側で確定した
        // 失敗（ビュー設定の保存失敗）はジョブの結果より優先する。
        let effective: Result<(), &AppError> = match &save_failure {
            Some(e) => Err(e),
            None => result.as_ref().map(|_| ()),
        };
        let completed =
            Self::completed_job_record(job_id, op_type, label, effective, transfer_report.as_ref());
        // 永続操作ログ（#1449）へ。セッション内履歴と同じ材料に、ジョブが宣言した対象と出どころを
        // 足す。対象を宣言しないジョブ（読むだけのもの）は載せない。**記録点はここ 1 か所**
        // （`tests/operation_log_record_point_test.rs`）。書き込みは専用スレッドで、ここは投函だけ。
        if let Some(subjects) = subjects {
            use crate::presentation::components::operation_log::{
                entry_from, record_completed_job,
            };
            record_completed_job(entry_from(&completed, log_origin, subjects));
        }
        state.ui.job_history.push(completed);
        StatusUiController::update_status_bar(state);

        // 運ばれなかった項目の一覧（#1904）をこの後に出すなら、**同じことを言うモーダルを
        // 先に重ねない**。`ItemsNotTransferred` は名前を畳んだ 1 行だが、一覧は同じ項目を
        // 理由つきで並べ、そこから再試行までできる——厳密に上位の情報なので、2 枚出すと
        // 「無人運転なのに確認を 2 回押す」ことになり `FOF_NOERRORUI` を足した意味が薄れる。
        //
        // 抑止するのは**一覧を実際に出すときだけ**。報告する先が無ければ従来どおりモーダルを
        // 出す（黙って飲み込まない）。
        let report_will_explain = transfer_pending.is_some()
            && transfer_report
                .as_ref()
                .is_some_and(|r| !r.unfinished.is_empty());
        // 一括フォルダー作成（#1365）は項目ごとの失敗を完了トーストが理由つきで伝える
        // （`toast-create-dirs-partial`）ので、同じ失敗をエラーのモーダルで重ねない。
        // 項目の失敗が無いのに `Err` のとき（書き込み非対応の FS など）は従来どおりモーダル。
        let create_dirs_will_explain = create_dirs.as_ref().is_some_and(|o| !o.failed.is_empty());
        // ファイル一括作成（#2678）も同じく、項目ごとの失敗は完了トーストが理由つきで伝える。
        let create_files_will_explain = create_files.as_ref().is_some_and(|o| !o.failed.is_empty());
        if let Err(error) = &result
            && !matches!(error, AppError::OperationCancelled)
            && !report_will_explain
            && !create_dirs_will_explain
            && !create_files_will_explain
        {
            Self::handle_error(window, op_type, error);
        }

        // このジョブが保持していたダイアログのみを閉じる。開いている他のダイアログは、
        // Exclusive レーンの残り件数が減った可能性があるので、それぞれのラベルを更新する。
        Self::close_progress_dialog(state, job_id);
        Self::refresh_progress_dialog_labels(state);
        // 何も変えないジョブ（`GenericNoRefresh`）では再列挙もツリー再読込もしない（#643 の
        // レビュー指摘 P2）。走らせても新しい情報は 1 つも得られないのに、両ペインの選択状態が
        // 揺れ、クラウド FS では不要な一覧 API を叩く。フォーカスだけは戻す——進捗ダイアログを
        // 閉じた分の後始末で、これは `refresh_ui_after_op` の末尾がやっていた仕事。
        match file_op::completion_route(op_type) {
            CompletionRoute::GenericNoRefresh => LayoutController::restore_focus(state),
            // `Dedicated` は冒頭で早期 return 済み。ここへは来ない。
            CompletionRoute::Generic | CompletionRoute::Dedicated => {
                Self::refresh_ui_after_op(state, window, operated_parent.map(|p| (p, op_type)))
            }
        }

        // ブロックの解除（#1373）が成功して終わったら、消した件数をトーストで知らせる。列を
        // 出していなければ画面上に変化が無く、フォルダーを再帰した結果は選択数からは分からない
        // ため。失敗・キャンセルはエラー通知／利用者の意思なので数字は出さない。
        if let Some(removed) = unblocked
            && result.is_ok()
        {
            use crate::presentation::components::toast_notification::ToastOptions;
            let count = removed.load(std::sync::atomic::Ordering::Relaxed);
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::info(crate::fl!(
                    "toast-unblock-done",
                    count = count
                )));
            }
        }

        // 一覧エクスポート（#1366）が書き出した件数を知らせる。成功のときだけ（判断は
        // `on_complete` の doc）。
        if let Some(pending) = exported {
            super::ListExportController::on_complete(state, pending, &result);
        }

        // フォルダー構造のコピー（#1365）。**成功のときだけ**クリップボードへ載せる——失敗は
        // エラー通知（汎用経路）が、キャンセルは利用者の意思が表している。
        if let Some(outcome) = dir_tree
            && result.is_ok()
        {
            Self::finish_copy_dir_tree(state, window, &outcome);
        }

        // 一括フォルダー作成（#1365）の結果を知らせる。キャンセルは利用者の意思なので重ねない。
        if let Some(outcome) = create_dirs
            && !matches!(result, Err(AppError::OperationCancelled))
        {
            Self::show_create_dirs_toast(state, &outcome);
        }

        // ファイル一括作成（#2678）の結果を知らせる。キャンセルは利用者の意思なので重ねない——
        // ただし**キャンセルの前に失敗した項目があれば知らせる**。キャンセルでは `handle_error`
        // も黙るので、ここで出さないとその失敗はどこにも現れない。
        if let Some(outcome) = create_files
            && (!matches!(result, Err(AppError::OperationCancelled)) || !outcome.failed.is_empty())
        {
            super::BulkCreateController::show_outcome(state, &outcome);
        }

        // 内容比較（#1349）が終わっていればマークする。中止・一覧の変化の扱いは
        // `on_content_compare_complete` が決める（どちらもマークせずトーストで知らせる）。
        if let Some(pending) = compared {
            super::FolderCompareController::on_content_compare_complete(state, pending, &result);
        }

        // 差分ツール用の取得（#1382）が終わっていれば起動する。失敗・キャンセルなら一時
        // ディレクトリを消す（判断は `on_fetch_complete`）。
        if let Some(pending) = diff_fetched {
            super::DiffController::on_fetch_complete(window, pending, &result);
        }

        // リモート編集（#1458）: 取得が済めばエディターを起動し、書き戻しが済めば判定へ返す
        // （次に尋ねる内容・セッションを締めるかは判定が決める）。
        if let Some(pending) = edit_fetched {
            super::RemoteEditController::on_fetch_complete(state, window, pending, &result);
        }
        if let Some(id) = edit_uploaded {
            super::RemoteEditController::on_upload_complete(state, window, id, &result);
        }

        // 同期の走査が終わっていればプレビューを出し、承認されたら実行を投入する（#940）。
        // 進捗ダイアログを閉じた**後**に出す（先に出すと走査の進捗ダイアログの上に重なる）。
        // 走査が失敗・キャンセルで終わった場合は差分が揃っていないので出さない。
        if let Some(pending) = scanned
            && result.is_ok()
        {
            super::FolderSyncController::on_scan_complete(window, pending);
        }

        // ファイル検証（#643）の計算が終わっていれば結果を出す。同期プレビューと同じく
        // 進捗ダイアログを閉じた**後**。`FileHashJob` が `Err` を返すのはキャンセルのときだけ
        // （読めなかったファイルは結果の中に畳まれている）なので、`is_ok()` は「途中で
        // 止められていない」を意味する——止めた直後に結果ダイアログが出るのは意図に反する。
        if let Some(pending) = hashed
            && result.is_ok()
        {
            super::FileVerifyController::on_hash_complete(window, pending);
        }

        // チェックサムファイル（#1391）。作成は成功のときだけ件数を知らせる（判断は
        // `on_create_complete`）。検証は `VerifyChecksumJob` が `Err` を返すのがキャンセルだけ
        // （読めない行・ファイルは結果に畳まれている）なので、ファイル検証と同じく `is_ok()` で
        // 「止められていない」ときだけ結果を出す。
        if let Some(pending) = checksum_created {
            super::ChecksumController::on_create_complete(state, pending, &result);
        }
        if let Some(pending) = checksum_verified
            && result.is_ok()
        {
            super::ChecksumController::on_verify_complete(window, pending);
        }

        // テキストの変換（#1369）。判定は `AnalyzeTextJob` が `Err` を返すのがキャンセルだけ
        // （読めないファイルは結果の行に畳まれている）なので `is_ok()` のときだけダイアログへ進む。
        // 変換の件数と、書き込み途中の失敗で残した `.bak` の知らせは結末を問わず
        // `on_convert_complete` が決める。
        if let Some(pending) = text_analyzed
            && result.is_ok()
        {
            super::TextConvertController::on_analyze_complete(window, pending);
        }
        if let Some(pending) = text_converted {
            super::TextConvertController::on_convert_complete(state, pending, &result);
        }

        // 画像の回転（#2016）。件数の知らせと、無劣化で回せなかった JPEG の再エンコードの確認
        // （キャンセル以外の結末で、残っていれば）は `on_rotate_complete` が決める。
        if let Some(pending) = images_rotated {
            super::ImageRotateController::on_rotate_complete(state, window, pending, &result);
        }

        // 転送で運ばれなかった項目があれば一覧を出す（#1904）。進捗ダイアログを閉じた**後**
        // なのは同期プレビュー・ファイル検証と同じ理由。
        //
        // **`is_ok()` では絞らない。** 一覧を出す条件は「報せることがあるか」だけで、そこは
        // `transfer_report` が `Some` かどうかがすでに表している（`run_job` が空の報告を
        // 落としている）。`is_ok()` で絞ると、**取りこぼしがあったからこそ `Err` になった
        // 転送**——`ItemsNotTransferred` を返す経路そのもの——で一覧が出なくなる。
        //
        // **キャンセルだけは例外**。利用者が自分で止めた直後にモーダルを出すのは、止めた操作を
        // もう一度確認させることになる。止めた時点までにスキップした項目は報せる相手が
        // 求めていない情報で、ログには残る。
        //
        // 取りこぼしが無く、包含マスクの展開が 0 件だっただけ（`nothing_matched`, #2577）なら、一覧
        // ではなくトーストで知らせる。確認で承認した転送が何もせずに終わるのを黙って見せない
        // ——メタデータ条件は入口で読めず、確認には名前などで残った件数が出ている。
        if let (Some(pending), Some(report)) = (transfer_pending, transfer_report)
            && !matches!(result, Err(AppError::OperationCancelled))
        {
            if report.unfinished.is_empty() && report.nothing_matched {
                if let Some(toast) = &mut state.ui.toast_manager {
                    use crate::presentation::components::toast_notification::ToastOptions;
                    // トーストは 1 行で幅が限られる（480px で末尾が省略される）ので、動詞を載せず短く言う。
                    toast.show(ToastOptions::info(crate::fl!(
                        "toast-transfer-nothing-matched"
                    )));
                }
            } else {
                super::TransferReportController::on_transfer_complete(window, pending, report);
            }
        }

        // 重複ファイル検索（#879）の走査が終わっていれば結果を出す。`is_ok()` の意味は
        // `FileHashJob` と同じ——`DuplicateScanJob` が `Err` を返すのはキャンセルと、起点
        // そのものが読めなかったときだけ。どちらも一覧を出す状況ではない（前者は止めた直後に
        // 結果が出ることになり、後者は「重複はありません」と嘘をつくことになる）。
        if let Some(pending) = duplicates
            && result.is_ok()
        {
            super::DuplicateFinderController::on_scan_complete(window, pending);
        }

        // 条件付き削除（#2240）の走査が終わっていれば対象を確かめ、確認ダイアログへ進む。
        // `is_ok()` の意味は重複ファイル検索と同じ。
        if let Some(pending) = filtered_delete
            && result.is_ok()
        {
            Self::on_filtered_delete_scan_complete(state, window, pending);
        }

        // 作成に成功したときだけ、控えておいた選択項目をその中へ移動する（#1412）。失敗・
        // キャンセルでは宛先が無いので何もしない（材料は上で取り除いてある）。
        if let Some((pending, created)) = move_into_new_dir
            && result.is_ok()
        {
            Self::move_into_created_dir(state, window, pending, created);
        }

        // 作成に成功したときだけ、そのフォルダーを開く（#1483）。移動の**後**に行う——
        // 両方選ばれていたとき、`submit_transfer` が読む選択・進捗ラベルはまだ作成元の
        // フォルダーのものであるべきで、先に遷移するとその足元が動く。
        if let Some((pending, created)) = enter_created_dir
            && result.is_ok()
        {
            Self::enter_created_dir(state, window, pending, created);
        }

        // 取り消し履歴で選んだ段の続き（#1463）。投入は進捗ダイアログを閉じた後（上の移動・
        // 進入と同じ理由）。履歴の解決（`handle_completion`）が済んだ後なので、いま終わった
        // 段が Redo へ移ったかをここで見られる。
        UndoController::continue_selective_undo(state, window);
    }

    /// フォルダー構造のコピー（#1365）の完了処理。行が無ければクリップボードに触れずに知らせ、
    /// あれば CRLF 連結でテキストとして載せる。読めなかった枝があれば、その数を添えた警告にする
    /// （載せた構造は**不完全**で、黙って成功と言ってはいけない）。
    fn finish_copy_dir_tree(
        state: &mut WindowState,
        window: HWND,
        outcome: &crate::application::job_manager::CopyDirTreeOutcome,
    ) {
        use crate::presentation::components::toast_notification::ToastOptions;
        let options = if outcome.lines.is_empty() {
            ToastOptions::info(crate::fl!("toast-dir-tree-empty"))
        } else if !crate::presentation::itemviews::clipboard::set_clipboard_text(
            window,
            &copy_dir_tree::join_lines(&outcome.lines),
        ) {
            ToastOptions::warning(crate::fl!("toast-clipboard-failed"))
        } else if outcome.unreadable > 0 {
            ToastOptions::warning(crate::fl!(
                "toast-dir-tree-copied-partial",
                count = outcome.lines.len(),
                unreadable = outcome.unreadable
            ))
        } else {
            ToastOptions::info(crate::fl!(
                "toast-dir-tree-copied",
                count = outcome.lines.len()
            ))
        };
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(options);
        }
    }

    /// 一括フォルダー作成（#1365）の完了トースト。失敗が無ければ作成数（スキップがあれば
    /// その件数も）を情報で、あればエラー寄りのトーストで最初の失敗とその理由を知らせる。
    fn show_create_dirs_toast(
        state: &mut WindowState,
        outcome: &crate::application::job_manager::CreateDirsOutcome,
    ) {
        use crate::presentation::components::toast_notification::ToastOptions;
        let options = match outcome.failed.first() {
            None if outcome.skipped > 0 => ToastOptions::info(crate::fl!(
                "toast-create-dirs-done-skipped",
                created = outcome.created,
                skipped = outcome.skipped
            )),
            None => ToastOptions::info(crate::fl!(
                "toast-create-dirs-done",
                created = outcome.created
            )),
            Some((first, reason)) => ToastOptions::error(crate::fl!(
                "toast-create-dirs-partial",
                created = outcome.created,
                skipped = outcome.skipped,
                failed = outcome.failed.len(),
                first = first.as_str(),
                reason = reason.as_str()
            )),
        };
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(options);
        }
    }

    /// 開いている進捗ダイアログ全部の操作ラベルを、現在の残り件数に合わせて再構成する。
    ///
    /// 投入時（レーンを問わず）・他ジョブ完了時に呼び、開いている全ダイアログの残り件数表示を
    /// 最新化する。件数そのものは `JobManager` の registry から引く
    /// （[`Self::queued_exclusive_count`]）。
    pub(super) fn refresh_progress_dialog_labels(state: &WindowState) {
        let job_ids: Vec<_> = state.ui.progress_dialogs.keys().copied().collect();
        for job_id in job_ids {
            let label = Self::build_operation_label(state, job_id);
            if let Some(entry) = state.ui.progress_dialogs.get(&job_id) {
                entry.dialog.set_operation_label(&label);
            }
        }
    }

    fn handle_error(window: HWND, op_type: usize, error: &AppError) {
        let op_name = FileOperationLogic::get_operation_name(op_type);
        let title = crate::fl!("error-title-with-op", opname = op_name);

        crate::presentation::error_notification::ErrorPresenter::post_notify(window, &title, error);
    }

    /// 完了したジョブをセッション内履歴（#2020）の 1 件へ組む。
    ///
    /// - `operation`: **`op_type` から引いた操作の名詞**（「コピー」「複製」「削除」）。
    ///   ラベルの動詞（`progress-operation-copy` ＝「コピー中...」）は進捗ダイアログと
    ///   実行中の一覧のための**進行形**で、終わった行に付けると「コピー中... | 成功」と読める
    ///   （2026-09-12 の実機検証で実際にそう見えた）。ラベルから取るのは対象の要約だけ。
    /// - `detail`: キャンセルでなければエラー本文（ロケール解決済み）を 1 行目に、報告が
    ///   あれば運ばれなかった項目の一覧を続ける。
    fn completed_job_record(
        job_id: crate::application::job_manager::JobId,
        op_type: usize,
        label: Option<super::op_label::OpLabel>,
        result: Result<(), &AppError>,
        report: Option<&crate::application::job_manager::TransferReport>,
    ) -> crate::presentation::components::job_history::CompletedJob {
        use crate::presentation::components::job_history::{detail_text, outcome_of};
        use crate::presentation::windows::window_state::transfer_report_controller::{
            ReportLabels, has_verify_rows, report_rows,
        };

        let operation = FileOperationLogic::get_operation_name(op_type);
        let target = label.and_then(|l| l.target).unwrap_or_default();

        let error = match result {
            Err(e) if !matches!(e, AppError::OperationCancelled) => {
                Some(crate::presentation::error_notification::ErrorPresenter::localize(e))
            }
            _ => None,
        };

        let is_move = op_type == file_op::MOVE_ITEMS;
        let (mismatch, unreadable, not_verified) =
            super::transfer_report_controller::verify_reason_labels(is_move);
        let rows = report
            .map(|report| {
                report_rows(
                    &report.unfinished,
                    &ReportLabels {
                        skipped: &crate::fl!("transfer-report-reason-skipped"),
                        failed: &crate::fl!("transfer-report-reason-failed"),
                        unknown: &crate::fl!("transfer-report-reason-unknown"),
                        not_attempted: &crate::fl!("transfer-report-reason-not-attempted"),
                        mismatch: &mismatch,
                        unreadable: &unreadable,
                        not_verified: &not_verified,
                    },
                    &|detail| match detail {
                        crate::domain::file_system::FailureDetail::Raw(text) => text.clone(),
                        crate::domain::file_system::FailureDetail::Localized { key, args } => {
                            crate::presentation::error_notification::ErrorPresenter::localize_parts(
                                key, args,
                            )
                        }
                    },
                )
            })
            .unwrap_or_default();

        let detail = detail_text(
            error.as_deref(),
            &rows,
            &if report.is_some_and(|r| has_verify_rows(&r.unfinished)) {
                // 運べたが一致しない行に「運ばれなかった」は合わない（#1387）。
                if is_move {
                    crate::fl!("job-list-detail-unfinished-verify-move", count = rows.len())
                } else {
                    crate::fl!("job-list-detail-unfinished-verify", count = rows.len())
                }
            } else {
                crate::fl!("job-list-detail-unfinished", count = rows.len())
            },
            &|n| crate::fl!("job-list-detail-more", count = n),
        );

        crate::presentation::components::job_history::CompletedJob {
            id: job_id,
            operation,
            target,
            // 0 件の報告（`nothing_matched`, #2577）は取りこぼしではないので「一部未転送」にしない。
            outcome: outcome_of(result, report.is_some_and(|r| !r.unfinished.is_empty())),
            detail,
            at: chrono::Local::now(),
        }
    }

    fn close_progress_dialog(
        state: &mut WindowState,
        job_id: crate::application::job_manager::JobId,
    ) {
        if let Some(mut entry) = state.ui.progress_dialogs.remove(&job_id) {
            entry.dialog.close();
        }
    }

    pub(self) fn refresh_ui_after_op(
        state: &mut WindowState,
        hwnd: HWND,
        operated: Option<(crate::domain::virtual_path::VirtualPath, usize)>,
    ) {
        let _ = NavigationController::refresh_all_panes(state);
        // ファイル操作後はパス不変でもツリー内容が変わり得るため、強制再同期する。
        crate::presentation::panels::PanelHost::reload(state, hwnd);
        // 再同期はカレントノード自身の子を取り直さない（#659 の規約）。ディレクトリ監視
        // （#537）のある FS はイベントで差分が入るが、クラウド・接続型 FS には監視が無く、
        // 作成・削除・移動がツリーへ反映されないままになる（#1306）。監視を持たない FS の
        // ときだけ、カレントフォルダーの子を非同期で取り直す。
        super::TreeController::reload_unwatched_current_folders(state, hwnd, operated);
        LayoutController::restore_focus(state);
    }

    /// 現在フォルダーの表示設定を、その配下すべてのサブフォルダーへ再帰適用する（#485・
    /// Dolphin `ApplyViewPropsJob` 相当）。確認ダイアログの後、開始フォルダーの実効ビュー設定を
    /// スナップショットし、サブツリー走査ジョブ（Concurrent レーン）を投入する。実際の config
    /// 書き込みは完了通知を受けて UI スレッド（[`apply_collected_view_props`]）で行う。
    pub fn apply_view_props_to_subtree(state: &mut WindowState, window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let pane = &state.ui.pane_manager.panes[active_idx];
        let current = pane.get_current_path().clone();
        let fs = pane.get_current_fs();

        // 実ディレクトリツリー以外（検索結果・セクション疑似ルート pinned/drives/cloud・ごみ箱・
        // PC のようなファイルシステムでない Shell、`is_non_folder_listing`、#2298）は
        // 対象外。これらは開始時の疑似 FS が子を列挙できず走査が直下で破綻し、子孫を全置換だけして
        // サブツリーへ適用しない不整合を起こすため、この入口で必ず弾く（#485 レビュー P1）。
        if !crate::presentation::utils::supports_apply_view_props(&current) {
            LayoutController::restore_focus(state);
            return;
        }

        // 確認ダイアログ（警告のみ・件数は事前カウントしない）は**投函して開く**（#1957）。
        // ここは `dispatch_commands!` の腕から `&mut WindowState` を握ったまま来るので、
        // `MessageBoxW` の中で再入した `wnd_proc` が作る借用と重なる。**対象は押した時点で
        // 確定させて連れていく**——モーダル中もナビゲーションは配送されるので、閉じた後に
        // カレントを引き直すと別のフォルダーへ適用される。
        Self::post_modal(
            window,
            ModalDialogKind::ApplyViewPropsConfirm { current, fs },
        );
    }

    /// 表示設定のサブツリー適用を確認し、承認されたら走査ジョブを投入する
    /// （[`ModalDialogKind::ApplyViewPropsConfirm`] の配送先, #1957）。
    ///
    /// 借用は 3 区間（`popup_host` と同じ形）。門番（対象が実ディレクトリツリーか）は
    /// [`Self::apply_view_props_to_subtree`] で済んでいる。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
    pub(crate) unsafe fn confirm_apply_view_props(
        window: HWND,
        current: crate::domain::virtual_path::VirtualPath,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    ) {
        use crate::presentation::windows::window_state::popup_host;

        // --- 1. 開く前 ---
        let Some(dialog_service) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.services.dialog_service.clone())
        else {
            return;
        };
        // --- 2. モーダル中: 借用ゼロ ---
        let title = crate::fl!("confirm-apply-viewprops-title");
        let message = crate::fl!("confirm-apply-viewprops-message");
        let confirmed = dialog_service.show_confirm_dialog(Some(window), &title, &message);
        // --- 3. 閉じた後 ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if !confirmed {
            LayoutController::restore_focus(state);
            return;
        }
        Self::start_apply_view_props(state, current, fs);
    }

    /// 承認済みのサブツリー適用を投入する（#485、投函の分割は #1957）。
    fn start_apply_view_props(
        state: &mut WindowState,
        current: crate::domain::virtual_path::VirtualPath,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    ) {
        // 開始フォルダーの実効ビュー設定（folder→defaults 解決）をスナップショットする。
        let Some(repo) = state.services.config_repository.clone() else {
            return;
        };
        let snapshot = repo
            .load()
            .resolved_view_properties(&current.to_canonical_url());

        // 収集先を走査ワーカーと共有し、投入時に採番された JobId へスナップショットとともに
        // 紐付ける（完了通知でこのエントリを引いて config へ一括適用する）。
        let collected = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let label = Some(super::OpLabel::new(crate::fl!(
            "progress-operation-apply-viewprops"
        )));
        let collected_for_job = collected.clone();
        let job_id = state
            .services
            .job_manager
            .as_ref()
            .and_then(|jm| jm.request_apply_view_props(fs, current, collected_for_job));
        if let Some(id) = job_id {
            state
                .ui
                .pending_apply_view_props
                .insert(id, (collected, snapshot));
            Self::record_job_submission(state, id, label);
        }
    }

    /// サブツリー走査ジョブ（#485）が集めた子孫フォルダー URL 群へ、スナップショットの
    /// ビュー設定を UI スレッド上で一括適用・保存する（1 回の load→save）。config は
    /// ロックを持たず UI スレッド単独書き込みが不変条件のため、走査ワーカーではなくここで書く。
    fn apply_collected_view_props(
        state: &mut WindowState,
        collected: &std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        snapshot: &crate::domain::config::ViewProperties,
    ) -> Result<(), AppError> {
        let Some(repo) = state.services.config_repository.clone() else {
            return Ok(());
        };
        let urls = collected.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if urls.is_empty() {
            return Ok(());
        }
        let mut config = repo.load();
        config.apply_view_properties_to_many(urls, snapshot);
        // 保存失敗は呼び出し側（完了ハンドラー）へ返し、ユーザーへ明示する。
        repo.save(&config)
            .map_err(|e| AppError::ConfigError(e.to_string()))
    }

    pub fn handle_file_op_progress(
        state: &mut WindowState,
        window: HWND,
        payload: ProgressPayload,
    ) {
        let job_id = payload.job_id;
        let info = payload.info;

        // 以前はここで「表示中ダイアログと違う JobId の進捗は捨てる」早期 return を持っていた
        // （Exclusive レーンは直列実行という前提の安全策）。しかし Concurrent レーンのジョブ
        // （検証・重複検索・同期の走査・ビュー設定のサブツリー適用）は Exclusive のコピーと同時に
        // 走り得るため、この前提は既に成立していなかった（#2021）。いまはジョブごとに 1 枚持つので
        // ルーティングは `job_id` そのもので行う。

        // total_items == 0 は IFileOperation の初期化通知（スキャン前）なので無視する。
        //
        // ただし対象の収集が長引いたとき（`ByteProgressScope::Collecting`, #2577）は 0 件でも作る
        // ——一致がまだ 0 件のまま長く続く収集こそ、何も見えず中断もできない状況になる。この時点の
        // `total_items` は「それまでに見つかった件数」で最終の件数ではないので、単一ファイル用の窓
        // （1 件のとき）に固定しないよう複数用を選ばせる。
        let collecting =
            info.byte_scope == crate::domain::file_system::ByteProgressScope::Collecting;
        if !state.ui.progress_dialogs.contains_key(&job_id) && (info.total_items > 0 || collecting)
        {
            let op = Self::build_operation_label(state, job_id);
            let slot = Self::next_free_slot(state.ui.progress_dialogs.values().map(|e| e.slot));
            let mut dialog = state.services.dialog_service.create_progress_dialog(
                window,
                if collecting {
                    info.total_items.max(2)
                } else {
                    info.total_items
                },
                job_id,
                slot,
            );
            let title = crate::fl!("progress-dialog-title-default");
            let _ = dialog.show(&title, &op, state.ui.theme_state.h_font.unwrap_or_default());
            state.ui.progress_dialogs.insert(
                job_id,
                super::state::ProgressDialogEntry {
                    dialog,
                    shown: false,
                    rate: Default::default(),
                    slot,
                    verifying: false,
                },
            );
            // 窓が開いた＝このジョブは走り出した＝もう順番待ちではない。他の窓の
            // 「（残り N 件）」はこのジョブを待機として数えたまま止まっているので引き直す
            // （#1475。並列実行では投入の直後に走り出すジョブがあり、次の投入か完了まで
            // 隣の窓に「（残り 1 件）」が残った）。直列でも害は無い——走り出せるのは前の
            // ジョブが完了した後で、そのときは完了側が既に引き直している。
            Self::refresh_progress_dialog_labels(state);
        }

        // コピーが済んで検証段階（#1387）に入った最初の進捗で、操作名へ「（検証中）」を添え、
        // 速度推定をやり直す。コピー段階の総量・速度の観測を持ち越すと、総量が急に変わった
        // 進捗として読まれて最初の推定が狂う。
        if info.byte_scope == crate::domain::file_system::ByteProgressScope::Verify
            && let Some(entry) = state.ui.progress_dialogs.get_mut(&job_id)
            && !entry.verifying
        {
            entry.verifying = true;
            entry.rate = Default::default();
            let label = Self::build_operation_label(state, job_id);
            if let Some(entry) = state.ui.progress_dialogs.get(&job_id) {
                entry.dialog.set_operation_label(&label);
            }
        }

        // 検証から別の段階へ戻った（#2621）。移動はグループごとに「コピー → 照合 → 削除」を
        // 繰り返すので、進捗は Job → Verify → Job … と行き来する。「（検証中）」を残したままだと
        // 次のグループのコピーや削除まで検証中と読める。上と対称に、印を戻して推定をやり直す。
        if info.byte_scope != crate::domain::file_system::ByteProgressScope::Verify
            && let Some(entry) = state.ui.progress_dialogs.get_mut(&job_id)
            && entry.verifying
        {
            entry.verifying = false;
            entry.rate = Default::default();
            let label = Self::build_operation_label(state, job_id);
            if let Some(entry) = state.ui.progress_dialogs.get(&job_id) {
                entry.dialog.set_operation_label(&label);
            }
        }

        let Some(entry) = state.ui.progress_dialogs.get_mut(&job_id) else {
            return;
        };

        // 実際の処理が始まったとき（processed > 0 またはファイルサイズが判明）に初めてダイアログを表示する。
        // これにより、上書き確認ダイアログが先に出ている間は進捗ダイアログを非表示にできる。
        // total_bytes > 0 はファイル転送開始時点で true になるため、バッファ経由 FS でも即座に表示できる。
        //
        // 対象の収集が長引いたとき（`ByteProgressScope::Collecting`, #2577）も出す。出さないと
        // 処理件数 0 のまま何も見えず、キャンセルの手段も無いまま待たせる（メタデータを 1 件ずつ
        // 読む展開で数分かかりうる）。**トレードオフ**: 一度出したダイアログは、展開の後に来る
        // 上書き確認の間も表示されたままになる（転送の途中で衝突したときと同じ見え方）。収集が
        // 0.5 秒を超えたときだけ送られるので、一瞬で終わる展開では従来どおり確認より先に出ない。
        if (info.processed_items > 0 || info.total_bytes > 0 || collecting) && !entry.shown {
            entry.dialog.reveal();
            entry.shown = true;
        }

        // 速度・残り時間は進捗が届いた時刻で推定する（#904）。
        let rate_line = Self::rate_line(&mut entry.rate, std::time::Instant::now(), &info);
        entry.dialog.set_progress(&info);
        entry.dialog.set_rate(&rate_line);
    }

    /// 進捗 1 件から「速度・残り時間」の表示行を作る（#904）。
    ///
    /// まだ推定できない間（観測時間が足りない）と、バイト進捗を持たない転送では
    /// **空文字**を返す。呼び出し側はそれをそのまま流し、行を空のまま保つ
    /// （前の値を残すと、止まった転送で古い速度が出たままになる）。
    ///
    /// 総量を算出中のあいだ（フォルダーを含むローカル転送, #1234）だけは空にせず
    /// 「計算中」を出す。バイトバーも速度も動かないまま無言でいると、値が出ない転送と
    /// 見分けが付かないため。
    fn rate_line(
        estimator: &mut crate::application::transfer_rate::TransferRateEstimator,
        now: std::time::Instant,
        info: &ProgressInfo,
    ) -> String {
        if info.byte_scope == crate::domain::file_system::ByteProgressScope::Calculating {
            return crate::fl!("progress-calculating-size");
        }
        if info.byte_scope == crate::domain::file_system::ByteProgressScope::Collecting {
            return crate::fl!("progress-collecting-items", found = info.total_items);
        }
        estimator
            .observe(now, info)
            .map(|rate| crate::presentation::utils::format_transfer_rate(&rate))
            .unwrap_or_default()
    }

    /// ダイアログに表示する操作ラベルを組み立てる。
    ///
    /// 投入時に保存した操作ラベルへ、Exclusive レーンで順番待ちしているジョブ数を付記する
    /// （`進捗の集約` の最小実装）。件数は `JobManager::list_jobs()`（#2018）から
    /// [`Self::queued_exclusive_count`] で引く。
    ///
    /// **`processing_tasks_count` は使わない**（#2022）。あれはステータスバーの「処理中 N 件」の
    /// 材料で、レーンも状態も区別せずに数える——`processing_tasks_count - 1` を「残り」に
    /// すると、コピー中に始めた検証（`HASH_FILES`、Concurrent レーンで既に走っている）まで
    /// 「（残り 1 件）」として出ていた。
    fn build_operation_label(
        state: &WindowState,
        job_id: crate::application::job_manager::JobId,
    ) -> String {
        let base = state
            .ui
            .pending_op_labels
            .get(&job_id)
            .map(|label| label.operation.clone())
            .unwrap_or_default();
        let remaining = state
            .services
            .job_manager
            .as_ref()
            .map(|jm| Self::remaining_for(&jm.list_jobs(), job_id))
            .unwrap_or(0);
        let verifying = state
            .ui
            .progress_dialogs
            .get(&job_id)
            .is_some_and(|entry| entry.verifying);
        Self::compose_operation_label(&base, remaining, verifying)
    }

    /// 操作ラベルを組む唯一の場所。投入時の操作名へ、検証段階なら「（検証中）」（#1387）を、
    /// 順番待ちがあれば「（残り N 件）」を添える。順番待ちの件数が変わるたびに引き直されるので、
    /// 検証中の印もここで付けないと次の引き直しで消える。
    pub(super) fn compose_operation_label(base: &str, remaining: usize, verifying: bool) -> String {
        let operation = if verifying {
            crate::fl!("progress-operation-verifying", operation = base)
        } else {
            base.to_string()
        };
        if remaining > 0 {
            format!(
                "{}{}",
                operation,
                crate::fl!("progress-remaining-jobs", count = remaining)
            )
        } else {
            operation
        }
    }

    /// 進捗ダイアログの「残り N 件」に数えるジョブ＝**Exclusive レーンで順番待ちしている**
    /// もの（#2022）。
    ///
    /// `status == Queued` だけで絞ってはいけない。`submit()` は Concurrent ジョブも `Queued`
    /// で registry に入れ、spawn したスレッドが `run_job` に入ってから `Running` にする。
    /// 一方、投入直後の `record_job_submission` → `refresh_progress_dialog_labels` は `submit()` と
    /// 同期で走るので、その瞬間の Concurrent ジョブはまず `Queued` に見える——そしてラベルは
    /// 次の投入か完了まで更新されない。レーンを見ないと「（残り 1 件）」が検証の終わりまで
    /// 出続け、Issue の再現手順がそのまま再発する。
    ///
    /// 同じ罠が **Exclusive の先頭**にもある。`submit()` は Exclusive ジョブも `Queued` で
    /// registry に入れて channel へ送った直後に戻り、ワーカーが取り出して `Running` を書くのは
    /// その後。レーンが空いているときに投入すると、ラベルを組む瞬間の先頭ジョブは `Queued` に
    /// 見えるが、順番待ちではなく「これから走る」だけ。そのまま数えると、検証（Concurrent）の
    /// ダイアログへ「（残り 1 件）」が付いて次のイベントまで残る。**Exclusive に `Running` が
    /// 1 件も無ければ先頭の 1 件を差し引く**——何も走っていなければディスパッチャは必ず先頭を
    /// 起こすので、先頭は待っていない（完了直後の「A を消した → B を `Running` にする」の隙間も
    /// 同じ形で、B はまさに走り出すところ）。並列実行（#1475）で走っているジョブがあるときに
    /// 投入した非競合のジョブも同じく「これから走る」だが、ここでは見分けられない（キーは
    /// ディスパッチャしか知らない）。そちらは窓が開いた瞬間に全窓のラベルを引き直す
    /// （`handle_file_op_progress`）ことで消える。
    ///
    /// 中止を頼んだ待機ジョブ（`cancel_requested`）は数える。ワーカーが取り出すまでキューに
    /// 居るのは変わらないので、「溜まっている」という意味では他の待機ジョブと同じ。
    pub(super) fn queued_exclusive_count(
        jobs: &[crate::application::job_manager::JobDescriptor],
    ) -> usize {
        use crate::application::job_manager::{JobLane, JobStatus};
        let exclusive = || jobs.iter().filter(|job| job.lane == JobLane::Exclusive);
        let queued = exclusive()
            .filter(|job| job.status == JobStatus::Queued)
            .count();
        let lane_is_busy = exclusive().any(|job| job.status == JobStatus::Running);
        if lane_is_busy {
            queued
        } else {
            queued.saturating_sub(1)
        }
    }

    /// 「（残り N 件）」を **Exclusive レーンのジョブのダイアログにだけ**付ける（#2021）。
    ///
    /// 残り件数は Exclusive の順番待ち（[`Self::queued_exclusive_count`]）なので、Concurrent の
    /// 検証のダイアログに付けると「検証の後ろに N 件並んでいる」と読める——#2022 が消した
    /// 誤読の再来になる。`job_id` の記述子が見つからない（registry に無い）ときも 0。
    pub(super) fn remaining_for(
        jobs: &[crate::application::job_manager::JobDescriptor],
        job_id: crate::application::job_manager::JobId,
    ) -> usize {
        use crate::application::job_manager::JobLane;
        match jobs.iter().find(|j| j.id == job_id) {
            Some(job) if job.lane == JobLane::Exclusive => Self::queued_exclusive_count(jobs),
            _ => 0,
        }
    }

    /// 開いている進捗ダイアログが使っていない最小のカスケード段（#2021）。
    /// 先に開いた窓が閉じた後に開く窓は空いた段（親の中央）へ戻る。
    pub(super) fn next_free_slot(used: impl Iterator<Item = usize>) -> usize {
        let used: std::collections::HashSet<usize> = used.collect();
        (0..).find(|slot| !used.contains(slot)).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::history_manager::HistoryManager;
    use crate::domain::virtual_path::VirtualPath;
    use crate::presentation::windows::window_state::FocusedPane;
    use crate::presentation::windows::window_state::layout_state::LayoutState;
    use crate::presentation::windows::window_state::pane_manager::PaneManager;
    use crate::presentation::windows::window_state::search_state::SearchState;
    use crate::presentation::windows::window_state::state::{UIState, WindowServices, WindowState};
    use crate::presentation::windows::window_state::theme_state::ThemeState;
    use crate::presentation::windows::window_state::tree_view_state::TreeViewState;
    use crate::presentation::windows::window_state::ui_components::UIComponents;
    use crate::tests::mocks::file_system_mock::MockFileSystem;
    use crate::tests::mocks::service_mock::{MockDialogService, ProgressEvent};
    use crate::tests::mocks::ui_mock::MockViewFactory;
    use crate::tests::modal_pump::with_modal_pump;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    fn progress_info(
        total_items: usize,
        total_bytes: u64,
        processed_bytes: u64,
        byte_scope: crate::domain::file_system::ByteProgressScope,
    ) -> ProgressInfo {
        ProgressInfo {
            total_items,
            processed_items: 0,
            total_bytes,
            processed_bytes,
            current_item_name: "big.bin".to_string(),
            byte_scope,
        }
    }

    /// ジョブ単位の進捗ダイアログ（#2021）向けの最小ペイロード。
    fn progress_payload(
        job_id: crate::application::job_manager::JobId,
        total_items: usize,
        processed_items: usize,
    ) -> ProgressPayload {
        ProgressPayload {
            job_id,
            info: ProgressInfo {
                total_items,
                processed_items,
                total_bytes: 0,
                processed_bytes: 0,
                current_item_name: String::new(),
                byte_scope: crate::domain::file_system::ByteProgressScope::Item,
            },
        }
    }

    /// 包含マスクの展開が 0 件だっただけの報告（`nothing_matched`, #2577）は、履歴で「一部未転送」に
    /// しない。取りこぼしがあれば従来どおり「一部未転送」。
    ///
    /// 落ちる条件: 報告の有無だけで結末を決め、何も取りこぼしていない 0 件の転送を「一部未転送」と記録する。
    #[test]
    fn a_nothing_matched_report_is_not_recorded_as_incomplete() {
        use crate::presentation::components::job_history::JobOutcome;
        let report = |unfinished| crate::application::job_manager::TransferReport {
            unfinished,
            unfinished_src_fs: vec![],
            sources: vec![],
            nothing_matched: true,
        };
        let record = |r: &crate::application::job_manager::TransferReport| {
            FileOperationController::completed_job_record(
                crate::application::job_manager::JobId::from_raw(1),
                file_op::COPY_ITEMS,
                None,
                Ok(()),
                Some(r),
            )
            .outcome
        };

        assert_eq!(record(&report(vec![])), JobOutcome::Succeeded);
        assert_eq!(
            record(&report(vec![
                crate::domain::file_system::UnfinishedItem::from_path(
                    std::path::PathBuf::from("C:\\a.txt"),
                    crate::domain::file_system::UnfinishedKind::Skipped,
                )
            ])),
            JobOutcome::Incomplete
        );
    }

    /// 対象の収集が長引いたとき（`ByteProgressScope::Collecting`, #2577）は、処理件数が 0 でも
    /// 進捗ダイアログを出し、速度の行に「対象を集めています」を出す。収集でない 0 件の進捗では
    /// 従来どおり出さない（上書き確認より先に割り込まない）。
    ///
    /// 落ちる条件: 収集中でも隠したまま（何も見えずキャンセルできない）、または 0 件の進捗一般で出す。
    /// 一致がまだ 0 件・1 件の「収集中」（#2577）でも、ダイアログが無ければ作って出す。作るのは
    /// 複数ファイル用の窓（収集中の件数は最終の件数ではないので、1 件で単一用に固定しない）。
    ///
    /// 落ちる条件: `total_items == 0` の収集中を初期化通知として捨てる（一致 0 件のまま長く続く
    /// 収集で何も見えず中断できない）、または 1 件の収集中で単一ファイル用の窓を選ぶ。
    #[test]
    fn collecting_progress_creates_a_multi_file_dialog_even_with_few_matches() {
        let window = HWND(std::ptr::null_mut());
        for found in [0usize, 1] {
            let (mut state, dialog, _fs) = setup_test_state();
            let job = crate::application::job_manager::JobId::from_raw(1);
            let mut collecting = progress_payload(job, found, 0);
            collecting.info.byte_scope = crate::domain::file_system::ByteProgressScope::Collecting;

            FileOperationController::handle_file_op_progress(&mut state, window, collecting);

            let entry = state
                .ui
                .progress_dialogs
                .get(&job)
                .unwrap_or_else(|| panic!("found={found}: ダイアログが作られるべき"));
            assert!(entry.shown, "found={found}");
            let totals = dialog.progress_created_totals.lock().unwrap().clone();
            assert_eq!(totals.len(), 1);
            assert!(
                totals[0] >= 2,
                "found={found}: 複数ファイル用を選ぶ（{totals:?}）"
            );
        }
    }

    #[test]
    fn collecting_progress_reveals_the_dialog() {
        crate::tests::i18n::init_i18n();
        let (mut state, _dialog, _fs) = setup_test_state();
        let job = crate::application::job_manager::JobId::from_raw(1);
        let window = HWND(std::ptr::null_mut());

        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job, 3, 0),
        );
        assert!(
            !state.ui.progress_dialogs[&job].shown,
            "0 件の進捗では出さない"
        );

        let mut collecting = progress_payload(job, 3, 0);
        collecting.info.byte_scope = crate::domain::file_system::ByteProgressScope::Collecting;
        FileOperationController::handle_file_op_progress(&mut state, window, collecting);
        assert!(state.ui.progress_dialogs[&job].shown, "収集中は出す");

        let mut estimator = crate::application::transfer_rate::TransferRateEstimator::default();
        let mut info = progress_info(
            3,
            0,
            0,
            crate::domain::file_system::ByteProgressScope::Collecting,
        );
        info.processed_items = 0;
        assert_eq!(
            FileOperationController::rate_line(&mut estimator, std::time::Instant::now(), &info),
            crate::fl!("progress-collecting-items", found = 3)
        );
    }

    /// 検証段階の操作ラベルは「（検証中）」を添え、そうでなければ添えない。順番待ちの件数と併記しても
    /// 検証中の印は残る。
    ///
    /// 落ちる条件: 検証中でも印が付かない、検証中でないのに付く、件数付きのラベルで印が落ちる。
    #[test]
    fn operation_label_marks_the_verify_phase() {
        crate::tests::i18n::init_i18n();
        let verifying = crate::fl!("progress-operation-verifying", operation = "BASE");
        assert!(verifying.contains("BASE"));
        assert_ne!(
            verifying, "BASE",
            "ID 同士の比較になっている（i18n 未初期化）"
        );

        assert_eq!(
            FileOperationController::compose_operation_label("BASE", 0, false),
            "BASE"
        );
        assert_eq!(
            FileOperationController::compose_operation_label("BASE", 0, true),
            verifying
        );
        let queued = FileOperationController::compose_operation_label("BASE", 2, true);
        assert!(queued.starts_with(&verifying), "{queued}");
        assert!(queued.len() > verifying.len(), "{queued}");
        let plain_queued = FileOperationController::compose_operation_label("BASE", 2, false);
        assert!(!plain_queued.starts_with(&verifying), "{plain_queued}");
    }

    /// 検証段階の最初の進捗で entry が `verifying` になり、速度推定がコピー段階の観測を捨てる。
    /// 2 回目以降の検証進捗では推定を捨てない。
    ///
    /// 落ちる条件: 印が立たない、推定器をやり直さない、検証進捗のたびにやり直す。
    #[test]
    fn first_verify_progress_marks_the_entry_and_resets_the_rate() {
        use crate::domain::file_system::ByteProgressScope;
        let (mut state, _dialog, _fs) = setup_test_state();
        let job = crate::application::job_manager::JobId::from_raw(1);
        let window = HWND(std::ptr::null_mut());

        let mut copying = progress_payload(job, 1, 0);
        copying.info.byte_scope = ByteProgressScope::Job;
        copying.info.total_bytes = 100 << 20;
        FileOperationController::handle_file_op_progress(&mut state, window, copying);
        assert!(!state.ui.progress_dialogs[&job].verifying);
        let copy_rate = format!("{:?}", state.ui.progress_dialogs[&job].rate);

        let verify = |processed: u64| {
            let mut p = progress_payload(job, 1, 0);
            p.info.byte_scope = ByteProgressScope::Verify;
            p.info.total_bytes = 200 << 20;
            p.info.processed_bytes = processed;
            p
        };
        FileOperationController::handle_file_op_progress(&mut state, window, verify(0));
        let entry = &state.ui.progress_dialogs[&job];
        assert!(entry.verifying);
        // 検証の最初の観測 1 点だけを持つ状態＝コピー段階の観測とは別物。
        let after_first = format!("{:?}", entry.rate);
        assert_ne!(after_first, copy_rate, "推定器がやり直されていない");

        FileOperationController::handle_file_op_progress(&mut state, window, verify(1 << 20));
        let after_second = format!("{:?}", state.ui.progress_dialogs[&job].rate);
        assert_ne!(
            after_second, after_first,
            "2 回目の観測が積まれていない（毎回やり直している）"
        );
    }

    /// ジョブ一覧の詳細は、移動なら移動版の見出しと理由で組まれる（#2621）。
    ///
    /// 落ちる条件: 移動の検証の行にコピー用の見出し・理由が出る、移動版の訳が引けない。
    #[test]
    fn move_job_detail_uses_the_move_wording_for_verify_rows() {
        crate::tests::i18n::init_i18n();
        let report = crate::application::job_manager::TransferReport {
            unfinished: vec![crate::domain::file_system::UnfinishedItem::from_path(
                std::path::PathBuf::from("C:\\a.txt"),
                crate::domain::file_system::UnfinishedKind::VerifyMismatch,
            )],
            unfinished_src_fs: vec![],
            sources: vec![],
            nothing_matched: false,
        };
        let detail = |op| {
            FileOperationController::completed_job_record(
                crate::application::job_manager::JobId::from_raw(1),
                op,
                None,
                Ok(()),
                Some(&report),
            )
            .detail
        };
        let moved = detail(file_op::MOVE_ITEMS);
        let copied = detail(file_op::COPY_ITEMS);
        assert!(!moved.is_empty());
        assert_ne!(moved, copied, "移動がコピーと同じ見出し・理由");
        assert!(!moved.contains("job-list-detail"), "{moved}");
        assert!(!moved.contains("transfer-report-reason"), "{moved}");
    }

    /// 検証から別の段階へ戻ったら印を戻し、推定器をやり直す（#2621）。
    ///
    /// 落ちる条件: 戻さない（「（検証中）」が次のコピーまで残る）、戻すときに推定器をやり直さない。
    #[test]
    fn verifying_flag_clears_when_copy_progress_resumes() {
        use crate::domain::file_system::ByteProgressScope;
        let (mut state, _dialog, _fs) = setup_test_state();
        let job = crate::application::job_manager::JobId::from_raw(1);
        let window = HWND(std::ptr::null_mut());

        let payload = |scope: ByteProgressScope, total: u64, processed: u64| {
            let mut p = progress_payload(job, 1, 0);
            p.info.byte_scope = scope;
            p.info.total_bytes = total;
            p.info.processed_bytes = processed;
            p
        };
        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            payload(ByteProgressScope::Job, 100 << 20, 0),
        );
        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            payload(ByteProgressScope::Verify, 200 << 20, 0),
        );
        assert!(state.ui.progress_dialogs[&job].verifying);
        let verify_rate = format!("{:?}", state.ui.progress_dialogs[&job].rate);

        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            payload(ByteProgressScope::Job, 100 << 20, 1 << 20),
        );
        let entry = &state.ui.progress_dialogs[&job];
        assert!(!entry.verifying, "コピー段階へ戻っても検証中のまま");
        assert_ne!(
            format!("{:?}", entry.rate),
            verify_rate,
            "推定器がやり直されていない"
        );

        // 戻ったあとの 2 回目の Job 進捗ではやり直さない（毎回捨てない）。
        let after_first = format!("{:?}", entry.rate);
        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            payload(ByteProgressScope::Job, 100 << 20, 2 << 20),
        );
        assert_ne!(
            format!("{:?}", state.ui.progress_dialogs[&job].rate),
            after_first,
            "2 回目の観測が積まれていない（毎回やり直している）"
        );
    }

    #[test]
    fn rate_line_is_empty_until_the_estimate_is_available() {
        use crate::application::transfer_rate::TransferRateEstimator;
        use crate::domain::file_system::ByteProgressScope;
        use std::time::{Duration, Instant};

        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        // 1 点目は観測時間ゼロ＝まだ推定できない。行は空のままにする。
        assert_eq!(
            FileOperationController::rate_line(
                &mut est,
                base,
                &progress_info(1, 100 << 20, 0, ByteProgressScope::Job)
            ),
            ""
        );
        // 1 秒ぶん観測すれば行が埋まる。
        let line = FileOperationController::rate_line(
            &mut est,
            base + Duration::from_secs(1),
            &progress_info(1, 100 << 20, 10 << 20, ByteProgressScope::Job),
        );
        assert!(!line.is_empty(), "推定できたのに行が空のまま");
    }

    #[test]
    fn rate_line_stays_empty_for_transfers_without_byte_progress() {
        use crate::application::transfer_rate::TransferRateEstimator;
        use crate::domain::file_system::ByteProgressScope;
        use std::time::{Duration, Instant};

        // 件数だけを通知する FS（WebDAV / 簡易 REST 三種 / 接続型）はバイト量を持たない。
        // いくら時間が経っても速度は出さない。
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        for secs in 0..5 {
            let line = FileOperationController::rate_line(
                &mut est,
                base + Duration::from_secs(secs),
                &progress_info(5, 0, 0, ByteProgressScope::Item),
            );
            assert_eq!(line, "", "{secs} 秒目");
        }
    }

    #[test]
    fn rate_line_says_calculating_while_the_total_is_being_scanned() {
        use crate::application::transfer_rate::TransferRateEstimator;
        use crate::domain::file_system::ByteProgressScope;
        use std::time::{Duration, Instant};

        // フォルダーを含むローカル転送は分母の走査中もバイト値が 0 のまま（#1234）。
        // ここを空欄にすると、値の出ない転送と見分けが付かないまま黙ることになる。
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        let calculating = FileOperationController::rate_line(
            &mut est,
            base,
            &progress_info(1, 0, 0, ByteProgressScope::Calculating),
        );
        assert!(!calculating.is_empty(), "走査中の表示が空のまま");
        assert_ne!(
            calculating,
            FileOperationController::rate_line(
                &mut est,
                base,
                &progress_info(5, 0, 0, ByteProgressScope::Item)
            ),
            "走査中とバイト進捗なしが同じ表示になっている"
        );

        // 走査が終われば通常どおり速度へ切り替わる。
        est.observe(
            base,
            &progress_info(1, 100 << 20, 0, ByteProgressScope::Job),
        );
        let line = FileOperationController::rate_line(
            &mut est,
            base + Duration::from_secs(1),
            &progress_info(1, 100 << 20, 10 << 20, ByteProgressScope::Job),
        );
        assert!(!line.is_empty());
        assert_ne!(line, calculating, "走査が終わっても計算中のまま");
    }

    /// 単一ソース化 (#625): 1 件を選択状態にした MockListView を作る。items はモデル経由で
    /// 供給する（`set_model` は選択をリセットするため、チェック設定はその後に行う）。
    fn single_selected_lv(
        name: &str,
        path: &str,
    ) -> Box<crate::tests::mocks::ui_mock::MockListView> {
        use crate::application::item_model::FileItemModel;
        use crate::presentation::components::specs::ListViewOperation;
        let items = vec![crate::domain::file_system::FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            crate::domain::file_system::FileType::File,
            0,
            None,
            0,
        )];
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        mock_lv.set_model(Box::new(FileItemModel::new(items)));
        mock_lv.checked_indices.lock().unwrap().push(0);
        mock_lv
    }

    /// 複数件を選択状態にした MockListView を作る（#935 の一括リネーム導線テスト用）。
    fn multi_selected_lv(
        entries: &[(&str, &str)],
    ) -> Box<crate::tests::mocks::ui_mock::MockListView> {
        use crate::application::item_model::FileItemModel;
        use crate::presentation::components::specs::ListViewOperation;
        let items = entries
            .iter()
            .map(|(name, path)| {
                crate::domain::file_system::FileItem::new(
                    name.to_string(),
                    PathBuf::from(path),
                    crate::domain::file_system::FileType::File,
                    0,
                    None,
                    0,
                )
            })
            .collect();
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        mock_lv.set_model(Box::new(FileItemModel::new(items)));
        {
            let mut checked = mock_lv.checked_indices.lock().unwrap();
            for i in 0..entries.len() {
                checked.push(i as i32);
            }
        }
        mock_lv
    }

    /// 全件が実行対象（`Ok`）の単純なプランを組む。
    fn ok_plan(entries: &[(&str, &str)]) -> crate::application::batch_rename::RenamePlan {
        use crate::application::batch_rename::{EntryStatus, RenamePlan, RenamePlanEntry};
        RenamePlan {
            entries: entries
                .iter()
                .map(|(old, new)| RenamePlanEntry {
                    old_path: PathBuf::from(format!("C:\\{old}")),
                    old_name: (*old).to_string(),
                    new_name: (*new).to_string(),
                    new_path: PathBuf::from(format!("C:\\{new}")),
                    status: EntryStatus::Ok,
                })
                .collect(),
        }
    }

    pub(super) fn setup_test_state() -> (WindowState, Arc<MockDialogService>, Arc<MockFileSystem>) {
        let dialog_service = Arc::new(MockDialogService::new());
        let file_system = Arc::new(MockFileSystem::new(vec![]));
        let history_manager = Arc::new(HistoryManager::new());
        let view_factory = Arc::new(MockViewFactory);

        let cloud_fs = Arc::new(crate::application::navigator::CloudFileSystems::new());
        let sftp_connections = crate::infrastructure::sftp_filesystem::SftpConnections::for_test();
        let ftp_connections = crate::infrastructure::ftp_filesystem::FtpConnections::for_test();
        let webdav_connections =
            crate::infrastructure::webdav_filesystem::WebDavConnections::for_test();
        let s3_connections = crate::infrastructure::s3_filesystem::S3Connections::for_test();
        let seafile_connections =
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test();
        let mega_connections = crate::infrastructure::mega_filesystem::MegaConnections::for_test();
        let services = WindowServices {
            shared: None,
            job_manager: None,
            auth_services: Arc::new(crate::application::auth_services::AuthServices::new()),
            history_manager: history_manager.clone(),
            registered_folder_manager: Arc::new(
                crate::application::registered_folder_manager::RegisteredFolderManager::new(),
            ),
            tab_decoration_manager: Arc::new(
                crate::application::tab_decoration_manager::TabDecorationManager::new(),
            ),
            config_repository: None,
            tag_repository: None,
            tab_set_repository: None,
            folder_size_cache: None,
            folder_size_cache_repository: None,
            file_system: file_system.clone(),
            shell_fs: file_system.clone(),
            cloud_fs: cloud_fs.clone(),
            sftp_connections: sftp_connections.clone(),
            ftp_connections: ftp_connections.clone(),
            webdav_connections: webdav_connections.clone(),
            s3_connections: s3_connections.clone(),
            seafile_connections: seafile_connections.clone(),
            mega_connections: mega_connections.clone(),
            file_operation_notifier: Arc::new(
                crate::tests::mocks::service_mock::CapturingFileOperationNotifier::new(),
            ),
            list_directory_notifier: Arc::new(
                crate::application::job_manager::NoopListDirectoryNotifier,
            ),
            tree_expansion_notifier: Arc::new(
                crate::application::job_manager::NoopTreeExpansionNotifier,
            ),
            role_resolved_notifier: Arc::new(
                crate::application::job_manager::NoopRoleResolvedNotifier,
            ),
            sort_done_notifier: Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
            preview_ready_notifier: Arc::new(
                crate::application::job_manager::NoopPreviewReadyNotifier,
            ),
            shortcut_resolved_notifier: Arc::new(
                crate::application::job_manager::NoopShortcutResolvedNotifier,
            ),
            duplicate_name_resolved_notifier: Arc::new(
                crate::application::job_manager::NoopDuplicateNameResolvedNotifier,
            ),
            folder_size_notifier: Arc::new(crate::application::job_manager::NoopFolderSizeNotifier),
            metadata_scan_notifier: Arc::new(
                crate::application::job_manager::NoopMetadataScanNotifier,
            ),
            info_metadata_notifier: Arc::new(
                crate::application::job_manager::NoopInfoMetadataNotifier,
            ),
            preview_resolver: Arc::new(
                crate::infrastructure::preview_resolver::NativePreviewResolver::new(),
            ),
            shortcut_resolver: Arc::new(crate::infrastructure::shortcut::NativeShortcutResolver),
            role_resolver: Arc::new(
                crate::infrastructure::system_icon::DefaultRoleResolver::default(),
            ),
            thumbnail_resolver: Arc::new(crate::infrastructure::thumbnail::ThumbnailResolver::new()),
            sync_status_resolver: Arc::new(crate::infrastructure::sync_status::SyncStatusResolver),
            zone_id_resolver: Arc::new(crate::infrastructure::zone_identifier::ZoneIdResolver),
            metadata_resolver: Arc::new(crate::infrastructure::item_metadata::MetadataResolver),
            overlay_providers: Arc::new(
                crate::application::overlay_provider::OverlayProviderRegistry::new(),
            ),
            archive_factory: Box::new(
                crate::infrastructure::archive_filesystem::ArchiveFileSystemFactoryImpl::for_tests(
                ),
            ),
            archive_providers: vec![],
            archive_encoding: Arc::new(
                crate::application::archive_encoding::ArchiveEncoding::default(),
            ),
            archive_password: Arc::new(crate::application::archive_password::ArchivePassword::new()),
            dialog_service: dialog_service.clone(),
            view_factory,
            jump_list_publisher: Arc::new(crate::domain::jump_list::NoopJumpListPublisher),
            published_jump_list: None,
            jump_list_recent_enabled: true,
        };

        let initial_pane = crate::presentation::components::pane::Pane::new(
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            file_system.clone(),
            file_system.clone(),
            cloud_fs.clone(),
            Arc::new(crate::application::auth_services::AuthServices::new()),
            sftp_connections.clone(),
            ftp_connections.clone(),
            webdav_connections.clone(),
            s3_connections.clone(),
            seafile_connections.clone(),
            mega_connections.clone(),
            Box::new(
                crate::infrastructure::archive_filesystem::ArchiveFileSystemFactoryImpl::for_tests(
                ),
            ),
            vec![],
            services.tab_decoration_manager.clone(),
        );

        let ui = UIState {
            pane_manager: PaneManager::new(initial_pane),
            tree_view_state: TreeViewState::default(),
            layout_state: LayoutState::default(),
            ui_components: UIComponents::default(),
            theme_state: ThemeState::new(crate::presentation::theme::Theme::new(&None)),
            search_state: SearchState::default(),
            pending_prefix: Default::default(),
            migemo: Default::default(),
            disk_space: Default::default(),
            home_load: Default::default(),
            folder_existence: Default::default(),
            fs_event_stat: Default::default(),
            main_window: None,
            processing_tasks_count: 0,
            progress_dialogs: Default::default(),
            current_op_label: None,
            pending_op_labels: Default::default(),
            job_history: Default::default(),
            pending_apply_view_props: Default::default(),
            pending_unblock: Default::default(),
            pending_folder_sync: Default::default(),
            pending_file_verify: Default::default(),
            pending_create_checksum: Default::default(),
            pending_verify_checksum: Default::default(),
            pending_analyze_text: Default::default(),
            pending_convert_text: Default::default(),
            pending_rotate_images: Default::default(),
            pending_transfer_report: Default::default(),
            archive_prompt: Default::default(),
            folder_size: None,
            pending_duplicate_scan: Default::default(),
            pending_export_list: Default::default(),
            pending_create_dirs: Default::default(),
            pending_create_files: Default::default(),
            pending_copy_dir_tree: Default::default(),
            pending_compare_mark: Default::default(),
            pending_diff_fetch: Default::default(),
            remote_edits: Default::default(),
            pending_filtered_delete: Default::default(),
            pending_paste_move: Default::default(),
            pending_paste_temp: Default::default(),
            pending_move_into_new_dir: Default::default(),
            pending_enter_created_dir: Default::default(),
            command_sequence: None,
            last_focused_hwnd: None,
            toast_manager: None,
            roles_updater: crate::application::roles_updater::ViewportRolesUpdater::new(),
            tip_thumb_job: None,
            panels: Vec::new(),
            dir_watchers: Vec::new(),
            search_watchers: Vec::new(),
            watch: Default::default(),
            nav_sync: None,
            global_hide: Default::default(),
            applied_view: Default::default(),
            icons: Default::default(),
            tree_watch: Default::default(),
            undo: Default::default(),
            active_shell_menu: None,
            clipboard: Default::default(),
            file_colors: Default::default(),
            overlay_badges: Default::default(),
            overlay_scan: Default::default(),
            tags: Default::default(),
            in_flight_shortcut: None,
            in_flight_duplicate_name: None,
            frozen_drag_source: None,
            pinned_drag_source: None,
            mark_memory: None,
        };

        (WindowState { ui, services }, dialog_service, file_system)
    }

    #[test]
    fn test_handle_delete_cancel() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        // Set up selection
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // Mock selection empty -> should return early
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        // No dialog should be shown if no paths selected
        assert!(
            dialog_service
                .delete_confirm_results
                .lock()
                .unwrap()
                .is_empty()
        );
    }

    /// 選択が無いときの名前変更（`F2` / `R`）は、ダイアログを開かずに何もせず戻る。
    ///
    /// 旧テストは「落ちない」だけを見ていたため（#894）、ガードが外れてダイアログが開き
    /// 改名ジョブまで投入されても緑のままだった。ダイアログ結果を**積んでおいて消費されない
    /// こと**で「開かれていない」を観測する。
    #[test]
    fn test_handle_rename_no_selection() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        // 初期ペインは list_view 未設定 ＝ 選択ゼロ。
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        // ガードが壊れていればこの結果が消費され、改名ジョブが走る。
        dialog_service.push_rename_result(Some("new.txt".to_string()));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_rename_path(s, w)
        });

        // 単一リネームダイアログは開かれない ＝ 結果キューが手つかずで残る。
        assert_eq!(
            dialog_service.rename_results.lock().unwrap().len(),
            1,
            "選択ゼロでリネームダイアログを開いてはいけない"
        );
        // 一括リネーム（#935）へも分岐しない。
        assert!(dialog_service.batch_rename_items.lock().unwrap().is_empty());
        // ジョブも Undo 文脈も生まれない。
        assert_eq!(state.ui.processing_tasks_count, 0);
        assert!(state.ui.undo.pending.is_empty());
    }

    #[test]
    fn test_handle_delete_cancel_with_selection() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        // Set up selection
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("test.txt", "C:\\test.txt"));

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // Inject dialog result: false (Cancel)
        dialog_service.push_delete_confirm_result(false);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        // Verify no tasks started
        assert_eq!(state.ui.processing_tasks_count, 0);
        assert!(
            dialog_service
                .delete_confirm_results
                .lock()
                .unwrap()
                .is_empty()
        );
    }

    /// #463: 削除確認ダイアログには、パス由来の `file_name()` ではなく `FileItem.name`
    /// （実名）が渡る。Google Drive のように path が `gdrive://{id}` で表示名と一致しない
    /// FS でも、不透明な file_id ではなく実ファイル名が表示されることを保証する。
    #[test]
    fn test_handle_delete_uses_display_name_not_path() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        // Set up selection: 表示名と path が一致しない（GD 相当）アイテム
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view =
            Some(single_selected_lv("real_name.txt", "gdrive://opaqueid123"));

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // キャンセルしてもダイアログ呼び出し時の名前は記録される
        dialog_service.push_delete_confirm_result(false);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        let names = dialog_service.delete_confirm_names.lock().unwrap().clone();
        assert_eq!(names, vec!["real_name.txt".to_string()]);
    }

    /// アクティブペインのカレントを読み取り専用 FS（アーカイブ相当）に差し替える。
    fn make_pane_read_only(state: &mut WindowState) {
        use crate::tests::mocks::MockReadOnlyFs;
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_fs_for_test(Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![]))));
    }

    /// 1 件選択された状態のリストを、読み取り専用ペインに用意する（#1328 のガード検証用）。
    fn read_only_pane_with_selection() -> (WindowState, Arc<MockDialogService>) {
        let (mut state, dialog_service, _fs) = setup_test_state();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(single_selected_lv("test.txt", "C:\\test.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        make_pane_read_only(&mut state);
        (state, dialog_service)
    }

    /// 読み取り専用の場所（アーカイブ等）の削除は、**確認ダイアログを出す前**に弾くこと（#1328）。
    ///
    /// ガードが無いと「削除しますか」に答えたあとでジョブ層まで進み、`Unsupported` の I/O エラーで
    /// 落ちていた。「はい」を積んだうえでダイアログが 1 度も開かないことを見る——戻り値が消費
    /// されずに残っていることが、開いていない証拠になる。
    #[test]
    fn read_only_fs_blocks_delete_before_the_confirm_dialog() {
        let (mut state, dialog_service) = read_only_pane_with_selection();
        dialog_service.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        assert!(
            dialog_service
                .delete_confirm_names
                .lock()
                .unwrap()
                .is_empty(),
            "確認ダイアログを開いてはいけない"
        );
        assert!(
            !dialog_service
                .delete_confirm_results
                .lock()
                .unwrap()
                .is_empty(),
            "積んだ戻り値が消費されていない＝ダイアログは開いていない"
        );
        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    /// 恒久削除（#862）も同じく確認ダイアログの前で弾くこと（#1328）。取り返しがつかない側の
    /// 入口だけガードが抜ける、を防ぐ。
    #[test]
    fn read_only_fs_blocks_permanent_delete_before_the_confirm_dialog() {
        let (mut state, dialog_service) = read_only_pane_with_selection();
        dialog_service.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths_permanently(s, w)
        });

        assert!(
            dialog_service
                .delete_confirm_names
                .lock()
                .unwrap()
                .is_empty(),
            "確認ダイアログを開いてはいけない"
        );
    }

    /// 読み取り専用の場所の名前の変更も、**ダイアログを出す前**に弾くこと（#1328）。
    #[test]
    fn read_only_fs_blocks_rename_before_the_dialog() {
        let (mut state, dialog_service) = read_only_pane_with_selection();
        dialog_service.push_rename_result(Some("renamed.txt".to_string()));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_rename_path(s, w)
        });

        assert!(
            dialog_service.rename_calls.lock().unwrap().is_empty(),
            "リネームダイアログを開いてはいけない"
        );
    }

    /// ツリーで実階層のフォルダー（`C:\dir\sub`）を選択した状態を作る。
    ///
    /// **親ノードを持たせるのが要点**。ルートノードはセクション見出し等の疑似ノード扱いで
    /// `is_renamable_tree_node` が偽を返し（#1050）、改名がガードの手前で空振りしてしまう。
    fn with_selected_tree_node(state: &mut WindowState) {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::MockTreeView;

        let dir_item = |path: &str, name: &str| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(path),
                FileType::Directory,
                0,
                None,
                0,
            )
        };
        let tv = MockTreeView::new(vec![dir_item("C:\\dir", "dir")]);
        tv.expand_node(0);
        let children =
            TreeViewOperation::set_children(&tv, 0, vec![dir_item("C:\\dir\\sub", "sub")]);
        let sub = children[0];
        TreeViewOperation::select_node(&tv, sub);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(0, VirtualPath::Physical(PathBuf::from("C:\\dir")));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(sub, VirtualPath::Physical(PathBuf::from("C:\\dir\\sub")));
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
    }

    /// **ツリー**にフォーカスがあるときは、アクティブペインが読み取り専用でも実行側ガードが
    /// 通すこと（#1328、PR #1543 のレビュー指摘 / #1545）。
    ///
    /// ツリーの対象はアクティブペインとは別の場所を指しうる（アーカイブを開いたままツリー上の
    /// ローカルフォルダーを消す等）。判定に使う FS は**対象ノードのパス**から引く（#1545）ので、
    /// ここではローカルの書き込み可能な FS になり、ペインの読み取り専用は関係しない。以前は
    /// 「対象 FS が確定しないから判定を見送る」で同じ結果を得ていたが、それは同時にツリーの
    /// 読み取り専用ノードも素通ししていた。
    #[test]
    fn read_only_pane_does_not_block_delete_when_the_tree_has_focus() {
        let (mut state, dialog_service, _fs) = setup_test_state();
        with_selected_tree_node(&mut state);
        make_pane_read_only(&mut state);

        // キャンセルを積む（ダイアログまで進むことだけを見て、実際には消さない）。
        dialog_service.push_delete_confirm_result(false);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        assert_eq!(
            dialog_service.delete_confirm_names.lock().unwrap().clone(),
            vec!["sub".to_string()],
            "ツリー対象の削除は、読み取り専用ペインを開いていても確認ダイアログまで進む"
        );
    }

    /// 逆に、**ツリーのノード自身が読み取り専用**なら、アクティブペインが書き込み可能でも
    /// 削除は確認ダイアログの手前で止まること（#1545）。
    ///
    /// これが #1545 で埋まった穴そのもの。以前は「ツリーフォーカス時は対象 FS が確定しない」と
    /// して判定ごと見送っていたため、読み取り専用ノードでも確認ダイアログまで進み、答えたあとに
    /// ジョブが失敗していた（#1328 が消したはずの症状）。対象ノードの FS を引くようになった今は、
    /// フォーカスの所在に関係なく手前で弾ける。
    #[test]
    fn read_only_tree_node_blocks_delete_even_when_the_pane_is_writable() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::MockTreeView;

        let (mut state, dialog_service, _fs) = setup_test_state();

        // 「ドライブ」セクション見出しは実 FS を持たない合成ビューで、書き込みに対応しない。
        // ペイン側（`C:\`）は書き込み可能なままにしておく。
        let section = "drives://";
        let tv = MockTreeView::new(vec![FileItem::new(
            "ドライブ".to_string(),
            PathBuf::from(section),
            FileType::Directory,
            0,
            None,
            0,
        )]);
        TreeViewOperation::select_node(&tv, 0);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(0, VirtualPath::Physical(PathBuf::from(section)));
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;

        dialog_service.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        assert!(
            dialog_service
                .delete_confirm_names
                .lock()
                .unwrap()
                .is_empty(),
            "読み取り専用のツリーノードでは確認ダイアログを開いてはいけない"
        );
    }

    /// 対象 FS を**明示して**呼ぶ削除（重複ファイル検索 #879 の結果ダイアログ経路）は、
    /// フォーカスがどこにあっても読み取り専用ガードを適用すること（#1328、PR #1543 レビュー指摘）。
    ///
    /// 渡される FS は走査時に捕まえた対象そのものの FS なので、フォーカスで見送る理由が無い。
    /// 選択由来の入口と同じ扱いにすると、走査中にユーザーがツリーへフォーカスを移しただけで
    /// 判定が抜け、「確認ダイアログのあとにジョブが失敗する」#1328 の症状が戻る。
    #[test]
    fn explicit_target_fs_is_guarded_even_when_the_tree_has_focus() {
        use crate::tests::mocks::MockReadOnlyFs;

        let (mut state, dialog_service, _fs) = setup_test_state();
        with_selected_tree_node(&mut state); // フォーカスはツリー
        // アクティブペインは書き込み可能なまま——見送りが「フォーカス由来」でないことを示す。
        let scanned_fs = Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));

        dialog_service.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths_with_fs(
                s,
                vec![(PathBuf::from("C:\\dup\\a.txt"), "a.txt".to_string())],
                scanned_fs,
                w,
                false,
            )
        });

        assert!(
            dialog_service
                .delete_confirm_names
                .lock()
                .unwrap()
                .is_empty(),
            "明示された対象 FS が読み取り専用なら、フォーカスに関係なく確認ダイアログを出さない"
        );
    }

    /// 名前の変更も同じく、ツリーフォーカス時はアクティブペインの可否で弾かないこと（#1328）。
    #[test]
    fn read_only_pane_does_not_block_rename_when_the_tree_has_focus() {
        let (mut state, dialog_service, _fs) = setup_test_state();
        with_selected_tree_node(&mut state);
        make_pane_read_only(&mut state);

        dialog_service.push_rename_result(None); // キャンセル
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_rename_path(s, w)
        });

        assert_eq!(
            dialog_service.rename_calls.lock().unwrap().clone(),
            vec!["sub".to_string()],
            "ツリー対象の改名は、読み取り専用ペインを開いていてもダイアログまで進む"
        );
    }

    /// 新規フォルダーも、**名前を訊くダイアログを出す前**に弾くこと（#1328）。
    ///
    /// メニュー・コマンドバーは `needs_writable_real_dest` でグレーになるが、`[keybindings]` で
    /// 割り当てたキーは `WM_COMMAND` を直接投げてここへ来る。
    #[test]
    fn read_only_fs_blocks_new_folder_before_the_input_dialog() {
        let (mut state, dialog_service) = read_only_pane_with_selection();
        dialog_service.push_create_dir_result(Some(("newdir", false)));

        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir(w)
        });

        assert!(
            dialog_service.input_calls.lock().unwrap().is_empty(),
            "入力ダイアログを開いてはいけない"
        );
    }

    // ─── 新規フォルダー作成 + 選択項目の移動（#1412） ──────────────────────

    /// ツリーに 1 ノードを置いて選択させる（フォーカスは呼び出し側が切り替える）。
    fn select_tree_node(state: &mut WindowState, path: &str, name: &str) {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::MockTreeView;

        let item = FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::Directory,
            0,
            None,
            0,
        );
        let tv = MockTreeView::new(vec![item]);
        TreeViewOperation::select_node(&tv, 0);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(0, VirtualPath::Physical(PathBuf::from(path)));
    }

    /// 新規フォルダー作成へ、1 件選択された一覧を用意する（ジョブマネージャー込み）。
    fn pane_with_selection_for_create_dir() -> (WindowState, Arc<MockDialogService>) {
        let (mut state, dialog_service, _fs) = setup_test_state();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(single_selected_lv("test.txt", "C:\\test.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        (state, dialog_service)
    }

    /// 新規フォルダー作成ダイアログの呼び出し記録から、**移動の行に関する分だけ**を取り出す
    /// `(移動を提示したか, 移動の初期チェック状態)`。
    ///
    /// 進入の行（#1483）は選択と無関係に常に出るので、移動の提示規則を見るテストがその値まで
    /// 引き受けると主題がぼやける。進入の初期値は
    /// [`create_dir_remembers_whether_to_enter_the_new_folder`] が別に見る。
    fn move_checkbox_calls(
        dialog_service: &crate::tests::mocks::service_mock::MockDialogService,
    ) -> Vec<(bool, bool)> {
        dialog_service
            .create_dir_calls
            .lock()
            .unwrap()
            .iter()
            .map(|(offer_move, move_checked, _enter_checked)| (*offer_move, *move_checked))
            .collect()
    }

    /// 「選択項目をこのフォルダーへ移動する」を提示するのは、**一覧にフォーカスがあり選択が
    /// あるとき**だけ（#1412）。専用コマンドから開いたときは最初からチェックが入る。
    ///
    /// ツリーを外す理由は実装コメントのとおり——ツリーの選択は「その場所そのもの」で、
    /// カレント直下に作ったフォルダーへ自分自身や祖先を入れる形になりうる。提示側と
    /// `needs_writable_and_list_target`（メニューの可否）が同じ規則であることも併せて押さえる。
    #[test]
    fn the_move_checkbox_is_offered_only_for_a_list_selection() {
        // 一覧に選択がある → 提示する（初期チェックは無し）。
        let (mut state, dialog_service) = pane_with_selection_for_create_dir();
        dialog_service.push_create_dir_result(None);
        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir(w)
        });
        assert_eq!(move_checkbox_calls(&dialog_service), [(true, false)]);

        // 専用コマンド（#1340 の提案）→ 最初からチェックが入る。
        let (mut state, dialog_service) = pane_with_selection_for_create_dir();
        dialog_service.push_create_dir_result(None);
        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir_with_selection(w)
        });
        assert_eq!(move_checkbox_calls(&dialog_service), [(true, true)]);

        // ツリーにフォーカス → 提示しない（専用コマンドから開いてもチェックは入らない）。
        // **ツリー側にも実際にノードを選ばせる**——ここを空のままにすると「対象が無いから
        // 提示しない」で通ってしまい、フォーカスを見ない実装でも緑になる。
        let (mut state, dialog_service) = pane_with_selection_for_create_dir();
        select_tree_node(&mut state, "C:\\dir", "dir");
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        assert!(
            crate::presentation::windows::window_state::TreeController::get_tree_selected_boundary_item(&state)
                .is_some(),
            "ツリーの対象が空では検査にならない（`selection_operation_entries` がここを読む）"
        );
        dialog_service.push_create_dir_result(None);
        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir_with_selection(w)
        });
        assert_eq!(move_checkbox_calls(&dialog_service), [(false, false)]);

        // 選択が空 → 提示しない。
        let (mut state, dialog_service, _fs) = setup_test_state();
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        dialog_service.push_create_dir_result(None);
        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir(w)
        });
        assert_eq!(move_checkbox_calls(&dialog_service), [(false, false)]);
    }

    /// チェックボックスを出す規則は、メニューの可否（`needs_writable_and_list_target`）と
    /// **食い違ってはいけない**（#1412）。
    ///
    /// 2 か所に同型の規則を持つので、片方を直したときにもう片方が取り残される（#1753 の型）。
    /// ここでは「提示するなら必ずメニューも押せる」を固定する——逆向き（押せるのに提示しない）
    /// は許す。メニュー側は選択が動くたびに通るホットパスなので `..`（親ディレクトリ）だけの
    /// フォーカスを除外できず（#1274 の意図的な例外）、実行側のほうが精密になるためである。
    #[test]
    fn offering_the_checkbox_implies_the_menu_command_is_enabled() {
        use crate::presentation::command_registry::enabled;
        use crate::presentation::components::menu;

        let cases: Vec<(&str, WindowState)> = vec![
            ("一覧に選択がある", pane_with_selection_for_create_dir().0),
            ("選択が無い", setup_test_state().0),
            ("ツリーにフォーカス", {
                let (mut s, _) = pane_with_selection_for_create_dir();
                select_tree_node(&mut s, "C:\\dir", "dir");
                s.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
                s
            }),
        ];
        let mut offered_at_least_once = false;
        for (why, mut state) in cases {
            if why == "選択が無い" {
                state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
            }
            let offered = FileOperationController::can_offer_move_into_new_dir(&state);
            let menu_enabled = enabled(
                menu::IDM_DIR_NEW_WITH_SELECTION,
                &super::StatusUiController::command_context(&state),
            );
            offered_at_least_once |= offered;
            assert!(
                !offered || menu_enabled,
                "{why}: チェックボックスを出すのにメニューが押せない"
            );
        }
        assert!(
            offered_at_least_once,
            "1 件も提示しない前提では含意の検査にならない"
        );
    }

    /// チェックを入れて確定すると、作成ジョブに紐づけて続きの move が控えられる（#1412）。
    ///
    /// 控えるのは**投入時に解決した項目列**。完了時に選択を読み直す実装だと、その間に走る
    /// 再列挙が選択を動かしうるうえ「コマンド起動時に選択されていた項目」でもなくなる。
    #[test]
    fn checking_the_move_registers_the_follow_up_transfer() {
        let (mut state, dialog_service) = pane_with_selection_for_create_dir();
        dialog_service.push_create_dir_result(Some(("newdir", true)));

        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir(w)
        });

        let pending = state
            .ui
            .pending_move_into_new_dir
            .values()
            .next()
            .expect("続きの move が控えられていない");
        assert_eq!(pending.name, "newdir");
        assert_eq!(
            pending
                .sources
                .iter()
                .map(|s| s.path.clone())
                .collect::<Vec<_>>(),
            vec![PathBuf::from("C:\\test.txt")]
        );

        // チェックを入れなければ控えない。
        let (mut state, dialog_service) = pane_with_selection_for_create_dir();
        dialog_service.push_create_dir_result(Some(("newdir", false)));
        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir(w)
        });
        assert!(state.ui.pending_move_into_new_dir.is_empty());
    }

    // ─── 一括フォルダー作成の振り分け（#1365） ──────────────────────────────

    /// 新規フォルダー作成ダイアログを `(入力, 移動するか)` で閉じた後の、控えの件数
    /// `(一括作成の結果の受け皿, 続きの move)` を返す。
    fn create_dir_routing(typed: &str, move_selection: bool) -> (usize, Vec<String>) {
        let (mut state, dialog_service) = pane_with_selection_for_create_dir();
        dialog_service.push_create_dir_result(Some((typed, move_selection)));
        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir(w)
        });
        (
            state.ui.pending_create_dirs.len(),
            state
                .ui
                .pending_move_into_new_dir
                .values()
                .map(|p| p.name.clone())
                .collect(),
        )
    }

    /// 複数項目・階層を含む入力は一括作成のジョブ 1 本へ、区切りの無い名前は従来の単一作成へ
    /// 振り分ける（#1365）。区切りの無い名前まで解釈器に通すと、クラウドで作れていた名前
    /// （`?` を含む等）を弾く退行になるので、単一作成側に残ることも押さえる。
    #[test]
    fn bulk_input_is_routed_to_one_create_dirs_job() {
        assert_eq!(create_dir_routing("a|b\\c", false).0, 1, "複数項目");
        assert_eq!(create_dir_routing("a\\b", false).0, 1, "1 項目の階層");
        assert_eq!(create_dir_routing("x\r\ny", false).0, 1, "改行区切り");
        assert_eq!(create_dir_routing("newdir", false).0, 0, "区切りなし");
        assert_eq!(create_dir_routing(" a |", false).0, 0, "畳むと 1 つの名前");
    }

    /// 1 項目の階層入力は移動を伴っても一括作成のジョブで作り（段ごとに作るので、名前に `\` を
    /// 許すクラウドでも 1 つの名前にならない）、移動の控えは同じジョブに階層ごとの名前で付ける
    /// （#1365）。複数項目で移動を選んだら、移動先が決まらないので**何も作らない**。
    #[test]
    fn moving_the_selection_needs_a_single_bulk_entry() {
        assert_eq!(
            create_dir_routing("sub/leaf", true),
            (1, vec!["sub\\leaf".to_string()])
        );
        assert_eq!(create_dir_routing("a|b", true), (0, Vec::new()));
    }

    /// 1 項目の階層入力（#1365）の「開く」「移動」の宛先は、1 段ずつその段の実パスで結ぶ。
    /// `join` へ `a\b` を丸ごと渡す実装だと、接続型 FS では `\` 入りの 1 つの名前の子になる。
    #[test]
    fn the_created_location_is_built_one_segment_at_a_time() {
        use crate::domain::virtual_path::VirtualPath;

        let parent = VirtualPath::from_string("sftp://user@host:22/home/u");
        let got = operations::created_dir_location(
            &parent,
            &[PathBuf::from("/home/u/a"), PathBuf::from("/home/u/a/b")],
            "a\\b",
        );
        let expected = parent
            .join("a")
            .and_then(|a| a.join("b"))
            .expect("sftp は名前で子を組める");
        assert_eq!(got.to_canonical_url(), expected.to_canonical_url());
    }

    /// id ベースのクラウドでは、中間の段も**実 id** で鎖に積む（#1365）。名前を id 欄へ積むと
    /// `..` やパンくずで戻った先が存在しない id を列挙する（各 provider の補完は 1 段のときだけ）。
    #[test]
    fn the_created_location_keeps_the_real_id_of_intermediate_segments() {
        use crate::domain::virtual_path::VirtualPath;

        let parent = VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        };
        let got = operations::created_dir_location(
            &parent,
            &[PathBuf::from("id-a"), PathBuf::from("id-b")],
            "a\\b",
        );
        let VirtualPath::GoogleDrive { segments } = got else {
            panic!("Google Drive の場所であること: {got:?}");
        };
        assert_eq!(
            segments,
            vec![
                ("root".to_string(), "Google Drive".to_string()),
                ("id-a".to_string(), "a".to_string()),
                ("id-b".to_string(), "b".to_string()),
            ]
        );
    }

    /// 解釈できない入力（`..`・絶対パス）は何も投入しない（#1365）。移動を選んだ形で見るのは、
    /// 単一作成へ素通しした実装なら移動の控えが残って見分けられるから。
    #[test]
    fn invalid_bulk_input_submits_nothing() {
        assert_eq!(create_dir_routing("a\\..", true), (0, Vec::new()));
        assert_eq!(create_dir_routing("\\abs", true), (0, Vec::new()));
    }

    /// 完了通知が運ぶ**実際に作られた場所**を宛先にする（#1412）。
    ///
    /// 合成した `{親}/{名前}` を使うと、ローカルでは正規化前のパス、ID ベースのクラウドでは
    /// 存在しない ID を宛先にしてしまう（`WritableFileSystem::create_dir` の規約）。ここでは
    /// FS が入力と**違う**パスを返した体で、そちらが宛先になることを見る。
    #[test]
    fn the_follow_up_move_targets_the_path_the_filesystem_reported() {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

        let (mut state, dialog_service) = pane_with_selection_for_create_dir();
        dialog_service.push_create_dir_result(Some(("newdir", true)));
        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir(w)
        });
        let job_id = *state
            .ui
            .pending_move_into_new_dir
            .keys()
            .next()
            .expect("続きの move が控えられていない");

        FileOperationController::handle_file_op_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            CompletePayload {
                subjects: None,
                job_id,
                op_type: crate::application::job_manager::file_op::CREATE_DIR,
                result: Ok(()),
                transfer_undo: Some(crate::application::job_manager::TransferUndoInfo {
                    virtual_trash_fs: None,
                    trash_gone: Vec::new(),
                    virtual_trashed: Vec::new(),
                    links: Default::default(),
                    items: vec![(PathBuf::from("C:\\"), PathBuf::from("C:\\actually-created"))],
                    clean: true,
                    overwrote: false,
                    overwritten: Vec::new(),
                    move_source_retained: false,
                    changed_any: false,
                    deleted_paths: Vec::new(),
                    deleted_src_fs: Vec::new(),
                    acl_snapshots: Vec::new(),
                    descended_placements: std::collections::HashMap::new(),
                    descendant_items: Default::default(),
                    retained_sources: Default::default(),
                    item_src_fs: Vec::new(),
                }),
                transfer_report: None,
            },
        );

        assert!(
            state.ui.pending_move_into_new_dir.is_empty(),
            "控えは結末に関わらず取り除く"
        );
        let transfer = state
            .ui
            .undo
            .pending
            .values()
            .find_map(|ctx| match ctx {
                JobHistoryContext::ForwardTransfer(pt) => Some(pt),
                _ => None,
            })
            .expect("move が投入されていない");
        assert_eq!(transfer.dest_dir, PathBuf::from("C:\\actually-created"));
        assert!(transfer.is_move);
    }

    /// 作成が失敗したら移動はしない（#1412）。宛先が無いので当然だが、控えは取り除く。
    #[test]
    fn a_failed_create_drops_the_follow_up_move() {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

        let (mut state, dialog_service) = pane_with_selection_for_create_dir();
        dialog_service.push_create_dir_result(Some(("newdir", true)));
        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir(w)
        });
        let job_id = *state.ui.pending_move_into_new_dir.keys().next().unwrap();

        FileOperationController::handle_file_op_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            CompletePayload {
                subjects: None,
                job_id,
                op_type: crate::application::job_manager::file_op::CREATE_DIR,
                result: Err(AppError::Unknown("already exists".to_string().into())),
                transfer_undo: None,
                transfer_report: None,
            },
        );

        assert!(state.ui.pending_move_into_new_dir.is_empty());
        assert!(
            !state
                .ui
                .undo
                .pending
                .values()
                .any(|ctx| matches!(ctx, JobHistoryContext::ForwardTransfer(_))),
            "作成が失敗したのに move が投入された"
        );
    }

    /// 成功したのに生成物のパスが載っていなければ、移動は**しない**（#1412）。
    ///
    /// 合成パスで代用すると ID ベースのクラウドで存在しない場所へ投げることになる。
    #[test]
    fn a_created_dir_without_a_reported_path_does_not_move_anything() {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

        let (mut state, dialog_service) = pane_with_selection_for_create_dir();
        dialog_service.push_create_dir_result(Some(("newdir", true)));
        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir(w)
        });
        let job_id = *state.ui.pending_move_into_new_dir.keys().next().unwrap();

        FileOperationController::handle_file_op_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            CompletePayload {
                subjects: None,
                job_id,
                op_type: crate::application::job_manager::file_op::CREATE_DIR,
                result: Ok(()),
                transfer_undo: None,
                transfer_report: None,
            },
        );

        assert!(
            !state
                .ui
                .undo
                .pending
                .values()
                .any(|ctx| matches!(ctx, JobHistoryContext::ForwardTransfer(_))),
            "生成物のパスが無いのに move が投入された"
        );
    }

    /// 移動が成立しない選択でも**フォルダーの作成は行う**（#1412）。
    ///
    /// 選択したフォルダーと同じ名前を打つと、宛先が選択項目自身になる（`IntoSelfOrChild`）。
    /// 判定は D&D と同じ `evaluate_drop` を通す。ここで作成ごと取りやめると、利用者が打った
    /// 名前を捨てることになる（部分失敗を自動で巻き戻さない既存方針）。
    #[test]
    fn a_move_that_cannot_run_still_creates_the_folder() {
        let (mut state, dialog_service, _fs) = setup_test_state();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(single_selected_lv("sub", "C:\\sub"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        // 選択中の `C:\sub` と同じ名前 → 宛先が選択項目自身になる。
        dialog_service.push_create_dir_result(Some(("sub", true)));

        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir(w)
        });

        assert!(
            state.ui.pending_move_into_new_dir.is_empty(),
            "自己を宛先にする move を控えてはいけない"
        );
        assert_eq!(
            state.ui.processing_tasks_count, 1,
            "作成そのものは投入されるべき"
        );
    }

    /// 「作成後にこのフォルダーを開く」（#1483）まわりのテスト。
    ///
    /// 進入は移動（#1412）と同じ完了通知に相乗りするので、**両方が独立して働くこと**まで
    /// ここで押さえる。
    mod entering_the_created_folder {
        use super::*;
        use crate::application::job_manager::{JobId, JobManager};
        use crate::domain::config::ConfigStore;
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use crate::tests::mocks::CapturingListNotifier;
        use std::sync::mpsc;

        /// 完了通知が運ぶ「実際に作られた場所」。**入力した名前から合成できない綴り**にして
        /// あるのが要点——`{親}/{名前}` を組み立てる実装だとここで落ちる。
        const REPORTED: &str = "C:\\actually-created";
        const TYPED_NAME: &str = "newdir";

        /// 列挙要求のパスを観測できる `JobManager` を据える。
        ///
        /// 「遷移したか」はここでしか見られない——`prepare_set_path` は現在パスを書き換えず、
        /// 列挙の完了を待って初めて確定するため、状態を覗いても遷移は現れない。
        fn attach_capturing_job_manager(state: &mut WindowState) -> mpsc::Receiver<VirtualPath> {
            let (tx, rx) = mpsc::channel();
            state.services.job_manager = Some(JobManager::new_with_ui_delegate(
                state.services.file_operation_notifier.clone(),
                Arc::new(crate::domain::job_ui::NoopJobUiDelegate),
                Arc::new(CapturingListNotifier::new(tx)),
                Arc::new(crate::application::job_manager::NoopTreeExpansionNotifier),
                Arc::new(crate::application::job_manager::NoopRoleResolvedNotifier),
                Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
                Arc::new(crate::application::job_manager::NoopPreviewReadyNotifier),
                Arc::new(crate::application::job_manager::NoopShortcutResolvedNotifier),
                Arc::new(crate::application::job_manager::NoopDuplicateNameResolvedNotifier),
                Arc::new(crate::application::job_manager::NoopFolderSizeNotifier),
                state.services.archive_password.clone(),
            ));
            rx
        }

        /// 投入された作成ジョブの `JobId`。控えの有無に依らず引けるよう履歴側から取る
        /// （進入も移動も選ばなかった対照ケースでも同じ形で書けるようにするため）。
        fn submitted_job(state: &WindowState) -> JobId {
            *state
                .ui
                .undo
                .pending
                .keys()
                .next()
                .expect("作成ジョブが投入されていない")
        }

        /// 届いた列挙要求をすべて集める。
        ///
        /// **送り手を落としてから読み切る**のが要点。`JobManager` を捨てると、走っている列挙が
        /// 終わり次第チャネルが閉じるので、「もう来ない」を固定の待ちに頼らず確定できる
        /// （#1689——秒数で切る締切は、書き手の意図と関係なく負荷試験になってしまう）。
        fn drain(state: &mut WindowState, rx: &mpsc::Receiver<VirtualPath>) -> Vec<VirtualPath> {
            state.services.job_manager = None;
            rx.iter().collect()
        }

        fn complete_create(
            state: &mut WindowState,
            job_id: JobId,
            reported: Option<&str>,
            succeeded: bool,
        ) {
            FileOperationController::handle_file_op_complete(
                state,
                HWND(std::ptr::null_mut()),
                CompletePayload {
                    subjects: None,
                    job_id,
                    op_type: crate::application::job_manager::file_op::CREATE_DIR,
                    result: if succeeded {
                        Ok(())
                    } else {
                        Err(AppError::Unknown("already exists".to_string().into()))
                    },
                    transfer_undo: reported.map(|created| {
                        crate::application::job_manager::TransferUndoInfo {
                            virtual_trash_fs: None,
                            trash_gone: Vec::new(),
                            virtual_trashed: Vec::new(),
                            links: Default::default(),
                            items: vec![(PathBuf::from("C:\\"), PathBuf::from(created))],
                            clean: true,
                            overwrote: false,
                            overwritten: Vec::new(),
                            move_source_retained: false,
                            changed_any: false,
                            deleted_paths: Vec::new(),
                            deleted_src_fs: Vec::new(),
                            acl_snapshots: Vec::new(),
                            descended_placements: std::collections::HashMap::new(),
                            descendant_items: Default::default(),
                            retained_sources: Default::default(),
                            item_src_fs: Vec::new(),
                        }
                    }),
                    transfer_report: None,
                },
            );
        }

        /// ダイアログで確定 → 作成完了、までを走らせ、投入された列挙要求のパスを集める。
        fn run_create(
            move_selection: bool,
            enter_created: bool,
            reported: Option<&str>,
            succeeded: bool,
        ) -> (WindowState, Vec<VirtualPath>) {
            let (mut state, dialog_service) = pane_with_selection_for_create_dir();
            let listings = attach_capturing_job_manager(&mut state);
            dialog_service.push_create_dir_result_entering(Some((
                TYPED_NAME,
                move_selection,
                enter_created,
            )));

            with_modal_pump(&mut state, |_, w| {
                FileOperationController::handle_create_dir(w)
            });
            let job_id = submitted_job(&state);
            complete_create(&mut state, job_id, reported, succeeded);

            let seen = drain(&mut state, &listings);
            (state, seen)
        }

        /// 作成完了は全ペインの再列挙も起こすので、**「その中に在るか」**で見る（件数では見ない）。
        fn entered(listings: &[VirtualPath]) -> bool {
            listings
                .iter()
                .any(|p| p.to_path_buf() == Path::new(REPORTED))
        }

        /// 合成した `{親}/{名前}` へ行っていないこと。
        fn used_synthesized_path(listings: &[VirtualPath]) -> bool {
            listings
                .iter()
                .any(|p| p.to_path_buf() == PathBuf::from("C:\\").join(TYPED_NAME))
        }

        /// チェックを入れて確定すると、**完了通知が運ぶ実パス**へ遷移する（#1483）。
        ///
        /// 合成した `{親}/{名前}` を使うと、ローカルでは正規化前のパス、ID ベースのクラウドでは
        /// 存在しない ID を開きにいく（`WritableFileSystem::create_dir` の規約）。ここでは FS が
        /// 入力と**違う**パスを返した体で、そちらが遷移先になることを見る。
        #[test]
        fn entering_navigates_to_the_path_the_filesystem_reported() {
            let (state, listings) = run_create(false, true, Some(REPORTED), true);
            assert!(
                entered(&listings),
                "報告された実パスへ遷移していない: {listings:?}"
            );
            assert!(
                !used_synthesized_path(&listings),
                "合成した {{親}}/{{名前}} へ遷移してはいけない"
            );
            assert!(
                state.ui.pending_enter_created_dir.is_empty(),
                "控えは結末に関わらず取り除く"
            );
        }

        /// チェックを入れなければ遷移しない（対照）。
        #[test]
        fn leaving_the_box_unchecked_stays_put() {
            let (state, listings) = run_create(false, false, Some(REPORTED), true);
            assert!(
                state.ui.pending_enter_created_dir.is_empty(),
                "チェックしていないのに控えが積まれた"
            );
            assert!(
                !entered(&listings),
                "チェックしていないのに遷移した: {listings:?}"
            );
        }

        /// 作成が失敗したら遷移しない。控えは取り除く。
        #[test]
        fn a_failed_create_does_not_enter() {
            let (state, listings) = run_create(false, true, None, false);
            assert!(state.ui.pending_enter_created_dir.is_empty());
            assert!(!entered(&listings), "作成が失敗したのに遷移した");
        }

        /// 成功したのに生成物のパスが載っていなければ遷移しない（#1412 の move と同じ判断）。
        /// 合成パスで代用すると ID ベースのクラウドで存在しない場所を開きにいく。
        #[test]
        fn a_created_dir_without_a_reported_path_does_not_enter() {
            let (_state, listings) = run_create(false, true, None, true);
            assert!(!entered(&listings));
            assert!(
                !used_synthesized_path(&listings),
                "実パスが無いときに合成パスで代用してはいけない"
            );
        }

        /// 作成を投入したあとにタブが別の場所へ移っていたら、そのペインを引きずらない（#1483）。
        ///
        /// 作成はジョブなので、クラウドでは完了までに数百 ms〜数秒かかる。その間にタブを
        /// 切り替えた利用者にとって、`K` を押した覚えのないタブが数秒後に飛ぶのは事故である。
        #[test]
        fn a_pane_that_moved_away_is_not_dragged_into_the_new_folder() {
            let (mut state, dialog_service) = pane_with_selection_for_create_dir();
            let listings = attach_capturing_job_manager(&mut state);
            dialog_service.push_create_dir_result_entering(Some((TYPED_NAME, false, true)));
            with_modal_pump(&mut state, |_, w| {
                FileOperationController::handle_create_dir(w)
            });
            let job_id = submitted_job(&state);
            assert!(
                !state.ui.pending_enter_created_dir.is_empty(),
                "控えが無ければ「動いたから行かない」の検査にならない"
            );

            // 完了が届く前に別のフォルダーへ移った。
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .navigator
                .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(
                    "C:\\elsewhere",
                )));

            complete_create(&mut state, job_id, Some(REPORTED), true);

            assert!(state.ui.pending_enter_created_dir.is_empty());
            let listings = drain(&mut state, &listings);
            assert!(
                !entered(&listings),
                "作成した場所から離れているのに引き戻された: {listings:?}"
            );
        }

        /// 移動（#1412）と進入（#1483）は独立に働き、両方選べば両方起きる。
        #[test]
        fn moving_and_entering_can_both_happen() {
            use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

            let (state, listings) = run_create(true, true, Some(REPORTED), true);

            let transfer = state
                .ui
                .undo
                .pending
                .values()
                .find_map(|ctx| match ctx {
                    JobHistoryContext::ForwardTransfer(pt) => Some(pt),
                    _ => None,
                })
                .expect("move が投入されていない");
            assert_eq!(transfer.dest_dir, PathBuf::from(REPORTED));
            assert!(entered(&listings), "移動と一緒に進入も起きるべき");
        }

        /// チェックの初期値は前回の選択から作られ、確定した値が次回のために保存される（#1483）。
        ///
        /// **両方向を回す**のが要点。片方向だけだと「初期値を設定から引かない」「常に偽/真」と
        /// 書いた実装がその向きで通ってしまう（#1364 の同型テストで実際に変異が生き残った）。
        #[test]
        fn create_dir_remembers_whether_to_enter_the_new_folder() {
            for remembered in [false, true] {
                // 前回の選択と、今回ダイアログで確定する値は必ず逆にする。
                let chosen = !remembered;

                let (mut state, dialog_service) = pane_with_selection_for_create_dir();
                let config_store = Arc::new(RecordingConfigStore::new());
                {
                    let mut config = config_store.load();
                    config.last_create_dir_enter_created = Some(remembered);
                    config_store.save(&config).unwrap();
                }
                state.services.config_repository = Some(config_store.clone());

                dialog_service.push_create_dir_result_entering(Some((TYPED_NAME, false, chosen)));
                with_modal_pump(&mut state, |_, w| {
                    FileOperationController::handle_create_dir(w)
                });

                assert_eq!(
                    dialog_service
                        .create_dir_calls
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|(_, _, enter_checked)| *enter_checked)
                        .collect::<Vec<_>>(),
                    vec![remembered],
                    "チェックの初期値は前回の選択（{remembered}）から作られるべき"
                );
                assert_eq!(
                    config_store.load().last_create_dir_enter_created(),
                    chosen,
                    "確定した選択（{chosen}）が次回のために保存されるべき"
                );
            }
        }

        /// キャンセルでは何も覚えない（#1483）。打ちかけのチェックで設定を書き換えない。
        #[test]
        fn cancelling_the_dialog_remembers_nothing() {
            let (mut state, dialog_service) = pane_with_selection_for_create_dir();
            let config_store = Arc::new(RecordingConfigStore::new());
            {
                let mut config = config_store.load();
                config.last_create_dir_enter_created = Some(true);
                config_store.save(&config).unwrap();
            }
            state.services.config_repository = Some(config_store.clone());
            dialog_service.push_create_dir_result(None);

            with_modal_pump(&mut state, |_, w| {
                FileOperationController::handle_create_dir(w)
            });

            assert!(
                config_store.load().last_create_dir_enter_created(),
                "キャンセルしたのに設定が書き換わった"
            );
            assert!(state.ui.pending_enter_created_dir.is_empty());
        }
    }

    #[test]
    fn test_handle_rename_success() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        // Set up selection (Exactly 1)
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("test.txt", "C:\\test.txt"));

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // Mock JobManager to check if request is sent
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        // Inject rename result: Some("new.txt")
        dialog_service.push_rename_result(Some("new.txt".to_string()));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_rename_path(s, w)
        });

        // Verify task started
        assert_eq!(state.ui.processing_tasks_count, 1);
        assert!(dialog_service.rename_results.lock().unwrap().is_empty());
    }

    /// ツリーのその場改名（#1050）の確定は、**ノードハンドル**からパスと現在名を解決して
    /// ダイアログ経路と同じ改名ジョブ・Undo 登録へ合流する。一覧に残っているフォーカス行
    /// （無関係なパス）に引きずられないことも併せて押さえる。
    #[test]
    fn tree_inline_rename_commit_uses_the_node_not_the_list_row() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        use crate::tests::mocks::MockTreeView;

        let (mut state, _dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        // 一覧には無関係のフォーカス行が残っている（取り違えるならこの名前が出る）。
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(single_selected_lv("list.txt", "C:\\list.txt"));

        let dir_item = |path: &str, name: &str| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(path),
                FileType::Directory,
                0,
                None,
                0,
            )
        };
        let tv = MockTreeView::new(vec![dir_item("C:\\dir", "dir")]);
        tv.expand_node(0);
        let children =
            TreeViewOperation::set_children(&tv, 0, vec![dir_item("C:\\dir\\sub", "sub")]);
        let sub = children[0];
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(0, VirtualPath::Physical(PathBuf::from("C:\\dir")));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(sub, VirtualPath::Physical(PathBuf::from("C:\\dir\\sub")));

        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        FileOperationController::commit_inline_rename_tree(
            &mut state,
            window,
            sub,
            "renamed".to_string(),
        );

        assert_eq!(state.ui.processing_tasks_count, 1);
        match state.ui.undo.pending.values().next().expect("Undo 文脈が要る") {
            JobHistoryContext::Forward(crate::presentation::windows::window_state::undo_controller::OperationRecord::Rename {
                old_path,
                old_name,
                new_path,
                new_name,
                ..
            }) => {
                assert_eq!(old_path, &PathBuf::from("C:\\dir\\sub"));
                assert_eq!(old_name, "sub", "現在名はノードの表示テキストから取る");
                assert_eq!(new_path, &PathBuf::from("C:\\dir\\renamed"));
                assert_eq!(new_name, "renamed");
            }
            _ => panic!("単一リネームの Forward 文脈が登録されるべき"),
        }
    }

    // ─── #935 一括リネーム導線 ────────────────────────────────────────────────

    /// 2 件以上を選択して名前変更（`F2` / `R` = `IDM_EDIT_RENAME`）を実行すると、単一
    /// リネームダイアログではなく一括リネームダイアログへ分岐する。
    #[test]
    fn test_rename_with_multi_selection_opens_batch_dialog() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(multi_selected_lv(&[
            ("a.txt", "C:\\a.txt"),
            ("b.txt", "C:\\b.txt"),
        ]));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // 一括ダイアログはキャンセル（None）。単一リネームの結果は積まない。
        dialog_service.push_batch_rename_result(None);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_rename_path(s, w)
        });

        // 一括ダイアログに選択 2 件がそのまま渡る。
        let items = dialog_service.batch_rename_items.lock().unwrap().clone();
        assert_eq!(
            items,
            vec![
                (PathBuf::from("C:\\a.txt"), "a.txt".to_string()),
                (PathBuf::from("C:\\b.txt"), "b.txt".to_string()),
            ]
        );
        // 単一リネームダイアログは呼ばれない（結果キューが消費されていない）。
        assert!(dialog_service.rename_results.lock().unwrap().is_empty());
        // キャンセルなのでジョブは起きない。
        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    /// 一括ダイアログで実行を選ぶとジョブが投入され、1 バッチ = 1 操作の Undo レコードが
    /// 前向き文脈として登録される。
    #[test]
    fn test_batch_rename_submits_job_and_registers_undo() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(multi_selected_lv(&[
            ("a.txt", "C:\\a.txt"),
            ("b.txt", "C:\\b.txt"),
        ]));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        dialog_service
            .push_batch_rename_result(Some(ok_plan(&[("a.txt", "x.txt"), ("b.txt", "y.txt")])));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_batch_rename(s, w)
        });

        assert_eq!(state.ui.processing_tasks_count, 1);
        // 2 件分の逆操作を持つ ForwardBatchRename 文脈が 1 件だけ pending 登録される
        // （実際に積まれるレコードは、完了時に実績と突き合わせて確定する）。
        assert_eq!(state.ui.undo.pending.len(), 1);
        let ctx = state.ui.undo.pending.values().next().unwrap();
        match ctx {
            crate::presentation::windows::window_state::undo_controller::JobHistoryContext::ForwardBatchRename(pb) => {
                assert_eq!(pb.undo.len(), 2)
            }
            _ => panic!("ForwardBatchRename 文脈が登録されるべき"),
        }
    }

    /// 一括ダイアログをキャンセルしたらジョブも Undo 記録も起きない。
    #[test]
    fn test_batch_rename_cancel_does_nothing() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(multi_selected_lv(&[("a.txt", "C:\\a.txt")]));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        dialog_service.push_batch_rename_result(None);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_batch_rename(s, w)
        });

        assert_eq!(state.ui.processing_tasks_count, 0);
        assert!(state.ui.undo.pending.is_empty());
    }

    /// 名前付きプリセット（#1452）の受け渡し。
    mod batch_rename_presets {
        use super::*;
        use crate::domain::config::{AppConfig, BatchRenamePresetConfig, ConfigStore};

        /// 保存回数を数える設定ストア。
        ///
        /// 「保存しないこと」を**中身の一致**で測ると、同じ値を書き戻す実装が素通りする
        /// （利用者が触っていないのに毎回 config を書く形になる。#1446 の 1 世代バックアップは
        /// 起動につき 1 つなので、無用な保存は原本を守る余地を削る）。数えれば区別が付く。
        struct CountingConfigStore {
            config: std::sync::Mutex<AppConfig>,
            saves: std::sync::atomic::AtomicUsize,
        }

        impl CountingConfigStore {
            fn with_presets(presets: Option<Vec<BatchRenamePresetConfig>>) -> Self {
                Self {
                    config: std::sync::Mutex::new(AppConfig {
                        batch_rename_presets: presets,
                        ..Default::default()
                    }),
                    saves: std::sync::atomic::AtomicUsize::new(0),
                }
            }
            fn saves(&self) -> usize {
                self.saves.load(std::sync::atomic::Ordering::SeqCst)
            }
        }

        impl ConfigStore for CountingConfigStore {
            fn load(&self) -> AppConfig {
                self.config.lock().unwrap().clone()
            }
            fn save(&self, config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
                self.saves.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                *self.config.lock().unwrap() = config.clone();
                Ok(())
            }
        }

        fn preset(name: &str) -> BatchRenamePresetConfig {
            BatchRenamePresetConfig {
                name: Some(name.to_string()),
                ..BatchRenamePresetConfig::default()
            }
        }

        /// 対象 1 件を選択した状態で一括リネームを開ける状態を作る。
        fn state_with_selection(
            store: Arc<CountingConfigStore>,
        ) -> (WindowState, Arc<MockDialogService>) {
            let (mut state, dialog_service, _fs) = setup_test_state();
            let pane = &mut state.ui.pane_manager.panes[0];
            pane.active_tab_mut().list_view = Some(multi_selected_lv(&[("a.txt", "C:\\a.txt")]));
            state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
            state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
                state.services.file_operation_notifier.clone(),
            ));
            state.services.config_repository = Some(store);
            (state, dialog_service)
        }

        /// 設定に入っているプリセットがダイアログへ渡る。
        #[test]
        fn saved_presets_reach_the_dialog() {
            let store = Arc::new(CountingConfigStore::with_presets(Some(vec![
                preset("連番"),
                preset("空白を詰める"),
            ])));
            let (mut state, dialog_service) = state_with_selection(store.clone());
            dialog_service.push_batch_rename_result(None);

            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_batch_rename(s, w)
            });

            let names: Vec<String> = dialog_service
                .batch_rename_presets_in
                .lock()
                .unwrap()
                .iter()
                .filter_map(|p| p.name.clone())
                .collect();
            assert_eq!(names, vec!["連番", "空白を詰める"]);
        }

        /// **リネームをキャンセルしてもプリセットは保存される。**
        ///
        /// 保存してからリネーム自体はやめるのは普通の流れで、そこで登録が消えては保存した
        /// 意味が無い。`plan` を見てから書き戻す実装だとここが落ちる。
        #[test]
        fn presets_are_saved_even_when_the_rename_is_cancelled() {
            let store = Arc::new(CountingConfigStore::with_presets(None));
            let (mut state, dialog_service) = state_with_selection(store.clone());
            dialog_service.push_batch_rename_result(None); // ＝キャンセル
            dialog_service.set_batch_rename_presets_out(vec![preset("新しい登録")]);

            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_batch_rename(s, w)
            });

            let saved = store
                .load()
                .batch_rename_presets
                .expect("プリセットが保存されていない");
            assert_eq!(saved.len(), 1);
            assert_eq!(saved[0].name.as_deref(), Some("新しい登録"));
            // リネーム自体はキャンセルなので、ジョブも Undo も起きない。
            assert_eq!(state.ui.processing_tasks_count, 0);
            assert!(state.ui.undo.pending.is_empty());
        }

        /// 利用者がプリセットを触らなかったら設定に**一度も**触らない。
        #[test]
        fn untouched_presets_do_not_write_the_config() {
            let store = Arc::new(CountingConfigStore::with_presets(Some(vec![preset("元")])));
            let (mut state, dialog_service) = state_with_selection(store.clone());
            dialog_service.push_batch_rename_result(None);
            // `set_batch_rename_presets_out` を呼ばない＝ダイアログは触っていないと答える。

            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_batch_rename(s, w)
            });

            assert_eq!(store.saves(), 0, "触っていないのに設定を保存した");
            let kept = store.load().batch_rename_presets.expect("消えている");
            assert_eq!(kept[0].name.as_deref(), Some("元"));
        }
    }

    /// 親ディレクトリ（`..`）は一括リネームの対象にしない（レビュー指摘の blocking）。
    ///
    /// `..` の `FileItem` は path が親ディレクトリ自身なので、対象に混ざると親フォルダーを
    /// 改名できてしまう。チェックでは選べないが、チェック 0 件時のフォーカス行フォールバック
    /// で `get_selected_items` が返し得るため、入口で落とす必要がある。
    #[test]
    fn test_batch_rename_excludes_parent_dir_entry() {
        use crate::application::item_model::FileItemModel;
        use crate::presentation::components::specs::ListViewOperation;

        let (mut state, dialog_service, _fs) = setup_test_state();

        // `..`（path = 親ディレクトリ）だけにフォーカスがあり、チェックは 0 件。
        let items = vec![crate::domain::file_system::FileItem::new(
            "..".to_string(),
            PathBuf::from("C:\\parent"),
            crate::domain::file_system::FileType::ParentDir,
            0,
            None,
            0,
        )];
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        mock_lv.set_model(Box::new(FileItemModel::new(items)));
        // フォーカス行のみ（チェックは 0 件）。`get_focused_item_index` はこの値を返す。
        mock_lv.selected_index.lock().unwrap().replace(0);
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(mock_lv);
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_batch_rename(s, w)
        });

        // `..` は除外されて対象が空になるため、ダイアログもジョブも起きない。
        assert!(
            dialog_service.batch_rename_items.lock().unwrap().is_empty(),
            "`..` だけの選択で一括リネームダイアログを開いてはならない"
        );
        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    /// 選択が無ければダイアログ自体を開かない。
    #[test]
    fn test_batch_rename_without_selection_does_not_open_dialog() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_batch_rename(s, w)
        });

        assert!(dialog_service.batch_rename_items.lock().unwrap().is_empty());
        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    #[test]
    fn test_handle_transfer_same_path_early_exit() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        // Set up 2 panes with same path
        let pane2 = crate::presentation::components::pane::Pane::new(
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            state.services.file_system.clone(),
            state.services.file_system.clone(),
            state.services.cloud_fs.clone(),
            state.services.auth_services.clone(),
            state.services.sftp_connections.clone(),
            state.services.ftp_connections.clone(),
            state.services.webdav_connections.clone(),
            state.services.s3_connections.clone(),
            state.services.seafile_connections.clone(),
            state.services.mega_connections.clone(),
            Box::new(
                crate::infrastructure::archive_filesystem::ArchiveFileSystemFactoryImpl::for_tests(
                ),
            ),
            vec![],
            state.services.tab_decoration_manager.clone(),
        );
        state.ui.pane_manager.panes.push(pane2);

        // Set up selection in active pane (0)
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("test.txt", "C:\\test.txt"));

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.ui.pane_manager.set_active_pane_index(0);

        // Mock JobManager
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        // Attempt Move (transfer) to pane 1 (which also has "C:\")
        FileOperationController::handle_transfer_paths(
            &mut state,
            window,
            true,
            crate::domain::file_system::TransferPlacement::Flat,
        );

        // Verify NO tasks started (early exit)
        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    #[test]
    fn test_transfer_to_registered_folder_no_selection() {
        let (mut state, _dialog_service, _fs) = setup_test_state();

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_to_registered_folder(s, w, false)
        });

        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    #[test]
    fn test_transfer_to_registered_folder_no_folders() {
        let (mut state, _dialog_service, _fs) = setup_test_state();

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("file.txt", "C:\\src\\file.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // 登録フォルダーが空のまま呼び出す
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_to_registered_folder(s, w, false)
        });

        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    #[test]
    fn test_transfer_to_registered_folder_cancel() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        state
            .services
            .registered_folder_manager
            .add("D:\\dest".to_string());

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("file.txt", "C:\\src\\file.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // ダイアログでキャンセル（None を返す）
        dialog_service.push_registered_folder_result((None, false));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_to_registered_folder(s, w, false)
        });

        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    #[test]
    fn test_transfer_to_registered_folder_copy_success() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        state
            .services
            .registered_folder_manager
            .add("D:\\dest".to_string());

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("file.txt", "C:\\src\\file.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        dialog_service.push_registered_folder_result((
            Some(
                crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick::Path(
                    "D:\\dest".to_string(),
                ),
            ),
            false,
        ));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_to_registered_folder(s, w, false)
        });

        assert_eq!(state.ui.processing_tasks_count, 1);
    }

    #[test]
    fn test_transfer_to_registered_folder_move_success() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        state
            .services
            .registered_folder_manager
            .add("D:\\dest".to_string());

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("file.txt", "C:\\src\\file.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        dialog_service.push_registered_folder_result((
            Some(
                crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick::Path(
                    "D:\\dest".to_string(),
                ),
            ),
            false,
        ));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_to_registered_folder(s, w, true)
        });

        assert_eq!(state.ui.processing_tasks_count, 1);
    }

    #[test]
    fn test_handle_toggle_registered_folder_add() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        // 初期状態: 登録なし
        assert!(state.services.registered_folder_manager.get().is_empty());

        // Q キーでカレントフォルダー（C:\）を登録
        FileOperationController::handle_toggle_registered_folder(&mut state, window);

        let folders = state.services.registered_folder_manager.get();
        assert_eq!(folders.len(), 1);
        // 登録フォルダーは canonical URL 形式で保存される
        assert_eq!(folders[0].path, "file:///C:/");
    }

    // ─── 複製（#1087）───────────────────────────────────────────────────
    // 一意名の解決は UI スレッドで行わず、Concurrent レーンの `DuplicateNameResolveJob` へ
    // 出して完了通知でダイアログを開く。ここでは「投入側が FS を触らないこと」と「受信側の
    // 陳腐化判定・パス組み立て」を見る。

    /// SharePoint 相当の FS 境界パス（URL）。`join_child` の検証に使う。
    const CLOUD_DIR: &str = "https://example.sharepoint.com/Shared%20Documents/Folder1";

    fn duplicate_payload(
        state: &WindowState,
        job_id: crate::application::job_manager::JobId,
        fs: Arc<dyn crate::domain::FileSystem>,
    ) -> crate::application::job_manager::DuplicateNameResolvedPayload {
        duplicate_payload_for(state, job_id, fs, &["foo.txt"])
    }

    /// 解決済みの名前を持つペイロードを組む。`names` の各要素 `foo.txt` に対し、複製元を
    /// `{CLOUD_DIR}/foo.txt`、解決名を `foo~1.txt` とする（#1427）。
    fn duplicate_payload_for(
        state: &WindowState,
        job_id: crate::application::job_manager::JobId,
        fs: Arc<dyn crate::domain::FileSystem>,
        names: &[&str],
    ) -> crate::application::job_manager::DuplicateNameResolvedPayload {
        crate::application::job_manager::DuplicateNameResolvedPayload {
            job_id,
            pane_index: 0,
            view_id: state.ui.pane_manager.panes[0].active_tab().view_id,
            items: names
                .iter()
                .map(|name| crate::application::job_manager::DuplicateItem {
                    source: PathBuf::from(format!("{CLOUD_DIR}/{name}")),
                    display_name: name.to_string(),
                    new_name: format!(
                        "{}~1.{}",
                        name.rsplit_once('.').unwrap().0,
                        name.rsplit_once('.').unwrap().1
                    ),
                    dest_dir: crate::domain::virtual_path::VirtualPath::from_physical(
                        PathBuf::from(CLOUD_DIR),
                    ),
                })
                .collect(),
            fs,
            approved_listing: None,
        }
    }

    /// 投入された複製（`ForwardDuplicate`）の項目を取り出す。
    fn pending_duplicate_items(
        state: &WindowState,
    ) -> Vec<crate::application::job_manager::DuplicateItem> {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        state
            .ui
            .undo
            .pending
            .values()
            .find_map(|ctx| match ctx {
                JobHistoryContext::ForwardDuplicate(pd) => Some(pd.items.clone()),
                _ => None,
            })
            .expect("複製の pending（ForwardDuplicate）があるべき")
    }

    /// #1087: 複製の投入側は一意名を解決しない（＝UI スレッドで FS を触らない）。
    ///
    /// 解決は `exists` / `resolve_existing` の呼び出しで、クラウド FS では同期 HTTP になる。
    /// ここが FS を叩いていたら、入力ダイアログが出るまでウィンドウが固まる。
    #[test]
    fn duplicate_submits_resolution_without_touching_fs() {
        let (mut state, dialog_service, fs) = setup_test_state();
        let pane = &mut state.ui.pane_manager.panes[0];
        let lv = single_selected_lv("foo.txt", "C:\\foo.txt");
        lv.selected_index.lock().unwrap().replace(0);
        pane.active_tab_mut().list_view = Some(lv);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let calls_before = fs.get_calls().len();

        FileOperationController::handle_duplicate_file(&mut state, 0);

        assert!(
            state.ui.in_flight_duplicate_name.is_some(),
            "解決ジョブを投入して待ちに入るべき"
        );
        assert_eq!(
            fs.get_calls().len(),
            calls_before,
            "投入側で存在判定を行ってはいけない（UI スレッドの同期 HTTP になる）: {:?}",
            fs.get_calls()
        );
        assert!(
            dialog_service.input_calls.lock().unwrap().is_empty(),
            "名前が決まる前に入力ダイアログを開いてはいけない"
        );
    }

    /// 解決ジョブが UI へ返すペイロードを溜める通知先（#1427）。
    #[derive(Default)]
    struct CapturingDuplicateNameNotifier(
        std::sync::Mutex<Vec<crate::application::job_manager::DuplicateNameResolvedPayload>>,
    );

    impl crate::application::job_manager::DuplicateNameResolvedNotifier
        for CapturingDuplicateNameNotifier
    {
        fn notify_duplicate_name_resolved(
            &self,
            payload: crate::application::job_manager::DuplicateNameResolvedPayload,
        ) {
            self.0.lock().unwrap().push(payload);
        }
    }

    /// 解決ジョブの結果を捕まえられる `JobManager` を state へ据える。
    fn install_duplicate_name_capture(
        state: &mut WindowState,
    ) -> Arc<CapturingDuplicateNameNotifier> {
        use crate::application::job_manager::*;
        let notifier = Arc::new(CapturingDuplicateNameNotifier::default());
        state.services.job_manager = Some(JobManager::new_with_ui_delegate(
            state.services.file_operation_notifier.clone(),
            Arc::new(crate::domain::job_ui::NoopJobUiDelegate),
            Arc::new(NoopListDirectoryNotifier),
            Arc::new(NoopTreeExpansionNotifier),
            Arc::new(NoopRoleResolvedNotifier),
            Arc::new(NoopSortDoneNotifier),
            Arc::new(NoopPreviewReadyNotifier),
            Arc::new(NoopShortcutResolvedNotifier),
            notifier.clone(),
            Arc::new(NoopFolderSizeNotifier),
            state.services.archive_password.clone(),
        ));
        notifier
    }

    /// 解決ジョブが 1 件通知するまで待ち、その項目の `(表示名, 解決名)` を返す。
    fn wait_for_resolved_items(notifier: &CapturingDuplicateNameNotifier) -> Vec<(String, String)> {
        crate::tests::wait::until(
            || !notifier.0.lock().unwrap().is_empty(),
            "複製の一意名解決の完了通知",
        );
        notifier.0.lock().unwrap()[0]
            .items
            .iter()
            .map(|i| (i.display_name.clone(), i.new_name.clone()))
            .collect()
    }

    /// #1427: 複製の対象は**チェックした項目すべて**。
    ///
    /// 以前はチェックを見ず常にカーソル行 1 件だったため、複数チェックしていても 1 件しか
    /// 複製されなかった（本 Issue）。対象の採り方をカーソル固定へ戻すと、解決ジョブへ届く
    /// 項目が 1 件になってここが赤になる。
    #[test]
    fn duplicate_targets_every_checked_item() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        let pane = &mut state.ui.pane_manager.panes[0];
        let lv = multi_selected_lv(&[("a.txt", "C:\\a.txt"), ("b.txt", "C:\\b.txt")]);
        // カーソルは 1 件目。チェックは 2 件とも入っている。
        lv.selected_index.lock().unwrap().replace(0);
        pane.active_tab_mut().list_view = Some(lv);
        let notifier = install_duplicate_name_capture(&mut state);

        FileOperationController::handle_duplicate_file(&mut state, 0);

        assert_eq!(
            wait_for_resolved_items(&notifier),
            vec![
                ("a.txt".to_string(), "a~1.txt".to_string()),
                ("b.txt".to_string(), "b~1.txt".to_string()),
            ],
            "チェックした全項目を対象にすべき"
        );
    }

    /// #1427: チェックが無いときは従来どおりカーソル行 1 件（挙動変更なし）。
    #[test]
    fn duplicate_falls_back_to_the_cursor_row_when_nothing_is_checked() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        let pane = &mut state.ui.pane_manager.panes[0];
        let lv = multi_selected_lv(&[("a.txt", "C:\\a.txt"), ("b.txt", "C:\\b.txt")]);
        lv.checked_indices.lock().unwrap().clear();
        lv.selected_index.lock().unwrap().replace(1);
        pane.active_tab_mut().list_view = Some(lv);
        let notifier = install_duplicate_name_capture(&mut state);

        FileOperationController::handle_duplicate_file(&mut state, 0);

        assert_eq!(
            wait_for_resolved_items(&notifier),
            vec![("b.txt".to_string(), "b~1.txt".to_string())],
            "チェックが無ければカーソル行 1 件"
        );
    }

    /// #1103: 親ディレクトリ（`..`）は複製の対象にしない。
    ///
    /// `..` の `FileItem` は path が親フォルダー自身なので、通すと親フォルダーを複製する操作に
    /// なる。しかもローカル FS の `duplicate_item` は `dest_dir` ではなく `src.parent()` から
    /// 複製先を導出するため、複製物はカレントではなく**祖父フォルダー**に落ちる（実機で確認:
    /// 自己包含にならないためエラーも出ず完走し、カレントの一覧にも現れない）。解決ジョブを
    /// 投入する前＝ダイアログが開く前に落ちること。
    #[test]
    fn duplicate_ignores_parent_dir_entry() {
        use crate::application::item_model::FileItemModel;
        use crate::presentation::components::specs::ListViewOperation;

        let (mut state, dialog_service, fs) = setup_test_state();

        // `..`（path = 親ディレクトリ）にフォーカスがある状態。チェックは 0 件。
        let items = vec![crate::domain::file_system::FileItem::new(
            "..".to_string(),
            PathBuf::from("C:\\parent"),
            crate::domain::file_system::FileType::ParentDir,
            0,
            None,
            0,
        )];
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        mock_lv.set_model(Box::new(FileItemModel::new(items)));
        mock_lv.selected_index.lock().unwrap().replace(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(mock_lv);
        // JobManager は用意しておく（投入できない状況ではなく、ガードで落ちることを見る）。
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let calls_before = fs.get_calls().len();

        FileOperationController::handle_duplicate_file(&mut state, 0);

        assert!(
            state.ui.in_flight_duplicate_name.is_none(),
            "`..` に対して一意名の解決ジョブを投入してはならない"
        );
        assert_eq!(
            fs.get_calls().len(),
            calls_before,
            "`..` の複製で FS を触ってはならない: {:?}",
            fs.get_calls()
        );
        assert!(
            dialog_service.input_calls.lock().unwrap().is_empty(),
            "`..` に対して複製の入力ダイアログを開いてはならない"
        );
    }

    /// #1103（レビュー指摘）: `..` で空振りするときも、直前の名前解決の待ちを破棄する。
    ///
    /// 残すと `handle_duplicate_name_resolved` の陳腐化判定 2 段（`JobId` 一致・`view_id` 一致）
    /// を古い結果が素通りする。遅いクラウド FS で通常項目の解決中にカーソルを `..` へ移して複製を
    /// 押すと、「`..` ではダイアログも開かない」契約を破って**前の項目の**複製ダイアログが後から
    /// 開いてしまう。待ちを外しておけば判定 1 が `None != Some(job_id)` で捨てる。
    #[test]
    fn duplicate_on_parent_dir_drops_pending_resolution() {
        use crate::application::item_model::FileItemModel;
        use crate::presentation::components::specs::ListViewOperation;

        let (mut state, _dialog_service, _fs) = setup_test_state();

        let items = vec![crate::domain::file_system::FileItem::new(
            "..".to_string(),
            PathBuf::from("C:\\parent"),
            crate::domain::file_system::FileType::ParentDir,
            0,
            None,
            0,
        )];
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        mock_lv.set_model(Box::new(FileItemModel::new(items)));
        mock_lv.selected_index.lock().unwrap().replace(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(mock_lv);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        // 直前の通常項目の解決がまだ走っている状態。
        let pending = crate::application::job_manager::JobId::from_raw(42);
        state.ui.in_flight_duplicate_name = Some((0, pending));

        FileOperationController::handle_duplicate_file(&mut state, 0);

        assert!(
            state.ui.in_flight_duplicate_name.is_none(),
            "`..` で空振りするときも直前の解決の待ちを外すべき（古い結果でダイアログが開く）"
        );
    }

    /// #1087: 解決結果を受け取ってからダイアログを開き、初期値に一意名を入れる。
    /// 確定した名前がそのまま投入されること（生成物のパス組み立て `join_child` はジョブ側の
    /// 責務なので `job_manager_test::basic_ops_tests` が見る）。
    #[test]
    fn duplicate_opens_dialog_with_resolved_name_and_submits_confirmed_name() {
        let (mut state, dialog_service, fs) = setup_test_state();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        dialog_service.push_input_result(Some("renamed.txt".to_string()));
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.in_flight_duplicate_name = Some((0, job_id));
        let payload = duplicate_payload(&state, job_id, fs.clone());

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        let calls = dialog_service.input_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "解決結果を受けてダイアログを開くべき");
        assert_eq!(calls[0].1, "foo~1.txt", "初期値は解決した一意名であるべき");
        assert!(
            state.ui.in_flight_duplicate_name.is_none(),
            "受理した解決は待ちから外すべき"
        );

        let items = pending_duplicate_items(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].new_name, "renamed.txt",
            "ダイアログで確定した名前で投入すべき"
        );
        assert_eq!(
            items[0].source,
            PathBuf::from(format!("{CLOUD_DIR}/foo.txt"))
        );
    }

    /// #1427: 対象が複数のときは名前を訊かず、解決した一意名でそのまま全件投入する。
    ///
    /// 件数ぶん問いを重ねるのは操作として成り立たず、1 つの名前を訊いても複数の生成物には
    /// 配れない（リネームが複数選択で一括リネームへ切り替わるのと同じ形）。
    #[test]
    fn duplicate_of_multiple_items_skips_the_dialog_and_submits_all() {
        let (mut state, dialog_service, fs) = setup_test_state();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.in_flight_duplicate_name = Some((0, job_id));
        let payload = duplicate_payload_for(&state, job_id, fs.clone(), &["foo.txt", "bar.txt"]);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        assert!(
            dialog_service.input_calls.lock().unwrap().is_empty(),
            "複数選択では名前を訊かない"
        );
        // #1924: **既定（`before_copy` 未設定）では確認も出さない**。ここを固定しないと、
        // 新しい門番が「設定を触っていない利用者の複製も止める」側へ倒れても緑のままになる。
        assert!(
            dialog_service.confirm_calls.lock().unwrap().is_empty(),
            "既定では複製の確認も出さない（現行挙動）"
        );
        let items = pending_duplicate_items(&state);
        let names: Vec<&str> = items.iter().map(|i| i.new_name.as_str()).collect();
        assert_eq!(names, vec!["foo~1.txt", "bar~1.txt"], "全件を投入すべき");
    }

    /// `before_copy = true` を設定した状態を組む（#1924）。
    fn enable_before_copy(state: &mut WindowState) {
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;

        let config_store = Arc::new(RecordingConfigStore::new());
        {
            let mut config = config_store.0.lock().unwrap();
            config.confirmations = Some(crate::domain::config::ConfirmationsConfig {
                before_copy: Some(true),
                ..Default::default()
            });
        }
        state.services.config_repository = Some(config_store);
    }

    /// #1924: `before_copy = true` なら、**複数件の複製でも**始める前に訊く。
    ///
    /// 複製は転送の合流点を通らないので、#1484 の門番はここまで届いていなかった。しかも
    /// 訊かないのは**件数の多い側**——1 件のときは名前入力ダイアログが承認を兼ねるので、
    /// `before_copy = true` を明示した利用者が複数選択のときだけ無確認で始めていた。
    ///
    /// 判定は「ダイアログが `false` を返した」ではなく**呼ばれた記録**で見る。モックの既定の
    /// 戻り値は `false` なので、投入されなかったことだけでは「出して断られた」と「そもそも
    /// 投入しなかった」を区別できない（`a_retry_from_the_report_still_asks_for_confirmation`
    /// と同じ作法）。
    #[test]
    fn duplicate_of_multiple_items_asks_before_copy_when_enabled() {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

        let (mut state, dialog_service, fs) = setup_test_state();
        enable_before_copy(&mut state);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.in_flight_duplicate_name = Some((0, job_id));
        let payload = duplicate_payload_for(&state, job_id, fs.clone(), &["foo.txt", "bar.txt"]);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        assert_eq!(
            dialog_service.confirm_calls.lock().unwrap().len(),
            1,
            "複数件の複製でも `before_copy` の確認を出すべき"
        );
        assert!(
            !state
                .ui
                .undo
                .pending
                .values()
                .any(|ctx| matches!(ctx, JobHistoryContext::ForwardDuplicate(_))),
            "断られたら投入しない"
        );
    }

    /// #1924: 確認を承諾したら、解決済みの名前で**全件**投入する（訊くだけで止まらない）。
    #[test]
    fn duplicate_of_multiple_items_submits_all_after_the_confirmation() {
        let (mut state, dialog_service, fs) = setup_test_state();
        enable_before_copy(&mut state);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        dialog_service.push_confirm_result(true);
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.in_flight_duplicate_name = Some((0, job_id));
        let payload = duplicate_payload_for(&state, job_id, fs.clone(), &["foo.txt", "bar.txt"]);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        let items = pending_duplicate_items(&state);
        let names: Vec<&str> = items.iter().map(|i| i.new_name.as_str()).collect();
        assert_eq!(names, vec!["foo~1.txt", "bar~1.txt"], "承諾したら全件投入");
    }

    /// #1924: **1 件のときは確認を重ねない**。名前入力ダイアログが承認を兼ねるので、
    /// 展開 / 圧縮に専用トグルを置かないのと同じ理由で同じ問いが 2 回になる。
    ///
    /// 決めているのは件数ではなく「承認を兼ねるダイアログが出るか」なので、ここが崩れると
    /// 規則の言い分（`confirm_duplicate` の doc）と実装がずれる。
    #[test]
    fn duplicate_of_a_single_item_does_not_stack_the_confirmation() {
        let (mut state, dialog_service, fs) = setup_test_state();
        enable_before_copy(&mut state);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        dialog_service.push_input_result(Some("renamed.txt".to_string()));
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.in_flight_duplicate_name = Some((0, job_id));
        let payload = duplicate_payload(&state, job_id, fs.clone());

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        assert_eq!(
            dialog_service.input_calls.lock().unwrap().len(),
            1,
            "1 件では名前入力ダイアログが出る"
        );
        assert!(
            dialog_service.confirm_calls.lock().unwrap().is_empty(),
            "名前入力が承認を兼ねるので確認を重ねない"
        );
        let items = pending_duplicate_items(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].new_name, "renamed.txt");
    }

    /// #1427: ダイアログで元の名前のまま確定した／空にした／閉じた場合は何も投入しない
    /// （「複製先のファイル名が複製元と同じ場合、何もしない」という既存の契約）。
    #[test]
    fn duplicate_submits_nothing_when_the_name_is_unchanged() {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        let (mut state, dialog_service, fs) = setup_test_state();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        dialog_service.push_input_result(Some("foo.txt".to_string()));
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.in_flight_duplicate_name = Some((0, job_id));
        let payload = duplicate_payload(&state, job_id, fs.clone());

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        assert!(
            !state
                .ui
                .undo
                .pending
                .values()
                .any(|ctx| matches!(ctx, JobHistoryContext::ForwardDuplicate(_))),
            "複製元と同じ名前では投入しない"
        );
    }

    /// #2677: 複製数が 2 以上なら、その場で投入せず 2 個目以降の名前を解決するジョブを
    /// **連番モード**で出す（空きの判定はクラウドで同期 HTTP なので UI スレッドで決めない）。
    /// 結果は 1 個目がダイアログで確定した名前のまま、`~N` で続き、承認済みの印が付く。
    #[test]
    fn duplicate_with_a_count_requests_a_series_resolution() {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        let (mut state, dialog_service, fs) = setup_test_state();
        let notifier = install_duplicate_name_capture(&mut state);
        dialog_service.push_input_result(Some("foo~1.txt".to_string()));
        dialog_service
            .duplicate_count_results
            .lock()
            .unwrap()
            .push_back("3".to_string());
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.in_flight_duplicate_name = Some((0, job_id));
        let payload = duplicate_payload(&state, job_id, fs.clone());

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        assert!(
            !state
                .ui
                .undo
                .pending
                .values()
                .any(|ctx| matches!(ctx, JobHistoryContext::ForwardDuplicate(_))),
            "名前が揃う前に複製を投入してはいけない"
        );
        assert!(
            state.ui.in_flight_duplicate_name.is_none(),
            "連番の解決は「ダイアログを開く前の待ち」に載せない（後の操作で捨てられないように）"
        );
        let resolved = wait_for_resolved_items(&notifier);
        let names: Vec<&str> = resolved.iter().map(|(_, n)| n.as_str()).collect();
        assert_eq!(names, vec!["foo~1.txt", "foo~2.txt", "foo~3.txt"]);
        assert_eq!(
            notifier.0.lock().unwrap()[0].approved_listing.as_ref(),
            Some(state.ui.pane_manager.panes[0].get_current_path()),
            "連番の結果は承認済みで、承認時点の一覧を運ぶ"
        );
    }

    /// #2677: 連番の解決結果（承認済み）は確認を通さず全件投入する。`before_copy = true` でも
    /// 訊かない——1 件の複製は名前と複製数を訊いたダイアログが承認を兼ねる（#1924 の規約）。
    /// 承認済みの印を見ずに `confirm_duplicate` へ通すと、件数が複数なので確認が重なる。
    #[test]
    fn a_pre_approved_series_is_submitted_without_the_confirmation() {
        let (mut state, dialog_service, fs) = setup_test_state();
        enable_before_copy(&mut state);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.in_flight_duplicate_name = Some((0, job_id));
        let mut payload = duplicate_payload(&state, job_id, fs.clone());
        let first = payload.items[0].clone();
        payload.items = ["foo~1.txt", "foo~2.txt", "foo~3.txt"]
            .iter()
            .map(|name| crate::application::job_manager::DuplicateItem {
                new_name: name.to_string(),
                ..first.clone()
            })
            .collect();
        payload.approved_listing = Some(state.ui.pane_manager.panes[0].get_current_path().clone());

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        assert!(
            dialog_service.confirm_calls.lock().unwrap().is_empty(),
            "承認済みの連番に確認を重ねない"
        );
        assert!(
            dialog_service.input_calls.lock().unwrap().is_empty(),
            "名前も訊き直さない"
        );
        let items = pending_duplicate_items(&state);
        let names: Vec<&str> = items.iter().map(|i| i.new_name.as_str()).collect();
        assert_eq!(names, vec!["foo~1.txt", "foo~2.txt", "foo~3.txt"]);
    }

    /// #2677: 承認済みの連番は、解決を待つ間にタブを切り替えた・別の複製を始めた後でも投入する。
    /// ダイアログを開く前の解決と同じ陳腐化判定（`job_id` / `view_id`）にかけると、承認した
    /// 複製が何の知らせも無く消える（解決ジョブは進捗に出ない）。別の複製の待ちも壊さない。
    #[test]
    fn an_approved_series_is_submitted_after_a_tab_switch_and_a_new_request() {
        let (mut state, _dialog_service, fs) = setup_test_state();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let series_job = crate::application::job_manager::JobId::from_raw(1);
        let newer = crate::application::job_manager::JobId::from_raw(2);
        let mut payload = duplicate_payload(&state, series_job, fs.clone());
        let first = payload.items[0].clone();
        payload.items = ["foo~1.txt", "foo~2.txt"]
            .iter()
            .map(|name| crate::application::job_manager::DuplicateItem {
                new_name: name.to_string(),
                ..first.clone()
            })
            .collect();
        payload.approved_listing = Some(state.ui.pane_manager.panes[0].get_current_path().clone());
        // 別のタブへ移り、別の項目の複製を始めた（その解決を待っている）状態。
        payload.view_id = crate::application::roles_updater::ViewId(9999);
        state.ui.in_flight_duplicate_name = Some((0, newer));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        let items = pending_duplicate_items(&state);
        assert_eq!(items.len(), 2, "承認済みの連番は投入する");
        assert_eq!(
            state.ui.in_flight_duplicate_name,
            Some((0, newer)),
            "別の複製の待ちを壊さない"
        );
    }

    /// #2677: 読めない複製数（0・上限超え）ではジョブを起こさない（分割サイズと同じ扱い）。
    #[test]
    fn duplicate_with_an_invalid_count_submits_nothing() {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        for bad in ["0", "1000"] {
            let (mut state, dialog_service, fs) = setup_test_state();
            let notifier = install_duplicate_name_capture(&mut state);
            dialog_service.push_input_result(Some("foo~1.txt".to_string()));
            dialog_service
                .duplicate_count_results
                .lock()
                .unwrap()
                .push_back(bad.to_string());
            let job_id = crate::application::job_manager::JobId::from_raw(1);
            state.ui.in_flight_duplicate_name = Some((0, job_id));
            let payload = duplicate_payload(&state, job_id, fs.clone());

            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_duplicate_name_resolved(s, w, payload)
            });

            assert!(
                state.ui.in_flight_duplicate_name.is_none(),
                "{bad}: 連番の解決を出してはいけない"
            );
            assert!(
                !state
                    .ui
                    .undo
                    .pending
                    .values()
                    .any(|ctx| matches!(ctx, JobHistoryContext::ForwardDuplicate(_))),
                "{bad}: 複製を投入してはいけない"
            );
            assert!(notifier.0.lock().unwrap().is_empty());
        }
    }

    /// #1087: 古い解決結果（より新しい要求が走っている）は捨てる。ダイアログを開くと、待って
    /// いる新しい解決の結果と二重にダイアログが出る。
    #[test]
    fn stale_duplicate_resolution_is_ignored() {
        let (mut state, dialog_service, fs) = setup_test_state();
        let newer = crate::application::job_manager::JobId::from_raw(2);
        state.ui.in_flight_duplicate_name = Some((0, newer));
        let payload = duplicate_payload(
            &state,
            crate::application::job_manager::JobId::from_raw(1),
            fs,
        );

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        assert!(
            dialog_service.input_calls.lock().unwrap().is_empty(),
            "古い解決でダイアログを開いてはいけない"
        );
        assert_eq!(
            state.ui.in_flight_duplicate_name,
            Some((0, newer)),
            "新しい要求の待ちを壊してはいけない"
        );
    }

    /// #1087: 待ちを捨てるのは**投入元ペインの移動だけ**。待ちは UI 全体で 1 個なので、ペインを
    /// 見ずに捨てると、ペイン 0 で複製の解決を待っている間にペイン 1 を移動しただけで、ペイン 0 の
    /// 入力ダイアログが無言で開かなくなる（解決中も UI が応答するようになった #1087 以降、その
    /// 操作は現実に可能）。
    #[test]
    fn other_panes_navigation_keeps_pending_duplicate_resolution() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        crate::presentation::windows::window_state::pane_test_support::push_second_pane(&mut state);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.in_flight_duplicate_name = Some((0, job_id));

        // ペイン 1 が別フォルダーへ移動する（ペイン 0 のタブは動いていない）。
        NavigationController::navigate_to_path(
            &mut state,
            HWND(std::ptr::null_mut()),
            1,
            VirtualPath::from_physical(PathBuf::from("C:\\elsewhere")),
            None,
        );
        assert_eq!(
            state.ui.in_flight_duplicate_name,
            Some((0, job_id)),
            "別ペインの移動で投入元ペインの解決待ちを捨ててはいけない"
        );

        // 投入元ペインが動いたときは捨てる。
        NavigationController::navigate_to_path(
            &mut state,
            HWND(std::ptr::null_mut()),
            0,
            VirtualPath::from_physical(PathBuf::from("C:\\elsewhere")),
            None,
        );
        assert!(
            state.ui.in_flight_duplicate_name.is_none(),
            "投入元ペインが移動したら解決待ちは捨てるべき"
        );
    }

    /// #1087: 解決の完了前にタブを切り替えたら結果を適用しない。タブ切替は `refresh_pane()`
    /// ＝`NavKind::Replace` なのでナビゲーション側のキャンセル対象外で、`JobId` だけで照合すると
    /// 別のタブを見ているユーザーの前にダイアログが開く。
    #[test]
    fn duplicate_resolution_from_another_tab_is_ignored() {
        let (mut state, dialog_service, fs) = setup_test_state();
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.in_flight_duplicate_name = Some((0, job_id));
        let mut payload = duplicate_payload(&state, job_id, fs);
        payload.view_id = crate::application::roles_updater::ViewId(u64::MAX);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        assert!(
            dialog_service.input_calls.lock().unwrap().is_empty(),
            "投入元と別のタブでダイアログを開いてはいけない"
        );
        assert!(
            state.ui.in_flight_duplicate_name.is_none(),
            "自分の解決は完了したので待ちからは外すべき"
        );
    }

    // ─── 圧縮形式の選択（#866）─────────────────────────────────────────────

    /// 圧縮ダイアログを開いてから FS へ届くまでの、形式の往復を 1 本で見る。
    ///
    /// - 初期選択と既定名は **config の前回値**から作られる
    /// - 手入力の拡張子は**コンボの選択より優先**される（`resolve_for_name`）
    /// - 実際に使われた形式が config へ保存され、FS まで届く
    ///
    /// 手入力（`.tar.gz`）とコンボ（前回値の 7z）を**わざとずらす**。揃えてしまうと、
    /// どちらを採用していても緑になり調停の実装を検証できない。
    #[test]
    fn compress_resolves_the_format_and_remembers_it() {
        use crate::application::job_manager::file_op;
        use crate::domain::archive_format::{ArchiveFormat, CompressionLevel};
        use crate::domain::config::ConfigStore;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, fs) = setup_test_state();

        // 前回は 7z を選んだ、という状態から始める。
        let config_store = Arc::new(RecordingConfigStore::new());
        {
            let mut config = config_store.load();
            config.last_compress_format = Some(ArchiveFormat::SevenZ.config_key().to_string());
            config_store.save(&config).unwrap();
        }
        state.services.config_repository = Some(config_store.clone());

        // 完了を待てるよう、通知先を自前の Capturing に差し替えてからジョブ基盤を作る。
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("report.txt", "C:\\report.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // コンボは前回値（7z）のまま、名前欄には `.tar.gz` と手入力した状況。
        dialog_service.push_compress_result(Some((
            "report.tar.gz".to_string(),
            ArchiveFormat::SevenZ,
            String::new(),
        )));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        // 既定名・初期選択は前回値から作られる。
        assert_eq!(
            *dialog_service.compress_calls.lock().unwrap(),
            vec![(
                "report.7z".to_string(),
                ArchiveFormat::SevenZ,
                CompressionLevel::default()
            )],
            "既定名の拡張子と初期選択は前回選んだ形式に従うべき"
        );

        // 手入力の拡張子が勝ち、その形式が記憶される。
        assert_eq!(
            config_store.load().last_compress_format(),
            ArchiveFormat::TarGz,
            "保存されるのはコンボの選択ではなく実際に使われた形式"
        );

        // FS まで同じ形式が届く（宛先パスも入力名で組み立てられる）。
        notifier.wait_for_completion(file_op::COMPRESS_ITEMS);
        let calls = fs.get_calls();
        match calls.as_slice() {
            [crate::tests::mocks::CallLog::CompressItems(srcs, dest, format, password, level)] => {
                assert_eq!(srcs, &[PathBuf::from("C:\\report.txt")]);
                assert_eq!(dest, &PathBuf::from("C:\\report.tar.gz"));
                assert_eq!(*format, ArchiveFormat::TarGz);
                assert_eq!(password.as_deref(), None, "空欄は鍵なしとして届くべき");
                assert_eq!(
                    *level,
                    CompressionLevel::default(),
                    "レベルを触らなければ既定のまま届くべき"
                );
            }
            other => panic!("圧縮が 1 回だけ届くはず: {other:?}"),
        }
    }

    // ─── 展開（#1275 / #1364）─────────────────────────────────────────────

    /// 展開ダイアログのチェックが **config から出て FS まで届く**（#1364）。
    ///
    /// 初期値は前回の選択から作られ、確定した値が保存され、同じ値がジョブを通って
    /// `extract_items` の指定として届く——どれか 1 つでも欠けると、チェックは見えているのに
    /// 何も変わらない（あるいは毎回外れている）という形になる。
    ///
    /// **初期値と確定値をわざとずらし、しかも両方向を回す。** 揃えるとどちらを運んでいても
    /// 緑になり、片方向だけだと「常に偽」「常に真」と書いた実装がその向きで通ってしまう
    /// （最初にこのテストを 1 方向で書いたとき、実際に「初期値を config から引かない」変異が
    /// 生き残った）。
    #[test]
    fn extract_remembers_the_single_root_choice_and_sends_it_to_the_filesystem() {
        for remembered in [false, true] {
            // 前回の選択と、今回ダイアログで確定する値は必ず逆にする。
            let chosen = !remembered;
            extract_carries_the_single_root_choice(remembered, chosen);
        }
    }

    /// [`extract_remembers_the_single_root_choice_and_sends_it_to_the_filesystem`] の 1 方向ぶん。
    fn extract_carries_the_single_root_choice(remembered: bool, chosen: bool) {
        use crate::application::job_manager::file_op;
        use crate::domain::archive_format::ExtractOptions;
        use crate::domain::config::ConfigStore;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, fs) = setup_test_state();

        // 前回の選択（`remembered`）から始める。
        let config_store = Arc::new(RecordingConfigStore::new());
        {
            let mut config = config_store.load();
            config.last_extract_skip_single_root = Some(remembered);
            config_store.save(&config).unwrap();
        }
        state.services.config_repository = Some(config_store.clone());

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("data.zip", "C:\\data.zip"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // 今回はその逆で確定した。
        dialog_service.push_extract_result(Some(("C:\\out", chosen)));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_extract_paths(s, w)
        });

        assert_eq!(
            dialog_service
                .extract_calls
                .lock()
                .unwrap()
                .iter()
                .map(|(_, checked)| *checked)
                .collect::<Vec<_>>(),
            vec![remembered],
            "チェックの初期値は前回の選択（{remembered}）から作られるべき"
        );
        assert_eq!(
            config_store.load().last_extract_skip_single_root(),
            chosen,
            "確定した選択（{chosen}）が次回のために保存されるべき"
        );

        notifier.wait_for_completion(file_op::EXTRACT_ITEMS);
        match fs.get_calls().as_slice() {
            [crate::tests::mocks::CallLog::ExtractItems(src, dest, options)] => {
                assert_eq!(src, &PathBuf::from("C:\\data.zip"));
                assert_eq!(dest, &PathBuf::from("C:\\out"));
                assert_eq!(
                    *options,
                    ExtractOptions {
                        skip_single_root: chosen
                    },
                    "ダイアログで決めたチェック（{chosen}）が FS まで届くべき"
                );
            }
            other => panic!("展開が 1 回だけ届くはず: {other:?}"),
        }
    }

    /// **書庫の中を開いていれば、複数選択でも展開できる**（#1364）。
    ///
    /// この経路が無かったころは `paths.len() != 1` で黙って戻り、1 件だけ選んでも
    /// アーカイブ FS が圧縮能力を持たないため「対応していません」で終わっていた。観測点を
    /// 「コピーが FS へ届いたか」に置くのは、そこが**実際に取り出しが起きた**最初の地点だから。
    ///
    /// 展開先が**尋ねられる**ことも同時に見る（初期値は書庫が置かれているフォルダー）。
    /// カレント（書庫の中）を初期値にすると、そのまま Enter を押した利用者が書庫の中（ZIP 以外・
    /// ネストした書庫では読み取り専用）へ書きに行くことになる。
    #[test]
    fn extract_inside_an_archive_takes_the_selected_entries_to_a_chosen_destination() {
        use crate::application::job_manager::file_op;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, fs) = setup_test_state();

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\work\\data.zip"))),
                internal_path: PathBuf::from("docs"),
            });
        pane.active_tab_mut().list_view = Some(multi_selected_lv(&[
            ("a.txt", "docs\\a.txt"),
            ("b.txt", "docs\\b.txt"),
        ]));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        dialog_service.push_input_result(Some("C:\\out".to_string()));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_extract_paths(s, w)
        });

        assert_eq!(
            dialog_service
                .input_calls
                .lock()
                .unwrap()
                .iter()
                .map(|(_, initial)| initial.clone())
                .collect::<Vec<_>>(),
            vec!["C:\\work".to_string()],
            "展開先の初期値は書庫が置かれているフォルダーであるべき"
        );
        assert!(
            dialog_service.extract_calls.lock().unwrap().is_empty(),
            "部分展開に単一ルートのチェックは出さない（利用者が項目を名指ししている）"
        );

        notifier.wait_for_completion(file_op::COPY_ITEMS);
        match fs.get_calls().as_slice() {
            [crate::tests::mocks::CallLog::CopyItems(srcs, dest)] => {
                assert_eq!(
                    srcs,
                    &[PathBuf::from("docs\\a.txt"), PathBuf::from("docs\\b.txt")],
                    "選んだ 2 件がまとめて取り出されるべき"
                );
                assert_eq!(dest, &PathBuf::from("C:\\out"));
            }
            other => panic!("コピーが 1 回だけ届くはず: {other:?}"),
        }
    }

    /// **書庫からの取り出しは、周囲のフォーカスで出所が変わってはいけない**（#1364）。
    ///
    /// 対象は一覧からしか採らないのに、Undo の戻し先とタグの同一性キー（#1319）だけを
    /// 「いまフォーカスがある側」から引くと、`last_focused_pane` が `TreeView` のまま呼ばれた
    /// ときに**運ぶ項目と出所が別の場所を指す**。現状の UI にその入口は無い——コマンドパレットは
    /// 実行の前に一覧へフォーカスを戻す（#2087、`selection_src_parent_for` の doc）——ので、
    /// ここで縛るのは「対象と出所を同じ側から引く」規約そのもの。テストは `last_focused_pane`
    /// を直接 `TreeView` にして、入口の到達性に依らずその規約を見る。
    ///
    /// 対照として周囲のフォーカスで引いた値も見る——揃ってしまう足場だと、固定を外しても
    /// 緑のままになる。
    #[test]
    fn extracting_from_an_archive_takes_its_source_from_the_list_even_when_the_tree_has_focus() {
        use crate::application::job_manager::file_op;
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, fs) = setup_test_state();

        let archive = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\work\\data.zip"))),
            internal_path: PathBuf::from("docs"),
        };
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(archive.clone());
        // ツリーは書庫の外（`C:\dir\sub`）を選んだ状態にし、フォーカスもそちらへ移す。
        with_selected_tree_node(&mut state);

        assert_eq!(
            FileOperationController::selection_listing_for(
                &state,
                state.ui.layout_state.last_focused_pane
            ),
            VirtualPath::Physical(PathBuf::from("C:\\dir")),
            "足場の前提: 周囲のフォーカスで引くとツリーの親になる"
        );
        assert_eq!(
            FileOperationController::selection_listing_for(&state, FocusedPane::ListView),
            archive,
            "一覧に固定して引けば、書庫の中の一覧そのものになるべき"
        );
        assert_ne!(
            FileOperationController::selection_src_parent_for(&state, FocusedPane::ListView),
            FileOperationController::selection_src_parent(&state),
            "Undo の戻し先も一覧側で決まるべき（周囲のフォーカスと一致してはいけない足場）"
        );

        // ここまでは継ぎ目の検査。**実際に投入したときにその継ぎ目を通るか**まで見る
        // ——通らなければ、周囲のフォーカスへ戻す変更を入れても上の 3 つは緑のままになる。
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(multi_selected_lv(&[("a.txt", "docs\\a.txt")]));
        dialog_service.push_input_result(Some("C:\\out".to_string()));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_extract_paths(s, w)
        });

        notifier.wait_for_completion(file_op::COPY_ITEMS);
        match fs.get_calls().as_slice() {
            [crate::tests::mocks::CallLog::CopyItems(srcs, dest)] => {
                assert_eq!(srcs, &[PathBuf::from("docs\\a.txt")], "運ぶのは一覧の選択");
                assert_eq!(dest, &PathBuf::from("C:\\out"));
            }
            other => panic!("コピーが 1 回だけ届くはず: {other:?}"),
        }
        let pending: Vec<_> = state.ui.undo.pending.values().collect();
        match pending.as_slice() {
            [JobHistoryContext::ForwardTransfer(p)] => assert_ne!(
                p.src_dir,
                Some(PathBuf::from("C:\\dir")),
                "Undo の戻し先がツリー由来（`C:\\dir`）になっている"
            ),
            other => panic!("前向き転送の文脈が 1 件だけ積まれるはず: {}", other.len()),
        }
    }

    /// 宛先が入力そのものになる場合はジョブを投入しない（PR#1273 レビュー P1）。
    ///
    /// 書き出し側は走査より先に宛先を `File::create` で truncate するため、通せば入力書庫が
    /// 空になってから読まれる＝中身が消える。**大小違い**（`BACKUP.ZIP` を選んで `backup.zip`
    /// と打つ）でも塞げることを見る——Windows ローカルでは同じファイルなのに、素の `PathBuf`
    /// 比較では別物になって素通りする。
    #[test]
    fn compress_refuses_to_write_over_its_own_input() {
        use crate::domain::archive_format::ArchiveFormat;

        for typed in ["BACKUP.ZIP", "backup.zip", "Backup.Zip"] {
            let (mut state, dialog_service, fs) = setup_test_state();

            state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
                state.services.file_operation_notifier.clone(),
            ));

            let pane = &mut state.ui.pane_manager.panes[0];
            pane.active_tab_mut().list_view =
                Some(single_selected_lv("BACKUP.ZIP", "C:\\BACKUP.ZIP"));
            state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

            dialog_service.push_compress_result(Some((
                typed.to_string(),
                ArchiveFormat::Zip,
                String::new(),
            )));

            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_compress_paths(s, w)
            });

            assert!(
                fs.get_calls().is_empty(),
                "{typed}: 入力自身を宛先にした圧縮を投入してはいけない"
            );
            assert_eq!(state.ui.processing_tasks_count, 0, "{typed}: ジョブ 0 件");
        }
    }

    /// **鍵と形式が噛み合わないならジョブを投入しない**（#1650）。
    ///
    /// パスワード欄は形式コンボに追随して無効化されるが、名前欄へ直接打った拡張子は形式の
    /// 選択より優先される（`resolve_for_name`）ので、鍵を入れたまま `backup.tar` と打つ経路が
    /// 残る。ここを通すと**利用者が暗号化したつもりの平文の書庫**ができる。
    ///
    /// 形式を記憶しないことまで見るのは、拒否した操作の副作用だけが残らないようにするため。
    #[test]
    fn compress_refuses_a_password_on_a_format_without_encryption() {
        use crate::domain::archive_format::ArchiveFormat;
        use crate::domain::config::ConfigStore;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;

        for typed in ["backup.tar", "backup.tar.gz", "backup.txz"] {
            let (mut state, dialog_service, fs) = setup_test_state();

            let config_store = Arc::new(RecordingConfigStore::new());
            state.services.config_repository = Some(config_store.clone());
            state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
                state.services.file_operation_notifier.clone(),
            ));

            let pane = &mut state.ui.pane_manager.panes[0];
            pane.active_tab_mut().list_view =
                Some(single_selected_lv("report.txt", "C:\\report.txt"));
            state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

            // コンボは ZIP のまま（＝パスワード欄は有効）、名前欄に tar 系を手入力した状況。
            dialog_service.push_compress_result(Some((
                typed.to_string(),
                ArchiveFormat::Zip,
                "hunter2".to_string(),
            )));

            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_compress_paths(s, w)
            });

            assert!(
                fs.get_calls().is_empty(),
                "{typed}: 鍵を無視して平文の書庫を書いてはいけない"
            );
            assert_eq!(state.ui.processing_tasks_count, 0, "{typed}: ジョブ 0 件");
            assert_eq!(
                config_store.load().last_compress_format(),
                ArchiveFormat::Zip,
                "{typed}: 拒否した操作の形式を記憶してはいけない"
            );
        }
    }

    /// 対照: 鍵に対応する形式なら、鍵はそのまま FS まで届く（上の拒否が効きすぎていない）。
    #[test]
    fn compress_carries_the_password_through_to_the_filesystem() {
        use crate::application::job_manager::file_op;
        use crate::domain::archive_format::ArchiveFormat;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        for (typed, expected) in [
            ("secret.zip", ArchiveFormat::Zip),
            ("secret.7z", ArchiveFormat::SevenZ),
        ] {
            let (mut state, dialog_service, fs) = setup_test_state();

            let notifier = Arc::new(CapturingFileOperationNotifier::new());
            state.services.file_operation_notifier = notifier.clone();
            state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
                notifier.clone(),
            ));

            let pane = &mut state.ui.pane_manager.panes[0];
            pane.active_tab_mut().list_view =
                Some(single_selected_lv("report.txt", "C:\\report.txt"));
            state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

            dialog_service.push_compress_result(Some((
                typed.to_string(),
                ArchiveFormat::Zip,
                "hunter2".to_string(),
            )));

            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_compress_paths(s, w)
            });

            notifier.wait_for_completion(file_op::COMPRESS_ITEMS);
            match fs.get_calls().as_slice() {
                [
                    crate::tests::mocks::CallLog::CompressItems(_, dest, format, password, _level),
                ] => {
                    assert_eq!(dest, &PathBuf::from(format!("C:\\{typed}")));
                    assert_eq!(*format, expected, "{typed}: 手入力の拡張子が勝つべき");
                    assert_eq!(
                        password.as_deref(),
                        Some("hunter2"),
                        "{typed}: 鍵が FS まで届いていない"
                    );
                }
                other => panic!("{typed}: 圧縮が 1 回だけ届くはず: {other:?}"),
            }
        }
    }

    /// 入力と同名にならない宛先は通常どおり通る（上の拒否が効きすぎていないことの対照）。
    #[test]
    fn compress_still_runs_when_the_destination_differs_from_the_input() {
        use crate::application::job_manager::file_op;
        use crate::domain::archive_format::ArchiveFormat;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, fs) = setup_test_state();

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("BACKUP.ZIP", "C:\\BACKUP.ZIP"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        dialog_service.push_compress_result(Some((
            "backup~1.zip".to_string(),
            ArchiveFormat::Zip,
            String::new(),
        )));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        notifier.wait_for_completion(file_op::COMPRESS_ITEMS);
        assert_eq!(fs.get_calls().len(), 1, "別名なら通常どおり投入される");
    }

    /// 個別圧縮（#1478）：チェックが入っていると**選択項目の数だけジョブが出る**。
    ///
    /// 宛先は名前欄ではなく**各項目名**から作られ、形式と鍵は全ジョブで共通。名前欄へは
    /// どの宛先とも重ならない綴り（`bundle.zip`）を入れてある——同じにすると
    /// 「名前欄を使い続ける」変異を見逃す。
    #[test]
    fn separate_compress_submits_one_job_per_selected_item() {
        use crate::application::job_manager::file_op;
        use crate::domain::archive_format::ArchiveFormat;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, fs) = setup_test_state();

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(multi_selected_lv(&[
            ("report.txt", "C:\\report.txt"),
            ("sub", "C:\\sub"),
        ]));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        dialog_service.push_compress_result_separate(Some((
            "bundle.zip".to_string(),
            ArchiveFormat::Zip,
            "hunter2".to_string(),
        )));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        notifier.wait_for_completion_count(2);

        let mut seen: Vec<(Vec<PathBuf>, PathBuf)> = fs
            .get_calls()
            .iter()
            .map(|call| match call {
                crate::tests::mocks::CallLog::CompressItems(srcs, dest, format, password, _) => {
                    assert_eq!(*format, ArchiveFormat::Zip, "形式は全ジョブで共通");
                    assert_eq!(
                        password.as_deref(),
                        Some("hunter2"),
                        "鍵も全ジョブへ届くべき"
                    );
                    (srcs.clone(), dest.clone())
                }
                other => panic!("圧縮以外が届いた: {other:?}"),
            })
            .collect();
        seen.sort();

        assert_eq!(
            seen,
            vec![
                (
                    vec![PathBuf::from("C:\\report.txt")],
                    PathBuf::from("C:\\report.zip")
                ),
                (vec![PathBuf::from("C:\\sub")], PathBuf::from("C:\\sub.zip")),
            ],
            "1 項目 = 1 書庫で、宛先は各項目名から作られるべき"
        );
        assert_eq!(
            notifier
                .completions
                .lock()
                .unwrap()
                .iter()
                .filter(|(op, _)| *op == file_op::COMPRESS_ITEMS)
                .count(),
            2,
            "圧縮のジョブがちょうど 2 本であるべき"
        );
    }

    /// 対照: チェックが無ければ従来どおり**全選択を 1 つへまとめる**（#1478）。
    ///
    /// 上のテストだけだと「常に個別へ分ける」変異が緑で通る。
    #[test]
    fn compress_without_the_separate_check_still_bundles_everything() {
        use crate::domain::archive_format::ArchiveFormat;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, fs) = setup_test_state();

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(multi_selected_lv(&[
            ("report.txt", "C:\\report.txt"),
            ("sub", "C:\\sub"),
        ]));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        dialog_service.push_compress_result(Some((
            "bundle.zip".to_string(),
            ArchiveFormat::Zip,
            String::new(),
        )));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        notifier.wait_for_completion_count(1);
        match fs.get_calls().as_slice() {
            [crate::tests::mocks::CallLog::CompressItems(srcs, dest, ..)] => {
                assert_eq!(
                    srcs,
                    &vec![PathBuf::from("C:\\report.txt"), PathBuf::from("C:\\sub")]
                );
                assert_eq!(dest, &PathBuf::from("C:\\bundle.zip"));
            }
            other => panic!("まとめて 1 本のはず: {other:?}"),
        }
    }

    /// 個別圧縮でも**宛先が圧縮対象自身にならない**（#1478）。
    ///
    /// `backup.zip` を選んで個別に ZIP へ固めると、素直に組めば宛先がその `backup.zip` 自身に
    /// なる。書き出しは走査より先に宛先を truncate するので、通すと**選んだ書庫の中身が消える**。
    /// 同じ基底を持つ `backup.txt` を並べてあるのは**出力名どうしの衝突**も同時に見るため——
    /// 避ける相手を選択項目だけにすると両方が `backup~1.zip` になり、後のジョブが先の書庫を潰す。
    #[test]
    fn separate_compress_keeps_every_destination_clear_of_the_inputs() {
        use crate::domain::archive_format::ArchiveFormat;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, fs) = setup_test_state();

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(multi_selected_lv(&[
            ("backup.zip", "C:\\backup.zip"),
            ("backup.txt", "C:\\backup.txt"),
        ]));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        dialog_service.push_compress_result_separate(Some((
            "backup.zip".to_string(),
            ArchiveFormat::Zip,
            String::new(),
        )));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        notifier.wait_for_completion_count(2);

        let mut dests: Vec<PathBuf> = fs
            .get_calls()
            .iter()
            .map(|call| match call {
                crate::tests::mocks::CallLog::CompressItems(_, dest, ..) => dest.clone(),
                other => panic!("圧縮以外が届いた: {other:?}"),
            })
            .collect();
        dests.sort();

        assert_eq!(
            dests,
            vec![
                PathBuf::from("C:\\backup~1.zip"),
                PathBuf::from("C:\\backup~2.zip")
            ],
            "宛先は選択項目とも互いとも衝突してはいけない"
        );
    }

    /// 選んだ圧縮レベルが FS まで届き、**次回の初期選択として記憶される**（#1454）。
    #[test]
    fn compress_carries_the_level_through_and_remembers_it() {
        use crate::application::job_manager::file_op;
        use crate::domain::archive_format::{ArchiveFormat, CompressionLevel};
        use crate::domain::config::ConfigStore;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, fs) = setup_test_state();

        let config_store = Arc::new(RecordingConfigStore::new());
        state.services.config_repository = Some(config_store.clone());
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("report.txt", "C:\\report.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        dialog_service.push_compress_result_with_level(Some((
            "report.zip".to_string(),
            ArchiveFormat::Zip,
            String::new(),
            CompressionLevel::Best,
        )));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        notifier.wait_for_completion(file_op::COMPRESS_ITEMS);
        match fs.get_calls().as_slice() {
            [crate::tests::mocks::CallLog::CompressItems(_, _, _, _, level)] => {
                assert_eq!(
                    *level,
                    CompressionLevel::Best,
                    "選んだレベルが FS まで届いていない"
                );
            }
            other => panic!("圧縮が 1 回だけ届くはず: {other:?}"),
        }
        assert_eq!(
            config_store.load().last_compress_level(),
            CompressionLevel::Best,
            "次に開いたときの初期選択として記憶されるべき"
        );
    }

    /// **圧縮を持たない形式で確定したときはレベルを記憶しない**（#1454）。
    ///
    /// TAR ではレベル欄が無効なので、そこで確定した値は利用者が選んだものではない。覚えると、
    /// 次に ZIP を開いたときの初期選択が TAR を作る前の値から勝手に動く。
    #[test]
    fn compress_does_not_remember_a_level_the_format_never_offered() {
        use crate::application::job_manager::file_op;
        use crate::domain::archive_format::{ArchiveFormat, CompressionLevel};
        use crate::domain::config::ConfigStore;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, _fs) = setup_test_state();

        let config_store = Arc::new(RecordingConfigStore::new());
        {
            let mut config = config_store.load();
            config.last_compress_level = Some(CompressionLevel::Good.config_key().to_string());
            config_store.save(&config).expect("保存できる");
        }
        state.services.config_repository = Some(config_store.clone());
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("report.txt", "C:\\report.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // TAR は段階を出さない。無効な欄の値がそのまま返ってくる状況。
        dialog_service.push_compress_result_with_level(Some((
            "report.tar".to_string(),
            ArchiveFormat::Tar,
            String::new(),
            CompressionLevel::Store,
        )));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        notifier.wait_for_completion(file_op::COMPRESS_ITEMS);
        assert_eq!(
            config_store.load().last_compress_level(),
            CompressionLevel::Good,
            "レベルを出さない形式での確定は記憶を動かしてはいけない"
        );
        assert_eq!(
            config_store.load().last_compress_format(),
            ArchiveFormat::Tar,
            "形式のほうは記憶される"
        );
    }

    /// 前回のレベルがダイアログの初期選択として渡る（#1454）。形式と同じ 1 回の読み込みから取る。
    #[test]
    fn compress_offers_the_remembered_level_as_the_initial_selection() {
        use crate::domain::archive_format::{ArchiveFormat, CompressionLevel};
        use crate::domain::config::ConfigStore;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;

        let (mut state, dialog_service, _fs) = setup_test_state();

        let config_store = Arc::new(RecordingConfigStore::new());
        {
            let mut config = config_store.load();
            config.last_compress_format = Some(ArchiveFormat::SevenZ.config_key().to_string());
            config.last_compress_level = Some(CompressionLevel::Fastest.config_key().to_string());
            config_store.save(&config).expect("保存できる");
        }
        state.services.config_repository = Some(config_store);

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("report.txt", "C:\\report.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        dialog_service.push_compress_result(None);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        assert_eq!(
            *dialog_service.compress_calls.lock().unwrap(),
            vec![(
                "report.7z".to_string(),
                ArchiveFormat::SevenZ,
                CompressionLevel::Fastest
            )],
            "初期選択は前回の形式とレベルの両方に従うべき"
        );
    }

    /// 既定のアーカイブ名が選択項目と衝突しない（PR#1273 レビュー P1）。
    ///
    /// `backup.zip` を選んだ状態で既定名も `backup.zip` になると、そのまま Enter を押す最も
    /// 自然な操作が上の拒否に当たって何も起きない。既定値の側で避ける。
    #[test]
    fn compress_default_name_does_not_collide_with_the_selection() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("backup.zip", "C:\\backup.zip"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        dialog_service.push_compress_result(None);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        let calls = dialog_service.compress_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].0, "backup~1.zip",
            "既定名が選択項目そのものになってはいけない"
        );
    }

    /// 複数選択で `~1` まで埋まっているときは、空く番号まで進む（PR#1273 レビュー P2）。
    ///
    /// `~1` で止まると既定値のまま Enter が宛先チェックに毎回弾かれ、既定値で衝突を避ける
    /// 意味が無くなる。単一選択の対照（上のテスト）と合わせて、進み方が選択内容で決まる
    /// ことを固定する。
    #[test]
    fn compress_default_name_skips_suffixes_taken_by_other_selected_items() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(multi_selected_lv(&[
            ("backup.zip", "C:\\backup.zip"),
            ("backup~1.zip", "C:\\backup~1.zip"),
        ]));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        dialog_service.push_compress_result(None);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        let calls = dialog_service.compress_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].0, "backup~2.zip",
            "`~1` も選択項目なら `~2` まで進むべき"
        );
    }

    /// 圧縮ダイアログをキャンセルしたら、ジョブも投入されず前回形式も書き換わらない。
    #[test]
    fn cancelling_the_compress_dialog_changes_nothing() {
        use crate::domain::config::ConfigStore;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;

        let (mut state, dialog_service, fs) = setup_test_state();

        let config_store = Arc::new(RecordingConfigStore::new());
        state.services.config_repository = Some(config_store.clone());
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("report.txt", "C:\\report.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        dialog_service.push_compress_result(None);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        assert_eq!(
            dialog_service.compress_calls.lock().unwrap().len(),
            1,
            "ダイアログ自体は開く"
        );
        assert_eq!(state.ui.processing_tasks_count, 0, "ジョブは投入されない");
        assert!(fs.get_calls().is_empty(), "FS も触らない");
        assert_eq!(
            config_store.load().last_compress_format,
            None,
            "キャンセルで前回形式を書き換えてはいけない"
        );
    }

    /// ツリーのノードを選んで圧縮すると、対象・宛先の親・FS は**そのノード**から決まる
    /// （#1545 / #2086）。アクティブペインが別の場所・別の FS を開いていても影響しない。
    ///
    /// 旧形（ペイン FS の門番・ペインのカレントが宛先）では、非圧縮のペイン FS で断られて
    /// ダイアログが開かず、仮に開いても宛先が別 FS のパスになる。
    #[test]
    fn compress_takes_its_fs_and_destination_from_the_tree_node_not_the_active_pane() {
        use crate::application::job_manager::file_op;
        use crate::domain::archive_format::ArchiveFormat;
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;
        use crate::tests::mocks::{MockReadOnlyFs, MockTreeView};

        let (mut state, dialog_service, fs) = setup_test_state();

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        let tree_node = "C:\\dir\\sub";
        let tv = MockTreeView::new(vec![FileItem::new(
            "sub".to_string(),
            PathBuf::from(tree_node),
            FileType::Directory,
            0,
            None,
            0,
        )]);
        TreeViewOperation::select_node(&tv, 0);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(0, VirtualPath::from_string(tree_node));

        // アクティブペインは別の場所（非圧縮の別 FS）を開いたまま。
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut()
            .navigator
            .set_current_fs_for_test(Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![]))));
        pane.active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\elsewhere")));

        dialog_service.push_compress_result(Some((
            "sub.zip".to_string(),
            ArchiveFormat::Zip,
            String::new(),
        )));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        // ダイアログの検査はジョブ完了を待つ**前**に置く——門番がペイン FS を見る旧形では
        // ジョブが投入されず、`wait_for_completion` の締切まで待ってから落ちることになる。
        let calls = dialog_service.compress_calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            1,
            "ノードの FS が圧縮可能なのでダイアログが開くべき"
        );
        assert_eq!(calls[0].0, "sub.zip", "既定名はノードの表示名から");
        drop(calls);

        notifier.wait_for_completion(file_op::COMPRESS_ITEMS);

        match fs.get_calls().as_slice() {
            [crate::tests::mocks::CallLog::CompressItems(srcs, dest, ..)] => {
                assert_eq!(
                    srcs,
                    &vec![PathBuf::from(tree_node)],
                    "対象はノードそのもの"
                );
                assert_eq!(
                    dest,
                    &PathBuf::from("C:\\dir\\sub.zip"),
                    "宛先はノードの親であるべき（ペインのカレント C:\\elsewhere ではない）"
                );
            }
            other => panic!("圧縮が 1 回だけ届くはず: {other:?}"),
        }
    }

    /// 圧縮不可の門番は**対象の FS**を見る。アクティブペインの FS が圧縮可能でも、
    /// ツリーで選んだノードの FS が非対応なら断る（#2086）。
    ///
    /// 旧形（ペイン FS の門番）ではペイン FS で通ってダイアログが開いてしまう。
    #[test]
    fn compress_gate_checks_the_target_fs_not_the_active_pane() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::{MockReadOnlyFs, MockTreeView};

        let (mut state, dialog_service, fs) = setup_test_state();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        let tv = MockTreeView::new(vec![FileItem::new(
            "docs".to_string(),
            PathBuf::from("docs"),
            FileType::Directory,
            0,
            None,
            0,
        )]);
        TreeViewOperation::select_node(&tv, 0);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        let vpath = VirtualPath::from_string("https://onedrive.live.com/root/docs");
        assert!(
            matches!(vpath, VirtualPath::OneDrive { .. }),
            "前提: OneDrive の URL は OneDrive バリアントへ解決される"
        );
        state.ui.tree_view_state.item_map.insert(0, vpath);

        // ノードの FS（OneDrive、非圧縮）を注入する。アクティブペインの FS はそのまま
        // （`setup_test_state` の `MockFileSystem` ＝圧縮可）。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .inject_onedrive_personal_fs(Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![]))));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        assert!(
            dialog_service.compress_calls.lock().unwrap().is_empty(),
            "対象の FS が非圧縮なのでダイアログを開いてはいけない"
        );
        assert!(fs.get_calls().is_empty(), "ペインの FS を触ってはいけない");
    }

    /// ツリーのルート級ノード（`C:\`）を圧縮しようとしても、書庫を置く親フォルダーが無い
    /// （親はセクション疑似ルート `drives://`）ので投入しない（#2086）。
    #[test]
    fn compress_from_a_root_node_has_nowhere_to_put_the_archive() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::MockTreeView;

        let (mut state, dialog_service, fs) = setup_test_state();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        let tv = MockTreeView::new(vec![FileItem::new(
            "C:".to_string(),
            PathBuf::from("C:\\"),
            FileType::Directory,
            0,
            None,
            0,
        )]);
        TreeViewOperation::select_node(&tv, 0);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(0, VirtualPath::from_physical(PathBuf::from("C:\\")));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        assert!(
            dialog_service.compress_calls.lock().unwrap().is_empty(),
            "宛先が無いのでダイアログを開いてはいけない"
        );
        assert!(fs.get_calls().is_empty(), "FS を触ってはいけない");
    }

    /// 分割対象 1 件を選択した状態を、内容とフォルダー列挙ごと組み立てる（#868）。
    fn setup_split_state(
        name: &str,
        data: Vec<u8>,
    ) -> (
        WindowState,
        Arc<MockDialogService>,
        Arc<MockFileSystem>,
        Arc<crate::tests::mocks::service_mock::CapturingFileOperationNotifier>,
    ) {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, fs) = setup_test_state();
        let path = PathBuf::from(format!("C:\\{name}"));
        fs.set_read_data(path.clone(), data.clone());
        fs.set_directory_listing(
            PathBuf::from("C:\\"),
            vec![FileItem::new(
                name.to_string(),
                path.clone(),
                FileType::File,
                data.len() as u64,
                None,
                0,
            )],
        );

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        // 一覧のサイズが進捗の分母（`total_bytes`）になるので、実データと揃える
        // （`single_selected_lv` はサイズ 0 固定のためここでは使えない）。
        use crate::presentation::components::specs::ListViewOperation;
        let lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        lv.set_model(Box::new(
            crate::application::item_model::FileItemModel::new(vec![FileItem::new(
                name.to_string(),
                path,
                FileType::File,
                data.len() as u64,
                None,
                0,
            )]),
        ));
        lv.checked_indices.lock().unwrap().push(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(lv);
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        (state, dialog_service, fs, notifier)
    }

    /// 分割の導線が端から端まで繋がる（#868）:
    ///
    /// - ダイアログの既定名は**元ファイルの実名**（拡張子を落とさない）
    /// - プリセットは**訳文の注記込み**で渡る（そのまま確定値になるので読める綴りであること）
    /// - サイズ欄の文字列がパースされてジョブへ渡り、パートが書き出される
    #[test]
    fn split_parses_the_size_and_writes_the_parts() {
        use crate::application::job_manager::file_op;
        use crate::domain::split_size::parse_split_size;

        let data: Vec<u8> = (0u8..=255).cycle().take(2500).collect();
        let (mut state, dialog_service, fs, notifier) =
            setup_split_state("report.pdf", data.clone());

        dialog_service.push_split_result(Some(("report.pdf".to_string(), "1 KB".to_string())));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_split_file(s, w)
        });

        {
            let calls = dialog_service.split_calls.lock().unwrap();
            let (initial_name, initial_size, choices) = calls.first().expect("ダイアログが開く");
            assert_eq!(initial_name, "report.pdf", "既定名は元ファイルの実名");
            assert!(
                parse_split_size(initial_size).is_some(),
                "初期サイズは読める綴り: {initial_size}"
            );
            assert!(!choices.is_empty(), "プリセットが渡る");
            for choice in choices {
                assert!(
                    parse_split_size(choice).is_some(),
                    "候補はそのまま確定値になるので読めること: {choice}"
                );
            }
        }

        notifier.wait_for_completion(file_op::SPLIT_FILE);
        let written: Vec<u8> = (1..=3)
            .flat_map(|i| {
                fs.get_write_data(&PathBuf::from(format!("C:\\report.pdf.{i:03}")))
                    .unwrap_or_else(|| panic!("パート {i} が書かれている"))
            })
            .collect();
        assert_eq!(written, data, "連結すると元のバイト列に戻る");
    }

    /// 読めないサイズはジョブにしない（進捗ダイアログが一瞬開いて失敗するのを避ける）。
    #[test]
    fn split_with_an_unreadable_size_does_not_submit_a_job() {
        let (mut state, dialog_service, fs, _notifier) =
            setup_split_state("report.pdf", vec![0u8; 10]);

        dialog_service.push_split_result(Some(("report.pdf".to_string(), "たくさん".to_string())));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_split_file(s, w)
        });

        assert_eq!(state.ui.processing_tasks_count, 0, "ジョブは投入されない");
        assert!(fs.get_calls().is_empty(), "FS も触らない");
    }

    /// 結合の既定の出力名は `.NNN` を剥がした元の名前（#868）。
    #[test]
    fn join_defaults_the_output_name_to_the_stripped_base() {
        let (mut state, dialog_service, _fs, _notifier) =
            setup_split_state("report.pdf.001", vec![0u8; 10]);

        dialog_service.push_input_result(None);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_join_files(s, w)
        });

        let calls = dialog_service.input_calls.lock().unwrap();
        let (_, initial) = calls.first().expect("ダイアログが開く");
        assert_eq!(initial, "report.pdf", "拡張子ごと元の名前へ戻す");
    }

    /// 検索結果ロケーション（`search://`）では分割・結合を始めない（#868）。
    ///
    /// `SearchFileSystem::as_writable()` は基底 FS へ委譲するので**書き込み可否だけでは
    /// 弾けない**。通すと `search://…/<名前>.001` という無効なパスへ書きに行く。メニューは
    /// レジストリ側で無効になるが、`[keybindings]` で割り当てたキーは `WM_COMMAND` を
    /// 直接投げるためここが最後の砦になる。
    #[test]
    fn split_and_join_refuse_a_search_result_location() {
        for open_dialog in [
            FileOperationController::handle_split_file as fn(&mut WindowState, HWND),
            FileOperationController::handle_join_files,
        ] {
            let (mut state, dialog_service, fs, _notifier) =
                setup_split_state("report.pdf.001", vec![0u8; 10]);
            let window = HWND(std::ptr::null_mut());
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .navigator
                .set_current_path_for_test(VirtualPath::from_string("search://C:\\work?q=report"));

            open_dialog(&mut state, window);

            assert!(
                dialog_service.split_calls.lock().unwrap().is_empty()
                    && dialog_service.input_calls.lock().unwrap().is_empty(),
                "ダイアログを開かない"
            );
            assert_eq!(state.ui.processing_tasks_count, 0, "ジョブも投入しない");
            assert!(fs.get_calls().is_empty(), "FS も触らない");
        }
    }

    /// 連番でない名前ではダイアログを開かない（出力名の既定値が作れない）。
    #[test]
    fn join_on_a_non_part_name_never_opens_the_dialog() {
        let (mut state, dialog_service, fs, _notifier) =
            setup_split_state("report.pdf", vec![0u8; 10]);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_join_files(s, w)
        });

        assert!(
            dialog_service.input_calls.lock().unwrap().is_empty(),
            "ダイアログを開かない"
        );
        assert_eq!(state.ui.processing_tasks_count, 0, "ジョブも投入しない");
        assert!(fs.get_calls().is_empty(), "FS も触らない");
    }

    // ─── 転送の振る舞い（#1583 / #1486 / #1448）─────────────────────────────
    // 設定はここ 1 か所でしか読まないので、**キーを取り違えても型は通る**。届いた先
    // （ジョブ・FS）を見るテストは、設定が届いていないことを教えてくれない。

    /// 設定に書いた値が [`TransferPolicy`] の各項目へそのまま届く。
    #[test]
    fn the_transfer_policy_reads_every_key_it_declares() {
        use crate::domain::acl::AclAction;
        use crate::domain::config::{AppConfig, FileOperationsConfig};
        use crate::domain::job_ui::UnattendedPolicy;

        let config = AppConfig {
            file_operations: Some(FileOperationsConfig {
                flatten_separator: None,
                copy_acl: Some("preserve".to_string()),
                move_acl: Some("reinherit".to_string()),
                preserve_dir_timestamps: Some(true),
                parallel_transfers: None,
                verify_after_copy: None,
                verify_after_move: None,
                attention_flash_taskbar: None,
                attention_restore_minimized: None,
                paste_name_format: None,
                clipboard_history_size: None,
                unattended: Some(UnattendedPolicy::Skip.as_config_str().to_string()),
                timestamp_tolerance_secs: None,
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        };
        let policy = TransferPolicy::from_config(&config);

        assert_eq!(policy.copy_acl, AclAction::PreserveFromSource);
        assert_eq!(policy.move_acl, AclAction::ReinheritAtDest);
        assert!(policy.preserve_dir_timestamps);
        assert_eq!(policy.unattended, Some(UnattendedPolicy::Skip));
    }

    /// 一覧が載せた所在を、配置ごとに**どちらの欄へ写すか**（#1645 / #1479）。
    ///
    /// 3 つの配置が同じ材料（`FileItem::relative_dir`）から別々の欄を埋める。写す場所は
    /// [`FileOperationController::apply_placement`] の 1 か所なので、ここが表になる
    /// ——**通した先（ジョブ・FS）を見るテストは、写し先を取り違えても気付けない**。
    #[test]
    fn each_placement_writes_the_location_into_its_own_field() {
        use crate::domain::file_system::{RelativeLocation, TransferPlacement, TransferSource};

        let fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let items: Vec<super::operations::SelectionEntry> = vec![(
            PathBuf::from("C:\\proj\\src\\a\\x.rs"),
            "x.rs".to_string(),
            RelativeLocation::from_joined("src\\a", '\\'),
            // ファイル（#1984）。
            false,
        )];
        let placed = |placement| {
            let sources =
                TransferSource::all_from(vec![items[0].0.clone()], vec![items[0].1.clone()], &fs);
            FileOperationController::apply_placement(sources, &items, placement, '_').remove(0)
        };

        let flat = placed(TransferPlacement::Flat);
        assert!(
            flat.rel_dir.is_empty() && flat.dest_name.is_none(),
            "素の転送は所在を見ない"
        );

        let keep = placed(TransferPlacement::KeepFolders);
        assert_eq!(
            keep.rel_dir,
            vec!["src", "a"],
            "階層再現はサブフォルダーの列へ"
        );
        assert!(keep.dest_name.is_none(), "階層再現は名前を変えない");

        let flatten = placed(TransferPlacement::Flatten);
        assert_eq!(
            flatten.dest_name.as_deref(),
            Some("src_a_x.rs"),
            "集中複写は名前の頭へ"
        );
        assert!(
            flatten.rel_dir.is_empty(),
            "集中複写はサブフォルダーを切らない"
        );
        assert!(
            flatten.descend.is_none(),
            "ファイルには降下の指示を載せない（#1984）"
        );
    }

    /// 集中複写 / 集中移動の降下対象は、マークされた**フォルダーだけ**（#1984）。
    ///
    /// ファイルにまで降下の指示を載せると、`is_redundant_transfer` が「決して冗長でない」と
    /// 扱ってしまい、出所の親を宛先にした素の転送が門番を素通りする。逆に、どの配置でも
    /// 載らなければ配下全階層の集約自体が動かない。`KeepFolders`（階層再現）はフォルダーへも
    /// 載せてはいけない——階層再現と降下集約は同時に選べない別の配置。
    #[test]
    fn apply_placement_marks_only_directories_for_descent() {
        use crate::domain::file_system::{Descend, TransferPlacement, TransferSource};

        let fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let items: Vec<super::operations::SelectionEntry> = vec![
            (
                PathBuf::from("C:\\proj\\x.rs"),
                "x.rs".to_string(),
                None,
                false,
            ),
            (
                PathBuf::from("C:\\proj\\sub"),
                "sub".to_string(),
                None,
                true,
            ),
        ];
        let placed = |placement| {
            let sources = TransferSource::all_from(
                items.iter().map(|(p, ..)| p.clone()).collect(),
                items.iter().map(|(_, n, ..)| n.clone()).collect(),
                &fs,
            );
            FileOperationController::apply_placement(sources, &items, placement, '_')
        };

        for placement in [TransferPlacement::Flat, TransferPlacement::KeepFolders] {
            let sources = placed(placement);
            assert!(
                sources.iter().all(|s| s.descend.is_none()),
                "{placement:?}: フォルダーにも降下の指示を載せてはいけない"
            );
        }

        let flatten = placed(TransferPlacement::Flatten);
        assert_eq!(flatten[0].descend, None, "ファイルには降下の指示を載せない");
        assert_eq!(
            flatten[1].descend,
            Some(Descend::Flatten { separator: '_' }),
            "フォルダーには降下の指示を載せる"
        );
    }

    /// **完了一覧からの再試行も操作前の確認（#1484）を通る**（PR#1915 レビューの 2 つめの P2）。
    ///
    /// 再試行は無人モードだけを外して [`FileOperationController::submit_transfer_with_policy`]
    /// を直接呼ぶ。確認ゲートを薄い包み（`submit_transfer`）の側に置いていたときは、
    /// **`before_copy = true` を明示した利用者にも確認なしで再転送が始まっていた**。
    ///
    /// **通常の転送を通すテストではこの回帰を捕まえられない**——あちらは包みから入るので、
    /// ゲートがどちらに在っても通る。だから再試行が通る関数を直に叩く。
    ///
    /// 判定は「ダイアログが `false` を返した」ではなく**呼ばれた記録**で見る。モックの既定の
    /// 戻り値は `false` なので、投入されなかったことだけでは「出して断られた」と「そもそも
    /// 投入しなかった」を区別できない。
    ///
    /// 貼り付けの後始末（#873 / #874）が、操作前の確認を跨いで**答えのとおりに**解決される
    /// こと（#1957）。
    ///
    /// 確認へ回した時点で `JobId` は返らないので、呼び出し元が戻り値を見て分ける形だと
    /// **`None`＝投入できなかった**と読んでしまう。実体化した一時ディレクトリ（#874）で言えば
    /// **利用者が答える前に消える**——承諾した転送が出所を失う。切り取りの完了申告（#873）は
    /// 逆に、承諾したのに控えが積まれず、Explorer の切り取り表示が残る。
    ///
    /// **両方の答えを測る**。常に捨てる／常に控える退行は、片側だけ見ていても緑で通る。
    #[test]
    fn a_paste_follow_up_survives_the_confirmation_and_follows_the_answer() {
        use crate::domain::file_system::TransferSource;
        use crate::presentation::windows::window_state::file_operation_controller::PasteFollowUp;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;

        for (answer, kept) in [(false, false), (true, true)] {
            let (mut state, dialog_service, fs) = setup_test_state();
            dialog_service.push_confirm_result(answer);

            let config_store = Arc::new(RecordingConfigStore::new());
            {
                let mut config = config_store.0.lock().unwrap();
                config.confirmations = Some(crate::domain::config::ConfirmationsConfig {
                    before_copy: Some(true),
                    ..Default::default()
                });
            }
            state.services.config_repository = Some(config_store.clone());
            state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
                state.services.file_operation_notifier.clone(),
            ));

            // 実体化物に見立てた一時ディレクトリ。答えを聞く前に消えないことを見る。
            let temp_dir = std::env::temp_dir().join(format!("nextfiler-1957-{answer}"));
            std::fs::create_dir_all(&temp_dir).expect("一時ディレクトリを作れるべき");

            let dest = crate::domain::virtual_path::VirtualPath::from_physical(
                std::path::PathBuf::from("C:\\dest"),
            );
            let sources = vec![TransferSource {
                dest_name: None,
                descend: None,
                subtree: None,
                path: std::path::PathBuf::from("C:\\src\\a.txt"),
                name: "a.txt".to_string(),
                fs: fs.clone(),
                rel_dir: Vec::new(),
            }];

            crate::tests::modal_pump::with_modal_pump(&mut state, |s, w| {
                FileOperationController::submit_transfer(
                    s,
                    false,
                    sources,
                    dest,
                    fs.clone(),
                    w,
                    None,
                    Default::default(),
                    PasteFollowUp {
                        declare_move: None,
                        temp_dir: Some(temp_dir.clone()),
                    },
                )
            });

            assert_eq!(
                dialog_service.confirm_calls.lock().unwrap().len(),
                1,
                "操作前の確認が出ていない（前提が崩れている）: answer={answer}"
            );
            assert_eq!(
                temp_dir.exists(),
                kept,
                "承諾なら実体化物は残し、断ったら消す: answer={answer}"
            );
            assert_eq!(
                !state.ui.pending_paste_temp.is_empty(),
                kept,
                "承諾したときだけ完了時の掃除を控える: answer={answer}"
            );
            let _ = std::fs::remove_dir_all(&temp_dir);
        }
    }

    /// **投入まで行かなかった控えは、明示的に捨てなくても片付く**（PR#1963 レビュー P3）。
    ///
    /// `keep` を通らない経路は数え上げられない——投函が `PostMessageW` の失敗で落ちる、配送先が
    /// `state_of` を取れずに早期 return する、といった「要求ごと捨てられる」形があるため。
    /// 各所に `discard()` を置く形だとその一覧を人が保つことになるので、`Drop` へ寄せてある。
    ///
    /// ここでは**要求を作って落とすだけ**（呼び出し経路を一切通さない）で片付くことを見る。
    /// `keep` を通した側は
    /// [`a_paste_follow_up_survives_the_confirmation_and_follows_the_answer`] が測る。
    #[test]
    fn a_dropped_paste_follow_up_cleans_up_its_temp_dir() {
        use crate::presentation::windows::window_state::file_operation_controller::PasteFollowUp;

        let temp_dir = std::env::temp_dir().join("nextfiler-1963-drop");
        std::fs::create_dir_all(&temp_dir).expect("一時ディレクトリを作れるべき");

        drop(PasteFollowUp {
            declare_move: None,
            temp_dir: Some(temp_dir.clone()),
        });

        assert!(
            !temp_dir.exists(),
            "投入まで行かなかった実体化物が残っている"
        );
    }

    #[test]
    fn a_retry_from_the_report_still_asks_for_confirmation() {
        use crate::domain::file_system::TransferSource;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;

        let (mut state, dialog_service, fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        let config_store = Arc::new(RecordingConfigStore::new());
        {
            let mut config = config_store.0.lock().unwrap();
            config.confirmations = Some(crate::domain::config::ConfirmationsConfig {
                before_copy: Some(true),
                ..Default::default()
            });
        }
        state.services.config_repository = Some(config_store.clone());
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        let dest = crate::domain::virtual_path::VirtualPath::from_physical(
            std::path::PathBuf::from("C:\\dest"),
        );
        let sources = vec![TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            path: std::path::PathBuf::from("C:\\src\\a.txt"),
            name: "a.txt".to_string(),
            fs: fs.clone(),
            rel_dir: Vec::new(),
        }];
        // 再試行と同じ形——無人モードだけ外し、それ以外は設定どおり。
        let mut policy = transfer_policy(&state);
        policy.unattended = None;

        // 確認は `ModalDialogKind::TransferConfirm` の投函になった（#1957）ので、配送まで回す。
        // `window` はここでは使わない——足場が `HWND(null)` を渡す。
        let _ = window;
        crate::tests::modal_pump::with_modal_pump(&mut state, |s, w| {
            FileOperationController::submit_transfer_with_policy(
                s,
                false,
                sources,
                dest,
                fs.clone(),
                w,
                None,
                Default::default(),
                policy,
                PasteFollowUp::default(),
            )
        });

        assert_eq!(
            dialog_service.confirm_calls.lock().unwrap().len(),
            1,
            "再試行が操作前の確認を迂回している"
        );
        // **戻り値では見ない**（#1957）。確認を出す形になった以上、投函した時点で `None` が
        // 返るので、`is_none()` は「断られた」の証拠にならない。投入されたときだけ埋まる
        // 控え（#1904 の再試行用）が空であることで見る。
        assert!(
            state.ui.pending_transfer_report.is_empty(),
            "断られたのに転送が投入された"
        );
    }

    /// 設定の無い利用者は**全項目が現行挙動**。ここが片方でも倒れると、設定を触っていない
    /// 人の転送が権限を書き換えたり、確認なしで上書きしたりする。
    #[test]
    fn an_empty_config_keeps_every_current_behaviour() {
        let policy = TransferPolicy::from_config(&crate::domain::config::AppConfig::default());

        assert!(policy.copy_acl.is_noop());
        assert!(policy.move_acl.is_noop());
        assert!(!policy.preserve_dir_timestamps);
        assert_eq!(policy.unattended, None);
    }

    /// 解いた方針が [`TransferBehavior`] へそのまま渡る。`acl` だけは呼び出し側が決める
    /// （コピー / 移動 / Undo の戻し転送で違う）。
    ///
    /// [`TransferBehavior`]: crate::application::job_manager::TransferBehavior
    #[test]
    fn the_behaviour_carries_the_policy_and_the_given_acl() {
        use crate::domain::acl::AclAction;
        use crate::domain::config::{AppConfig, FileOperationsConfig};
        use crate::domain::job_ui::UnattendedPolicy;

        let config = AppConfig {
            file_operations: Some(FileOperationsConfig {
                flatten_separator: None,
                copy_acl: None,
                move_acl: None,
                preserve_dir_timestamps: Some(true),
                parallel_transfers: None,
                verify_after_copy: None,
                verify_after_move: None,
                attention_flash_taskbar: None,
                attention_restore_minimized: None,
                paste_name_format: None,
                clipboard_history_size: None,
                unattended: Some(UnattendedPolicy::KeepNewer.as_config_str().to_string()),
                timestamp_tolerance_secs: None,
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        };
        let behavior =
            TransferPolicy::from_config(&config).behavior(AclAction::PreserveFromSource, false);

        assert_eq!(behavior.acl, AclAction::PreserveFromSource);
        assert!(behavior.preserve_dir_timestamps);
        assert_eq!(behavior.unattended, Some(UnattendedPolicy::KeepNewer));
    }

    /// 更新日時の許容誤差（#1485）も設定 1 世代から解かれ、[`TransferBehavior`] まで届く。
    ///
    /// **既定でない値を置いて測る**——既定（2 秒）で測ると、`from_config` が設定を読まずに
    /// `Default::default()` を入れていても緑のまま通る。
    ///
    /// [`TransferBehavior`]: crate::application::job_manager::TransferBehavior
    #[test]
    fn the_behaviour_carries_the_timestamp_tolerance() {
        use crate::domain::acl::AclAction;
        use crate::domain::config::{AppConfig, FileOperationsConfig};
        use crate::domain::timestamp_tolerance::TimestampTolerance;

        let config = AppConfig {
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
                timestamp_tolerance_secs: Some(0),
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        };
        let policy = TransferPolicy::from_config(&config);
        assert_eq!(policy.timestamp_tolerance, TimestampTolerance::STRICT);
        assert_eq!(
            policy
                .behavior(AclAction::SystemDefault, false)
                .timestamp_tolerance,
            TimestampTolerance::STRICT
        );

        // セクションごと無い旧 config は既定の 2 秒。
        assert_eq!(
            TransferPolicy::from_config(&AppConfig::default()).timestamp_tolerance,
            TimestampTolerance::default()
        );
    }

    /// コピー後の検証（#1387）も設定 1 世代から解かれ、[`TransferBehavior`] まで届く。
    /// true / false の両方を見る——片方の値へ固定した実装は、もう片方で落ちる。
    ///
    /// [`TransferBehavior`]: crate::application::job_manager::TransferBehavior
    #[test]
    fn the_behaviour_carries_verify_after_copy() {
        use crate::domain::acl::AclAction;
        use crate::domain::config::{AppConfig, FileOperationsConfig};

        for value in [true, false] {
            let config = AppConfig {
                file_operations: Some(FileOperationsConfig {
                    verify_after_copy: Some(value),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let policy = TransferPolicy::from_config(&config);
            assert_eq!(policy.verify, value);
            assert_eq!(
                policy.behavior(AclAction::SystemDefault, false).verify,
                value
            );
        }

        // セクションごと無い旧 config は検証しない。
        assert!(!TransferPolicy::from_config(&AppConfig::default()).verify);
    }

    /// 移動前の検証（#2621）も設定 1 世代から解かれ、移動の [`TransferBehavior`] まで届く。
    /// コピー側の設定とは混ざらない——片方だけを立てて、もう片方の向きでは運ばれないことを見る。
    ///
    /// [`TransferBehavior`]: crate::application::job_manager::TransferBehavior
    #[test]
    fn the_behaviour_carries_verify_after_move() {
        use crate::domain::acl::AclAction;
        use crate::domain::config::{AppConfig, FileOperationsConfig};

        for value in [true, false] {
            let config = AppConfig {
                file_operations: Some(FileOperationsConfig {
                    verify_after_move: Some(value),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let policy = TransferPolicy::from_config(&config);
            assert_eq!(policy.verify_move, value);
            assert_eq!(
                policy.behavior(AclAction::SystemDefault, true).verify,
                value
            );
            // コピーの向きでは、移動側の設定は運ばれない。
            assert!(!policy.behavior(AclAction::SystemDefault, false).verify);
        }

        // 逆に、コピー側だけ立てても移動の向きには運ばれない。
        let config = AppConfig {
            file_operations: Some(FileOperationsConfig {
                verify_after_copy: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let policy = TransferPolicy::from_config(&config);
        assert!(policy.behavior(AclAction::SystemDefault, false).verify);
        assert!(!policy.behavior(AclAction::SystemDefault, true).verify);

        // セクションごと無い旧 config は検証しない。
        assert!(!TransferPolicy::from_config(&AppConfig::default()).verify_move);
    }

    #[test]
    fn test_handle_toggle_registered_folder_remove() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        // 事前に C:\ を canonical URL 形式で登録しておく
        state
            .services
            .registered_folder_manager
            .add("file:///C:/".to_string());
        assert_eq!(state.services.registered_folder_manager.get().len(), 1);

        // 再度 Q キーで登録解除
        FileOperationController::handle_toggle_registered_folder(&mut state, window);

        assert!(state.services.registered_folder_manager.get().is_empty());
    }

    // ─── 完了通知の振り分け（#1098）─────────────────────────────────────────
    // `run_job` は全ジョブについて必ず `notify_complete` を呼ぶため、結果を専用の `AppMessage`
    // で運ぶジョブにも `FileOpComplete` が届く。これを汎用完了経路へ通すと、完了ごとに全ペイン
    // 再列挙が走り、背景ソート（#540）の目的——重いソートを UI スレッドから外す——を相殺する。

    /// 完了通知が汎用経路（processing カウント減算 ＋ 全ペイン再列挙）へ入ったかを、
    /// `CompletionRoute` の宣言どおりに振り分けているかで確かめる。
    ///
    /// 再列挙が走ったかは `in_flight_listing`（`request_list_directory` の投入時に**同期で**
    /// 入る）で見る。`Dedicated` 側だけを見ても、モックが何もしないせいで通ってしまうため
    /// `Generic` 側を対照に置く（#1049 の教訓）。
    #[test]
    fn completion_routing_keeps_dedicated_results_off_the_generic_path() {
        struct Case {
            op_type: usize,
            /// processing カウントを減算するか（＝汎用完了経路に載るか）。
            counts: bool,
            /// 全ペイン再列挙が走るか。**`counts` とは独立**——`GenericNoRefresh`（#643）は
            /// 進捗もカウントも使うが、何も変えないので再列挙だけしない。1 つの真偽値に
            /// 束ねていると、この区別が付かないまま素通りする。
            relists: bool,
            why: &'static str,
        }
        let cases = &[
            Case {
                op_type: crate::application::job_manager::file_op::SORT,
                counts: false,
                relists: false,
                why: "背景ソートの結果は SortDone が運ぶ。完了で再列挙してはいけない（#1098）",
            },
            Case {
                op_type: crate::application::job_manager::file_op::LIST_DIR,
                counts: false,
                relists: false,
                why: "列挙の結果は ListDirComplete が運ぶ。再列挙すると無限ループになる",
            },
            Case {
                op_type: crate::application::job_manager::file_op::CREATE_DIR,
                counts: true,
                relists: true,
                why: "書き込み系はツリー/一覧が変わるので汎用経路で再列挙する（対照）",
            },
            Case {
                op_type: crate::application::job_manager::file_op::APPLY_VIEW_PROPS,
                counts: true,
                relists: true,
                why: "サブツリー適用は Concurrent レーンでも汎用経路に載せるのが意図（対照）",
            },
            Case {
                op_type: crate::application::job_manager::file_op::HASH_FILES,
                counts: true,
                relists: false,
                why: "ハッシュ計算は進捗・キャンセルを使うが何も変えない。再列挙は選択状態を揺らし、                      クラウドでは無駄な一覧 API を叩くだけ（#643 レビュー P2）",
            },
        ];

        for Case {
            op_type,
            counts,
            relists,
            why,
        } in cases
        {
            let (mut state, _dialog_service, _fs) = setup_test_state();
            let window = HWND(std::ptr::null_mut());
            state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
                state.services.file_operation_notifier.clone(),
            ));
            // 同時進行のファイル操作が 2 件ある状態にしておく（過剰減算を検出するため）。
            state.ui.processing_tasks_count = 2;

            FileOperationController::handle_file_op_complete(
                &mut state,
                window,
                CompletePayload {
                    subjects: None,
                    job_id: crate::application::job_manager::JobId::from_raw(1),
                    op_type: *op_type,
                    result: Ok(()),
                    transfer_undo: None,
                    transfer_report: None,
                },
            );

            let relisted = state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some();
            assert_eq!(relisted, *relists, "全ペイン再列挙: {why}");
            assert_eq!(
                state.ui.processing_tasks_count,
                if *counts { 1 } else { 2 },
                "処理中件数: {why}"
            );
        }
    }

    /// **投入の合流点が、完了時アクション（#1460）の台帳へこの窓を「処理中」と書くこと。**
    ///
    /// こちらが抜けると危ない側に倒れる——カウントダウン中に新しいコピーを始めても台帳は
    /// 落ち着いたままで、そのコピーの書き込み中に電源を落とす。
    #[test]
    fn submission_marks_the_window_busy_for_the_finish_action() {
        use crate::presentation::windows::finish_action;

        finish_action::reset_for_test();
        let (mut state, _dialog_service, _fs) = setup_test_state();
        state.ui.main_window = Some(HWND(0x1467 as *mut _));
        finish_action::sync_window(&state);
        assert!(finish_action::all_idle(), "前提: 何も走っていない");

        FileOperationController::record_job_submission(
            &mut state,
            crate::application::job_manager::JobId::from_raw(1),
            None,
        );
        assert!(!finish_action::all_idle(), "投入しても処理中にならない");
        finish_action::reset_for_test();
    }

    /// 完了の合流点が、完了時アクション（#1460）の台帳へこの窓の「処理中」を書き戻す。
    ///
    /// 書き戻しが抜けると、全窓のジョブが終わっても台帳は処理中のままで、予約した
    /// シャットダウンが永久に起きない（逆に投入側が抜けると、走っている最中に起きる）。
    #[test]
    fn completion_updates_the_finish_action_ledger() {
        use crate::presentation::windows::finish_action;

        finish_action::reset_for_test();
        let (mut state, _dialog_service, _fs) = setup_test_state();
        state.ui.main_window = Some(HWND(0x1462 as *mut _));
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        state.ui.processing_tasks_count = 2;
        finish_action::sync_window(&state);
        assert!(!finish_action::all_idle());

        let complete = |state: &mut WindowState, raw: u64| {
            FileOperationController::handle_file_op_complete(
                state,
                HWND(std::ptr::null_mut()),
                CompletePayload {
                    subjects: None,
                    job_id: crate::application::job_manager::JobId::from_raw(raw),
                    op_type: crate::application::job_manager::file_op::COPY_ITEMS,
                    result: Ok(()),
                    transfer_undo: None,
                    transfer_report: None,
                },
            );
        };
        complete(&mut state, 1);
        assert!(!finish_action::all_idle(), "まだ 1 本走っている");
        complete(&mut state, 2);
        assert!(finish_action::all_idle(), "最後の 1 本が終わった");
        finish_action::reset_for_test();
    }

    // ================================================================
    // スプリング遷移（#902）のドラッグソース凍結
    // ================================================================

    /// 凍結したソースのパス列（凍結できていなければ空）。
    fn frozen_paths(
        frozen: &crate::presentation::windows::window_state::state::FrozenDragSource,
    ) -> Vec<PathBuf> {
        frozen
            .sources
            .as_ref()
            .map(|s| s.iter().map(|i| i.path.clone()).collect())
            .unwrap_or_default()
    }

    /// ペイン 0 を「カレント `current` / 選択 1 件 `(name, path)`」の状態にする。
    /// スプリング遷移の前後を作り分けるために使う。
    fn set_pane0(state: &mut WindowState, current: &str, name: &str, path: &str) {
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(current)));
        pane.active_tab_mut().list_view = Some(single_selected_lv(name, path));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    }

    /// 凍結はスプリング遷移**前**の選択を捉え、遷移で一覧が作り直されても影響を受けない。
    /// 凍結が無いと、ドロップ時には遷移後の一覧の選択がソースになってしまう。
    #[test]
    fn frozen_drag_source_survives_the_listing_replacement() {
        let (mut state, _dialog, _fs) = setup_test_state();
        set_pane0(&mut state, r"C:\src", "a.txt", r"C:\src\a.txt");

        FileOperationController::freeze_drag_source(&mut state);

        // スプリング遷移で一覧・選択が作り直された状況を作る。
        set_pane0(&mut state, r"C:\dst", "b.txt", r"C:\dst\b.txt");

        let frozen = state
            .ui
            .frozen_drag_source
            .as_ref()
            .expect("凍結されている");
        assert_eq!(
            frozen_paths(frozen),
            vec![PathBuf::from(r"C:\src\a.txt")],
            "遷移前の選択を保持する"
        );
        assert!(!frozen.contains_root, "通常のファイルはルートでない");
        // 生の選択は遷移後のものに変わっている（＝凍結が効いていなければ別物を掴む）。
        assert_eq!(
            FileOperationController::get_selected_items(&state),
            vec![(PathBuf::from(r"C:\dst\b.txt"), "b.txt".to_string())],
        );
    }

    /// 凍結は 1 ドラッグにつき 1 回。連続スプリングで遷移**後**の選択に上書きされない。
    #[test]
    fn freeze_drag_source_is_idempotent_within_one_drag() {
        let (mut state, _dialog, _fs) = setup_test_state();
        set_pane0(&mut state, r"C:\src", "a.txt", r"C:\src\a.txt");
        FileOperationController::freeze_drag_source(&mut state);

        // 2 段目のスプリング。遷移後の選択で上書きしてはいけない。
        set_pane0(&mut state, r"C:\dst", "b.txt", r"C:\dst\b.txt");
        FileOperationController::freeze_drag_source(&mut state);

        assert_eq!(
            frozen_paths(state.ui.frozen_drag_source.as_ref().unwrap()),
            vec![PathBuf::from(r"C:\src\a.txt")],
            "最初の凍結が残る"
        );
    }

    /// ドラッグ開始時のクリアが凍結をドラッグ境界で断ち切る（唯一の解放規約）。
    #[test]
    fn clear_drag_source_drops_the_freeze() {
        let (mut state, _dialog, _fs) = setup_test_state();
        set_pane0(&mut state, r"C:\src", "a.txt", r"C:\src\a.txt");
        FileOperationController::freeze_drag_source(&mut state);
        assert!(state.ui.frozen_drag_source.is_some());

        FileOperationController::clear_drag_source(&mut state);
        assert!(
            state.ui.frozen_drag_source.is_none(),
            "次のドラッグへ持ち越さない"
        );
    }

    /// 選択が空なら凍結しない。空の凍結を作ると、以後のドロップが「ソース無し」で黙って
    /// 何もしなくなる（生の選択を読めば拾えたはずのものを取りこぼす）。
    #[test]
    fn freeze_drag_source_ignores_empty_selection() {
        let (mut state, _dialog, _fs) = setup_test_state();
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view =
            Some(Box::new(crate::tests::mocks::ui_mock::MockListView::new()));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        FileOperationController::freeze_drag_source(&mut state);
        assert!(state.ui.frozen_drag_source.is_none());
    }

    /// 可否判定（カーソル表示）も凍結を読む。読まないと「カーソルは不可を出しているのに投入は
    /// 通る」／その逆、という食い違いが起きる。
    ///
    /// 遷移後の一覧の選択は宛先と親が一致するので `Redundant`＝不可。凍結された遷移前の選択は
    /// 宛先と親が違うので投入可。この差でどちらを読んだかが一意に分かる。
    #[test]
    fn drop_effect_at_uses_the_frozen_source() {
        let (mut state, _dialog, _fs) = setup_test_state();
        set_pane0(&mut state, r"C:\src", "a.txt", r"C:\src\a.txt");
        FileOperationController::freeze_drag_source(&mut state);
        set_pane0(&mut state, r"C:\dst", "b.txt", r"C:\dst\b.txt");

        // MockListView の handle は全て NULL なので、宛先はペイン 0（＝カレント C:\dst）に解決する。
        let target = crate::presentation::components::specs::DropDestination::View {
            view: HWND(std::ptr::null_mut()),
            x: 0,
            y: 0,
        };
        assert_eq!(
            FileOperationController::drop_effect_at(&mut state, target, false, false),
            Some(crate::presentation::components::specs::DropEffectKind::Move),
            "凍結された遷移前の選択が宛先へ移動できる"
        );

        // 凍結を捨てると生の選択を読み、宛先と同じ親なので Redundant＝不可になる。
        FileOperationController::clear_drag_source(&mut state);
        assert_eq!(
            FileOperationController::drop_effect_at(&mut state, target, false, false),
            None,
            "凍結が無ければ遷移後の選択を読む（＝本 Issue で塞いだ穴）"
        );
    }

    // ================================================================
    // ドロップ説明の宛先ラベル（#2745）
    // ================================================================

    /// ペイン 0 の帯を `MockTabControl` にして、タブを 2 枚（`C:\a` = "前面タブ" を表示中、
    /// `C:\b` = "背面タブ"）にする。
    fn pane0_with_two_captioned_tabs(state: &mut WindowState) {
        use crate::presentation::components::specs::TabControlOperation;
        let mut tc = crate::tests::mocks::ui_mock::MockTabControl::new();
        tc.insert_tab(0, "前面タブ", None);
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\a")));
        pane.tab_control = Some(Box::new(tc));
        pane.add_tab(VirtualPath::from_physical(PathBuf::from(r"C:\b")));
        pane.tab_control
            .as_mut()
            .unwrap()
            .set_item_text(1, "背面タブ");
    }

    fn null_view_at(x: i32, y: i32) -> crate::presentation::components::specs::DropDestination {
        crate::presentation::components::specs::DropDestination::View {
            view: HWND(std::ptr::null_mut()),
            x,
            y,
        }
    }

    /// タブへのドロップは**そのタブの**見出しを出す。
    ///
    /// **落ちる条件**: アクティブタブの名前（"前面タブ"）や現在地を出す実装。
    #[test]
    fn drop_label_for_a_tab_is_that_tabs_caption() {
        use crate::presentation::components::specs::{DropDestination, DropLabel};
        let (mut state, _dialog, _fs) = setup_test_state();
        pane0_with_two_captioned_tabs(&mut state);

        let label = FileOperationController::drop_label_at(
            &mut state,
            DropDestination::Tab {
                pane_index: 0,
                tab_index: 1,
            },
        );

        assert_eq!(label, Some(DropLabel::Into("背面タブ".to_string())));
    }

    /// 一覧の余白はそのペインのアクティブタブの見出し。
    ///
    /// フォルダー行の名前を返す枝は、`MockListView` が `folder_index_at` を実装しておらず
    /// （常に `None`）、ここでは組み立てられない。
    ///
    /// **落ちる条件**: 余白で背面タブの名前やパスを出す実装。
    #[test]
    fn drop_label_for_list_blank_is_the_current_folder() {
        use crate::presentation::components::specs::DropLabel;
        let (mut state, _dialog, _fs) = setup_test_state();
        pane0_with_two_captioned_tabs(&mut state);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(Box::new(crate::tests::mocks::ui_mock::MockListView::new()));

        let label = FileOperationController::drop_label_at(&mut state, null_view_at(0, 0));

        assert_eq!(label, Some(DropLabel::Into("前面タブ".to_string())));
    }

    /// タブバーが無いときは、パスだけから作った末尾名になる（FS の表示名は引かない）。
    ///
    /// **落ちる条件**: 見出しが取れないときに空文字やフルパスを返す実装。
    #[test]
    fn drop_label_falls_back_to_the_path_without_a_tab_bar() {
        use crate::presentation::components::specs::DropLabel;
        let (mut state, _dialog, _fs) = setup_test_state();
        set_pane0(
            &mut state,
            r"C:\work\project",
            "a.txt",
            r"C:\work\project\a.txt",
        );
        assert!(state.ui.pane_manager.panes[0].tab_control.is_none());

        let label = FileOperationController::drop_label_at(&mut state, null_view_at(0, 0));

        assert_eq!(label, Some(DropLabel::Into("project".to_string())));
    }

    /// 列挙中のタブは、更新前の帯の見出しではなく現在地（＝宛先）から名前を作る。
    ///
    /// 見出しは列挙完了まで古いまま、現在地は最初のバッチで進む。
    ///
    /// **落ちる条件**: 列挙中でも `caption`（"前面タブ"）を返す実装。
    #[test]
    fn drop_label_ignores_a_stale_caption_while_listing() {
        use crate::application::job_manager::JobId;
        use crate::presentation::components::specs::{DropDestination, DropLabel};
        let (mut state, _dialog, _fs) = setup_test_state();
        pane0_with_two_captioned_tabs(&mut state);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(Box::new(crate::tests::mocks::ui_mock::MockListView::new()));
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\new")));
        pane.active_tab_mut().in_flight_listing = Some(JobId::from_raw(1));

        assert_eq!(
            FileOperationController::drop_label_at(&mut state, null_view_at(0, 0)),
            Some(DropLabel::Into("new".to_string())),
            "一覧の余白"
        );

        // 背面タブ（Tab 宛先）にも同じ規則が効く。
        let back = &mut state.ui.pane_manager.panes[0].tabs[1];
        back.in_flight_listing = Some(JobId::from_raw(2));
        assert_eq!(
            FileOperationController::drop_label_at(
                &mut state,
                DropDestination::Tab {
                    pane_index: 0,
                    tab_index: 1,
                },
            ),
            Some(DropLabel::Into("b".to_string())),
            "背面タブ"
        );
    }

    /// 一覧のフォルダー行へのドロップは、その行の名前。
    ///
    /// **落ちる条件**: 行に当たっていてもタブの見出しを返す実装。
    #[test]
    fn drop_label_for_a_folder_row_is_the_row_name() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::DropLabel;
        let (mut state, _dialog, _fs) = setup_test_state();
        pane0_with_two_captioned_tabs(&mut state);
        let lv = crate::tests::mocks::ui_mock::MockListView::new();
        lv.model_items.lock().unwrap().push(FileItem::new(
            "dstA".to_string(),
            PathBuf::from(r"C:\a\dstA"),
            FileType::Directory,
            0,
            None,
            0,
        ));
        *lv.folder_hit.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));

        let label = FileOperationController::drop_label_at(&mut state, null_view_at(0, 0));

        assert_eq!(label, Some(DropLabel::Into("dstA".to_string())));
    }

    /// フォルダーバーのボタンは登録フォルダーの表示名。世代が違えば宛先なし。
    ///
    /// **落ちる条件**: 表示名でなくパス末尾名を返す実装、古い世代を通す実装。
    #[test]
    fn drop_label_for_a_registered_folder_is_its_label() {
        use crate::presentation::components::specs::{DropDestination, DropLabel};
        let (mut state, _dialog, _fs) = setup_test_state();
        state
            .services
            .registered_folder_manager
            .add_with_label(r"C:\dst".to_string(), Some("お気に入り".to_string()));
        let (generation, _) = state.services.registered_folder_manager.snapshot();

        assert_eq!(
            FileOperationController::drop_label_at(
                &mut state,
                DropDestination::RegisteredFolder {
                    index: 0,
                    generation,
                },
            ),
            Some(DropLabel::Into("お気に入り".to_string()))
        );
        assert_eq!(
            FileOperationController::drop_label_at(
                &mut state,
                DropDestination::RegisteredFolder {
                    index: 0,
                    generation: generation + 1,
                },
            ),
            None,
            "世代違いは宛先にしない"
        );
    }

    /// 実体を持たない合成ビュー（検索結果）の余白には宛先が無い。
    ///
    /// **落ちる条件**: `resolve_drop_target` を通さず現在地から名前を作る実装。
    #[test]
    fn drop_label_without_a_destination_is_none() {
        use crate::domain::virtual_path::SearchQuery;
        let (mut state, _dialog, _fs) = setup_test_state();
        set_pane0(&mut state, r"C:\src", "a.txt", r"C:\src\a.txt");
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Search {
                base: Box::new(VirtualPath::from_physical(PathBuf::from(r"C:\src"))),
                query: Box::new(SearchQuery::new("x")),
            });

        assert_eq!(
            FileOperationController::drop_label_at(&mut state, null_view_at(0, 0)),
            None
        );
    }

    /// ツリーのタグノードへのドロップは、タグ名つきの付与。
    ///
    /// **落ちる条件**: `Into(..)`（転送先として名前を出す）になる実装。
    #[test]
    fn drop_label_for_a_tag_node_assigns_that_tag() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::{DropLabel, TreeViewOperation};
        use crate::tests::mocks::MockTreeView;

        let (mut state, _dialog, _fs) = setup_test_state();
        let tv = MockTreeView::new(vec![FileItem::new(
            "仕事".to_string(),
            PathBuf::from("tag://work"),
            FileType::Directory,
            0,
            None,
            0,
        )]);
        let node = tv.root_nodes()[0];
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(node, VirtualPath::TagQuery { id: "work".into() });

        // モックのツリーは 1 行 = 2 単位で、y = 0 が先頭行。
        let label = FileOperationController::drop_label_at(&mut state, null_view_at(0, 0));

        assert_eq!(label, Some(DropLabel::AssignTag("仕事".to_string())));
    }

    /// 武装したピンを同じセクションの別のピン行へ運ぶと、名前を持たない並べ替え。
    ///
    /// **落ちる条件**: `Into(..)` になる実装（並べ替えのつもりが実フォルダーの移動に見える）。
    #[test]
    fn drop_label_for_a_pinned_row_is_reorder() {
        use crate::application::pinned_folder_manager::PinnedFolderManager;
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::{DropLabel, TreeViewOperation};
        use crate::presentation::windows::window_state::state::PinnedDragSource;
        use crate::tests::mocks::MockTreeView;

        let dir = |path: &str, name: &str| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(path),
                FileType::Directory,
                0,
                None,
                0,
            )
        };
        let (mut state, _dialog, _fs) = setup_test_state();
        let pinned_root = crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        let tv = MockTreeView::new(vec![dir(pinned_root, "ピン留め")]);
        let section = tv.root_nodes()[0];
        tv.expand_node(section);
        let kids = TreeViewOperation::set_children(
            &tv,
            section,
            vec![dir(r"C:\p1", "p1"), dir(r"C:\p2", "p2")],
        );
        let view = tv.get_handle();
        state.ui.tree_view_state.view = Some(Box::new(tv));
        let item_map = &mut state.ui.tree_view_state.item_map;
        item_map.insert(section, VirtualPath::Physical(PathBuf::from(pinned_root)));
        item_map.insert(kids[0], VirtualPath::from_physical(PathBuf::from(r"C:\p1")));
        item_map.insert(kids[1], VirtualPath::from_physical(PathBuf::from(r"C:\p2")));

        let mgr = Arc::new(PinnedFolderManager::new());
        let urls: Vec<String> = [r"C:\p1", r"C:\p2"]
            .iter()
            .map(|p| VirtualPath::from_physical(PathBuf::from(p)).to_canonical_url())
            .collect();
        mgr.load_state(&urls);
        state.services.cloud_fs.set_pinned_folder_manager(mgr);
        state.ui.pinned_drag_source = Some(PinnedDragSource {
            view,
            url: urls[0].clone(),
        });

        // 行: 0 = セクション見出し, 1 = p1, 2 = p2（1 行 = 2 単位）。p2 の行へ運ぶ。
        let label = FileOperationController::drop_label_at(&mut state, null_view_at(0, 4));

        assert_eq!(label, Some(DropLabel::Reorder));
    }

    /// 進捗ダイアログの操作ラベルは動詞だけ（#2018）。対象の要約（`target`）は
    /// 高さ 20px の単一行 STATIC に収まらないため、`build_operation_label` は
    /// `pending_op_labels` から `operation` だけを取り出す。
    ///
    /// **落ちる条件**: 対象の要約を進捗ダイアログへ流してしまう実装。
    #[test]
    fn the_progress_dialog_label_shows_the_verb_without_the_target() {
        crate::tests::i18n::init_i18n();
        let (mut state, _dialog, _fs) = setup_test_state();
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.pending_op_labels.insert(
            job_id,
            crate::presentation::windows::window_state::OpLabel::new(crate::fl!(
                "progress-operation-copy"
            ))
            .with_target("report.txt ほか 3 件 → D:\\backup".to_string()),
        );

        let label = FileOperationController::build_operation_label(&state, job_id);

        assert!(
            !label.contains("D:\\backup") && !label.contains("report.txt"),
            "進捗ダイアログの操作ラベルに対象の要約が混ざってはいけない: {label:?}"
        );
        assert_eq!(
            label,
            crate::fl!("progress-operation-copy"),
            "残り件数が無ければ動詞そのものになる"
        );
    }

    // ================================================================
    // 「残り N 件」は Exclusive レーンの順番待ちだけを数える（#2022）
    // ================================================================

    fn descriptor(
        raw_id: u64,
        lane: crate::application::job_manager::JobLane,
        status: crate::application::job_manager::JobStatus,
    ) -> crate::application::job_manager::JobDescriptor {
        crate::application::job_manager::JobDescriptor {
            id: crate::application::job_manager::JobId::from_raw(raw_id),
            status,
            lane,
            op_type: crate::application::job_manager::file_op::COPY_ITEMS,
            submitted_at: std::time::SystemTime::UNIX_EPOCH,
            cancel_requested: false,
        }
    }

    /// Issue の再現そのもの: コピー（Exclusive・実行中）の最中に始めた検証（Concurrent・
    /// 実行中）は順番待ちではないので「残り」に入らない。
    ///
    /// **落ちる条件**: レーンを見ずに「自分以外の未完了ジョブ」を数える実装
    /// （旧 `processing_tasks_count - 1` と同じ間違い）。
    #[test]
    fn queued_exclusive_count_ignores_running_concurrent_jobs() {
        use crate::application::job_manager::{JobLane, JobStatus};
        let jobs = vec![
            descriptor(1, JobLane::Exclusive, JobStatus::Running),
            descriptor(2, JobLane::Concurrent, JobStatus::Running),
        ];
        assert_eq!(
            FileOperationController::queued_exclusive_count(&jobs),
            0,
            "並行して走っている検証は順番待ちではない"
        );
    }

    /// 投入直後のスナップショット: `submit()` は Concurrent ジョブも `Queued` で registry に
    /// 入れ、spawn したスレッドが走り出してから `Running` にする。ラベルの更新はその
    /// `submit()` と同期で走るので、この瞬間の記述子で数えても Concurrent は入ってはいけない。
    ///
    /// **落ちる条件**: `status == Queued` だけで絞る実装。投入の瞬間に「（残り 1 件）」が付き、
    /// 次の投入か完了まで消えない。
    #[test]
    fn queued_exclusive_count_ignores_a_concurrent_job_still_marked_queued() {
        use crate::application::job_manager::{JobLane, JobStatus};
        let jobs = vec![
            descriptor(1, JobLane::Exclusive, JobStatus::Running),
            descriptor(2, JobLane::Concurrent, JobStatus::Queued),
        ];
        assert_eq!(
            FileOperationController::queued_exclusive_count(&jobs),
            0,
            "Concurrent は `Queued` に見える瞬間があっても順番待ちではない"
        );
    }

    /// レーンが空いているときに投入した Exclusive ジョブは、ラベルを組む瞬間まだ `Queued`
    /// だが順番待ちではない（ワーカーがこれから取り出す）。検証（Concurrent）のダイアログが
    /// 表示中にコピーを投入する、PR レビューで指摘された経路。
    ///
    /// **落ちる条件**: `Exclusive && Queued` をそのまま数える実装。検証ダイアログに
    /// 「（残り 1 件）」が付き、次の投入か完了まで消えない。
    #[test]
    fn queued_exclusive_count_does_not_count_the_head_job_when_the_lane_is_idle() {
        use crate::application::job_manager::{JobLane, JobStatus};
        let jobs = vec![
            descriptor(1, JobLane::Concurrent, JobStatus::Running),
            descriptor(2, JobLane::Exclusive, JobStatus::Queued),
        ];
        assert_eq!(
            FileOperationController::queued_exclusive_count(&jobs),
            0,
            "Exclusive に実行中が無ければ先頭の待機ジョブはこれから走る＝順番待ちではない"
        );
        let jobs = vec![
            descriptor(1, JobLane::Concurrent, JobStatus::Running),
            descriptor(2, JobLane::Exclusive, JobStatus::Queued),
            descriptor(3, JobLane::Exclusive, JobStatus::Queued),
        ];
        assert_eq!(
            FileOperationController::queued_exclusive_count(&jobs),
            1,
            "先頭がこれから走るなら、その後ろの 1 件だけが順番待ち"
        );
    }

    /// 対照: Exclusive レーンで実際に順番待ちしているジョブは全部数える（表示中の自ジョブは
    /// `Running` なので自然に除かれ、レーンが塞がっているので先頭の差し引きも起きない）。
    ///
    /// **落ちる条件**: 絞り込みが強すぎて本物の待ち行列まで落とす実装、または自ジョブを
    /// 引き算し直して 1 少なく出す実装。
    #[test]
    fn queued_exclusive_count_counts_exclusive_jobs_waiting_in_line() {
        use crate::application::job_manager::{JobLane, JobStatus};
        let jobs = vec![
            descriptor(1, JobLane::Exclusive, JobStatus::Running),
            descriptor(2, JobLane::Exclusive, JobStatus::Queued),
            descriptor(3, JobLane::Exclusive, JobStatus::Queued),
            descriptor(4, JobLane::Concurrent, JobStatus::Running),
        ];
        assert_eq!(
            FileOperationController::queued_exclusive_count(&jobs),
            2,
            "順番待ちの 2 件だけ。実行中の自ジョブと並行ジョブは入らない"
        );
    }

    /// 残り件数の出所は `JobManager` の registry であって `processing_tasks_count` ではない。
    /// registry が空（ジョブ 0 件）なら、処理中カウントが幾つでもサフィックスは付かない。
    ///
    /// **落ちる条件**: `processing_tasks_count - 1` を残す（または併用する）実装。
    /// 処理中 3 件なら「（残り 2 件）」が付いて赤くなる。
    #[test]
    fn the_remaining_count_comes_from_the_job_manager_not_the_processing_count() {
        crate::tests::i18n::init_i18n();
        let (mut state, _dialog, _fs) = setup_test_state();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.pending_op_labels.insert(
            job_id,
            crate::presentation::windows::window_state::OpLabel::new(crate::fl!(
                "progress-operation-copy"
            )),
        );
        state.ui.processing_tasks_count = 3;

        let label = FileOperationController::build_operation_label(&state, job_id);

        assert_eq!(
            label,
            crate::fl!("progress-operation-copy"),
            "registry に待機ジョブが無ければ、処理中カウントが幾つでも残り件数は付かない"
        );
    }

    // ================================================================
    // 進捗ダイアログはジョブごとに 1 枚（#2021）
    // ================================================================

    /// Concurrent と Exclusive が同時に走ると、後から来た側の進捗は以前は早期 return で
    /// 捨てられ、ダイアログが 1 枚のまま増えなかった。
    ///
    /// **落ちる条件**: 「表示中ダイアログと違う JobId の進捗は無視する」早期 return が残って
    /// いる実装。job2 の `Created` が記録されず、`progress_dialogs.len()` が 1 のままになる。
    #[test]
    fn progress_for_a_second_job_opens_its_own_dialog_instead_of_being_dropped() {
        let (mut state, dialog, _fs) = setup_test_state();
        let job1 = crate::application::job_manager::JobId::from_raw(1);
        let job2 = crate::application::job_manager::JobId::from_raw(2);
        let window = HWND(std::ptr::null_mut());

        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job1, 10, 0),
        );
        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job2, 20, 0),
        );

        assert_eq!(
            state.ui.progress_dialogs.len(),
            2,
            "ジョブごとに 1 枚開くので 2 枚になっているはず"
        );
        let created: Vec<_> = dialog
            .progress_events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, ProgressEvent::Created { .. }))
            .cloned()
            .collect();
        assert_eq!(
            created,
            vec![
                ProgressEvent::Created {
                    job_id: job1,
                    slot: 0
                },
                ProgressEvent::Created {
                    job_id: job2,
                    slot: 1
                },
            ],
            "早期 return が残っていれば job2 の Created が記録されない"
        );
    }

    /// 進捗は自分の `JobId` の窓へだけ届く。
    ///
    /// **落ちる条件**: 単一のダイアログ（または誤った振り分け）へ全ジョブの進捗をまとめて
    /// 流す実装。job1 の窓にも job2 の `processed_items: 7` が記録されてしまう。
    #[test]
    fn progress_is_routed_to_the_dialog_of_its_own_job() {
        let (mut state, dialog, _fs) = setup_test_state();
        let job1 = crate::application::job_manager::JobId::from_raw(1);
        let job2 = crate::application::job_manager::JobId::from_raw(2);
        let window = HWND(std::ptr::null_mut());

        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job1, 10, 0),
        );
        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job2, 20, 0),
        );
        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job2, 20, 7),
        );

        let events = dialog.progress_events.lock().unwrap();
        assert!(
            events.contains(&ProgressEvent::Progress {
                job_id: job2,
                processed_items: 7
            }),
            "job2 自身の窓へ進捗が届いているはず: {events:?}"
        );
        assert!(
            !events.contains(&ProgressEvent::Progress {
                job_id: job1,
                processed_items: 7
            }),
            "job2 の進捗が job1 の窓に混ざってはいけない: {events:?}"
        );
    }

    /// 1 つのジョブの完了は自分のダイアログだけを閉じ、残っているダイアログは
    /// ラベルを更新する（残り件数が減った可能性があるため）。
    ///
    /// **落ちる条件**: 完了したジョブと無関係に全ダイアログを閉じる実装、または閉じた後に
    /// 残りのダイアログのラベルを更新し忘れる実装。
    #[test]
    fn completing_one_job_closes_only_its_own_dialog_and_relabels_the_rest() {
        let (mut state, dialog, _fs) = setup_test_state();
        let job1 = crate::application::job_manager::JobId::from_raw(1);
        let job2 = crate::application::job_manager::JobId::from_raw(2);
        let window = HWND(std::ptr::null_mut());

        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job1, 10, 0),
        );
        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job2, 20, 0),
        );
        dialog.progress_events.lock().unwrap().clear();

        FileOperationController::handle_file_op_complete(
            &mut state,
            window,
            CompletePayload {
                subjects: None,
                job_id: job1,
                op_type: crate::application::job_manager::file_op::COPY_ITEMS,
                result: Ok(()),
                transfer_undo: None,
                transfer_report: None,
            },
        );

        let events = dialog.progress_events.lock().unwrap();
        let closed: Vec<_> = events
            .iter()
            .filter(|e| matches!(e, ProgressEvent::Closed { .. }))
            .cloned()
            .collect();
        assert_eq!(
            closed,
            vec![ProgressEvent::Closed { job_id: job1 }],
            "閉じるのは完了した job1 の 1 枚だけ: {events:?}"
        );
        assert!(
            !state.ui.progress_dialogs.contains_key(&job1),
            "完了した job1 のエントリは取り除かれているはず"
        );
        assert!(
            state.ui.progress_dialogs.contains_key(&job2),
            "job2 のダイアログは残っているはず"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ProgressEvent::Label { job_id, .. } if *job_id == job2)),
            "残っている job2 のラベルが更新されているはず: {events:?}"
        );
    }

    /// 新しい窓が開いた（＝そのジョブが走り出した）ときは、既に開いている窓のラベルも
    /// 引き直す（#1475）。並列実行では走っているジョブの隣で投入したジョブが投入の瞬間だけ
    /// `Queued` に見え、隣の窓の「（残り 1 件）」が次のイベントまで残る。
    ///
    /// **落ちる条件**: 窓を作るだけで他の窓のラベルを更新しない実装。
    #[test]
    fn opening_a_new_dialog_relabels_the_dialogs_already_open() {
        let (mut state, dialog, _fs) = setup_test_state();
        let job1 = crate::application::job_manager::JobId::from_raw(1);
        let job2 = crate::application::job_manager::JobId::from_raw(2);
        let window = HWND(std::ptr::null_mut());

        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job1, 10, 0),
        );
        dialog.progress_events.lock().unwrap().clear();

        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job2, 20, 0),
        );

        let events = dialog.progress_events.lock().unwrap();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ProgressEvent::Label { job_id, .. } if *job_id == job1)),
            "job2 の窓が開いたとき job1 のラベルが引き直されているはず: {events:?}"
        );
    }

    /// カスケード表示の段は「開いているダイアログが使っていない最小値」（#2021）。
    /// 閉じたダイアログの段は次の窓が再利用する。
    ///
    /// **落ちる条件**: 段を常に 0 固定にする実装、または単調増加させて再利用しない実装。
    #[test]
    fn new_dialogs_take_the_lowest_free_slot() {
        let (mut state, dialog, _fs) = setup_test_state();
        let job1 = crate::application::job_manager::JobId::from_raw(1);
        let job2 = crate::application::job_manager::JobId::from_raw(2);
        let job3 = crate::application::job_manager::JobId::from_raw(3);
        let window = HWND(std::ptr::null_mut());

        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job1, 10, 0),
        );
        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job2, 10, 0),
        );
        FileOperationController::handle_file_op_complete(
            &mut state,
            window,
            CompletePayload {
                subjects: None,
                job_id: job1,
                op_type: crate::application::job_manager::file_op::COPY_ITEMS,
                result: Ok(()),
                transfer_undo: None,
                transfer_report: None,
            },
        );
        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job3, 10, 0),
        );

        let created: Vec<_> = dialog
            .progress_events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, ProgressEvent::Created { .. }))
            .cloned()
            .collect();
        assert_eq!(
            created,
            vec![
                ProgressEvent::Created {
                    job_id: job1,
                    slot: 0
                },
                ProgressEvent::Created {
                    job_id: job2,
                    slot: 1
                },
                ProgressEvent::Created {
                    job_id: job3,
                    slot: 0
                },
            ],
            "job1 が閉じた後の job3 は空いた段 0 へ戻るはず"
        );

        assert_eq!(
            FileOperationController::next_free_slot([0, 1].into_iter()),
            2
        );
        assert_eq!(FileOperationController::next_free_slot([1].into_iter()), 0);
        assert_eq!(
            FileOperationController::next_free_slot(std::iter::empty()),
            0
        );
    }

    /// 「（残り N 件）」は Exclusive レーンのジョブのダイアログにだけ付ける（#2021）。
    ///
    /// **落ちる条件**: レーンを見ずに `queued_exclusive_count` をそのまま返す実装。Concurrent
    /// ジョブ（検証など）のダイアログにも「（残り 2 件）」が付いてしまう。
    #[test]
    fn the_remaining_count_is_appended_only_to_the_exclusive_jobs_label() {
        use crate::application::job_manager::{JobLane, JobStatus};
        let jobs = vec![
            descriptor(1, JobLane::Exclusive, JobStatus::Running),
            descriptor(2, JobLane::Exclusive, JobStatus::Queued),
            descriptor(3, JobLane::Exclusive, JobStatus::Queued),
            descriptor(4, JobLane::Concurrent, JobStatus::Running),
        ];
        assert_eq!(
            FileOperationController::remaining_for(
                &jobs,
                crate::application::job_manager::JobId::from_raw(1)
            ),
            2,
            "Exclusive のジョブには Exclusive レーンの順番待ちが付く"
        );
        assert_eq!(
            FileOperationController::remaining_for(
                &jobs,
                crate::application::job_manager::JobId::from_raw(4)
            ),
            0,
            "Concurrent のジョブには付かない"
        );
        assert_eq!(
            FileOperationController::remaining_for(
                &jobs,
                crate::application::job_manager::JobId::from_raw(99)
            ),
            0,
            "registry に記述子が無ければ 0"
        );
    }

    /// #2353: 単独リネームが衝突回避で別名（`b (2).txt`）になったとき、カーソルの追従先を実名へ
    /// 差し替える。計画の名前のままだと、再列挙後のカーソルが衝突した他人の `b.txt` へ乗る。
    /// 差し替えるのは「計画の名前を追従先に持ち、計画の親フォルダーを見ている」タブだけ。
    #[test]
    fn rename_cursor_follows_the_actual_destination() {
        use crate::application::job_manager::{JobId, TransferUndoInfo};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::presentation::windows::window_state::undo_controller::{
            JobHistoryContext, OperationRecord,
        };

        let fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let record = || {
            JobHistoryContext::Forward(OperationRecord::Rename {
                fs: fs.clone(),
                old_path: PathBuf::from("C:\\d\\a.txt"),
                old_name: "a.txt".to_string(),
                new_path: PathBuf::from("C:\\d\\b.txt"),
                new_name: "b.txt".to_string(),
            })
        };
        let info = |new: &str| TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(PathBuf::from("C:\\d\\a.txt"), PathBuf::from(new))],
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        };
        let id = JobId::from_raw(1);
        let setup = |after: &str, dir: &str| {
            let mut state = create_test_state();
            state.ui.undo.pending.insert(id, record());
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.navigator
                .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(dir)));
            tab.select_after_op = Some(after.to_string());
            state
        };
        let after = |state: &WindowState| {
            state.ui.pane_manager.panes[0]
                .active_tab()
                .select_after_op
                .clone()
        };

        // 実名が計画と違う: 差し替わる。
        let mut state = setup("b.txt", "C:\\d");
        FileOperationController::retarget_rename_cursor(
            &mut state,
            id,
            Some(&info("C:\\d\\b (2).txt")),
        );
        assert_eq!(after(&state).as_deref(), Some("b (2).txt"));

        // 祖先を見ているタブ（平坦化表示で配下の項目を改名した）も差し替わる。
        let mut state = setup("b.txt", "C:\\");
        FileOperationController::retarget_rename_cursor(
            &mut state,
            id,
            Some(&info("C:\\d\\b (2).txt")),
        );
        assert_eq!(after(&state).as_deref(), Some("b (2).txt"));

        // 実名が計画どおり / 実績なし: そのまま。
        let mut state = setup("b.txt", "C:\\d");
        FileOperationController::retarget_rename_cursor(
            &mut state,
            id,
            Some(&info("C:\\d\\b.txt")),
        );
        assert_eq!(after(&state).as_deref(), Some("b.txt"));
        FileOperationController::retarget_rename_cursor(&mut state, id, None);
        assert_eq!(after(&state).as_deref(), Some("b.txt"));

        // 別フォルダーへ移ったタブ / 別の追従先を持つタブには触れない。
        let mut state = setup("b.txt", "C:\\elsewhere");
        FileOperationController::retarget_rename_cursor(
            &mut state,
            id,
            Some(&info("C:\\d\\b (2).txt")),
        );
        assert_eq!(after(&state).as_deref(), Some("b.txt"));
        let mut state = setup("z.txt", "C:\\d");
        FileOperationController::retarget_rename_cursor(
            &mut state,
            id,
            Some(&info("C:\\d\\b (2).txt")),
        );
        assert_eq!(after(&state).as_deref(), Some("z.txt"));
    }

    /// 改名しても境界パスが変わらない FS（MEGA のハンドル連鎖, #2536）では、実績の新パスは旧パスと
    /// 同じで末尾はハンドル。追従先をハンドルへ差し替えると、改名した行にカーソルが乗らない。
    #[test]
    fn rename_cursor_keeps_the_name_when_the_path_is_an_identity() {
        use crate::application::job_manager::{JobId, TransferUndoInfo};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::presentation::windows::window_state::undo_controller::{
            JobHistoryContext, OperationRecord,
        };

        let fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let handle_path = PathBuf::from("/AbCd1234/EfGh5678");
        let id = JobId::from_raw(1);
        let mut state = create_test_state();
        state.ui.undo.pending.insert(
            id,
            JobHistoryContext::Forward(OperationRecord::Rename {
                fs,
                old_path: handle_path.clone(),
                old_name: "a.txt".to_string(),
                new_path: PathBuf::from("/AbCd1234/b.txt"),
                new_name: "b.txt".to_string(),
            }),
        );
        let tab = state.ui.pane_manager.panes[0].active_tab_mut();
        tab.navigator
            .set_current_path_for_test(VirtualPath::from_string(
                "mega://alice@example.com/AbCd1234",
            ));
        tab.select_after_op = Some("b.txt".to_string());
        let info = TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(handle_path.clone(), handle_path)],
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        };
        FileOperationController::retarget_rename_cursor(&mut state, id, Some(&info));
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .select_after_op
                .as_deref(),
            Some("b.txt")
        );
    }

    /// 永続操作ログ（#1449）の記録点は、対象を宣言したジョブの完了を 1 件だけ記録し、その
    /// 出どころを **Undo 文脈が消費される前に**読む。
    ///
    /// 読み出しを `UndoController::handle_completion` の後ろへ動かすと、文脈は取り除かれた後で
    /// 取り消し・やり直しがすべて「通常」と記録される（セルフレビュー medium）。走査テストは
    /// 記録点の数しか見ないので、ここで中身を縛る。
    #[test]
    fn the_completion_records_one_entry_with_the_undo_origin() {
        use crate::application::operation_log::{LogOrigin, OperationSubjects, SubjectItem};
        use crate::presentation::components::operation_log::capture_records;
        use crate::presentation::windows::window_state::undo_controller::{
            HistoryEntry, JobHistoryContext, OperationRecord,
        };

        let (mut state, _, _) = setup_test_state();
        let job_id = crate::application::job_manager::JobId::from_raw(4242);
        state.ui.undo.pending.insert(
            job_id,
            JobHistoryContext::Undo(HistoryEntry::from(OperationRecord::Opaque {
                op_type: crate::application::job_manager::file_op::DELETE_ITEMS,
            })),
        );
        let subjects = OperationSubjects::new(
            [SubjectItem::of(
                "a.txt",
                std::path::Path::new("C:\\w\\a.txt"),
            )],
            None,
        );
        let recorded = capture_records(|| {
            FileOperationController::handle_file_op_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                CompletePayload {
                    job_id,
                    op_type: crate::application::job_manager::file_op::DELETE_ITEMS,
                    result: Ok(()),
                    transfer_undo: None,
                    transfer_report: None,
                    subjects: Some(subjects),
                },
            );
        });
        assert_eq!(recorded.len(), 1, "対象を宣言した完了は 1 件だけ記録する");
        assert_eq!(recorded[0].origin, LogOrigin::Undo);
        assert_eq!(recorded[0].items[0].path, "C:\\w\\a.txt");
        assert!(
            !state.ui.undo.pending.contains_key(&job_id),
            "前提: 完了処理が Undo 文脈を消費している（消費の前に読む意味がある）"
        );
    }

    /// 対象を宣言しないジョブ（読むだけのもの）の完了は記録しない。
    #[test]
    fn a_completion_without_subjects_records_nothing() {
        use crate::presentation::components::operation_log::capture_records;

        let (mut state, _, _) = setup_test_state();
        let recorded = capture_records(|| {
            FileOperationController::handle_file_op_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                CompletePayload {
                    job_id: crate::application::job_manager::JobId::from_raw(4243),
                    op_type: crate::application::job_manager::file_op::HASH_FILES,
                    result: Ok(()),
                    transfer_undo: None,
                    transfer_report: None,
                    subjects: None,
                },
            );
        });
        assert!(recorded.is_empty(), "{recorded:?}");
    }
}
