//! The pure logic of the date-time input field's value, format and editing operations (#996).
//!
//! It contains no Win32 drawing or input wiring at all, so moving between fields,
//! incrementing and decrementing, digit entry and leap-year clamping can be pinned down by unit
//! tests. `SYSTEMTIME` is just a bundle of fields that involves no API call, so the conversion
//! at the boundary is placed here as well.

use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::UI::WindowsAndMessaging::WHEEL_DELTA;

/// The smallest year that can be handled. Matches the lower bound of the `SYSTEMTIME` →
/// `FILETIME` conversion.
const MIN_YEAR: u16 = 1601;
/// The largest year that can be handled. The upper bound of `SYSTEMTIME`.
const MAX_YEAR: u16 = 9999;

/// The editable fields.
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
    /// The number of display digits. It is also the number of digits typed before moving on to
    /// the next field.
    pub fn width(self) -> usize {
        if matches!(self, Field::Year) { 4 } else { 2 }
    }

    /// The smallest possible value.
    pub fn min(self) -> u16 {
        match self {
            Field::Year => MIN_YEAR,
            Field::Month | Field::Day => 1,
            Field::Hour | Field::Minute | Field::Second => 0,
        }
    }

    /// The largest possible value. The day depends on the year and month, so it takes the
    /// current value.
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

/// One element of a decomposed format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    /// A string such as a separator that is simply drawn as is.
    Literal(String),
    /// A field to be edited.
    Field(Field),
}

/// The format tokens that are recognized. They are tried by prefix match, longest first, so
/// `yyyy` is placed first.
const TOKENS: [(&str, Field); 6] = [
    ("yyyy", Field::Year),
    ("MM", Field::Month),
    ("dd", Field::Day),
    ("HH", Field::Hour),
    ("mm", Field::Minute),
    ("ss", Field::Second),
];

/// Decomposes a format string into a sequence of segments. An unknown character is appended to
/// the preceding literal.
pub fn parse_format(format: &str) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::new();
    let mut rest = format;
    while !rest.is_empty() {
        if let Some(&(token, field)) = TOKENS.iter().find(|(t, _)| rest.starts_with(t)) {
            out.push(Segment::Field(field));
            rest = &rest[token.len()..];
            continue;
        }
        // A leading character that is not a token is a literal. Multibyte characters are also
        // advanced one character at a time.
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

/// Whether it is a leap year.
fn is_leap_year(year: u16) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

/// The number of days in the given year and month. Returns 31 if the month is out of range
/// (the value is always clamped already, so this is normally unreachable).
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

/// The elements of a date-time. Always kept a valid combination (the day is at most the last
/// day of the month).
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
        Self::FIRST
    }
}

impl DateTimeParts {
    /// The first instant the field can show.
    const FIRST: Self = Self {
        year: MIN_YEAR,
        month: 1,
        day: 1,
        hour: 0,
        minute: 0,
        second: 0,
    };

    /// The last instant the field can show.
    const LAST: Self = Self {
        year: MAX_YEAR,
        month: 12,
        day: 31,
        hour: 23,
        minute: 59,
        second: 59,
    };

