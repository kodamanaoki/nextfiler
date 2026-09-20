//! Mark of the Web（MotW）の URL セキュリティゾーン（#1373）。
//!
//! ブラウザーやメールクライアントなどインターネット越しに取得したことを知っているアプリは、
//! ダウンロードしたファイルに NTFS の代替データストリーム `Zone.Identifier` を書く。中身は
//! INI 形式で、`[ZoneTransfer]` セクションの `ZoneId=<n>` が取得元のセキュリティゾーンを表す
//! （このモジュールが扱うのはこの `ZoneId` の解釈だけ。ストリームの読み書き自体は
//! [`crate::infrastructure::zone_identifier`]）。
//!
//! Explorer のファイルのプロパティにある「セキュリティ: このファイルは他のコンピューターから
//! 取得したものです。このコンピューターを保護するため、このファイルへのアクセスはブロックされる
//! 可能性があります。」の「ブロックの解除」チェックボックスは、このストリーム自体の削除に等しい
//! （#1373 のブロック解除機能もこれを行う）。
//!
//! # 実測（2026-09-20, Windows 11 26200, NTFS）
//!
//! - `\\?\<path>:Zone.Identifier` は `GetFileAttributesW` / `CreateFileW`（読み）/
//!   `DeleteFileW` にそのまま渡せる。存在しないストリームは `ERROR_FILE_NOT_FOUND`。
//! - 読み取り専用ファイルのストリームを `DeleteFileW` すると `ERROR_ACCESS_DENIED`。
//!   `FILE_ATTRIBUTE_READONLY` を外せば消せる。
//! - ストリーム削除後もファイル本文と `LastWriteTime` は変わらない。
//! - ディレクトリにも付けられ、同じ `DeleteFileW` で消せる。
//! - 非 NTFS（FAT 等）では `path:stream` の形自体が `ERROR_INVALID_NAME` になる（未実測。
//!   「無い」扱いにする）。

/// `Zone.Identifier` の `ZoneId=` が指す URL セキュリティゾーン。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ZoneId {
    LocalMachine,
    Intranet,
    Trusted,
    Internet,
    Restricted,
    /// 値が無い・数値でない・0..=4 の範囲外。
    Unknown,
}

impl ZoneId {
    /// 全バリアント（`roles_controller` の `every_zone_label_key_exists_in_both_catalogs` が走査に使う）。
    pub const ALL: &'static [ZoneId] = &[
        ZoneId::LocalMachine,
        ZoneId::Intranet,
        ZoneId::Trusted,
        ZoneId::Internet,
        ZoneId::Restricted,
        ZoneId::Unknown,
    ];

    /// `URLZONE_*`（0..=4）を対応させる。範囲外は [`ZoneId::Unknown`]。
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

    /// `Zone.Identifier` ストリーム本文（INI 形式）から `ZoneId=<n>` を読む。
    ///
    /// 大小文字は無視し、`=` の前後の空白・行頭の空白は許す。CRLF / LF どちらでも `lines()` が
    /// 吸収する。`[ZoneTransfer]` 節見出しの有無は問わない（キーの一致だけで探す）。
    /// 見つからない・数値として解釈できない場合は [`ZoneId::Unknown`]。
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

    /// 列のセル文言の i18n キー（動的キー解決用。en/ja の ftl に実在することは上のテストが縛る）。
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
    fn every_zone_has_a_distinct_label_key() {
        let keys: std::collections::HashSet<&'static str> =
            ZoneId::ALL.iter().map(|z| z.label_key()).collect();
        assert_eq!(keys.len(), ZoneId::ALL.len());
    }
}
