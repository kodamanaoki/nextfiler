//! 更新チェックの実行判断と結果判定（#803）。
//!
//! 「いま問い合わせてよいか（頻度制限）」と「取得した最新リリースが新版か」を決める。
//! HTTP そのものは [`ReleaseSource`] の実装（infrastructure）が持ち、ここは通信しない。
//!
//! 失敗（オフライン・レート制限・想定外のレスポンス）は **通知せず握りつぶす**。
//! 更新チェックはユーザーが要求した操作ではないため、失敗を可視化する価値がない。

use crate::domain::update_check::{ReleaseInfo, ReleaseSource, is_newer};
use chrono::{DateTime, Duration, Utc};

/// 前回チェックからこの時間が経つまで再問い合わせしない。
pub const CHECK_INTERVAL_HOURS: i64 = 24;

/// 起動時にリリース情報を問い合わせてよいか。
///
/// - `enabled` が `false`（config の `update_check.enabled = false`）なら常に `false`。
/// - `last_checked` は RFC 3339 の文字列（config に保存した前回時刻）。未設定・**解釈できない
///   値・未来の時刻はいずれもチェックする**。壊れた値や時計の巻き戻しで恒久的にチェックが
///   止まる方が、余分に 1 回問い合わせるより困る。
pub fn should_check(enabled: bool, last_checked: Option<&str>, now: DateTime<Utc>) -> bool {
    if !enabled {
        return false;
    }
    let Some(raw) = last_checked else {
        return true;
    };
    let Ok(last) = DateTime::parse_from_rfc3339(raw) else {
        log::warn!("update_check.last_checked is not RFC 3339 ({raw}); checking anyway");
        return true;
    };
    let last = last.with_timezone(&Utc);
    last > now || now - last >= Duration::hours(CHECK_INTERVAL_HOURS)
}

/// 最新リリースを問い合わせ、`current_version` より新しいときだけその情報を返す。
///
/// 取得失敗は `None`（ログのみ）。呼び出し側は背景スレッドで実行すること。
pub fn check_for_update(source: &dyn ReleaseSource, current_version: &str) -> Option<ReleaseInfo> {
    match source.latest_release() {
        Ok(info) if is_newer(&info.tag, current_version) => {
            log::info!("update available: {} (current {current_version})", info.tag);
            Some(info)
        }
        Ok(info) => {
            log::debug!("no update: latest {} (current {current_version})", info.tag);
            None
        }
        Err(e) => {
            // オフライン・レート制限など。ユーザーには見せない。
            log::info!("update check skipped: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::error::AppError;

    fn at(rfc3339: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(rfc3339)
            .unwrap()
            .with_timezone(&Utc)
    }

    struct StubSource(Result<ReleaseInfo, AppError>);

    impl ReleaseSource for StubSource {
        fn latest_release(&self) -> Result<ReleaseInfo, AppError> {
            match &self.0 {
                Ok(info) => Ok(info.clone()),
                Err(e) => Err(AppError::Unknown(e.to_string().into())),
            }
        }
    }

    fn release(tag: &str) -> ReleaseInfo {
        ReleaseInfo {
            tag: tag.to_string(),
            html_url: format!("https://github.com/kodamanaoki/nextfiler/releases/tag/{tag}"),
        }
    }

    #[test]
    fn skips_when_disabled() {
        assert!(!should_check(false, None, at("2026-07-29T00:00:00Z")));
        // 無効なら期間が空いていてもチェックしない。
        assert!(!should_check(
            false,
            Some("2020-01-01T00:00:00Z"),
            at("2026-07-29T00:00:00Z")
        ));
    }

    #[test]
    fn checks_on_first_run() {
        assert!(should_check(true, None, at("2026-07-29T00:00:00Z")));
    }

    #[test]
    fn respects_the_24_hour_interval() {
        let last = "2026-07-28T09:00:00Z";
        // 23 時間 59 分ではまだ問い合わせない。
        assert!(!should_check(true, Some(last), at("2026-07-29T08:59:00Z")));
        // ちょうど 24 時間で問い合わせる。
        assert!(should_check(true, Some(last), at("2026-07-29T09:00:00Z")));
    }

    /// タイムゾーン付きの値も UTC に正規化して比較する。
    #[test]
    fn normalizes_offset_timestamps() {
        // 2026-07-28T18:00:00+09:00 == 2026-07-28T09:00:00Z
        let last = "2026-07-28T18:00:00+09:00";
        assert!(!should_check(true, Some(last), at("2026-07-29T08:59:00Z")));
        assert!(should_check(true, Some(last), at("2026-07-29T09:00:00Z")));
    }

    /// 壊れた値・未来の時刻でチェックが止まらないこと。
    #[test]
    fn checks_when_last_checked_is_broken_or_in_the_future() {
        assert!(should_check(
            true,
            Some("not-a-date"),
            at("2026-07-29T00:00:00Z")
        ));
        assert!(should_check(
            true,
            Some("2030-01-01T00:00:00Z"),
            at("2026-07-29T00:00:00Z")
        ));
    }

    #[test]
    fn reports_only_newer_release() {
        let source = StubSource(Ok(release("v0.2.0")));
        assert_eq!(check_for_update(&source, "0.1.0"), Some(release("v0.2.0")));
    }

    #[test]
    fn reports_nothing_for_same_version() {
        let source = StubSource(Ok(release("v0.1.0")));
        assert_eq!(check_for_update(&source, "0.1.0"), None);
    }

    #[test]
    fn reports_nothing_for_older_release() {
        let source = StubSource(Ok(release("v0.0.9")));
        assert_eq!(check_for_update(&source, "0.1.0"), None);
    }

    /// 取得失敗は握りつぶす（エラーを返さない）。
    #[test]
    fn swallows_source_failure() {
        let source = StubSource(Err(AppError::Unknown("offline".into())));
        assert_eq!(check_for_update(&source, "0.1.0"), None);
    }
}
