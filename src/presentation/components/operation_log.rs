//! 永続操作ログ（#1449）の UI 側の純粋な部分。
//!
//! 完了ジョブのセッション内履歴（#2020、[`job_history`](super::job_history)）と同じ材料
//! （[`CompletedJob`]）に、ジョブ自身が宣言した対象（[`OperationSubjects`]。完了通知が運ぶ）と
//! 出どころ（通常 / 取り消し / やり直し）を足して 1 件を組む。記録点は
//! `FileOperationController::handle_file_op_complete` の 1 か所で、そこが 1 か所であることは
//! `tests/operation_log_record_point_test.rs` が縛る。
//!
//! # セッション内履歴との関係
//!
//! 両方に載せたままにする。あちらはジョブ一覧の下段で `JobId` と結び付いた「直近の結果」で、
//! こちらは再起動をまたいで残る「何がどこへ行ったか」の記録。載る集合も違う——こちらは
//! `log_subjects()` が `Some` のジョブ（実体を変えうるもの）だけで、ハッシュ計算や重複検索は
//! 載せない。
//!
//! # 載らないもの
//!
//! `JobManager` を通らない操作（シェルの右クリックメニューの動詞、他アプリが行った操作）。

use crate::application::operation_log::{
    LogOrigin, LogOutcome, OperationLogEntry, OperationSubjects,
};
use crate::presentation::components::job_history::{CompletedJob, JobOutcome};
use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

/// 完了したジョブの Undo 文脈から出どころを決める。
///
/// **文脈を消費する前に読むこと**（`UndoController::handle_completion` が取り除く）。文脈が
/// 無いジョブ（恒久削除・圧縮など、Undo の対象外）は通常の操作。
pub fn origin_of(context: Option<&JobHistoryContext>) -> LogOrigin {
    match context {
        Some(JobHistoryContext::Undo(_)) => LogOrigin::Undo,
        Some(JobHistoryContext::Redo(_)) => LogOrigin::Redo,
        _ => LogOrigin::Forward,
    }
}

/// セッション内履歴の結末を、永続化する値へ写す。
pub fn log_outcome(outcome: JobOutcome) -> LogOutcome {
    match outcome {
        JobOutcome::Succeeded => LogOutcome::Succeeded,
        JobOutcome::Incomplete => LogOutcome::Incomplete,
        JobOutcome::Failed => LogOutcome::Failed,
        JobOutcome::Cancelled => LogOutcome::Cancelled,
    }
}

/// 記録 1 件を組む。時刻はセッション内履歴と同じ完了時刻を使う。
pub fn entry_from(
    record: &CompletedJob,
    origin: LogOrigin,
    subjects: OperationSubjects,
) -> OperationLogEntry {
    OperationLogEntry {
        at: record.at.to_rfc3339(),
        operation: record.operation.clone(),
        origin,
        outcome: log_outcome(record.outcome),
        target: record.target.clone(),
        items: subjects.items,
        total: subjects.total,
        destination: subjects.destination,
        detail: record.detail.clone(),
    }
}

/// 完了したジョブ 1 件を永続操作ログへ記録する（書き込みスレッドへ投函するだけ）。
///
/// 記録点（`handle_file_op_complete`）から呼ぶ**唯一の口**で、書き込み口の
/// `record_configured` を呼ぶのもここだけ（`tests/operation_log_record_point_test.rs`）。
/// テストでは [`capture_records`] で書き込み口の代わりに積み、記録点が何を組んだかを見る。
pub fn record_completed_job(entry: OperationLogEntry) {
    #[cfg(test)]
    if CAPTURED.with(|c| {
        let mut c = c.borrow_mut();
        match c.as_mut() {
            Some(list) => {
                list.push(entry.clone());
                true
            }
            None => false,
        }
    }) {
        return;
    }
    crate::infrastructure::operation_log_repository::OperationLogWriter::global()
        .record_configured(entry);
}

#[cfg(test)]
thread_local! {
    static CAPTURED: std::cell::RefCell<Option<Vec<OperationLogEntry>>> =
        const { std::cell::RefCell::new(None) };
}

/// テスト用: `f` の間に記録された分を、書き込み口へ流さずに集めて返す（このスレッドだけ）。
#[cfg(test)]
pub fn capture_records(f: impl FnOnce()) -> Vec<OperationLogEntry> {
    CAPTURED.with(|c| *c.borrow_mut() = Some(Vec::new()));
    f();
    CAPTURED.with(|c| c.borrow_mut().take().unwrap_or_default())
}

