//! 日時入力欄の値・書式・編集操作の純ロジック（#996）。
//!
//! Win32 の描画・入力配線を一切含まないため、フィールド送り・増減・数字入力・
//! うるう年のクランプを単体テストで固定できる。`SYSTEMTIME` は API 呼び出しを伴わない
//! ただのフィールド束なので、境界の変換もここに置く。

use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::UI::WindowsAndMessaging::WHEEL_DELTA;

/// 扱える最小の年。`SYSTEMTIME` → `FILETIME` 変換の下限に合わせる。
const MIN_YEAR: u16 = 1601;
/// 扱える最大の年。`SYSTEMTIME` の上限。
const MAX_YEAR: u16 = 9999;

/// 編集できるフィールド。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Year,
    Month,
    Day,
    Hour,
    Minute,
    Second,
}

impl Field {
    /// 表示桁数。数字入力で次のフィールドへ送るまでの桁数でもある。
    pub fn width(self) -> usize {
        if matches!(self, Field::Year) { 4 } else { 2 }
    }

    /// 取りうる最小値。
    pub fn min(self) -> u16 {
        match self {
            Field::Year => MIN_YEAR,
            Field::Month | Field::Day => 1,
            Field::Hour | Field::Minute | Field::Second => 0,
        }
    }

    /// 取りうる最大値。日は年月に依存するため現在値を受け取る。
    pub fn max(self, parts: &DateTimeParts) -> u16 {
        match self {
            Field::Year => MAX_YEAR,
            Field::Month => 12,
            Field::Day => days_in_month(parts.year, parts.month),
            Field::Hour => 23,
            Field::Minute | Field::Second => 59,
        }
    }
}

/// 書式を分解した 1 要素。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    /// 区切り文字など、そのまま描くだけの文字列。
    Literal(String),
    /// 編集対象のフィールド。
    Field(Field),
}

/// 認識する書式トークン。前方一致で長いものから試すため、`yyyy` を先頭に置く。
const TOKENS: [(&str, Field); 6] = [
    ("yyyy", Field::Year),
    ("MM", Field::Month),
    ("dd", Field::Day),
    ("HH", Field::Hour),
    ("mm", Field::Minute),
    ("ss", Field::Second),
];

/// 書式文字列をセグメント列へ分解する。未知の文字は直前のリテラルへ足す。
pub fn parse_format(format: &str) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::new();
    let mut rest = format;
    while !rest.is_empty() {
        if let Some(&(token, field)) = TOKENS.iter().find(|(t, _)| rest.starts_with(t)) {
            out.push(Segment::Field(field));
            rest = &rest[token.len()..];
            continue;
        }
        // トークンでない先頭 1 文字はリテラル。マルチバイトも 1 文字単位で送る。
        let c = match rest.chars().next() {
            Some(c) => c,
            None => break,
        };
        match out.last_mut() {
            Some(Segment::Literal(s)) => s.push(c),
            _ => out.push(Segment::Literal(c.to_string())),
        }
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// うるう年か。
fn is_leap_year(year: u16) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

/// 指定年月の日数。月が範囲外なら 31 を返す（値は常にクランプ済みなので通常到達しない）。
fn days_in_month(year: u16, month: u16) -> u16 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 31,
    }
}

/// 日時の各要素。常に有効な組み合わせ（日は月末以下）に保たれる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateTimeParts {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
}

impl Default for DateTimeParts {
    fn default() -> Self {
        Self {
            year: MIN_YEAR,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
        }
    }
}

impl DateTimeParts {
    /// `SYSTEMTIME` から取り込む。壊れた値が来ても有効な組み合わせへ丸める。
    pub fn from_system_time(st: SYSTEMTIME) -> Self {
        let mut parts = Self {
            year: st.wYear.clamp(MIN_YEAR, MAX_YEAR),
            month: st.wMonth.clamp(1, 12),
            day: st.wDay.max(1),
            hour: st.wHour.min(23),
            minute: st.wMinute.min(59),
            second: st.wSecond.min(59),
        };
        parts.clamp_day();
        parts
    }

    pub fn to_system_time(self) -> SYSTEMTIME {
        SYSTEMTIME {
            wYear: self.year,
            wMonth: self.month,
            wDay: self.day,
            wHour: self.hour,
            wMinute: self.minute,
            wSecond: self.second,
            wDayOfWeek: 0,
            wMilliseconds: 0,
        }
    }

