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

impl SyncStatus {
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