/// 一覧・詳細・エクスポートに使う文言。i18n は呼び出し側が解決してここへ渡す
/// （`job_history::OutcomeLabels` と同じ形。この関数群の中では `fl!` を引かない）。
pub struct LogLabels<'a> {
    pub forward: &'a str,
    pub undo: &'a str,
    pub redo: &'a str,
    pub succeeded: &'a str,
    pub incomplete: &'a str,
    pub failed: &'a str,
    pub cancelled: &'a str,
    /// 対象の要約が無い操作で、先頭の項目名に「ほか N 件」を添える（`(先頭, N)`）。
    pub target_many: &'a dyn Fn(&str, usize) -> String,
    /// 詳細の「宛先: …」の行。
    pub destination: &'a dyn Fn(&str) -> String,
    /// 詳細の「対象（N 件）:」の見出し。
    pub items_heading: &'a dyn Fn(usize) -> String,
    /// 上限で記録しなかった項目の件数の行。
    pub truncated: &'a dyn Fn(usize) -> String,
}

impl LogLabels<'_> {
    fn origin(&self, origin: LogOrigin) -> &str {
        match origin {
            LogOrigin::Forward => self.forward,
            LogOrigin::Undo => self.undo,
            LogOrigin::Redo => self.redo,
        }
    }

    fn outcome(&self, outcome: LogOutcome) -> &str {
        match outcome {
            LogOutcome::Succeeded => self.succeeded,
            LogOutcome::Incomplete => self.incomplete,
            LogOutcome::Failed => self.failed,
            LogOutcome::Cancelled => self.cancelled,
        }
    }
}

/// 一覧の 1 行（詳細とエクスポートの本文も持つ）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogRow {
    pub time: String,
    pub operation: String,
    pub origin: String,
    pub outcome: String,
    pub target: String,
    /// 詳細の EDIT へ流す本文（CRLF 区切り）。
    pub detail: String,
    /// 検索に当てる全文を小文字にしたもの。打鍵のたびに全行を組み直さないよう、行を組むときに
    /// 1 回だけ作る（保持件数は最大 100000 件、1 件の詳細は最大 1000 パス）。
    search_text: String,
}

/// 一覧に出す時刻の書式。セッション内履歴・通知履歴と同じく秒まで。
const TIME_FORMAT: &str = "%Y/%m/%d %H:%M:%S";

/// 記録（古い順）から、**新しい順**に最大 `max` 件の行を組む。
///
/// 書き込みスレッドは上限を少し超えてから書き直す（毎回の書き直しを避けるため）ので、ファイル
/// には上限より多く残っていることがある。見せるのは設定どおりの件数に揃える。
pub fn newest_rows(
    entries: &[OperationLogEntry],
    max: usize,
    labels: &LogLabels<'_>,
) -> Vec<LogRow> {
    entries
        .iter()
        .rev()
        .take(max)
        .map(|entry| row_of(entry, labels))
        .collect()
}

fn row_of(entry: &OperationLogEntry, labels: &LogLabels<'_>) -> LogRow {
    use crate::domain::suspicious_name::display_safe;

    let time = entry
        .at_local()
        .map(|at| at.format(TIME_FORMAT).to_string())
        .unwrap_or_else(|| entry.at.clone());
    // 要約はラベルが `display_safe` を通して組んだもの。無い操作（削除・属性変更など）は
    // 先頭の項目名から組む——名前は未加工なのでここで通す（#1987）。
    let target = if !entry.target.is_empty() {
        entry.target.clone()
    } else {
        match entry.items.first() {
            Some(first) if entry.total > 1 => {
                (labels.target_many)(&display_safe(&first.name), entry.total - 1)
            }
            Some(first) => display_safe(&first.name).into_owned(),
            None => String::new(),
        }
    };
    let mut row = LogRow {
        time,
        operation: entry.operation.clone(),
        origin: labels.origin(entry.origin).to_string(),
        outcome: labels.outcome(entry.outcome).to_string(),
        target,
        detail: detail_text(entry, labels),
        search_text: String::new(),
    };
    row.search_text = [
        row.time.as_str(),
        row.operation.as_str(),
        row.origin.as_str(),
        row.outcome.as_str(),
        row.target.as_str(),
        row.detail.as_str(),
    ]
    .join("\n")
    .to_lowercase();
    row
}

