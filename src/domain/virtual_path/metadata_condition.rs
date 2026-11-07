//! Metadata conditions for search and the instant filter (`width:` `height:` `pages:` `taken:`
//! `title:` `artist:` `album:`, #2572).
//!
//! What is matched is [`MetadataSortValues`] (the same container as the columns of #1385 and the
//! grouping of #2570), and this module does **no I/O**. Reading the values is the caller's job
//! (for the instant filter, the result of the full scan `MetadataScanJob`; for search,
//! `SearchFileSystem`).
//!
//! # Grammar
//!
//! | Key | Value | Meaning |
//! | --- | --- | --- |
//! | `width:` `height:` `pages:` | `1920` / `>1920` / `>=1920` / `<1920` / `<=1920` / `800..1920` (both ends inclusive) | A u32 comparison of the image's width, height or page count. A range with lower bound > upper bound is an unreadable value |
//! | `taken:` | A period `YYYY` / `YYYY-MM` / `YYYY-MM-DD`, optionally preceded by `>` `>=` `<` `<=`, or `period..period` | The period of the date taken |
//! | `title:` `artist:` `album:` | One token containing no whitespace | A case-insensitive partial match (for the artist, against the string in which multiple values are joined with `"; "`) |
//!
//! As with `size:`, whitespace is allowed around the value and between the operator and the
//! number (on the URL side; the Omnibar splits tokens at whitespace).
//! A duplicated token is last-wins. An unreadable value means no condition (the same as `size:` /
//! `before:`).
//!
//! # Periods of `taken:` and the time zone
//!
//! The date taken is a point in UTC (`System.Photo.DateTaken`), but a period is resolved in
//! **local time** (with the same `start_of_day_in` resolution as `after:`; if DST makes 00:00
//! occur twice, the earliest, and if DST skips 00:00, the switch instant, #2994). A period becomes
//! the half-open interval [the start of the period's first day, the start of the next period's
//! first day).
//!
//! - A bare `taken:2024-05` = within that period
//! - `>` = at or after the start of the next period, `>=` = at or after the start of the period
//! - `<` = before the start of the period, `<=` = before the start of the next period
//! - `a..b` = [the start of a, the start of the period after b). If the start of a is at or after
//!   the start of the period after b (that is, the interval would be empty), it is an unreadable
//!   value. `2024-06..2024` reads as [2024-06-01, 2025-01-01)
//!
//! The granularity is kept so that a value round-trips (`2024-05` is written back as `2024-05`).
//! The month is 01-12 and the day must be a real day. The year is 1900-9999 (kept within the
//! range that fits in a `SystemTime`).
//!
//! # No value means no match
//!
//! An item that cannot be confirmed to satisfy a condition is excluded (the same way `after:`
//! falls). **Whether a value exists is decided per field** — an MP3 that has only a title does
//! not match a `width:` condition. Multiple conditions are ANDed.
//!
//! # When adding a key
//!
//! The Omnibar parser, `unreadable_condition_tokens`, `to_omnibar_text` and the reading and
//! writing of `search://` delegate to [`MetadataConditions::apply_token`] /
//! [`MetadataConditions::unreadable`] / [`MetadataConditions::write_tokens`] /
//! [`MetadataConditions::write_query`] in one line each. A new key only needs to be added in
//! this file.

use super::search_query::start_of_day_in;
use crate::domain::item_metadata::{MetadataField, MetadataSortValues};
use chrono::{Datelike, Local, NaiveDate, TimeZone};
use std::time::SystemTime;

const KEY_WIDTH: &str = "width";
const KEY_HEIGHT: &str = "height";
const KEY_PAGES: &str = "pages";
const KEY_TAKEN: &str = "taken";
const KEY_TITLE: &str = "title";
const KEY_ARTIST: &str = "artist";
const KEY_ALBUM: &str = "album";