    pub fn get(&self, field: Field) -> u16 {
        match field {
            Field::Year => self.year,
            Field::Month => self.month,
            Field::Day => self.day,
            Field::Hour => self.hour,
            Field::Minute => self.minute,
            Field::Second => self.second,
        }
    }

    /// フィールドへ値を入れる。年・月を動かしたときは日を月末へ丸める
    /// （3/31 から月を 4 へ送ると 4/30 になる）。
    pub fn set(&mut self, field: Field, value: u16) {
        match field {
            Field::Year => {
                self.year = value.clamp(MIN_YEAR, MAX_YEAR);
                self.clamp_day();
            }
            Field::Month => {
                self.month = value.clamp(1, 12);
                self.clamp_day();
            }
            Field::Day => {
                self.day = value.clamp(1, days_in_month(self.year, self.month));
            }
            Field::Hour => self.hour = value.min(23),
            Field::Minute => self.minute = value.min(59),
            Field::Second => self.second = value.min(59),
        }
    }

    fn clamp_day(&mut self) {
        let last = days_in_month(self.year, self.month);
        if self.day > last {
            self.day = last;
        }
    }

    /// フィールドの表示文字列（0 埋め）。
    pub fn text(&self, field: Field) -> String {
        format!("{:0width$}", self.get(field), width = field.width())
    }
}

/// 入力途中の数字。確定するまで桁を溜める。
#[derive(Debug, Clone, Copy)]
struct TypedDigits {
    field: Field,
    value: u32,
    len: usize,
}

/// 書式・値・選択フィールド・数字入力バッファをまとめた編集モデル。
pub struct Editor {
    segments: Vec<Segment>,
    parts: DateTimeParts,
    /// `segments` の添字。必ず [`Segment::Field`] を指す（フィールドが 1 つも無ければ `None`）。
    selected: Option<usize>,
    typed: Option<TypedDigits>,
}

impl Editor {
    pub fn new(format: &str, parts: DateTimeParts) -> Self {
        let segments = parse_format(format);
        let selected = first_field_index(&segments);
        Self {
            segments,
            parts,
            selected,
            typed: None,
        }
    }

    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    pub fn parts(&self) -> DateTimeParts {
        self.parts
    }

    pub fn set_parts(&mut self, parts: DateTimeParts) {
        self.parts = parts;
        self.typed = None;
    }

    /// 書式を差し替える。選択は先頭フィールドへ戻る。
    pub fn set_format(&mut self, format: &str) {
        self.segments = parse_format(format);
        self.selected = first_field_index(&self.segments);
        self.typed = None;
    }

    pub fn selected_index(&self) -> Option<usize> {
        self.selected
    }

    pub fn selected_field(&self) -> Option<Field> {
        match self.selected.and_then(|i| self.segments.get(i)) {
            Some(Segment::Field(f)) => Some(*f),
            _ => None,
        }
    }

    /// セグメント添字を直接選ぶ（クリック時）。フィールド以外を指す添字は無視する。
    pub fn select_index(&mut self, index: usize) -> bool {
        if !matches!(self.segments.get(index), Some(Segment::Field(_))) {
            return false;
        }
        self.typed = None;
        self.selected = Some(index);
        true
    }

    /// 選択を隣のフィールドへ動かす。端では止まる（`SysDateTimePick32` と同じ）。
    pub fn move_selection(&mut self, delta: i32) -> bool {
        let fields = field_indices(&self.segments);
        let Some(current) = self.selected else {
            return false;
        };
        let Some(pos) = fields.iter().position(|&i| i == current) else {
            return false;
        };
        let next = (pos as i32 + delta).clamp(0, fields.len() as i32 - 1) as usize;
        if fields[next] == current {
            return false;
        }
        self.typed = None;
        self.selected = Some(fields[next]);
        true
    }

    /// 選択フィールドを増減する。範囲の端では反対側へ回り込む。
    pub fn step(&mut self, delta: i32) -> bool {
        let Some(field) = self.selected_field() else {
            return false;
        };
        self.typed = None;
        let min = field.min() as i32;
        let max = field.max(&self.parts) as i32;
        let span = max - min + 1;
        let current = self.parts.get(field) as i32;
        let next = min + (current - min + delta).rem_euclid(span);
        self.parts.set(field, next as u16);
        true
    }

