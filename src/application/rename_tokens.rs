//! Tokens inserted into the replacement string and the counter prefix/suffix of bulk rename (#2573
//! / #1370).
//!
//! Interprets the metadata tokens `{taken}` / `{taken:<strftime format>}` / `{width}` / `{height}`
//! / `{title}` / `{artist}` / `{album}` / `{pages}` (#2573), the file dates `{created}` /
//! `{modified}` (the format is the same as `{taken}`), and the location tokens `{parent}` /
//! `{grandparent}` (#1370). An unknown `{foo}` or a `{` without a closing brace is left as literal
//! characters, and there is no escape notation.
//!
//! Values come from two sources. Metadata and dates are read in the background per item
//! ([`ItemFacts`]; until the read finishes it is [`Scanned::Pending`]). The names of the parent and
//! grandparent folders can be built from the path, so they do not wait for a read ([`PathNames`]).
//! [`Token::needs_scan`] decides which one is needed.
//!
//! The expanded value goes through [`sanitize_value`], which replaces characters unusable in file
//! names with `_` and trims surrounding whitespace. If it is empty after normalization it returns
//! [`TokenUnavailable::Missing`] as "no value". An item whose values have not been read yet is
//! [`TokenUnavailable::Pending`] (this takes priority).
//!
//! `{name}` / `{name:<range>}` / `{ext}` / `{counter}` / `{counter:<start>+<step>:<width><base>}`
//! (#1386), built from the item itself, are the third source and are looked up from
//! [`ItemContext`]. A part of the original name is a string that is valid as a name, so it does not
//! go through [`sanitize_value`] (trimming whitespace would break the substring), and it does not
//! become "no value" even if empty (for an out-of-range slice, empty is correct).

use crate::application::batch_rename::MAX_ZERO_PAD_WIDTH;
use crate::domain::item_metadata::ItemMetadata;
use chrono::format::{Item, StrftimeItems};
use chrono::{DateTime, Local};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::SystemTime;

/// The default format when the format of a date token (`{taken}` / `{created}` / `{modified}`) is
/// omitted.
pub const DEFAULT_DATE_FORMAT: &str = "%Y%m%d_%H%M%S";

/// A template parse error. The i18n of the message is the caller's (presentation) job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplateError {
    /// The format of a date token (`{taken:<format>}` and so on) cannot be interpreted as strftime.
    InvalidDateFormat(String),
    /// The specification of `{name:<range>}` / `{counter:<spec>}` cannot be read (#1386). What is
    /// held is the whole token including `{` `}` (`{counter:+}`).
    InvalidToken(String),
}

impl std::fmt::Display for TemplateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TemplateError::InvalidDateFormat(fmt) => write!(f, "invalid date format: {fmt}"),
            TemplateError::InvalidToken(token) => write!(f, "invalid token: {token}"),
        }
    }
}

/// The reason a token could not be expanded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenUnavailable {
    /// Reading the metadata is not finished (stops execution).
    Pending,
    /// Reading is finished but the referenced value does not exist (only that item is skipped).
    Missing,
}

/// Values read in the background for one item (metadata and dates). A field without a value is
/// `None`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ItemFacts {
    pub metadata: Option<Arc<ItemMetadata>>,
    pub created: Option<SystemTime>,
    pub modified: Option<SystemTime>,
}

/// The result of looking up a background read.
#[derive(Clone, Copy, Debug)]
pub enum Scanned<'a> {
    /// Reading is not finished.
    Pending,
    /// Already read. `None` for an item from which nothing could be read.
    Ready(Option<&'a ItemFacts>),
}

/// Names of the location that can be built from the path. `None` for those that cannot be built
/// (directly under a drive, virtual paths and so on).
#[derive(Clone, Copy, Debug, Default)]
pub struct PathNames<'a> {
    pub parent: Option<&'a str>,
    pub grandparent: Option<&'a str>,
}

/// The source of values built from the item itself (`{name}` / `{ext}` / `{counter}`, #1386).
#[derive(Clone, Copy, Debug)]
pub struct ItemContext<'a> {
    /// The original name cut out in the range the rule looks at (the part without the extension if
    /// the extension is not included in the target).
    pub original: &'a str,
    /// The extension of the original name (with the `.`; empty if there is none).
    pub ext: &'a str,
    /// The order within the batch (0-based). Used for numbering the counter.
    pub index: usize,
}

/// The lookup point for the token values of one item.
#[derive(Clone, Copy, Debug)]
pub struct TokenLookup<'a> {
    pub names: PathNames<'a>,
    pub scanned: Scanned<'a>,
    /// The item itself (#1386). If `None`, `{name}` / `{ext}` / `{counter}` have no value.
    pub item: Option<ItemContext<'a>>,
}

impl TokenLookup<'static> {
    /// A lookup point that holds no values (all tokens have no value).
    pub const EMPTY: Self = Self {
        names: PathNames {
            parent: None,
            grandparent: None,
        },
        scanned: Scanned::Ready(None),
        item: None,
    };
}

impl<'a> TokenLookup<'a> {
    /// A lookup point that holds no location names and only the result of the background read.
    pub fn scanned(scanned: Scanned<'a>) -> Self {
        Self {
            names: PathNames::default(),
            scanned,
            item: None,
        }
    }

    /// A copy with the item itself ([`ItemContext`]) replaced.
    pub fn with_item(self, item: ItemContext<'a>) -> Self {
        Self {
            item: Some(item),
            ..self
        }
    }
}

