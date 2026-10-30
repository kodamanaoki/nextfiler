//! The sync state of one item on cloud storage (OneDrive and the like) (#1105).
//!
//! An item synced through the Windows "Cloud Files" API (`cldapi` / placeholders) carries the shell
//! property `System.StorageProviderState`. This enum maps that value into meaningful categories
//! that the UI can turn into labels. Reading the value is done by
//! [`infrastructure::sync_status`](crate::infrastructure::sync_status), because it connects to
//! Win32, and this module holds only the meaning of the values.
//!
//! **The mapping of values was established by measurement** (2026-07-31, Windows 11 26200 +
//! personal OneDrive). `Windows.Storage.Provider.StorageProviderState` (WinRT's
//! 0=InSync/1=Syncing/…) is a different thing that represents the state of the **whole provider**,
//! and its values do not match this property. The measurement procedure compared the shell's
//! "Status" column (`GetDetailsOf` of `Shell.Application`) with the raw value of
//! `ExtendedProperty` on the same item:
//!
//! | Value | Explorer's "Status" column | Example |
//! | --- | --- | --- |
//! | 1 | `オンライン時に使用可能` | A placeholder whose contents were dropped |
//! | 2 | `このデバイスで使用可能` | Has contents (may be removed to free space) |
//! | 3 | `このデバイスで常に使用可能` | An item pinned with `attrib +P` |
//! | 4 | `同期保留中` | Right after creation, not yet processed by the sync engine |
//! | 9 | `除外 (非同期)` | Outside sync, such as the personal Vault |
//!
//! 5 to 8 could not be observed on this machine. An unknown value is kept as
//! [`SyncStatus::Unknown`] and treated as an empty cell in the UI (showing nothing is safer than
//! showing a wrong label).
//!
//! # Fallback from attribute bits for providers whose property is empty (#2092)
//!
//! Even in a sync root of the Cloud Files API, **depending on the provider
//! `System.StorageProviderState` is empty**. In the measurement of iCloud for Windows (2026-09-14,
//! Windows 11 26200), it was empty for user files and folders (reparse tag `0x9000601A`), 1 for
//! the `.localized` placeholder (`0x9000401A`), and 9 for `desktop.ini` (`0x9000201A`) — it differed
//! per item even within the same sync root. For an item whose property is empty, the state is
//! derived from the placeholder's attribute bits by [`SyncStatus::from_cloud_file_attributes`]:
//!
//! | Attribute bits (those whose reparse tag is Cloud Files) | State | Measured example |
//! | --- | --- | --- |
//! | `RECALL_ON_DATA_ACCESS` | Available when online | `0x401422` |
//! | `PINNED` (without `RECALL`) | Always available on this device | — |
//! | `REPARSE_POINT` only | Available on this device | `0x420` (file) / `0x410` (folder) |
//! | `PINNED` and `UNPINNED` together | Cannot be expressed (empty cell) | OneDrive's 9=excluded has this form |
//!
//! Sync pending (4), excluded (9), syncing and errors cannot be derived from attribute bits.

/// Cloud sync state (#1105). Corresponds to the measured values of `System.StorageProviderState`.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum SyncStatus {
    /// Available only when online (the contents exist only in the cloud).
    OnlineOnly,
    /// Available on this device (the contents exist but may be released to free space).
    AvailableOnDevice,
    /// Always available on this device (pinned).
    AlwaysAvailable,
    /// Sync pending (not yet processed by the sync engine).
    SyncPending,
    /// Excluded from sync.
    Excluded,
    /// An unknown state value. It has no label, and the display is empty.
    Unknown(u32),
}

/// Win32's `FILE_ATTRIBUTE_*` and the reparse tag of Cloud Files (#2092).
///
/// As with [`FileItem::is_reparse_point`](crate::domain::file_system::FileItem::is_reparse_point),
/// it matches by constant values without bringing the `windows` crate into domain. That the values
/// agree with the SDK is guarded by a test in `infrastructure::sync_status` that checks against the
/// constants of windows-rs.
pub(crate) mod cloud_file_bits {
    /// `FILE_ATTRIBUTE_REPARSE_POINT`.
    pub const REPARSE_POINT: u32 = 0x0000_0400;
    /// `FILE_ATTRIBUTE_PINNED` ("Always keep on this device").
    pub const PINNED: u32 = 0x0008_0000;
    /// `FILE_ATTRIBUTE_UNPINNED` ("Free up space" = the contents may be dropped).
    pub const UNPINNED: u32 = 0x0010_0000;
    /// `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` (a placeholder whose contents are not local).
    pub const RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
    /// `IO_REPARSE_TAG_CLOUD`. A Cloud Files placeholder has this or `IO_REPARSE_TAG_CLOUD_1` to
    /// `_F` (the low nibble is `0x1000` to `0xF000`).
    pub const IO_REPARSE_TAG_CLOUD: u32 = 0x9000_001A;
    /// `IO_REPARSE_TAG_CLOUD_MASK`. The SDK's `IsReparseTagCloud` compares after removing this
    /// nibble.
    pub const IO_REPARSE_TAG_CLOUD_MASK: u32 = 0x0000_F000;