/// The lower and upper bounds of the year. A range that does not overflow when placed in a
/// `SystemTime` (Windows counts from the year 1601), local-time offsets included.
const YEAR_MIN: i32 = 1900;
const YEAR_MAX: i32 = 9999;

/// A comparison condition on a count or dimension (`width:` `height:` `pages:`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CountFilter {
    /// A bare value. Exactly that value.
    Exact(u32),
    /// `>`.
    Greater(u32),
    /// `>=`.
    AtLeast(u32),
    /// `<`.
    Less(u32),
    /// `<=`.
    AtMost(u32),
    /// `a..b` (both ends inclusive).
    Between(u32, u32),
}

/// A u32 made only of decimal digits. A sign, a fraction or a unit is an unreadable value.
fn parse_count(s: &str) -> Option<u32> {
    let s = s.trim();
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

impl CountFilter {
    /// Interprets a value. `None` (no condition) if it cannot be read.
    pub fn parse(value: &str) -> Option<Self> {
        let v = value.trim();
        if let Some(rest) = v.strip_prefix(">=") {
            return parse_count(rest).map(Self::AtLeast);
        }
        if let Some(rest) = v.strip_prefix("<=") {
            return parse_count(rest).map(Self::AtMost);
        }
        if let Some(rest) = v.strip_prefix('>') {
            return parse_count(rest).map(Self::Greater);
        }
        if let Some(rest) = v.strip_prefix('<') {
            return parse_count(rest).map(Self::Less);
        }
        if let Some((lo, hi)) = v.split_once("..") {
            let lo = parse_count(lo)?;
            let hi = parse_count(hi)?;
            return (lo <= hi).then_some(Self::Between(lo, hi));
        }
        parse_count(v).map(Self::Exact)
    }

    /// The notation in the URL / Omnibar. [`Self::parse`] turns it back into the original value.
    pub fn as_value(&self) -> String {
        match self {
            Self::Exact(n) => n.to_string(),
            Self::Greater(n) => format!(">{n}"),
            Self::AtLeast(n) => format!(">={n}"),
            Self::Less(n) => format!("<{n}"),
            Self::AtMost(n) => format!("<={n}"),
            Self::Between(lo, hi) => format!("{lo}..{hi}"),
        }
    }

    /// Whether `n` satisfies this condition.
    pub fn matches(&self, n: u32) -> bool {
        match self {
            Self::Exact(x) => n == *x,
            Self::Greater(x) => n > *x,
            Self::AtLeast(x) => n >= *x,
            Self::Less(x) => n < *x,
            Self::AtMost(x) => n <= *x,
            Self::Between(lo, hi) => n >= *lo && n <= *hi,
        }
    }
}

/// A period of `taken:`. It keeps the granularity (year, month, day).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TakenPeriod {
    year: i32,
    month: Option<u32>,
    day: Option<u32>,
}

