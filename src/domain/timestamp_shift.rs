//! タイムスタンプの相対シフト（#1465）。デジカメの時計ズレ補正のように、**元の日時を基準に
//! 一定量だけずらす**指定を表す。
//!
//! # 構文
//!
//! ```text
//! [±]Y:M:D [±]H:M:S    2 群 = 日付部 + 時刻部
//! [±]H:M:S             1 群 = 時刻部のみ
//! ```
//!
//! 符号は**群ごと**に付き、省略すれば `+`。各群は必ず 3 要素で、欠けても余っても読まない
//! （`1:30` を「1 分 30 秒」と読むか「1 時間 30 分」と読むかは決められない——どちらに倒しても
//! 半分の利用者が黙って別の量をずらすので、要素数を固定して弾く）。
//!
//! 1 群を**時刻部**と読むのは、時計ズレ補正でずらしたいのがほぼ時分秒だからで、Directory Opus
//! の Time Shifting とも一致する（`+1:30:00` = 1 時間 30 分進める）。
//!
//! # 適用の規約
//!
//! 年・月・日は**暦の加算**、時・分・秒は**絶対時間の加算**。
//!
//! - 年月を動かした先に日が無ければ**月末へ丸める**（1/31 の 1 か月後は 2/28、閏年なら 2/29）。
//!   [`DateTimeField`](crate::presentation::components::date_time_field) が上下キーで年月を
//!   動かすときの規約と同じで、同じダイアログの中で 2 通りの丸めが混ざらないようにしてある。
//! - 「1 日戻す」は 24 時間ではなく**前日の同じ時刻**。夏時間のある地域では両者が 1 時間ずれる
//!   ので、暦の日として足す側を採る。
//! - 逆に時分秒は絶対時間で足す。「1 時間進める」は時計ズレの補正そのもので、暦の都合で
//!   1 時間以外になっては用を成さない。
//!
//! # 単一ソース
//!
//! 綴りの解釈（[`TimestampShift::parse`]）と適用（[`TimestampShift::apply`]）はここだけが持つ。
//! ダイアログは入力欄の文字列を渡すだけ、適用側は項目ごとの旧日時を渡すだけで、どちらも
//! 暦の計算を書かない。

use chrono::{DateTime, Datelike, Days, Local, Months, TimeDelta, TimeZone};
use std::time::SystemTime;

/// 1 要素に書ける最大値。
///
/// 上限そのものに意味があるのではなく、**桁を取り違えた指定を事故にしない**ためにある
/// （[`split_size::MAX_PARTS`](crate::domain::split_size::MAX_PARTS) と同じ役目）。4 桁あれば
/// 年でも秒でも現実的な指定は通り、内部の加算が i64 から溢れる余地も無くなる。
pub const MAX_COMPONENT: u32 = 9999;

/// 適用結果として認める西暦の下限。
///
/// Windows のファイル時刻（`FILETIME`）の紀元が 1601-01-01 で、これより前の日時はそもそも
/// 書き込めない。
pub const MIN_YEAR: i32 = 1601;

/// 適用結果として認める西暦の上限。
///
/// 日時ピッカー（`DateTimeField`）が受け付ける上限と同じ。ここを越える結果を書き込めても
/// ダイアログでは表示も編集もできず、Undo で戻すまで手が出せなくなる。
pub const MAX_YEAR: i32 = 9999;

/// 相対シフト量（#1465）。
///
/// 年と月は月数へ、時分秒は秒数へ畳んで持つ——符号は群ごとに 1 つなので、群の中の要素を
/// 別々に持つ意味が無い。日だけ独立しているのは、暦の加算で月末の丸めが挟まるため
/// （[`Self::apply`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TimestampShift {
    /// 日付部の年・月を畳んだ月数（符号つき）。
    months: i64,
    /// 日付部の日数（符号つき）。
    days: i64,
    /// 時刻部を畳んだ秒数（符号つき）。
    seconds: i64,
}

