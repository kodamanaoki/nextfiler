//! 完了ジョブのセッション内履歴（#2020）。
//!
//! 進捗ダイアログは完了とともに閉じ、`JobManager` の registry も通知の**前**にエントリを
//! 削除する（#450。実行中追跡専用で終了状態は保持しない設計）ため、完了したジョブの結果を
//! 後から見返す手段が無かった。ここは通知履歴（`notification_history`）と同じ形の、UI 側
//! （[`UIState`](crate::presentation::windows::window_state::state::UIState)）が持つ別のリング
//! バッファで、完了通知の合流点（`FileOperationController::handle_file_op_complete`）が
//! 1 件ずつ積む。
//!
//! # registry へ完了状態を戻さない
//!
//! `JobManager` / `job_manager.rs` は触らない。#450 が registry を実行中専用に保った意図
//! （完了通知を観測した時点で `job_status` が確実に `None` を返す）を壊さないため、履歴は
//! 完全に UI 側の記録として持つ。
//!
//! # 器はジョブ一覧の下段
//!
//! 見せる口は [`job_list_dialog`](crate::presentation::dialogs::job_list_dialog) の
//! 「完了」の区画で、行は 400ms のタイマーで実行中・待機中の行と一緒に組み直される。ここは
//! [`JobHistory`] とその行組み立て（[`history_rows`]）・詳細文の組み立て
//! （[`detail_text`]）までを純粋な部分として押さえる（`transfer_report_controller` /
//! `job_list` と同じ形）。
//!
//! # 通知履歴（#1411）との関係
//!
//! 失敗したジョブは通知履歴にも載りうる（トーストへ流れる深刻度のとき）が、**両方に載せた
//! まま**にする。あちらは「消えたトーストの控え」で `JobId` も対象も持たず、こちらは
//! 「何を対象にした操作がどう終わったか」の記録で、成功と中止も載る。目的が違うので
//! 片方へ寄せない。

use std::collections::VecDeque;

use chrono::{DateTime, Local};

use crate::application::job_manager::JobId;
use crate::domain::error::AppError;
use crate::domain::suspicious_name::display_safe;
use crate::presentation::windows::window_state::transfer_report_controller::ReportRow;

/// 保持する完了ジョブの上限件数。
///
/// 通知履歴（50 件）の倍にしてある。新規フォルダー作成・単体リネームのような小さな操作も
/// 1 件ずつ履歴に載るため、通知よりも積み方が速い。
pub const JOB_HISTORY_CAPACITY: usize = 100;

/// 一覧に出す時刻の書式。通知履歴と同じ——セッションは日をまたぎうるので秒まで出す。
const TIME_FORMAT: &str = "%Y/%m/%d %H:%M:%S";

/// 詳細に並べる「運ばれなかった項目」の上限。これを超えた分は個別に並べず、件数だけ添える。
pub const MAX_DETAIL_ITEMS: usize = 200;

/// 完了したジョブの結末。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobOutcome {
    /// 成功し、報告することも無かった。
    Succeeded,
    /// 成功はしたが、運ばれなかった項目がある（転送の部分成功）。
    Incomplete,
    /// 失敗して終わった。
    Failed,
    /// 利用者または方針により中止された。
    Cancelled,
}

/// 完了ジョブ 1 件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletedJob {
    /// 中止の宛先だった `JobId`。もう中止できないが、同一性の識別子として持つ。
    pub id: JobId,
    /// 種別（「コピー」など）。**記録時のロケールで凍る**——通知履歴と同じ扱い。
    pub operation: String,
    /// 対象の要約。持たない操作では空。
    pub target: String,
    pub outcome: JobOutcome,
    /// エラー本文＋運ばれなかった項目の一覧。無ければ空。
    pub detail: String,
    /// 完了時刻。
    pub at: DateTime<Local>,
}

