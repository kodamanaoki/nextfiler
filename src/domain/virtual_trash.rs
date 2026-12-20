//! The foundation of the Virtual Trash (#1434).
//!
//! Replaces an ordinary deletion on a storage location without a Recycle Bin (SFTP / FTP / WebDAV /
//! S3, and local UNC, network drives and removable drives) with a move into a local set-aside folder
//! `<next to the exe>\virtual-trash\<YYYYMMDD-HHMMSS-xxxxxxxx>\<group number>\<name>`. This module
//! holds only the **policy, entry names and manifest** that the deletion job uses, and not the move
//! itself.
//!
//! An entry name contains the deletion time (UTC), so the retention deadline can be judged from the
//! name alone. **A name that cannot be read is never treated as expired** — so that cleanup does not
//! delete things the user placed in the set-aside folder.

use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::FileSystem;
use crate::domain::virtual_path::VirtualPath;
use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

/// The file name of the manifest placed directly under an entry folder.
pub const MANIFEST_FILE: &str = "manifest.toml";

/// The format of the time part of an entry name (`YYYYMMDD-HHMMSS`).
const TIME_FORMAT: &str = "%Y%m%d-%H%M%S";
/// The length of an entry name (`YYYYMMDD-HHMMSS` 15 + `-` 1 + nonce 8).
const ENTRY_NAME_LEN: usize = 24;

/// The policy of the Virtual Trash. Carried to the deletion job.
#[derive(Clone)]
pub struct VirtualTrashPolicy {
    /// The root of the set-aside folder (`virtual-trash`).
    pub root: PathBuf,
    /// The file system that operates on the set-aside destination (local).
    pub local_fs: Arc<dyn FileSystem>,
    /// The retention in days. `0` means no cleanup of expired entries.
    pub retention_days: u32,
    /// The upper limit (bytes) of the total size before setting aside. If exceeded, nothing is
    /// deleted and it is an error.
    pub max_bytes: u64,
    /// Whether to verify the contents before the source is removed by the set-aside (move).
    pub verify: bool,
}

impl VirtualTrashPolicy {
    /// Builds the policy from settings. `None` if the retention days is `0` (disabled) — deletion
    /// stays as before.
    ///
    /// Verification (`verify`) follows **the setting for verifying a move** (`verify_after_move`,
    /// #2621). Setting aside is itself a move that "carries to the destination before removing the
    /// source", and the danger of leaving a broken copy and removing the source is the same.
    pub fn from_config(
        config: &crate::domain::config::AppConfig,
        root: PathBuf,
        local_fs: Arc<dyn FileSystem>,
    ) -> Option<Self> {
        let retention_days = config.virtual_trash_days();
        (retention_days > 0).then(|| Self {
            root,
            local_fs,
            retention_days,
            max_bytes: config.virtual_trash_max_bytes(),
            verify: config.verify_after_move(),
        })
    }
}

impl VirtualTrashPolicy {
    /// The policy for the **redo** (`Y`) of a deletion that was set aside. If the setting is enabled,
    /// that ([`from_config`](Self::from_config)); even if disabled (retention `0`), the set-aside is
    /// still done and only the cleanup of expired entries is not (`retention_days = 0`).
    ///
    /// If it simply followed the settings at the time of the redo, the `Y` of a user who turned the
    /// Virtual Trash off after `Z` would become a **permanent deletion without confirmation** — the
    /// original operation was a "reversible deletion", but only the redo would turn into an
    /// operation that cannot be undone. The upper limit (`max_bytes`) is as in the settings, and if
    /// exceeded it stops without deleting anything.
    pub fn for_redo(
        config: &crate::domain::config::AppConfig,
        root: PathBuf,
        local_fs: Arc<dyn FileSystem>,
    ) -> Self {
        Self::from_config(config, root.clone(), local_fs.clone()).unwrap_or_else(|| Self {
            root,
            local_fs,
            retention_days: 0,
            max_bytes: config.virtual_trash_max_bytes(),
            verify: config.verify_after_move(),
        })
    }
}

impl std::fmt::Debug for VirtualTrashPolicy {
    /// `local_fs` is a trait object and does not implement `Debug`, so it is excluded.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VirtualTrashPolicy")
            .field("root", &self.root)
            .field("retention_days", &self.retention_days)
            .field("max_bytes", &self.max_bytes)
            .field("verify", &self.verify)
            .finish_non_exhaustive()
    }
}

/// Builds an entry folder name. UTC `YYYYMMDD-HHMMSS-` followed by the 8-digit lowercase hex of
/// `nonce`.
pub fn entry_name(now: SystemTime, nonce: u32) -> String {
    let t: DateTime<Utc> = now.into();
    format!("{}-{nonce:08x}", t.format(TIME_FORMAT))
}