/// The range of `{name:<range>}` (#1386). Positions are counted in units of characters (Unicode
/// scalar values) that are **1-based and inclusive of both ends**, and a negative value counts from
/// the end (`-1` is the last character). An omitted end means the start / the end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NameRange {
    pub start: Option<i64>,
    pub end: Option<i64>,
}

impl NameRange {
    /// The whole name (`{name}`).
    pub const ALL: Self = Self {
        start: None,
        end: None,
    };

    /// Reads `2..5` / `3..` / `..5` / `-3..` / `4` (one character). `0` and non-numbers give
    /// `None`.
    fn parse(spec: &str) -> Option<Self> {
        let pos = |s: &str| -> Option<Option<i64>> {
            if s.is_empty() {
                return Some(None);
            }
            match s.parse::<i64>() {
                Ok(0) | Err(_) => None,
                Ok(p) => Some(Some(p)),
            }
        };
        match spec.split_once("..") {
            Some((a, b)) => Some(Self {
                start: pos(a)?,
                end: pos(b)?,
            }),
            None => {
                let p = pos(spec)??;
                Some(Self {
                    start: Some(p),
                    end: Some(p),
                })
            }
        }
    }

    /// Cuts the range out of `s`. An out-of-range part is clipped to the edge of the name, and if
    /// the start passes the end the result is empty.
    pub fn slice(self, s: &str) -> String {
        let chars: Vec<char> = s.chars().collect();
        let len = chars.len() as i64;
        let pos = |p: i64| if p > 0 { p } else { len + 1 + p };
        let start = self.start.map(pos).unwrap_or(1).max(1);
        let end = self.end.map(pos).unwrap_or(len).min(len);
        if start > end {
            return String::new();
        }
        chars[(start - 1) as usize..end as usize].iter().collect()
    }
}

/// The base of the counter (#1386).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Radix {
    #[default]
    Decimal,
    /// Hexadecimal, lowercase (`{counter:x}`).
    HexLower,
    /// Hexadecimal, uppercase (`{counter:X}`).
    HexUpper,
}

/// The specification of `{counter:<start>+<step>:<width><base>}` (#1386; equivalent to `[C10+5:3]`
/// of Total Commander). Any part can be omitted, and an omitted value follows the default of the
/// "Counter" row of the dialog ([`CounterDefaults`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct CounterSpec {
    pub start: Option<u64>,
    pub step: Option<u64>,
    pub width: Option<usize>,
    pub radix: Radix,
}

impl CounterSpec {
    /// Reads the form `10+5:3x`. Each part is only ASCII digits, and if it is written but empty
    /// (only `+` and so on) the result is `None`.
    fn parse(spec: &str) -> Option<Self> {
        let (spec, radix) = if let Some(s) = spec.strip_suffix('x') {
            (s, Radix::HexLower)
        } else if let Some(s) = spec.strip_suffix('X') {
            (s, Radix::HexUpper)
        } else {
            (spec, Radix::Decimal)
        };
        let digits = |s: &str| -> Option<u64> {
            if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            s.parse().ok()
        };
        let (head, width) = match spec.split_once(':') {
            Some((h, w)) => (h, Some(digits(w)? as usize)),
            None => (spec, None),
        };
        let (start, step) = match head.split_once('+') {
            Some((a, b)) => (a, Some(digits(b)?)),
            None => (head, None),
        };
        let start = if start.is_empty() {
            None
        } else {
            Some(digits(start)?)
        };
        Some(Self {
            start,
            step,
            width,
            radix,
        })
    }

    /// Formats the number at `index` within the batch. A huge start value or step saturates, and
    /// the width is capped at [`MAX_ZERO_PAD_WIDTH`].
    fn format(self, index: usize) -> String {
        let d = CounterDefaults::default();
        let n = self
            .start
            .unwrap_or(d.start)
            .saturating_add(self.step.unwrap_or(d.step).saturating_mul(index as u64));
        let width = self.width.unwrap_or(d.width).min(MAX_ZERO_PAD_WIDTH);
        match self.radix {
            Radix::Decimal => format!("{n:0width$}"),
            Radix::HexLower => format!("{n:0width$x}"),
            Radix::HexUpper => format!("{n:0width$X}"),
        }
    }
}

/// The omitted-value defaults of `{counter}` (the "Counter" row of the dialog, #1386).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CounterDefaults {
    pub start: u64,
    pub step: u64,
    /// The minimum width of the zero padding. If `0`, no zero padding.
    pub width: usize,
}

impl Default for CounterDefaults {
    fn default() -> Self {
        Self {
            start: 1,
            step: 1,
            width: 0,
        }
    }
}

/// The date that a date token points to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateField {
    /// The shooting date and time (metadata).
    Taken,
    /// The creation date and time (FS).
    Created,
    /// The modification date and time (FS).
    Modified,
}

impl DateField {
    const ALL: [DateField; 3] = [DateField::Taken, DateField::Created, DateField::Modified];

    fn name(self) -> &'static str {
        match self {
            DateField::Taken => "taken",
            DateField::Created => "created",
            DateField::Modified => "modified",
        }
    }
}

/// How to escape a value when putting it into the expansion string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueEscape {
    /// Insert as is (replacement of a fixed string).
    None,
    /// Escape `$` as `$$` (a value that goes into the expansion string of a regular expression).
    Dollar,
}