impl TakenPeriod {
    /// `YYYY` / `YYYY-MM` / `YYYY-MM-DD` (each part has a fixed width).
    fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let mut parts = s.split('-');
        let year_s = parts.next()?;
        let month_s = parts.next();
        let day_s = parts.next();
        if parts.next().is_some() {
            return None;
        }
        let digits = |p: &str, len: usize| p.len() == len && p.bytes().all(|b| b.is_ascii_digit());
        if !digits(year_s, 4) {
            return None;
        }
        let year: i32 = year_s.parse().ok()?;
        if !(YEAR_MIN..=YEAR_MAX).contains(&year) {
            return None;
        }
        let month = match month_s {
            None => None,
            Some(m) if digits(m, 2) => {
                Some(m.parse::<u32>().ok().filter(|m| (1..=12).contains(m))?)
            }
            Some(_) => return None,
        };
        let day = match day_s {
            None => None,
            Some(d) if digits(d, 2) => Some(d.parse::<u32>().ok()?),
            Some(_) => return None,
        };
        let period = Self { year, month, day };
        // Only real days (2024-02-30 is unreadable).
        period.start_date()?;
        Some(period)
    }

    fn as_value(&self) -> String {
        match (self.month, self.day) {
            (None, _) => format!("{:04}", self.year),
            (Some(m), None) => format!("{:04}-{m:02}", self.year),
            (Some(m), Some(d)) => format!("{:04}-{m:02}-{d:02}", self.year),
        }
    }

    /// The first day of the period.
    fn start_date(&self) -> Option<NaiveDate> {
        NaiveDate::from_ymd_opt(self.year, self.month.unwrap_or(1), self.day.unwrap_or(1))
    }

    /// The first day of the next period.
    fn next_start_date(&self) -> Option<NaiveDate> {
        let start = self.start_date()?;
        match (self.month, self.day) {
            (None, _) => NaiveDate::from_ymd_opt(self.year + 1, 1, 1),
            (Some(_), None) => {
                if start.month() == 12 {
                    NaiveDate::from_ymd_opt(self.year + 1, 1, 1)
                } else {
                    NaiveDate::from_ymd_opt(self.year, start.month() + 1, 1)
                }
            }
            (Some(_), Some(_)) => start.succ_opt(),
        }
    }
}

/// A `taken:` condition. The forms of the operators are the same as [`CountFilter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakenFilter {
    /// Bare. Within that period.
    Exact(TakenPeriod),
    /// `>`. At or after the start of the next period.
    Greater(TakenPeriod),
    /// `>=`. At or after the start of the period.
    AtLeast(TakenPeriod),
    /// `<`. Before the start of the period.
    Less(TakenPeriod),
    /// `<=`. Before the start of the next period.
    AtMost(TakenPeriod),
    /// `a..b`. From the start of a to the end of the period b.
    Between(TakenPeriod, TakenPeriod),
}

impl TakenFilter {
    /// Interprets a value. `None` (no condition) if it cannot be read.
    pub fn parse(value: &str) -> Option<Self> {
        let v = value.trim();
        if let Some(rest) = v.strip_prefix(">=") {
            return TakenPeriod::parse(rest).map(Self::AtLeast);
        }
        if let Some(rest) = v.strip_prefix("<=") {
            return TakenPeriod::parse(rest).map(Self::AtMost);
        }
        if let Some(rest) = v.strip_prefix('>') {
            return TakenPeriod::parse(rest).map(Self::Greater);
        }
        if let Some(rest) = v.strip_prefix('<') {
            return TakenPeriod::parse(rest).map(Self::Less);
        }
        if let Some((a, b)) = v.split_once("..") {
            let a = TakenPeriod::parse(a)?;
            let b = TakenPeriod::parse(b)?;
            return (a.start_date()? < b.next_start_date()?).then_some(Self::Between(a, b));
        }
        TakenPeriod::parse(v).map(Self::Exact)
    }

    /// The notation in the URL / Omnibar. [`Self::parse`] turns it back into the original value
    /// (granularity included).
    pub fn as_value(&self) -> String {
        match self {
            Self::Exact(p) => p.as_value(),
            Self::Greater(p) => format!(">{}", p.as_value()),
            Self::AtLeast(p) => format!(">={}", p.as_value()),
            Self::Less(p) => format!("<{}", p.as_value()),
            Self::AtMost(p) => format!("<={}", p.as_value()),
            Self::Between(a, b) => format!("{}..{}", a.as_value(), b.as_value()),
        }
    }

    /// Resolves to a half-open interval [lower, upper) in local time (an end that is `None` is
    /// unbounded). The whole result is `None` only when a boundary date cannot be represented; a
    /// day whose 00:00 is skipped by DST starts at the switch instant (#2994).
    fn resolve(&self) -> Option<TakenRange> {
        self.resolve_in(&Local)
    }

