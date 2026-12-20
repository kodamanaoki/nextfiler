//! The search conditions of `search://` and the matching logic for them (#650 / #800 / #1356).
//!
//! There are 7 conditions: "name (term; a partial match or a wildcard mask)", "kind (type)",
//! "modification time (modified_since / modified_before)", "file size (size)", "Win32 attributes
//! (attr)", "partial match of the content (content)" and "empty folders only (empty)". The same
//! conditions are expressed in 2 notations:
//!
//! - URL query: `search://{base}?q=report&type=rs&modified_since=2026-01-01&content=VirtualPath`
//! - Omnibar token grammar: `report type:rs after:2026-01-01 content:VirtualPath`
//!
//! The same [`SearchQuery`] is built from both, and can be written back to both (the round-trip
//! conversion is guaranteed by the type). The Omnibar notation is also used for the display name
//! of a search-results location, so the grammar the user typed appears as it is in the tab name.
//!
//! In addition to those 7, [`SearchQuery::metadata`] holds the metadata conditions (`width:`
//! `height:` `pages:` `taken:` `title:` `artist:` `album:`, #2572). Their grammar and matching are
//! closed inside `metadata_condition`, and reading the values (I/O) is done by whoever receives
//! [`SearchMatcher::metadata`].
//!
//! Content matching (content) and empty folders (empty, #941) cannot be decided by this type
//! alone. The former has to read the contents of a file and the latter the recursive structure
//! below a folder, and both involve I/O. So this module only exposes whether the conditions are
//! present through [`SearchMatcher::content_needle`] / [`SearchMatcher::empty_folders_only`], and
//! the actual reading and deciding is done by the infrastructure layer (`SearchFileSystem`).

use super::metadata_condition::{MetadataConditions, MetadataMatcher};
use crate::domain::exclude_patterns::{ExcludePatternError, ExcludePatterns};
use crate::domain::file_system::FileItem;
use crate::domain::file_type_group::FileTypeGroup;
use crate::domain::name_matcher::{self, NameMatcher};
use chrono::{
    Local, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, Offset, TimeDelta, TimeZone,
};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The date format shared by URL queries and Omnibar tokens.
const DATE_FORMAT: &str = "%Y-%m-%d";

/// The dates a date condition can have (#3430): the ones whose start of day a `SystemTime` holds
/// in every time zone. On Windows it runs from 1601-01-01 to 30828-09-14 UTC, and chrono's
/// conversion panics outside; on those two days it depends on the time zone, so they are left out.
/// [`DATE_FORMAT`] alone does not bound the year: `26-12-20` is the year 26, and a sign allows
/// more than four digits (`+40000-01-01`).
const DATE_RANGE: RangeInclusive<NaiveDate> =
    NaiveDate::from_ymd_opt(1601, 1, 2).unwrap()..=NaiveDate::from_ymd_opt(30828, 9, 13).unwrap();

/// Keys of the Omnibar token grammar.
const KEY_TYPE: &str = "type";
const KEY_AFTER: &str = "after";
/// An alias of `after:`. It lets the key name of the URL query also work when typed as it is.
const KEY_MODIFIED_SINCE: &str = "modified_since";
/// Only items modified before local 00:00 of this date (#1356). The key in the URL query is
/// `modified_before` (a form that pairs with `modified_since`, the URL key of `after:`).
const KEY_BEFORE: &str = "before";
/// An alias of `before:`. As with `after:` ↔ `modified_since:`, the URL key name also works.
const KEY_MODIFIED_BEFORE: &str = "modified_before";
/// The key for the file size (#1356). The same as the key name in the URL query.
const KEY_SIZE: &str = "size";
/// The key for the Win32 attributes (#1356). The same as the key name in the URL query.
const KEY_ATTR: &str = "attr";
/// The key for the content search (#800). The same as the key name in the URL query.
const KEY_CONTENT: &str = "content";
/// The key for the empty-folder search (#941). The same as the key name in the URL query.
const KEY_EMPTY: &str = "empty";
/// The key for the tag filter (#1319). The same as the key name in the URL query.
///
/// The value is the **tag name**, not the ID. `tag://{id}` carries the ID because it is restored
/// on the next launch as well (so that a rename does not leave it lost), whereas `search://` is a
/// **one-off condition that is not restored**, so the situation is different. Keeping it by name
/// makes the grammar the user typed appear as it is in the tab name (the same round-trip rule as
/// `type:` / `after:`).
const KEY_TAG: &str = "tag";
/// The separator that lists several tags inside one `tag:` token. Comma-separated is **OR**, and
/// stacking tokens is **AND** (`tag:a,b tag:c` = "a or b" and "c"). The same convention as
/// GitHub's `label:`, and Files' comma-separated multiple specification (#1341) also goes through
/// in this form.
const TAG_OR_SEPARATOR: char = ',';
/// The only value that [`KEY_EMPTY`] accepts. It takes a value so that `empty:files` (0-byte
/// files) and the like can be added in the future (a different value is treated as no condition).
const EMPTY_VALUE_FOLDERS: &str = "folders";
/// The key for multiple folder roots of a search (#1400). The same as the key name in the URL
/// query. The value has several `;`-separated elements (`in:a;b`), and each element adds a
/// starting point for the scan.
const KEY_IN: &str = "in";
/// The key for the exclude pattern (#1400). The same as the key name in the URL query. The
/// grammar of the value is delegated to [`ExcludePatterns::parse`] (the same grammar as the
/// `exclude` of copy / move, #1406).
const KEY_EXCLUDE: &str = "exclude";

/// The `type` filter. Either an extension-group specification or a raw extension specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeFilter {
    /// An extension group (`type=image`)
    Group(FileTypeGroup),
    /// A raw extension (`type=pdf`). Kept without the dot and in lowercase.
    Extension(String),
}

impl TypeFilter {
    /// Interprets the value of `type`. If it matches a group name it is a group; otherwise it is
    /// treated as a raw extension specification (either `pdf` or `.pdf` is accepted). None of the
    /// group names (image/audio/…) collides with a real extension, so this priority order causes
    /// no ambiguity.
    /// `None` (no condition) if the value is empty.
    pub fn parse(value: &str) -> Option<Self> {
        let v = value.trim().trim_start_matches('.').to_lowercase();
        if v.is_empty() {
            return None;
        }
        Some(match FileTypeGroup::parse(&v) {
            Some(g) => Self::Group(g),
            None => Self::Extension(v),
        })
    }

    /// The notation in the URL / Omnibar. [`Self::parse`] turns it back into the original value.
    pub fn as_value(&self) -> &str {
        match self {
            Self::Group(g) => g.as_str(),
            Self::Extension(ext) => ext,
        }
    }

    fn matches(&self, item: &FileItem) -> bool {
        match self {
            Self::Group(FileTypeGroup::Folder) => item.is_dir(),
            Self::Group(FileTypeGroup::File) => !item.is_dir(),
            Self::Group(g) => {
                !item.is_dir()
                    && extension_lower(item).is_some_and(|e| g.extensions().contains(&e.as_str()))
            }
            Self::Extension(ext) => {
                !item.is_dir() && extension_lower(item).is_some_and(|e| &e == ext)
            }
        }
    }
}

/// The extension of an item (lowercase, without the dot). `None` if it has no extension.
///
/// Taken from the real name (`FileItem::name`) (see [`FileItem::extension_str`]). If it were taken
/// from `path`, then on an FS with flat IDs such as Google Drive / Box it would look at
/// `gdrive://{id}`, and `type=pdf` would match no ordinary file at all.
fn extension_lower(item: &FileItem) -> Option<String> {
    item.extension_str().map(|e| e.to_lowercase())
}

/// The `size` filter (#1356). One of: with an operator (`>` `>=` `<` `<=`), a range (`a..b`, both
/// ends inclusive), or a bare value (exactly that value). The value is kept in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeFilter {
    /// A bare value. Matches exactly that value (`size:0` and the like).
    Exact(u64),
    /// `>`. Greater than the specified value.
    Greater(u64),
    /// `>=`. The specified value or more.
    AtLeast(u64),
    /// `<`. Smaller than the specified value.
    Less(u64),
    /// `<=`. The specified value or less.
    AtMost(u64),
    /// `a..b` (both ends inclusive).
    Between(u64, u64),
}

/// The units usable in the value of `size`. Base 1024 (`KB` = 1024 bytes). Case-insensitive.
const SIZE_UNIT_KB: u64 = 1024;
const SIZE_UNIT_MB: u64 = SIZE_UNIT_KB * 1024;
const SIZE_UNIT_GB: u64 = SIZE_UNIT_MB * 1024;
const SIZE_UNIT_TB: u64 = SIZE_UNIT_GB * 1024;

impl SizeFilter {
    /// Interprets the value of `size`. One of `>10MB` / `>=10MB` / `<1KB` / `<=1KB` /
    /// `1MB..100MB` (both ends inclusive) / `0` (bare = exactly that value). Whitespace is
    /// allowed not only around the value but also between the operator and the number (`>= 1 gb`
    /// can be read too). Units are case-insensitive, and decimals can be written (`1.5MB`).
    /// No unit means bytes. A range with lower bound > upper bound gives `None`. Every unreadable
    /// value gives `None` (no condition).
    pub fn parse(value: &str) -> Option<Self> {
        let v = value.trim();
        if v.is_empty() {
            return None;
        }
        if let Some(rest) = v.strip_prefix(">=") {
            return parse_size_bytes(rest).map(Self::AtLeast);
        }
        if let Some(rest) = v.strip_prefix("<=") {
            return parse_size_bytes(rest).map(Self::AtMost);
        }
        if let Some(rest) = v.strip_prefix('>') {
            return parse_size_bytes(rest).map(Self::Greater);
        }
        if let Some(rest) = v.strip_prefix('<') {
            return parse_size_bytes(rest).map(Self::Less);
        }
        if let Some((lo, hi)) = v.split_once("..") {
            let lo = parse_size_bytes(lo)?;
            let hi = parse_size_bytes(hi)?;
            return (lo <= hi).then_some(Self::Between(lo, hi));
        }
        parse_size_bytes(v).map(Self::Exact)
    }

    /// The notation in the URL / Omnibar. [`Self::parse`] turns it back into the original value.
    pub fn as_value(&self) -> String {
        match self {
            Self::Exact(n) => format_size_token(*n),
            Self::Greater(n) => format!(">{}", format_size_token(*n)),
            Self::AtLeast(n) => format!(">={}", format_size_token(*n)),
            Self::Less(n) => format!("<{}", format_size_token(*n)),
            Self::AtMost(n) => format!("<={}", format_size_token(*n)),
            Self::Between(lo, hi) => {
                format!("{}..{}", format_size_token(*lo), format_size_token(*hi))
            }
        }
    }

    /// Whether the byte count `size` satisfies this condition. Whether the item is a folder is not
    /// looked at here (the caller's [`SearchMatcher::matches`] rejects folders).
    pub fn matches(&self, size: u64) -> bool {
        match self {
            Self::Exact(n) => size == *n,
            Self::Greater(n) => size > *n,
            Self::AtLeast(n) => size >= *n,
            Self::Less(n) => size < *n,
            Self::AtMost(n) => size <= *n,
            Self::Between(lo, hi) => size >= *lo && size <= *hi,
        }
    }
}

/// Interprets `10MB` / `1.5kb` / `1536` (no unit = bytes). A negative value, an empty value and
/// an unknown unit give `None`.
fn parse_size_bytes(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let split_at = s.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(s.len());
    let (num_part, unit_part) = s.split_at(split_at);
    let num_part = num_part.trim();
    if num_part.is_empty() {
        return None;
    }
    let value: f64 = num_part.parse().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let multiplier = match unit_part.trim().to_ascii_uppercase().as_str() {
        "" | "B" => 1,
        "KB" => SIZE_UNIT_KB,
        "MB" => SIZE_UNIT_MB,
        "GB" => SIZE_UNIT_GB,
        "TB" => SIZE_UNIT_TB,
        _ => return None,
    };
    let bytes = value * multiplier as f64;
    if !bytes.is_finite() || bytes < 0.0 {
        return None;
    }
    Some(bytes.round() as u64)
}