/// A token that can be inserted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Token {
    /// A date. What is held is the strftime format (when omitted, [`DEFAULT_DATE_FORMAT`]).
    Date(DateField, String),
    Width,
    Height,
    Title,
    Artist,
    Album,
    Pages,
    /// The name of the folder containing the item (#1370).
    Parent,
    /// The name of the folder one level above it (#1370).
    Grandparent,
    /// The original name (a part of it, #1386).
    Name(NameRange),
    /// The original extension (with the `.`, #1386).
    Ext,
    /// The counter (#1386).
    Counter(CounterSpec),
}

impl Token {
    /// Interprets the string between `{` and `}`. An unknown name gives `Ok(None)`.
    fn parse(body: &str) -> Result<Option<Token>, TemplateError> {
        let tok = match body {
            "width" => Token::Width,
            "height" => Token::Height,
            "title" => Token::Title,
            "artist" => Token::Artist,
            "album" => Token::Album,
            "pages" => Token::Pages,
            "parent" => Token::Parent,
            "grandparent" => Token::Grandparent,
            "ext" => Token::Ext,
            _ => {
                if let Some(tok) = Self::parse_item(body)? {
                    return Ok(Some(tok));
                }
                return Self::parse_date(body);
            }
        };
        Ok(Some(tok))
    }

    /// `{name}` / `{name:<range>}` / `{counter}` / `{counter:<spec>}` (#1386). A different name
    /// such as `{namex}` gives `Ok(None)`. If the specification cannot be read,
    /// [`TemplateError::InvalidToken`].
    fn parse_item(body: &str) -> Result<Option<Token>, TemplateError> {
        let invalid = || TemplateError::InvalidToken(format!("{{{body}}}"));
        for (name, is_name) in [("name", true), ("counter", false)] {
            let Some(rest) = body.strip_prefix(name) else {
                continue;
            };
            let spec = match rest.strip_prefix(':') {
                Some(spec) => spec,
                None if rest.is_empty() => "",
                None => continue,
            };
            let tok = if is_name {
                if spec.is_empty() {
                    Token::Name(NameRange::ALL)
                } else {
                    Token::Name(NameRange::parse(spec).ok_or_else(invalid)?)
                }
            } else {
                Token::Counter(CounterSpec::parse(spec).ok_or_else(invalid)?)
            };
            return Ok(Some(tok));
        }
        Ok(None)
    }

    /// A value built from the item itself ([`ItemContext`]). `None` for a token that is not
    /// covered, and `Some(None)` (no value) if there is no item.
    fn item_value(&self, lookup: &TokenLookup<'_>) -> Option<Option<String>> {
        let item = lookup.item;
        Some(match self {
            Token::Name(range) => item.map(|i| range.slice(i.original)),
            Token::Ext => item.map(|i| i.ext.to_string()),
            Token::Counter(spec) => item.map(|i| spec.format(i.index)),
            _ => return None,
        })
    }

    /// A date token of the form `{taken}` / `{taken:<format>}` (`created` / `modified` are the
    /// same).
    fn parse_date(body: &str) -> Result<Option<Token>, TemplateError> {
        for field in DateField::ALL {
            let Some(rest) = body.strip_prefix(field.name()) else {
                continue;
            };
            let fmt = match rest.strip_prefix(':') {
                // An empty format is treated the same as the default format.
                None if rest.is_empty() => DEFAULT_DATE_FORMAT,
                Some("") => DEFAULT_DATE_FORMAT,
                Some(fmt) => {
                    validate_date_format(fmt)?;
                    fmt
                }
                // A different name such as `{takenx}`.
                None => continue,
            };
            return Ok(Some(Token::Date(field, fmt.to_string())));
        }
        Ok(None)
    }

    /// Whether it needs the values of the background read ([`ItemFacts`]). The location names are
    /// built from the path, and the original name and counter from the item itself, so they are not
    /// needed.
    fn needs_scan(&self) -> bool {
        !matches!(
            self,
            Token::Parent | Token::Grandparent | Token::Name(_) | Token::Ext | Token::Counter(_)
        )
    }

    /// Whether it needs the FS dates ([`ItemFacts::created`] / [`ItemFacts::modified`]).
    fn needs_fs_times(&self) -> bool {
        matches!(
            self,
            Token::Date(DateField::Created | DateField::Modified, _)
        )
    }

    /// The value before normalization. `Ok(None)` if the referenced value does not exist, and
    /// `Err(Pending)` if reading is not finished.
    fn raw_value(&self, lookup: &TokenLookup<'_>) -> Result<Option<String>, TokenUnavailable> {
        match self {
            Token::Parent => return Ok(lookup.names.parent.map(str::to_string)),
            Token::Grandparent => return Ok(lookup.names.grandparent.map(str::to_string)),
            _ => {}
        }
        let facts = match lookup.scanned {
            Scanned::Pending => return Err(TokenUnavailable::Pending),
            Scanned::Ready(None) => return Ok(None),
            Scanned::Ready(Some(f)) => f,
        };
        let m = facts.metadata.as_deref();
        Ok(match self {
            Token::Date(field, fmt) => {
                let time = match field {
                    DateField::Taken => m.and_then(|m| m.date_taken),
                    DateField::Created => facts.created,
                    DateField::Modified => facts.modified,
                };
                time.and_then(|t| format_date(&DateTime::<Local>::from(t), fmt))
            }
            Token::Width => m.and_then(|m| m.width).map(|v| v.to_string()),
            Token::Height => m.and_then(|m| m.height).map(|v| v.to_string()),
            Token::Title => m.and_then(|m| m.title.clone()),
            Token::Artist => m
                .filter(|m| !m.artists.is_empty())
                .map(|m| m.artists.join("; ")),
            Token::Album => m.and_then(|m| m.album.clone()),
            Token::Pages => m.and_then(|m| m.page_count).map(|v| v.to_string()),
            // already returned above (location names can be looked up regardless of the read
            // state).
            Token::Parent => lookup.names.parent.map(str::to_string),
            Token::Grandparent => lookup.names.grandparent.map(str::to_string),
            // [`Self::item_value`] looks it up ([`RenameTemplate::expand`] is not made to come
            // here).
            Token::Name(_) | Token::Ext | Token::Counter(_) => None,
        })
    }
}

