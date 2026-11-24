//! The URL security zone of Mark of the Web (MotW) (#1373).
//!
//! Apps that know a file was obtained over the Internet, such as browsers and mail clients, write
//! the NTFS alternate data stream `Zone.Identifier` to the downloaded file. The content is in INI
//! format, and `ZoneId=<n>` in the `[ZoneTransfer]` section represents the security zone of the
//! origin (all this module handles is the interpretation of this `ZoneId`. Reading and writing the
//! stream itself is in [`crate::infrastructure::zone_identifier`]).
//!
//! The "Unblock" checkbox (`ブロックの解除`) in Explorer's file properties, under the message
//! "Security: This file came from another computer and might be blocked to help protect this
//! computer." (`セキュリティ: このファイルは他のコンピューターから取得したものです。このコンピューターを保護するため、このファイルへのアクセスはブロックされる可能性があります。`),
//! is equivalent to deleting this stream itself (the unblock feature of #1373 also does this).
//!
//! # Measurement (2026-09-20, Windows 11 26200, NTFS)
//!
//! - `\\?\<path>:Zone.Identifier` can be passed as is to `GetFileAttributesW` / `CreateFileW`
//!   (read) / `DeleteFileW`. A stream that does not exist gives `ERROR_FILE_NOT_FOUND`.
//! - `DeleteFileW` on the stream of a read-only file gives `ERROR_ACCESS_DENIED`. It can be deleted
//!   once `FILE_ATTRIBUTE_READONLY` is removed.
//! - After the stream is deleted, the file body and `LastWriteTime` do not change.
//! - It can also be attached to a directory, and deleted with the same `DeleteFileW`.
//! - On non-NTFS (FAT and the like), the form `path:stream` itself gives `ERROR_INVALID_NAME`
//!   (not measured. It is treated as "absent").

/// The URL security zone that `ZoneId=` of `Zone.Identifier` points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ZoneId {
    LocalMachine,
    Intranet,
    Trusted,
    Internet,
    Restricted,
    /// No value, not numeric, or outside the range 0..=4.
    Unknown,
}

impl ZoneId {
    /// All variants (used for iteration by `every_zone_label_key_exists_in_both_catalogs` of
    /// `roles_controller`).
    pub const ALL: &'static [ZoneId] = &[
        ZoneId::LocalMachine,
        ZoneId::Intranet,
        ZoneId::Trusted,
        ZoneId::Internet,
        ZoneId::Restricted,
        ZoneId::Unknown,
    ];

    /// Maps `URLZONE_*` (0..=4). Out of range is [`ZoneId::Unknown`].
    pub fn from_id(id: u32) -> Self {
        match id {
            0 => ZoneId::LocalMachine,
            1 => ZoneId::Intranet,
            2 => ZoneId::Trusted,
            3 => ZoneId::Internet,
            4 => ZoneId::Restricted,
            _ => ZoneId::Unknown,
        }
    }

    /// The `ZoneId=<n>` number written to the stream (`URLZONE_*`, `LocalMachine` = 0 ..
    /// `Restricted` = 4). The inverse of [`ZoneId::from_id`].
    ///
    /// [`ZoneId::Unknown`] (an origin that cannot be told) is written as 3, the same as
    /// [`ZoneId::Internet`]: an unknown origin is treated as untrusted (#2896).
    pub fn id(self) -> u32 {
        match self {
            ZoneId::LocalMachine => 0,
            ZoneId::Intranet => 1,
            ZoneId::Trusted => 2,
            ZoneId::Internet | ZoneId::Unknown => 3,
            ZoneId::Restricted => 4,
        }
    }

    /// The body of the `Zone.Identifier` stream that records this zone.
    pub fn stream_body(self) -> String {
        format!("[ZoneTransfer]\r\nZoneId={}\r\n", self.id())
    }

    /// Reads `ZoneId=<n>` from the body of the `Zone.Identifier` stream (INI format).
    ///
    /// Case is ignored, and whitespace around the `=` and at the start of a line is allowed. Both
    /// CRLF and LF are absorbed by `lines()`. The presence of the `[ZoneTransfer]` section heading
    /// does not matter (it searches only by matching the key). If it is not found or cannot be
    /// interpreted as a number, [`ZoneId::Unknown`].
    pub fn parse(text: &str) -> Self {
        for line in text.lines() {
            let line = line.trim_start();
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            if key.trim().eq_ignore_ascii_case("zoneid") {
                return value
                    .trim()
                    .parse::<u32>()
                    .map(ZoneId::from_id)
                    .unwrap_or(ZoneId::Unknown);
            }
        }
        ZoneId::Unknown
    }

    /// The i18n key of the column's cell text (for dynamic key resolution. That it really exists in
    /// the en/ja ftl is bound by the test above).
    pub fn label_key(self) -> &'static str {
        match self {
            ZoneId::LocalMachine => "zone-local-machine",
            ZoneId::Intranet => "zone-intranet",
            ZoneId::Trusted => "zone-trusted",
            ZoneId::Internet => "zone-internet",
            ZoneId::Restricted => "zone-restricted",
            ZoneId::Unknown => "zone-unknown",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_reads_zone_id_three_as_internet() {
        assert_eq!(
            ZoneId::parse("[ZoneTransfer]\r\nZoneId=3\r\n"),
            ZoneId::Internet
        );
    }

    #[test]
    fn parse_is_case_insensitive_and_tolerates_leading_space() {
        assert_eq!(
            ZoneId::parse("[ZoneTransfer]\r\n  ZoneID = 4\r\n"),
            ZoneId::Restricted
        );
    }

    #[test]
    fn parse_without_zone_id_is_unknown() {
        assert_eq!(
            ZoneId::parse("[ZoneTransfer]\r\nReferrerUrl=x\r\n"),
            ZoneId::Unknown
        );
        assert_eq!(ZoneId::parse(""), ZoneId::Unknown);
    }

    #[test]
    fn parse_non_numeric_is_unknown() {
        assert_eq!(ZoneId::parse("ZoneId=abc\r\n"), ZoneId::Unknown);
    }

    #[test]
    fn from_id_maps_zero_to_four_and_others_to_unknown() {
        assert_eq!(ZoneId::from_id(0), ZoneId::LocalMachine);
        assert_eq!(ZoneId::from_id(1), ZoneId::Intranet);
        assert_eq!(ZoneId::from_id(2), ZoneId::Trusted);
        assert_eq!(ZoneId::from_id(3), ZoneId::Internet);
        assert_eq!(ZoneId::from_id(4), ZoneId::Restricted);
        assert_eq!(ZoneId::from_id(5), ZoneId::Unknown);
        assert_eq!(ZoneId::from_id(u32::MAX), ZoneId::Unknown);
    }

    #[test]
    fn id_round_trips_with_from_id_and_unknown_is_internet() {
        for zone in ZoneId::ALL
            .iter()
            .copied()
            .filter(|z| *z != ZoneId::Unknown)
        {
            assert_eq!(ZoneId::from_id(zone.id()), zone);
        }
        assert_eq!(ZoneId::LocalMachine.id(), 0);
        assert_eq!(ZoneId::Restricted.id(), 4);
        assert_eq!(ZoneId::Unknown.id(), 3);
    }

    #[test]
    fn every_zone_has_a_distinct_label_key() {
        let keys: std::collections::HashSet<&'static str> =
            ZoneId::ALL.iter().map(|z| z.label_key()).collect();
        assert_eq!(keys.len(), ZoneId::ALL.len());
    }
}
