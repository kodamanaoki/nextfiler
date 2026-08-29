//! 更新日時の許容誤差（#1485）。**どこまでの差を「同時刻」とみなすか**を設定から解いた形。
//!
//! FAT/exFAT の更新日時は 2 秒粒度で、クラウド FS も往復で秒未満が丸められることがある。
//! アーカイブの DOS 時刻も同じく 2 秒粒度。厳密比較にすると、同一内容のファイルが往復した
//! というだけで恒久的に「新しい / 古い」と判定され続ける。
//!
//! # 適用する判定
//!
//! - [フォルダー比較でマーク](crate::application::folder_compare)（#861）の「逆ペインより新しい」
//! - [フォルダー同期](crate::application::folder_sync)（#940）の差分判定（同じ索引を通る）
//! - [上書き確認ダイアログ](crate::presentation::dialogs::overwrite_confirm_dialog)の「新しい」印
//!
//! # 適用しない判定
//!
//! **無人モードの「新しい方を残す」**（#1448）は据え置き＝厳密比較のまま。ローカルのネイティブ
//! 転送はこの方針を Windows シェルの `FOFX_KEEPNEWERFILE` に預けており、許容差を渡す手段が
//! 無い。クロス FS 側だけ緩めると、**同じ設定・同じ操作が宛先の種類で別物になる**——
//! `local_filesystem::transfer` が `expand_colliding_folders` でわざわざ粒度を揃えているのと
//! 同じ理由で、ここは割らない。
//!
//! # 単一ソース
//!
//! 比較そのものは [`TimestampTolerance::is_newer`] だけが持つ。判定側が各々 `>` を書くと、
//! 許容差を足した層と足していない層が混ざり、同じ 2 つのファイルが画面のどこを見るかで
//! 「新しい」だったり「同じ」だったりする。設定から解くのは
//! [`AppConfig::timestamp_tolerance`](crate::domain::config::AppConfig::timestamp_tolerance)
//! の 1 か所（#1448 の `unattended_policy` と同じ規約）。

use std::time::{Duration, SystemTime};

/// 未設定のときの許容差（秒）。
///
/// FAT/exFAT・DOS 時刻の粒度に合わせた 2 秒。#1485 以前は
/// [`folder_compare`](crate::application::folder_compare) が同じ値を定数で持っていたので、
/// 比較マークとフォルダー同期にとっては**既定のままなら挙動が変わらない**。上書き確認ダイアログの
/// 「新しい」印だけは厳密比較だったため、既定でも印の出方が変わる（それが #1485 の狙い）。
pub const DEFAULT_TOLERANCE_SECS: u32 = 2;

/// 設定で受け付ける上限（秒）＝ 1 日。
///
/// 夏時間の 1 時間差（3600）を吸収したい運用が実在するので秒単位では足りないが、無制限にすると
/// 「何もかも同時刻」になり比較機能そのものが黙って死ぬ。読み出し時にここへクランプする
/// （`watch.debounce_ms` / `icons.timeout_ms` と同じ規約——**クランプは解決側が持つ**）。
pub const MAX_TOLERANCE_SECS: u32 = 24 * 60 * 60;

/// 更新日時の比較で「同時刻」とみなす差（#1485）。
///
/// `Duration::ZERO` は厳密比較（1ns でも差があれば新旧が付く）。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TimestampTolerance(Duration);

impl Default for TimestampTolerance {
    /// 未設定＝[`DEFAULT_TOLERANCE_SECS`]。
    fn default() -> Self {
        Self::from_secs(DEFAULT_TOLERANCE_SECS)
    }
}

impl TimestampTolerance {
    /// 厳密比較（許容差なし）。
    pub const STRICT: Self = Self(Duration::ZERO);

    /// 秒から作る。[`MAX_TOLERANCE_SECS`] を超える値はそこへクランプする。
    pub fn from_secs(secs: u32) -> Self {
        Self(Duration::from_secs(secs.min(MAX_TOLERANCE_SECS) as u64))
    }

    /// 設定に書かれた値から解く。`None`（未設定）は [`DEFAULT_TOLERANCE_SECS`]。
    ///
    /// **`Some(0)` は厳密比較**で、未設定とは別物。「既定に戻す」と「誤差を許さない」を
    /// 同じ値へ畳むと、厳密比較を選べなくなる。
    pub fn from_config_secs(secs: Option<u32>) -> Self {
        match secs {
            Some(secs) => Self::from_secs(secs),
            None => Self::default(),
        }
    }