/// Writes a byte count in "the largest unit that divides it evenly" (`10485760` → `10MB`,
/// `1572864` → `1536KB`). If no unit divides it evenly (`0` included), it is written as a plain
/// byte count. [`parse_size_bytes`] turns it back into the original byte count.
fn format_size_token(bytes: u64) -> String {
    const UNITS: [(u64, &str); 4] = [
        (SIZE_UNIT_TB, "TB"),
        (SIZE_UNIT_GB, "GB"),
        (SIZE_UNIT_MB, "MB"),
        (SIZE_UNIT_KB, "KB"),
    ];
    if bytes == 0 {
        // `0` is divisible by every unit (it would become `0TB`), so it stays as a byte count.
        return bytes.to_string();
    }
    UNITS
        .iter()
        .find(|(unit, _)| bytes.is_multiple_of(*unit))
        .map_or_else(
            || bytes.to_string(),
            |(unit, suffix)| format!("{}{suffix}", bytes / unit),
        )
}

/// The value of the `attr` filter (#1356). Of the Win32 `FILE_ATTRIBUTE_*` values, it represents
/// only the 3 that users want to filter by (the raw bits of `FileItem::attributes` are not exposed
/// outside the domain as they are).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileAttribute {
    /// `FILE_ATTRIBUTE_HIDDEN` (0x2).
    Hidden,
    /// `FILE_ATTRIBUTE_READONLY` (0x1).
    ReadOnly,
    /// `FILE_ATTRIBUTE_SYSTEM` (0x4).
    System,
}

impl FileAttribute {
    /// Interprets `hidden` / `readonly` / `system` (case-insensitive). Anything else gives
    /// `None`.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "hidden" => Some(Self::Hidden),
            "readonly" => Some(Self::ReadOnly),
            "system" => Some(Self::System),
            _ => None,
        }
    }

    /// The notation in the URL / Omnibar. [`Self::parse`] turns it back into the original value.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Hidden => "hidden",
            Self::ReadOnly => "readonly",
            Self::System => "system",
        }
    }

    /// The bit value of the corresponding `FILE_ATTRIBUTE_*`. It does not depend on the `windows`
    /// crate; like
    /// [`FileItem::is_hidden`](crate::domain::file_system::FileItem::is_hidden), it writes the
    /// constants directly (the domain does not touch the `windows` crate).
    pub fn bit(&self) -> u32 {
        match self {
            Self::Hidden => 0x0000_0002,
            Self::ReadOnly => 0x0000_0001,
            Self::System => 0x0000_0004,
        }
    }
}

/// Interprets the value of `attr:` (`hidden,system`) as an OR group (#1356). The same form as
/// [`parse_tag_group`] — surrounding whitespace is dropped, unknown values are discarded, and if
/// none remain the result is `None` (treated as no condition).
/// Shared with the URL query side (`parser`).
pub fn parse_attr_group(value: &str) -> Option<Vec<FileAttribute>> {
    let attrs: Vec<FileAttribute> = value
        .split(TAG_OR_SEPARATOR)
        .filter_map(FileAttribute::parse)
        .collect();
    (!attrs.is_empty()).then_some(attrs)
}

/// The search conditions (the query part of a `search://` URL).
/// If no condition at all is specified ([`Self::is_empty`]), it means "matches nothing".
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchQuery {
    /// The search term (case-insensitive). If it is empty (one that holds only whitespace
    /// included), the name is not used to filter.
    ///
    /// It is read by the same [`NameMatcher`] as the instant filter (`/`) and the tag
    /// auto-assignment rules (#2217): if it contains `*` / `?` it is a **whole match** of a
    /// wildcard mask, where `;`-separated parts are OR; if not, it is a partial match (the
    /// behavior since #650). `*` / `?` cannot be placed in a Windows file name, so **on a local
    /// base** switching to the mask does not change the meaning of existing searches (at a Google
    /// Drive starting point, where `?` can be placed in a name, `what?` changes to "a whole match
    /// of `what` + 1 character". The choice was to align with the convention of the instant
    /// filter). The string representations (`q=` of the URL / the Omnibar / the tab name) round-trip
    /// the input as it is.
    pub term: String,
    /// The kind. If `None`, the kind is not used to filter.
    pub file_type: Option<TypeFilter>,
    /// Only items modified on or after this date (local-time 00:00). If `None`, the date and time
    /// are not used to filter.
    pub modified_since: Option<NaiveDate>,
    /// Only items modified **before** this date (local-time 00:00) (#1356). If `None`, the date
    /// and time are not used to filter. Combined with [`modified_since`](Self::modified_since) it
    /// becomes a range.
    pub modified_before: Option<NaiveDate>,
    /// The file size (#1356). If `None`, the size is not used to filter. A folder never matches
    /// (`size` is not the capacity of a folder).
    pub size: Option<SizeFilter>,
    /// The filter on Win32 attributes (#1356). The outer level is **AND**, and the inner level is
    /// **OR** (the same convention as `tag:`). If empty, no filtering.
    ///
    /// On a file system that has no attributes (cloud, archives, and SFTP/FTP have
    /// `attributes == 0`), no value matches = **the search from that starting point yields 0
    /// results**. It is not put on the route that is declined at the starting point, like the
    /// `content:` of the Recycle Bin (`SearchUnsupported`) — there is no way for an FS to declare
    /// whether it supplies attributes, and for the cloud the result is the same 0 whether it falls
    /// to the server search or to the recursive scan, so declining would only save the scan. The
    /// constraint is written in the user-facing document (features.md §3).
    pub attributes: Vec<Vec<FileAttribute>>,
    /// A partial match of the file content (a case-insensitive literal). If empty, the content is
    /// not used to filter (#800). Matching requires reading the contents, so the decision is made
    /// by the infrastructure layer.
    pub content: String,
    /// Target only "effectively empty folders" (#941). If true, the results are folders only, and
    /// no file appears at all. "Effectively empty" = contains no file, and every subfolder it
    /// contains is effectively empty. The decision requires a recursive scan below the folder, so
    /// the infrastructure layer makes it.
    pub empty_folders: bool,
    /// The tag filter (#1319). The outer level is **AND**, and the inner level is **OR**
    /// (`tag:a,b tag:c` = "a or b" and "c"). If empty, no filtering. The values are tag
    /// **names** (kept as the raw input).
    ///
    /// Matching needs the assignment table ([`TagStore`](crate::domain::tag::TagStore)), so the
    /// decision is made by the infrastructure layer (the same division of work as
    /// [`content`](Self::content)).
    pub tags: Vec<Vec<String>>,
    /// Multiple folder roots (`in:`, #1400). Holds the raw spelling of `in:` per element (the
    /// elements split at `;`). If empty, the only root is the base of the search itself.
    /// Resolution on a local base is done by [`Self::resolve_local_roots`] (resolution for the
    /// cloud and the like is done by the infrastructure layer).
    pub roots: Vec<String>,
    /// The exclude pattern (`exclude:`, #1400). The grammar of the value is the same as the
    /// exclusion of copy / move (#1406), and [`ExcludePatterns::parse`] decides it. If empty,
    /// nothing is excluded. Repeated tokens are joined with `;` (a union).
    pub exclude: String,
    /// The flattened display that merges all items under the current folder (#1424). If true, the
    /// scan matches everything even when there is no other condition. This is why
    /// [`is_empty`](Self::is_empty) counts it as a condition; if it were not counted, it would be
    /// stopped by the gate of `list_directory`, "no condition ends immediately with 0 results".
    /// It is expressed only in the URL query (`flatten=1`) and has no Omnibar token grammar — it is
    /// an immediate display toggle, not something typed in to specify like a filtering condition
    /// such as the name or the kind (and it does not appear in the tab name either).
    pub flatten: bool,
    /// Metadata conditions (`width:` `height:` `pages:` `taken:` `title:` `artist:` `album:`,
    /// #2572). Reading the values requires I/O, so [`SearchMatcher::matches`] does not decide them
    /// (its role goes only as far as handing over [`SearchMatcher::metadata`]).
    pub metadata: MetadataConditions,
}

impl SearchQuery {
    /// A condition with only a name.
    pub fn new(term: impl Into<String>) -> Self {
        Self {
            term: term.into(),
            ..Default::default()
        }
    }

    /// Whether no condition at all is specified. If true, scanning is pointless (everything would
    /// match), so the caller cuts the search itself short.
    ///
    /// `roots` (`in:`) and `exclude` (`exclude:`) are not counted — both only narrow the **range**
    /// of the scan and do not specify "what to look for", so an input of only these still matches
    /// everything.
    pub fn is_empty(&self) -> bool {
        // A search term of only whitespace makes [`NameMatcher::parse`] return `None` (no name
        // condition), so it is not counted as a condition here either (if it were, the scan would
        // run as "match everything").
        self.term.trim().is_empty()
            && self.file_type.is_none()
            && self.modified_since.is_none()
            && self.modified_before.is_none()
            && self.size.is_none()
            && self.attributes.is_empty()
            && self.content.is_empty()
            && !self.empty_folders
            && self.tags.is_empty()
            && !self.flatten
            && self.metadata.is_empty()
    }

    /// Whether only flatten is true and there is no other condition at all (`roots` / `exclude`
    /// specify the **range** of the scan and are not "filtering conditions", so they are ignored
    /// here as in [`is_empty`](Self::is_empty)). If true, the display name of the results location
    /// is expressed as "the target folder" rather than "the search conditions" (referenced by
    /// [`SearchFileSystem::label`](crate::infrastructure::search_filesystem::SearchFileSystem::label)).
    pub fn is_flatten_only(&self) -> bool {
        self.flatten
            && Self {
                flatten: false,
                ..self.clone()
            }
            .is_empty()
    }

    /// **The only search term** passed to the server-side search API (#1301). `None` if there is
    /// no term at all in the conditions.
    ///
    /// The search API of a cloud service usually has only one free-text input (Graph's `q`,
    /// Dropbox's `query`, Box's `query`), and cannot take the name and the content as separate
    /// conditions. So it **prefers the content term** — the name condition can be applied exactly
    /// to the results by [`SearchMatcher::matches`], whereas the content can be confirmed only by
    /// asking the server. If there is no content term, the search term is sent.
    ///
    /// It returns `None` when there is no term (only `type:image`, only `after:`) because whether
    /// an empty search term is accepted differs by service, and it can fall either to "everything
    /// is returned" or to "an error". If this is `None`, the caller (`supports_search`) does not
    /// take the search on and yields to the recursive scan.
    ///
    /// **It does not send the term when it is a wildcard mask ([`name_matcher::is_mask`]) either**
    /// (#2217). How `*` / `?` are read in each service's free-text search is not in the
    /// specification (read literally they give 0 results; read as word separators they return
    /// unrelated items), and the OR of `;` cannot be folded into one term. The name condition is
    /// applied exactly in the later stage of the recursive scan ([`SearchMatcher::matches`]), so it
    /// is sent down the same scan route as a search with only `type:`. If there is a content term,
    /// that is sent and the name is narrowed in the later stage (as before).
    ///
    /// A regular-expression term ([`name_matcher::is_regex`], `m/…/`) is not sent for the same
    /// reason (#1444). The free-text search of each service has no regular-expression semantics
    /// (`m/^img/` yields 0 results as a literal), and the Everything index is a different dialect.
    /// The name condition is applied exactly in the later stage of the recursive scan
    /// (`SearchMatcher::matches`), so it is sent down the same scan route as a mask.
    pub fn server_search_needle(&self) -> Option<&str> {
        if !self.content.is_empty() {
            return Some(&self.content);
        }
        // Send the same form as the later-stage matcher (`NameMatcher::parse`) = the trimmed term.
        // Sending the original term would build candidates with leading whitespace, and the later
        // stage can only prune candidates, so it could not recover `report.txt` (PR#2222 review).
        // A term of only whitespace is not a name condition (the same test as `is_empty`).
        let term = self.term.trim();
        (!term.is_empty() && !name_matcher::is_mask(term) && !name_matcher::is_regex(term))
            .then_some(term)
    }

