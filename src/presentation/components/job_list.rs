//! ジョブ一覧の行組み立て（#2019）。
//!
//! [`JobManager::list_jobs`] が返す記述子（#2018）と、UI 側が投入時に控えた操作ラベル
//! （[`OpLabel`]）を突き合わせて、一覧の 1 行を作る純粋な部分。Win32 のコントロールを
//! 作らずに、絞り込み・並び・書式をユニットテストで押さえられる
//! （`notification_history::history_rows` と同じ形）。
//!
//! 器のほうは [`job_list_dialog`](crate::presentation::dialogs::job_list_dialog)。
//!
//! # 内部の読み取りジョブは載せない
//!
//! `list_jobs()` は**未完了のジョブを全部**返すので、ディレクトリ列挙・ツリー展開・
//! ロール解決・背景ソート・プレビュー生成といった、利用者が起こしたのではない読み取り
//! ジョブまで含まれる。これらはナビゲーションのたびに出入りするため、そのまま並べると
//! 一覧が数百 ms ごとに湧いては消える行で埋まり、「いま何を待っているのか」という
//! 一覧の目的が失われる。
//!
//! 絞り込みは [`is_user_visible`] が [`completion_route`] だけで決める。
//! **op 種別を列挙しない**——`define_file_ops!` が完了通知の扱いを宣言する単一ソースなので、
//! そこから引けば新しい op を足しても分類が自動で付く（列挙を書くと、足した op が
//! どちらにも入らないまま黙って落ちる）。境目は
//! [`CompletionRoute::Dedicated`]（結果を専用メッセージで運び、進捗ダイアログも
//! processing カウントも使わないもの）で、これは `processing_tasks_count` が数える集合の
//! 補集合でもある。
//!
//! [`JobManager::list_jobs`]: crate::application::job_manager::JobManager::list_jobs
//! [`completion_route`]: crate::application::job_manager::file_op::completion_route

use std::collections::HashMap;

use chrono::{DateTime, Local};

use crate::application::job_manager::file_op::{CompletionRoute, completion_route};
use crate::application::job_manager::{JobDescriptor, JobId, JobStatus};
use crate::presentation::components::job_history::CompletedRow;
use crate::presentation::windows::window_state::OpLabel;

/// 投入時刻の書式。
///
/// 通知履歴（`notification_history`）が `%Y/%m/%d %H:%M:%S` なのに対し、ここは**時刻だけ**に
/// する。一覧に載るのは未完了のジョブ——投入から数秒〜数分のものだけ——なので日付は常に
/// 同じ値になり、列幅を食うだけで何も区別しない。
const TIME_FORMAT: &str = "%H:%M:%S";

/// 一覧に出す 1 行。
///
/// 文字列はすべて解決済み。同じ内容の再構築を検出して貼り直しを省くため（[`PartialEq`]）、
/// 器の側は前回の行と等値比較してから ListView を触る。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobRow {
    /// キャンセルの宛先。**行番号ではなくこれで選択を復元する**——更新のたびに行は入れ替わる
    /// ので、番号で覚えると別のジョブを中止しうる。
    pub id: JobId,
    /// 種別（「コピー」「削除」…）。
    pub operation: String,
    /// 対象の要約（「report.txt ほか 3 件 → D:\backup」）。持たない操作では空。
    pub target: String,
    /// 投入時刻（[`TIME_FORMAT`]）。
    pub submitted: String,
    /// 待機中か実行中か。
    pub status: String,
}

/// 一覧が 1 回の更新で受け取る全部（#2020）。
///
/// 実行中・待機中の区画と完了の区画は**材料が違う**——前者は `JobManager::list_jobs()` と
/// `pending_op_labels`、後者は `UIState::job_history`——が、器の側は 400ms のタイマー 1 本で
/// 両方を取りに来るので、1 つの値にまとめて運ぶ。器は区画ごとに前回と等値比較して、変わった
/// 側の ListView だけを貼り直す（完了が 1 件増えただけで実行中の選択が飛ばないように）。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct JobListSnapshot {
    /// 実行中・待機中（投入順）。
    pub active: Vec<JobRow>,
    /// 完了（新しい順）。
    pub completed: Vec<CompletedRow>,
}

/// 状態列の表示名。i18n の解決は呼び出し側で済ませてここへ渡す
/// （`notification_history::KindLabels` と同じ形）。
pub struct JobListLabels<'a> {
    pub queued: &'a str,
    pub running: &'a str,
    /// 中止を頼んだが、まだ終わっていないジョブ。**`status` の 2 値とは別の軸**なので
    /// 独立した文言を持つ（[`job_rows`] の doc を参照）。
    pub cancelling: &'a str,
}

