//! The history of toast notifications (#1411).
//!
//! A toast is dismissed automatically after 3 seconds by default, and once it was gone there was
//! no way to check what it had said. This is a fixed-length ring buffer that accumulates the
//! notifications [`ToastManager::show`] issued as (kind, body, time of occurrence) triples, and
//! [`notification_history_dialog`] lists them.
//!
//! # There is one recording point
//!
//! The only place that creates a toast window is the `CreateWindowExW` in
//! [`ToastManager::show`], and the window class `NextFilerToast` is also confined to that
//! module. All of the roughly 50 callers go through `show()`, so recording at that one place is
//! enough — scattering the recording over as many entry points as there are would let the next
//! caller that gets added silently drop out of the history.
//!
//! # What does not appear in the history
//!
//! `UIState::toast_manager` is initialized after the parent `HWND` is settled, so notifications
//! before that do not go through `show()`. In that state the notifications of `ErrorPresenter`
//! fall back to a modal dialog, and the update notification (#803) and the settings fallback
//! notification (#1290) only leave a log entry and return. **What was not shown as a toast does
//! not appear in the history either** — the history is "a note of the toasts that went away",
//! not a full record of notifications (a persistent operation log is #1449's job).
//!
//! # The body is frozen in the locale at the time of recording
//!
//! What is accumulated is the resolved string; the key and the arguments are not kept
//! ([`ToastOptions`] receives a `String`). It is handled the same way as a displayed toast
//! freezing its colors at creation (#1108): switching the locale does not change the language of
//! rows that are already stacked.
//!
//! [`ToastOptions::click_uri`] is not noted either. The update notification (#803) and the
//! settings fallback notification (#1290) have a destination that opens on click (the release
//! page / the set-aside folder), but **the history cannot take you there** — only the body can be
//! read.
//!
//! [`ToastOptions::click_uri`]: super::toast_notification::ToastOptions::click_uri
//!
//! [`ToastManager::show`]: super::toast_notification::ToastManager::show
//! [`ToastOptions`]: super::toast_notification::ToastOptions
//! [`notification_history_dialog`]: crate::presentation::dialogs::notification_history_dialog

use std::collections::VecDeque;

use chrono::{DateTime, Local};

use super::toast_notification::ToastKind;

/// The maximum number of notifications kept.
///
/// Start with a fixed value (as #1411 proposed). It is not a setting because adding one after
/// someone asks to raise it is cheaper than adding one more setting item that nobody uses.
pub const NOTIFICATION_HISTORY_CAPACITY: usize = 50;

/// The format of the time shown in the list.
///
/// The date-time display across the app (the modified-time column, properties, preview) is
/// aligned on `%Y/%m/%d %H:%M`, but only here it goes **down to the seconds**. Several toasts
/// appearing within the same minute is normal, and with minutes only, rows of the same time
/// would line up and their order could not be read.
const TIME_FORMAT: &str = "%Y/%m/%d %H:%M:%S";

/// One history entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationRecord {
    /// The kind of toast (the "Kind" column of the list).
    pub kind: ToastKind,
    /// The body that was shown (resolved).
    pub message: String,
    /// The time of occurrence.
    pub at: DateTime<Local>,
}

/// A ring buffer that keeps the latest [`NOTIFICATION_HISTORY_CAPACITY`] notifications.
///
/// Not persisted (within the session only).
#[derive(Default)]
pub struct NotificationHistory {
    /// Oldest first. When the capacity is exceeded, entries are dropped from the front (the
    /// oldest).
    entries: VecDeque<NotificationRecord>,
}

impl NotificationHistory {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records the notification that was just shown.
    pub fn push(&mut self, kind: ToastKind, message: impl Into<String>) {
        self.push_at(kind, message, Local::now());
    }

    /// Records with a given time.
    ///
    /// In production [`push`](Self::push) passes `Local::now()`. The time is exposed as an
    /// argument so that the order and the format can be pinned in unit tests **without depending
    /// on the current time**.
    pub fn push_at(&mut self, kind: ToastKind, message: impl Into<String>, at: DateTime<Local>) {
        // When the capacity is reached, drop from the oldest. It is a `while` so that even if a
        // change lowers the capacity, the overflow is drained in one go (an `if` would reduce
        // the count by only one at a time).
        while self.entries.len() >= NOTIFICATION_HISTORY_CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back(NotificationRecord {
            kind,
            message: message.into(),
            at,
        });
    }