    /// Builds a matcher to be reused throughout one scan. This is preprocessing so that building
    /// the matcher for the search term (lowercasing, compiling the mask's regular expression),
    /// lowercasing the content term and resolving the dates to absolute times are not repeated for
    /// every item.
    pub fn matcher(&self) -> SearchMatcher<'_> {
        self.matcher_in(&Local)
    }

    /// [`matcher`](Self::matcher) with the dates resolved in `tz` (the tests pass a zone with DST,
    /// #2994). The metadata conditions stay on `Local`; `taken:` has its own seam
    /// (`TakenFilter::resolve_in`).
    fn matcher_in<Tz: TimeZone>(&self, tz: &Tz) -> SearchMatcher<'_> {
        SearchMatcher {
            query: self,
            name: NameMatcher::parse(&self.term),
            modified_since: self.modified_since.and_then(|d| start_of_day_in(tz, d)),
            modified_before: self.modified_before.and_then(|d| start_of_day_in(tz, d)),
            content_lower: self.content.to_lowercase(),
            metadata: (!self.metadata.is_empty()).then(|| self.metadata.matcher()),
        }
    }

    /// Interprets an Omnibar input string (`report type:image after:2026-01-01`).
    ///
    /// Only `key:value` tokens with a known key are consumed as conditions, and the remaining
    /// tokens are joined with a single space into the term. A token with an unknown key (such as
    /// `C:\work` or `http://example.com`) stays as part of the term as it is. Even with a known
    /// key, if the value is invalid (`after:tomorrow` and the like), that condition stays
    /// unspecified.
    pub fn parse_omnibar_text(text: &str) -> Self {
        let mut query = Self::default();
        let mut words: Vec<&str> = Vec::new();
        for token in text.split_whitespace() {
            if let Some((key, value)) = token.split_once(':') {
                match key.to_ascii_lowercase().as_str() {
                    KEY_TYPE => {
                        query.file_type = TypeFilter::parse(value);
                        continue;
                    }
                    KEY_AFTER | KEY_MODIFIED_SINCE => {
                        query.modified_since = parse_date(value);
                        continue;
                    }
                    KEY_BEFORE | KEY_MODIFIED_BEFORE => {
                        query.modified_before = parse_date(value);
                        continue;
                    }
                    KEY_SIZE => {
                        query.size = SizeFilter::parse(value);
                        continue;
                    }
                    KEY_ATTR => {
                        // A group of empty or only unknown values is treated as no condition (the
                        // same convention as `tag:`).
                        if let Some(group) = parse_attr_group(value) {
                            query.attributes.push(group);
                        }
                        continue;
                    }
                    KEY_CONTENT => {
                        // The content term is only one whitespace-delimited token (the same
                        // constraint as type:/after:).
                        // An empty value (`content:`) is treated as no condition.
                        query.content = value.to_string();
                        continue;
                    }
                    KEY_EMPTY => {
                        query.empty_folders = parse_empty(value);
                        continue;
                    }
                    KEY_TAG => {
                        // An empty value (`tag:`) or separators only (`tag:,`) is treated as no
                        // condition. Pushing an empty group would mean "matches no tag" = always 0
                        // results.
                        if let Some(group) = parse_tag_group(value) {
                            query.tags.push(group);
                        }
                        continue;
                    }
                    KEY_IN => {
                        // Repetition is a union (appended). Empty elements and an empty value
                        // (`in:` / `in:;`) add nothing.
                        query.roots.extend(parse_root_group(value));
                        continue;
                    }
                    KEY_EXCLUDE => {
                        // An unreadable value (`Err` / the `Ok(None)` of an empty value) is
                        // treated as no condition, as in the existing token grammar rules (it is
                        // reported to the `dropped` net of `ItemCondition` by
                        // `unreadable_condition_tokens`). Repetition is joined with `;` (a
                        // union).
                        if let Ok(Some(_)) = ExcludePatterns::parse(value) {
                            let trimmed = value.trim();
                            if query.exclude.is_empty() {
                                query.exclude = trimmed.to_string();
                            } else {
                                query.exclude.push(';');
                                query.exclude.push_str(trimmed);
                            }
                        }
                        continue;
                    }
                    other => {
                        // Metadata conditions (#2572).
                        if query.metadata.apply_token(other, value) {
                            continue;
                        }
                    }
                }
            }
            words.push(token);
        }
        query.term = words.join(" ");
        query
    }

    /// Returns, with the input's spelling as it is, the tokens that [`Self::parse_omnibar_text`]
    /// **silently discards even though the key is known, because the value is unreadable**
    /// (`after:tomorrow` / `size:big` / `type:` with an empty value / `attr:bogus` and the like).
    ///
    /// The instant filter is evaluated at every keystroke, so it is right to turn an unreadable
    /// value in the middle of typing into no condition (#1356). On the other hand, at the entry
    /// points that move files with a saved condition (the conditional copy / move of #1451), a
    /// discarded condition would make them move **more than the user intended**, so they are
    /// declined first with this list.
    ///
    /// The test applies **the same parser** as `parse_omnibar_text` to each token. For `attr:`, if
    /// even one value in the group is unknown, it is unreadable (`parse_attr_group` discards the
    /// unknown values and builds the OR from the rest, so a misspelled value silently disappears).
    ///
    /// `content:` / `empty:` / `tag:` are also returned here **only when the value is unreadable**
    /// (an empty `content:`, an `empty:` other than `folders`, a `tag:,` of separators only). When
    /// the value is readable it remains as a condition, and `ItemCondition::parse` reports it to
    /// `dropped` for a different reason, that evaluating it requires I/O — when the value is
    /// unreadable no condition remains, so it is not in `dropped` either, and it slips through
    /// both nets (PR#2239 re-review: `*.log empty:bogus` went through as `*.log`). **Every known
    /// key must have an arm here.** When a key is added, add the same arm to this function too.
    pub fn unreadable_condition_tokens(text: &str) -> Vec<String> {
        text.split_whitespace()
            .filter(|token| {
                let Some((key, value)) = token.split_once(':') else {
                    return false;
                };
                match key.to_ascii_lowercase().as_str() {
                    KEY_TYPE => TypeFilter::parse(value).is_none(),
                    KEY_AFTER | KEY_MODIFIED_SINCE | KEY_BEFORE | KEY_MODIFIED_BEFORE => {
                        parse_date(value).is_none()
                    }
                    KEY_SIZE => SizeFilter::parse(value).is_none(),
                    KEY_CONTENT => value.is_empty(),
                    KEY_EMPTY => !parse_empty(value),
                    KEY_TAG => parse_tag_group(value).is_none(),
                    KEY_ATTR => {
                        value.trim().is_empty()
                            || value
                                .split(TAG_OR_SEPARATOR)
                                .any(|v| FileAttribute::parse(v).is_none())
                    }
                    KEY_IN => parse_root_group(value).is_empty(),
                    KEY_EXCLUDE => !matches!(ExcludePatterns::parse(value), Ok(Some(_))),
                    // Metadata conditions (#2572).
                    other => MetadataConditions::unreadable(other, value).unwrap_or(false),
                }
            })
            .map(str::to_string)
            .collect()
    }

    /// The notation in the Omnibar token grammar. [`Self::parse_omnibar_text`] turns it back into
    /// the original conditions.
    pub fn to_omnibar_text(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if !self.term.is_empty() {
            parts.push(self.term.clone());
        }
        if let Some(f) = &self.file_type {
            parts.push(format!("{KEY_TYPE}:{}", f.as_value()));
        }
        if let Some(d) = self.modified_since {
            parts.push(format!("{KEY_AFTER}:{}", format_date(d)));
        }
        if let Some(d) = self.modified_before {
            parts.push(format!("{KEY_BEFORE}:{}", format_date(d)));
        }
        if let Some(size) = &self.size {
            parts.push(format!("{KEY_SIZE}:{}", size.as_value()));
        }
        for group in &self.attributes {
            parts.push(format!(
                "{KEY_ATTR}:{}",
                group
                    .iter()
                    .map(FileAttribute::as_str)
                    .collect::<Vec<_>>()
                    .join(&TAG_OR_SEPARATOR.to_string())
            ));
        }
        self.metadata.write_tokens(&mut parts);
        if !self.content.is_empty() {
            parts.push(format!("{KEY_CONTENT}:{}", self.content));
        }
        if self.empty_folders {
            parts.push(format!("{KEY_EMPTY}:{EMPTY_VALUE_FOLDERS}"));
        }
        for group in &self.tags {
            parts.push(format!(
                "{KEY_TAG}:{}",
                group.join(&TAG_OR_SEPARATOR.to_string())
            ));
        }
        if !self.roots.is_empty() {
            parts.push(format!("{KEY_IN}:{}", self.roots.join(";")));
        }
        if !self.exclude.is_empty() {
            parts.push(format!("{KEY_EXCLUDE}:{}", self.exclude));
        }
        parts.join(" ")
    }

    /// The [`ExcludePatterns`] obtained by parsing `exclude` (#1400). `None` if empty.
    ///
    /// Only what passed [`ExcludePatterns::parse`] at the time of storing gets into `exclude` (the
    /// convention of [`Self::parse_omnibar_text`] and the URL parser), so an `Err` here practically
    /// never happens, but even if it does it falls to `None` (no exclusion) so as not to break the
    /// caller.
    pub fn exclude_patterns(&self) -> Option<ExcludePatterns> {
        if self.exclude.is_empty() {
            return None;
        }
        ExcludePatterns::parse(&self.exclude).ok().flatten()
    }

    /// Returns the first pattern (an element that contains a separator in the middle) among the
    /// `exclude:` tokens in the Omnibar input text for which [`ExcludePatterns::parse`] answered
    /// that it cannot read it (#1400). Used to decline an unreadable exclude condition with a
    /// toast when the search is committed — [`Self::parse_omnibar_text`] turns it into no
    /// condition, so if it proceeded silently, the contents that the user thought were excluded
    /// would line up in the results. `None` for a readable token and for a token with an empty
    /// value (no condition).
    pub fn unreadable_exclude_pattern(text: &str) -> Option<String> {
        text.split_whitespace().find_map(|token| {
            let (key, value) = token.split_once(':')?;
            if key.to_ascii_lowercase() != KEY_EXCLUDE {
                return None;
            }
            // When a kind of failure is added, decide again here whether to decline it (written
            // exhaustively so that it is not silently passed through).
            match ExcludePatterns::parse(value) {
                Ok(_) => None,
                Err(ExcludePatternError::PathSeparator(pattern)) => Some(pattern),
            }
        })
    }

    /// Resolves `roots` (`in:`) starting from the local base `base` (#1400). A pure function — it
    /// does no I/O.
    ///
    /// If `roots` is empty, the result is the single element `base` itself. Each element is
    /// interpreted in this order:
    /// 1. If it contains `://`, [`RootError::NotLocal`] (URLs of the cloud and the like are handled
    ///    separately by the infrastructure layer).
    /// 2. If it is only a drive letter plus a colon (`D:`), the root of that drive (`D:\`).
    /// 3. An absolute path (`C:\...` / UNC `\\server\share\...`) is used as it is.
    /// 4. Anything else (relative, root-relative) is resolved relative to `base`.
    ///
    /// If the resolved result is not an absolute path of a drive (`C:\`) or of UNC
    /// (`\\server\share`), [`RootError::NotLocal`]. A drive-relative path (`D:foo`, which is
    /// decided by the working folder of D: that the process holds) and a head such as
    /// `\\?\Volume{…}` can be mapped neither to a step of the "Location" column nor to the identity
    /// of a starting point.
    ///
    /// Separators are aligned to `\`, `.` / `..` are normalized lexically, and then duplicates and
    /// containment are removed by a component-wise prefix match that ignores case. **It does not
    /// depend on direction** — if a starting point written later is a parent of one already kept
    /// (`in:a\sub;a`), the one kept is removed and the parent is added (this prevents the scan of
    /// the parent from picking up what is below the child again and the same row from appearing
    /// twice). The order is the input order of the starting points that remain.
    pub fn resolve_local_roots(&self, base: &Path) -> Result<Vec<PathBuf>, RootError> {
        if self.roots.is_empty() {
            return Ok(vec![base.to_path_buf()]);
        }
        let mut resolved: Vec<PathBuf> = Vec::new();
        for raw in &self.roots {
            if raw.contains("://") {
                return Err(RootError::NotLocal(raw.clone()));
            }
            let element = raw.replace('/', "\\");
            let path = if is_drive_only(&element) {
                PathBuf::from(format!("{element}\\"))
            } else {
                let candidate = Path::new(&element);
                if candidate.is_absolute() {
                    candidate.to_path_buf()
                } else {
                    base.join(&element)
                }
            };
            let path = normalize_lexically(&path);
            if !is_drive_or_unc_absolute(&path) {
                return Err(RootError::NotLocal(raw.clone()));
            }
            resolved.push(path);
        }
        let mut result: Vec<PathBuf> = Vec::new();
        for candidate in resolved {
            if result
                .iter()
                .any(|kept| path_contains_or_equal(kept, &candidate))
            {
                continue;
            }
            result.retain(|kept| !path_contains_or_equal(&candidate, kept));
            result.push(candidate);
        }
        Ok(result)
    }
}