    /// [`resolve`](Self::resolve) in `tz` (the tests pass a zone with DST).
    fn resolve_in<Tz: TimeZone>(&self, tz: &Tz) -> Option<TakenRange> {
        let start = |p: &TakenPeriod| start_of_day_in(tz, p.start_date()?);
        let next = |p: &TakenPeriod| start_of_day_in(tz, p.next_start_date()?);
        Some(match self {
            Self::Exact(p) => TakenRange::new(Some(start(p)?), Some(next(p)?)),
            Self::Greater(p) => TakenRange::new(Some(next(p)?), None),
            Self::AtLeast(p) => TakenRange::new(Some(start(p)?), None),
            Self::Less(p) => TakenRange::new(None, Some(start(p)?)),
            Self::AtMost(p) => TakenRange::new(None, Some(next(p)?)),
            Self::Between(a, b) => TakenRange::new(Some(start(a)?), Some(next(b)?)),
        })
    }
}

/// A resolved half-open interval.
#[derive(Debug, Clone, Copy)]
struct TakenRange {
    lo: Option<SystemTime>,
    hi: Option<SystemTime>,
}

impl TakenRange {
    fn new(lo: Option<SystemTime>, hi: Option<SystemTime>) -> Self {
        Self { lo, hi }
    }

    fn contains(&self, t: SystemTime) -> bool {
        self.lo.is_none_or(|lo| t >= lo) && self.hi.is_none_or(|hi| t < hi)
    }
}

/// The set of metadata conditions. `SearchQuery::metadata`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MetadataConditions {
    pub width: Option<CountFilter>,
    pub height: Option<CountFilter>,
    pub pages: Option<CountFilter>,
    pub taken: Option<TakenFilter>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
}

/// The value of a text condition. Surrounding whitespace is dropped, and an empty value (one
/// that holds only whitespace included) means no condition. The URL side can contain whitespace
/// (`title=%20foo`), but the Omnibar splits tokens at whitespace, so it is made the same
/// condition as `foo`.
fn text_value(value: &str) -> Option<String> {
    let v = value.trim();
    (!v.is_empty()).then(|| v.to_string())
}