    /// 解決後の秒数。設定パネルは保存済みの生値（`Option<u32>`）をそのまま出すので、これを
    /// 読むのは**クランプと既定の解決結果を確かめる側**（テスト・診断）になる。
    pub fn as_secs(self) -> u32 {
        self.0.as_secs() as u32
    }

    /// `a` が `b` より許容差を**超えて**新しいか。
    ///
    /// どちらかが不明なら `false`。判定できないものを「新しい」と扱うと、差分コピーの対象が
    /// 「本当に新しいもの」より広がってしまうため、不明側は差分なしへ倒す（#861 からの規約）。
    ///
    /// 境界は**超えたときだけ**真——許容差 2 秒でちょうど 2 秒の差は「同時刻」。FAT の粒度が
    /// 2 秒なので、丸めで生じうる最大の差がちょうど 2 秒になる。
    pub fn is_newer(self, a: Option<SystemTime>, b: Option<SystemTime>) -> bool {
        let (Some(a), Some(b)) = (a, b) else {
            return false;
        };
        a.duration_since(b).is_ok_and(|d| d > self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    fn at(secs: u64) -> Option<SystemTime> {
        Some(UNIX_EPOCH + Duration::from_secs(secs))
    }

    #[test]
    fn the_default_matches_the_fat_granularity() {
        assert_eq!(
            TimestampTolerance::default().as_secs(),
            DEFAULT_TOLERANCE_SECS
        );
        assert_eq!(TimestampTolerance::STRICT.as_secs(), 0);
    }

    /// 未設定と `0` は別物。畳むと厳密比較を選べなくなる。
    #[test]
    fn an_explicit_zero_is_strict_but_absent_is_the_default() {
        assert_eq!(
            TimestampTolerance::from_config_secs(None),
            TimestampTolerance::default()
        );
        assert_eq!(
            TimestampTolerance::from_config_secs(Some(0)),
            TimestampTolerance::STRICT
        );
    }

    #[test]
    fn values_above_the_maximum_clamp() {
        assert_eq!(
            TimestampTolerance::from_config_secs(Some(u32::MAX)).as_secs(),
            MAX_TOLERANCE_SECS
        );
        assert_eq!(
            TimestampTolerance::from_config_secs(Some(MAX_TOLERANCE_SECS)).as_secs(),
            MAX_TOLERANCE_SECS
        );
    }

    /// ちょうど許容差ぶんの差は「同時刻」で、そこを少しでも超えると「新しい」。
    ///
    /// 刻みに 1µs を使うのは、`SystemTime` の分解能が OS で違うため（Windows は FILETIME の
    /// 100ns 刻み）。1ns を足しても丸められて同じ時刻になり、**境界を測れていないのに
    /// 緑になる**テストができてしまう。
    #[test]
    fn the_boundary_is_exclusive() {
        let two = TimestampTolerance::from_secs(2);
        assert!(!two.is_newer(at(102), at(100)), "ちょうど 2 秒差は同時刻");
        let just_over = Some(UNIX_EPOCH + Duration::from_secs(102) + Duration::from_micros(1));
        assert!(two.is_newer(just_over, at(100)), "2 秒を超えたら新しい");
    }

    /// 厳密比較では秒未満の差でも新旧が付く。
    #[test]
    fn strict_separates_the_smallest_difference() {
        let strict = TimestampTolerance::STRICT;
        assert!(!strict.is_newer(at(100), at(100)));
        let epsilon = Some(UNIX_EPOCH + Duration::from_secs(100) + Duration::from_micros(1));
        assert!(strict.is_newer(epsilon, at(100)));
    }

    /// 古い側・欠測はどちらも `false`。
    #[test]
    fn older_or_unknown_is_not_newer() {
        let two = TimestampTolerance::from_secs(2);
        assert!(!two.is_newer(at(100), at(200)));
        assert!(!two.is_newer(None, at(100)));
        assert!(!two.is_newer(at(100), None));
        assert!(!two.is_newer(None, None));
    }
}
