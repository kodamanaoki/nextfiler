//! クラウドストレージ（OneDrive 等）の 1 アイテム分の同期状態（#1105）。
//!
//! Windows の「クラウドファイル」API（`cldapi` / プレースホルダー）で同期される項目には、
//! シェルプロパティ `System.StorageProviderState` が付く。本 enum はその値を、UI が
//! ラベル化できる意味のある区分へ写したもの。値の読み出しは Win32 への接続のため
//! [`infrastructure::sync_status`](crate::infrastructure::sync_status) が担い、
//! ここは値の意味だけを持つ。
//!
//! **値の対応は実測で確定させたもの**（2026-07-31, Windows 11 26200 + OneDrive 個人用）。
//! `Windows.Storage.Provider.StorageProviderState`（WinRT の 0=InSync/1=Syncing/…）は
//! **プロバイダー全体**の状態を表す別物で、本プロパティとは値が一致しない。実測手順は
//! シェルの「状態」列（`Shell.Application` の `GetDetailsOf`）と `ExtendedProperty` の
//! 生値を同一アイテムで突き合わせるもの:
//!
//! | 値 | Explorer の「状態」列 | 例 |
//! | --- | --- | --- |
//! | 1 | オンライン時に使用可能 | 実体を落としたプレースホルダー |
//! | 2 | このデバイスで使用可能 | 実体あり（空き容量確保で消えうる） |
//! | 3 | このデバイスで常に使用可能 | `attrib +P` でピン留めした項目 |
//! | 4 | 同期保留中 | 作成直後でまだ同期エンジンが処理していない |
//! | 9 | 除外 (非同期) | 個人用 Vault など同期対象外 |
//!
//! 5〜8 は本機では観測できなかった。未知値は [`SyncStatus::Unknown`] で保持し、UI では
//! 空セルとして扱う（誤ったラベルを出すより無表示が安全）。
//!
//! # プロパティが空のプロバイダー向けの属性ビットからのフォールバック（#2092）
//!
//! Cloud Files API の sync root でも、**プロバイダーによっては `System.StorageProviderState` が
//! 空**になる。iCloud for Windows の実測（2026-09-14, Windows 11 26200）では、利用者ファイルと
//! フォルダー（reparse tag `0x9000601A`）で空、`.localized` プレースホルダー（`0x9000401A`）は 1、
//! `desktop.ini`（`0x9000201A`）は 9 と、同じ sync root の中でも項目ごとに違った。プロパティが
//! 空の項目は [`SyncStatus::from_cloud_file_attributes`] でプレースホルダーの属性ビットから導く:
//!
//! | 属性ビット（reparse tag が Cloud Files のもの） | 状態 | 実測例 |
//! | --- | --- | --- |
//! | `RECALL_ON_DATA_ACCESS` | オンライン時に使用可能 | `0x401422` |
//! | `PINNED`（`RECALL` なし） | このデバイスで常に使用可能 | — |
//! | `REPARSE_POINT` のみ | このデバイスで使用可能 | `0x420`（ファイル）/ `0x410`（フォルダー） |
//! | `PINNED` と `UNPINNED` の両立 | 表せない（空セル） | OneDrive の 9=除外がこの形 |
//!
//! 同期保留（4）・除外（9）・同期中・エラーは属性ビットからは導けない。

/// クラウド同期状態（#1105）。`System.StorageProviderState` の実測値に対応する。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum SyncStatus {
    /// オンライン時のみ使用可能（実体はクラウドのみ）。
    OnlineOnly,
    /// このデバイスで使用可能（実体はあるが空き容量確保で解放されうる）。
    AvailableOnDevice,
    /// このデバイスで常に使用可能（ピン留め済み）。
    AlwaysAvailable,
    /// 同期保留中（同期エンジンが未処理）。
    SyncPending,
    /// 同期対象から除外されている。
    Excluded,
    /// 未知の状態値。ラベルは持たず、表示は空にする。
    Unknown(u32),
}

/// Win32 の `FILE_ATTRIBUTE_*` と Cloud Files の reparse tag（#2092）。
///
/// [`FileItem::is_reparse_point`](crate::domain::file_system::FileItem::is_reparse_point) と同じく
/// domain に `windows` crate を持ち込まず定数値で照合する。値が SDK と一致することは
/// `infrastructure::sync_status` のテストが windows-rs の定数と突き合わせて守る。
pub(crate) mod cloud_file_bits {
    /// `FILE_ATTRIBUTE_REPARSE_POINT`。
    pub const REPARSE_POINT: u32 = 0x0000_0400;
    /// `FILE_ATTRIBUTE_PINNED`（「常にこのデバイスに保持」）。
    pub const PINNED: u32 = 0x0008_0000;
    /// `FILE_ATTRIBUTE_UNPINNED`（「空き領域を増やす」＝実体を落としてよい）。
    pub const UNPINNED: u32 = 0x0010_0000;
    /// `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`（実体がローカルに無いプレースホルダー）。
    pub const RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
    /// `IO_REPARSE_TAG_CLOUD`。Cloud Files のプレースホルダーはこれか `IO_REPARSE_TAG_CLOUD_1`〜
    /// `_F`（下位ニブルが `0x1000`〜`0xF000`）を持つ。
    pub const IO_REPARSE_TAG_CLOUD: u32 = 0x9000_001A;
    /// `IO_REPARSE_TAG_CLOUD_MASK`。SDK の `IsReparseTagCloud` はこのニブルを外して比較する。
    pub const IO_REPARSE_TAG_CLOUD_MASK: u32 = 0x0000_F000;