/// Whether `path` is an absolute path of a drive (`C:\…`) or of UNC (`\\server\share\…`).
fn is_drive_or_unc_absolute(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return false;
    };
    matches!(
        prefix.kind(),
        Prefix::Disk(_) | Prefix::VerbatimDisk(_) | Prefix::UNC(..) | Prefix::VerbatimUNC(..)
    ) && path.is_absolute()
}

/// The reason [`SearchQuery::resolve_local_roots`] fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootError {
    /// A starting point that cannot be resolved on a local base (a URL of the cloud and the like).
    NotLocal(String),
}

/// Whether `element` is only a drive letter plus a colon (`D:`).
fn is_drive_only(element: &str) -> bool {
    let bytes = element.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Normalizes lexically by removing `.` and having `..` remove the preceding ordinary component
/// (`Normal`) (it does not go beyond a Prefix / RootDir).
fn normalize_lexically(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.last(), Some(Component::Normal(_))) {
                    out.pop();
                } else {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    out.into_iter().collect()
}

/// Whether `ancestor` is the same as `other` or an ancestor of `other` (a component-wise prefix
/// match, ignoring case). The code that builds the prefix of the "Location" of a starting point
/// (`search_filesystem::local_root_prefix`) uses the same comparison — if the comparison rules
/// diverged, a starting point judged here to be the same would be treated by that side as "outside
/// the base".
pub fn path_contains_or_equal(ancestor: &Path, other: &Path) -> bool {
    let a: Vec<String> = ancestor
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    let b: Vec<String> = other
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    b.len() >= a.len() && a.iter().zip(b.iter()).all(|(x, y)| x == y)
}

/// Splits the value of `in:` (`src;D:\data`) at `;` into a sequence of non-empty elements with
/// surrounding whitespace removed (#1400). If none remain, an empty `Vec` (= no condition).
/// Shared with the URL query side (`parser`).
pub fn parse_root_group(value: &str) -> Vec<String> {
    value
        .split(';')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Interprets the value of `tag:` (`作業中,あとで読む`) as an OR group (#1319).
///
/// Surrounding whitespace is dropped and empty elements are discarded. If none remain, `None`
/// (treated as no condition) — pushing an empty group would mean "matches no tag", and a mere
/// typo of `tag:` would give 0 results.
/// Shared with the URL query side (`parser`).
pub fn parse_tag_group(value: &str) -> Option<Vec<String>> {
    let names: Vec<String> = value
        .split(TAG_OR_SEPARATOR)
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .collect();
    (!names.is_empty()).then_some(names)
}

/// A preprocessed matcher (built with [`SearchQuery::matcher`]).
pub struct SearchMatcher<'a> {
    query: &'a SearchQuery,
    /// The matcher for the name (#2217). If `None`, the name is not used to filter (term is empty
    /// or only whitespace).
    name: Option<NameMatcher>,
    modified_since: Option<SystemTime>,
    /// [`SearchQuery::modified_before`] resolved to an absolute time (#1356).
    modified_before: Option<SystemTime>,
    /// The content search term, already lowercased (empty means no content condition).
    content_lower: String,
    /// The matcher for the metadata conditions (#2572). `None` if there is no condition.
    metadata: Option<MetadataMatcher>,
}

impl SearchMatcher<'_> {
    /// Whether the item satisfies the **metadata conditions** (name, kind, modification time,
    /// size, attributes).
    ///
    /// The content condition (content) is not decided here. It needs reading the contents (I/O),
    /// and this matcher has no underlying FS, so content matching is done separately by the
    /// infrastructure layer using the search term that [`Self::content_needle`] returns.
    pub fn matches(&self, item: &FileItem) -> bool {
        // If there is no name condition, the name is not looked at. The lowercase allocation runs
        // for every item, so it is saved here when the instant filter (`ItemCondition` builds this
        // with a condition whose term is empty) passes every item at each keystroke (#1356).
        if let Some(name) = &self.name {
            let lower = item.name.to_lowercase();
            if !name.matches(&item.name, &lower) {
                return false;
            }
        }
        if let Some(filter) = &self.query.file_type
            && !filter.matches(item)
        {
            return false;
        }
        if let Some(since) = self.modified_since {
            // An item whose modification time cannot be obtained cannot be confirmed to satisfy
            // the condition, so it is excluded.
            if item.last_modified.is_none_or(|m| m < since) {
                return false;
            }
        }
        if let Some(before) = self.modified_before {
            // It falls the same way as `after:`: an item whose modification time cannot be obtained
            // cannot be confirmed to satisfy it, so it is excluded.
            if item.last_modified.is_none_or(|m| m >= before) {
                return false;
            }
        }
        if let Some(size) = &self.query.size {
            // `size` is not the capacity of a folder, so a folder never matches.
            if item.is_dir() || !size.matches(item.size) {
                return false;
            }
        }
        if !self.query.attributes.is_empty() {
            // Outer AND, inner OR (the same convention as `tag:`). A file system with no
            // attributes has 0, so it never matches.
            let ok = self.query.attributes.iter().all(|group| {
                let mask = group.iter().fold(0u32, |acc, a| acc | a.bit());
                item.attributes & mask != 0
            });
            if !ok {
                return false;
            }
        }
        true
    }

    /// If a content condition is specified, returns the search term, already lowercased (#800).
    /// After an item passes [`Self::matches`], the caller (infrastructure) scans the file content
    /// with this term and applies the content condition as an additional AND. If `None`, the
    /// content is not used to filter.
    pub fn content_needle(&self) -> Option<&str> {
        if self.content_lower.is_empty() {
            None
        } else {
            Some(&self.content_lower)
        }
    }

    /// The matcher for the metadata conditions (#2572). `None` if there is no condition.
    ///
    /// [`matches`](Self::matches) does not decide them. Reading the values (getting properties
    /// such as EXIF and tags) involves I/O, so, as with [`content_needle`](Self::content_needle),
    /// its role goes only as far as handing over the condition. The caller applies
    /// [`MetadataMatcher::matches`] to the values it has read.
    pub fn metadata(&self) -> Option<&MetadataMatcher> {
        self.metadata.as_ref()
    }

    /// Whether the "effectively empty folders only" condition is specified (#941).
    ///
    /// If true, the caller (infrastructure) scans what is below in post-order to find the
    /// effectively empty folders, makes only those the candidates, and applies the conditions of
    /// [`Self::matches`] as an additional AND.
    pub fn empty_folders_only(&self) -> bool {
        self.query.empty_folders
    }

    /// The tag condition (#1319). The outer level is AND and the inner level is OR. If empty, no
    /// filtering.
    ///
    /// [`matches`](Self::matches) does not decide it. Matching an item → an assignment needs the
    /// assignment table and the rule that derives an identity key from an item (the single source
    /// in `item_location`), and neither is in the domain. As with
    /// [`content_needle`](Self::content_needle), its role goes only as far as handing over the
    /// condition.
    pub fn required_tags(&self) -> &[Vec<String>] {
        &self.query.tags
    }
}

/// Interprets the value of `empty`. Only `folders` (case-insensitive) is regarded as having a
/// condition, and everything else (an unknown value, empty) is treated as no condition. Shared
/// with the URL query side (`parser`).
pub fn parse_empty(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case(EMPTY_VALUE_FOLDERS)
}

/// Interprets `YYYY-MM-DD`. `None` (treated as no condition) for an invalid notation and for a
/// date outside [`DATE_RANGE`]. Every `after:` / `before:` date is read here, from the Omnibar
/// and from a URL, which keeps the precondition of [`start_of_day_in`].
pub fn parse_date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.trim(), DATE_FORMAT)
        .ok()
        .filter(|date| DATE_RANGE.contains(date))
}

/// Writes a date as `YYYY-MM-DD`. [`parse_date`] turns it back into the original date.
pub fn format_date(date: NaiveDate) -> String {
    date.format(DATE_FORMAT).to_string()
}

/// Resolves a date to the absolute time at which that day starts in `tz` (#2994). Production
/// passes `Local`; `None` only for a date chrono cannot represent.
///
/// **The caller keeps `date` within the dates a `SystemTime` holds**: the conversion panics
/// outside (#3430). `after:` / `before:` do it in [`parse_date`], and `taken:` with its own
/// narrower range of years.
///
/// - 00:00 exists once → that instant.
/// - 00:00 occurs twice (a DST switch turns the clock back over midnight) → the earlier one.
/// - 00:00 is skipped (a DST switch jumps the clock over midnight, as in Chile, Cuba or Lebanon) →
///   the switch instant itself: the first instant whose local date is `date`, so the boundary
///   stays inside the requested day. It is searched for rather than computed as "00:00 on the
///   offset in force before the switch", because the gap need not start at exactly 00:00 —
///   Windows records Chile's switch at 23:59:59.999, and a gap that opened at 23:30 would put that
///   computed instant 30 minutes into the day.
///
/// Before #2994 a skipped midnight gave `None`, which the callers read as "no condition"
/// (`after:` / `before:` let every item through) or "unresolvable period" (`taken:` matched
/// nothing). The development machine (JST) has no DST, so the zone is a parameter and the tests
/// pass one that skips midnight.
pub(super) fn start_of_day_in<Tz: TimeZone>(tz: &Tz, date: NaiveDate) -> Option<SystemTime> {
    let midnight = date.and_time(NaiveTime::MIN);
    match tz.from_local_datetime(&midnight) {
        LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => Some(SystemTime::from(dt)),
        LocalResult::None => {
            // 00:00 on the offset in force a day earlier lies after the switch (the clock jumped
            // past it), so its local date is already `date`; a day before that it is not. The
            // local date only moves forward across a forward switch, so bisect between the two
            // (about 47 steps down to a nanosecond, once per query).
            let day_before = midnight.checked_sub_signed(TimeDelta::days(1))?;
            let before = tz.from_local_datetime(&day_before).earliest()?;
            let offset = TimeDelta::seconds(i64::from(before.offset().fix().local_minus_utc()));
            let mut hi = midnight.checked_sub_signed(offset)?;
            let mut lo = hi.checked_sub_signed(TimeDelta::days(1))?;
            let local_date = |utc: &NaiveDateTime| tz.from_utc_datetime(utc).date_naive();
            if local_date(&hi) != date || local_date(&lo) >= date {
                return None;
            }
            while hi - lo > TimeDelta::nanoseconds(1) {
                let mid = lo + (hi - lo) / 2;
                if local_date(&mid) >= date {
                    hi = mid;
                } else {
                    lo = mid;
                }
            }
            Some(SystemTime::from(tz.from_utc_datetime(&hi)))
        }
    }
}