impl TimestampShift {
    /// 入力欄の綴りを読む。読めない綴りは `None`（理由は区別しない——画面に出す文言は
    /// 書式の案内 1 つで、どこが悪いかを言い分けても打ち直す先は同じ入力欄になる）。
    pub fn parse(text: &str) -> Option<Self> {
        // 群の区切りは空白。全角空白で区切られても読めるよう `split_whitespace` に任せる。
        let groups: Vec<&str> = text.split_whitespace().collect();
        let (date, time) = match groups.as_slice() {
            [time] => (None, *time),
            [date, time] => (Some(*date), *time),
            _ => return None,
        };

        let (months, days) = match date {
            Some(group) => {
                let (sign, [years, months, days]) = parse_group(group)?;
                (
                    sign * (i64::from(years) * 12 + i64::from(months)),
                    sign * i64::from(days),
                )
            }
            None => (0, 0),
        };
        let (sign, [hours, minutes, seconds]) = parse_group(time)?;
        let seconds =
            sign * (i64::from(hours) * 3600 + i64::from(minutes) * 60 + i64::from(seconds));

        Some(Self {
            months,
            days,
            seconds,
        })
    }

    /// 何も動かさない指定か。読めた綴りでも `0:0:0 0:0:0` は変更にならないので、投入する側が
    /// 「種別を 1 つもチェックしていない」場合と同じく手前で止められるようにしておく。
    pub fn is_zero(&self) -> bool {
        self.months == 0 && self.days == 0 && self.seconds == 0
    }

    /// `base` をこの量だけずらす。表現できる範囲（[`MIN_YEAR`]..=[`MAX_YEAR`]）を外れる結果と、
    /// **その地域に存在しない時刻**（夏時間で飛ぶ 1 時間）は `None`。同じ時刻が 2 回来る側は
    /// 早いほうを採って通す（[`resolve_local`]）。
    ///
    /// 適用順は 年月 → 日 → 時分秒。年月を先に動かして月末へ丸めてから日を足すので、
    /// 「1 か月と 1 日後」は「月末へ丸めた翌月の日付の翌日」になる。
    pub fn apply(&self, base: SystemTime) -> Option<SystemTime> {
        let dt: DateTime<Local> = base.into();

        let dt = add_months(dt, self.months)?;
        let dt = add_days(dt, self.days)?;
        let dt = dt.checked_add_signed(TimeDelta::try_seconds(self.seconds)?)?;

        if dt.year() < MIN_YEAR || dt.year() > MAX_YEAR {
            return None;
        }
        Some(dt.into())
    }
}

/// 1 群（`[±]a:b:c`）を符号と 3 要素へ分ける。
fn parse_group(group: &str) -> Option<(i64, [u32; 3])> {
    let (sign, rest) = match group.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, group.strip_prefix('+').unwrap_or(group)),
    };

    let mut parts = rest.split(':');
    let mut values = [0u32; 3];
    for slot in values.iter_mut() {
        let part = parts.next()?;
        // `parse` は前置の `+` や空白を通してしまうので、数字だけであることを先に確かめる。
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let value: u32 = part.parse().ok()?;
        if value > MAX_COMPONENT {
            return None;
        }
        *slot = value;
    }
    // 4 要素目があれば読まない（`1:2:3:4` を黙って前 3 つとして扱わない）。
    if parts.next().is_some() {
        return None;
    }

    Some((sign, values))
}

/// 暦の月を足す（負なら引く）。存在しない日は月末へ丸められる（chrono の `Months` の規約）。
fn add_months(dt: DateTime<Local>, months: i64) -> Option<DateTime<Local>> {
    let count = Months::new(u32::try_from(months.unsigned_abs()).ok()?);
    let naive = if months < 0 {
        dt.naive_local().checked_sub_months(count)
    } else {
        dt.naive_local().checked_add_months(count)
    }?;
    resolve_local(naive)
}

/// 暦の日を足す（負なら引く）。24 時間ではなく「翌日の同じ時刻」。
fn add_days(dt: DateTime<Local>, days: i64) -> Option<DateTime<Local>> {
    let count = Days::new(days.unsigned_abs());
    let naive = if days < 0 {
        dt.naive_local().checked_sub_days(count)
    } else {
        dt.naive_local().checked_add_days(count)
    }?;
    resolve_local(naive)
}