/// Parses the format as strftime and makes it an error if it cannot be interpreted. To avoid a
/// panic at display time, it also actually tries formatting.
fn validate_date_format(fmt: &str) -> Result<(), TemplateError> {
    let bad = || TemplateError::InvalidDateFormat(fmt.to_string());
    if StrftimeItems::new(fmt).any(|i| matches!(i, Item::Error)) {
        return Err(bad());
    }
    let sample = DateTime::<Local>::from(std::time::UNIX_EPOCH);
    format_date(&sample, fmt).map(|_| ()).ok_or_else(bad)
}

/// A formatter that receives a failure of `Display` (which would make `to_string` panic) as `None`.
fn format_date(dt: &DateTime<Local>, fmt: &str) -> Option<String> {
    let mut out = String::new();
    write!(out, "{}", dt.format_with_items(StrftimeItems::new(fmt))).ok()?;
    Some(out)
}

/// Replaces characters unusable in file names (`\ / : * ? " < > |` and control characters) with `_`
/// and trims surrounding whitespace. If the result is empty, `None` (no value).
pub fn sanitize_value(raw: &str) -> Option<String> {
    let replaced: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = replaced.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Rewrites the literal parts of a regular-expression replacement string into a form whose meaning
/// does not change no matter what is concatenated after.
///
/// - `$name` / `$1` -> `${name}` / `${1}` (makes the end of the name explicit)
/// - `$$` and `${...}` stay as they are
/// - A lone `$` not followed by a name -> `$$` (originally a literal `$` in the regex crate. If a
///   token value came after it, it would become a reference like `$value`, so it is fixed with the
///   escaped form)
///
/// All of these are rewrites that do not change meaning under the regex crate's expansion rules,
/// and for a replacement string without tokens the result is the same as before.
fn normalize_regex_refs(text: &str) -> String {
    let is_name = |c: char| c == '_' || c.is_ascii_alphanumeric();
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '$' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        match chars.get(i + 1) {
            Some('$') => {
                out.push_str("$$");
                i += 2;
            }
            Some('{') => {
                // `${...}` is copied up to the closing brace (if not closed, the rest is treated as
                // a literal on the regex side too).
                let end = chars[i..]
                    .iter()
                    .position(|&c| c == '}')
                    .map_or(chars.len(), |p| i + p + 1);
                out.extend(&chars[i..end]);
                i = end;
            }
            Some(&c) if is_name(c) => {
                let end = chars[i + 1..]
                    .iter()
                    .position(|&c| !is_name(c))
                    .map_or(chars.len(), |p| i + 1 + p);
                out.push_str("${");
                out.extend(&chars[i + 1..end]);
                out.push('}');
                i = end;
            }
            _ => {
                out.push_str("$$");
                i += 1;
            }
        }
    }
    out
}

/// Builds the parent and grandparent folder names from a real path (the values of `{parent}` /
/// `{grandparent}`, #1370). A root (`C:\`, `\\server\share`) has no name, so `None`.
///
/// It is not used for virtual paths (cloud, connection-type, archive) -- there are forms such as
/// `gdrive://{id}` of Google Drive where the parent of the path does not denote a folder, so the
/// decision is the caller's.
pub fn folder_names(path: &std::path::Path) -> (Option<String>, Option<String>) {
    let name = |p: Option<&std::path::Path>| {
        p.and_then(std::path::Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
    };
    let parent = path.parent();
    (name(parent), name(parent.and_then(std::path::Path::parent)))
}

/// One piece of a template.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Segment {
    Text(String),
    Token(Token),
}

/// A string that may contain tokens.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RenameTemplate {
    segments: Vec<Segment>,
}

impl RenameTemplate {
    /// A template that does not interpret tokens and is entirely literal.
    pub fn literal(text: impl Into<String>) -> Self {
        let text = text.into();
        let segments = if text.is_empty() {
            Vec::new()
        } else {
            vec![Segment::Text(text)]
        };
        Self { segments }
    }

    /// Parses a string. An unknown `{foo}` and a `{` without a closing brace are left as plain
    /// characters.
    pub fn parse(src: &str) -> Result<Self, TemplateError> {
        Self::parse_inner(src, false)
    }

    /// Parses as a regular-expression replacement string. There are two differences from
    /// [`Self::parse`]:
    ///
    /// - A `{...}` immediately preceded by `$` (`${1}` / `${name}`) is a capture reference, so it
    ///   is not read as a token. If it were, an existing replacement that referenced `(?P<title>…)`
    ///   with `${title}` would turn into metadata.
    /// - The references in the literal parts are normalized into a form with clear delimiters
    ///   ([`normalize_regex_refs`]). The regex crate reads the name of `$name` as the longest run
    ///   of alphanumerics and `_`, so the `$1` of `$1{title}` would be concatenated with the token
    ///   value (`Sunset`) into a different name, `$1Sunset`, and expand to empty.
    pub fn parse_regex_replacement(src: &str) -> Result<Self, TemplateError> {
        Ok(Self::parse_inner(src, true)?.map_text(normalize_regex_refs))
    }