    /// Equivalent of the SDK's `IsReparseTagCloud(tag)`.
    pub fn is_cloud_reparse_tag(tag: u32) -> bool {
        tag & !IO_REPARSE_TAG_CLOUD_MASK == IO_REPARSE_TAG_CLOUD
    }
}

impl SyncStatus {
    /// Derives from the attribute bits and reparse tag of a Cloud Files placeholder (#2092).
    ///
    /// A fallback for providers whose `System.StorageProviderState` is empty (iCloud for Windows),
    /// not used for items where the property returns a value (the mapping of values is the table in
    /// the module doc). `None` for an item that is not a Cloud Files reparse point (symlink /
    /// junction / ordinary file).
    ///
    /// **The presence of data takes priority over pinning**: even if `PINNED`, if
    /// `RECALL_ON_DATA_ACCESS` is set the contents are not yet there, so it is "available when
    /// online". `PINNED` and `UNPINNED` together is the form of 9=excluded in OneDrive and cannot be
    /// expressed by attribute bits, so `None` (an empty cell rather than a wrong label).
    pub fn from_cloud_file_attributes(attributes: u32, reparse_tag: u32) -> Option<Self> {
        use cloud_file_bits::*;
        // `dwReserved0` has meaning as a tag only when REPARSE_POINT is set.
        if attributes & REPARSE_POINT == 0 || !is_cloud_reparse_tag(reparse_tag) {
            return None;
        }
        let pinned = attributes & PINNED != 0;
        let unpinned = attributes & UNPINNED != 0;
        if pinned && unpinned {
            return None;
        }
        Some(if attributes & RECALL_ON_DATA_ACCESS != 0 {
            SyncStatus::OnlineOnly
        } else if pinned {
            SyncStatus::AlwaysAvailable
        } else {
            SyncStatus::AvailableOnDevice
        })
    }

    /// Converts from the raw value of `System.StorageProviderState`.
    pub fn from_storage_provider_state(value: u32) -> Self {
        match value {
            1 => SyncStatus::OnlineOnly,
            2 => SyncStatus::AvailableOnDevice,
            3 => SyncStatus::AlwaysAvailable,
            4 => SyncStatus::SyncPending,
            9 => SyncStatus::Excluded,
            other => SyncStatus::Unknown(other),
        }
    }

