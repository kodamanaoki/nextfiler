//! Execution decision and result judgment of the update check (#803).
//!
//! Decides "may we query now (rate limit)" and "is the fetched latest release newer". The HTTP
//! itself belongs to the [`ReleaseSource`] implementation (infrastructure); this module does not
//! communicate.
//!
//! Failures (offline, rate limit, unexpected response) are **swallowed without notification**. The
//! update check is not an operation the user requested, so there is no value in surfacing a
//! failure.

use crate::domain::update_check::{ReleaseInfo, ReleaseSource, is_newer};
use chrono::{DateTime, Duration, Utc};

/// Do not query again until this much time has passed since the previous check.
pub const CHECK_INTERVAL_HOURS: i64 = 24;

/// Whether release information may be queried at startup.
///
/// - If `enabled` is `false` (`update_check.enabled = false` in config), always `false`.
/// - `last_checked` is an RFC 3339 string (the previous time saved in config). **An unset value, an
///   unparsable value, and a future time all lead to a check.** Having the check stopped
///   permanently by a corrupted value or a clock rolled back is worse than one extra query.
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

/// Queries the latest release and returns its information only when it is newer than
/// `current_version`.
///
/// A fetch failure is `None` (log only). The caller must run this on a background thread.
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
            // Offline, rate limit, etc. Not shown to the user.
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
        // When disabled, do not check even if the period has elapsed.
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
        // At 23 hours 59 minutes, do not query yet.
        assert!(!should_check(true, Some(last), at("2026-07-29T08:59:00Z")));
        // Query at exactly 24 hours.
        assert!(should_check(true, Some(last), at("2026-07-29T09:00:00Z")));
    }

    /// A value with a time zone is also normalized to UTC before comparison.
    #[test]
    fn normalizes_offset_timestamps() {
        // 2026-07-28T18:00:00+09:00 == 2026-07-28T09:00:00Z
        let last = "2026-07-28T18:00:00+09:00";
        assert!(!should_check(true, Some(last), at("2026-07-29T08:59:00Z")));
        assert!(should_check(true, Some(last), at("2026-07-29T09:00:00Z")));
    }

    /// The check must not stop on a corrupted value or a future time.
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

    /// A fetch failure is swallowed (no error is returned).
    #[test]
    fn swallows_source_failure() {
        let source = StubSource(Err(AppError::Unknown("offline".into())));
        assert_eq!(check_for_update(&source, "0.1.0"), None);
    }
}
