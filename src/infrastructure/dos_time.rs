//! MS-DOS 形式の日時を `SystemTime` へ変換するユーティリティ。
//!
//! ZIP / RAR / CAB / LZH(level 0/1) が格納する日時は **MS-DOS 形式**で、
//! タイムゾーン情報を持たない「現地時刻の壁時計」である。Windows Explorer は
//! これをそのまま現地時刻として表示するため、本アプリも同じ規約に揃える（#1154）。
//!
//! これを UTC とみなすと、表示側 (`item_model`) が `DateTime<Local>` へ再変換する分だけ
//! タイムゾーンオフセットぶん進んで見える。
//!
//! なお 7z (Windows FILETIME) / tar・gz (Unix エポック秒) / ISO (GMT オフセット付き) の
//! ように元データが UTC 基準の形式は対象外で、これらは各プロバイダーがそのまま扱う。

use chrono::{
    DateTime, Datelike, Local, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta,
    TimeZone, Timelike,
};
use std::time::SystemTime;

/// DST 開始で存在しない壁時計を前進させて解決するときの刻み幅（分）。
///
/// Lord Howe Island の 30 分ギャップなど 1 時間未満の遷移にも合わせられるよう 15 分刻みにする。
const DST_GAP_STEP_MINUTES: i64 = 15;

/// DST 開始で存在しない壁時計を前進させる上限（分）。
///
/// 現実のタイムゾーン遷移で最大のものでも 2 時間に収まる。
const DST_GAP_MAX_MINUTES: i64 = 120;

/// タイムゾーン情報を持たない MS-DOS 形式の日時を、**現地時刻**として `SystemTime` に変換する。
///
/// DST の折り返しの扱い:
///
/// - [`LocalResult::Ambiguous`]（DST 終了で同じ壁時計が 2 回現れる）→ **早い方**（遷移前の
///   オフセット）を採用する。
/// - [`LocalResult::None`]（DST 開始で壁時計が飛ばされ存在しない）→ 15 分刻みで最大 2 時間まで
///   前進させ、最初に解決できた時刻を採用する。ギャップ長ぶんずらすのと同じ結果になる。
///   無言で `None` を返して更新日時を失う経路を残さないための措置で、上限まで解決できなかった
///   場合のみ `None` を返す。
pub fn dos_local_to_system_time(naive: NaiveDateTime) -> Option<SystemTime> {
    resolve_in_time_zone(&Local, naive)
}

/// 分解済みの MS-DOS 日時フィールドを、**現地時刻**として `SystemTime` に変換する。
///
/// 折り返しの扱いは [`dos_local_to_system_time`] と同じ。
pub fn dos_ymd_hms_to_system_time(
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
) -> Option<SystemTime> {
    let date = NaiveDate::from_ymd_opt(year, month, day)?;
    let time = NaiveTime::from_hms_opt(hour, minute, second)?;
    dos_local_to_system_time(NaiveDateTime::new(date, time))
}

/// MS-DOS の日付/時刻ビット列（上位 16 bit が日付、下位 16 bit が時刻）を
/// **現地時刻**として `SystemTime` に変換する。
///
/// 全ビット 0 は「日時なし」を表すため `None` を返す。
/// 折り返しの扱いは [`dos_local_to_system_time`] と同じ。
pub fn dos_bits_to_system_time(dos_datetime: u32) -> Option<SystemTime> {
    if dos_datetime == 0 {
        return None;
    }
    let second = (dos_datetime & 0x1f) * 2;
    let minute = (dos_datetime >> 5) & 0x3f;
    let hour = (dos_datetime >> 11) & 0x1f;
    let day = (dos_datetime >> 16) & 0x1f;
    let month = (dos_datetime >> 21) & 0x0f;
    let year = ((dos_datetime >> 25) & 0x7f) as i32 + 1980;

    dos_ymd_hms_to_system_time(year, month, day, hour, minute, second)
}

/// [`dos_local_to_system_time`] の逆変換。`SystemTime` を**現地時刻の壁時計**にして、
/// MS-DOS の `(日付, 時刻)` ビット列（それぞれ 16 bit）へ詰める。
///
/// 秒は 2 秒単位に切り捨てる。MS-DOS 形式が表せる 1980 年未満・2107 年超は `None`。
/// 書き込み側（書庫への追加・日時変更）が、読み側と同じ「現地時刻の壁時計」の規約で
/// 格納するための対（#1154）。
pub fn system_time_to_dos_local(t: SystemTime) -> Option<(u16, u16)> {
    let local = DateTime::<Local>::from(t);
    let year = local.year();
    if !(1980..=2107).contains(&year) {
        return None;
    }
    let date = (((year - 1980) as u16) << 9) | ((local.month() as u16) << 5) | local.day() as u16;
    let time = ((local.hour() as u16) << 11)
        | ((local.minute() as u16) << 5)
        | (local.second() / 2) as u16;
    Some((date, time))
}