/// A time zone for verification whose DST switches move the clock over midnight (#2994).
///
/// The development machine (JST) has no DST, so `Local` never passes through these branches; the
/// date conditions take the zone as a type parameter and the tests plug this one in. It imitates
/// Chile (standard UTC-4, DST UTC-3) and has only the switches of 2026:
///
/// - Back: 2026-04-05 04:00 UTC (local 01:00 → 00:00). **00:00 to 01:00 occurs twice.**
/// - Forward: 2026-09-06 03:30 UTC (local 2026-09-05 23:30 → 2026-09-06 00:30). **23:30 to 00:30
///   does not exist.** The gap opens before midnight on purpose: a resolution that takes "00:00 on
///   the old offset" lands 30 minutes after the switch, and only an off-midnight gap shows it.
#[cfg(test)]
pub(super) mod midnight_dst_zone {
    use chrono::{FixedOffset, MappedLocalTime, NaiveDate, NaiveDateTime, TimeZone, Timelike, Utc};
    use std::time::SystemTime;

    #[derive(Clone, Copy, Debug)]
    pub struct MidnightDstZone;

    fn standard() -> FixedOffset {
        FixedOffset::east_opt(-4 * 3600).expect("standard offset")
    }

    fn daylight() -> FixedOffset {
        FixedOffset::east_opt(-3 * 3600).expect("daylight offset")
    }

    fn naive(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(y, mo, d)
            .and_then(|date| date.and_hms_opt(h, mi, 0))
            .expect("boundary")
    }

    /// An instant given in UTC.
    pub fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> SystemTime {
        SystemTime::from(Utc.from_utc_datetime(&naive(y, mo, d, h, mi)))
    }

    /// The local wall clock of an instant in this zone, as `(date, hour, minute)`.
    pub fn wall(t: SystemTime) -> (NaiveDate, u32, u32) {
        let dt = chrono::DateTime::<Utc>::from(t).with_timezone(&MidnightDstZone);
        (dt.date_naive(), dt.hour(), dt.minute())
    }

    impl TimeZone for MidnightDstZone {
        type Offset = FixedOffset;

        fn from_offset(_offset: &FixedOffset) -> Self {
            MidnightDstZone
        }

        fn offset_from_local_date(&self, _local: &NaiveDate) -> MappedLocalTime<FixedOffset> {
            // The date-only API is not used.
            MappedLocalTime::Single(standard())
        }

        fn offset_from_local_datetime(
            &self,
            local: &NaiveDateTime,
        ) -> MappedLocalTime<FixedOffset> {
            if *local < naive(2026, 4, 5, 0, 0) {
                MappedLocalTime::Single(daylight())
            } else if *local < naive(2026, 4, 5, 1, 0) {
                MappedLocalTime::Ambiguous(daylight(), standard())
            } else if *local < naive(2026, 9, 5, 23, 30) {
                MappedLocalTime::Single(standard())
            } else if *local < naive(2026, 9, 6, 0, 30) {
                MappedLocalTime::None
            } else {
                MappedLocalTime::Single(daylight())
            }
        }

        fn offset_from_utc_date(&self, _utc: &NaiveDate) -> FixedOffset {
            standard()
        }

        fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> FixedOffset {
            if *utc >= naive(2026, 4, 5, 4, 0) && *utc < naive(2026, 9, 6, 3, 30) {
                standard()
            } else {
                daylight()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::midnight_dst_zone::{MidnightDstZone, utc, wall};
    use super::*;
    use crate::domain::file_system::FileType;
    use chrono::FixedOffset;
    use std::path::PathBuf;
    use std::time::Duration;

    // ===== Start of day under DST (#2994) =====

    /// A day whose 00:00 is skipped starts at the switch instant — the first instant whose local
    /// date is that day. Fails if the resolution returns `None` (the pre-#2994 behaviour) or lands
    /// on another instant (taking "00:00 on the old offset" gives 04:00 UTC, 30 minutes late).
    #[test]
    fn start_of_day_on_a_skipped_midnight_is_the_switch_instant() {
        let start = start_of_day_in(&MidnightDstZone, date("2026-09-06")).expect("resolved");
        assert_eq!(start, utc(2026, 9, 6, 3, 30));
        assert_eq!(
            wall(start),
            (date("2026-09-06"), 0, 30),
            "the clock reads 00:30"
        );
        assert_eq!(
            wall(start - Duration::from_secs(1)).0,
            date("2026-09-05"),
            "one second earlier is still the previous day"
        );
    }

    /// A day whose 00:00 occurs twice starts at the earlier one.
    #[test]
    fn start_of_day_on_a_repeated_midnight_is_the_earliest() {
        let start = start_of_day_in(&MidnightDstZone, date("2026-04-05")).expect("resolved");
        assert_eq!(
            start,
            utc(2026, 4, 5, 3, 0),
            "00:00 on the daylight offset (UTC-3)"
        );
        assert_eq!(wall(start - Duration::from_secs(1)).0, date("2026-04-04"));
    }

    /// `after:` / `before:` on a day whose 00:00 is skipped still filter, with the boundary at the
    /// switch instant. Fails if the condition is dropped (every item passes).
    #[test]
    fn after_and_before_still_filter_on_a_skipped_midnight() {
        let switch = utc(2026, 9, 6, 3, 30);
        let just_before = switch - Duration::from_secs(1);
        let a_week_earlier = utc(2026, 8, 30, 12, 0);

        let q = SearchQuery {
            modified_since: Some(date("2026-09-06")),
            ..Default::default()
        };
        let m = q.matcher_in(&MidnightDstZone);
        assert!(m.matches(&modified(file("a.txt"), switch)));
        assert!(!m.matches(&modified(file("b.txt"), just_before)));
        assert!(!m.matches(&modified(file("c.txt"), a_week_earlier)));

        let q = SearchQuery {
            modified_before: Some(date("2026-09-06")),
            ..Default::default()
        };
        let m = q.matcher_in(&MidnightDstZone);
        assert!(m.matches(&modified(file("a.txt"), just_before)));
        assert!(!m.matches(&modified(file("b.txt"), switch)));
    }

    fn file(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\work\{name}")),
            FileType::File,
            0,
            None,
            0,
        )
    }

    fn dir(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\work\{name}")),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn modified(mut item: FileItem, at: SystemTime) -> FileItem {
        item.last_modified = Some(at);
        item
    }

    fn sized(mut item: FileItem, size: u64) -> FileItem {
        item.size = size;
        item
    }

    fn with_attrs(mut item: FileItem, bits: u32) -> FileItem {
        item.attributes = bits;
        item
    }

    fn date(s: &str) -> NaiveDate {
        parse_date(s).expect("test date")
    }

    // ===== Kind filter =====

    #[test]
    fn type_filter_parses_group_before_extension() {
        assert_eq!(
            TypeFilter::parse("image"),
            Some(TypeFilter::Group(FileTypeGroup::Image))
        );
        assert_eq!(
            TypeFilter::parse("pdf"),
            Some(TypeFilter::Extension("pdf".into()))
        );
    }

    #[test]
    fn type_filter_normalizes_dot_and_case() {
        // Both `.PDF` and `pdf` fall to the same condition (as_value writes it back to the
        // canonical notation).
        assert_eq!(
            TypeFilter::parse(".PDF"),
            Some(TypeFilter::Extension("pdf".into()))
        );
        assert_eq!(
            TypeFilter::parse("IMAGE"),
            Some(TypeFilter::Group(FileTypeGroup::Image))
        );
    }

    #[test]
    fn type_filter_parses_empty_as_no_condition() {
        assert_eq!(TypeFilter::parse(""), None);
        assert_eq!(TypeFilter::parse("  "), None);
        assert_eq!(TypeFilter::parse("."), None);
    }

    #[test]
    fn type_group_matches_by_extension_table() {
        let f = TypeFilter::Group(FileTypeGroup::Image);
        assert!(f.matches(&file("photo.JPG")));
        assert!(f.matches(&file("icon.png")));
        assert!(!f.matches(&file("notes.txt")));
        assert!(!f.matches(&file("noext")));
    }

    #[test]
    fn type_group_folder_and_file_match_by_item_kind() {
        let folder = TypeFilter::Group(FileTypeGroup::Folder);
        assert!(folder.matches(&dir("photos")));
        assert!(!folder.matches(&file("photo.jpg")));

        let plain = TypeFilter::Group(FileTypeGroup::File);
        assert!(plain.matches(&file("photo.jpg")));
        assert!(!plain.matches(&dir("photos")));
    }

    #[test]
    fn type_group_never_matches_a_directory_named_like_a_file() {
        // A folder whose name has an extension (for example `assets.img`) is not included in a
        // content group.
        let f = TypeFilter::Group(FileTypeGroup::Image);
        assert!(!f.matches(&dir("shots.png")));
    }

    #[test]
    fn type_extension_matches_exact_extension_only() {
        let f = TypeFilter::Extension("zip".into());
        assert!(f.matches(&file("archive.zip")));
        assert!(!f.matches(&file("archive.zipx")));
        assert!(!f.matches(&file("archive.7z")));
    }

    #[test]
    fn archive_group_and_zip_extension_are_distinct_conditions() {
        // `type=archive` is a group and `type=zip` is an extension. The two coexist as separate
        // conditions.
        assert!(TypeFilter::parse("archive").unwrap().matches(&file("a.7z")));
        assert!(!TypeFilter::parse("zip").unwrap().matches(&file("a.7z")));
    }

    #[test]
    fn type_filter_reads_the_extension_from_the_display_name() {
        // For Google Drive / Box, `path` is an opaque ID, `gdrive://{id}` / `box://{id}`, with no
        // extension. If the extension were taken from `path`, `type=` would match no ordinary
        // file at all on these file systems (PR#1285 review P2).
        let flat = |name: &str, path: &str| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(path),
                FileType::File,
                0,
                None,
                0,
            )
        };
        let gdrive = flat("report.pdf", "gdrive://1a2B3c4D5e");
        let boxed = flat("report.pdf", "box://1234567890");
        for item in [&gdrive, &boxed] {
            assert!(TypeFilter::parse("pdf").unwrap().matches(item));
            assert!(TypeFilter::parse("document").unwrap().matches(item));
        }
        // A `.` that happens to be in an ID is not misread as an extension.
        let misleading = flat("README", "gdrive://abc.pdf");
        assert!(!TypeFilter::parse("pdf").unwrap().matches(&misleading));
    }

    // ===== Size filter (size, #1356) =====

    #[test]
    fn size_parses_operators_units_and_ranges() {
        assert_eq!(
            SizeFilter::parse(">10MB"),
            Some(SizeFilter::Greater(10 * 1024 * 1024))
        );
        assert_eq!(SizeFilter::parse("<=1.5kb"), Some(SizeFilter::AtMost(1536)));
        assert_eq!(
            SizeFilter::parse("1MB..100MB"),
            Some(SizeFilter::Between(1024 * 1024, 100 * 1024 * 1024))
        );
        assert_eq!(SizeFilter::parse("0"), Some(SizeFilter::Exact(0)));
        // Whitespace around the value and between the operator and the number / unit is allowed.
        // It is also case-insensitive.
        assert_eq!(
            SizeFilter::parse("  >= 1 gb  "),
            Some(SizeFilter::AtLeast(1024 * 1024 * 1024))
        );
    }

    #[test]
    fn size_rejects_garbage_and_inverted_ranges() {
        for s in ["abc", ">", "10MB..1MB", "-1"] {
            assert_eq!(SizeFilter::parse(s), None, "should reject {s:?}");
        }
    }