    /// Takes the value in from a `SYSTEMTIME`. Even a broken value is rounded to a valid
    /// combination.
    ///
    /// A year outside the range clamps the **whole** value to the first or last instant the field
    /// can show, not just the year: in a time zone behind UTC the first hours of 1601 UTC are
    /// 1600-12-31 in local time, and clamping only the year showed 1601-12-31, almost a year
    /// later, which OK then wrote (#3462).
    pub fn from_system_time(st: SYSTEMTIME) -> Self {
        if st.wYear < MIN_YEAR {
            return Self::FIRST;
        }
        if st.wYear > MAX_YEAR {
            return Self::LAST;
        }
        let mut parts = Self {
            year: st.wYear,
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

    /// Puts a value into a field. When the year or month is changed, the day is rounded to the
    /// end of the month (moving the month from 3/31 to 4 gives 4/30).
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

    /// The display string of a field (zero-padded).
    pub fn text(&self, field: Field) -> String {
        format!("{:0width$}", self.get(field), width = field.width())
    }
}

/// Digits typed so far. The digits accumulate until the value is committed.
#[derive(Debug, Clone, Copy)]
struct TypedDigits {
    field: Field,
    value: u32,
    len: usize,
}

/// The editing model that bundles the format, the value, the selected field and the digit-entry
/// buffer.
pub struct Editor {
    segments: Vec<Segment>,
    parts: DateTimeParts,
    /// An index into `segments`. Always points at a [`Segment::Field`] (`None` if there is no
    /// field at all).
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

    /// Replaces the format. The selection returns to the first field.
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

    /// Selects a segment index directly (on click). An index that points at anything other than a
    /// field is ignored.
    pub fn select_index(&mut self, index: usize) -> bool {
        if !matches!(self.segments.get(index), Some(Segment::Field(_))) {
            return false;
        }
        self.typed = None;
        self.selected = Some(index);
        true
    }

    /// Moves the selection to the adjacent field. It stops at the ends (same as
    /// `SysDateTimePick32`).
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

    /// Increments or decrements the selected field. At the ends of the range it wraps around to
    /// the opposite side.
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

    /// Jumps the selected field to its lower / upper bound (Home / End).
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

    /// Types one digit into the selected field.
    ///
    /// The value is committed and the selection moves on to the next field when the digits are
    /// full, or at the point where adding another digit would always go out of range (for
    /// example, once `5` is entered for the month, every `5x` exceeds 12). An intermediate value
    /// below the lower bound (such as `0` for the month) is not reflected in the value until it
    /// is committed.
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
            // Input that does not fit / goes out of range is treated as retyped starting from
            // this digit.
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

    /// Discards the digits typed so far (when the focus moves, for example).
    pub fn reset_typing(&mut self) {
        self.typed = None;
    }

    /// The display string of a segment.
    pub fn segment_text(&self, index: usize) -> String {
        match self.segments.get(index) {
            Some(Segment::Literal(s)) => s.clone(),
            Some(Segment::Field(f)) => self.parts.text(*f),
            None => String::new(),
        }
    }
}

/// Accumulates the wheel rotation and converts it into steps by the amount that reaches
/// `WHEEL_DELTA`.
///
/// The delta of `WM_MOUSEWHEEL` is not necessarily ±`WHEEL_DELTA`. A high-resolution wheel sends
/// one notch in several parts (such as +40 × 3), and with a fast spin one notification carries
/// several notches (+240). If you look only at the sign and step ±1, the former increments by 3
/// for one notch, and the latter increments by only 1 for two notches.
#[derive(Debug, Default)]
pub struct WheelAccumulator {
    /// The remainder that has not yet reached one step.
    remainder: i32,
}

impl WheelAccumulator {
    /// Adds the rotation and returns the number of steps to increment or decrement (0 if it has
    /// not reached one step).
    pub fn accumulate(&mut self, delta: i32) -> i32 {
        let notch = WHEEL_DELTA as i32;
        self.remainder += delta;
        // Division truncates toward 0, so the remainder of a reverse rotation is kept as is.
        let steps = self.remainder / notch;
        self.remainder -= steps * notch;
        steps
    }

    /// Discards the accumulated remainder (when the focus is lost, for example).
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
        // A separator merges adjacent characters into one literal (between "dd HH" there is a
        // single " ").
        assert_eq!(
            segments[1],
            Segment::Literal("-".to_string()),
            "one separator between the year and the month"
        );
    }

    #[test]
    fn minute_and_month_tokens_are_case_sensitive() {
        // If "MM" were misread as minutes, a month above 12 could be entered. This pins down the
        // case mix-up.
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
        assert!(!e.move_selection(-1), "does not go left of the first field");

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
        assert!(!e.move_selection(1), "does not go right of the last field");
    }

    #[test]
    fn stepping_wraps_within_the_field_range() {
        let mut e = Editor::new(FORMAT, parts(2026, 12, 1, 23, 0, 0));
        e.move_selection(1); // month
        e.step(1);
        assert_eq!(e.parts().month, 1, "after 12 it wraps around to 1");
        assert_eq!(e.parts().year, 2026, "the year does not carry over");

        e.select_index(6); // hour
        assert_eq!(e.selected_field(), Some(Field::Hour));
        e.step(1);
        assert_eq!(e.parts().hour, 0);
        e.step(-1);
        assert_eq!(e.parts().hour, 23);
    }

    #[test]
    fn day_is_clamped_when_the_month_or_year_moves() {
        let mut e = Editor::new(FORMAT, parts(2024, 3, 31, 0, 0, 0));
        e.move_selection(1); // month
        e.step(1);
        assert_eq!(
            (e.parts().month, e.parts().day),
            (4, 30),
            "4/31 does not exist"
        );

        // Moving the year from the leap-year 2/29 gives 2/28.
        let mut e = Editor::new(FORMAT, parts(2024, 2, 29, 0, 0, 0));
        e.step(1);
        assert_eq!((e.parts().year, e.parts().day), (2025, 28));
    }

    #[test]
    fn typing_digits_fills_the_field_and_advances() {
        let mut e = editor();
        // The year does not advance until all 4 digits are in.
        for d in [2, 0, 2, 7] {
            e.type_digit(d);
        }
        assert_eq!(e.parts().year, 2027);
        assert_eq!(
            e.selected_field(),
            Some(Field::Month),
            "advances at 4 digits"
        );

        // Right after 1 is entered for the month, 10..12 are still possible, so it does not
        // advance.
        e.type_digit(1);
        assert_eq!(e.selected_field(), Some(Field::Month));
        e.type_digit(1);
        assert_eq!(e.parts().month, 11);
        assert_eq!(e.selected_field(), Some(Field::Day));
    }

    #[test]
    fn typing_advances_early_when_no_second_digit_can_fit() {
        let mut e = editor();
        e.move_selection(1); // month
        // Every 5x exceeds 12, so it is committed with one digit and advances.
        e.type_digit(5);
        assert_eq!(e.parts().month, 5);
        assert_eq!(e.selected_field(), Some(Field::Day));
    }

    #[test]
    fn typing_below_the_minimum_waits_for_the_next_digit() {
        let mut e = Editor::new(FORMAT, parts(2026, 7, 24, 0, 0, 0));
        e.move_selection(1); // month
        e.type_digit(0);
        assert_eq!(
            e.parts().month,
            7,
            "month 0 does not exist, so it is held back until committed"
        );
        e.type_digit(3);
        assert_eq!(e.parts().month, 3);
        assert_eq!(e.selected_field(), Some(Field::Day));
    }

    #[test]
    fn typing_out_of_range_restarts_the_field() {
        let mut e = editor();
        e.select_index(6); // hour
        e.type_digit(1);
        // 19 is at most 23, so it goes in as is.
        e.type_digit(9);
        assert_eq!(e.parts().hour, 19);

        e.select_index(6);
        e.type_digit(2);
        // 27 is out of range. It is treated as retyping and becomes hour 7 (every 7x exceeds 23,
        // so it is committed immediately).
        e.type_digit(7);
        assert_eq!(e.parts().hour, 7);
    }

    #[test]
    fn arrow_keys_discard_a_half_typed_number() {
        let mut e = editor();
        e.type_digit(1); // half-typed year
        e.step(1);
        assert_eq!(
            e.parts().year,
            2027,
            "increments from the current value, not from the accumulated digits"
        );
    }

    #[test]
    fn home_and_end_jump_to_the_field_bounds() {
        let mut e = Editor::new(FORMAT, parts(2026, 7, 24, 13, 45, 30));
        e.select_index(4); // day
        e.jump_to_bound(true);
        assert_eq!(e.parts().day, 31, "the last day of July");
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

    fn system_time(y: u16, mo: u16, d: u16, h: u16, mi: u16, s: u16) -> SYSTEMTIME {
        SYSTEMTIME {
            wYear: y,
            wMonth: mo,
            wDay: d,
            wHour: h,
            wMinute: mi,
            wSecond: s,
            wDayOfWeek: 0,
            wMilliseconds: 0,
        }
    }

    /// The last hours of 1600 in local time (the first hours of 1601 UTC in a zone behind UTC)
    /// show the first instant of 1601, not 1601-12-31 (#3462).
    #[test]
    fn a_year_before_the_range_clamps_the_whole_value_to_the_first_instant() {
        assert_eq!(
            DateTimeParts::from_system_time(system_time(1600, 12, 31, 19, 0, 0)),
            parts(1601, 1, 1, 0, 0, 0)
        );
    }

    /// A year after the range shows the last instant of 9999, not the same month and day of 9999.
    #[test]
    fn a_year_after_the_range_clamps_the_whole_value_to_the_last_instant() {
        assert_eq!(
            DateTimeParts::from_system_time(system_time(30000, 6, 15, 12, 0, 0)),
            parts(9999, 12, 31, 23, 59, 59)
        );
    }

    /// The first and last years themselves are inside the range and keep their month, day and
    /// time; only a year outside it moves the whole value.
    #[test]
    fn the_boundary_years_are_not_clamped() {
        for (y, mo, d, h, mi, s) in [
            (1601, 6, 15, 12, 34, 56),
            (1601, 1, 1, 0, 0, 0),
            (9999, 6, 15, 12, 34, 56),
            (9999, 12, 31, 23, 59, 59),
        ] {
            assert_eq!(
                DateTimeParts::from_system_time(system_time(y, mo, d, h, mi, s)),
                parts(y, mo, d, h, mi, s)
            );
        }
    }

    #[test]
    fn wheel_accumulates_partial_notches() {
        // High-resolution wheel: 40 three times make 1 step.
        let mut w = WheelAccumulator::default();
        assert_eq!(w.accumulate(40), 0);
        assert_eq!(w.accumulate(40), 0);
        assert_eq!(w.accumulate(40), 1);
        assert_eq!(
            w.accumulate(40),
            0,
            "the remainder is not carried over; accumulation restarts from 0"
        );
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
        assert_eq!(
            w.accumulate(-80),
            0,
            "going out and back does not make 1 step"
        );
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