/// 壁時計を指定タイムゾーンの一時点へ解決する。
///
/// DST の折り返し規約の実体はここにある。CI は単一タイムゾーンでしか回らないため、
/// テストでは `Local` の代わりに DST を持つテスト用タイムゾーンを渡して検証する。
fn resolve_in_time_zone<Tz: TimeZone>(tz: &Tz, naive: NaiveDateTime) -> Option<SystemTime> {
    let mut shift_minutes = 0i64;
    loop {
        let candidate = naive.checked_add_signed(TimeDelta::minutes(shift_minutes))?;
        match tz.from_local_datetime(&candidate) {
            LocalResult::Single(dt) => return Some(SystemTime::from(dt)),
            LocalResult::Ambiguous(earliest, _) => return Some(SystemTime::from(earliest)),
            LocalResult::None => {
                shift_minutes += DST_GAP_STEP_MINUTES;
                if shift_minutes > DST_GAP_MAX_MINUTES {
                    return None;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Datelike, FixedOffset, Timelike, Utc};

    /// `SystemTime` を現地時刻の壁時計へ戻す。表示側 (`item_model`) と同じ変換。
    fn to_local(t: SystemTime) -> DateTime<Local> {
        DateTime::<Local>::from(t)
    }

    /// CI は単一タイムゾーンでしか回らないため「UTC で何時か」ではなく
    /// 「入力の壁時計 == 現地時刻の壁時計」で検証する。
    #[test]
    fn dos_local_keeps_the_wall_clock_in_local_time() {
        let naive = NaiveDate::from_ymd_opt(2026, 7, 30)
            .unwrap()
            .and_hms_opt(18, 45, 0)
            .unwrap();
        let local = to_local(dos_local_to_system_time(naive).expect("変換できるべき"));

        assert_eq!(local.year(), 2026);
        assert_eq!(local.month(), 7);
        assert_eq!(local.day(), 30);
        assert_eq!(local.hour(), 18);
        assert_eq!(local.minute(), 45);
        assert_eq!(local.second(), 0);
    }

    #[test]
    fn dos_ymd_hms_keeps_the_wall_clock_in_local_time() {
        let local =
            to_local(dos_ymd_hms_to_system_time(2024, 1, 1, 12, 0, 0).expect("変換できるべき"));

        assert_eq!(
            local.format("%Y-%m-%d %H:%M:%S").to_string(),
            "2024-01-01 12:00:00"
        );
    }

    #[test]
    fn dos_bits_decodes_fields_and_keeps_the_wall_clock() {
        // 1985-01-01 09:00:00 を MS-DOS ビット列で組み立てる
        // 日付: (1985-1980) << 9 | 1 << 5 | 1、時刻: 9 << 11
        let dos = (((5u32 << 9) | (1 << 5) | 1) << 16) | (9u32 << 11);
        let local = to_local(dos_bits_to_system_time(dos).expect("変換できるべき"));

        assert_eq!(
            local.format("%Y-%m-%d %H:%M:%S").to_string(),
            "1985-01-01 09:00:00"
        );
    }

    /// MS-DOS の秒フィールドは 2 秒単位（格納値の 2 倍が実際の秒）。
    #[test]
    fn dos_bits_seconds_field_is_two_second_resolution() {
        // 2000-06-15 13:30:44 → 秒フィールドは 22
        let dos = (((20u32 << 9) | (6 << 5) | 15) << 16) | (13u32 << 11) | (30 << 5) | 22;
        let local = to_local(dos_bits_to_system_time(dos).expect("変換できるべき"));

        assert_eq!(
            local.format("%Y-%m-%d %H:%M:%S").to_string(),
            "2000-06-15 13:30:44"
        );
    }

    #[test]
    fn dos_bits_zero_means_no_timestamp() {
        assert_eq!(dos_bits_to_system_time(0), None);
    }

    #[test]
    fn invalid_date_fields_are_rejected() {
        // 月 13 / 日 32 は存在しない
        assert_eq!(dos_ymd_hms_to_system_time(2026, 13, 1, 0, 0, 0), None);
        assert_eq!(dos_ymd_hms_to_system_time(2026, 1, 32, 0, 0, 0), None);
        // 時 24 も存在しない
        assert_eq!(dos_ymd_hms_to_system_time(2026, 1, 1, 24, 0, 0), None);
    }

    /// 逆変換は読み側と対称: ビット列 → `SystemTime` → ビット列で元に戻る。
    #[test]
    fn system_time_to_dos_local_round_trips_with_dos_local_to_system_time() {
        // 2000-06-15 13:30:44（秒は 2 秒単位に収まる値）
        let naive = NaiveDate::from_ymd_opt(2000, 6, 15)
            .unwrap()
            .and_hms_opt(13, 30, 44)
            .unwrap();
        let t = dos_local_to_system_time(naive).expect("変換できるべき");
        let (date, time) = system_time_to_dos_local(t).expect("変換できるべき");

        assert_eq!(date, ((20u16 << 9) | (6 << 5) | 15));
        assert_eq!(time, ((13u16 << 11) | (30 << 5) | 22));
        let back = dos_bits_to_system_time(((date as u32) << 16) | time as u32).unwrap();
        assert_eq!(back, t);
    }

    /// 奇数秒は 2 秒単位へ切り捨てる。
    #[test]
    fn system_time_to_dos_local_truncates_odd_seconds() {
        let naive = NaiveDate::from_ymd_opt(2024, 1, 1)
            .unwrap()
            .and_hms_opt(12, 0, 59)
            .unwrap();
        let t = dos_local_to_system_time(naive).unwrap();
        let (_, time) = system_time_to_dos_local(t).unwrap();
        assert_eq!(time & 0x1f, 29);
    }

    /// 1980 未満・2107 超は MS-DOS 形式で表せない。
    #[test]
    fn system_time_to_dos_local_rejects_out_of_range_years() {
        let before = NaiveDate::from_ymd_opt(1979, 12, 31)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap();
        let after = NaiveDate::from_ymd_opt(2108, 1, 2)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap();
        assert_eq!(
            system_time_to_dos_local(dos_local_to_system_time(before).unwrap()),
            None
        );
        assert_eq!(
            system_time_to_dos_local(dos_local_to_system_time(after).unwrap()),
            None
        );
        assert_eq!(system_time_to_dos_local(SystemTime::UNIX_EPOCH), None);
    }

    // --- DST の折り返し規約 ---
    //
    // `Local` は CI（および開発機）のタイムゾーン次第で DST を持たないため、
    // 折り返し規約は下のテスト用タイムゾーンで検証する。

    /// 標準時 UTC+0、夏時間で `gap_minutes` ぶん進むテスト用タイムゾーン。
    ///
    /// - 夏時間開始: 2026-03-29 01:00 UTC（現地 01:00 から `gap_minutes` ぶんが存在しない）
    /// - 夏時間終了: 2026-10-25 01:00 UTC（現地 01:00 から `gap_minutes` ぶんが 2 回現れる）
    #[derive(Clone, Debug)]
    struct TestDst {
        gap_minutes: i64,
    }

    impl TestDst {
        fn std_offset(&self) -> FixedOffset {
            FixedOffset::east_opt(0).unwrap()
        }

        fn dst_offset(&self) -> FixedOffset {
            FixedOffset::east_opt((self.gap_minutes * 60) as i32).unwrap()
        }

        /// 夏時間開始の瞬間（UTC）。
        fn dst_start_utc() -> NaiveDateTime {
            NaiveDate::from_ymd_opt(2026, 3, 29)
                .unwrap()
                .and_hms_opt(1, 0, 0)
                .unwrap()
        }

        /// 夏時間終了の瞬間（UTC）。
        fn dst_end_utc() -> NaiveDateTime {
            NaiveDate::from_ymd_opt(2026, 10, 25)
                .unwrap()
                .and_hms_opt(1, 0, 0)
                .unwrap()
        }
    }

    impl TimeZone for TestDst {
        type Offset = FixedOffset;

        fn from_offset(offset: &FixedOffset) -> Self {
            TestDst {
                gap_minutes: i64::from(offset.local_minus_utc()) / 60,
            }
        }

        fn offset_from_local_date(&self, _local: &NaiveDate) -> LocalResult<FixedOffset> {
            LocalResult::Single(self.std_offset())
        }

        fn offset_from_local_datetime(&self, local: &NaiveDateTime) -> LocalResult<FixedOffset> {
            let gap = TimeDelta::minutes(self.gap_minutes);
            // 標準時のまま迎える境界（現地 01:00）
            let gap_start = Self::dst_start_utc();
            let gap_end = gap_start + gap;
            let ambiguous_start = Self::dst_end_utc();
            let ambiguous_end = ambiguous_start + gap;

            if *local < gap_start {
                LocalResult::Single(self.std_offset())
            } else if *local < gap_end {
                // 飛ばされて存在しない壁時計
                LocalResult::None
            } else if *local < ambiguous_start {
                LocalResult::Single(self.dst_offset())
            } else if *local < ambiguous_end {
                // 2 回現れる壁時計。早い方（夏時間側）を先に返す
                LocalResult::Ambiguous(self.dst_offset(), self.std_offset())
            } else {
                LocalResult::Single(self.std_offset())
            }
        }

        fn offset_from_utc_date(&self, _utc: &NaiveDate) -> FixedOffset {
            self.std_offset()
        }

        fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> FixedOffset {
            if *utc >= Self::dst_start_utc() && *utc < Self::dst_end_utc() {
                self.dst_offset()
            } else {
                self.std_offset()
            }
        }
    }

    fn utc_string(t: SystemTime) -> String {
        DateTime::<Utc>::from(t)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string()
    }

    /// DST 終了で 2 回現れる壁時計は早い方（遷移前オフセット）を採る。
    #[test]
    fn ambiguous_wall_clock_resolves_to_the_earliest_instant() {
        let tz = TestDst { gap_minutes: 60 };
        let naive = NaiveDate::from_ymd_opt(2026, 10, 25)
            .unwrap()
            .and_hms_opt(1, 30, 0)
            .unwrap();

        // 早い方 = 夏時間 (+01:00) 側 → UTC 00:30
        assert_eq!(
            utc_string(resolve_in_time_zone(&tz, naive).expect("解決できるべき")),
            "2026-10-25 00:30:00"
        );
    }

    /// DST 開始で存在しない壁時計は前進させて解決する（1 時間ギャップ）。
    #[test]
    fn nonexistent_wall_clock_is_shifted_forward_over_a_one_hour_gap() {
        let tz = TestDst { gap_minutes: 60 };
        let naive = NaiveDate::from_ymd_opt(2026, 3, 29)
            .unwrap()
            .and_hms_opt(1, 30, 0)
            .unwrap();

        // 01:30 → 01:45 → 02:00 で解決。夏時間 (+01:00) なので UTC 01:00
        assert_eq!(
            utc_string(resolve_in_time_zone(&tz, naive).expect("解決できるべき")),
            "2026-03-29 01:00:00"
        );
    }

    /// 30 分ギャップ（Lord Howe Island 相当）でも 15 分刻みで解決できる。
    #[test]
    fn nonexistent_wall_clock_is_shifted_forward_over_a_half_hour_gap() {
        let tz = TestDst { gap_minutes: 30 };
        let naive = NaiveDate::from_ymd_opt(2026, 3, 29)
            .unwrap()
            .and_hms_opt(1, 15, 0)
            .unwrap();

        // 01:15 → 01:30 で解決。夏時間 (+00:30) なので UTC 01:00
        assert_eq!(
            utc_string(resolve_in_time_zone(&tz, naive).expect("解決できるべき")),
            "2026-03-29 01:00:00"
        );
    }

    /// 上限（2 時間）を超えるギャップは解決できず `None`。
    #[test]
    fn nonexistent_wall_clock_beyond_the_limit_gives_none() {
        let tz = TestDst { gap_minutes: 180 };
        let naive = NaiveDate::from_ymd_opt(2026, 3, 29)
            .unwrap()
            .and_hms_opt(1, 30, 0)
            .unwrap();

        assert_eq!(resolve_in_time_zone(&tz, naive), None);
    }

    /// ギャップにも重複にもかからない通常の壁時計はそのまま解決する。
    #[test]
    fn ordinary_wall_clock_resolves_without_shifting() {
        let tz = TestDst { gap_minutes: 60 };
        let naive = NaiveDate::from_ymd_opt(2026, 7, 30)
            .unwrap()
            .and_hms_opt(18, 45, 0)
            .unwrap();

        // 夏時間 (+01:00) の期間内 → UTC 17:45
        assert_eq!(
            utc_string(resolve_in_time_zone(&tz, naive).expect("解決できるべき")),
            "2026-07-30 17:45:00"
        );
    }
}