    #[test]
    fn size_value_round_trips_through_as_value() {
        for f in [
            SizeFilter::Exact(0),
            SizeFilter::Exact(1536),
            SizeFilter::Greater(10 * 1024 * 1024),
            SizeFilter::AtMost(1536),
            SizeFilter::AtLeast(1024 * 1024 * 1024),
            SizeFilter::Between(1024 * 1024, 100 * 1024 * 1024),
        ] {
            assert_eq!(SizeFilter::parse(&f.as_value()), Some(f), "{f:?}");
        }
        assert_eq!(SizeFilter::Greater(1572864).as_value(), ">1536KB");
    }

    #[test]
    fn size_never_matches_directories() {
        let q = SearchQuery {
            size: Some(SizeFilter::Exact(0)),
            ..Default::default()
        };
        let m = q.matcher();
        assert!(!m.matches(&sized(dir("empty_dir"), 0)));
        assert!(m.matches(&sized(file("empty.txt"), 0)));
    }

    // ===== Matching =====

    #[test]
    fn matcher_term_is_case_insensitive_substring() {
        let q = SearchQuery::new("REP");
        let m = q.matcher();
        assert!(m.matches(&file("Report.txt")));
        assert!(!m.matches(&file("notes.txt")));
    }

    /// A search term containing `*` / `?` is a whole match of a mask (#2217). If it stayed a
    /// partial match, `*.docx` would give 0 results (`*` cannot be placed in a name), and the
    /// exclusion of `a.docx.bak` would not work either.
    #[test]
    fn matcher_wildcard_term_matches_whole_name() {
        let q = SearchQuery::new("*.DOCX");
        let m = q.matcher();
        assert!(m.matches(&file("Report.docx")));
        assert!(m.matches(&file(".docx")));
        assert!(!m.matches(&file("Report.docx.bak")));
        assert!(!m.matches(&file("docx")));

        let q = SearchQuery::new("re?ort.txt");
        let m = q.matcher();
        assert!(m.matches(&file("report.txt")));
        assert!(!m.matches(&file("reeport.txt")));
        assert!(!m.matches(&file("my_report.txt")));

        // A character set takes effect only for a mask (the convention of `NameMatcher`: square
        // brackets alone do not switch to it).
        let q = SearchQuery::new("img[0-9]*.png");
        let m = q.matcher();
        assert!(m.matches(&file("img3_final.png")));
        assert!(!m.matches(&file("imgx.png")));
        let q = SearchQuery::new("[2024]");
        assert!(q.matcher().matches(&file("x[2024]report.txt")));
    }

    /// A `;` separator is OR (read the same way as the instant filter).
    #[test]
    fn matcher_semicolon_ors_masks() {
        let q = SearchQuery::new("*.jpg;*.png");
        let m = q.matcher();
        assert!(m.matches(&file("photo.jpg")));
        assert!(m.matches(&file("photo.PNG")));
        assert!(!m.matches(&file("photo.gif")));
        // If it is not a mask, `;` is the character itself (`a;b` is a valid name on Windows).
        let q = SearchQuery::new("a;b");
        let m = q.matcher();
        assert!(m.matches(&file("xa;b.txt")));
        assert!(!m.matches(&file("a.txt")));
    }

    /// A search term of only whitespace means no name condition (it falls the same way as
    /// `NameMatcher::parse`).
    #[test]
    fn matcher_blank_term_does_not_filter_by_name() {
        let q = SearchQuery {
            term: "  ".into(),
            file_type: Some(TypeFilter::Group(FileTypeGroup::Image)),
            ..Default::default()
        };
        let m = q.matcher();
        assert!(m.matches(&file("anything.png")));
        assert!(!m.matches(&file("anything.txt")));
        assert!(SearchQuery::new("  ").is_empty());
    }

    // ===== server_search_needle =====

    /// A mask is not sent to the server (#2217) — how `*` / `?` are read in a free-text search is
    /// not in the specification, and the OR of `;` cannot be folded into one term. It falls to the
    /// scan with `None`, and the name is narrowed by the later-stage matcher.
    /// If there is a content term, that is sent (the same even when the name is a mask).
    #[test]
    fn server_search_needle_keeps_mask_terms_off_the_server() {
        assert_eq!(
            SearchQuery::new("report").server_search_needle(),
            Some("report")
        );
        assert_eq!(SearchQuery::new("*.docx").server_search_needle(), None);
        assert_eq!(SearchQuery::new("re?ort").server_search_needle(), None);
        assert_eq!(
            SearchQuery::new("[2024]").server_search_needle(),
            Some("[2024]")
        );
        // A term of only whitespace is not a name condition (the same test as `is_empty`).
        // Surrounding whitespace is dropped before sending, as the later-stage matcher does
        // (sending the original term would produce candidates that the later stage cannot
        // recover).
        assert_eq!(SearchQuery::new("  ").server_search_needle(), None);
        assert_eq!(
            SearchQuery::new(" report ").server_search_needle(),
            Some("report")
        );
        assert_eq!(
            SearchQuery::parse_omnibar_text("*.docx content:budget").server_search_needle(),
            Some("budget")
        );
        assert_eq!(SearchQuery::default().server_search_needle(), None);
    }

    /// A regular-expression term is not sent to the server for the same reason (#1444) — `m/^r/`
    /// is read only as a literal both by a free-text search and by the Everything index, and takes
    /// effect exactly only in the later stage of the scan route.
    #[test]
    fn server_search_needle_keeps_regex_terms_off_the_server() {
        assert_eq!(SearchQuery::new("m/^r/").server_search_needle(), None);
    }

    #[test]
    fn matcher_empty_term_matches_any_name() {
        let q = SearchQuery {
            file_type: Some(TypeFilter::Group(FileTypeGroup::Image)),
            ..Default::default()
        };
        let m = q.matcher();
        assert!(m.matches(&file("anything.png")));
        assert!(!m.matches(&file("anything.txt")));
    }

    #[test]
    fn matcher_requires_all_conditions() {
        let q = SearchQuery {
            term: "report".into(),
            file_type: Some(TypeFilter::Group(FileTypeGroup::Image)),
            ..Default::default()
        };
        let m = q.matcher();
        assert!(m.matches(&file("report.png")));
        // The name matches but the kind is different
        assert!(!m.matches(&file("report.txt")));
        // The kind matches but the name is different
        assert!(!m.matches(&file("holiday.png")));
    }

    #[test]
    fn matcher_modified_since_includes_the_boundary_day() {
        let since = date("2026-01-01");
        let start = start_of_day_in(&Local, since).expect("local midnight");
        let q = SearchQuery {
            modified_since: Some(since),
            ..Default::default()
        };
        let m = q.matcher();
        // Exactly 00:00 of that day is included (on or after = the boundary is included)
        assert!(m.matches(&modified(file("a.txt"), start)));
        assert!(m.matches(&modified(file("b.txt"), start + Duration::from_secs(1))));
        assert!(!m.matches(&modified(file("c.txt"), start - Duration::from_secs(1))));
    }

    #[test]
    fn matcher_modified_since_excludes_items_without_timestamp() {
        // An item whose modification time cannot be obtained cannot be confirmed to satisfy the
        // condition, so it is excluded.
        let q = SearchQuery {
            modified_since: Some(date("2026-01-01")),
            ..Default::default()
        };
        assert!(!q.matcher().matches(&file("unknown.txt")));
    }

    // ===== Modification time before (#1356) =====

    #[test]
    fn before_excludes_that_day_and_unknown_mtime() {
        let before = date("2026-01-02");
        let day_start = start_of_day_in(&Local, before).expect("local midnight");
        let q = SearchQuery {
            modified_before: Some(before),
            ..Default::default()
        };
        let m = q.matcher();
        // 23:59 of the day before that day is included (earlier than it).
        assert!(m.matches(&modified(
            file("a.txt"),
            day_start - Duration::from_secs(60)
        )));
        // Exactly 00:00 of that day is not included (the boundary day is excluded).
        assert!(!m.matches(&modified(file("b.txt"), day_start)));
        // An item whose modification time cannot be obtained cannot be confirmed to satisfy the
        // condition, so it is excluded.
        assert!(!m.matches(&file("unknown.txt")));
    }

    #[test]
    fn after_and_before_form_a_range() {
        let q = SearchQuery {
            modified_since: Some(date("2026-01-01")),
            modified_before: Some(date("2026-02-01")),
            ..Default::default()
        };
        let m = q.matcher();
        let jan_15 = start_of_day_in(&Local, date("2026-01-15")).expect("local midnight");
        assert!(m.matches(&modified(file("in_range.txt"), jan_15)));
        let before_range = start_of_day_in(&Local, date("2025-12-31")).expect("local midnight");
        assert!(!m.matches(&modified(file("too_old.txt"), before_range)));
        let after_range = start_of_day_in(&Local, date("2026-02-01")).expect("local midnight");
        assert!(!m.matches(&modified(file("too_new.txt"), after_range)));
    }

    // ===== Attribute filter (attr, #1356) =====

    #[test]
    fn attr_groups_are_or_inside_and_between() {
        // `attr:hidden,system attr:readonly`
        let q = SearchQuery {
            attributes: vec![
                vec![FileAttribute::Hidden, FileAttribute::System],
                vec![FileAttribute::ReadOnly],
            ],
            ..Default::default()
        };
        let m = q.matcher();
        const HIDDEN: u32 = 0x2;
        const READONLY: u32 = 0x1;
        assert!(m.matches(&with_attrs(file("a.txt"), HIDDEN | READONLY)));
        assert!(!m.matches(&with_attrs(file("b.txt"), HIDDEN)));
        assert!(!m.matches(&with_attrs(file("c.txt"), READONLY)));
        assert!(!m.matches(&with_attrs(file("d.txt"), 0)));
    }

    #[test]
    fn attr_ignores_unknown_values_and_empty_groups() {
        assert_eq!(parse_attr_group("foo"), None);
        assert_eq!(
            parse_attr_group("foo,hidden"),
            Some(vec![FileAttribute::Hidden])
        );
    }

    // ===== Omnibar token grammar =====

    #[test]
    fn omnibar_text_parses_term_and_filters() {
        let q = SearchQuery::parse_omnibar_text("report type:image after:2026-01-01");
        assert_eq!(
            q,
            SearchQuery {
                term: "report".into(),
                file_type: Some(TypeFilter::Group(FileTypeGroup::Image)),
                modified_since: Some(date("2026-01-01")),
                ..Default::default()
            }
        );
    }

    #[test]
    fn omnibar_text_joins_remaining_words_as_term() {
        let q = SearchQuery::parse_omnibar_text("  annual   report  type:pdf ");
        assert_eq!(q.term, "annual report");
        assert_eq!(q.file_type, Some(TypeFilter::Extension("pdf".into())));
    }

    #[test]
    fn omnibar_text_accepts_filters_in_any_position() {
        let q = SearchQuery::parse_omnibar_text("type:folder work");
        assert_eq!(q.term, "work");
        assert_eq!(q.file_type, Some(TypeFilter::Group(FileTypeGroup::Folder)));
    }

    #[test]
    fn omnibar_text_accepts_modified_since_as_alias_of_after() {
        let q = SearchQuery::parse_omnibar_text("modified_since:2026-03-04");
        assert_eq!(q.modified_since, Some(date("2026-03-04")));
    }

    #[test]
    fn omnibar_text_keeps_unknown_keys_in_term() {
        // A token with an unknown key, such as `C:\work` or a URL, stays as part of the search
        // term.
        let q = SearchQuery::parse_omnibar_text(r"C:\work http://example.com");
        assert_eq!(q.term, r"C:\work http://example.com");
        assert!(q.file_type.is_none());
    }

    #[test]
    fn omnibar_text_ignores_invalid_filter_values() {
        // A known key but an invalid value: the token is consumed, and the condition stays
        // unspecified.
        let q = SearchQuery::parse_omnibar_text("report after:tomorrow");
        assert_eq!(q.term, "report");
        assert_eq!(q.modified_since, None);
    }