/// Reads the deletion time (second precision) from a name of the form that [`entry_name`] makes.
/// `None` for any other name, and for a date that a `SystemTime` cannot hold: on Windows it begins
/// in 1601, and chrono's `From` panics before that (#3448).
pub fn parse_entry_time(name: &str) -> Option<SystemTime> {
    if name.len() != ENTRY_NAME_LEN || !name.is_ascii() {
        return None;
    }
    let (time_part, rest) = name.split_at(15);
    let nonce = rest.strip_prefix('-')?;
    if !nonce
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let naive = NaiveDateTime::parse_from_str(time_part, TIME_FORMAT).ok()?;
    let secs = naive.and_utc().timestamp();
    let from_epoch = std::time::Duration::from_secs(secs.unsigned_abs());
    if secs >= 0 {
        SystemTime::UNIX_EPOCH.checked_add(from_epoch)
    } else {
        SystemTime::UNIX_EPOCH.checked_sub(from_epoch)
    }
}

/// Whether an entry is past its retention deadline. True when `now - deletion time >= retention_days
/// days`.
///
/// **A name that cannot be read is false** (cleanup does not delete things the user placed).
/// `retention_days == 0` is always false.
pub fn is_expired(name: &str, now: SystemTime, retention_days: u32) -> bool {
    if retention_days == 0 {
        return false;
    }
    let Some(t) = parse_entry_time(name) else {
        return false;
    };
    let limit = std::time::Duration::from_secs(u64::from(retention_days) * 24 * 60 * 60);
    // If the clock went back and `t` is in the future, no time has elapsed (it is not treated as
    // expired).
    now.duration_since(t).is_ok_and(|age| age >= limit)
}

/// Whether `path` is under `root` (including `root` itself). Ignores case, treats `/` and `\` as the
/// same, and compares at component boundaries (`C:\a\trashx` is not under `C:\a\trash`).
pub fn is_under_root(path: &Path, root: &Path) -> bool {
    fn normalize(p: &Path) -> String {
        p.to_string_lossy()
            .replace('/', "\\")
            .to_lowercase()
            .trim_end_matches('\\')
            .to_string()
    }
    let root = normalize(root);
    if root.is_empty() {
        return false;
    }
    let path = normalize(path);
    path == root
        || path
            .strip_prefix(&root)
            .is_some_and(|rest| rest.starts_with('\\'))
}

/// The manifest written to an entry folder. A clue for restoring and listing.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// The time of deletion (RFC 3339, UTC).
    pub deleted_at: String,
    /// The display string of the original location (the parent folder).
    pub source: String,
    pub items: Vec<ManifestItem>,
}

/// One item of the manifest.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ManifestItem {
    /// The group-number folder of the set-aside destination.
    pub group: u32,
    /// The original path (display string).
    pub original: String,
    /// The name within the group.
    pub name: String,
    /// The canonical location of the item (`VirtualPath::to_canonical_url()`; #2714). Used to look
    /// up the original file system (connection target) after a restart. `None` for file systems
    /// that do not hold it and for the old format ([`restore_target`] fills in).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// Whether this is a folder whose source deletion stopped partway (#2714). Part of what was under
    /// it is gone, and the set-aside destination is the only copy of the children that are gone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

/// The destination to restore an item to (#2714). If there is a `location`, that place. If not, a
/// physical path only when `original` is an absolute path with a drive (`C:\…`) or UNC
/// (`\\server\share\…`). Anything else (such as `/home/a`, a boundary path of a connection file
/// system, or a relative path) is `None` — so as not to restore to the same spelling on a different
/// file system.
pub fn restore_target(item: &ManifestItem) -> Option<VirtualPath> {
    if let Some(location) = &item.location {
        return Some(VirtualPath::from_string(location));
    }
    let original = item.original.as_str();
    let bytes = original.as_bytes();
    let drive_absolute = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    let unc = original.starts_with(r"\\") && original.len() > 2;
    (drive_absolute || unc).then(|| VirtualPath::Physical(PathBuf::from(original)))
}

impl Manifest {
    pub fn to_toml(&self) -> Result<String, AppError> {
        toml::to_string(self).map_err(|e| AppError::InternalError(ErrorDetail::Raw(e.to_string())))
    }