/// 直近 [`JOB_HISTORY_CAPACITY`] 件の完了ジョブを保持するリングバッファ。
///
/// 永続化はしない（セッション内のみ）。
#[derive(Default)]
pub struct JobHistory {
    /// 古い順。上限を超えたら先頭（最古）から落とす。
    entries: VecDeque<CompletedJob>,
}

impl JobHistory {
    pub fn new() -> Self {
        Self::default()
    }

    /// 完了したジョブを記録する。
    pub fn push(&mut self, record: CompletedJob) {
        // 上限に達していたら最古から落とす。`while` なのは上限を下げる改修が入っても
        // 溢れたぶんを 1 回で吐けるようにするため（`notification_history` と同じ理由）。
        while self.entries.len() >= JOB_HISTORY_CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back(record);
    }

    /// 新しい順に走査する（一覧の並び順）。
    pub fn newest_first(&self) -> impl DoubleEndedIterator<Item = &CompletedJob> {
        self.entries.iter().rev()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// 結末の表示名。i18n の解決は呼び出し側で済ませてここへ渡す
/// （`transfer_report_controller::ReportLabels` / `notification_history::KindLabels` と同じ形）。
pub struct OutcomeLabels<'a> {
    pub succeeded: &'a str,
    pub incomplete: &'a str,
    pub failed: &'a str,
    pub cancelled: &'a str,
}

impl OutcomeLabels<'_> {
    /// 結末に対応する表示名。
    pub fn of(&self, outcome: JobOutcome) -> &str {
        match outcome {
            JobOutcome::Succeeded => self.succeeded,
            JobOutcome::Incomplete => self.incomplete,
            JobOutcome::Failed => self.failed,
            JobOutcome::Cancelled => self.cancelled,
        }
    }
}

/// 一覧の 1 行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletedRow {
    /// 詳細を開く・元の識別に使う宛先。
    pub id: JobId,
    pub operation: String,
    pub target: String,
    pub finished: String,
    pub outcome: String,
    pub detail: String,
}

/// 一覧の行を**新しい順**に組む。
///
/// Win32 のコントロールを作らずに並びと書式を単体テストで押さえられるよう、ダイアログ本体
/// から切り離した純粋関数にしてある（`notification_history::history_rows` と同じ形）。
pub fn history_rows(history: &JobHistory, labels: &OutcomeLabels<'_>) -> Vec<CompletedRow> {
    history
        .newest_first()
        .map(|record| CompletedRow {
            id: record.id,
            operation: record.operation.clone(),
            target: record.target.clone(),
            finished: record.at.format(TIME_FORMAT).to_string(),
            outcome: labels.of(record.outcome).to_string(),
            detail: record.detail.clone(),
        })
        .collect()
}

/// ジョブの結果と報告の有無から結末を導く。
///
/// - `Ok` かつ報告なし → [`JobOutcome::Succeeded`]
/// - `Ok` かつ報告あり（運ばれなかった項目がある） → [`JobOutcome::Incomplete`]
/// - `Err(AppError::OperationCancelled)` → [`JobOutcome::Cancelled`]
/// - それ以外の `Err` → [`JobOutcome::Failed`]
///
/// 引数が `Result<(), &AppError>` なのは、呼び出し側が**ジョブの結果とは別の失敗**
/// （`APPLY_VIEW_PROPS` の保存失敗）を差し替えて渡せるようにするため。`AppError` は
/// `Clone` でない（`Io` を含む）ので所有値では組めない。
pub fn outcome_of(result: Result<(), &AppError>, has_report: bool) -> JobOutcome {
    match result {
        Ok(()) if has_report => JobOutcome::Incomplete,
        Ok(()) => JobOutcome::Succeeded,
        Err(AppError::OperationCancelled) => JobOutcome::Cancelled,
        Err(_) => JobOutcome::Failed,
    }
}