    // ===== Content search (content, #800) =====

    #[test]
    fn omnibar_text_parses_content_token() {
        let q = SearchQuery::parse_omnibar_text("report type:rs content:VirtualPath");
        assert_eq!(q.term, "report");
        assert_eq!(q.file_type, Some(TypeFilter::Extension("rs".into())));
        assert_eq!(q.content, "VirtualPath");
    }

    #[test]
    fn omnibar_text_content_is_a_single_token() {
        // The content term is one whitespace-delimited token (the same constraint as
        // type:/after:). The rest becomes the term.
        let q = SearchQuery::parse_omnibar_text("content:hello world");
        assert_eq!(q.content, "hello");
        assert_eq!(q.term, "world");
    }

    #[test]
    fn omnibar_text_empty_content_is_no_condition() {
        // `content:` alone (an empty value) is treated as no condition.
        let q = SearchQuery::parse_omnibar_text("content:");
        assert!(q.content.is_empty());
        assert!(q.is_empty());
    }

    #[test]
    fn content_needle_lowercases_and_reports_presence() {
        // The matcher lowercases the content term and exposes it. None if empty.
        let q = SearchQuery {
            content: "VirtualPath".into(),
            ..Default::default()
        };
        assert_eq!(q.matcher().content_needle(), Some("virtualpath"));
        assert_eq!(SearchQuery::default().matcher().content_needle(), None);
    }

    #[test]
    fn content_condition_makes_query_non_empty() {
        // A content condition alone is also a scan target (is_empty does not cut it short).
        assert!(
            !SearchQuery {
                content: "foo".into(),
                ..Default::default()
            }
            .is_empty()
        );
    }

    // ===== Empty-folder search (empty, #941) =====

    #[test]
    fn omnibar_text_parses_empty_folders_token() {
        let q = SearchQuery::parse_omnibar_text("tmp empty:folders");
        assert_eq!(q.term, "tmp");
        assert!(q.empty_folders);
    }

    #[test]
    fn omnibar_text_empty_key_accepts_only_folders_value() {
        // A known key whose value is not `folders` means no condition (the token is consumed and
        // does not remain in the term).
        for text in ["empty:files", "empty:", "empty:1"] {
            let q = SearchQuery::parse_omnibar_text(text);
            assert!(!q.empty_folders, "should reject {text:?}");
            assert_eq!(q.term, "", "token should be consumed for {text:?}");
        }
        // The value is case-insensitive.
        assert!(SearchQuery::parse_omnibar_text("empty:Folders").empty_folders);
    }

    #[test]
    fn empty_folders_condition_makes_query_non_empty() {
        // An empty-folder condition alone is also a scan target (is_empty does not cut it short).
        let q = SearchQuery {
            empty_folders: true,
            ..Default::default()
        };
        assert!(!q.is_empty());
        assert!(q.matcher().empty_folders_only());
        assert!(!SearchQuery::default().matcher().empty_folders_only());
    }

    #[test]
    fn empty_folders_does_not_change_metadata_matching() {
        // Deciding emptiness is the infrastructure layer's job, and the matcher looks only at the
        // name, the kind and the modification time.
        // With `empty:folders` alone, both folders and files pass through (the narrowing is done
        // by the scan side).
        let q = SearchQuery {
            empty_folders: true,
            ..Default::default()
        };
        let m = q.matcher();
        assert!(m.matches(&dir("anything")));
        assert!(m.matches(&file("anything.txt")));
    }

    #[test]
    fn omnibar_text_roundtrips() {
        for text in [
            "report",
            "type:image",
            "after:2026-01-01",
            "report type:pdf after:2026-01-01",
            "annual report type:folder",
            "content:VirtualPath",
            "report type:rs content:TODO",
            "report type:rs after:2026-01-01 content:VirtualPath",
            "empty:folders",
            "tmp after:2026-01-01 empty:folders",
            "tag:作業中",
            "tag:作業中,あとで読む",
            "report tag:作業中 tag:重要",
            "report type:pdf tag:作業中,あとで読む",
        ] {
            let q = SearchQuery::parse_omnibar_text(text);
            assert_eq!(q.to_omnibar_text(), text, "round-trip failed for {text:?}");
            assert_eq!(SearchQuery::parse_omnibar_text(&q.to_omnibar_text()), q);
        }
    }

    #[test]
    fn omnibar_text_round_trips_size_before_attr() {
        let text = "report type:pdf after:2026-01-01 before:2026-02-01 size:>10MB attr:hidden,system attr:readonly";
        let q = SearchQuery::parse_omnibar_text(text);
        let back = q.to_omnibar_text();
        assert_eq!(back, text, "round-trip failed for {text:?}");
        // It comes back with the notation `size:>10MB` as it is (it is not rounded to the largest
        // evenly dividing unit and turned into a different notation).
        assert!(back.contains("size:>10MB"), "{back:?}");
        assert_eq!(SearchQuery::parse_omnibar_text(&back), q);
    }

    // ===== Tag filter (#1319) =====

    /// Comma-separated is **OR**, and stacking tokens is **AND** (the same convention as GitHub's
    /// `label:`).
    #[test]
    fn omnibar_text_parses_tag_tokens_as_and_of_ors() {
        let q = SearchQuery::parse_omnibar_text("報告 tag:作業中,あとで読む tag:重要");
        assert_eq!(q.term, "報告");
        assert_eq!(
            q.tags,
            vec![
                vec!["作業中".to_string(), "あとで読む".to_string()],
                vec!["重要".to_string()],
            ]
        );
    }

    /// An empty value (`tag:`) or separators only (`tag:,`) is treated as no condition. Pushing an
    /// empty group would mean "matches no tag" = a mere typo gives 0 results.
    #[test]
    fn an_empty_tag_token_is_no_condition() {
        for text in ["tag:", "tag:,", "tag: ,  ,"] {
            let q = SearchQuery::parse_omnibar_text(text);
            assert!(q.tags.is_empty(), "{text:?}");
        }
        // Whitespace around a name is dropped.
        assert_eq!(
            SearchQuery::parse_omnibar_text("tag:作業中,,重要").tags,
            vec![vec!["作業中".to_string(), "重要".to_string()]]
        );
    }

    /// A search with only a tag condition also counts as "has a condition". Treating it as empty
    /// would cut the scan itself short.
    #[test]
    fn a_tag_condition_makes_the_query_non_empty() {
        let q = SearchQuery::parse_omnibar_text("tag:作業中");
        assert!(!q.is_empty());
        // The matcher's role goes only as far as handing over the condition (the decision is made
        // by infrastructure).
        assert_eq!(q.matcher().required_tags(), q.tags.as_slice());
    }

    #[test]
    fn omnibar_text_of_empty_query_is_empty() {
        assert_eq!(SearchQuery::default().to_omnibar_text(), "");
        assert!(SearchQuery::parse_omnibar_text("   ").is_empty());
    }

    // ===== is_empty =====

    #[test]
    fn is_empty_only_when_no_condition_is_set() {
        assert!(SearchQuery::default().is_empty());
        assert!(!SearchQuery::new("a").is_empty());
        assert!(
            !SearchQuery {
                file_type: Some(TypeFilter::Group(FileTypeGroup::Image)),
                ..Default::default()
            }
            .is_empty()
        );
        assert!(
            !SearchQuery {
                modified_since: Some(date("2026-01-01")),
                ..Default::default()
            }
            .is_empty()
        );
        assert!(
            !SearchQuery {
                content: "foo".into(),
                ..Default::default()
            }
            .is_empty()
        );
        assert!(
            !SearchQuery {
                empty_folders: true,
                ..Default::default()
            }
            .is_empty()
        );
    }

    #[test]
    fn is_empty_sees_the_new_conditions() {
        assert!(
            !SearchQuery {
                modified_before: Some(date("2026-01-01")),
                ..Default::default()
            }
            .is_empty()
        );
        assert!(
            !SearchQuery {
                size: Some(SizeFilter::Exact(0)),
                ..Default::default()
            }
            .is_empty()
        );
        assert!(
            !SearchQuery {
                attributes: vec![vec![FileAttribute::Hidden]],
                ..Default::default()
            }
            .is_empty()
        );
    }

    #[test]
    fn flatten_counts_as_a_condition() {
        assert!(
            !SearchQuery {
                flatten: true,
                ..Default::default()
            }
            .is_empty()
        );
    }

    #[test]
    fn is_flatten_only_when_flatten_is_the_sole_condition() {
        assert!(
            SearchQuery {
                flatten: true,
                ..Default::default()
            }
            .is_flatten_only()
        );
    }

    #[test]
    fn is_flatten_only_false_when_other_conditions_are_present() {
        assert!(
            !SearchQuery {
                flatten: true,
                term: "a".into(),
                ..Default::default()
            }
            .is_flatten_only()
        );
    }

    #[test]
    fn is_flatten_only_false_when_flatten_is_off() {
        assert!(!SearchQuery::default().is_flatten_only());
        assert!(!SearchQuery::new("a").is_flatten_only());
    }

    // ===== Dates =====

    #[test]
    fn date_roundtrips() {
        assert_eq!(format_date(date("2026-01-01")), "2026-01-01");
        assert_eq!(parse_date("2026-12-31"), Some(date("2026-12-31")));
        // A year of five digits is written with its sign, and needs it to be read (#3430).
        assert_eq!(format_date(date("+30827-12-31")), "+30827-12-31");
        assert_eq!(parse_date("30827-12-31"), None);
    }

    /// Only dates whose start a `SystemTime` holds in every time zone are readable (#3430). The
    /// first and the last one resolve to an instant at both extremes of the UTC offset; the day
    /// beyond either, where building the `SystemTime` can panic, is unreadable — and so is the
    /// two-digit year of `26-12-20` (the year 26).
    #[test]
    fn parse_date_accepts_only_dates_a_system_time_holds() {
        for s in ["1601-01-02", "1601-12-31", "9999-12-31", "+30828-09-13"] {
            assert!(start_of_day_in(&Local, date(s)).is_some(), "{s}");
            for hours in [-12, 0, 14] {
                let tz = FixedOffset::east_opt(hours * 3600).unwrap();
                assert!(start_of_day_in(&tz, date(s)).is_some(), "{s} at {hours}");
            }
        }
        for s in [
            "1601-01-01",
            "1500-01-01",
            "202-01-01",
            "26-12-20",
            "0-01-01",
            "-0001-01-01",
            "+30828-09-14",
            "+40000-01-01",
            "+262142-12-31",
        ] {
            assert_eq!(parse_date(s), None, "{s}");
        }
    }

    /// A date in the first or the last year keeps its meaning (PR #3447 review): dropped, a saved
    /// tag rule `*.jpg before:1601-12-31` would tag every JPEG.
    #[test]
    fn a_condition_in_a_boundary_year_still_filters() {
        let modern = modified(file("photo.jpg"), utc(2026, 1, 1, 0, 0));
        for (text, matches) in [
            ("*.jpg before:1601-12-31", false),
            ("*.jpg after:1601-12-31", true),
            ("*.jpg before:+30828-01-01", true),
            ("*.jpg after:+30828-01-01", false),
        ] {
            let q = SearchQuery::parse_omnibar_text(text);
            assert_eq!(q.matcher().matches(&modern), matches, "{text}");
            assert_eq!(q.to_omnibar_text(), text);
        }
    }

    /// Such a date is treated like `after:tomorrow` (#3430): no condition for a filter, which
    /// used to panic when it built the matcher, and an unreadable token for the operations that
    /// refuse one before they move or mark files.
    #[test]
    fn an_out_of_range_date_is_no_condition_and_is_reported() {
        for token in [
            "after:26-12-20",
            "before:26-12-20",
            "modified_since:1500-01-01",
            "modified_before:1500-01-01",
            "after:+40000-01-01",
            "before:+40000-01-01",
        ] {
            let q = SearchQuery::parse_omnibar_text(token);
            assert!(q.matcher().matches(&file("undated.txt")), "{token}");
            assert!(q.is_empty(), "{token}");
            assert_eq!(
                SearchQuery::unreadable_condition_tokens(token),
                vec![token],
                "{token}"
            );
        }
    }