    pub fn from_toml(s: &str) -> Result<Self, AppError> {
        toml::from_str(s).map_err(|e| AppError::InternalError(ErrorDetail::Raw(e.to_string())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    /// 2026-10-18 12:34:56 UTC.
    const T: u64 = 1_792_326_896;

    /// The redo policy still sets aside even when the setting is disabled, and only stops the
    /// cleanup. If the setting is enabled, that value. It fails if `None` (= falling to permanent
    /// deletion) is returned when disabled.
    #[test]
    fn for_redo_keeps_trashing_even_when_disabled() {
        use crate::domain::config::{AppConfig, FileOperationsConfig};
        let local: Arc<dyn FileSystem> = Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]));
        let disabled = AppConfig {
            file_operations: Some(FileOperationsConfig {
                virtual_trash_days: Some(0),
                ..Default::default()
            }),
            ..Default::default()
        };
        let p = VirtualTrashPolicy::for_redo(&disabled, PathBuf::from("C:\\vt"), local.clone());
        assert_eq!(p.retention_days, 0, "no cleanup is done");
        assert_eq!(p.max_bytes, disabled.virtual_trash_max_bytes());
        let enabled = AppConfig::default();
        let p = VirtualTrashPolicy::for_redo(&enabled, PathBuf::from("C:\\vt"), local);
        assert_eq!(p.retention_days, 7);
    }

    /// The time embedded in the name must be readable back to the second. It fails if the format and
    /// the parsing drift apart.
    #[test]
    fn entry_name_roundtrips_time() {
        let name = entry_name(at(T), 0xdead_beef);
        assert_eq!(name, "20261018-123456-deadbeef");
        assert_eq!(parse_entry_time(&name), Some(at(T)));
        // Fractional seconds are truncated.
        let frac = SystemTime::UNIX_EPOCH + Duration::from_millis(T * 1000 + 999);
        assert_eq!(parse_entry_time(&entry_name(frac, 1)), Some(at(T)));
        assert!(entry_name(at(T), 5).ends_with("-00000005"));
    }

    /// A name of any form other than our own is not read as a time.
    #[test]
    fn parse_rejects_foreign_names() {
        for bad in [
            "foo",
            "",
            "20261301-000000-00000000",
            "20261018-123456",
            "20261018-123456-DEADBEEF",
            "20261018-123456-deadbee",
            "20261018-123456-deadbeeff",
            "20261018_123456-deadbeef",
            "20261018-123456-deadbeeg",
            "２０２６1018-123456-deadbeef",
        ] {
            assert_eq!(parse_entry_time(bad), None, "{bad:?}");
        }
    }

    /// A date that a `SystemTime` cannot hold (before 1601 on Windows) makes a name that is not
    /// ours; converting it used to panic, and with it the trash listing and the cleanup (#3448).
    #[test]
    fn parse_entry_time_rejects_dates_a_system_time_cannot_hold() {
        for old in [
            "15000101-000000-abcdef01",
            "00010101-000000-abcdef01",
            "16001231-235959-abcdef01",
        ] {
            assert_eq!(parse_entry_time(old), None, "{old}");
            assert!(!is_expired(old, at(T), 7), "{old}");
        }
        // The ends that fit are still read.
        for (name, secs) in [
            ("16010101-000000-abcdef01", -11_644_473_600i64),
            ("19691231-235959-abcdef01", -1),
            ("99991231-235959-abcdef01", 253_402_300_799),
        ] {
            let time = parse_entry_time(name).expect(name);
            assert_eq!(DateTime::<Utc>::from(time).timestamp(), secs, "{name}");
        }
    }

    /// Selection of expired entries. The boundary (exactly N days) is included, and a name that
    /// cannot be read and a retention of 0 are not selected.
    #[test]
    fn expired_entries_are_selected_only_past_retention() {
        let name = entry_name(at(T), 1);
        let day = 24 * 60 * 60;
        assert!(
            !is_expired(&name, at(T + 7 * day - 1), 7),
            "before the deadline"
        );
        assert!(
            is_expired(&name, at(T + 7 * day), 7),
            "exactly at the deadline"
        );
        assert!(is_expired(&name, at(T + 8 * day), 7), "after the deadline");
        assert!(
            !is_expired("my-notes", at(T + 100 * day), 7),
            "a name that cannot be read"
        );
        assert!(
            !is_expired(&name, at(T + 100 * day), 0),
            "a retention of 0 is disabled"
        );
        assert!(!is_expired(&name, at(T - 10), 7), "the clock went back");
    }