impl MetadataConditions {
    /// Whether there is no condition at all.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The names of the keys that have a condition (in the order `width` `height` `pages` `taken`
    /// `title` `artist` `album`).
    pub fn present_keys(&self) -> Vec<&'static str> {
        [
            (KEY_WIDTH, self.width.is_some()),
            (KEY_HEIGHT, self.height.is_some()),
            (KEY_PAGES, self.pages.is_some()),
            (KEY_TAKEN, self.taken.is_some()),
            (KEY_TITLE, self.title.is_some()),
            (KEY_ARTIST, self.artist.is_some()),
            (KEY_ALBUM, self.album.is_some()),
        ]
        .into_iter()
        .filter_map(|(key, present)| present.then_some(key))
        .collect()
    }

    /// If the key is a known one (lowercase), interprets the value, stores it as the condition,
    /// and returns `true` (consumed). An unreadable value means no condition (it is last-wins, so
    /// an earlier condition is cleared too). An unknown key gives `false`.
    /// Shared by Omnibar tokens and `search://` queries (the key names are identical).
    pub fn apply_token(&mut self, key_lower: &str, value: &str) -> bool {
        match key_lower {
            KEY_WIDTH => self.width = CountFilter::parse(value),
            KEY_HEIGHT => self.height = CountFilter::parse(value),
            KEY_PAGES => self.pages = CountFilter::parse(value),
            KEY_TAKEN => self.taken = TakenFilter::parse(value),
            KEY_TITLE => self.title = text_value(value),
            KEY_ARTIST => self.artist = text_value(value),
            KEY_ALBUM => self.album = text_value(value),
            _ => return false,
        }
        true
    }

    /// If the key is a known one (lowercase), whether its value is unreadable (`Some(true)` =
    /// unreadable). An unknown key gives `None`.
    pub fn unreadable(key_lower: &str, value: &str) -> Option<bool> {
        Some(match key_lower {
            KEY_WIDTH | KEY_HEIGHT | KEY_PAGES => CountFilter::parse(value).is_none(),
            KEY_TAKEN => TakenFilter::parse(value).is_none(),
            KEY_TITLE | KEY_ARTIST | KEY_ALBUM => value.trim().is_empty(),
            _ => return None,
        })
    }

    /// The (key, value to write back) of each condition. The order of the keys is the same as
    /// [`Self::present_keys`].
    fn entries(&self) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        if let Some(f) = &self.width {
            out.push((KEY_WIDTH, f.as_value()));
        }
        if let Some(f) = &self.height {
            out.push((KEY_HEIGHT, f.as_value()));
        }
        if let Some(f) = &self.pages {
            out.push((KEY_PAGES, f.as_value()));
        }
        if let Some(f) = &self.taken {
            out.push((KEY_TAKEN, f.as_value()));
        }
        for (key, text) in [
            (KEY_TITLE, &self.title),
            (KEY_ARTIST, &self.artist),
            (KEY_ALBUM, &self.album),
        ] {
            if let Some(t) = text {
                out.push((key, t.clone()));
            }
        }
        out
    }

    /// Appends the Omnibar tokens (`width:>1920`) to `parts`.
    pub fn write_tokens(&self, parts: &mut Vec<String>) {
        for (key, value) in self.entries() {
            parts.push(format!("{key}:{value}"));
        }
    }

    /// Appends the `search://` query (`&width=%3E1920`) to `url`. Values go through
    /// `urlencoding::encode`.
    pub fn write_query(&self, url: &mut String) {
        for (key, value) in self.entries() {
            url.push_str(&format!("&{key}={}", urlencoding::encode(&value)));
        }
    }

    /// The matcher for scanning. Resolving the period and lowercasing the text are done only
    /// once.
    pub fn matcher(&self) -> MetadataMatcher {
        let lower = |t: &Option<String>| t.as_ref().map(|s| s.to_lowercase());
        MetadataMatcher {
            width: self.width,
            height: self.height,
            pages: self.pages,
            // When the period cannot be resolved, nothing "can be confirmed to satisfy" it, so
            // every item is excluded.
            taken: self.taken.as_ref().map(TakenFilter::resolve),
            title: lower(&self.title),
            artist: lower(&self.artist),
            album: lower(&self.album),
        }
    }
}

/// A preprocessed metadata matcher ([`MetadataConditions::matcher`]).
#[derive(Debug, Clone)]
pub struct MetadataMatcher {
    width: Option<CountFilter>,
    height: Option<CountFilter>,
    pages: Option<CountFilter>,
    /// Outer `Some` = there is a condition; inner `None` = the period could not be resolved, so
    /// it never matches.
    taken: Option<Option<TakenRange>>,
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
}