    /// 選択フィールドを下限／上限へ飛ばす（Home / End）。
    pub fn jump_to_bound(&mut self, to_max: bool) -> bool {
        let Some(field) = self.selected_field() else {
            return false;
        };
        self.typed = None;
        let value = if to_max {
            field.max(&self.parts)
        } else {
            field.min()
        };
        self.parts.set(field, value);
        true
    }

    /// 数字 1 桁を選択フィールドへ入力する。
    ///
    /// 桁が埋まるか、次の桁を足すと必ず範囲外になる時点（例: 月に `5` を入れた時点で
    /// `5x` は 12 を超える）で確定し、次のフィールドへ送る。下限未満の途中値
    /// （月の `0` など）は確定するまで値へ反映しない。
    pub fn type_digit(&mut self, digit: u8) -> bool {
        let Some(field) = self.selected_field() else {
            return false;
        };
        if digit > 9 {
            return false;
        }
        let width = field.width();
        let mut buffer = match self.typed {
            Some(t) if t.field == field => t,
            _ => TypedDigits {
                field,
                value: 0,
                len: 0,
            },
        };

        let mut candidate = buffer.value * 10 + digit as u32;
        if buffer.len >= width || candidate > field.max(&self.parts) as u32 {
            // 入り切らない／範囲外になる入力は、この桁から打ち直したものとして扱う。
            buffer = TypedDigits {
                field,
                value: 0,
                len: 0,
            };
            candidate = digit as u32;
        }
        buffer.value = candidate;
        buffer.len += 1;

        if candidate >= field.min() as u32 {
            self.parts.set(field, candidate as u16);
        }

        let full = buffer.len >= width || candidate * 10 > field.max(&self.parts) as u32;
        if full {
            self.typed = None;
            self.move_selection(1);
        } else {
            self.typed = Some(buffer);
        }
        true
    }

    /// 入力途中の桁を捨てる（フォーカス移動時など）。
    pub fn reset_typing(&mut self) {
        self.typed = None;
    }

    /// セグメントの表示文字列。
    pub fn segment_text(&self, index: usize) -> String {
        match self.segments.get(index) {
            Some(Segment::Literal(s)) => s.clone(),
            Some(Segment::Field(f)) => self.parts.text(*f),
            None => String::new(),
        }
    }
}

/// ホイールの回転量を溜め、`WHEEL_DELTA` に達したぶんだけ段数へ換算する。
///
/// `WM_MOUSEWHEEL` の delta は ±`WHEEL_DELTA` とは限らない。高分解能ホイールは 1 ノッチを
/// 数回に分けて（+40 × 3 など）送り、速い回転では 1 通知に複数ノッチ（+240）が乗る。
/// 符号だけを見て ±1 すると前者は 1 ノッチで 3 増え、後者は 2 ノッチで 1 しか増えない。
#[derive(Debug, Default)]
pub struct WheelAccumulator {
    /// まだ 1 段に満たない端数。
    remainder: i32,
}

impl WheelAccumulator {
    /// 回転量を足し込み、増減すべき段数を返す（1 段に満たなければ 0）。
    pub fn accumulate(&mut self, delta: i32) -> i32 {
        let notch = WHEEL_DELTA as i32;
        self.remainder += delta;
        // 除算は 0 方向へ切り捨てるので、逆回転の端数もそのまま残る。
        let steps = self.remainder / notch;
        self.remainder -= steps * notch;
        steps
    }

    /// 溜めた端数を捨てる（フォーカスが外れたときなど）。
    pub fn reset(&mut self) {
        self.remainder = 0;
    }
}

fn field_indices(segments: &[Segment]) -> Vec<usize> {
    segments
        .iter()
        .enumerate()
        .filter(|(_, s)| matches!(s, Segment::Field(_)))
        .map(|(i, _)| i)
        .collect()
}