    /// SDK の `IsReparseTagCloud(tag)` 相当。
    pub fn is_cloud_reparse_tag(tag: u32) -> bool {
        tag & !IO_REPARSE_TAG_CLOUD_MASK == IO_REPARSE_TAG_CLOUD
    }
}

impl SyncStatus {
    /// Cloud Files プレースホルダーの属性ビットと reparse tag から導く（#2092）。
    ///
    /// `System.StorageProviderState` が空のプロバイダー（iCloud for Windows）向けのフォールバック
    /// で、プロパティが値を返す項目には使わない（値の対応はモジュール doc の表）。Cloud Files の
    /// reparse point でない項目（symlink / junction / 通常ファイル）は `None`。
    ///
    /// **データの有無をピン留めより優先する**: `PINNED` でも `RECALL_ON_DATA_ACCESS` が立って
    /// いれば実体はまだ無いので「オンライン時に使用可能」。`PINNED` と `UNPINNED` の両立は
    /// OneDrive では 9=除外の形で、属性ビットからは表せないので `None`（誤ラベルより空セル）。
    pub fn from_cloud_file_attributes(attributes: u32, reparse_tag: u32) -> Option<Self> {
        use cloud_file_bits::*;
        // `dwReserved0` は REPARSE_POINT が立っているときだけ tag として意味を持つ。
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

    /// `System.StorageProviderState` の生値から変換する。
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

    /// 表示ラベルの i18n メッセージ ID。未知値はラベルを持たない（`None` ＝ 空セル）。
    ///
    /// 列レジストリの `label_key`（#887）と同じく `fl!` ではなく
    /// [`tr`](crate::infrastructure::i18n::tr) で動的解決する前提の ID を返す。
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

    /// 実測（2026-07-31）で確定した値の対応。ここが崩れると「状態」列が別の状態を表示する。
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

    /// 未観測の値はラベルを持たず、UI では空セルになる（誤ったラベルを出さない）。
    #[test]
    fn unobserved_values_have_no_label() {
        for v in [0u32, 5, 6, 7, 8, 10, 999] {
            let s = SyncStatus::from_storage_provider_state(v);
            assert_eq!(s, SyncStatus::Unknown(v), "value {v}");
            assert!(s.label_key().is_none(), "value {v}");
        }
    }

    /// iCloud for Windows の実測値（2026-09-14）が Explorer の OneDrive 表示と同じ 3 区分へ写ること。
    /// ここが崩れると iCloud の項目が別の状態を表示する。
    #[test]
    fn icloud_measured_attribute_bits_map_as_observed() {
        use cloud_file_bits::*;
        const ICLOUD_TAG: u32 = 0x9000_601A;
        // `Desktop\.localized`（プレースホルダー）: RECALL_ON_DATA_ACCESS | OFFLINE | REPARSE | ARCHIVE | HIDDEN
        assert_eq!(
            SyncStatus::from_cloud_file_attributes(0x0040_1422, ICLOUD_TAG),
            Some(SyncStatus::OnlineOnly)
        );
        // ハイドレート済みファイル: REPARSE | ARCHIVE
        assert_eq!(
            SyncStatus::from_cloud_file_attributes(0x0000_0420, ICLOUD_TAG),
            Some(SyncStatus::AvailableOnDevice)
        );
        // フォルダー: DIRECTORY | REPARSE
        assert_eq!(
            SyncStatus::from_cloud_file_attributes(0x0000_0410, ICLOUD_TAG),
            Some(SyncStatus::AvailableOnDevice)
        );
        assert_eq!(
            SyncStatus::from_cloud_file_attributes(REPARSE_POINT | PINNED, IO_REPARSE_TAG_CLOUD),
            Some(SyncStatus::AlwaysAvailable)
        );
    }

    /// `IO_REPARSE_TAG_CLOUD` と `_1`〜`_F` の全部を Cloud Files として受ける（実測でも同じ
    /// sync root に `..2..` / `..4..` / `..6..` が混在した）。完全一致にすると iCloud が全滅する。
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

    /// Cloud Files でない reparse point（symlink / junction）や REPARSE 無しの項目は導かない。
    /// REPARSE が無いときの tag はゴミ値なので、tag が Cloud の形でも `None`。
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
            "REPARSE_POINT 無しでは tag を見ない"
        );
        assert_eq!(
            SyncStatus::from_cloud_file_attributes(RECALL_ON_DATA_ACCESS | PINNED, 0),
            None
        );
    }

    /// `PINNED` と `UNPINNED` の両立は OneDrive の 9=除外の形で、属性からは表せない。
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
        // 片方だけなら通常の写像。
        assert_eq!(
            SyncStatus::from_cloud_file_attributes(REPARSE_POINT | UNPINNED, IO_REPARSE_TAG_CLOUD),
            Some(SyncStatus::AvailableOnDevice)
        );
    }

    /// ピン留め済みでも実体が無ければ「オンライン時に使用可能」（データの有無が優先）。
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

    /// 既知の状態は必ずラベルキーを持つ（ftl 追加漏れの検出は i18n 側の責務）。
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