    /// The prefix check absorbs differences in case and separators, and cuts at component
    /// boundaries.
    #[test]
    fn is_under_root_respects_component_boundary_and_case() {
        let root = Path::new(r"C:\a\trash");
        assert!(is_under_root(Path::new(r"C:\a\trash"), root));
        assert!(is_under_root(Path::new(r"C:\a\trash\e\1\x.txt"), root));
        assert!(is_under_root(Path::new(r"c:/A/TRASH/e/x"), root));
        assert!(is_under_root(
            Path::new(r"C:\a\trash\e"),
            Path::new(r"C:\a\trash\")
        ));
        assert!(!is_under_root(Path::new(r"C:\a\trashx"), root));
        assert!(!is_under_root(Path::new(r"C:\a\trashx\e"), root));
        assert!(!is_under_root(Path::new(r"C:\a"), root));
        assert!(!is_under_root(Path::new(r"C:\a\x"), Path::new("")));
    }

    #[test]
    fn manifest_roundtrips_toml() {
        let m = Manifest {
            deleted_at: "2026-10-18T12:34:56Z".into(),
            source: r"sftp://host/dir".into(),
            items: vec![
                ManifestItem {
                    group: 0,
                    original: r"C:\dir\a.txt".into(),
                    name: "a.txt".into(),
                    location: None,
                    partial: false,
                },
                ManifestItem {
                    group: 1,
                    original: "日本語 \"q\".txt".into(),
                    name: "日本語 \"q\".txt".into(),
                    location: None,
                    partial: false,
                },
            ],
        };
        let text = m.to_toml().unwrap();
        assert_eq!(Manifest::from_toml(&text).unwrap(), m);
        assert!(Manifest::from_toml("not = [valid").is_err());
    }

    /// It fails if the writing and reading of the 2 new fields (`location` / `partial`) drift apart.
    #[test]
    fn manifest_roundtrips_with_location_and_partial() {
        let m = Manifest {
            deleted_at: "2026-10-18T12:34:56Z".into(),
            source: String::new(),
            items: vec![
                ManifestItem {
                    group: 0,
                    original: "/home/alice/dir".into(),
                    name: "dir".into(),
                    location: Some("sftp://alice@h:22/home/alice/dir".into()),
                    partial: true,
                },
                ManifestItem {
                    group: 0,
                    original: "/home/alice/b.txt".into(),
                    name: "b.txt".into(),
                    location: Some("sftp://alice@h:22/home/alice/b.txt".into()),
                    partial: false,
                },
            ],
        };
        let text = m.to_toml().unwrap();
        assert!(text.contains("partial = true"));
        // false is not written (to keep the same appearance as the old format).
        assert_eq!(text.matches("partial").count(), 1);
        assert_eq!(Manifest::from_toml(&text).unwrap(), m);
    }

    /// It fails if the old format without the `location` / `partial` lines cannot be read.
    #[test]
    fn manifest_without_new_fields_still_parses() {
        let old = r#"
deleted_at = "2026-10-18T12:34:56Z"
source = ""

[[items]]
group = 0
original = 'C:\dir\a.txt'
name = "a.txt"
"#;
        let m = Manifest::from_toml(old).unwrap();
        assert_eq!(m.items.len(), 1);
        assert_eq!(m.items[0].location, None);
        assert!(!m.items[0].partial);
    }

    fn item(original: &str, location: Option<&str>) -> ManifestItem {
        ManifestItem {
            group: 0,
            original: original.into(),
            name: "a.txt".into(),
            location: location.map(str::to_string),
            partial: false,
        }
    }

    /// With a location, that place (round trip); without one, only an absolute local path gives a
    /// physical path, and a boundary path of a connection file system or a relative path gives `None`
    /// (not restored to the same spelling on a different file system).
    #[test]
    fn restore_target_falls_back_only_for_absolute_local_paths() {
        let url = "sftp://alice@h:22/home/a.txt";
        let vp = VirtualPath::Sftp {
            host: "h".into(),
            port: 22,
            user: "alice".into(),
            path: "/home/a.txt".into(),
        };
        assert_eq!(vp.to_canonical_url(), url);
        assert_eq!(restore_target(&item("/home/a.txt", Some(url))), Some(vp));
        assert_eq!(
            restore_target(&item(r"C:\x\a.txt", None)),
            Some(VirtualPath::Physical(PathBuf::from(r"C:\x\a.txt")))
        );
        assert_eq!(
            restore_target(&item(r"\\srv\share\a.txt", None)),
            Some(VirtualPath::Physical(PathBuf::from(r"\\srv\share\a.txt")))
        );
        assert_eq!(restore_target(&item("/home/a.txt", None)), None);
        assert_eq!(restore_target(&item("a.txt", None)), None);
        assert_eq!(restore_target(&item(r"dir\a.txt", None)), None);
    }
}