fn first_field_index(segments: &[Segment]) -> Option<usize> {
    segments.iter().position(|s| matches!(s, Segment::Field(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORMAT: &str = "yyyy-MM-dd HH:mm:ss";

    fn parts(y: u16, mo: u16, d: u16, h: u16, mi: u16, s: u16) -> DateTimeParts {
        DateTimeParts {
            year: y,
            month: mo,
            day: d,
            hour: h,
            minute: mi,
            second: s,
        }
    }

    fn editor() -> Editor {
        Editor::new(FORMAT, parts(2026, 7, 24, 13, 45, 30))
    }

    #[test]
    fn format_splits_into_six_fields_and_literals() {
        let segments = parse_format(FORMAT);
        let fields: Vec<Field> = segments
            .iter()
            .filter_map(|s| match s {
                Segment::Field(f) => Some(*f),
                _ => None,
            })
            .collect();
        assert_eq!(
            fields,
            vec![
                Field::Year,
                Field::Month,
                Field::Day,
                Field::Hour,
                Field::Minute,
                Field::Second
            ]
        );
        // 区切りは隣接文字をまとめて 1 リテラルにする（"dd HH" の間は " " 1 つ）。
        assert_eq!(
            segments[1],
            Segment::Literal("-".to_string()),
            "年と月の間は区切り 1 つ"
        );
    }

    #[test]
    fn minute_and_month_tokens_are_case_sensitive() {
        // "MM" が分に化けると 12 を超える月が入る。大小の取り違えを固定する。
        let segments = parse_format("MM/mm");
        assert_eq!(segments[0], Segment::Field(Field::Month));
        assert_eq!(segments[2], Segment::Field(Field::Minute));
    }

    #[test]
    fn unknown_characters_become_literals() {
        let segments = parse_format("yyyy年MM月");
        assert_eq!(segments[1], Segment::Literal("年".to_string()));
        assert_eq!(segments[3], Segment::Literal("月".to_string()));
    }

    #[test]
    fn selection_starts_at_the_first_field_and_stops_at_both_ends() {
        let mut e = editor();
        assert_eq!(e.selected_field(), Some(Field::Year));
        assert!(!e.move_selection(-1), "先頭より左へは行かない");

        for expected in [
            Field::Month,
            Field::Day,
            Field::Hour,
            Field::Minute,
            Field::Second,
        ] {
            assert!(e.move_selection(1));
            assert_eq!(e.selected_field(), Some(expected));
        }
        assert!(!e.move_selection(1), "末尾より右へは行かない");
    }

    #[test]
    fn stepping_wraps_within_the_field_range() {
        let mut e = Editor::new(FORMAT, parts(2026, 12, 1, 23, 0, 0));
        e.move_selection(1); // 月
        e.step(1);
        assert_eq!(e.parts().month, 1, "12 の次は 1 へ回り込む");
        assert_eq!(e.parts().year, 2026, "年は繰り上がらない");

        e.select_index(6); // 時
        assert_eq!(e.selected_field(), Some(Field::Hour));
        e.step(1);
        assert_eq!(e.parts().hour, 0);
        e.step(-1);
        assert_eq!(e.parts().hour, 23);
    }

    #[test]
    fn day_is_clamped_when_the_month_or_year_moves() {
        let mut e = Editor::new(FORMAT, parts(2024, 3, 31, 0, 0, 0));
        e.move_selection(1); // 月
        e.step(1);
        assert_eq!(
            (e.parts().month, e.parts().day),
            (4, 30),
            "4/31 は存在しない"
        );

        // うるう年 2/29 から年を送ると 2/28 になる。
        let mut e = Editor::new(FORMAT, parts(2024, 2, 29, 0, 0, 0));
        e.step(1);
        assert_eq!((e.parts().year, e.parts().day), (2025, 28));
    }

    #[test]
    fn typing_digits_fills_the_field_and_advances() {
        let mut e = editor();
        // 年は 4 桁揃うまで送らない。
        for d in [2, 0, 2, 7] {
            e.type_digit(d);
        }
        assert_eq!(e.parts().year, 2027);
        assert_eq!(e.selected_field(), Some(Field::Month), "4 桁で次へ送る");

        // 月に 1 を入れた時点では 10..12 の余地があるので送らない。
        e.type_digit(1);
        assert_eq!(e.selected_field(), Some(Field::Month));
        e.type_digit(1);
        assert_eq!(e.parts().month, 11);
        assert_eq!(e.selected_field(), Some(Field::Day));
    }

    #[test]
    fn typing_advances_early_when_no_second_digit_can_fit() {
        let mut e = editor();
        e.move_selection(1); // 月
        // 5x はどれも 12 を超えるので、1 桁で確定して次へ送る。
        e.type_digit(5);
        assert_eq!(e.parts().month, 5);
        assert_eq!(e.selected_field(), Some(Field::Day));
    }

    #[test]
    fn typing_below_the_minimum_waits_for_the_next_digit() {
        let mut e = Editor::new(FORMAT, parts(2026, 7, 24, 0, 0, 0));
        e.move_selection(1); // 月
        e.type_digit(0);
        assert_eq!(e.parts().month, 7, "0 月は存在しないので確定まで据え置く");
        e.type_digit(3);
        assert_eq!(e.parts().month, 3);
        assert_eq!(e.selected_field(), Some(Field::Day));
    }

    #[test]
    fn typing_out_of_range_restarts_the_field() {
        let mut e = editor();
        e.select_index(6); // 時
        e.type_digit(1);
        // 19 は 23 以下なのでそのまま入る。
        e.type_digit(9);
        assert_eq!(e.parts().hour, 19);

        e.select_index(6);
        e.type_digit(2);
        // 27 は範囲外。打ち直しとして 7 時になる（7x は 23 を超えるので即確定）。
        e.type_digit(7);
        assert_eq!(e.parts().hour, 7);
    }

    #[test]
    fn arrow_keys_discard_a_half_typed_number() {
        let mut e = editor();
        e.type_digit(1); // 年の途中入力
        e.step(1);
        assert_eq!(e.parts().year, 2027, "溜めた桁ではなく現在値から増える");
    }

    #[test]
    fn home_and_end_jump_to_the_field_bounds() {
        let mut e = Editor::new(FORMAT, parts(2026, 7, 24, 13, 45, 30));
        e.select_index(4); // 日
        e.jump_to_bound(true);
        assert_eq!(e.parts().day, 31, "7 月の末日");
        e.jump_to_bound(false);
        assert_eq!(e.parts().day, 1);
    }

    #[test]
    fn system_time_round_trips() {
        let original = parts(2026, 7, 24, 13, 45, 30);
        let restored = DateTimeParts::from_system_time(original.to_system_time());
        assert_eq!(restored, original);
    }

    #[test]
    fn broken_system_time_is_pulled_into_range() {
        let st = SYSTEMTIME {
            wYear: 2023,
            wMonth: 2,
            wDay: 31,
            wHour: 99,
            wMinute: 0,
            wSecond: 0,
            wDayOfWeek: 0,
            wMilliseconds: 0,
        };
        let p = DateTimeParts::from_system_time(st);
        assert_eq!((p.month, p.day), (2, 28));
        assert_eq!(p.hour, 23);
    }

    #[test]
    fn wheel_accumulates_partial_notches() {
        // 高分解能ホイール: 40 が 3 回で 1 段。
        let mut w = WheelAccumulator::default();
        assert_eq!(w.accumulate(40), 0);
        assert_eq!(w.accumulate(40), 0);
        assert_eq!(w.accumulate(40), 1);
        assert_eq!(w.accumulate(40), 0, "端数は持ち越さず 0 から溜め直す");
    }

    #[test]
    fn wheel_reports_every_notch_of_a_fast_spin() {
        let mut w = WheelAccumulator::default();
        assert_eq!(w.accumulate(240), 2);
        assert_eq!(w.accumulate(-120), -1);
    }

    #[test]
    fn wheel_cancels_out_when_the_direction_reverses() {
        let mut w = WheelAccumulator::default();
        assert_eq!(w.accumulate(80), 0);
        assert_eq!(w.accumulate(-80), 0, "行って戻れば 1 段にならない");
        assert_eq!(w.accumulate(120), 1);
    }

    #[test]
    fn wheel_reset_drops_the_pending_fraction() {
        let mut w = WheelAccumulator::default();
        w.accumulate(80);
        w.reset();
        assert_eq!(w.accumulate(80), 0);
    }

    #[test]
    fn field_text_is_zero_padded() {
        let p = parts(2026, 7, 4, 9, 5, 3);
        assert_eq!(p.text(Field::Year), "2026");
        assert_eq!(p.text(Field::Month), "07");
        assert_eq!(p.text(Field::Day), "04");
        assert_eq!(p.text(Field::Second), "03");
    }
}