    /// The i18n message ID of the display label. An unknown value has no label (`None` = an empty
    /// cell).
    ///
    /// Like `label_key` of the column registry (#887), it returns an ID meant to be resolved
    /// dynamically with [`tr`](crate::infrastructure::i18n::tr), not `fl!`.
    pub fn label_key(self) -> Option<&'static str> {
        match self {
            SyncStatus::OnlineOnly => Some("sync-status-online-only"),
            SyncStatus::AvailableOnDevice => Some("sync-status-available"),
            SyncStatus::AlwaysAvailable => Some("sync-status-always-available"),
            SyncStatus::SyncPending => Some("sync-status-pending"),
            SyncStatus::Excluded => Some("sync-status-excluded"),
            SyncStatus::Unknown(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The mapping of values established by measurement (2026-07-31). If this breaks, the "Status"
    /// column shows a different state.
    #[test]
    fn measured_storage_provider_state_values_map_as_observed() {
        assert_eq!(
            SyncStatus::from_storage_provider_state(1),
            SyncStatus::OnlineOnly
        );
        assert_eq!(
            SyncStatus::from_storage_provider_state(2),
            SyncStatus::AvailableOnDevice
        );
        assert_eq!(
            SyncStatus::from_storage_provider_state(3),
            SyncStatus::AlwaysAvailable
        );
        assert_eq!(
            SyncStatus::from_storage_provider_state(4),
            SyncStatus::SyncPending
        );
        assert_eq!(
            SyncStatus::from_storage_provider_state(9),
            SyncStatus::Excluded
        );
    }

    /// An unobserved value has no label and becomes an empty cell in the UI (no wrong label is
    /// shown).
    #[test]
    fn unobserved_values_have_no_label() {
        for v in [0u32, 5, 6, 7, 8, 10, 999] {
            let s = SyncStatus::from_storage_provider_state(v);
            assert_eq!(s, SyncStatus::Unknown(v), "value {v}");
            assert!(s.label_key().is_none(), "value {v}");
        }
    }

    /// The measured values of iCloud for Windows (2026-09-14) must map to the same 3 categories as
    /// Explorer's OneDrive display. If this breaks, iCloud items show a different state.
    #[test]
    fn icloud_measured_attribute_bits_map_as_observed() {
        use cloud_file_bits::*;
        const ICLOUD_TAG: u32 = 0x9000_601A;
        // `Desktop\.localized` (placeholder): RECALL_ON_DATA_ACCESS | OFFLINE | REPARSE | ARCHIVE | HIDDEN
        assert_eq!(
            SyncStatus::from_cloud_file_attributes(0x0040_1422, ICLOUD_TAG),
            Some(SyncStatus::OnlineOnly)
        );
        // A hydrated file: REPARSE | ARCHIVE
        assert_eq!(
            SyncStatus::from_cloud_file_attributes(0x0000_0420, ICLOUD_TAG),
            Some(SyncStatus::AvailableOnDevice)
        );
        // A folder: DIRECTORY | REPARSE
        assert_eq!(
            SyncStatus::from_cloud_file_attributes(0x0000_0410, ICLOUD_TAG),
            Some(SyncStatus::AvailableOnDevice)
        );
        assert_eq!(
            SyncStatus::from_cloud_file_attributes(REPARSE_POINT | PINNED, IO_REPARSE_TAG_CLOUD),
            Some(SyncStatus::AlwaysAvailable)
        );
    }

    /// `IO_REPARSE_TAG_CLOUD` and all of `_1` to `_F` are accepted as Cloud Files (in the
    /// measurement too, `..2..` / `..4..` / `..6..` were mixed in the same sync root). An exact match
    /// would wipe out iCloud entirely.
    #[test]
    fn every_cloud_reparse_tag_variant_is_accepted() {
        use cloud_file_bits::*;
        for nibble in 0u32..=0xF {
            let tag = IO_REPARSE_TAG_CLOUD | (nibble << 12);
            assert!(is_cloud_reparse_tag(tag), "tag {tag:#X}");
            assert_eq!(
                SyncStatus::from_cloud_file_attributes(REPARSE_POINT, tag),
                Some(SyncStatus::AvailableOnDevice),
                "tag {tag:#X}"
            );
        }
    }

    /// A reparse point that is not Cloud Files (symlink / junction), or an item without REPARSE, is
    /// not derived. The tag without REPARSE is a garbage value, so `None` even if the tag has the
    /// Cloud form.
    #[test]
    fn non_cloud_reparse_points_do_not_fall_back() {
        use cloud_file_bits::*;
        const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
        const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
        assert_eq!(
            SyncStatus::from_cloud_file_attributes(REPARSE_POINT, IO_REPARSE_TAG_SYMLINK),
            None
        );
        assert_eq!(
            SyncStatus::from_cloud_file_attributes(0x410, IO_REPARSE_TAG_MOUNT_POINT),
            None
        );
        assert_eq!(
            SyncStatus::from_cloud_file_attributes(0x20, IO_REPARSE_TAG_CLOUD),
            None,
            "without REPARSE_POINT the tag is not looked at"
        );
        assert_eq!(
            SyncStatus::from_cloud_file_attributes(RECALL_ON_DATA_ACCESS | PINNED, 0),
            None
        );
    }

    /// `PINNED` and `UNPINNED` together is the form of 9=excluded in OneDrive and cannot be expressed
    /// from the attributes.
    #[test]
    fn pinned_and_unpinned_together_is_undecidable() {
        use cloud_file_bits::*;
        assert_eq!(
            SyncStatus::from_cloud_file_attributes(
                REPARSE_POINT | PINNED | UNPINNED,
                IO_REPARSE_TAG_CLOUD
            ),
            None
        );
        // With only one of them, the ordinary mapping applies.
        assert_eq!(
            SyncStatus::from_cloud_file_attributes(REPARSE_POINT | UNPINNED, IO_REPARSE_TAG_CLOUD),
            Some(SyncStatus::AvailableOnDevice)
        );
    }

    /// Even if pinned, without the contents it is "available when online" (the presence of data takes
    /// priority).
    #[test]
    fn recall_wins_over_pinned() {
        use cloud_file_bits::*;
        assert_eq!(
            SyncStatus::from_cloud_file_attributes(
                REPARSE_POINT | PINNED | RECALL_ON_DATA_ACCESS,
                IO_REPARSE_TAG_CLOUD
            ),
            Some(SyncStatus::OnlineOnly)
        );
    }

    /// A known state always has a label key (detecting a missing ftl addition is the i18n side's
    /// responsibility).
    #[test]
    fn known_states_have_label_keys() {
        for s in [
            SyncStatus::OnlineOnly,
            SyncStatus::AvailableOnDevice,
            SyncStatus::AlwaysAvailable,
            SyncStatus::SyncPending,
            SyncStatus::Excluded,
        ] {
            assert!(s.label_key().is_some(), "{s:?}");
        }
    }
}