/// 詳細の本文。宛先、対象のフルパス（改名は `前 → 後`）、記録しなかった件数、エラー本文の順。
///
/// **パスは [`display_safe`](crate::domain::suspicious_name::display_safe) を通す**（#1987）。
/// 名前やパスに `U+202E` が残ると、EDIT の中で後続の行まで逆順に見え、「消えたファイルの
/// 行方」を確かめる画面で行き先を偽装できる。
fn detail_text(entry: &OperationLogEntry, labels: &LogLabels<'_>) -> String {
    use crate::domain::suspicious_name::display_safe;

    let mut lines: Vec<String> = Vec::new();
    if let Some(dest) = &entry.destination {
        lines.push((labels.destination)(&display_safe(dest)));
    }
    if !entry.items.is_empty() {
        lines.push((labels.items_heading)(entry.total.max(entry.items.len())));
        for item in &entry.items {
            let mut line = display_safe(&item.path).into_owned();
            if let Some(to) = &item.to {
                line.push_str(" \u{2192} ");
                line.push_str(&display_safe(to));
            }
            lines.push(line);
        }
        let dropped = entry.total.saturating_sub(entry.items.len());
        if dropped > 0 {
            lines.push((labels.truncated)(dropped));
        }
    }
    if !entry.detail.is_empty() {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        // エラー本文には運ばれなかった項目の名前が入る（セッション内履歴の `detail_text` が
        // 組んだもの）。名前と同じく双方向制御文字を開く——記録は再起動をまたいで読まれるので、
        // 記録した版がどう組んだかに頼らない。
        lines.push(display_safe(&entry.detail).into_owned());
    }
    lines.join("\r\n")
}

/// 検索語に当たる行か。空白で区切った語を**すべて**含む行（AND）で、大文字小文字を区別しない。
/// 当てるのは一覧に見えている列と詳細の全文（フルパス・宛先・エラー本文）——「消えたファイル」
/// を名前やフォルダーで引けることが目的なので、一覧の要約だけを見ては足りない。
pub fn matches(row: &LogRow, query: &str) -> bool {
    query
        .split_whitespace()
        .all(|word| row.search_text.contains(&word.to_lowercase()))
}

/// 検索語に当たる行の添字（並びは保つ）。空の検索語は全件。
pub fn filter_indices(rows: &[LogRow], query: &str) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter(|(_, row)| matches(row, query))
        .map(|(index, _)| index)
        .collect()
}