    fn parse_inner(src: &str, dollar_brace_is_capture: bool) -> Result<Self, TemplateError> {
        let mut segments = Vec::new();
        let mut text = String::new();
        let mut rest = src;
        while let Some(open) = rest.find('{') {
            text.push_str(&rest[..open]);
            let after = &rest[open + 1..];
            // `$$` is the escape of `$`, so it is a `${` reference only when the run of `$` just
            // before `{` has an odd length.
            let is_capture = dollar_brace_is_capture
                && text.chars().rev().take_while(|&c| c == '$').count() % 2 == 1;
            if !is_capture
                && let Some(close) = after.find('}')
                && let Some(tok) = Token::parse(&after[..close])?
            {
                if !text.is_empty() {
                    segments.push(Segment::Text(std::mem::take(&mut text)));
                }
                segments.push(Segment::Token(tok));
                rest = &after[close + 1..];
                continue;
            }
            // If it is not a token, consume only the `{` as a character and resume reading right
            // after it.
            text.push('{');
            rest = after;
        }
        text.push_str(rest);
        if !text.is_empty() {
            segments.push(Segment::Text(text));
        }
        Ok(Self { segments })
    }

    /// Whether it contains even one token (= whether per-item expansion is needed).
    pub fn has_tokens(&self) -> bool {
        self.segments.iter().any(|s| matches!(s, Segment::Token(_)))
    }

    /// Whether it contains even one of the original name or extension (`{name}` / `{name:<range>}`
    /// / `{ext}`). If false, it is a template that discards the original name and rebuilds it (only
    /// `{counter}` and so on), and the extension does not remain either.
    pub fn refers_to_original(&self) -> bool {
        self.segments
            .iter()
            .any(|s| matches!(s, Segment::Token(Token::Name(_) | Token::Ext)))
    }

    /// Whether it contains a token that needs a background read (metadata, dates). False for
    /// `{parent}` alone.
    pub fn needs_scan(&self) -> bool {
        self.segments
            .iter()
            .any(|s| matches!(s, Segment::Token(t) if t.needs_scan()))
    }

    /// Whether it contains a token that needs the FS dates (`{created}` / `{modified}`). `{taken}`
    /// is the shooting date and time (metadata), so it is not included.
    pub fn needs_fs_times(&self) -> bool {
        self.segments
            .iter()
            .any(|s| matches!(s, Segment::Token(t) if t.needs_fs_times()))
    }

    /// A copy with the omitted counter specification (start, step, width) filled in with `defaults`
    /// (#1386). The default of `{counter}` is held by the side that builds the template (the
    /// "Counter" row of the dialog), so it is applied after parsing.
    pub fn with_counter_defaults(mut self, defaults: CounterDefaults) -> Self {
        for seg in &mut self.segments {
            if let Segment::Token(Token::Counter(spec)) = seg {
                spec.start = spec.start.or(Some(defaults.start));
                spec.step = spec.step.or(Some(defaults.step));
                spec.width = spec.width.or(Some(defaults.width));
            }
        }
        self
    }

    /// Returns a copy with only the literal parts converted by `f` (for converting the wildcards
    /// `*` / `?`). `f` is called in order from the start of the template.
    pub fn map_text(&self, mut f: impl FnMut(&str) -> String) -> Self {
        let segments = self
            .segments
            .iter()
            .map(|s| match s {
                Segment::Text(t) => Segment::Text(f(t)),
                Segment::Token(t) => Segment::Token(t.clone()),
            })
            .collect();
        Self { segments }
    }