/// この操作種別を一覧に出すか。
///
/// 判断は [`completion_route`] 1 つに委ねる（モジュールコメント参照）。未知の値は
/// `completion_route` の既定どおり `Generic` として扱われ、**出す側**へ倒れる——
/// 分類し忘れた op が黙って消えるより、余分に出て気づくほうが直しやすい。
pub fn is_user_visible(op_type: usize) -> bool {
    !matches!(completion_route(op_type), CompletionRoute::Dedicated)
}

/// 記述子と操作ラベルから一覧の行を組む。
///
/// 並びは `jobs` の順そのまま。[`JobManager::list_jobs`] が `JobId` 昇順＝投入順で返すので、
/// ここで並べ替えない（`submitted_at` で並べ直すと、同じ時刻に投入された 2 件の順が
/// システムクロックの分解能次第で揺れる）。
///
/// 状態の列は 3 値で、**中止の要求が最優先**になる。`JobStatus` は待機中か実行中かしか
/// 持たず、`request_cancel` はトークンを立てるだけで registry を変えないので、旗を先に見ないと
/// 中止を頼んだ行が「待機中」のまま何時間も居座る（先頭の転送が終わるまで）。
///
/// ラベルが無いジョブ（[`OpLabel`] を持たずに投入された経路）でも行は落とさない。種別は
/// `op_type` から引ける（[`FileOperationLogic::get_operation_name`]）ので、**一覧から
/// 消えるより名前だけでも出る**ほうがよい——キャンセルの入口はこの一覧しか無い。
///
/// **文言の解決は引数で受ける**（`report_rows` と同じ形）。この関数の中で `fl!` を引くと、
/// 同じテストバイナリの中で `i18n::init` を呼ぶテストが並行して走ったとき、2 回の
/// 呼び出しの合間にローダーが差し替わって同じ入力から別の行ができる（#1663 と同じ型。
/// `rows_compare_equal_when_nothing_changed` がフル `cargo test` で稀に落ちていた）。
/// `operation_name_of` には本番なら [`FileOperationLogic::get_operation_name`] を渡し、
/// テストでは純粋な閉包を渡す。
///
/// [`JobManager::list_jobs`]: crate::application::job_manager::JobManager::list_jobs
/// [`FileOperationLogic::get_operation_name`]: crate::presentation::windows::window_state::file_operation_logic::FileOperationLogic::get_operation_name
pub fn job_rows(
    jobs: &[JobDescriptor],
    labels: &HashMap<JobId, OpLabel>,
    status_labels: &JobListLabels,
    operation_name_of: &dyn Fn(usize) -> String,
) -> Vec<JobRow> {
    jobs.iter()
        .filter(|job| is_user_visible(job.op_type))
        .map(|job| {
            let label = labels.get(&job.id);
            let operation = label
                .map(|l| l.operation.clone())
                .filter(|op| !op.is_empty())
                .unwrap_or_else(|| operation_name_of(job.op_type));
            let target = label.and_then(|l| l.target.clone()).unwrap_or_default();
            let submitted = DateTime::<Local>::from(job.submitted_at)
                .format(TIME_FORMAT)
                .to_string();
            // 中止の要求は `status` の 2 値の**外側**にある。待機中のジョブを中止しても
            // registry は `Queued` のままなので（ワーカーが取り出すまで何も起きない）、
            // ここで旗を先に見ないと「押しても何も起きないボタン」になる。
            let status = if job.cancel_requested {
                status_labels.cancelling
            } else {
                match job.status {
                    JobStatus::Queued => status_labels.queued,
                    JobStatus::Running => status_labels.running,
                }
            }
            .to_string();
            JobRow {
                id: job.id,
                operation,
                target,
                submitted,
                status,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::job_manager::JobLane;
    use crate::application::job_manager::file_op as op;

    fn labels() -> JobListLabels<'static> {
        JobListLabels {
            queued: "待機中",
            running: "実行中",
            cancelling: "中止しています",
        }
    }

    /// ラベルが無いジョブの種別名。**i18n を引かない**純粋な写像にしておく——`fl!` で
    /// 引くと、同じバイナリ内で `i18n::init` を呼ぶテストの進み具合で期待値が揺れる。
    /// `op_type` を綴りに含めるので、どの種別から引かれたかも読める。
    fn op_name(op_type: usize) -> String {
        format!("op#{op_type}")
    }

    fn build_rows(jobs: &[JobDescriptor], op_labels: &HashMap<JobId, OpLabel>) -> Vec<JobRow> {
        job_rows(jobs, op_labels, &labels(), &op_name)
    }

    fn descriptor(raw_id: u64, op_type: usize, status: JobStatus) -> JobDescriptor {
        JobDescriptor {
            id: JobId::from_raw(raw_id),
            status,
            lane: JobLane::Exclusive,
            op_type,
            submitted_at: std::time::SystemTime::UNIX_EPOCH,
            cancel_requested: false,
        }
    }

    fn cancelling(raw_id: u64, op_type: usize, status: JobStatus) -> JobDescriptor {
        JobDescriptor {
            cancel_requested: true,
            ..descriptor(raw_id, op_type, status)
        }
    }

    /// 利用者が起こしたのではない読み取りジョブは一覧に出ない。
    ///
    /// ここが緩むと、ナビゲーション・スクロール・選択変更のたびに湧いては消える行で
    /// 一覧が埋まり、「いま何を待っているのか」が読めなくなる。
    #[test]
    fn dedicated_jobs_are_not_listed() {
        for op_type in [
            op::LIST_DIR,
            op::TREE_EXPAND,
            op::ROLE_RESOLVE,
            op::SORT,
            op::PREVIEW,
            op::RESOLVE_SHORTCUT,
            op::RESOLVE_DUPLICATE_NAME,
            op::FOLDER_SIZE,
        ] {
            assert!(
                !is_user_visible(op_type),
                "op_type={op_type} は内部の読み取りジョブなので一覧に出してはいけない"
            );
        }

        let jobs = vec![
            descriptor(1, op::LIST_DIR, JobStatus::Running),
            descriptor(2, op::COPY_ITEMS, JobStatus::Queued),
        ];
        let rows = build_rows(&jobs, &HashMap::new());
        assert_eq!(rows.len(), 1, "内部ジョブが行として残っている: {rows:?}");
        assert_eq!(rows[0].id, JobId::from_raw(2));
    }

    /// 利用者が起こした操作は、Concurrent レーンで走るものも含めて一覧に出る。
    ///
    /// `HASH_FILES` / `FIND_DUPLICATES` / `SYNC_SCAN` / `APPLY_VIEW_PROPS` は Concurrent だが
    /// 進捗ダイアログとキャンセルを使う＝待たされる対象なので、レーンで絞ると落ちる。
    #[test]
    fn user_visible_jobs_are_listed() {
        for op_type in [
            op::COPY_ITEMS,
            op::MOVE_ITEMS,
            op::DELETE_ITEMS,
            op::COMPRESS_ITEMS,
            op::EXTRACT_ITEMS,
            op::BATCH_RENAME,
            op::HASH_FILES,
            op::CREATE_CHECKSUM,
            op::CREATE_FILES_FROM_TEMPLATE,
            op::VERIFY_CHECKSUMS,
            op::ANALYZE_TEXT,
            op::CONVERT_TEXT,
            op::ROTATE_IMAGES,
            op::DISCARD_VIRTUAL_TRASH,
            op::FIND_DUPLICATES,
            op::SYNC_SCAN,
            op::APPLY_VIEW_PROPS,
            op::COLLECT_FILTERED_DELETE,
            op::EXPORT_LIST,
            op::COPY_DIR_TREE,
            op::COMPARE_CONTENT,
            op::FETCH_FOR_DIFF,
            op::FETCH_FOR_EDIT,
            op::FETCH_FOR_OPEN,
            op::EDIT_WRITE_BACK,
        ] {
            assert!(
                is_user_visible(op_type),
                "op_type={op_type} は利用者が起こした操作なので一覧に出すこと"
            );
        }
    }

    /// **絞り込みが `completion_route` から導かれていること。**
    ///
    /// op 種別を手で列挙する実装へ戻ると、宣言済みの範囲を外れた値（＝将来足される op）で
    /// 食い違う。`completion_route` の未知値は `Generic` なので、列挙型の実装はそこを
    /// 「出さない」側へ倒して落ちる。
    ///
    /// 陽性対照を 2 つ置く——走査する範囲が宣言済みの op をすべて覆っていること
    /// （上限が `FIND_DUPLICATES` より下だと、範囲内が全部同じ分類でも緑になる）と、
    /// 覆った範囲に**両方の分類が現れる**こと（片側しか無ければ何も区別していない）。
    #[test]
    fn the_filter_is_derived_from_completion_route() {
        const UPPER: usize = 64;
        // 宣言済みの op が走査範囲に収まっていること。`define_file_ops!` は宣言順に採番する
        // ので、最後に宣言された op が上限より下なら全部入っている。定数どうしの比較なので
        // コンパイル時に確かめる（範囲を広げ忘れたまま足された op は、この行で止まる）。
        const { assert!(op::DISCARD_VIRTUAL_TRASH < UPPER) };

        let mut visible = 0usize;
        let mut hidden = 0usize;
        for op_type in 0..UPPER {
            let expected = !matches!(completion_route(op_type), CompletionRoute::Dedicated);
            assert_eq!(
                is_user_visible(op_type),
                expected,
                "op_type={op_type} の分類が completion_route と食い違っている\
                 （op 種別を手で列挙していないか）"
            );
            if expected {
                visible += 1;
            } else {
                hidden += 1;
            }
        }
        assert!(
            visible > 0 && hidden > 0,
            "走査範囲に片方の分類しか現れていない（visible={visible}, hidden={hidden}）"
        );
    }

    /// **絞り込みが op 種別を列挙していないこと。**
    ///
    /// [`the_filter_is_derived_from_completion_route`] は「出す側」を列挙した実装なら
    /// 落とせるが、**「隠す側」を列挙した実装は素通りする**——今日の宣言に対しては
    /// `completion_route` と同じ答えを返すため。素通りしたときに壊れるのは
    /// *次に足される `Dedicated` の op* で、そのときこの一覧に内部ジョブが漏れ出す。
    /// 未来の op を値では書けないので、**書き方**のほうを縛る。
    ///
    /// [`the_filter_is_derived_from_completion_route`]: Self::the_filter_is_derived_from_completion_route
    #[test]
    fn the_filter_does_not_enumerate_op_types() {
        // 改行は `source_of!` が LF に均す（#2039）。
        let source = crate::source_of!("job_list.rs");
        let source: &str = &source;
        const HEAD: &str = "pub fn is_user_visible(op_type: usize) -> bool {";

        let start = source
            .find(HEAD)
            .expect("is_user_visible の定義が見つからない（署名を変えたらここも直すこと）");
        let body = &source[start + HEAD.len()..];
        let end = body
            .find("\n}\n")
            .expect("is_user_visible の本体の終わりが見つからない");
        let body = &body[..end];

        assert!(
            body.contains("completion_route"),
            "is_user_visible が completion_route を引いていない: {body:?}"
        );
        for forbidden in ["op::", "file_op::", "LIST_DIR", "PREVIEW", "COPY_ITEMS"] {
            assert!(
                !body.contains(forbidden),
                "is_user_visible が op 種別（{forbidden}）を名指ししている。\
                 列挙すると、次に足される op がどちらの分類にも入らないまま黙って落ちる: {body:?}"
            );
        }
    }

    /// ラベルを持たずに投入されたジョブでも、種別は `op_type` から引いて出す。
    ///
    /// 行を落とすと**キャンセルの入口ごと消える**——一覧が唯一の入口なので。
    #[test]
    fn rows_fall_back_to_the_op_name_without_a_label() {
        let jobs = vec![descriptor(1, op::DELETE_ITEMS, JobStatus::Running)];
        let rows = build_rows(&jobs, &HashMap::new());

        assert_eq!(rows.len(), 1, "ラベルが無い行が落とされている");
        assert_eq!(
            rows[0].operation,
            op_name(op::DELETE_ITEMS),
            "種別が op_type から引かれていない"
        );
        assert!(rows[0].target.is_empty(), "対象が空になっていない");
    }

    /// 空文字のラベルも「持っていない」として扱う。
    ///
    /// `build_operation_label` の `unwrap_or_default()` で空文字が入った経路（#2018 が
    /// 埋める前の 9 経路）が残っていても、種別の列だけは空にしない。
    #[test]
    fn an_empty_operation_label_falls_back_to_the_op_name() {
        let mut map = HashMap::new();
        map.insert(JobId::from_raw(1), OpLabel::new(String::new()));
        let jobs = vec![descriptor(1, op::COPY_ITEMS, JobStatus::Running)];

        let rows = build_rows(&jobs, &map);

        assert_eq!(
            rows[0].operation,
            op_name(op::COPY_ITEMS),
            "空文字のラベルがそのまま種別の列に出ている"
        );
    }

    /// ラベルの動詞と対象が、それぞれの列へ分かれて載ること。
    #[test]
    fn rows_split_the_label_into_operation_and_target() {
        let mut map = HashMap::new();
        map.insert(
            JobId::from_raw(7),
            OpLabel::new("コピー".to_string()).with_target("report.txt → D:\\backup".to_string()),
        );
        let jobs = vec![descriptor(7, op::COPY_ITEMS, JobStatus::Running)];

        let rows = build_rows(&jobs, &map);

        assert_eq!(rows[0].operation, "コピー");
        assert_eq!(rows[0].target, "report.txt → D:\\backup");
    }

    /// 並びは `list_jobs()` が返した順（＝投入順）のまま。
    ///
    /// `submitted_at` で並べ直すと、同じ時刻に投入された 2 件の順がクロックの分解能で揺れる。
    /// ここでは 3 件すべてに同じ時刻を与えて、それでも順が保たれることを見る。
    #[test]
    fn rows_keep_the_submission_order() {
        let jobs = vec![
            descriptor(3, op::COPY_ITEMS, JobStatus::Running),
            descriptor(5, op::MOVE_ITEMS, JobStatus::Queued),
            descriptor(9, op::DELETE_ITEMS, JobStatus::Queued),
        ];
        let rows = build_rows(&jobs, &HashMap::new());

        let ids: Vec<u64> = rows.iter().map(|r| r.id.to_raw()).collect();
        assert_eq!(ids, vec![3, 5, 9]);
    }

    /// 状態の訳し分けが呼び出し側の指定どおりに入ること（入れ替わっていないこと）。
    #[test]
    fn status_labels_are_resolved_by_the_caller() {
        let jobs = vec![
            descriptor(1, op::COPY_ITEMS, JobStatus::Running),
            descriptor(2, op::COPY_ITEMS, JobStatus::Queued),
        ];
        let rows = build_rows(&jobs, &HashMap::new());

        assert_eq!(rows[0].status, "実行中");
        assert_eq!(rows[1].status, "待機中");
    }

    /// **中止を頼んだ行は、状態が変わらなくても見た目が変わること。**
    ///
    /// 待機中のジョブを中止しても registry は `Queued` のまま——ワーカーがそのジョブを
    /// 取り出すまで何も起きない。旗を見ずに `status` だけで描くと、中止ボタンが
    /// **押しても何も起きないボタン**になる（2026-09-09 の実機検証でそう見えた）。
    #[test]
    fn a_cancelled_job_is_shown_as_cancelling_even_while_it_is_still_queued() {
        let jobs = vec![cancelling(1, op::COPY_ITEMS, JobStatus::Queued)];
        let rows = build_rows(&jobs, &HashMap::new());

        assert_eq!(
            rows.len(),
            1,
            "中止を頼んだ行が消えている（まだ待ち行列に居る）"
        );
        assert_eq!(rows[0].status, "中止しています");
    }

    /// 実行中のジョブでも同じ（進捗ダイアログの中止ボタンを押した直後がこれ）。
    #[test]
    fn a_cancelled_running_job_is_shown_as_cancelling() {
        let jobs = vec![cancelling(1, op::COPY_ITEMS, JobStatus::Running)];
        let rows = build_rows(&jobs, &HashMap::new());
        assert_eq!(rows[0].status, "中止しています");
    }

    /// 旗が立っていない行まで「中止しています」にしないこと（旗を無視して全部同じにする
    /// 実装で緑にならないよう、同じ一覧の中に立っている行と立っていない行を混ぜる）。
    #[test]
    fn only_the_cancelled_rows_change_their_status() {
        let jobs = vec![
            descriptor(1, op::COPY_ITEMS, JobStatus::Running),
            cancelling(2, op::COPY_ITEMS, JobStatus::Queued),
            descriptor(3, op::COPY_ITEMS, JobStatus::Queued),
        ];
        let rows = build_rows(&jobs, &HashMap::new());

        let statuses: Vec<&str> = rows.iter().map(|r| r.status.as_str()).collect();
        assert_eq!(statuses, vec!["実行中", "中止しています", "待機中"]);
    }

    /// 内容が同じなら行も等しいこと。器はこの等値比較で貼り直しを省く（選択が飛ばない）。
    #[test]
    fn rows_compare_equal_when_nothing_changed() {
        let jobs = vec![descriptor(1, op::COPY_ITEMS, JobStatus::Running)];
        let first = build_rows(&jobs, &HashMap::new());
        let second = build_rows(&jobs, &HashMap::new());
        assert_eq!(first, second);

        let moved = vec![descriptor(1, op::COPY_ITEMS, JobStatus::Queued)];
        assert_ne!(
            first,
            build_rows(&moved, &HashMap::new()),
            "状態が変わったのに等値と判定されている（一覧が更新されなくなる）"
        );
    }
}