    /// Iterates newest first (the order of the list).
    pub fn newest_first(&self) -> impl DoubleEndedIterator<Item = &NotificationRecord> {
        self.entries.iter().rev()
    }
}

/// The display names of the kinds. The caller resolves the i18n and passes the result here (the
/// same shape as `transfer_report_controller::ReportLabels`).
pub struct KindLabels<'a> {
    pub info: &'a str,
    pub success: &'a str,
    pub warning: &'a str,
    pub error: &'a str,
}

impl KindLabels<'_> {
    /// The display name for a kind.
    pub fn of(&self, kind: ToastKind) -> &str {
        match kind {
            ToastKind::Info => self.info,
            ToastKind::Success => self.success,
            ToastKind::Warning => self.warning,
            ToastKind::Error => self.error,
        }
    }
}

/// One row of the list ("Time / Kind / Message").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRow {
    pub time: String,
    pub kind: String,
    pub message: String,
}

/// Builds the rows of the list **newest first**.
///
/// It is a pure function separated from the dialog body so that the order and the format can be
/// pinned in unit tests without creating Win32 controls (the same shape as
/// `transfer_report_dialog` / `sync_preview_dialog` / `file_verify_dialog`).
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

    /// A fixed time for tests. With `Local::now()` the format check would depend on the time of
    /// the run.
    fn at(second: u32) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 8, 30, 9, 5, second)
            .single()
            .expect("the fixed date and time are not unique in local time")
    }

    fn labels() -> KindLabels<'static> {
        KindLabels {
            info: "I",
            success: "S",
            warning: "W",
            error: "E",
        }
    }

    /// Nothing is dropped up to the capacity.
    #[test]
    fn it_keeps_every_entry_up_to_the_capacity() {
        let mut history = NotificationHistory::new();
        for index in 0..NOTIFICATION_HISTORY_CAPACITY {
            history.push_at(ToastKind::Info, format!("{index}"), at(0));
        }
        let rows = history_rows(&history, &labels());
        assert_eq!(rows.len(), NOTIFICATION_HISTORY_CAPACITY);
        // The oldest ("0") is still there = nothing is dropped at exactly the capacity.
        assert_eq!(rows.last().map(|r| r.message.as_str()), Some("0"));
    }

    /// Once the capacity is exceeded, entries drop **from the oldest**. The count does not grow.
    #[test]
    fn it_drops_the_oldest_entry_once_the_capacity_is_exceeded() {
        let mut history = NotificationHistory::new();
        for index in 0..=NOTIFICATION_HISTORY_CAPACITY {
            history.push_at(ToastKind::Info, format!("{index}"), at(0));
        }
        let messages: Vec<String> = history_rows(&history, &labels())
            .into_iter()
            .map(|r| r.message)
            .collect();
        assert_eq!(
            messages.len(),
            NOTIFICATION_HISTORY_CAPACITY,
            "the count stays at the capacity even when it is exceeded"
        );
        assert!(
            !messages.contains(&"0".to_string()),
            "the oldest entry was not dropped: {messages:?}"
        );
        assert!(
            messages.contains(&NOTIFICATION_HISTORY_CAPACITY.to_string()),
            "the newest entry is missing: {messages:?}"
        );
    }

    /// The list is newest first. If it were shown in the order stacked, seeing the latest
    /// notification would mean scrolling to the very bottom every time.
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

    /// The time goes down to the seconds. With minutes only, the order of notifications shown
    /// within the same minute cannot be read.
    #[test]
    fn the_time_column_carries_seconds() {
        let mut history = NotificationHistory::new();
        history.push_at(ToastKind::Warning, "何か", at(7));

        let rows = history_rows(&history, &labels());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].time, "2026/08/30 09:05:07");
    }

    /// All four kinds map to separate labels. If even one is mixed up, an error turns into
    /// information and a "notification that must not be missed" gets buried in the list.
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

    /// The kind also lands in the row as is (it is pointless for `of` to be right if building the
    /// row drops it).
    #[test]
    fn rows_carry_the_kind_label() {
        let mut history = NotificationHistory::new();
        history.push_at(ToastKind::Error, "失敗した", at(0));

        let rows = history_rows(&history, &labels());
        assert_eq!(rows[0].kind, "E");
    }

    /// An empty history produces 0 rows. The dialog switches to its empty display by looking at
    /// this.
    #[test]
    fn an_empty_history_produces_no_rows() {
        let history = NotificationHistory::new();
        assert!(history_rows(&history, &labels()).is_empty());
    }
}
