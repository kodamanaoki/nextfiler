//! トースト通知の履歴（#1411）。
//!
//! トーストは既定 3 秒で自動消去され、消えた後に内容を確かめる手段が無かった。ここは
//! [`ToastManager::show`] が出した通知を種別・本文・発生時刻の組で溜めておく固定長の
//! リングバッファで、[`notification_history_dialog`] が一覧に出す。
//!
//! # 記録点は 1 つ
//!
//! トーストのウィンドウを作るのは [`ToastManager::show`] の `CreateWindowExW` だけで、
//! ウィンドウクラス `NextFilerToast` もそのモジュールに閉じている。約 50 か所ある
//! 呼び出し元はすべて `show()` を通るので、記録もそこ 1 か所で足りる——入口の数だけ
//! 記録を散らすと、次に足された呼び出し元が黙って履歴から漏れる。
//!
//! # 履歴に載らないもの
//!
//! `UIState::toast_manager` は親 `HWND` の確定後に初期化されるため、それより前の通知は
//! `show()` を通らない。`ErrorPresenter::notify` はその状態ではモーダルダイアログへ
//! フォールバックし、更新通知（#803）と設定フォールバック通知（#1290）はログだけ残して
//! 返る。**トーストとして出なかったものは履歴にも載らない**——履歴は「消えたトーストの
//! 控え」であって、通知の全記録ではない（永続的な操作ログは #1449 の担当）。
//!
//! # 本文は記録時のロケールで凍る
//!
//! 溜めるのは解決済みの文字列で、キーと引数は持たない（[`ToastOptions`] が受け取るのが
//! `String` のため）。表示中のトーストが作成時の配色を凍結する（#1108）のと同じ扱いで、
//! ロケールを切り替えても既に積んだ行の言語は変わらない。
//!
//! [`ToastManager::show`]: super::toast_notification::ToastManager::show
//! [`ToastOptions`]: super::toast_notification::ToastOptions
//! [`notification_history_dialog`]: crate::presentation::dialogs::notification_history_dialog

use std::collections::VecDeque;

use chrono::{DateTime, Local};

use super::toast_notification::ToastKind;

/// 保持する通知の上限件数。
///
/// 固定値から始める（#1411 の提案どおり）。設定にしないのは、増やしたいという要望が
/// 出てから足すほうが、使われない設定項目を 1 つ増やすより安いため。
pub const NOTIFICATION_HISTORY_CAPACITY: usize = 50;

/// 一覧に出す時刻の書式。
///
/// アプリ全体の日時表示（更新日時の列・プロパティ・プレビュー）は `%Y/%m/%d %H:%M` で
/// 揃えてあるが、ここだけ**秒まで**出す。同じ 1 分の中に複数のトーストが出るのは普通で、
/// 分までだと同時刻の行が並んで前後関係が読めなくなる。
const TIME_FORMAT: &str = "%Y/%m/%d %H:%M:%S";

/// 履歴 1 件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationRecord {
    /// トーストの種別（一覧の「種別」列）。
    pub kind: ToastKind,
    /// 表示した本文（解決済み）。
    pub message: String,
    /// 発生時刻。
    pub at: DateTime<Local>,
}

/// 直近 [`NOTIFICATION_HISTORY_CAPACITY`] 件の通知を保持するリングバッファ。
///
/// 永続化はしない（セッション内のみ）。
#[derive(Default)]
pub struct NotificationHistory {
    /// 古い順。上限を超えたら先頭（最古）から落とす。
    entries: VecDeque<NotificationRecord>,
}

impl NotificationHistory {
    pub fn new() -> Self {
        Self::default()
    }

    /// いま出した通知を記録する。
    pub fn push(&mut self, kind: ToastKind, message: impl Into<String>) {
        self.push_at(kind, message, Local::now());
    }

    /// 時刻を指定して記録する。
    ///
    /// 実運用では [`push`](Self::push) が `Local::now()` を渡す。時刻を引数に出しておくのは、
    /// 並び順と書式を**現在時刻に依存せず**単体テストで固定できるようにするため。
    pub fn push_at(&mut self, kind: ToastKind, message: impl Into<String>, at: DateTime<Local>) {
        // 上限に達していたら最古から落とす。`while` なのは上限を下げる改修が入っても
        // 溢れたぶんを 1 回で吐けるようにするため（`if` だと 1 件ずつしか減らない）。
        while self.entries.len() >= NOTIFICATION_HISTORY_CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back(NotificationRecord {
            kind,
            message: message.into(),
            at,
        });
    }

    /// 保持している件数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 1 件も無いか。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 新しい順に走査する（一覧の並び順）。
    pub fn newest_first(&self) -> impl DoubleEndedIterator<Item = &NotificationRecord> {
        self.entries.iter().rev()
    }
}

/// 種別の表示名。i18n の解決は呼び出し側で済ませてここへ渡す
/// （`transfer_report_controller::ReportLabels` と同じ形）。
pub struct KindLabels<'a> {
    pub info: &'a str,
    pub success: &'a str,
    pub warning: &'a str,
    pub error: &'a str,
}

impl KindLabels<'_> {
    /// 種別に対応する表示名。
    pub fn of(&self, kind: ToastKind) -> &str {
        match kind {
            ToastKind::Info => self.info,
            ToastKind::Success => self.success,
            ToastKind::Warning => self.warning,
            ToastKind::Error => self.error,
        }
    }
}