/// 暦の上で決めた壁時計をローカル時刻へ戻す。
///
/// **2 回現れる時刻は早いほうを採り、`None` にするのは本当に存在しない時刻だけ。**
/// `DateTime::<Local>::checked_add_days` などが内部で呼ぶ `.single()` は、夏時間の戻る側
/// （同じ時刻が 2 回来る 1 時間）でも `None` を返す。そのまま使うと、その 1 時間に撮った写真
/// だけが「ずらせない項目」として黙って除外される——**その瞬間は実在する**ので拒む理由が無い。
///
/// 夏時間を持たない地域（日本など）ではどちらの分岐も通らないため、この違いは現れない。
fn resolve_local(naive: chrono::NaiveDateTime) -> Option<DateTime<Local>> {
    Local.from_local_datetime(&naive).earliest()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Timelike};

    /// ローカル時刻から `SystemTime` を作る（テストの基準日時）。
    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> SystemTime {
        Local
            .with_ymd_and_hms(y, mo, d, h, mi, s)
            .single()
            .expect("基準日時を作れない")
            .into()
    }

    /// `SystemTime` をローカルの年月日時分秒へ戻す（比較用）。
    fn parts(t: SystemTime) -> (i32, u32, u32, u32, u32, u32) {
        let dt: DateTime<Local> = t.into();
        (
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second(),
        )
    }

    /// 読めた綴りを基準日時へ当てて結果を見る、というテストの定型。
    fn shifted(expr: &str, base: SystemTime) -> (i32, u32, u32, u32, u32, u32) {
        let shift = TimestampShift::parse(expr).unwrap_or_else(|| panic!("{expr} を読めない"));
        parts(
            shift
                .apply(base)
                .unwrap_or_else(|| panic!("{expr} を適用できない")),
        )
    }

    /// Issue #1465 の例その 1。**群が 1 つなら時刻部**として読む。
    #[test]
    fn a_single_group_is_the_time_part() {
        assert_eq!(
            shifted("+1:30:00", at(2026, 8, 30, 10, 0, 0)),
            (2026, 8, 30, 11, 30, 0),
            "1 群を日付部として読むと 1 年 30 か月後になってしまう"
        );
    }

    /// Issue #1465 の例その 2。**群が 2 つなら日付部 + 時刻部**で、`-0:0:1 0:0:0` は 1 日戻す。
    #[test]
    fn two_groups_are_the_date_part_then_the_time_part() {
        assert_eq!(
            shifted("-0:0:1 0:0:0", at(2026, 8, 30, 10, 0, 0)),
            (2026, 8, 29, 10, 0, 0)
        );
    }

    /// 符号は群ごとに独立する。日付部を戻して時刻部を進める、が書ける。
    #[test]
    fn each_group_carries_its_own_sign() {
        assert_eq!(
            shifted("-0:0:1 +2:0:0", at(2026, 8, 30, 10, 0, 0)),
            (2026, 8, 29, 12, 0, 0)
        );
    }

    /// 符号を省いたら進める側。
    #[test]
    fn the_sign_defaults_to_forward() {
        assert_eq!(
            shifted("0:0:1 0:0:0", at(2026, 8, 30, 10, 0, 0)),
            (2026, 8, 31, 10, 0, 0)
        );
    }

    /// 年は 12 か月として畳まれ、月と一緒に 1 つの符号で動く。
    #[test]
    fn years_and_months_move_together_under_one_sign() {
        assert_eq!(
            shifted("-1:2:0 0:0:0", at(2026, 8, 30, 10, 0, 0)),
            (2025, 6, 30, 10, 0, 0)
        );
    }

    /// 年月を動かした先に日が無ければ**月末へ丸める**（`DateTimeField` と同じ規約）。
    #[test]
    fn the_day_is_clamped_to_the_end_of_the_month() {
        assert_eq!(
            shifted("0:1:0 0:0:0", at(2026, 1, 31, 10, 0, 0)),
            (2026, 2, 28, 10, 0, 0)
        );
    }

    /// 閏年なら丸め先は 2/29。
    #[test]
    fn the_clamp_follows_the_leap_year() {
        assert_eq!(
            shifted("0:1:0 0:0:0", at(2024, 1, 31, 10, 0, 0)),
            (2024, 2, 29, 10, 0, 0)
        );
    }

    /// 年月を先に丸めてから日を足す（順序が逆だと 1 日ずれる）。
    #[test]
    fn the_month_is_applied_before_the_day() {
        assert_eq!(
            shifted("0:1:1 0:0:0", at(2026, 1, 31, 10, 0, 0)),
            (2026, 3, 1, 10, 0, 0),
            "1/31 → (月末へ丸めて) 2/28 → 翌日 3/1"
        );
    }

    /// 時分秒は繰り上がって日付を越える。
    #[test]
    fn the_time_part_carries_into_the_date() {
        assert_eq!(
            shifted("0:0:0 25:0:0", at(2026, 8, 30, 10, 0, 0)),
            (2026, 8, 31, 11, 0, 0)
        );
    }

    /// 秒だけの補正（時計ズレの典型）。
    #[test]
    fn seconds_alone_move_the_clock() {
        assert_eq!(
            shifted("-0:0:37", at(2026, 8, 30, 10, 0, 0)),
            (2026, 8, 30, 9, 59, 23)
        );
    }

    /// 全 0 は「変化なし」。読めるが、投入する側は手前で止められる。
    #[test]
    fn an_all_zero_shift_is_readable_and_reports_itself_as_no_change() {
        let shift = TimestampShift::parse("0:0:0 0:0:0").expect("全 0 は読める");
        assert!(shift.is_zero());
        let base = at(2026, 8, 30, 10, 0, 0);
        assert_eq!(shift.apply(base), Some(base));
    }

    /// 読めない綴り。**要素数を固定する**ので `1:30` のような省略形は通さない。
    #[test]
    fn a_malformed_expression_is_refused() {
        for expr in [
            "",                  // 空欄
            "   ",               // 空白だけ
            "1:30",              // 要素が足りない（1 分 30 秒か 1 時間 30 分か決められない）
            "1:2:3:4",           // 要素が多い
            "1:2:3 4:5:6 7:8:9", // 群が多い
            "1:2:",              // 要素が空
            ":1:2",              // 先頭の要素が空
            "a:b:c",             // 数字でない
            "1:2:-3",            // 符号は群の先頭だけ
            "1:2:+3",
            "1: 2:3",    // 要素の中の空白（群が割れて要素数が合わなくなる）
            "10000:0:0", // 上限超え
            "0:0:0 10000:0:0",
            "--1:2:3",
            "+-1:2:3",
        ] {
            assert!(
                TimestampShift::parse(expr).is_none(),
                "{expr:?} を読めてしまった"
            );
        }
    }

    /// 表現できる範囲を外れる結果は適用しない（書けても直せなくなる）。
    #[test]
    fn a_result_outside_the_representable_range_is_refused() {
        let shift = TimestampShift::parse("9999:0:0 0:0:0").expect("読める");
        assert_eq!(
            shift.apply(at(2026, 8, 30, 10, 0, 0)),
            None,
            "上限（{MAX_YEAR}）を越える結果を返してはならない"
        );

        let back = TimestampShift::parse("-9999:0:0 0:0:0").expect("読める");
        assert_eq!(
            back.apply(at(2026, 8, 30, 10, 0, 0)),
            None,
            "下限（{MIN_YEAR}）を下回る結果を返してはならない"
        );
    }

    /// 境界のすぐ内側は通る（範囲の検査が広すぎないこと）。
    #[test]
    fn the_edge_of_the_range_is_still_applied() {
        let shift = TimestampShift::parse("1:0:0 0:0:0").expect("読める");
        assert_eq!(
            shift.apply(at(9998, 6, 15, 10, 0, 0)).map(parts),
            Some((9999, 6, 15, 10, 0, 0))
        );
    }
}