/// 詳細本文を組む純関数。
///
/// - `error` があれば 1 行目に本文をそのまま置く。
/// - `items` があれば（`error` があれば間に空行を挟んで）`heading` の行を置き、続けて
///   1 項目 1 行 `"{name}: {reason}"` を並べる。`detail`（[`ReportRow::detail`]）が非空なら
///   `" ({detail})"` を行末に足す。**出所（[`ReportRow::location`]）が非空なら名前の直後に
///   `" [{location}]"` を挟む**——同名の葉が複数並びうるので、名前だけではどれのことか
///   決まらない（転送レポートダイアログが「出所」の列を持つのと同じ理由。ここは一覧を閉じた
///   後に見返す場所なので、落とすとその区別が二度と付かない）。フラット id 系の FS では
///   `location` が空（`location_of` の規約）なので、そのときは名前だけになる。
/// - `items` が [`MAX_DETAIL_ITEMS`] を超える場合、超えた分は個別に並べず、最後に
///   `more_label(残り件数)` を 1 行足す。
/// - 行区切りは `"\r\n"`（Win32 の EDIT コントロールへそのまま流すため）。
/// - `error` も `items` も無ければ空文字。
/// - **名前と出所は [`display_safe`] を通す**（#1987）。`UnfinishedItem::name` はクラウド由来を
///   含む未加工の表示名で、`U+202E` などの双方向制御文字を含みうる。そのまま EDIT へ流すと
///   `photo<U+202E>gnp.exe` が拡張子と後続の理由まで逆順に見え、**エラーを確かめる画面で
///   項目を偽装できる**。理由と詳細は自前の文言なので通さない。
///
/// **i18n はこの関数の中で `fl!` を引かない**（呼び出し側が解決済みの文字列・閉包で渡す。
/// `report_rows` / `job_rows` と同じ理由。#1663）。
pub fn detail_text(
    error: Option<&str>,
    items: &[ReportRow],
    heading: &str,
    more_label: &dyn Fn(usize) -> String,
) -> String {
    let mut lines: Vec<String> = Vec::new();

    if let Some(error) = error {
        lines.push(error.to_string());
    }

    if !items.is_empty() {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push(heading.to_string());
        let shown = items.len().min(MAX_DETAIL_ITEMS);
        for item in &items[..shown] {
            let mut line = display_safe(&item.name).into_owned();
            if !item.location.is_empty() {
                line.push_str(&format!(" [{}]", display_safe(&item.location)));
            }
            line.push_str(&format!(": {}", item.reason));
            if !item.detail.is_empty() {
                line.push_str(&format!(" ({})", item.detail));
            }
            lines.push(line);
        }
        let remaining = items.len() - shown;
        if remaining > 0 {
            lines.push(more_label(remaining));
        }
    }

    lines.join("\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    /// テスト用の固定時刻。`Local::now()` を使うと書式の検査が実行時刻に依存する。
    fn at(second: u32) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 9, 12, 10, 30, second)
            .single()
            .expect("固定の日時がローカル時間で一意に決まらない")
    }

    fn labels() -> OutcomeLabels<'static> {
        OutcomeLabels {
            succeeded: "成功",
            incomplete: "一部未完了",
            failed: "失敗",
            cancelled: "中止",
        }
    }

    fn job(id: u64, operation: &str, at: DateTime<Local>) -> CompletedJob {
        CompletedJob {
            id: JobId::from_raw(id),
            operation: operation.to_string(),
            target: String::new(),
            outcome: JobOutcome::Succeeded,
            detail: String::new(),
            at,
        }
    }

    /// 上限までは 1 件も落とさない。
    #[test]
    fn it_keeps_every_entry_up_to_the_capacity() {
        let mut history = JobHistory::new();
        for index in 0..JOB_HISTORY_CAPACITY {
            history.push(job(index as u64, &format!("{index}"), at(0)));
        }
        assert_eq!(history.len(), JOB_HISTORY_CAPACITY);
        let rows = history_rows(&history, &labels());
        // 最古（"0"）がまだ居る＝上限ちょうどでは落とさない。
        assert_eq!(rows.last().map(|r| r.operation.as_str()), Some("0"));
    }

    /// 上限を超えたら**最古から**落ちる。件数は増えない。
    #[test]
    fn it_drops_the_oldest_entry_once_the_capacity_is_exceeded() {
        let mut history = JobHistory::new();
        for index in 0..=JOB_HISTORY_CAPACITY {
            history.push(job(index as u64, &format!("{index}"), at(0)));
        }
        assert_eq!(history.len(), JOB_HISTORY_CAPACITY);
        let operations: Vec<String> = history_rows(&history, &labels())
            .into_iter()
            .map(|r| r.operation)
            .collect();
        assert!(
            !operations.contains(&"0".to_string()),
            "最古の 1 件が落ちていない: {operations:?}"
        );
        assert!(
            operations.contains(&JOB_HISTORY_CAPACITY.to_string()),
            "最新の 1 件が入っていない: {operations:?}"
        );
    }

    /// 一覧は新しい順。
    #[test]
    fn rows_are_listed_newest_first() {
        let mut history = JobHistory::new();
        history.push(job(1, "1 番目", at(1)));
        history.push(job(2, "2 番目", at(2)));
        history.push(job(3, "3 番目", at(3)));

        let rows = history_rows(&history, &labels());
        let operations: Vec<&str> = rows.iter().map(|r| r.operation.as_str()).collect();
        assert_eq!(operations, vec!["3 番目", "2 番目", "1 番目"]);
    }

    /// 結果と報告の有無から 4 通りの結末が導ける。
    #[test]
    fn outcome_is_derived_from_the_result_and_the_report() {
        assert_eq!(outcome_of(Ok(()), false), JobOutcome::Succeeded);
        assert_eq!(outcome_of(Ok(()), true), JobOutcome::Incomplete);
        assert_eq!(
            outcome_of(Err(&AppError::OperationCancelled), false),
            JobOutcome::Cancelled
        );
        assert_eq!(
            outcome_of(Err(&AppError::Io(std::io::Error::other("x"))), false),
            JobOutcome::Failed
        );
    }

    fn row(name: &str, reason: &str, detail: &str) -> ReportRow {
        ReportRow {
            name: name.to_string(),
            location: String::new(),
            reason: reason.to_string(),
            detail: detail.to_string(),
            src: std::path::PathBuf::from(name),
        }
    }

    fn row_at(location: &str, name: &str, reason: &str) -> ReportRow {
        ReportRow {
            location: location.to_string(),
            ..row(name, reason, "")
        }
    }

    /// エラー本文が 1 行目、続けて見出しと項目行。`detail` が非空の項目だけ `(...)` を足す。
    #[test]
    fn detail_text_keeps_the_error_body_and_lists_the_unfinished_items() {
        let items = vec![
            row("a.txt", "スキップ", ""),
            row("b.txt", "失敗", "アクセス拒否"),
        ];
        let text = detail_text(
            Some("何かがおかしい"),
            &items,
            "運ばれなかった項目:",
            &|n| format!("ほか {n} 件"),
        );
        let lines: Vec<&str> = text.split("\r\n").collect();
        assert_eq!(lines[0], "何かがおかしい");
        assert_eq!(lines[1], "");
        assert_eq!(lines[2], "運ばれなかった項目:");
        assert_eq!(lines[3], "a.txt: スキップ");
        assert_eq!(lines[4], "b.txt: 失敗 (アクセス拒否)");
        assert_eq!(lines.len(), 5);
    }

    /// **同名の葉は出所で見分けられること。**
    ///
    /// `D:\A\report.txt` と `D:\B\report.txt` が両方失敗したとき、名前だけを並べると
    /// `report.txt: 失敗` が 2 行並ぶだけで、どちらがどのフォルダーの項目か分からない。
    /// 転送レポートダイアログは「出所」の列で区別できるが、あちらはモーダルで閉じたら消える
    /// ——見返す場所であるここで落とすと、その区別は二度と付かない。出所が空（フラット id
    /// 系）の項目は名前だけになる。
    #[test]
    fn detail_text_tells_same_named_items_apart_by_their_location() {
        let items = vec![
            row_at("D:\\A", "report.txt", "失敗"),
            row_at("D:\\B", "report.txt", "失敗"),
            row_at("", "report.txt", "スキップ"),
        ];
        let text = detail_text(None, &items, "見出し", &|n| format!("ほか {n} 件"));
        let lines: Vec<&str> = text.split("\r\n").collect();
        assert_eq!(lines[1], "report.txt [D:\\A]: 失敗");
        assert_eq!(lines[2], "report.txt [D:\\B]: 失敗");
        assert_eq!(lines[3], "report.txt: スキップ");
    }

    /// **名前と出所の双方向制御文字は開いて出す。**
    ///
    /// `photo<U+202E>gnp.exe` をそのまま EDIT へ流すと、後続の理由まで逆順に見えて
    /// 「exe を png に見せる」偽装が、エラーを確かめる画面で成立する（#1987 と同じ型）。
    /// `display_safe` は制御文字を可視の置き換えにするので、出力に `U+202E` が残らず、
    /// 元の名前の綴りは残ることを見る。
    #[test]
    fn detail_text_neutralises_bidi_controls_in_names_and_locations() {
        let items = vec![row_at("D:\\in\u{202E}box", "photo\u{202E}gnp.exe", "失敗")];
        let text = detail_text(None, &items, "見出し", &|n| format!("ほか {n} 件"));
        assert!(
            !text.contains('\u{202E}'),
            "双方向制御文字がそのまま残っている: {text:?}"
        );
        assert!(
            text.contains("photo") && text.contains("gnp.exe"),
            "名前の綴りが失われた: {text:?}"
        );
        assert!(text.contains("box"), "出所の綴りが失われた: {text:?}");
        let expected_name = display_safe("photo\u{202E}gnp.exe");
        assert!(
            text.contains(expected_name.as_ref()),
            "名前が display_safe の形になっていない: {text:?}"
        );
    }

    /// 項目数が上限を超えたら、超えた分は並べず件数だけの行にする。
    #[test]
    fn detail_text_caps_the_item_list() {
        let items: Vec<ReportRow> = (0..201)
            .map(|i| row(&format!("f{i}.txt"), "スキップ", ""))
            .collect();
        let text = detail_text(None, &items, "見出し", &|n| format!("ほか {n} 件"));
        let lines: Vec<&str> = text.split("\r\n").collect();
        // 見出し 1 行 + 200 項目 + 残り件数 1 行
        assert_eq!(lines.len(), 1 + MAX_DETAIL_ITEMS + 1);
        assert_eq!(lines.last(), Some(&"ほか 1 件"));
    }

    /// エラーも項目も無ければ空文字。
    #[test]
    fn detail_text_is_empty_when_there_is_nothing_to_say() {
        assert_eq!(detail_text(None, &[], "見出し", &|n| format!("{n}")), "");
    }

    /// 結末は 4 つとも別々のラベルへ写る。
    #[test]
    fn every_outcome_maps_to_its_own_label() {
        let labels = labels();
        let mapped: Vec<&str> = [
            JobOutcome::Succeeded,
            JobOutcome::Incomplete,
            JobOutcome::Failed,
            JobOutcome::Cancelled,
        ]
        .into_iter()
        .map(|outcome| labels.of(outcome))
        .collect();
        assert_eq!(mapped, vec!["成功", "一部未完了", "失敗", "中止"]);
    }

    /// 時刻は秒まで出す。
    #[test]
    fn the_time_column_carries_seconds() {
        let mut history = JobHistory::new();
        history.push(job(1, "コピー", at(7)));

        let rows = history_rows(&history, &labels());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].finished, "2026/09/12 10:30:07");
    }
}