/// 一覧の 1 行（「時刻 / 種別 / 内容」）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRow {
    pub time: String,
    pub kind: String,
    pub message: String,
}

/// 一覧の行を**新しい順**に組む。
///
/// Win32 のコントロールを作らずに並びと書式を単体テストで押さえられるよう、ダイアログ本体
/// から切り離した純粋関数にしてある（`transfer_report_dialog` / `sync_preview_dialog` /
/// `file_verify_dialog` と同じ形）。
pub fn history_rows(history: &NotificationHistory, labels: &KindLabels<'_>) -> Vec<HistoryRow> {
    history
        .newest_first()
        .map(|record| HistoryRow {
            time: record.at.format(TIME_FORMAT).to_string(),
            kind: labels.of(record.kind).to_string(),
            message: record.message.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    /// テスト用の固定時刻。`Local::now()` を使うと書式の検査が実行時刻に依存する。
    fn at(second: u32) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 8, 30, 9, 5, second)
            .single()
            .expect("固定の日時がローカル時間で一意に決まらない")
    }

    fn labels() -> KindLabels<'static> {
        KindLabels {
            info: "I",
            success: "S",
            warning: "W",
            error: "E",
        }
    }

    /// 上限までは 1 件も落とさない。
    #[test]
    fn it_keeps_every_entry_up_to_the_capacity() {
        let mut history = NotificationHistory::new();
        for index in 0..NOTIFICATION_HISTORY_CAPACITY {
            history.push_at(ToastKind::Info, format!("{index}"), at(0));
        }
        assert_eq!(history.len(), NOTIFICATION_HISTORY_CAPACITY);
        let rows = history_rows(&history, &labels());
        assert_eq!(rows.len(), NOTIFICATION_HISTORY_CAPACITY);
        // 最古（"0"）がまだ居る＝上限ちょうどでは落とさない。
        assert_eq!(rows.last().map(|r| r.message.as_str()), Some("0"));
    }

    /// 上限を超えたら**最古から**落ちる。件数は増えない。
    #[test]
    fn it_drops_the_oldest_entry_once_the_capacity_is_exceeded() {
        let mut history = NotificationHistory::new();
        for index in 0..=NOTIFICATION_HISTORY_CAPACITY {
            history.push_at(ToastKind::Info, format!("{index}"), at(0));
        }
        assert_eq!(
            history.len(),
            NOTIFICATION_HISTORY_CAPACITY,
            "上限を超えても件数は上限のまま"
        );
        let messages: Vec<String> = history_rows(&history, &labels())
            .into_iter()
            .map(|r| r.message)
            .collect();
        assert!(
            !messages.contains(&"0".to_string()),
            "最古の 1 件が落ちていない: {messages:?}"
        );
        assert!(
            messages.contains(&NOTIFICATION_HISTORY_CAPACITY.to_string()),
            "最新の 1 件が入っていない: {messages:?}"
        );
    }

    /// 一覧は新しい順。積んだ順のまま出すと、直近の通知を見るのに毎回いちばん下まで
    /// スクロールすることになる。
    #[test]
    fn rows_are_listed_newest_first() {
        let mut history = NotificationHistory::new();
        history.push_at(ToastKind::Info, "1 番目", at(1));
        history.push_at(ToastKind::Success, "2 番目", at(2));
        history.push_at(ToastKind::Error, "3 番目", at(3));

        let rows = history_rows(&history, &labels());
        let messages: Vec<&str> = rows.iter().map(|r| r.message.as_str()).collect();
        assert_eq!(messages, vec!["3 番目", "2 番目", "1 番目"]);
    }

    /// 時刻は秒まで出す。分までだと同じ 1 分に出た通知の前後関係が読めない。
    #[test]
    fn the_time_column_carries_seconds() {
        let mut history = NotificationHistory::new();
        history.push_at(ToastKind::Warning, "何か", at(7));

        let rows = history_rows(&history, &labels());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].time, "2026/08/30 09:05:07");
    }

    /// 種別は 4 つとも別々のラベルへ写る。1 つでも取り違えると、エラーが情報に化けて
    /// 「見逃すと困る通知」が一覧の中で埋もれる。
    #[test]
    fn every_kind_maps_to_its_own_label() {
        let labels = labels();
        let mapped: Vec<&str> = [
            ToastKind::Info,
            ToastKind::Success,
            ToastKind::Warning,
            ToastKind::Error,
        ]
        .into_iter()
        .map(|kind| labels.of(kind))
        .collect();
        assert_eq!(mapped, vec!["I", "S", "W", "E"]);
    }

    /// 種別は行にもそのまま載る（`of` が正しくても行の組み立てで落とせば意味がない）。
    #[test]
    fn rows_carry_the_kind_label() {
        let mut history = NotificationHistory::new();
        history.push_at(ToastKind::Error, "失敗した", at(0));

        let rows = history_rows(&history, &labels());
        assert_eq!(rows[0].kind, "E");
    }

    /// 空の履歴は 0 行。ダイアログ側の空表示はこれを見て切り替える。
    #[test]
    fn an_empty_history_produces_no_rows() {
        let history = NotificationHistory::new();
        assert!(history.is_empty());
        assert_eq!(history.len(), 0);
        assert!(history_rows(&history, &labels()).is_empty());
    }
}
