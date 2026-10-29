//! The pure logic of the update check (#803) — version comparison of release tags and the
//! abstraction of the source.
//!
//! The implementation (HTTP) that fetches the latest release from GitHub Releases is on the
//! infrastructure side, and this module holds only "how to interpret a tag string and which is
//! newer". Placing the judgment in domain lets the boundaries of version comparison be tested
//! without communication.
//!
//! The scope is notification only. It does no downloading or self-replacement (self-update).

use crate::domain::error::AppError;

/// A release version holding only the 3 numbers `major.minor.patch`.
///
/// The derived `Ord` is a lexicographic comparison in declaration order (major → minor → patch), so
/// it can be used as is to judge newer or older.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReleaseVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl ReleaseVersion {
    /// Interprets a release tag (`v1.2.3` / `1.2.3` / `v1.2`). `None` if it cannot be interpreted.
    ///
    /// - A leading `v` / `V` is removed, one character only (GitHub release tags are `v*`).
    /// - **A pre-release or build metadata (a tag containing `-` / `+`) is `None`**. We want to
    ///   notify only about stable releases, so what cannot be judged falls to "no new version".
    ///   `/releases/latest` does not return a prerelease in the first place, but tag naming is free,
    ///   so it is rejected here too.
    /// - **Exactly 3 components are required.** A shortened tag such as `v1` / `v1.2`, and a tag
    ///   with 4 or more components, are `None`. The release procedure makes `vMAJOR.MINOR.PATCH` the
    ///   contract, so a tag that departs from it is likely a "tagging mistake". If missing
    ///   components were filled with 0, every mistake would lead users to the wrong release.
    /// - A non-numeric component or an empty string is `None`.
    pub fn parse(tag: &str) -> Option<Self> {
        let tag = tag.trim();
        let tag = tag.strip_prefix(['v', 'V']).unwrap_or(tag);
        if tag.contains('-') || tag.contains('+') {
            return None;
        }

        let mut components = tag.split('.');
        let major = components.next()?.parse::<u64>().ok()?;
        let minor = components.next()?.parse::<u64>().ok()?;
        let patch = components.next()?.parse::<u64>().ok()?;
        if components.next().is_some() {
            return None;
        }

        Some(Self {
            major,
            minor,
            patch,
        })
    }
}

/// Information about the latest release that could be fetched. `html_url` is the release page to
/// open in the browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    /// The release tag (`v1.2.3`). Also used for the notification display.
    pub tag: String,
    /// The URL of the release page. Opened by clicking the toast.
    pub html_url: String,
}

/// The source of the latest release. The implementation is `GitHubReleaseSource` in infrastructure.
///
/// The call involves HTTP, so **do not call it directly from the UI thread** (run it on a
/// background thread and pass the result to the UI with `AppMessage`).
pub trait ReleaseSource: Send + Sync {
    fn latest_release(&self) -> Result<ReleaseInfo, AppError>;
}

/// `true` only when `latest` is newer than `current`.
///
/// If either tag cannot be interpreted, `false` (= do not notify). If what cannot be judged fell to
/// "a new version exists", a meaningless notification would keep appearing at every startup.
pub fn is_newer(latest_tag: &str, current_version: &str) -> bool {
    match (
        ReleaseVersion::parse(latest_tag),
        ReleaseVersion::parse(current_version),
    ) {
        (Some(latest), Some(current)) => latest > current,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ver(major: u64, minor: u64, patch: u64) -> ReleaseVersion {
        ReleaseVersion {
            major,
            minor,
            patch,
        }
    }

    #[test]
    fn parses_tags_with_and_without_v_prefix() {
        assert_eq!(ReleaseVersion::parse("v1.2.3"), Some(ver(1, 2, 3)));
        assert_eq!(ReleaseVersion::parse("1.2.3"), Some(ver(1, 2, 3)));
        assert_eq!(ReleaseVersion::parse("V1.2.3"), Some(ver(1, 2, 3)));
        // Surrounding whitespace is tolerated (variation from typing a tag name by hand).
        assert_eq!(ReleaseVersion::parse("  v1.2.3 "), Some(ver(1, 2, 3)));
    }

    /// A shortened tag (`v1` / `v1.2`) is not accepted. Filling with 0 would lead users to the
    /// wrong release at every tagging mistake.
    #[test]
    fn rejects_shortened_tags() {
        assert_eq!(ReleaseVersion::parse("v1.2"), None);
        assert_eq!(ReleaseVersion::parse("v2"), None);
        // A shortened tag is not treated as a new version (a user of v0.1.0 is not notified of v1).
        assert!(!is_newer("v1", "0.1.0"));
        assert!(!is_newer("v1.2", "0.1.0"));
    }

    /// Pre-releases and build metadata are not notified (only stable releases are announced).
    #[test]
    fn rejects_prerelease_and_build_metadata() {
        assert_eq!(ReleaseVersion::parse("v1.2.3-beta.1"), None);
        assert_eq!(ReleaseVersion::parse("v1.2.3+20260729"), None);
    }

    #[test]
    fn rejects_unparsable_tags() {
        assert_eq!(ReleaseVersion::parse(""), None);
        assert_eq!(ReleaseVersion::parse("v"), None);
        assert_eq!(ReleaseVersion::parse("release"), None);
        assert_eq!(ReleaseVersion::parse("v1.2.3.4"), None);
        assert_eq!(ReleaseVersion::parse("v1..3"), None);
        assert_eq!(ReleaseVersion::parse("v1.2.x"), None);
    }

    #[test]
    fn detects_newer_release_on_each_component() {
        assert!(is_newer("v1.0.0", "0.9.9"));
        assert!(is_newer("v0.2.0", "0.1.9"));
        assert!(is_newer("v0.1.2", "0.1.1"));
    }

    /// The same or an older version is not notified (the most important case for avoiding a
    /// notification at every startup).
    #[test]
    fn does_not_report_same_or_older_release() {
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("v0.1.0", "0.2.0"));
        assert!(!is_newer("v1.0.0", "1.0.1"));
    }

    /// A tag that cannot be interpreted falls to "no new version".
    #[test]
    fn treats_unparsable_versions_as_not_newer() {
        assert!(!is_newer("nightly", "0.1.0"));
        assert!(!is_newer("v9.9.9", "not-a-version"));
        assert!(!is_newer("v9.9.9-rc.1", "0.1.0"));
    }
}