    /// Returns the string with tokens replaced by the values of `lookup`. Literal parts stay as
    /// they are, and token values are escaped according to `escape`.
    ///
    /// Even if some token has no value, it looks through to the end, and if even one token is being
    /// read it returns `Pending` (it shows "not yet readable" in preference to "the value of
    /// `{parent}` does not exist").
    pub fn expand(
        &self,
        lookup: &TokenLookup<'_>,
        escape: ValueEscape,
    ) -> Result<String, TokenUnavailable> {
        let mut out = String::new();
        let mut missing = false;
        for seg in &self.segments {
            match seg {
                Segment::Text(t) => out.push_str(t),
                Segment::Token(tok) => {
                    // A value built from the item itself is a string that is valid as a name, so it
                    // is not normalized (#1386).
                    let value = match tok.item_value(lookup) {
                        Some(value) => value,
                        None => tok.raw_value(lookup)?.and_then(|v| sanitize_value(&v)),
                    };
                    let Some(value) = value else {
                        missing = true;
                        continue;
                    };
                    match escape {
                        ValueEscape::None => out.push_str(&value),
                        ValueEscape::Dollar => out.push_str(&value.replace('$', "$$")),
                    }
                }
            }
        }
        if missing {
            return Err(TokenUnavailable::Missing);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn meta() -> ItemMetadata {
        ItemMetadata::default()
    }

    fn facts(m: &ItemMetadata) -> ItemFacts {
        ItemFacts {
            metadata: Some(Arc::new(m.clone())),
            ..ItemFacts::default()
        }
    }

    fn expand(t: &str, m: &ItemMetadata) -> Result<String, TokenUnavailable> {
        expand_with(t, &facts(m))
    }

    fn expand_with(t: &str, f: &ItemFacts) -> Result<String, TokenUnavailable> {
        RenameTemplate::parse(t).unwrap().expand(
            &TokenLookup::scanned(Scanned::Ready(Some(f))),
            ValueEscape::None,
        )
    }

    fn named<'a>(parent: Option<&'a str>, grandparent: Option<&'a str>) -> TokenLookup<'a> {
        TokenLookup {
            names: PathNames {
                parent,
                grandparent,
            },
            scanned: Scanned::Pending,
            item: None,
        }
    }

    /// A lookup point that holds only the item itself (metadata is being read).
    fn item<'a>(original: &'a str, ext: &'a str, index: usize) -> TokenLookup<'a> {
        TokenLookup::scanned(Scanned::Pending).with_item(ItemContext {
            original,
            ext,
            index,
        })
    }

    fn expand_item(t: &str, original: &str, index: usize) -> Result<String, TokenUnavailable> {
        RenameTemplate::parse(t)
            .unwrap()
            .expand(&item(original, ".txt", index), ValueEscape::None)
    }

    /// Failing condition: it is false though it contains `{name}` / `{name:<range>}` / `{ext}`, or
    /// true though it does not.
    #[test]
    fn refers_to_original_detects_name_and_ext() {
        for t in ["{name}", "{name:1..2}", "x{ext}", "{counter}_{name}"] {
            assert!(
                RenameTemplate::parse(t).unwrap().refers_to_original(),
                "{t}"
            );
        }
        for t in ["{counter}", "photo_{title}", "literal", ""] {
            assert!(
                !RenameTemplate::parse(t).unwrap().refers_to_original(),
                "{t}"
            );
        }
    }

    /// Failing condition: the rules of `{name:<range>}` (1-based, inclusive of both ends, negative
    /// from the end, omitted means the edge) break, or it panics on an out-of-range slice / does
    /// not become empty.
    #[test]
    fn name_range_slices_by_chars() {
        for (t, want) in [
            ("{name}", "abcdef"),
            ("{name:}", "abcdef"),
            ("{name:2..4}", "bcd"),
            ("{name:3..}", "cdef"),
            ("{name:..2}", "ab"),
            ("{name:-3..}", "def"),
            ("{name:..-2}", "abcde"),
            ("{name:4}", "d"),
            ("{name:-1}", "f"),
            ("{name:5..99}", "ef"),
            ("{name:-99..2}", "ab"),
            ("{name:5..3}", ""),
            ("{name:9..}", ""),
            ("{name:..3}X{name:4..}", "abcXdef"),
        ] {
            assert_eq!(expand_item(t, "abcdef", 0).unwrap(), want, "{t}");
        }
        // Cut in units of characters (Unicode scalar values). In bytes it would cut in the middle
        // of Japanese and panic.
        assert_eq!(expand_item("{name:2..3}", "写真の旅", 0).unwrap(), "真の");
    }

    /// Failing condition: the value of `{name}` goes through [`sanitize_value`] and trims
    /// surrounding whitespace (the substring breaks), or an empty slice becomes "no value" (an
    /// out-of-range item is skipped).
    #[test]
    fn name_value_is_not_sanitized() {
        assert_eq!(expand_item("[{name:2..3}]", "a b c", 0).unwrap(), "[ b]");
        assert_eq!(expand_item("x{name:9..}", "ab", 0).unwrap(), "x");
        assert!(
            !RenameTemplate::parse("{name}{ext}{counter}")
                .unwrap()
                .needs_scan()
        );
    }

    /// Failing condition: `{ext}` drops the `.`, or a name without an extension becomes "no value".
    #[test]
    fn ext_includes_dot_or_is_empty() {
        let t = RenameTemplate::parse("{name}{ext}").unwrap();
        assert_eq!(
            t.expand(&item("a", ".TXT", 0), ValueEscape::None).unwrap(),
            "a.TXT"
        );
        assert_eq!(
            t.expand(&item("noext", "", 0), ValueEscape::None).unwrap(),
            "noext"
        );
    }

    /// Failing condition: a lookup point without an item gives `{name}` and the like a value (the
    /// pass-through path of `apply` erases the name with an empty string).
    #[test]
    fn item_tokens_without_item_are_missing() {
        for t in ["{name}", "{ext}", "{counter}"] {
            assert_eq!(
                RenameTemplate::parse(t)
                    .unwrap()
                    .expand(&TokenLookup::EMPTY, ValueEscape::None),
                Err(TokenUnavailable::Missing),
                "{t}"
            );
        }
    }

    /// Failing condition: any of the reading of each part of `{counter:<start>+<step>:<width>}`,
    /// the way omitted-value defaults are applied, or the base switching breaks.
    #[test]
    fn counter_spec_and_defaults() {
        let d = CounterDefaults {
            start: 1,
            step: 1,
            width: 3,
        };
        let ex = |t: &str, index: usize| {
            RenameTemplate::parse(t)
                .unwrap()
                .with_counter_defaults(d)
                .expand(&item("x", "", index), ValueEscape::None)
                .unwrap()
        };
        assert_eq!(ex("{counter}", 0), "001");
        assert_eq!(ex("{counter}", 9), "010");
        assert_eq!(ex("{counter:10+5:3}", 2), "020");
        assert_eq!(ex("{counter:10}", 1), "011");
        assert_eq!(ex("{counter:+10}", 1), "011");
        assert_eq!(ex("{counter::0}", 4), "5");
        assert_eq!(ex("{counter:x}", 25), "01a");
        assert_eq!(ex("{counter:255:4X}", 0), "00FF");
        assert_eq!(ex("{counter:0+16:2x}", 1), "10");
        // When defaults are not applied (not going through `with_counter_defaults`), it is 1-based,
        // step 1, no zero padding.
        assert_eq!(expand_item("{counter}", "x", 4).unwrap(), "5");
    }

    /// Failing condition: it panics on a huge start value, step or width, or the cap on the width
    /// does not take effect.
    #[test]
    fn counter_saturates_and_caps_width() {
        let s = |t: &str, index| expand_item(t, "x", index).unwrap();
        assert_eq!(
            s(&format!("{{counter:{}+10}}", u64::MAX), 5),
            u64::MAX.to_string()
        );
        assert_eq!(s("{counter::999}", 0).len(), MAX_ZERO_PAD_WIDTH);
    }

    /// Failing condition: an unreadable specification is silently left as characters (the user
    /// cannot notice a slip), or a different name such as `{namex}` / `{counters}` is read as a
    /// token.
    #[test]
    fn invalid_item_token_spec_is_error() {
        for t in [
            "{counter:+}",
            "{counter:a}",
            "{counter:1+}",
            "{counter::}",
            "{counter:-1}",
            "{counter:1:2:3}",
            "{name:0}",
            "{name:a..b}",
            "{name:1...3}",
            "{name:x}",
        ] {
            assert_eq!(
                RenameTemplate::parse(t),
                Err(TemplateError::InvalidToken(t.to_string())),
                "{t}"
            );
        }
        for t in ["{namex}", "{names:1}", "{counters}", "{counterx}", "{exts}"] {
            assert!(!RenameTemplate::parse(t).unwrap().has_tokens(), "{t}");
        }
    }

    /// Failing condition: the `$` of the `{name}` value that goes into the expansion string of a
    /// regular expression is not escaped (the `$1` of the name is expanded as a capture reference).
    #[test]
    fn name_value_escapes_dollar() {
        let t = RenameTemplate::parse_regex_replacement("{name}").unwrap();
        assert_eq!(
            t.expand(&item("a$1", "", 0), ValueEscape::Dollar).unwrap(),
            "a$$1"
        );
        // A `{name}` immediately preceded by `$` stays a named capture reference (it is not made a
        // token).
        let t = RenameTemplate::parse_regex_replacement("${name}").unwrap();
        assert!(!t.has_tokens());
    }

    #[test]
    fn parses_known_tokens_and_keeps_unknown_literal() {
        let t = RenameTemplate::parse("a{title}b{foo}c{").unwrap();
        assert_eq!(
            t.segments,
            vec![
                Segment::Text("a".into()),
                Segment::Token(Token::Title),
                Segment::Text("b{foo}c{".into()),
            ]
        );
        assert!(t.has_tokens());
        assert!(t.needs_scan());
        let u = RenameTemplate::parse("{unknown} {").unwrap();
        assert!(!u.has_tokens());
        assert_eq!(u, RenameTemplate::literal("{unknown} {"));
        // In `{{title}` the first `{` is a character and the rest is the token.
        let d = RenameTemplate::parse("{{title}").unwrap();
        assert_eq!(
            d.segments,
            vec![Segment::Text("{".into()), Segment::Token(Token::Title)]
        );
    }

    #[test]
    fn invalid_date_format_is_error() {
        assert_eq!(
            RenameTemplate::parse("{taken:%Q}"),
            Err(TemplateError::InvalidDateFormat("%Q".into()))
        );
        // Does not panic even for a format that passes parsing but may fail formatting.
        let _ = RenameTemplate::parse("{taken:%#z%:::z}");
    }

    #[test]
    fn taken_uses_local_time() {
        let local = Local.with_ymd_and_hms(2021, 5, 6, 7, 8, 9).unwrap();
        let m = ItemMetadata {
            date_taken: Some(local.into()),
            ..meta()
        };
        assert_eq!(
            expand("{taken:%Y-%m-%d_%H%M}", &m).unwrap(),
            "2021-05-06_0708"
        );
        assert_eq!(expand("{taken}", &m).unwrap(), "20210506_070809");
        assert_eq!(expand("{taken}", &meta()), Err(TokenUnavailable::Missing));
    }

    #[test]
    fn sanitizes_invalid_filename_chars() {
        assert_eq!(
            sanitize_value("曲:タイトル?").as_deref(),
            Some("曲_タイトル_")
        );
        assert_eq!(
            sanitize_value("a\\b/c*d\"e<f>g|h\ti").as_deref(),
            Some("a_b_c_d_e_f_g_h_i")
        );
        assert_eq!(sanitize_value("  x  ").as_deref(), Some("x"));
        assert_eq!(sanitize_value("   "), None);
        let m = ItemMetadata {
            title: Some("  ".into()),
            ..meta()
        };
        assert_eq!(expand("{title}", &m), Err(TokenUnavailable::Missing));
    }

    #[test]
    fn artists_joined_with_semicolon() {
        let m = ItemMetadata {
            artists: vec!["A".into(), "B".into()],
            ..meta()
        };
        assert_eq!(expand("{artist}", &m).unwrap(), "A; B");
        assert_eq!(expand("{artist}", &meta()), Err(TokenUnavailable::Missing));
    }

    #[test]
    fn pending_wins_and_numbers_are_decimal() {
        let m = ItemMetadata {
            width: Some(1920),
            height: Some(1080),
            page_count: Some(3),
            ..meta()
        };
        assert_eq!(
            expand("{width}x{height}p{pages}", &m).unwrap(),
            "1920x1080p3"
        );
        let t = RenameTemplate::parse("{width}").unwrap();
        assert_eq!(
            t.expand(&TokenLookup::scanned(Scanned::Pending), ValueEscape::None),
            Err(TokenUnavailable::Pending)
        );
    }

    #[test]
    fn dollar_escape_doubles_dollar_in_values_only() {
        let m = ItemMetadata {
            title: Some("a$1".into()),
            ..meta()
        };
        let f = facts(&m);
        let t = RenameTemplate::parse("$x{title}").unwrap();
        let l = TokenLookup::scanned(Scanned::Ready(Some(&f)));
        assert_eq!(t.expand(&l, ValueEscape::Dollar).unwrap(), "$xa$$1");
        assert_eq!(t.expand(&l, ValueEscape::None).unwrap(), "$xa$1");
    }

    /// Failing condition: `{created}` / `{modified}` do not format the FS date with the default or
    /// the specified format, or are confused with the shooting date and time.
    #[test]
    fn created_and_modified_format_fs_times() {
        let created = Local.with_ymd_and_hms(2020, 1, 2, 3, 4, 5).unwrap();
        let modified = Local.with_ymd_and_hms(2024, 3, 4, 13, 14, 15).unwrap();
        let taken = Local.with_ymd_and_hms(1999, 9, 9, 9, 9, 9).unwrap();
        let f = ItemFacts {
            metadata: Some(Arc::new(ItemMetadata {
                date_taken: Some(taken.into()),
                ..meta()
            })),
            created: Some(created.into()),
            modified: Some(modified.into()),
        };
        assert_eq!(expand_with("{created}", &f).unwrap(), "20200102_030405");
        assert_eq!(expand_with("{modified:}", &f).unwrap(), "20240304_131415");
        assert_eq!(
            expand_with("{created:%Y-%m-%d}_{modified:%H%M}", &f).unwrap(),
            "2020-01-02_1314"
        );
        assert_eq!(expand_with("{taken:%Y}", &f).unwrap(), "1999");
        // Only `{created}` / `{modified}` read the FS dates (`{taken}` is metadata).
        for (t, want) in [
            ("{created}", true),
            ("x{modified:%Y}", true),
            ("{taken}", false),
            ("{title}", false),
        ] {
            assert_eq!(
                RenameTemplate::parse(t).unwrap().needs_fs_times(),
                want,
                "{t}"
            );
        }
    }

    /// Failing condition: an item for which the FS returned no date (`None`) is not made "no value"
    /// (skipped). Dates can be looked up even for an item without metadata (a folder, a file
    /// without metadata).
    #[test]
    fn missing_timestamp_is_missing_value() {
        let only_modified = ItemFacts {
            modified: Some(Local.with_ymd_and_hms(2024, 1, 1, 0, 0, 0).unwrap().into()),
            ..ItemFacts::default()
        };
        assert_eq!(
            expand_with("{created}", &only_modified),
            Err(TokenUnavailable::Missing)
        );
        assert_eq!(
            expand_with("{modified:%Y}", &only_modified).unwrap(),
            "2024"
        );
        assert_eq!(
            expand_with("{title}", &only_modified),
            Err(TokenUnavailable::Missing)
        );
    }

    /// Failing condition: a format error of a date token is not detected for anything other than
    /// `taken`, or an alias such as `{createdx}` is read as a token by prefix matching.
    #[test]
    fn date_tokens_validate_format_and_need_exact_name() {
        for t in ["{created:%Q}", "{modified:%Q}"] {
            assert_eq!(
                RenameTemplate::parse(t),
                Err(TemplateError::InvalidDateFormat("%Q".into())),
                "{t}"
            );
        }
        for t in ["{createdx}", "{modified-x}", "{takenx:%Y}"] {
            assert!(!RenameTemplate::parse(t).unwrap().has_tokens(), "{t}");
        }
    }

    /// Failing condition: `{parent}` / `{grandparent}` request a background read (they become
    /// `Pending` while reading), or a location without a value is not made "no value".
    #[test]
    fn folder_tokens_expand_without_scan() {
        let t = RenameTemplate::parse("{grandparent}-{parent}").unwrap();
        assert!(t.has_tokens());
        assert!(!t.needs_scan());
        assert!(!t.needs_fs_times());
        assert_eq!(
            t.expand(&named(Some("Trip"), Some("2024")), ValueEscape::None)
                .unwrap(),
            "2024-Trip"
        );
        assert_eq!(
            t.expand(&named(Some("Trip"), None), ValueEscape::None),
            Err(TokenUnavailable::Missing)
        );
    }

    /// Failing condition: when a token without a value comes first, it returns `Missing` without
    /// looking at a later token that is being read (breaking the contract that "being read" takes
    /// priority, so the run button becomes enabled too early).
    #[test]
    fn pending_wins_over_missing_folder_name() {
        let t = RenameTemplate::parse("{parent}{title}").unwrap();
        assert_eq!(
            t.expand(&named(None, None), ValueEscape::None),
            Err(TokenUnavailable::Pending)
        );
    }

    /// Failing condition: directly under a drive or directly under a UNC share, the root is
    /// returned as the parent folder name.
    #[test]
    fn folder_names_from_real_paths() {
        use std::path::Path;
        assert_eq!(
            folder_names(Path::new(r"C:\Photos\Trip\a.jpg")),
            (Some("Trip".into()), Some("Photos".into()))
        );
        assert_eq!(
            folder_names(Path::new(r"C:\Trip\a.jpg")),
            (Some("Trip".into()), None)
        );
        assert_eq!(folder_names(Path::new(r"C:\a.jpg")), (None, None));
        assert_eq!(
            folder_names(Path::new(r"\\server\share\a.jpg")),
            (None, None)
        );
        assert_eq!(
            folder_names(Path::new(r"\\server\share\Trip\a.jpg")),
            (Some("Trip".into()), None)
        );
    }
}