impl MetadataMatcher {
    /// Whether all conditions (ANDed) are satisfied. A field with no value does not match.
    pub fn matches(&self, values: &MetadataSortValues) -> bool {
        let meta = &values.meta;
        let count_ok = |filter: &Option<CountFilter>, value: Option<u32>| match filter {
            None => true,
            Some(f) => value.is_some_and(|n| f.matches(n)),
        };
        if !count_ok(&self.width, meta.width)
            || !count_ok(&self.height, meta.height)
            || !count_ok(&self.pages, meta.page_count)
        {
            return false;
        }
        if let Some(range) = &self.taken {
            let ok = match (range, meta.date_taken) {
                (Some(range), Some(t)) => range.contains(t),
                _ => false,
            };
            if !ok {
                return false;
            }
        }
        let text_ok = |needle: &Option<String>, field: MetadataField| match needle {
            None => true,
            Some(n) => values
                .lowered_text(field)
                .is_some_and(|t| t.contains(n.as_str())),
        };
        text_ok(&self.title, MetadataField::Title)
            && text_ok(&self.artist, MetadataField::Artist)
            && text_ok(&self.album, MetadataField::Album)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::item_metadata::ItemMetadata;
    use chrono::{Local, TimeZone};
    use std::sync::Arc;

    fn local(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> SystemTime {
        SystemTime::from(
            Local
                .with_ymd_and_hms(y, mo, d, h, mi, 0)
                .earliest()
                .expect("local time"),
        )
    }

    fn values(meta: ItemMetadata) -> MetadataSortValues {
        MetadataSortValues::from(Arc::new(meta))
    }

    fn taken_at(t: SystemTime) -> MetadataSortValues {
        values(ItemMetadata {
            date_taken: Some(t),
            ..Default::default()
        })
    }

    fn taken_matcher(value: &str) -> MetadataMatcher {
        let mut c = MetadataConditions::default();
        assert!(c.apply_token(KEY_TAKEN, value));
        assert!(c.taken.is_some(), "{value:?} should parse");
        c.matcher()
    }

    #[test]
    fn count_filter_parses_and_roundtrips() {
        assert_eq!(CountFilter::parse("1920"), Some(CountFilter::Exact(1920)));
        assert_eq!(
            CountFilter::parse(">1920"),
            Some(CountFilter::Greater(1920))
        );
        assert_eq!(
            CountFilter::parse(">=1920"),
            Some(CountFilter::AtLeast(1920))
        );
        assert_eq!(CountFilter::parse("<1920"), Some(CountFilter::Less(1920)));
        assert_eq!(
            CountFilter::parse("<=1920"),
            Some(CountFilter::AtMost(1920))
        );
        assert_eq!(
            CountFilter::parse("800..1920"),
            Some(CountFilter::Between(800, 1920))
        );
        assert_eq!(
            CountFilter::parse("  >= 1920  "),
            Some(CountFilter::AtLeast(1920))
        );
        for f in [
            CountFilter::Exact(0),
            CountFilter::Greater(1),
            CountFilter::AtLeast(1920),
            CountFilter::Less(5),
            CountFilter::AtMost(7),
            CountFilter::Between(800, 1920),
        ] {
            assert_eq!(CountFilter::parse(&f.as_value()), Some(f), "{f:?}");
        }
        for bad in ["5..1", "big", "-3", "", ">", "1.5", "+4", "1..", "..2"] {
            assert_eq!(CountFilter::parse(bad), None, "{bad:?}");
        }
        assert!(CountFilter::Between(800, 1920).matches(800));
        assert!(CountFilter::Between(800, 1920).matches(1920));
        assert!(!CountFilter::Greater(5).matches(5));
    }

    /// A `taken:` period that starts on a day whose 00:00 is skipped by DST resolves, with the
    /// lower bound at the switch instant (#2994). Fails if the resolution gives `None` — before
    /// #2994 that made the condition match nothing.
    #[test]
    fn taken_period_starting_on_a_skipped_midnight_resolves() {
        use crate::domain::virtual_path::search_query::midnight_dst_zone::{MidnightDstZone, utc};
        use std::time::Duration;

        let range = TakenFilter::parse("2026-09-06")
            .expect("a day period")
            .resolve_in(&MidnightDstZone)
            .expect("resolved despite the skipped midnight");
        let switch = utc(2026, 9, 6, 3, 30);
        // The next day starts at 00:00 on the daylight offset (UTC-3).
        let next_day = utc(2026, 9, 7, 3, 0);
        assert!(range.contains(switch));
        assert!(!range.contains(switch - Duration::from_secs(1)));
        assert!(range.contains(next_day - Duration::from_secs(1)));
        assert!(!range.contains(next_day));
    }

    #[test]
    fn taken_filter_period_bounds() {
        let m = taken_matcher("2024");
        assert!(m.matches(&taken_at(local(2024, 1, 1, 0, 0))));
        assert!(m.matches(&taken_at(local(2024, 12, 31, 23, 59))));
        assert!(!m.matches(&taken_at(local(2023, 12, 31, 23, 59))));
        assert!(!m.matches(&taken_at(local(2025, 1, 1, 0, 0))));

        let m = taken_matcher(">2024-05");
        assert!(!m.matches(&taken_at(local(2024, 5, 31, 23, 59))));
        assert!(m.matches(&taken_at(local(2024, 6, 1, 0, 0))));

        let m = taken_matcher(">=2024-05");
        assert!(m.matches(&taken_at(local(2024, 5, 1, 0, 0))));
        assert!(!m.matches(&taken_at(local(2024, 4, 30, 23, 59))));

        let m = taken_matcher("<2024-05");
        assert!(m.matches(&taken_at(local(2024, 4, 30, 23, 59))));
        assert!(!m.matches(&taken_at(local(2024, 5, 1, 0, 0))));

        let m = taken_matcher("<=2024-05");
        assert!(m.matches(&taken_at(local(2024, 5, 31, 12, 0))));
        assert!(!m.matches(&taken_at(local(2024, 6, 1, 0, 0))));

        let m = taken_matcher("2023..2024-06");
        assert!(m.matches(&taken_at(local(2023, 1, 1, 0, 0))));
        assert!(m.matches(&taken_at(local(2024, 6, 30, 23, 59))));
        assert!(!m.matches(&taken_at(local(2024, 7, 1, 0, 0))));
        assert!(!m.matches(&taken_at(local(2022, 12, 31, 23, 59))));

        let m = taken_matcher("2024-06..2024");
        assert!(m.matches(&taken_at(local(2024, 12, 31, 23, 59))));
        assert!(m.matches(&taken_at(local(2024, 6, 1, 0, 0))));
        assert!(!m.matches(&taken_at(local(2024, 5, 31, 23, 59))));
        assert!(!m.matches(&taken_at(local(2025, 1, 1, 0, 0))));

        let m = taken_matcher("2024-02-29");
        assert!(m.matches(&taken_at(local(2024, 2, 29, 12, 0))));
        assert!(!m.matches(&taken_at(local(2024, 3, 1, 0, 0))));

        for bad in [
            "2024-13",
            "2024-02-30",
            "2024..2023",
            "2024-00",
            "24",
            "2024-5",
            "x",
        ] {
            assert_eq!(TakenFilter::parse(bad), None, "{bad:?}");
        }
        for ok in [
            "2024",
            "2024-05",
            "2024-05-03",
            ">2024-05",
            ">=2024",
            "<2024-05-03",
            "<=2024-05",
            "2023..2024-06",
        ] {
            assert_eq!(
                TakenFilter::parse(ok).map(|f| f.as_value()).as_deref(),
                Some(ok)
            );
        }
        // No date means no match.
        assert!(!taken_matcher("2024").matches(&values(ItemMetadata::default())));
    }

    #[test]
    fn presence_is_per_field_and_text_is_case_insensitive_partial() {
        let title_only = values(ItemMetadata {
            title: Some("alpha beta".into()),
            ..Default::default()
        });
        let mut c = MetadataConditions::default();
        assert!(c.apply_token(KEY_WIDTH, ">0"));
        assert!(!c.matcher().matches(&title_only));

        let mut c = MetadataConditions::default();
        assert!(c.apply_token(KEY_TITLE, "ALPHA"));
        assert!(c.matcher().matches(&title_only));
        // Multiple conditions are ANDed.
        assert!(c.apply_token(KEY_PAGES, "1"));
        assert!(!c.matcher().matches(&title_only));

        let song = values(ItemMetadata {
            artists: vec!["歌手A".into(), "歌手B".into()],
            ..Default::default()
        });
        let mut c = MetadataConditions::default();
        assert!(c.apply_token(KEY_ARTIST, "歌手b"));
        assert!(c.matcher().matches(&song));
        assert!(!c.matcher().matches(&title_only));
        assert_eq!(c.present_keys(), vec!["artist"]);
        assert!(!c.apply_token("size", "1"));
    }
}