    /// Returns, with the input's spelling as it is, only the tokens that have a known key and an
    /// unreadable value (#1451). Readable tokens, unknown keys, `content:` and the like are not
    /// returned.
    #[test]
    fn unreadable_condition_tokens_lists_known_keys_with_bad_values() {
        assert_eq!(
            SearchQuery::unreadable_condition_tokens(
                "*.log after:tomorrow size:big type: attr:hidden,bogus Before:2026-13-01 empty:bogus content: tag:,"
            ),
            vec![
                "after:tomorrow",
                "size:big",
                "type:",
                "attr:hidden,bogus",
                "Before:2026-13-01",
                "empty:bogus",
                "content:",
                "tag:,"
            ]
        );
        assert!(
            SearchQuery::unreadable_condition_tokens(
                r"*.jpg after:2026-01-01 before:2026-02-01 size:>=1MB type:image attr:hidden,system content:x empty:folders tag:a,b C:\work"
            )
            .is_empty()
        );
    }

    // ===== Multiple folder roots (in) / exclude pattern (exclude, #1400) =====

    #[test]
    fn in_and_exclude_round_trip_through_omnibar_text() {
        let text = r"report in:src;D:\data exclude:node_modules/;*.tmp";
        let q = SearchQuery::parse_omnibar_text(text);
        assert_eq!(q.term, "report");
        assert_eq!(q.roots, vec!["src".to_string(), r"D:\data".to_string()]);
        assert_eq!(q.exclude, "node_modules/;*.tmp");
        assert_eq!(q.to_omnibar_text(), text);
        assert_eq!(SearchQuery::parse_omnibar_text(&q.to_omnibar_text()), q);
    }

    #[test]
    fn repeated_in_and_exclude_tokens_union() {
        let q = SearchQuery::parse_omnibar_text("in:a in:b exclude:x exclude:y/");
        assert_eq!(q.roots, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(q.exclude, "x;y/");
        let patterns = q.exclude_patterns().expect("exclude patterns");
        assert!(patterns.excludes("x", false));
        assert!(patterns.excludes("y", true));
        assert!(!patterns.excludes("y", false));
    }

    #[test]
    fn in_and_exclude_alone_leave_the_query_empty() {
        assert!(SearchQuery::parse_omnibar_text("in:a exclude:b").is_empty());
    }

    #[test]
    fn unreadable_condition_tokens_lists_bad_in_and_exclude() {
        assert_eq!(
            SearchQuery::unreadable_condition_tokens("exclude:a/b in: in:; in:a exclude:*.tmp"),
            vec!["exclude:a/b", "in:", "in:;"]
        );
    }

    #[test]
    fn unreadable_exclude_value_is_no_condition() {
        let q = SearchQuery::parse_omnibar_text("x exclude:a/b");
        assert!(q.exclude.is_empty());
    }

    #[test]
    fn unreadable_exclude_pattern_names_the_path_separator_pattern() {
        assert_eq!(
            SearchQuery::unreadable_exclude_pattern("x exclude:ok;a/b"),
            Some("a/b".to_string())
        );
        assert_eq!(
            SearchQuery::unreadable_exclude_pattern("x exclude:ok"),
            None
        );
        assert_eq!(SearchQuery::unreadable_exclude_pattern("x"), None);
    }

    #[test]
    fn resolve_local_roots_defaults_to_base_when_no_in_token() {
        let base = Path::new(r"C:\work");
        assert_eq!(
            SearchQuery::default().resolve_local_roots(base),
            Ok(vec![base.to_path_buf()])
        );
    }

    #[test]
    fn resolve_local_roots_joins_relative_elements_to_base() {
        let base = Path::new(r"C:\work");
        let q = SearchQuery::parse_omnibar_text("in:src");
        assert_eq!(
            q.resolve_local_roots(base),
            Ok(vec![PathBuf::from(r"C:\work\src")])
        );
    }

    #[test]
    fn resolve_local_roots_treats_a_bare_drive_letter_as_its_root() {
        let base = Path::new(r"C:\work");
        let q = SearchQuery::parse_omnibar_text("in:D:");
        assert_eq!(q.resolve_local_roots(base), Ok(vec![PathBuf::from(r"D:\")]));
    }

    #[test]
    fn resolve_local_roots_normalizes_dot_dot() {
        let base = Path::new(r"C:\work\project");
        let q = SearchQuery::parse_omnibar_text(r"in:..\other");
        assert_eq!(
            q.resolve_local_roots(base),
            Ok(vec![PathBuf::from(r"C:\work\other")])
        );
    }

    #[test]
    fn resolve_local_roots_drops_roots_contained_in_an_earlier_one() {
        let base = Path::new(r"C:\work");
        let q = SearchQuery::parse_omnibar_text(r"in:a;a\sub");
        assert_eq!(
            q.resolve_local_roots(base),
            Ok(vec![PathBuf::from(r"C:\work\a")])
        );
    }

    /// Removing overlaps does not depend on direction (self-review high). If a starting point
    /// written later is the parent, the child kept earlier is removed — if it were kept, the scan
    /// of the parent would pick up what is below the child again and the same row would appear
    /// twice.
    #[test]
    fn resolve_local_roots_drops_an_earlier_root_contained_in_a_later_one() {
        let base = Path::new(r"C:\work");
        let q = SearchQuery::parse_omnibar_text(r"in:b;a\sub;a\sub\deep;a");
        assert_eq!(
            q.resolve_local_roots(base),
            Ok(vec![
                PathBuf::from(r"C:\work\b"),
                PathBuf::from(r"C:\work\a")
            ])
        );
        let q = SearchQuery::parse_omnibar_text(r"in:sub;.");
        assert_eq!(
            q.resolve_local_roots(base),
            Ok(vec![PathBuf::from(r"C:\work")])
        );
    }

    /// A drive-relative path (`D:foo`) and a head other than a drive or UNC (`\\?\Volume{…}`) are
    /// not made starting points. The former has a destination that changes with the working folder
    /// the process holds, and the latter cannot be mapped to a step of the "Location" column.
    #[test]
    fn resolve_local_roots_rejects_drive_relative_and_volume_paths() {
        let base = Path::new(r"C:\work");
        for raw in [
            r"D:foo",
            r"\\?\Volume{0b1c2d3e-0000-0000-0000-000000000000}\data",
        ] {
            let q = SearchQuery {
                roots: vec![raw.to_string()],
                ..Default::default()
            };
            assert_eq!(
                q.resolve_local_roots(base),
                Err(RootError::NotLocal(raw.to_string())),
                "{raw}"
            );
        }
    }

    #[test]
    fn resolve_local_roots_drops_case_insensitive_duplicates() {
        let base = Path::new(r"C:\work");
        let q = SearchQuery::parse_omnibar_text(r"in:A;a");
        assert_eq!(
            q.resolve_local_roots(base),
            Ok(vec![PathBuf::from(r"C:\work\A")])
        );
    }

    #[test]
    fn resolve_local_roots_rejects_non_local_urls() {
        let base = Path::new(r"C:\work");
        let q = SearchQuery::parse_omnibar_text("in:gdrive://x");
        assert_eq!(
            q.resolve_local_roots(base),
            Err(RootError::NotLocal("gdrive://x".to_string()))
        );
    }

    #[test]
    fn resolve_local_roots_keeps_absolute_paths_as_is() {
        let base = Path::new(r"C:\work");
        let q = SearchQuery::parse_omnibar_text(r"in:D:\data");
        assert_eq!(
            q.resolve_local_roots(base),
            Ok(vec![PathBuf::from(r"D:\data")])
        );
        let q = SearchQuery::parse_omnibar_text(r"in:\\server\share\folder");
        assert_eq!(
            q.resolve_local_roots(base),
            Ok(vec![PathBuf::from(r"\\server\share\folder")])
        );
    }

    #[test]
    fn parse_date_rejects_invalid_forms() {
        for s in [
            "",
            "2026",
            "2026-13-01",
            "2026/01/01",
            "01-01-2026",
            "today",
        ] {
            assert_eq!(parse_date(s), None, "should reject {s:?}");
        }
    }

    // ===== Metadata conditions (#2572) =====

    const METADATA_TEXT: &str = "width:>1920 height:<=1080 pages:5..10 taken:2023..2024-06 title:alpha artist:歌手 album:best";

    #[test]
    fn metadata_tokens_roundtrip_omnibar_and_url() {
        let q = SearchQuery::parse_omnibar_text(METADATA_TEXT);
        assert_eq!(
            q.metadata.present_keys(),
            vec![
                "width", "height", "pages", "taken", "title", "artist", "album"
            ]
        );
        assert_eq!(q.to_omnibar_text(), METADATA_TEXT);
        assert_eq!(SearchQuery::parse_omnibar_text(&q.to_omnibar_text()), q);

        // The round trip through a `search://` URL (the key names are the same as the Omnibar).
        let path = crate::domain::virtual_path::VirtualPath::Search {
            base: Box::new(crate::domain::virtual_path::VirtualPath::Physical(
                PathBuf::from(r"C:\work"),
            )),
            query: Box::new(q.clone()),
        };
        let url = path.to_canonical_url();
        assert!(
            url.contains("&width=%3E1920&height=%3C%3D1080&pages=5..10"),
            "{url}"
        );
        assert_eq!(
            crate::domain::virtual_path::VirtualPath::from_string(&url),
            path
        );
    }

    /// A text value on the URL side with surrounding whitespace (`title=%20foo%20`) becomes the
    /// same condition as `foo`. Whitespace only means no condition (an unreadable value).
    #[test]
    fn metadata_text_value_is_trimmed_from_url() {
        use crate::domain::virtual_path::VirtualPath;
        let q = SearchQuery::parse_omnibar_text("title:foo");
        let path = VirtualPath::Search {
            base: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work"))),
            query: Box::new(q.clone()),
        };
        let url = path.to_canonical_url();
        assert!(url.contains("&title=foo"), "{url}");
        let padded = url.replace("&title=foo", "&title=%20foo%20");
        let VirtualPath::Search { query, .. } = VirtualPath::from_string(&padded) else {
            panic!("cannot be read as search://: {padded}");
        };
        assert_eq!(query.metadata.title.as_deref(), Some("foo"));
        assert_eq!(query.to_omnibar_text(), "title:foo");
        assert_eq!(MetadataConditions::unreadable("title", "  "), Some(true));
        assert_eq!(
            MetadataConditions::unreadable("title", " foo "),
            Some(false)
        );
    }

    #[test]
    fn metadata_only_query_is_not_empty() {
        for text in ["width:>1", "taken:2024", "title:a"] {
            assert!(!SearchQuery::parse_omnibar_text(text).is_empty(), "{text}");
        }
        assert!(SearchQuery::parse_omnibar_text("width:big").is_empty());
        assert!(
            SearchQuery::parse_omnibar_text("width:>1")
                .matcher()
                .metadata()
                .is_some()
        );
        assert!(SearchQuery::new("a").matcher().metadata().is_none());
    }

    #[test]
    fn unreadable_metadata_values_are_reported() {
        assert_eq!(
            SearchQuery::unreadable_condition_tokens(
                "width:big taken:2024-13 artist: width:>1 pages:5..1 title:x"
            ),
            vec!["width:big", "taken:2024-13", "artist:", "pages:5..1"]
        );
    }

    #[test]
    fn metadata_tokens_do_not_leak_into_term() {
        let q = SearchQuery::parse_omnibar_text("report width:>1");
        assert_eq!(q.term, "report");
        // A duplicate is last-wins.
        let q = SearchQuery::parse_omnibar_text("width:>1 width:<5");
        assert_eq!(
            q.metadata.width,
            crate::domain::virtual_path::CountFilter::parse("<5")
        );
    }
}