/// エクスポートの本文。1 件をタブ区切りの見出し行（時刻・種別・経緯・結果・対象）と、
/// 詳細を 1 段字下げした行で書き、件の間を空行で区切る。行区切りは CRLF（メモ帳でそのまま
/// 読めるように）。詳細は [`detail_text`] で `display_safe` を通した後のもの。
pub fn export_text(rows: &[&LogRow]) -> String {
    let mut out = String::new();
    for (index, row) in rows.iter().enumerate() {
        if index > 0 {
            out.push_str("\r\n");
        }
        out.push_str(
            &[
                row.time.as_str(),
                row.operation.as_str(),
                row.origin.as_str(),
                row.outcome.as_str(),
                row.target.as_str(),
            ]
            .join("\t"),
        );
        out.push_str("\r\n");
        for line in row.detail.split("\r\n").filter(|l| !l.is_empty()) {
            out.push('\t');
            out.push_str(line);
            out.push_str("\r\n");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::job_manager::JobId;
    use crate::application::operation_log::SubjectItem;
    use chrono::{Local, TimeZone};
    use std::path::Path;

    fn completed(outcome: JobOutcome) -> CompletedJob {
        CompletedJob {
            id: JobId::from_raw(7),
            operation: "削除".to_string(),
            target: "a.txt ほか 1 件".to_string(),
            outcome,
            detail: "理由".to_string(),
            at: Local
                .with_ymd_and_hms(2026, 10, 18, 9, 5, 3)
                .single()
                .expect("固定の日時がローカル時間で一意に決まらない"),
        }
    }

    /// 文脈の無いジョブ（恒久削除など）と前向きの文脈は「通常」。
    #[test]
    fn jobs_without_an_undo_context_are_forward() {
        assert_eq!(origin_of(None), LogOrigin::Forward);
    }

    /// 取り消し・やり直しの文脈はそれぞれの出どころになり、前向きの文脈は「通常」。
    #[test]
    fn undo_and_redo_contexts_name_their_origin() {
        use crate::presentation::windows::window_state::undo_controller::{
            HistoryEntry, OperationRecord,
        };
        let entry = || HistoryEntry::from(OperationRecord::Opaque { op_type: 0 });
        assert_eq!(
            origin_of(Some(&JobHistoryContext::Undo(entry()))),
            LogOrigin::Undo
        );
        assert_eq!(
            origin_of(Some(&JobHistoryContext::Redo(entry()))),
            LogOrigin::Redo
        );
        assert_eq!(
            origin_of(Some(&JobHistoryContext::Forward(OperationRecord::Opaque {
                op_type: 0
            }))),
            LogOrigin::Forward
        );
    }

    /// 1 件には対象・宛先・結末・時刻がすべて載る。
    #[test]
    fn entry_carries_the_subjects_and_the_record() {
        let subjects = OperationSubjects::new(
            [
                SubjectItem::of("a.txt", Path::new("C:\\w\\a.txt")),
                SubjectItem::of("b.txt", Path::new("C:\\w\\b.txt")),
            ],
            Some(Path::new("D:\\dst")),
        );
        let entry = entry_from(&completed(JobOutcome::Failed), LogOrigin::Undo, subjects);
        assert_eq!(entry.operation, "削除");
        assert_eq!(entry.origin, LogOrigin::Undo);
        assert_eq!(entry.outcome, LogOutcome::Failed);
        assert_eq!(entry.target, "a.txt ほか 1 件");
        assert_eq!(entry.items.len(), 2);
        assert_eq!(entry.items[1].path, "C:\\w\\b.txt");
        assert_eq!(entry.total, 2);
        assert_eq!(entry.destination.as_deref(), Some("D:\\dst"));
        assert_eq!(entry.detail, "理由");
        let at = entry.at_local().expect("RFC 3339 として読み戻せない");
        assert_eq!(
            at.format("%Y/%m/%d %H:%M:%S").to_string(),
            "2026/10/18 09:05:03"
        );
    }

    /// 結末は 4 つとも別々の値へ写る。
    #[test]
    fn every_outcome_maps_to_its_own_log_value() {
        let mapped: Vec<LogOutcome> = [
            JobOutcome::Succeeded,
            JobOutcome::Incomplete,
            JobOutcome::Failed,
            JobOutcome::Cancelled,
        ]
        .into_iter()
        .map(log_outcome)
        .collect();
        assert_eq!(
            mapped,
            vec![
                LogOutcome::Succeeded,
                LogOutcome::Incomplete,
                LogOutcome::Failed,
                LogOutcome::Cancelled
            ]
        );
    }

    fn labels() -> LogLabels<'static> {
        LogLabels {
            forward: "通常",
            undo: "取り消し",
            redo: "やり直し",
            succeeded: "成功",
            incomplete: "一部未転送",
            failed: "失敗",
            cancelled: "中止",
            target_many: &|first, n| format!("{first} ほか {n} 件"),
            destination: &|path| format!("宛先: {path}"),
            items_heading: &|n| format!("対象（{n} 件）:"),
            truncated: &|n| format!("ほか {n} 件は記録していません。"),
        }
    }

    fn entry(at: &str, operation: &str, items: &[(&str, &str)]) -> OperationLogEntry {
        OperationLogEntry {
            at: at.to_string(),
            operation: operation.to_string(),
            origin: LogOrigin::Forward,
            outcome: LogOutcome::Succeeded,
            target: String::new(),
            items: items
                .iter()
                .map(|(name, path)| SubjectItem::of(*name, Path::new(path)))
                .collect(),
            total: items.len(),
            destination: None,
            detail: String::new(),
        }
    }

    /// 新しい順に並び、上限を超えた古い分は出さない。
    #[test]
    fn rows_are_newest_first_and_capped() {
        let entries = vec![
            entry("2026-10-18T09:00:01+09:00", "1", &[]),
            entry("2026-10-18T09:00:02+09:00", "2", &[]),
            entry("2026-10-18T09:00:03+09:00", "3", &[]),
        ];
        let rows = newest_rows(&entries, 2, &labels());
        let ops: Vec<&str> = rows.iter().map(|r| r.operation.as_str()).collect();
        assert_eq!(ops, vec!["3", "2"]);
        assert_eq!(rows[0].time, "2026/10/18 09:00:03");
    }

    /// 要約の無い操作（削除など）は先頭の項目名と残りの件数で対象を出す。
    #[test]
    fn target_falls_back_to_the_first_item() {
        let one = entry("x", "削除", &[("a.txt", "C:\\w\\a.txt")]);
        let many = entry(
            "x",
            "削除",
            &[("a.txt", "C:\\w\\a.txt"), ("b.txt", "C:\\w\\b.txt")],
        );
        let rows = newest_rows(&[one, many], 10, &labels());
        assert_eq!(rows[0].target, "a.txt ほか 1 件");
        assert_eq!(rows[1].target, "a.txt");
        // 読めない時刻はそのまま出す（行を落とさない）。
        assert_eq!(rows[0].time, "x");
    }

    /// 詳細は宛先・フルパス（改名は前 → 後）・記録しなかった件数・エラー本文を持つ。
    #[test]
    fn detail_lists_full_paths_and_what_was_left_out() {
        let mut e = entry("x", "改名", &[]);
        e.items = vec![SubjectItem::renamed(
            "new.txt",
            Path::new("C:\\w\\old.txt"),
            Path::new("C:\\w\\new.txt"),
        )];
        e.total = 3;
        e.destination = Some("D:\\dst".to_string());
        e.detail = "アクセスが拒否されました".to_string();
        let row = &newest_rows(&[e], 10, &labels())[0];
        let lines: Vec<&str> = row.detail.split("\r\n").collect();
        assert_eq!(
            lines,
            vec![
                "宛先: D:\\dst",
                "対象（3 件）:",
                "C:\\w\\old.txt \u{2192} C:\\w\\new.txt",
                "ほか 2 件は記録していません。",
                "",
                "アクセスが拒否されました",
            ]
        );
    }

    /// パスと名前の双方向制御文字は開いて出す（行き先の偽装を防ぐ。#1987）。
    #[test]
    fn detail_and_target_neutralise_bidi_controls() {
        let e = entry(
            "x",
            "削除",
            &[(
                "photo\u{202E}gnp.exe",
                "C:\\in\u{202E}box\\photo\u{202E}gnp.exe",
            )],
        );
        let row = &newest_rows(&[e], 10, &labels())[0];
        assert!(!row.detail.contains('\u{202E}'), "{:?}", row.detail);
        assert!(!row.target.contains('\u{202E}'), "{:?}", row.target);
        assert!(
            row.detail.contains("gnp.exe"),
            "綴りが失われた: {:?}",
            row.detail
        );
    }

    /// 検索は詳細のフルパスにも当たり、大文字小文字を区別せず、空白区切りは AND。
    #[test]
    fn search_matches_paths_case_insensitively_with_and_semantics() {
        let entries = vec![
            entry("x", "削除", &[("Report.TXT", "C:\\Work\\Report.TXT")]),
            entry("x", "コピー", &[("other.txt", "D:\\x\\other.txt")]),
        ];
        let rows = newest_rows(&entries, 10, &labels());
        let hit = |q: &str| -> Vec<String> {
            filter_indices(&rows, q)
                .into_iter()
                .map(|i| rows[i].operation.clone())
                .collect()
        };
        assert_eq!(hit("c:\\work"), vec!["削除"]);
        assert_eq!(hit("report 削除"), vec!["削除"]);
        assert!(hit("report コピー").is_empty());
        assert_eq!(hit("  ").len(), 2, "空の検索語は全件");
    }

    /// エクスポートは件ごとにタブ区切りの見出しと字下げした詳細、件の間に空行、CRLF。
    #[test]
    fn export_writes_one_block_per_row() {
        let entries = vec![
            entry(
                "2026-10-18T09:00:01+09:00",
                "削除",
                &[("a.txt", "C:\\w\\a.txt")],
            ),
            entry("2026-10-18T09:00:02+09:00", "作成", &[]),
        ];
        let rows = newest_rows(&entries, 10, &labels());
        let refs: Vec<&LogRow> = rows.iter().collect();
        let text = export_text(&refs);
        assert_eq!(
            text,
            "2026/10/18 09:00:02\t作成\t通常\t成功\t\r\n\
             \r\n\
             2026/10/18 09:00:01\t削除\t通常\t成功\ta.txt\r\n\
             \t対象（1 件）:\r\n\
             \tC:\\w\\a.txt\r\n"
        );
    }
}
