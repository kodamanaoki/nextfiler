//! The headless core of bulk rename (#934, parent #43 P0).
//!
//! It has no dialog, preview or F2 entry point, and provides everything up to rule application,
//! computing new and old names, detecting name collisions, sequential execution of multiple
//! renames, and building the inverse-operation list for bulk undo, all completed within unit tests.
//! The UI wiring (turning it into `OperationRecord::BatchRename` and pushing it onto the undo
//! stack, and so on) is done by #935, which owns the entry points (F2 multi-selection and the
//! dialog), reusing the products of this module.
//!
//! Design policy:
//! - [`RenameRule`] is a pure transformation of "(the target part of) the input name + index -> new
//!   name". The replacement family switches between fixed string, wildcard and regular expression
//!   with [`build_replace_rule`] (#936), padding existing numbers is [`PadNumbers`] (#937), and
//!   case is [`ConvertCase`] (#938). The counter is the `{counter}` token (#1386;
//!   [`crate::application::rename_tokens`]), which can be written in both the name template and the
//!   replacement string.
//! - What the dialog uses is [`ComposedRule`] (#1386), which applies these together in a fixed
//!   order (name template -> replacement -> padding -> case). Each stage does nothing by default,
//!   so only the stages that were touched take effect.
//! - [`build_plan`] is a pure function that does not touch the FS directly and has only the
//!   existence check injected as a closure.
//! - [`apply_plan`] renames only the items without collisions, in order, and accumulates the
//!   succeeded ones into the inverse-operation list. On partial failure it does not roll back
//!   automatically, leaving the succeeded part so that it can be undone manually all at once
//!   (following #544).

use crate::application::rename_tokens::{
    CounterDefaults, ItemContext, RenameTemplate, TemplateError, TokenLookup, TokenUnavailable,
    ValueEscape,
};
use crate::domain::FileSystem;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_name::split_stem_ext;
use crate::domain::file_system::{ByteProgressScope, NameEquivalence, ProgressInfo};
use crate::domain::wildcard::wildcard_to_regex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// An abstraction of the transformation that computes a new file name from the input file name (and
/// the index).
///
/// `index` is the 0-based order within the batch. It is unused in fixed-string replacement, but it
/// is accepted from the start because the later counter assignment (#937) and the like use it. An
/// implementation receives the string of the target range (the name part cut out by
/// [`ExtensionScope`], or the whole) and returns the transformed string of the same range.
/// Re-joining the extension is done by the caller ([`build_plan`]), so an implementation only needs
/// to look at the string it is given.
pub trait RenameRule: Send + Sync {
    /// Computes the new name without metadata. For a rule containing a token (#2573), when the
    /// value cannot be looked up it returns `input` as is (the behavior of a rule without tokens
    /// does not change).
    fn apply(&self, input: &str, index: usize) -> String;

    /// Computes the new name while expanding tokens (#2573 / #1370). If a value cannot be looked up
    /// it returns the reason, and [`build_plan`] makes the item `Pending` / `MissingValue`. The
    /// default implementation is [`Self::apply`].
    fn apply_with(
        &self,
        input: &str,
        index: usize,
        _meta: &TokenLookup<'_>,
    ) -> Result<String, TokenUnavailable> {
        Ok(self.apply(input, index))
    }

    /// Whether the rule contains a token that needs a background read (metadata, dates). False for
    /// `{parent}` / `{grandparent}` alone (they can be built from the path, so they do not wait for
    /// a read, #1370).
    fn needs_scan(&self) -> bool {
        false
    }

    /// Whether the rule contains a token that needs the FS dates (`{created}` / `{modified}`)
    /// (#1370). The background read calls `fs.get_item` only when this is true (on cloud and
    /// connection-type FSs it costs a round trip per item).
    fn needs_fs_times(&self) -> bool {
        false
    }
}

/// MVP implementation: replace all of a fixed string (case-sensitive). If `search` is empty, no
/// transformation.
pub struct FixedStringReplace {
    pub search: String,
    pub replace: String,
}

impl FixedStringReplace {
    pub fn new(search: impl Into<String>, replace: impl Into<String>) -> Self {
        Self {
            search: search.into(),
            replace: replace.into(),
        }
    }
}

impl RenameRule for FixedStringReplace {
    fn apply(&self, input: &str, _index: usize) -> String {
        if self.search.is_empty() {
            return input.to_string();
        }
        input.replace(&self.search, &self.replace)
    }
}

/// How to interpret the search string (#936).
///
/// All three modes share the point that they "search the string of the target range (the name part
/// cut out by [`ExtensionScope`], or the whole) and replace", and only the way the pattern is read
/// differs.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SearchMode {
    /// A fixed string. Replaces all occurrences of the search string as a literal (the conventional
    /// behavior).
    #[default]
    Fixed,
    /// A wildcard. Interprets `*` (zero or more characters), `?` (any one character) and `[...]` (a
    /// character set), and decides by a **whole match of the target range**. How the pattern is
    /// read is concentrated in [`crate::domain::wildcard`] and is the same as the file mask of the
    /// instant filter (#859). A `*` / `?` on the replacement side corresponds to a `*` / `?` on
    /// the search side in order of appearance and is replaced by the actual matched string (the
    /// same feel as DOS's `ren *.txt *.bak`). A name that does not match is left untransformed (=
    /// "no change" in the preview).
    Wildcard,
    /// A regular expression. The syntax of the `regex` crate. Capture references `$1` / `${name}`
    /// can be used on the replacement side. If an identifier character follows `$1`, it is read as
    /// a named reference (`$1_x` is "the group named `1_x`"), so write `${1}_x` when a delimiter is
    /// needed.
    Regex,
}

/// The full set of inputs of a search-and-replace rule. It corresponds one to one to the input
/// fields of the UI (dialog).
#[derive(Clone, Debug, Default)]
pub struct ReplaceSpec {
    pub mode: SearchMode,
    pub search: String,
    pub replace: String,
    /// Case-insensitive. Applies to all modes.
    pub case_insensitive: bool,
    /// The omitted-value default of `{counter}` in the replacement string (#1386).
    pub counter: CounterDefaults,
}

/// Indicates that the rule could not be built because the pattern is invalid. `message` is a
/// one-line message intended to be shown to the user as is (used for the error display at the
/// preview stage and for suppressing execution).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternError {
    pub message: String,
}

impl From<TemplateError> for PatternError {
    /// A template parse error of the replacement string (#2573). The i18n of the wording is the
    /// presentation side's job.
    fn from(err: TemplateError) -> Self {
        PatternError {
            message: err.to_string(),
        }
    }
}

/// Extracts the one line to show the user from the description of a `regex::Error`.
///
/// A syntax error of `regex` is
/// ```text
/// regex parse error:
///     a(
///     ^
/// error: unclosed group
/// ```
/// multi-line like this, and only the last `error: ` line states the cause concisely. The whole
/// text does not fit in the one-line label of the dialog, so that line (or, if there is none, the
/// whole collapsed into one line) is taken.
fn concise_regex_error(err: &regex::Error) -> String {
    let text = err.to_string();
    if let Some(line) = text
        .lines()
        .rev()
        .find_map(|l| l.trim_start().strip_prefix("error: "))
    {
        return line.to_string();
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// How to interpret the replacement string.
///
/// Both are templates that may contain metadata tokens (#2573), and the token values are expanded
/// per item. The values that go into `Expand` have `$` escaped to `$$`, so a value does not become
/// a capture reference.
enum Replacement {
    /// Insert as is (`$` is also literal). For fixed-string mode.
    Literal(RenameTemplate),
    /// Expands `$1` / `${name}`. Used in regular expression mode, and in wildcard mode where the
    /// `*` / `?` of the literal parts have already been converted to `${n}`.
    Expand(RenameTemplate),
}

/// A replace-all rule by regular expression. Wildcard mode also rides on this implementation after
/// conversion.
struct RegexReplace {
    re: regex::Regex,
    replacement: Replacement,
}

impl RenameRule for RegexReplace {
    fn apply(&self, input: &str, index: usize) -> String {
        self.apply_with(input, index, &TokenLookup::EMPTY)
            .unwrap_or_else(|_| input.to_string())
    }

    fn apply_with(
        &self,
        input: &str,
        _index: usize,
        meta: &TokenLookup<'_>,
    ) -> Result<String, TokenUnavailable> {
        // An item that does not match does not use the replacement string, so tokens are not looked
        // up either. If they were, an item without a value would be displayed as "no value
        // (skipped)" instead of "no change".
        if !self.re.is_match(input) {
            return Ok(input.to_string());
        }
        Ok(match &self.replacement {
            Replacement::Literal(t) => {
                let s = t.expand(meta, ValueEscape::None)?;
                self.re.replace_all(input, regex::NoExpand(&s)).into_owned()
            }
            Replacement::Expand(t) => {
                let s = t.expand(meta, ValueEscape::Dollar)?;
                self.re.replace_all(input, s.as_str()).into_owned()
            }
        })
    }

    fn needs_scan(&self) -> bool {
        match &self.replacement {
            Replacement::Literal(t) | Replacement::Expand(t) => t.needs_scan(),
        }
    }

    fn needs_fs_times(&self) -> bool {
        match &self.replacement {
            Replacement::Literal(t) | Replacement::Expand(t) => t.needs_fs_times(),
        }
    }
}

/// A rule that changes nothing. Used when the search string is empty (common to all modes).
struct IdentityRule;

impl RenameRule for IdentityRule {
    fn apply(&self, input: &str, _index: usize) -> String {
        input.to_string()
    }
}

/// Converts the (literal parts of the) wildcard replacement string into an expansion string that
/// refers to the captures built by [`wildcard_to_regex`].
///
/// - `$` is escaped to `$$` (the user's `$` is a literal; capture references are written with `*` /
///   `?`).
/// - `*` / `?` are assigned to `${1}`, `${2}`, ... in order of appearance. Those beyond the number
///   of wildcards on the search side (`groups`) have nothing to refer to, so the character itself
///   is left as a literal.
///
/// `used` is the number of wildcards already assigned, passed in from outside so that the counter
/// is shared among the multiple literal parts separated by metadata tokens (#2573).
fn wildcard_text_to_expand(replacement: &str, groups: usize, used: &mut usize) -> String {
    let mut out = String::new();
    for c in replacement.chars() {
        match c {
            '$' => out.push_str("$$"),
            '*' | '?' if *used < groups => {
                *used += 1;
                out.push_str(&format!("${{{used}}}"));
            }
            other => out.push(other),
        }
    }
    out
}

/// Parses the replacement string as a template according to the mode (#2573). In regular expression
/// mode `${name}` is kept as a capture reference, and references such as `$1` are normalized into a
/// form with clear delimiters ([`RenameTemplate::parse_regex_replacement`]).
///
/// The shared point so that [`build_replace_rule`] and callers that want to pick up format errors
/// by kind (the dialog) parse by the same rule.
pub fn parse_replacement(mode: SearchMode, replace: &str) -> Result<RenameTemplate, TemplateError> {
    match mode {
        SearchMode::Regex => RenameTemplate::parse_regex_replacement(replace),
        SearchMode::Fixed | SearchMode::Wildcard => RenameTemplate::parse(replace),
    }
}

/// Builds a search-and-replace rule from [`ReplaceSpec`] (#936).
///
/// When the search string is empty, nothing is transformed in all modes (following the behavior of
/// the conventional fixed-string replacement, so that an empty field in the middle of typing does
/// not break names). Only the combination of fixed string and case-sensitive uses
/// [`FixedStringReplace`] as is, without going through the regular expression engine.
///
/// An invalid regular expression returns `Err`. The caller (the preview UI) displays it and
/// suppresses execution.
pub fn build_replace_rule(spec: &ReplaceSpec) -> Result<Box<dyn RenameRule>, PatternError> {
    if spec.search.is_empty() {
        return Ok(Box::new(IdentityRule));
    }
    let template = parse_replacement(spec.mode, &spec.replace)
        .map_err(PatternError::from)?
        .with_counter_defaults(spec.counter);
    // A replacement string without tokens means the same as the string before parsing, so the
    // conventional optimization is used.
    if spec.mode == SearchMode::Fixed && !spec.case_insensitive && !template.has_tokens() {
        return Ok(Box::new(FixedStringReplace::new(
            spec.search.as_str(),
            spec.replace.as_str(),
        )));
    }

    let (pattern, replacement) = match spec.mode {
        SearchMode::Fixed => (regex::escape(&spec.search), Replacement::Literal(template)),
        SearchMode::Wildcard => {
            let (pattern, groups) = wildcard_to_regex(&spec.search);
            // Convert only the literal parts from `*` / `?` to `${n}` (the counter is shared by all
            // parts). Of a token value, only `$` is escaped at expansion, and `*` / `?` are not
            // converted.
            let mut used = 0usize;
            let converted =
                template.map_text(|text| wildcard_text_to_expand(text, groups, &mut used));
            (pattern, Replacement::Expand(converted))
        }
        SearchMode::Regex => (spec.search.clone(), Replacement::Expand(template)),
    };

    let re = regex::RegexBuilder::new(&pattern)
        .case_insensitive(spec.case_insensitive)
        .build()
        .map_err(|e| PatternError {
            message: concise_regex_error(&e),
        })?;
    Ok(Box::new(RegexReplace { re, replacement }))
}

/// The default of the name template (#1386). The original name as it is; changes nothing.
pub const DEFAULT_NAME_TEMPLATE: &str = "{name}";

/// The width of padding (#1386).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PadWidth {
    /// Match the maximum digit count of the names entering padding (after going through the name
    /// template and replacement).
    Auto,
    /// The specified digit count.
    Fixed(usize),
}

/// The specification of the padding stage (#1386).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PadSpec {
    pub target: NumberTarget,
    pub width: PadWidth,
}

/// The full set of inputs of [`ComposedRule`] (#1386). It corresponds one to one to each stage of
/// the dialog.
#[derive(Clone, Debug)]
pub struct ComposeSpec {
    /// The name template. If empty it is the same as [`DEFAULT_NAME_TEMPLATE`] (changes nothing) --
    /// so that all items do not become invalid names the moment the field is emptied in the middle
    /// of typing.
    pub template: String,
    pub replace: ReplaceSpec,
    /// The omitted-value default of `{counter}`. Takes effect in both the name template and the
    /// replacement string.
    pub counter: CounterDefaults,
    /// If `None`, no padding.
    pub pad: Option<PadSpec>,
    /// If `None`, case is not changed.
    pub case: Option<CaseMode>,
}

impl Default for ComposeSpec {
    fn default() -> Self {
        Self {
            template: DEFAULT_NAME_TEMPLATE.to_string(),
            replace: ReplaceSpec::default(),
            counter: CounterDefaults::default(),
            pad: None,
            case: None,
        }
    }
}

/// The reason [`ComposedRule::build`] could not build. The i18n of the wording is the presentation
/// side's job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComposeError {
    /// The format of a token in the name template or replacement string is invalid.
    Template(TemplateError),
    /// The search pattern is invalid (one line of the `regex` description).
    Pattern(String),
}

/// A rule that applies name template -> replacement -> padding -> case together in this order
/// (#1386).
///
/// The order is the same as Total Commander's Multi-Rename Tool and Directory Opus's Advanced
/// Rename: the replacement sees the result of the name template, and the padding sees the result of
/// the replacement. Each stage does nothing by default ([`ComposeSpec::default`]), so using only
/// one stage gives the same result as the conventional exclusive operation.
///
/// `{name}` / `{counter}` are looked up not from the item that [`build_plan`] passes but from the
/// `input` / `index` this rule received. The input of a stage is the output of the previous stage,
/// so `{name}` in the replacement string also points at the **original name**.
pub struct ComposedRule {
    /// If `None`, changes nothing (the same as [`DEFAULT_NAME_TEMPLATE`]).
    template: Option<RenameTemplate>,
    replace: Box<dyn RenameRule>,
    pad: Option<PadNumbers>,
    case: Option<ConvertCase>,
}

impl ComposedRule {
    /// Builds the rule from `spec`.
    ///
    /// The width of padding "auto" cannot be decided without looking at the names of the whole
    /// batch, so here the name template and replacement are applied to every item of `items`, and
    /// the width is settled by the maximum digit count of the result ([`RenameRule::apply`] can
    /// only look at one item at a time). Items with no value or being read are excluded from the
    /// width calculation. `lookup` and `scope` must be the same as those passed to [`build_plan`].
    pub fn build<'m>(
        spec: &ComposeSpec,
        items: &[(PathBuf, String)],
        scope: ExtensionScope,
        lookup: &dyn Fn(usize) -> TokenLookup<'m>,
    ) -> Result<Self, ComposeError> {
        let template = if spec.template.is_empty() || spec.template == DEFAULT_NAME_TEMPLATE {
            None
        } else {
            Some(
                RenameTemplate::parse(&spec.template)
                    .map_err(ComposeError::Template)?
                    .with_counter_defaults(spec.counter),
            )
        };
        // A format error of the replacement string is parsed first and picked up so that it does
        // not mix with the Err of `build_replace_rule` (a regular expression syntax error). When
        // the search string is empty the replacement does nothing, so the format is not looked at
        // either.
        if !spec.replace.search.is_empty() {
            parse_replacement(spec.replace.mode, &spec.replace.replace)
                .map_err(ComposeError::Template)?;
        }
        let replace = build_replace_rule(&ReplaceSpec {
            counter: spec.counter,
            ..spec.replace.clone()
        })
        .map_err(|e| ComposeError::Pattern(e.message))?;
        let mut rule = Self {
            template,
            replace,
            pad: None,
            case: spec.case.map(|mode| ConvertCase { mode }),
        };
        rule.pad = spec.pad.map(|pad| PadNumbers {
            target: pad.target,
            width: match pad.width {
                PadWidth::Fixed(width) => width,
                PadWidth::Auto => rule.auto_pad_width(items, scope, lookup, pad.target),
            },
        });
        Ok(rule)
    }

    /// Applies the stages before padding (name template, replacement) to all items and returns the
    /// maximum digit count of the result. `self.pad` and `self.case` may already be in effect at
    /// the time of the call -- only the earlier stages are applied.
    fn auto_pad_width<'m>(
        &self,
        items: &[(PathBuf, String)],
        scope: ExtensionScope,
        lookup: &dyn Fn(usize) -> TokenLookup<'m>,
        target: NumberTarget,
    ) -> usize {
        let names: Vec<String> = items
            .iter()
            .enumerate()
            .filter_map(|(i, (_, name))| {
                let meta = item_lookup(lookup(i), name, scope, i);
                self.before_pad(scoped_part(name, scope), i, &meta).ok()
            })
            .collect();
        // It is already a name cut out in the target range, so the extension is not removed again.
        auto_pad_width(
            names.iter().map(String::as_str),
            ExtensionScope::FullName,
            target,
        )
    }

    /// Applies only the name template and the replacement.
    fn before_pad(
        &self,
        input: &str,
        index: usize,
        meta: &TokenLookup<'_>,
    ) -> Result<String, TokenUnavailable> {
        // `{name}` / `{counter}` are looked up from the name and order this rule received. Only the
        // extension exists solely in the item that [`build_plan`] passes (`input` may already have
        // had its extension removed).
        let meta = meta.with_item(ItemContext {
            original: input,
            ext: meta.item.map_or("", |item| item.ext),
            index,
        });
        let named = match &self.template {
            Some(template) => template.expand(&meta, ValueEscape::None)?,
            None => input.to_string(),
        };
        self.replace.apply_with(&named, index, &meta)
    }
}

impl RenameRule for ComposedRule {
    fn apply(&self, input: &str, index: usize) -> String {
        self.apply_with(input, index, &TokenLookup::EMPTY)
            .unwrap_or_else(|_| input.to_string())
    }

    fn apply_with(
        &self,
        input: &str,
        index: usize,
        meta: &TokenLookup<'_>,
    ) -> Result<String, TokenUnavailable> {
        let mut name = self.before_pad(input, index, meta)?;
        if let Some(pad) = &self.pad {
            name = pad.apply(&name, index);
        }
        if let Some(case) = &self.case {
            name = case.apply(&name, index);
        }
        Ok(name)
    }

    fn needs_scan(&self) -> bool {
        self.template
            .as_ref()
            .is_some_and(RenameTemplate::needs_scan)
            || self.replace.needs_scan()
    }

    fn needs_fs_times(&self) -> bool {
        self.template
            .as_ref()
            .is_some_and(RenameTemplate::needs_fs_times)
            || self.replace.needs_fs_times()
    }
}

/// Adds the item itself (the source of `{name}` / `{ext}` / `{counter}`, #1386) to `base`.
/// `original` is the old name cut out by `scope`, and `ext` is the extension of the old name (with
/// the `.`).
fn item_lookup<'x>(
    base: TokenLookup<'x>,
    old_name: &'x str,
    scope: ExtensionScope,
    index: usize,
) -> TokenLookup<'x> {
    base.with_item(ItemContext {
        original: scoped_part(old_name, scope),
        ext: split_stem_ext(old_name).1,
        index,
    })
}

/// The upper limit of the zero-padding width (common to [`PadNumbers`] and `{counter}`).
///
/// Zero padding actually allocates as many characters as the specified width, so without a limit a
/// caller could exhaust memory just by passing something like `usize::MAX`. The UI side also
/// restricts the input, but the application layer does not depend on presentation, so it is capped
/// here as well (the same intent as guarding `start`/`step` with `saturating_*`). 32 is taken as a
/// realistic digit count for a file name.
pub const MAX_ZERO_PAD_WIDTH: usize = 32;

/// Which one to pad when there are multiple numbers in a name (#937).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NumberTarget {
    /// All numbers.
    All,
    /// Only the first (leftmost) number.
    First,
    /// Only the last (rightmost) number.
    Last,
    /// Only the n-th number from the left (**1-based**). `0` and out of range mean no target.
    Nth(usize),
}

/// A rule that aligns the digits of numbers contained in an existing name by zero padding (#937).
///
/// The target digit string is normalized by "**dropping leading zeros and zero-padding to
/// `width`**" (`img1` -> `img01`; `img007` with `width = 2` gives `img07`). A number with `width`
/// or more digits is left as it is without truncation. `width == 0` means no transformation.
///
/// The reason for handling it as a string rather than parsing it as a number is to avoid breaking
/// digits in a digit string too long to fit in `u64` (`20250722123456789012345`).
pub struct PadNumbers {
    pub target: NumberTarget,
    pub width: usize,
}

/// Enumerates the runs of ASCII digits in a string as byte ranges.
///
/// An ASCII digit is 1 byte in UTF-8, so the returned ranges always coincide with character
/// boundaries (they never point into the middle of a multibyte character).
fn digit_runs(s: &str) -> Vec<(usize, usize)> {
    let bytes = s.as_bytes();
    let mut runs = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            runs.push((start, i));
        } else {
            i += 1;
        }
    }
    runs
}

/// Returns the "significant digits" part of a digit string with leading zeros removed. `"0"` if all
/// are `0`.
fn significant_digits(digits: &str) -> &str {
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() { "0" } else { trimmed }
}

/// Returns the indices of the digit runs chosen by [`NumberTarget`]. Empty if there is no target.
fn selected_runs(run_count: usize, target: NumberTarget) -> Vec<usize> {
    if run_count == 0 {
        return Vec::new();
    }
    match target {
        NumberTarget::All => (0..run_count).collect(),
        NumberTarget::First => vec![0],
        NumberTarget::Last => vec![run_count - 1],
        // Nth is 1-based. 0 and out of range mean no target.
        NumberTarget::Nth(n) if n >= 1 && n <= run_count => vec![n - 1],
        NumberTarget::Nth(_) => Vec::new(),
    }
}

impl RenameRule for PadNumbers {
    fn apply(&self, input: &str, _index: usize) -> String {
        let width = self.width.min(MAX_ZERO_PAD_WIDTH);
        if width == 0 {
            return input.to_string();
        }
        let runs = digit_runs(input);
        let targets = selected_runs(runs.len(), self.target);
        if targets.is_empty() {
            return input.to_string();
        }
        let mut out = String::with_capacity(input.len());
        let mut cursor = 0;
        for idx in targets {
            let (start, end) = runs[idx];
            out.push_str(&input[cursor..start]);
            let sig = significant_digits(&input[start..end]);
            for _ in sig.len()..width {
                out.push('0');
            }
            out.push_str(sig);
            cursor = end;
        }
        out.push_str(&input[cursor..]);
        out
    }
}

/// The kind of case conversion (#938).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum CaseMode {
    /// All uppercase.
    #[default]
    Upper,
    /// All lowercase.
    Lower,
    /// Only the first letter of a word is uppercase, the rest lowercase.
    Title,
}

/// A rule that converts case (#938).
///
/// The conversion is delegated to the Unicode-aware [`str::to_uppercase`] / [`str::to_lowercase`].
/// When one character expands into multiple characters (`ß` -> `SS`) it is passed through as is,
/// and a change in length is tolerated (if it is valid as a file name [`build_plan`] lets it
/// through, and otherwise it is rejected as a collision).
///
/// [`CaseMode::Title`] defines "**a run of alphanumerics is one word**"
/// ([`char::is_alphanumeric`]). `my_file-name 2nd.txt` -> `My_File-Name 2nd` (the `n` right after
/// the `2` is in the same word, so it stays lowercase). By defining the alphanumeric side rather
/// than enumerating separators, it splits by the same rule on `_`, `-`, whitespace and any symbol.
/// The only exception is an apostrophe inside a word: if both neighbors are alphanumeric, it does
/// not split the word (`john's` -> `John's`; without this it would be `John'S`). The flip side is
/// that `o'brien` can only become `O'brien`, but capitalizing only personal names needs a
/// dictionary, so the side where mistakes stand out, possessives and contractions, is taken.
pub struct ConvertCase {
    pub mode: CaseMode,
}

impl RenameRule for ConvertCase {
    fn apply(&self, input: &str, _index: usize) -> String {
        match self.mode {
            CaseMode::Upper => input.to_uppercase(),
            CaseMode::Lower => input.to_lowercase(),
            CaseMode::Title => to_title_case(input),
        }
    }
}

/// Converts to uppercase only the first letter of a word and lowercase for the rest
/// ([`CaseMode::Title`]).
///
/// Lowercasing passes **the whole word** through [`str::to_lowercase`] rather than one character at
/// a time. [`char::to_lowercase`] is context-independent and cannot handle the Greek final sigma,
/// so `ΟΔΟΣ` becomes `Οδοσ` (correctly `Οδος`) and disagrees with the result of
/// [`CaseMode::Lower`]. Lowercasing "the rest excluding the first" is not enough either: for a
/// two-letter word such as `ΑΣ`, there is no character before the Σ and the final condition does
/// not hold.
///
/// The capitalization of the first letter is made from **the original single character**, not from
/// the lowercased result. `İ`(U+0130) is the only character that stretches into the 2 characters
/// `i` + U+0307 when lowercased, and turning that back to uppercase gives `I` + U+0307 rather than
/// `İ`. Even though it looks the same, this combining character would be read as a word separator
/// in the next conversion, and applying title case again would split `İstanbul` into `İStanbul` (it
/// would no longer be idempotent). A `İ` inside a word stays decomposed after lowercasing, so
/// [`COMBINING_DOT_ABOVE`] is treated as part of a word to close the same split (`ŞEHİR` ->
/// `Şehi̇r` does not become `Şehi̇R` on re-conversion).
///
/// Known limitations:
/// - Combining characters (such as NFD `e` + U+0301) are false for [`char::is_alphanumeric`], so
///   they are treated as separators, and `école` left in NFD becomes `ÉCole`. The std alone cannot
///   determine the Unicode Mark category, and adding a dedicated crate is not worth it at this
///   frequency, so it is not supported (Windows file names are normally NFC, and
///   [`CaseMode::Upper`] / [`CaseMode::Lower`] are unaffected).
/// - Uppercase_Mapping ([`char::to_uppercase`]) is used for the first letter. This is because the
///   std has no Titlecase_Mapping, and for the 98 characters where the two differ (`ß` -> `SS` /
///   correctly `Ss`, `ǰ` -> `J` + U+030C and so on) the output of the first run differs from the
///   Unicode default title case and is not stable on re-conversion either. All of them are
///   characters that do not appear at the start of a word in German or Greek spelling rules.
fn to_title_case(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_alphanumeric() {
            // Outside a word (a separator). It has no case, so it passes through as is.
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        while i < chars.len()
            && (chars[i].is_alphanumeric()
                || is_word_apostrophe(&chars, i)
                || chars[i] == COMBINING_DOT_ABOVE)
        {
            i += 1;
        }
        // `chars[start]` is the single first character of the word. The loop above starts a word
        // only on an alphanumeric, so it always exists.
        let first = chars[start];
        let lowered = chars[start..i].iter().collect::<String>().to_lowercase();
        out.extend(first.to_uppercase());
        // Skip the part occupied by the lowercased first character and join the rest. There is no
        // "preceding cased character" at the start of a word, so the final-sigma condition is not
        // involved, and the head of `lowered` always matches `first.to_lowercase()`.
        out.extend(lowered.chars().skip(first.to_lowercase().count()));
    }
    out
}

/// The combining character COMBINING DOT ABOVE. The only case where [`str::to_lowercase`] produces
/// a combining character is `İ`(U+0130) -> `i` + this character, so this is all that needs to be
/// treated as part of a word (the minimal exception so that [`to_title_case`] does not split a word
/// when its own output is fed back in).
const COMBINING_DOT_ABOVE: char = '\u{307}';

/// Whether `chars[i]` is an apostrophe inside a word (alphanumerics on both sides). An exception to
/// treat `john's` as one word. It looks at both the typewriter `'` and the punctuation `’` that
/// tends to be copied from text.
fn is_word_apostrophe(chars: &[char], i: usize) -> bool {
    matches!(chars[i], '\'' | '\u{2019}')
        && i > 0
        && chars[i - 1].is_alphanumeric()
        && chars.get(i + 1).is_some_and(|c| c.is_alphanumeric())
}

/// Returns the range the rule actually looks at (the part cut out by [`ExtensionScope`]).
fn scoped_part(name: &str, scope: ExtensionScope) -> &str {
    match scope {
        ExtensionScope::FullName => name,
        ExtensionScope::Stem => split_stem_ext(name).0,
    }
}

/// Finds the digit count for "automatically match the maximum digits in the batch" (#937).
///
/// [`RenameRule::apply`] can only look at one item at a time, so automatic padding, which needs the
/// whole batch, **settles the width with this function before building the rule** and passes it to
/// the `width` of [`PadNumbers`]. Adding a stage to the trait that "hands over the whole batch
/// beforehand" would spill over to the other rules (#936/#938), so it is kept in a single pass on
/// the caller's side.
///
/// What is returned is the **maximum of the significant digits (the digit count without leading
/// zeros)** of the target numbers. If there is no target number at all, it is `0` (= [`PadNumbers`]
/// does no transformation).
///
/// Only the name is looked at. The caller is [`ComposedRule`], which passes the intermediate name
/// after applying the name template and replacement (already cut out in the target range) as
/// `ExtensionScope::FullName`.
pub fn auto_pad_width<'a, I>(names: I, scope: ExtensionScope, target: NumberTarget) -> usize
where
    I: IntoIterator<Item = &'a str>,
{
    names
        .into_iter()
        .flat_map(|name| {
            let part = scoped_part(name, scope);
            let runs = digit_runs(part);
            selected_runs(runs.len(), target)
                .into_iter()
                .map(move |idx| {
                    let (start, end) = runs[idx];
                    significant_digits(&part[start..end]).len()
                })
                .collect::<Vec<_>>()
        })
        .max()
        .unwrap_or(0)
}

/// To which range of the name the rule is applied (the handling of the extension).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExtensionScope {
    /// Applies only to the name part without the extension (the `a` of `a.txt`). The extension is
    /// re-joined after the transformation.
    Stem,
    /// Applies to the whole name including the extension.
    FullName,
}

/// The reason a generated name is unsuitable for execution. The preview UI (#935) uses it for
/// red-text display and for deciding whether it can run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConflictKind {
    /// The new name duplicates another item's within the same batch.
    DuplicateInBatch,
    /// Collides with an existing file/folder (excluding itself).
    ExistsOnDisk,
    /// Invalid as a file name: empty, an illegal character, a reserved name, and so on.
    Invalid,
}

/// The state of one item of the plan.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum EntryStatus {
    /// A target of execution (no collision, and the name changes).
    Ok,
    /// Unchanged (new name == old name). Not executed.
    Unchanged,
    /// Has a collision. Not executed.
    Conflict(ConflictKind),
    /// Reading the metadata is not finished, so the token cannot be expanded (#2573). Not executed.
    /// The caller stops the run itself with [`RenamePlan::has_pending`].
    Pending,
    /// The token's referenced value does not exist, so only this item is skipped (#2573). Not
    /// executed. It is not a collision, so it is not counted in [`RenamePlan::has_conflicts`], and
    /// the run is not stopped.
    MissingValue,
}

/// One item of the plan. `old_path`/`old_name` are inputs, and `new_name`/`new_path` are the
/// computed result.
#[derive(Clone, Debug)]
pub struct RenamePlanEntry {
    pub old_path: PathBuf,
    pub old_name: String,
    pub new_name: String,
    pub new_path: PathBuf,
    pub status: EntryStatus,
}

impl RenamePlanEntry {
    /// Whether it is a target of execution (`Ok`).
    pub fn is_applicable(&self) -> bool {
        self.status == EntryStatus::Ok
    }
}

/// The bulk rename plan. A sequence of [`RenamePlanEntry`] in the same order as the input.
#[derive(Clone, Debug, Default)]
pub struct RenamePlan {
    pub entries: Vec<RenamePlanEntry>,
}

impl RenamePlan {
    /// An iterator over the target-of-execution (`Ok`) items.
    pub fn applicable(&self) -> impl Iterator<Item = &RenamePlanEntry> {
        self.entries.iter().filter(|e| e.is_applicable())
    }

    /// Whether there is even one collision (used by the preview UI to decide whether it can run).
    pub fn has_conflicts(&self) -> bool {
        self.entries
            .iter()
            .any(|e| matches!(e.status, EntryStatus::Conflict(_)))
    }

    /// Whether there is at least one target of execution.
    pub fn has_applicable(&self) -> bool {
        self.entries.iter().any(|e| e.is_applicable())
    }

    /// Whether there is even one item waiting for its metadata to be read (#2573). While there is,
    /// nothing is executed.
    pub fn has_pending(&self) -> bool {
        self.entries
            .iter()
            .any(|e| e.status == EntryStatus::Pending)
    }

    /// The number of items skipped because they have no value (#2573).
    pub fn skipped_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| e.status == EntryStatus::MissingValue)
            .count()
    }
}

/// Computes the new name of one item from the rule and scope. If a token cannot be expanded,
/// returns the reason.
fn compute_new_name(
    rule: &dyn RenameRule,
    old_name: &str,
    scope: ExtensionScope,
    index: usize,
    meta: &TokenLookup<'_>,
) -> Result<String, TokenUnavailable> {
    match scope {
        ExtensionScope::FullName => rule.apply_with(old_name, index, meta),
        ExtensionScope::Stem => {
            let (stem, ext) = split_stem_ext(old_name);
            Ok(format!("{}{}", rule.apply_with(stem, index, meta)?, ext))
        }
    }
}

/// Computes the new path from the old path and the new name. For a hierarchical-path FS it is the
/// new name under the parent; if there is no parent (directly under the root and so on), it is the
/// new name itself.
fn compute_new_path(old_path: &Path, new_name: &str) -> PathBuf {
    match old_path.parent() {
        Some(parent) => parent.join(new_name),
        None => PathBuf::from(new_name),
    }
}

/// Whether it is invalid as a file name (Windows). Empty, `.`/`..`, illegal characters, trailing
/// space/dot.
fn is_invalid_name(name: &str) -> bool {
    name.is_empty()
        || name == "."
        || name == ".."
        || name
            .chars()
            .any(|c| matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        || name.ends_with(' ')
        || name.ends_with('.')
}

/// The name rules and folder identities [`build_plan`] needs (#3394).
pub trait FolderRules {
    /// The name rule of the folder that holds `path`.
    fn rule_at(&self, path: &Path) -> NameEquivalence;

    /// The identity key of the folder `parent` itself: [`build_plan`] treats two folders as the
    /// same folder exactly when their keys are equal. When the identity is not known, the key is
    /// the best guess from the path (the safe side of the rule of that folder).
    fn folder_key(&self, parent: &Path) -> String;
}

/// A uniform rule: every folder follows it, and folders are identified by their folded path.
impl FolderRules for NameEquivalence {
    fn rule_at(&self, _path: &Path) -> NameEquivalence {
        *self
    }

    fn folder_key(&self, parent: &Path) -> String {
        self.key(parent)
    }
}

/// A pure function that computes a [`RenamePlan`] from the selected items and the rule.
///
/// `items` is a sequence of `(old path, old name)`. `exists` is a closure returning "whether that
/// path already exists on the FS", used to detect collisions with existing files (tests use an
/// arbitrary set; presentation uses a snapshot of a directory enumeration or `fs.exists`).
///
/// `folders` gives the name rule of **the folder that holds the given path** (#3386; a batch can
/// span folders, and a case-sensitive attribute belongs to a single folder). The parent folders
/// are compared by [`FolderRules::folder_key`] and only the last name is folded by the rule of
/// its folder (#3394), so `DIR\a.txt` and `dir\a.txt` in a case-sensitive folder are not mixed
/// up, and one folder reached by two spellings is still one folder. Duplicates in the
/// batch, collisions with existing items, and the decision of "is it a rename to itself" are all
/// made with that key (the folder key plus [`NameEquivalence::name_key`]), so in a folder that
/// distinguishes case, `readme.txt` -> `README.TXT` is treated as a different path and becomes a
/// target of the check for collisions with existing items (#970). A caller that builds `exists` as a set lookup must
/// normalize that set with **the same rule** as well. If they diverge, an existing file differing
/// only in case is missed.
///
/// Collision detection is conservative:
/// - **[`ConflictKind::Invalid`]**: the generated name is invalid.
/// - **[`ConflictKind::DuplicateInBatch`]**: the generated name duplicates the new path of another
///   item in the batch (including the position where an unchanged item stays).
/// - **[`ConflictKind::ExistsOnDisk`]**: the generated name collides with an existing path on the
///   FS other than itself. A position that would be freed by moving within the batch is also
///   treated as a collision (rejecting swaps such as A<->B on the safe side). A true swap needs a
///   temporary name and is out of scope for this P0.
///
/// `lookup` returns the lookup point of token values from the index of an item (an index into
/// `items`) (#2573 / #1370). Location names (`{parent}`) can be looked up without waiting for a
/// background read, so it is called for all items regardless of whether the rule needs a read
/// ([`RenameRule::needs_scan`]) -- the lookup itself is cheap. The item itself (the source of
/// `{name}` / `{ext}` / `{counter}`, #1386) is added here to the returned lookup point. An item
/// whose token cannot be expanded stays with new name = old name and becomes
/// [`EntryStatus::Pending`] (reading not finished; `Pending` takes priority) or
/// [`EntryStatus::MissingValue`] (no value; only that item is skipped), and is counted in the
/// duplicate check within the batch as staying at its original position.
pub fn build_plan<'m, E>(
    items: &[(PathBuf, String)],
    rule: &dyn RenameRule,
    scope: ExtensionScope,
    folders: &dyn FolderRules,
    exists: E,
    lookup: &dyn Fn(usize) -> TokenLookup<'m>,
) -> RenamePlan
where
    E: Fn(&Path) -> bool,
{
    let key_of = |path: &Path| match (path.parent(), path.file_name()) {
        (Some(parent), Some(file_name)) => format!(
            "{}/{}",
            folders.folder_key(parent),
            folders.rule_at(path).name_key(&file_name.to_string_lossy())
        ),
        _ => folders.rule_at(path).key(path),
    };

    // 1st pass: computes the new name, new path and
    // provisional status (Invalid / Unchanged / Ok / Pending / MissingValue).
    let mut entries: Vec<RenamePlanEntry> = items
        .iter()
        .enumerate()
        .map(|(i, (old_path, old_name))| {
            let meta = item_lookup(lookup(i), old_name, scope, i);
            let (new_name, status) = match compute_new_name(rule, old_name, scope, i, &meta) {
                Ok(new_name) => {
                    let status = if is_invalid_name(&new_name) {
                        EntryStatus::Conflict(ConflictKind::Invalid)
                    } else if &new_name == old_name {
                        EntryStatus::Unchanged
                    } else {
                        EntryStatus::Ok
                    };
                    (new_name, status)
                }
                Err(TokenUnavailable::Pending) => (old_name.clone(), EntryStatus::Pending),
                Err(TokenUnavailable::Missing) => (old_name.clone(), EntryStatus::MissingValue),
            };
            let new_path = match status {
                EntryStatus::Pending | EntryStatus::MissingValue => old_path.clone(),
                _ => compute_new_path(old_path, &new_name),
            };
            RenamePlanEntry {
                old_path: old_path.clone(),
                old_name: old_name.clone(),
                new_name,
                new_path,
                status,
            }
        })
        .collect();

    // 2nd pass: duplicates within the batch. Counts the new paths of
    // Ok/Unchanged/Pending/MissingValue, and makes an Ok that shares with two or more a
    // DuplicateInBatch (Unchanged and skipped items are existing positions that stay in place, so
    // an Ok renamed onto them is regarded as a collision).
    let mut counts: HashMap<String, usize> = HashMap::new();
    for e in &entries {
        if matches!(
            e.status,
            EntryStatus::Ok
                | EntryStatus::Unchanged
                | EntryStatus::Pending
                | EntryStatus::MissingValue
        ) {
            *counts.entry(key_of(&e.new_path)).or_insert(0) += 1;
        }
    }
    for e in entries.iter_mut() {
        if e.status == EntryStatus::Ok && counts.get(&key_of(&e.new_path)).copied().unwrap_or(0) > 1
        {
            e.status = EntryStatus::Conflict(ConflictKind::DuplicateInBatch);
        }
    }

    // 3rd pass: collisions with existing items on disk. Rejects an Ok that collides with an
    // existing path other than itself (a position with no change). On an FS that distinguishes
    // case, "a new name differing only in case" is not itself, so it goes into the check of exists
    // here (#970).
    for e in entries.iter_mut() {
        if e.status == EntryStatus::Ok
            && key_of(&e.new_path) != key_of(&e.old_path)
            && exists(&e.new_path)
        {
            e.status = EntryStatus::Conflict(ConflictKind::ExistsOnDisk);
        }
    }

    RenamePlan { entries }
}

/// One rename that succeeded in execution (holds forward information and is used for both
/// Undo/Redo).
#[derive(Clone, Debug)]
pub struct RenamedEntry {
    pub old_path: PathBuf,
    pub old_name: String,
    pub new_path: PathBuf,
    pub new_name: String,
}

/// The inverse-operation list of bulk rename (1 batch = 1 undo unit). Holds each rename that
/// succeeded in execution in forward order and can undo them together as one operation. #935 reuses
/// this information when turning it into an `OperationRecord` and pushing it onto the undo stack.
/// On partial failure it holds only the succeeded part (#544).
#[derive(Clone, Debug, Default)]
pub struct BatchRenameUndo {
    pub entries: Vec<RenamedEntry>,
}

impl BatchRenameUndo {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Applies the inverse operation (undo) to the FS: runs `new_path -> old_name` in **reverse**
    /// order. Even if one fails midway, it tries the rest and returns the first error
    /// (best-effort). Tests use it to verify the undo of one whole batch.
    ///
    /// **Do not use it in place of the production undo.** Production passes [`to_undo_plan`] to
    /// [`apply_plan`] with [`RenameIntent::RestoreName`] (#2366). This one calls `rename` (the
    /// forward validation), so on the local FS it cannot undo a rename that fixed an abnormal name
    /// (`dot.`).
    ///
    /// [`to_undo_plan`]: Self::to_undo_plan
    /// [`RenameIntent::RestoreName`]: crate::domain::file_system::RenameIntent::RestoreName
    pub fn apply_undo(&self, fs: &Arc<dyn FileSystem>) -> Result<(), AppError> {
        let w = fs.as_writable().ok_or_else(unsupported_write_err)?;
        let mut first_err = None;
        for e in self.entries.iter().rev() {
            if let Err(err) = w.rename(&e.new_path, &e.old_name, None) {
                first_err.get_or_insert(err);
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Expresses the inverse operation (undo) as a [`RenamePlan`] (#935).
    ///
    /// Maps each item to one execution-target entry of "restore `new_path` to `old_name`" and
    /// orders them in the **reverse** order, the same as [`apply_undo`]. An adapter so that the UI
    /// side (the undo stack) can submit it as is to the existing `request_batch_rename` without
    /// adding a dedicated job.
    ///
    /// All entries are [`EntryStatus::Ok`] because this inverse operation is built from "the record
    /// of forward operations that passed collision detection". When the forward succeeded, the old
    /// name's position was vacated, so re-judging is not needed.
    ///
    /// [`apply_undo`]: Self::apply_undo
    pub fn to_undo_plan(&self) -> RenamePlan {
        RenamePlan {
            entries: self
                .entries
                .iter()
                .rev()
                .map(|e| RenamePlanEntry {
                    old_path: e.new_path.clone(),
                    old_name: e.new_name.clone(),
                    new_name: e.old_name.clone(),
                    new_path: e.old_path.clone(),
                    status: EntryStatus::Ok,
                })
                .collect(),
        }
    }

    /// Expresses re-application (redo) as a [`RenamePlan`] (#935). Symmetric to [`to_undo_plan`],
    /// it lines up "`old_path` to `new_name`" in **forward** order.
    ///
    /// [`to_undo_plan`]: Self::to_undo_plan
    pub fn to_redo_plan(&self) -> RenamePlan {
        RenamePlan {
            entries: self
                .entries
                .iter()
                .map(|e| RenamePlanEntry {
                    old_path: e.old_path.clone(),
                    old_name: e.old_name.clone(),
                    new_name: e.new_name.clone(),
                    new_path: e.new_path.clone(),
                    status: EntryStatus::Ok,
                })
                .collect(),
        }
    }

    /// Applies re-application (redo) to the FS: runs `old_path -> new_name` in **forward** order.
    pub fn apply_redo(&self, fs: &Arc<dyn FileSystem>) -> Result<(), AppError> {
        let w = fs.as_writable().ok_or_else(unsupported_write_err)?;
        let mut first_err = None;
        for e in &self.entries {
            if let Err(err) = w.rename(&e.old_path, &e.new_name, None) {
                first_err.get_or_insert(err);
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

/// The result of executing a bulk rename.
pub struct BatchRenameOutcome {
    /// The inverse-operation list of the renames that succeeded (1 batch = 1 undo unit; the
    /// succeeded part is kept even on partial failure).
    pub undo: BatchRenameUndo,
    /// The first error that occurred (partial failure). `None` if everything succeeded.
    pub error: Option<AppError>,
}

impl BatchRenameOutcome {
    /// The number of renames that succeeded.
    pub fn renamed_count(&self) -> usize {
        self.undo.len()
    }

    /// Whether it completed without error.
    pub fn is_full_success(&self) -> bool {
        self.error.is_none()
    }
}

/// Renames by passing the plan's target-of-execution (`Ok`) items to
/// [`WritableFileSystem::rename_batch`] **all at once, one time** (#2346). Only the items that
/// could be renamed are left in `undo`, and the first error is attached and returned (no automatic
/// rollback; the succeeded part is left so that it can be undone manually, following #544). When
/// `cancel` is set, it stops with `OperationCancelled` attached.
///
/// **Why they are passed together**: renaming item by item would show the shell confirmation and
/// UAC as many times as there are items in a place that needs administrator privileges. The local
/// FS gathers them into one shell operation, so one confirmation is enough. `owner` is the parent
/// window of that confirmation dialog (without it the confirmation appears without a parent).
///
/// **How it stops on failure depends on the FS.** The default implementation stops at the first
/// failure, but the local FS lets the shell continue with the rest by the user's choice (skip /
/// continue), so items that succeeded after a failure are also put in `undo`. Either way `undo` is
/// built in plan order from **only the items that were actually renamed** (the indices returned by
/// `rename_batch`) -- collisions have been excluded in the plan, so there is no order-dependent
/// intermediate state.
///
/// `progress` is the progress notification. The UI-side cancel button is on the progress dialog,
/// and that dialog is created only after receiving a progress notification, so **without notifying
/// it the user has no way to set `cancel`** (a bulk rename of a large number of items could not be
/// interrupted). At the start it notifies once with `processed_items == 0` to have the dialog
/// prepared, and after that the FS sends the completed counts.
///
/// `intent` is the strictness of validating the new name (#2366). When going back to the name
/// before the rename with the reverse plan of Undo / Redo, it is `RestoreName`; for a name the user
/// is about to create, it is `NewName`.
///
/// [`WritableFileSystem::rename_batch`]:
/// crate::domain::file_system::WritableFileSystem::rename_batch
pub fn apply_plan(
    fs: &Arc<dyn FileSystem>,
    plan: &RenamePlan,
    intent: crate::domain::file_system::RenameIntent,
    owner: Option<isize>,
    cancel: Option<&AtomicBool>,
    progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
) -> BatchRenameOutcome {
    let mut undo = BatchRenameUndo::default();
    let writable = match fs.as_writable() {
        Some(w) => w,
        None => {
            return BatchRenameOutcome {
                undo,
                error: Some(unsupported_write_err()),
            };
        }
    };
    let applicable: Vec<&RenamePlanEntry> = plan.applicable().collect();
    // Notify once before the actual processing to have the progress dialog created (it is not shown
    // while `processed_items == 0`, so the dialog does not flicker for a batch that finishes
    // instantly).
    if let Some(p) = progress {
        p(ProgressInfo {
            total_items: applicable.len(),
            processed_items: 0,
            total_bytes: 0,
            processed_bytes: 0,
            current_item_name: String::new(),
            byte_scope: ByteProgressScope::Item,
        });
    }

    let items: Vec<(PathBuf, String)> = applicable
        .iter()
        .map(|e| (e.old_path.clone(), e.new_name.clone()))
        .collect();
    let outcome = writable.rename_batch(&items, intent, owner, cancel, progress);
    // The indices are promised to be ascending, but they are aligned to plan order so that the
    // order does not break depending on the FS implementation.
    let mut renamed = outcome.renamed;
    renamed.sort_unstable();
    renamed.dedup();
    for index in renamed {
        let Some(e) = applicable.get(index) else {
            continue;
        };
        // If the FS knows the actual destination (a name the shell added to avoid a collision;
        // #2353), record that. Undoing with the planned path would rename someone else's colliding
        // file.
        let (new_path, new_name) = match outcome.actual_paths.get(&index) {
            Some(actual) => (
                actual.clone(),
                actual
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| e.new_name.clone()),
            ),
            None => (e.new_path.clone(), e.new_name.clone()),
        };
        undo.entries.push(RenamedEntry {
            old_path: e.old_path.clone(),
            old_name: e.old_name.clone(),
            new_path,
            new_name,
        });
    }
    BatchRenameOutcome {
        undo,
        error: outcome.error,
    }
}

fn unsupported_write_err() -> AppError {
    AppError::Io(
        ErrorDetail::key("error-detail-fs-no-write").into_io(std::io::ErrorKind::Unsupported),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::RenameIntent;
    use crate::tests::mocks::file_system_mock::{CallLog, MockFileSystem};

    fn items(pairs: &[(&str, &str)]) -> Vec<(PathBuf, String)> {
        pairs
            .iter()
            .map(|(p, n)| (PathBuf::from(p), n.to_string()))
            .collect()
    }

    /// Builds the plan case-insensitively (equivalent to the Windows local FS). Most tests assume
    /// this, so only the #970-family tests that want to state the capability explicitly call
    /// [`build_plan`] directly.
    fn plan_ci<E>(
        items: &[(PathBuf, String)],
        rule: &dyn RenameRule,
        scope: ExtensionScope,
        exists: E,
    ) -> RenamePlan
    where
        E: Fn(&Path) -> bool,
    {
        build_plan(
            items,
            rule,
            scope,
            &NameEquivalence::IgnoreCase,
            exists,
            &|_| TokenLookup::EMPTY,
        )
    }

    // ---- RenameRule / FixedStringReplace ----

    #[test]
    fn fixed_replace_replaces_all_occurrences() {
        let rule = FixedStringReplace::new("a", "X");
        assert_eq!(rule.apply("banana", 0), "bXnXnX");
    }

    #[test]
    fn fixed_replace_empty_search_is_identity() {
        let rule = FixedStringReplace::new("", "X");
        assert_eq!(rule.apply("banana", 0), "banana");
    }

    #[test]
    fn fixed_replace_is_case_sensitive() {
        let rule = FixedStringReplace::new("IMG", "photo");
        assert_eq!(rule.apply("IMG_img.jpg", 0), "photo_img.jpg");
    }

    // ---- build_replace_rule: mode switching (#936) ----

    fn spec(mode: SearchMode, search: &str, replace: &str, ci: bool) -> ReplaceSpec {
        ReplaceSpec {
            mode,
            search: search.to_string(),
            replace: replace.to_string(),
            case_insensitive: ci,
            ..ReplaceSpec::default()
        }
    }

    /// Transforms the name of one item through `build_replace_rule` (index fixed at 0).
    fn rename_with(spec: &ReplaceSpec, input: &str) -> String {
        build_replace_rule(spec)
            .expect("valid pattern")
            .apply(input, 0)
    }

    #[test]
    fn empty_search_is_identity_in_every_mode() {
        for mode in [SearchMode::Fixed, SearchMode::Wildcard, SearchMode::Regex] {
            assert_eq!(rename_with(&spec(mode, "", "X", false), "banana"), "banana");
            assert_eq!(rename_with(&spec(mode, "", "X", true), "banana"), "banana");
        }
    }

    #[test]
    fn fixed_mode_ignores_case_when_requested() {
        // Case-sensitive: only the uppercase IMG is replaced.
        assert_eq!(
            rename_with(&spec(SearchMode::Fixed, "IMG", "photo", false), "IMG_img"),
            "photo_img"
        );
        // Case-insensitive: both are replaced.
        assert_eq!(
            rename_with(&spec(SearchMode::Fixed, "IMG", "photo", true), "IMG_img"),
            "photo_photo"
        );
    }

    /// In fixed-string mode, both the search and the replacement are literal. Even if regular
    /// expression metacharacters or the notation of a capture reference are mixed in, they are
    /// treated as those characters themselves (the same even if it is internally put on a regular
    /// expression for case-insensitivity).
    #[test]
    fn fixed_mode_treats_metacharacters_literally() {
        assert_eq!(
            rename_with(&spec(SearchMode::Fixed, "a.c", "X", true), "a.c abc"),
            "X abc"
        );
        assert_eq!(
            rename_with(&spec(SearchMode::Fixed, "AB", "$1", true), "ab"),
            "$1"
        );
    }

    // ---- wildcards ----

    #[test]
    fn wildcard_maps_stars_positionally() {
        // The same feel as DOS's `ren IMG_* photo_*`.
        assert_eq!(
            rename_with(
                &spec(SearchMode::Wildcard, "IMG_*", "photo_*", false),
                "IMG_001"
            ),
            "photo_001"
        );
    }

    #[test]
    fn wildcard_maps_multiple_wildcards_in_order() {
        assert_eq!(
            rename_with(&spec(SearchMode::Wildcard, "*_*", "*-*", false), "a_b"),
            "a-b"
        );
        // The order cannot be swapped on the replacement side (they correspond in order of
        // appearance). `?` is one character.
        assert_eq!(
            rename_with(&spec(SearchMode::Wildcard, "?_*", "*[?]", false), "a_bc"),
            "a[bc]"
        );
    }

    /// It is a whole match, so a name that does not fit the pattern is left untransformed ("no
    /// change" in the preview).
    #[test]
    fn wildcard_is_anchored_to_whole_input() {
        assert_eq!(
            rename_with(
                &spec(SearchMode::Wildcard, "IMG_*", "photo_*", false),
                "xIMG_1"
            ),
            "xIMG_1"
        );
        // A lone `*` matches the whole only once (with a substring match it would be replaced twice
        // because of the empty match at the end).
        assert_eq!(
            rename_with(&spec(SearchMode::Wildcard, "*", "X", false), "abc"),
            "X"
        );
    }

    #[test]
    fn wildcard_supports_char_class_and_negation() {
        let s = spec(SearchMode::Wildcard, "img[0-9].txt", "ok", false);
        assert_eq!(rename_with(&s, "img3.txt"), "ok");
        assert_eq!(rename_with(&s, "imgX.txt"), "imgX.txt");

        let neg = spec(SearchMode::Wildcard, "img[!0-9].txt", "ok", false);
        assert_eq!(rename_with(&neg, "imgX.txt"), "ok");
        assert_eq!(rename_with(&neg, "img3.txt"), "img3.txt");
    }

    /// A `[` without a closing `]` is treated as a literal `[` instead of an error.
    #[test]
    fn wildcard_unclosed_class_is_literal() {
        assert_eq!(
            rename_with(&spec(SearchMode::Wildcard, "a[b", "ok", false), "a[b"),
            "ok"
        );
    }

    /// A `[...]` that does not hold as a character set (a reversed range) also falls back to a
    /// literal `[` without showing the regular expression's error. The same handling as an unclosed
    /// `[`.
    #[test]
    fn wildcard_invalid_class_range_falls_back_to_literal() {
        let s = spec(SearchMode::Wildcard, "img[9-0].txt", "ok", false);
        assert!(
            build_replace_rule(&s).is_ok(),
            "a reversed range is reported as PatternError"
        );
        // It is treated as a literal, so it matches only that name itself.
        assert_eq!(rename_with(&s, "img[9-0].txt"), "ok");
        assert_eq!(rename_with(&s, "img5.txt"), "img5.txt");
    }

    /// A `$` on the replacement side is a literal. Positional references of a wildcard are written
    /// with `*` / `?`, so even if the user writes notation such as `$1`, it is not expanded.
    #[test]
    fn wildcard_replacement_dollar_is_literal() {
        assert_eq!(
            rename_with(&spec(SearchMode::Wildcard, "*", "$1-*", false), "abc"),
            "$1-abc"
        );
    }

    /// When there are more wildcards on the replacement side than on the search side, the surplus
    /// is left as the characters themselves.
    #[test]
    fn wildcard_extra_replacement_wildcards_are_literal() {
        assert_eq!(
            rename_with(&spec(SearchMode::Wildcard, "a*", "*-*", false), "abc"),
            "bc-*"
        );
    }

    #[test]
    fn wildcard_honors_case_insensitive() {
        let s = spec(SearchMode::Wildcard, "img_*", "photo_*", true);
        assert_eq!(rename_with(&s, "IMG_1"), "photo_1");
    }

    // ---- regular expressions ----

    #[test]
    fn regex_mode_supports_capture_references() {
        assert_eq!(
            rename_with(
                &spec(SearchMode::Regex, r"(\d+)_(\w+)", "$2-$1", false),
                "001_report"
            ),
            "report-001"
        );
    }

    /// If an identifier character follows `$1`, it is read as a named reference (`$2_` is "the
    /// group named `2_`"). This is exactly the specification of the `regex` crate, and delimiting
    /// with braces gives the intended result. It is a point where users easily stumble, so the
    /// behavior is pinned down.
    #[test]
    fn regex_capture_reference_needs_braces_before_word_chars() {
        let ambiguous = spec(SearchMode::Regex, r"(\d+)_(\w+)", "$2_$1", false);
        // `$2_` is a name that does not exist -> empty. Only the following `$1` is expanded.
        assert_eq!(rename_with(&ambiguous, "001_report"), "001");

        let braced = spec(SearchMode::Regex, r"(\d+)_(\w+)", "${2}_${1}", false);
        assert_eq!(rename_with(&braced, "001_report"), "report_001");
    }

    #[test]
    fn regex_mode_supports_named_captures() {
        assert_eq!(
            rename_with(
                &spec(SearchMode::Regex, r"(?<num>\d+)", "[${num}]", false),
                "a12b"
            ),
            "a[12]b"
        );
    }

    #[test]
    fn regex_mode_replaces_all_occurrences() {
        assert_eq!(
            rename_with(&spec(SearchMode::Regex, r"\d", "#", false), "a1b2"),
            "a#b#"
        );
    }

    #[test]
    fn regex_mode_honors_case_insensitive() {
        assert_eq!(
            rename_with(&spec(SearchMode::Regex, "img", "photo", true), "IMG_img"),
            "photo_photo"
        );
    }

    /// An invalid regular expression gives `Err` with a concise one-line message. The UI displays
    /// it and suppresses execution.
    #[test]
    fn invalid_regex_returns_concise_error() {
        let err = build_replace_rule(&spec(SearchMode::Regex, "a(", "x", false))
            .err()
            .expect("should fail");
        assert!(!err.message.is_empty());
        assert!(
            !err.message.contains('\n'),
            "not collapsed into one line: {err:?}"
        );
        // The line of the cause could be extracted, rather than the `regex` description as it is.
        assert!(
            err.message.contains("unclosed group"),
            "the cause cannot be read: {err:?}"
        );
    }

    /// Even input containing regular expression metacharacters does not cause a pattern error for
    /// wildcard/fixed-string modes (metacharacters are escaped, and a `[...]` that does not hold is
    /// treated as a literal).
    ///
    /// Note that it does not claim "never fails". Lining up an extremely large number of `*` could
    /// make the converted regular expression hit the compiled-size limit (unrealistic as a file
    /// name pattern).
    #[test]
    fn wildcard_and_fixed_tolerate_regex_metacharacters() {
        for pat in ["a(", "*[", r"\", "+++", "[a-", "$1", "[9-0]", "x[b-a]y"] {
            for mode in [SearchMode::Fixed, SearchMode::Wildcard] {
                assert!(
                    build_replace_rule(&spec(mode, pat, "x", true)).is_ok(),
                    "{mode:?} / {pat} failed"
                );
            }
        }
    }

    /// Combination with the extension scope. With `Stem` the extension is protected, and with
    /// `FullName` the whole match of a wildcard includes the extension.
    #[test]
    fn plan_applies_wildcard_within_extension_scope() {
        let stem_rule =
            build_replace_rule(&spec(SearchMode::Wildcard, "IMG_*", "photo_*", false)).unwrap();
        let plan = plan_ci(
            &items(&[("C:\\d\\IMG_001.jpg", "IMG_001.jpg")]),
            stem_rule.as_ref(),
            ExtensionScope::Stem,
            |_| false,
        );
        assert_eq!(plan.entries[0].new_name, "photo_001.jpg");

        // With the whole name as the target, the match must include the extension.
        let full_rule = build_replace_rule(&spec(
            SearchMode::Wildcard,
            "IMG_*.jpg",
            "photo_*.png",
            false,
        ))
        .unwrap();
        let plan = plan_ci(
            &items(&[("C:\\d\\IMG_001.jpg", "IMG_001.jpg")]),
            full_rule.as_ref(),
            ExtensionScope::FullName,
            |_| false,
        );
        assert_eq!(plan.entries[0].new_name, "photo_001.png");
    }

    /// Even with a regular expression, collision detection goes through the common path (an invalid
    /// generated name is rejected in the preview).
    #[test]
    fn plan_flags_invalid_name_produced_by_regex() {
        let rule = build_replace_rule(&spec(SearchMode::Regex, "_", "\\\\", false)).unwrap();
        let plan = plan_ci(
            &items(&[("C:\\d\\a_b.txt", "a_b.txt")]),
            rule.as_ref(),
            ExtensionScope::Stem,
            |_| false,
        );
        assert_eq!(
            plan.entries[0].status,
            EntryStatus::Conflict(ConflictKind::Invalid)
        );
    }

    // ---- counter (the counter assignment of #937 was moved to `{counter}` in #1386) ----

    /// A composed rule that has only a name template `prefix{counter}suffix` (the same result as
    /// the counter operation of #937). Tokens can also be written in `prefix` / `suffix`.
    fn seq(prefix: &str, suffix: &str, start: u64, step: u64, width: usize) -> ComposedRule {
        ComposedRule::build(
            &ComposeSpec {
                template: format!("{prefix}{{counter}}{suffix}"),
                counter: CounterDefaults { start, step, width },
                ..ComposeSpec::default()
            },
            &[],
            ExtensionScope::Stem,
            &|_| TokenLookup::EMPTY,
        )
        .expect("valid template")
    }

    #[test]
    fn sequence_composes_prefix_number_suffix() {
        let rule = seq("photo_", "", 1, 1, 3);
        // The original name is discarded and composed. The index directly affects the numbering.
        assert_eq!(rule.apply("whatever", 0), "photo_001");
        assert_eq!(rule.apply("whatever", 1), "photo_002");
        assert_eq!(rule.apply("whatever", 9), "photo_010");
    }

    #[test]
    fn sequence_honors_start_and_step() {
        let rule = seq("", "", 10, 5, 0);
        assert_eq!(rule.apply("a", 0), "10");
        assert_eq!(rule.apply("a", 1), "15");
        assert_eq!(rule.apply("a", 3), "25");
    }

    #[test]
    fn sequence_width_zero_does_not_pad() {
        let rule = seq("v", "", 7, 1, 0);
        assert_eq!(rule.apply("a", 0), "v7");
    }

    #[test]
    fn sequence_keeps_digits_beyond_width() {
        // A value larger than the specified width is not truncated.
        let rule = seq("", "", 1234, 1, 2);
        assert_eq!(rule.apply("a", 0), "1234");
    }

    #[test]
    fn sequence_appends_suffix() {
        let rule = seq("shot", "_final", 1, 1, 2);
        assert_eq!(rule.apply("a", 0), "shot01_final");
    }

    /// The zero-padding width is capped at the upper limit. Without a limit, a single value from
    /// the caller could exhaust memory.
    #[test]
    fn zero_pad_width_is_capped() {
        let rule = seq("", "", 1, 1, usize::MAX);
        assert_eq!(rule.apply("a", 0).len(), MAX_ZERO_PAD_WIDTH);

        let rule = pad(NumberTarget::All, usize::MAX);
        assert_eq!(rule.apply("x1", 0).len(), 1 + MAX_ZERO_PAD_WIDTH);
    }

    #[test]
    fn sequence_saturates_on_overflow() {
        // Does not panic even with a huge start/step (they saturate).
        let rule = seq("", "", u64::MAX, 10, 0);
        assert_eq!(rule.apply("a", 5), u64::MAX.to_string());
    }

    #[test]
    fn plan_sequence_stem_scope_keeps_extension() {
        // With the Stem scope, build_plan re-joins the extension, so it becomes photo_001.jpg.
        let rule = seq("photo_", "", 1, 1, 3);
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\a.jpg", "a.jpg"),
                ("C:\\d\\b.jpg", "b.jpg"),
                ("C:\\d\\c.png", "c.png"),
            ]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let names: Vec<&str> = plan.entries.iter().map(|e| e.new_name.as_str()).collect();
        assert_eq!(
            names,
            vec!["photo_001.jpg", "photo_002.jpg", "photo_003.png"]
        );
        assert!(plan.entries.iter().all(|e| e.status == EntryStatus::Ok));
    }

    #[test]
    fn plan_sequence_fullname_scope_drops_extension() {
        // If the extension is also targeted, it is replaced together with the extension
        // (supplementing it with the suffix is the user's responsibility).
        let rule = seq("photo_", ".jpg", 1, 1, 2);
        let plan = plan_ci(
            &items(&[("C:\\d\\a.png", "a.png")]),
            &rule,
            ExtensionScope::FullName,
            |_| false,
        );
        assert_eq!(plan.entries[0].new_name, "photo_01.jpg");
    }

    #[test]
    fn plan_sequence_step_zero_collides_in_batch() {
        // A step of 0 makes all items the same name, so they are rejected as duplicates within the
        // batch.
        let rule = seq("x", "", 1, 0, 2);
        let plan = plan_ci(
            &items(&[("C:\\d\\a.txt", "a.txt"), ("C:\\d\\b.txt", "b.txt")]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        assert!(
            plan.entries
                .iter()
                .all(|e| e.status == EntryStatus::Conflict(ConflictKind::DuplicateInBatch))
        );
    }

    // ---- digit_runs / significant_digits ----

    #[test]
    fn digit_runs_finds_maximal_ascii_runs() {
        assert_eq!(digit_runs("img1"), vec![(3, 4)]);
        assert_eq!(digit_runs("a12b345"), vec![(1, 3), (4, 7)]);
        assert_eq!(digit_runs("noDigits"), vec![]);
        assert_eq!(digit_runs("007"), vec![(0, 3)]);
    }

    #[test]
    fn digit_runs_skips_multibyte_characters() {
        // Full-width digits and Japanese are not targeted (ASCII digits only). The ranges coincide
        // with character boundaries.
        let s = "写真１２3";
        let runs = digit_runs(s);
        assert_eq!(runs.len(), 1);
        let (start, end) = runs[0];
        assert_eq!(&s[start..end], "3");
    }

    #[test]
    fn significant_digits_strips_leading_zeros() {
        assert_eq!(significant_digits("007"), "7");
        assert_eq!(significant_digits("0"), "0");
        assert_eq!(significant_digits("000"), "0");
        assert_eq!(significant_digits("120"), "120");
    }

    // ---- PadNumbers (#937 padding the digits of existing numbers) ----

    fn pad(target: NumberTarget, width: usize) -> PadNumbers {
        PadNumbers { target, width }
    }

    #[test]
    fn pad_zero_fills_to_width() {
        let rule = pad(NumberTarget::All, 2);
        assert_eq!(rule.apply("img1", 0), "img01");
        assert_eq!(rule.apply("img10", 0), "img10");
    }

    #[test]
    fn pad_renormalizes_existing_zero_padding() {
        // Existing zero padding is also stripped once and re-aligned (the goal is to "unify" the
        // digits).
        let rule = pad(NumberTarget::All, 2);
        assert_eq!(rule.apply("img007", 0), "img07");
        assert_eq!(rule.apply("img000", 0), "img00");
    }

    #[test]
    fn pad_keeps_numbers_longer_than_width() {
        let rule = pad(NumberTarget::All, 2);
        assert_eq!(rule.apply("img12345", 0), "img12345");
    }

    #[test]
    fn pad_width_zero_is_identity() {
        let rule = pad(NumberTarget::All, 0);
        assert_eq!(rule.apply("img007", 0), "img007");
    }

    #[test]
    fn pad_without_digits_is_identity() {
        let rule = pad(NumberTarget::All, 3);
        assert_eq!(rule.apply("readme", 0), "readme");
    }

    #[test]
    fn pad_targets_select_expected_run() {
        let name = "a1b2c3";
        assert_eq!(pad(NumberTarget::All, 2).apply(name, 0), "a01b02c03");
        assert_eq!(pad(NumberTarget::First, 2).apply(name, 0), "a01b2c3");
        assert_eq!(pad(NumberTarget::Last, 2).apply(name, 0), "a1b2c03");
        assert_eq!(pad(NumberTarget::Nth(2), 2).apply(name, 0), "a1b02c3");
    }

    #[test]
    fn pad_nth_out_of_range_is_identity() {
        let name = "a1b2";
        // It is 1-based, so 0 has no target. A specification beyond the count has no target either.
        assert_eq!(pad(NumberTarget::Nth(0), 3).apply(name, 0), "a1b2");
        assert_eq!(pad(NumberTarget::Nth(3), 3).apply(name, 0), "a1b2");
    }

    #[test]
    fn pad_preserves_surrounding_text() {
        // Separators and whitespace are left as they are. The 2026, which exceeds the width, is not
        // truncated.
        let rule = pad(NumberTarget::All, 3);
        assert_eq!(rule.apply("2026-7-8 report", 0), "2026-007-008 report");
    }

    // ---- auto_pad_width ----

    /// `auto_pad_width` looks only at names, so tests also pass a sequence of names without
    /// building paths.
    fn widths(names: &[&str], scope: ExtensionScope, target: NumberTarget) -> usize {
        auto_pad_width(names.iter().copied(), scope, target)
    }

    #[test]
    fn auto_pad_width_uses_batch_max_significant_digits() {
        assert_eq!(
            widths(
                &["img1.jpg", "img10.jpg", "img9.jpg"],
                ExtensionScope::Stem,
                NumberTarget::All
            ),
            2
        );
    }

    #[test]
    fn auto_pad_width_ignores_existing_zero_padding() {
        // The existing 007 is counted as 1 significant digit (it is not dragged by the apparent
        // digit count).
        assert_eq!(
            widths(
                &["img007.jpg", "img10.jpg"],
                ExtensionScope::Stem,
                NumberTarget::All
            ),
            2
        );
    }

    #[test]
    fn auto_pad_width_respects_scope() {
        // With FullName, the digit inside the extension (the 3 of mp3) is also counted. With Stem
        // it is not.
        assert_eq!(
            widths(&["a.mp3"], ExtensionScope::Stem, NumberTarget::All),
            0
        );
        assert_eq!(
            widths(&["a.mp3"], ExtensionScope::FullName, NumberTarget::All),
            1
        );
    }

    #[test]
    fn auto_pad_width_respects_target() {
        // Looking only at the first gives 1 digit, only at the last gives 3 digits, and the second
        // is 2 digits.
        let batch = ["1-22-100.txt"];
        assert_eq!(widths(&batch, ExtensionScope::Stem, NumberTarget::First), 1);
        assert_eq!(widths(&batch, ExtensionScope::Stem, NumberTarget::Last), 3);
        assert_eq!(
            widths(&batch, ExtensionScope::Stem, NumberTarget::Nth(2)),
            2
        );
        // An out-of-range n selects no number, so 0 (= no transformation).
        assert_eq!(
            widths(&batch, ExtensionScope::Stem, NumberTarget::Nth(9)),
            0
        );
    }

    #[test]
    fn auto_pad_width_is_zero_without_digits() {
        assert_eq!(
            widths(&["readme.txt"], ExtensionScope::Stem, NumberTarget::All),
            0
        );
    }

    /// If the extension is also targeted, even the digits inside the extension are rewritten
    /// (`a.mp3` -> `a.mp03`). This is intended behavior, so it is pinned down by a test.
    #[test]
    fn plan_pad_fullname_scope_touches_extension_digits() {
        let rule = pad(NumberTarget::All, 2);
        let plan = plan_ci(
            &items(&[("C:\\d\\a.mp3", "a.mp3")]),
            &rule,
            ExtensionScope::FullName,
            |_| false,
        );
        assert_eq!(plan.entries[0].new_name, "a.mp03");
    }

    #[test]
    fn plan_auto_pad_unifies_batch_digits() {
        // The typical automatic padding: img1/img10 -> img01/img10.
        let batch = items(&[
            ("C:\\d\\img1.jpg", "img1.jpg"),
            ("C:\\d\\img10.jpg", "img10.jpg"),
        ]);
        let width = auto_pad_width(
            batch.iter().map(|(_, n)| n.as_str()),
            ExtensionScope::Stem,
            NumberTarget::All,
        );
        let rule = pad(NumberTarget::All, width);
        let plan = plan_ci(&batch, &rule, ExtensionScope::Stem, |_| false);
        assert_eq!(plan.entries[0].new_name, "img01.jpg");
        assert_eq!(plan.entries[0].status, EntryStatus::Ok);
        // An item that already has the maximum digits is unchanged.
        assert_eq!(plan.entries[1].new_name, "img10.jpg");
        assert_eq!(plan.entries[1].status, EntryStatus::Unchanged);
    }

    // ---- ConvertCase (#938 case conversion) ----

    fn convert(mode: CaseMode, input: &str) -> String {
        ConvertCase { mode }.apply(input, 0)
    }

    #[test]
    fn convert_case_upper_and_lower() {
        assert_eq!(convert(CaseMode::Upper, "My File-01"), "MY FILE-01");
        assert_eq!(convert(CaseMode::Lower, "My File-01"), "my file-01");
    }

    /// Title case is "a run of alphanumerics is one word". It splits on `_`, `-`, whitespace and
    /// any symbol (an apostrophe inside a word is the only exception, which
    /// `convert_case_title_keeps_words_together_across_apostrophes` looks at).
    #[test]
    fn convert_case_title_capitalizes_word_heads() {
        assert_eq!(
            convert(CaseMode::Title, "my_file-name report(final)"),
            "My_File-Name Report(Final)"
        );
    }

    /// The middle of a word is always dropped to lowercase (aligned even if the original was
    /// uppercase).
    #[test]
    fn convert_case_title_lowercases_rest_of_word() {
        assert_eq!(convert(CaseMode::Title, "IMG_FILE"), "Img_File");
    }

    /// A digit is alphanumeric, so it is part of a word. The character right after a digit does not
    /// become the start of a word.
    #[test]
    fn convert_case_title_treats_digits_as_word_characters() {
        assert_eq!(convert(CaseMode::Title, "file 2nd draft"), "File 2nd Draft");
    }

    /// It does not fail even when the start is a separator. The same for an empty string.
    #[test]
    fn convert_case_title_handles_leading_delimiter_and_empty() {
        assert_eq!(convert(CaseMode::Title, "_abc"), "_Abc");
        assert_eq!(convert(CaseMode::Title, ""), "");
    }

    /// An apostrophe inside a word does not split the word (it does not become `John'S`).
    /// Possessives and contractions appear normally in file names, so getting this wrong would be a
    /// conspicuous wrong conversion.
    #[test]
    fn convert_case_title_keeps_words_together_across_apostrophes() {
        assert_eq!(convert(CaseMode::Title, "john's photo"), "John's Photo");
        assert_eq!(convert(CaseMode::Title, "don't stop"), "Don't Stop");
        // The punctuation apostrophe (U+2019) is treated the same.
        assert_eq!(
            convert(CaseMode::Title, "it\u{2019}s fine"),
            "It\u{2019}s Fine"
        );
        // An apostrophe outside a word is a separator. The next alphanumeric becomes the start of a
        // word.
        assert_eq!(convert(CaseMode::Title, "'quoted word'"), "'Quoted Word'");
    }

    /// Lowercasing in title case also follows the same context rule as lowercase mode (the Greek
    /// final sigma). Lowercasing character by character would give `Οδοσ`, and results would
    /// disagree within the same dialog.
    #[test]
    fn convert_case_title_matches_lower_for_final_sigma() {
        assert_eq!(convert(CaseMode::Lower, "ΟΔΟΣ"), "οδος");
        assert_eq!(convert(CaseMode::Title, "ΟΔΟΣ ΑΘΗΝΑΣ"), "Οδος Αθηνας");
        // A two-letter word. Lowercasing only the rest excluding the first would leave no character
        // before the Σ, so the final condition would not hold and it would become `Ασ` (in Greek
        // `ως` `ας` `ος` and so on are frequent).
        assert_eq!(convert(CaseMode::Lower, "ΩΣ ΑΣ"), "ως ας");
        assert_eq!(convert(CaseMode::Title, "ΩΣ ΑΣ"), "Ως Ας");
    }

    /// Title case does not change its result when applied repeatedly (idempotent). This guarantees
    /// that names do not change in operations such as processing the same folder twice and applying
    /// it again to the result of the preview.
    ///
    /// `İ`(U+0130) stretches into `i` + a combining character when lowercased, so written naively,
    /// the second conversion would split a word there (`İStanbul` at the start of a word, `Şehi̇R`
    /// inside a word). For the exception, see
    /// `convert_case_title_is_not_idempotent_for_word_initial_sharp_s`.
    #[test]
    fn convert_case_title_is_idempotent() {
        for input in [
            "İSTANBUL",
            "ŞEHİR REHBERİ",
            "ΟΔΟΣ ΑΘΗΝΑΣ",
            "ΩΣ ΑΣ",
            "john's photo",
            "straße",
            "IMG_001",
            "写真 photo",
        ] {
            let once = convert(CaseMode::Title, input);
            assert_eq!(
                convert(CaseMode::Title, &once),
                once,
                "the result changed in the second conversion of {input:?}"
            );
        }
        assert_eq!(convert(CaseMode::Title, "İSTANBUL"), "İstanbul");
    }

    /// A known exception to idempotence: a character whose Uppercase_Mapping and Titlecase_Mapping
    /// differ at the start of a word. The std has no Titlecase_Mapping, so `ß` becomes `SS` (the
    /// Unicode default is `Ss`), and re-converting that `SS` drops it to `Ss`. `ß` does not appear
    /// at the start of a word in German, so there is no real harm, but the limit is made visible by
    /// a test (closing it would make this test fail, and it can be updated then).
    #[test]
    fn convert_case_title_is_not_idempotent_for_word_initial_sharp_s() {
        let once = convert(CaseMode::Title, "ßeta");
        assert_eq!(once, "SSeta");
        assert_eq!(convert(CaseMode::Title, &once), "Sseta");
    }

    /// Non-ASCII follows the Unicode rules. A case where one character expands into multiple
    /// characters (`ß` -> `SS`) is also passed through as is, and characters without case, such as
    /// Japanese, pass through.
    #[test]
    fn convert_case_handles_non_ascii() {
        assert_eq!(convert(CaseMode::Upper, "straße"), "STRASSE");
        assert_eq!(convert(CaseMode::Upper, "café"), "CAFÉ");
        assert_eq!(convert(CaseMode::Lower, "ÉCOLE"), "école");
        assert_eq!(convert(CaseMode::Title, "写真 photo"), "写真 Photo");
    }

    /// With the scope of only the name part, the case of the extension does not change
    /// ([`ExtensionScope`] is a common framework).
    #[test]
    fn plan_case_conversion_respects_extension_scope() {
        let batch = items(&[("C:\\d\\Photo.JPG", "Photo.JPG")]);
        let rule = ConvertCase {
            mode: CaseMode::Lower,
        };
        let stem = plan_ci(&batch, &rule, ExtensionScope::Stem, |_| false);
        assert_eq!(stem.entries[0].new_name, "photo.JPG");
        let full = plan_ci(&batch, &rule, ExtensionScope::FullName, |_| false);
        assert_eq!(full.entries[0].new_name, "photo.jpg");
    }

    /// On an FS that does not distinguish case, a rename that changes only case is "itself", so
    /// even in a situation where all existing paths exist, it does not become
    /// [`ConflictKind::ExistsOnDisk`] (the key of [`NameEquivalence::IgnoreCase`] ignores case).
    /// The same property for the replace rule is looked at by
    /// `plan_case_only_rename_is_ok_despite_exists`. **Almost all items go through this path** in
    /// [`ConvertCase`], so it is pinned down on the conversion rule side too.
    #[test]
    fn plan_case_only_change_is_not_existing_conflict() {
        let plan = plan_ci(
            &items(&[("C:\\d\\a.txt", "a.txt")]),
            &ConvertCase {
                mode: CaseMode::Upper,
            },
            ExtensionScope::FullName,
            |_| true,
        );
        assert_eq!(plan.entries[0].new_name, "A.TXT");
        assert_eq!(plan.entries[0].status, EntryStatus::Ok);
    }

    /// #970: On an FS that distinguishes case (`sftp://` and so on), a new name that changes only
    /// case is not itself. If an existing file with the same name (differing in case) exists, it is
    /// rejected as [`ConflictKind::ExistsOnDisk`], preventing the rename from failing at execution
    /// time (or, depending on the FTP server, silently overwriting).
    #[test]
    fn plan_case_only_change_is_existing_conflict_when_case_sensitive() {
        let existing = PathBuf::from("C:\\d\\A.TXT");
        let plan = build_plan(
            &items(&[("C:\\d\\a.txt", "a.txt")]),
            &ConvertCase {
                mode: CaseMode::Upper,
            },
            ExtensionScope::FullName,
            &NameEquivalence::Exact,
            |p| p == existing,
            &|_| TokenLookup::EMPTY,
        );
        assert_eq!(plan.entries[0].new_name, "A.TXT");
        assert_eq!(
            plan.entries[0].status,
            EntryStatus::Conflict(ConflictKind::ExistsOnDisk)
        );
        assert!(
            !plan.entries[0].is_applicable(),
            "is excluded from the targets of execution"
        );
        assert!(plan.has_conflicts(), "the preview shows a conflict");
    }

    /// A test-local [`FolderRules`]: a fixed rule and a custom folder key.
    struct TestFolders {
        rule: NameEquivalence,
        key: fn(&Path) -> String,
    }

    impl FolderRules for TestFolders {
        fn rule_at(&self, _path: &Path) -> NameEquivalence {
            self.rule
        }

        fn folder_key(&self, parent: &Path) -> String {
            (self.key)(parent)
        }
    }

    /// #3394: the same name in two folders whose names differ only in case (distinct folders
    /// inside a case-sensitive parent) is not a duplicate.
    ///
    /// Fails when: the parent is folded into the key, so `DIR\a.txt` -> `b.txt` and
    /// `dir\a.txt` -> `b.txt` are reported as `DuplicateInBatch`.
    #[test]
    fn plan_keeps_same_names_in_distinct_case_folders() {
        let folders = TestFolders {
            rule: NameEquivalence::IgnoreCaseAsWindows,
            key: |p| p.to_string_lossy().replace('\\', "/"),
        };
        let plan = build_plan(
            &items(&[
                ("C:\\x\\DIR\\a.txt", "a.txt"),
                ("C:\\x\\dir\\a.txt", "a.txt"),
            ]),
            &FixedStringReplace::new("a", "b"),
            ExtensionScope::Stem,
            &folders,
            |_| false,
            &|_| TokenLookup::EMPTY,
        );
        assert_eq!(plan.entries[0].status, EntryStatus::Ok);
        assert_eq!(plan.entries[1].status, EntryStatus::Ok);
    }

    /// #3394: one folder reached by two spellings still collides on a case-sensitive rule.
    ///
    /// Fails when: the parent spelling is used as the key, so the two `z.txt` targets (same
    /// folder, different spelling) are not reported as `DuplicateInBatch`.
    #[test]
    fn plan_flags_duplicate_across_two_spellings_of_one_folder() {
        let folders = TestFolders {
            rule: NameEquivalence::Exact,
            key: |p| p.to_string_lossy().replace('\\', "/").to_lowercase(),
        };
        let plan = build_plan(
            &items(&[
                ("C:\\x\\DIR\\a.txt", "a.txt"),
                ("C:\\x\\Dir\\c.txt", "c.txt"),
            ]),
            build_replace_rule(&ReplaceSpec {
                mode: SearchMode::Regex,
                search: "^.*$".to_string(),
                replace: "z".to_string(),
                ..ReplaceSpec::default()
            })
            .unwrap()
            .as_ref(),
            ExtensionScope::Stem,
            &folders,
            |_| false,
            &|_| TokenLookup::EMPTY,
        );
        for e in &plan.entries {
            assert_eq!(e.new_name, "z.txt");
            assert_eq!(
                e.status,
                EntryStatus::Conflict(ConflictKind::DuplicateInBatch)
            );
        }
    }

    /// #970: Existing collisions can be looked up even on a remote FS (`/`-separated).
    ///
    /// The new path of `build_plan` comes from `Path::join` and contains `\` (`/d` + `README.TXT`
    /// -> `/d\README.TXT`), so unless it is looked up in a set normalized with
    /// [`NameEquivalence::key`] as the dialog does, a collision would be missed merely because of
    /// the difference in separators. `sftp://` / `webdav://` handle paths of exactly this shape, so
    /// this is the acceptance condition of this Issue itself.
    #[test]
    fn plan_detects_existing_conflict_on_slash_separated_remote_paths() {
        use std::collections::HashSet;
        let case = NameEquivalence::Exact;
        // Equivalent to the dialog's `collect_existing` (a set in which the enumeration result is
        // normalized with the same key).
        let existing: HashSet<String> = ["/d/readme.txt", "/d/README.TXT"]
            .iter()
            .map(|p| case.key(Path::new(p)))
            .collect();
        let plan = build_plan(
            &items(&[("/d/readme.txt", "readme.txt")]),
            &ConvertCase {
                mode: CaseMode::Upper,
            },
            ExtensionScope::FullName,
            &case,
            |p| existing.contains(&case.key(p)),
            &|_| TokenLookup::EMPTY,
        );
        assert_eq!(plan.entries[0].new_name, "README.TXT");
        assert_eq!(
            plan.entries[0].status,
            EntryStatus::Conflict(ConflictKind::ExistsOnDisk)
        );
    }

    /// The normalization of separators also affects the case-insensitive decision. Even in a
    /// **normal** rename on a remote FS, an existing file of the same name can be looked up as an
    /// existing collision (a hole closed as a by-product of #970).
    #[test]
    fn plan_detects_existing_conflict_on_remote_paths_when_case_insensitive() {
        use std::collections::HashSet;
        let case = NameEquivalence::IgnoreCase;
        let existing: HashSet<String> = ["/d/a.txt", "/d/b.txt"]
            .iter()
            .map(|p| case.key(Path::new(p)))
            .collect();
        let plan = build_plan(
            &items(&[("/d/a.txt", "a.txt")]),
            &FixedStringReplace::new("a", "b"),
            ExtensionScope::Stem,
            &case,
            |p| existing.contains(&case.key(p)),
            &|_| TokenLookup::EMPTY,
        );
        assert_eq!(plan.entries[0].new_name, "b.txt");
        assert_eq!(
            plan.entries[0].status,
            EntryStatus::Conflict(ConflictKind::ExistsOnDisk)
        );
    }

    /// #970: Even on an FS that distinguishes case, if there is **no** existing file differing in
    /// case, it can run as before. Pins down that it is not an implementation that "uniformly
    /// prohibits case-only renames on an FS that distinguishes case".
    #[test]
    fn plan_case_only_change_is_ok_when_case_sensitive_and_target_absent() {
        let plan = build_plan(
            &items(&[("C:\\d\\a.txt", "a.txt")]),
            &ConvertCase {
                mode: CaseMode::Upper,
            },
            ExtensionScope::FullName,
            &NameEquivalence::Exact,
            // The old path itself exists, but the new name (differing in case) does not.
            |p| p == Path::new("C:\\d\\a.txt"),
            &|_| TokenLookup::EMPTY,
        );
        assert_eq!(plan.entries[0].status, EntryStatus::Ok);
    }

    /// Aligning names that coexisted differing in case to the same case makes them the same name on
    /// Windows, so it is a collision.
    #[test]
    fn plan_case_conversion_detects_batch_duplicates() {
        let plan = plan_ci(
            &items(&[("C:\\d\\a.txt", "a.txt"), ("C:\\d\\A.txt", "A.txt")]),
            &ConvertCase {
                mode: CaseMode::Upper,
            },
            ExtensionScope::FullName,
            |_| false,
        );
        for e in &plan.entries {
            assert_eq!(
                e.status,
                EntryStatus::Conflict(ConflictKind::DuplicateInBatch),
                "{} was not treated as a collision",
                e.old_name
            );
        }
    }

    // ---- build_plan: scope ----

    #[test]
    fn plan_stem_scope_preserves_extension() {
        let rule = FixedStringReplace::new("photo", "image");
        let plan = plan_ci(
            &items(&[("C:\\d\\photo.jpg", "photo.jpg")]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        assert_eq!(plan.entries[0].new_name, "image.jpg");
        assert_eq!(plan.entries[0].new_path, PathBuf::from("C:\\d\\image.jpg"));
        assert_eq!(plan.entries[0].status, EntryStatus::Ok);
    }

    #[test]
    fn plan_fullname_scope_touches_extension() {
        // With the whole name as the target, matches inside the extension are replaced too.
        let rule = FixedStringReplace::new("jpg", "jpeg");
        let plan = plan_ci(
            &items(&[("C:\\d\\a.jpg", "a.jpg")]),
            &rule,
            ExtensionScope::FullName,
            |_| false,
        );
        assert_eq!(plan.entries[0].new_name, "a.jpeg");
    }

    // ---- build_plan: status classification ----

    #[test]
    fn plan_marks_unchanged_when_name_is_identical() {
        let rule = FixedStringReplace::new("zzz", "yyy"); // does not hit
        let plan = plan_ci(
            &items(&[("C:\\d\\a.txt", "a.txt")]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        assert_eq!(plan.entries[0].status, EntryStatus::Unchanged);
        assert!(!plan.has_applicable());
    }

    #[test]
    fn plan_marks_invalid_name() {
        // `/` gets mixed in by the replacement -> an invalid name.
        let rule = FixedStringReplace::new("_", "/");
        let plan = plan_ci(
            &items(&[("C:\\d\\a_b.txt", "a_b.txt")]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        assert_eq!(
            plan.entries[0].status,
            EntryStatus::Conflict(ConflictKind::Invalid)
        );
        assert!(plan.has_conflicts());
    }

    #[test]
    fn plan_detects_duplicate_in_batch() {
        // The renamed item report_old.txt -> report.txt collides with report.txt, which stays
        // unchanged in the same position.
        let rule = FixedStringReplace::new("_old", "");
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\report_old.txt", "report_old.txt"),
                ("C:\\d\\report.txt", "report.txt"),
            ]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        // report_old.txt -> report.txt (the existing report.txt stays unchanged in the same
        // position)
        assert_eq!(
            plan.entries[0].status,
            EntryStatus::Conflict(ConflictKind::DuplicateInBatch)
        );
        assert_eq!(plan.entries[1].status, EntryStatus::Unchanged);
    }

    #[test]
    fn plan_detects_two_ok_entries_colliding() {
        // A case where two items are both renamed and end up with the same new name.
        let rule = FixedStringReplace::new("_draft", "");
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\a_draft.txt", "a_draft.txt"),
                ("C:\\d\\a.txt", "a.txt"),
            ]),
            &rule,
            ExtensionScope::Stem,
            // a.txt is Unchanged. a_draft.txt -> a.txt.
            |_| false,
        );
        assert_eq!(
            plan.entries[0].status,
            EntryStatus::Conflict(ConflictKind::DuplicateInBatch)
        );
    }

    #[test]
    fn plan_detects_exists_on_disk() {
        let rule = FixedStringReplace::new("draft", "final");
        let existing = PathBuf::from("C:\\d\\final.txt");
        let plan = plan_ci(
            &items(&[("C:\\d\\draft.txt", "draft.txt")]),
            &rule,
            ExtensionScope::Stem,
            |p| p == existing,
        );
        assert_eq!(
            plan.entries[0].status,
            EntryStatus::Conflict(ConflictKind::ExistsOnDisk)
        );
    }

    #[test]
    fn plan_identical_name_is_unchanged_even_if_exists() {
        // New name == old name is Unchanged (not Ok, so it is outside the exists check of the 3rd
        // pass).
        let rule = FixedStringReplace::new("a", "a"); // effectively no change
        let plan = plan_ci(
            &items(&[("C:\\d\\a.txt", "a.txt")]),
            &rule,
            ExtensionScope::Stem,
            |_| true, // treat everything as existing
        );
        assert_eq!(plan.entries[0].status, EntryStatus::Unchanged);
    }

    #[test]
    fn plan_case_only_rename_is_ok_despite_exists() {
        // A rename that changes only case (FILE.txt -> file.txt) goes through the Ok branch (new
        // name != old name). The new path matches its own old path when case is ignored, so even
        // with exists(new)=true it does not become ExistsOnDisk, thanks to the `case.key(new) !=
        // case.key(old)` guard of the 3rd pass.
        let rule = FixedStringReplace::new("FILE", "file");
        let new_path = PathBuf::from("C:\\d\\file.txt");
        let plan = plan_ci(
            &items(&[("C:\\d\\FILE.txt", "FILE.txt")]),
            &rule,
            ExtensionScope::Stem,
            // Even if the rename target (differing in case) is assumed to exist, it is itself, so
            // it is not treated as a collision.
            |p| p == new_path,
        );
        assert_eq!(plan.entries[0].new_name, "file.txt");
        assert_eq!(plan.entries[0].new_path, new_path);
        assert_eq!(plan.entries[0].status, EntryStatus::Ok);
    }

    #[test]
    fn plan_case_insensitive_duplicate() {
        // Windows does not distinguish case, so A.txt and a.txt are duplicates.
        let rule = FixedStringReplace::new("X", ""); // change only one of them
        let plan = plan_ci(
            &items(&[("C:\\d\\AX.txt", "AX.txt"), ("C:\\d\\a.txt", "a.txt")]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        // AX.txt -> A.txt, with a.txt Unchanged. A.txt and a.txt collide when case is ignored.
        assert_eq!(
            plan.entries[0].status,
            EntryStatus::Conflict(ConflictKind::DuplicateInBatch)
        );
    }

    /// #970: On an FS that distinguishes case, `A.txt` and `a.txt` are different, so they are not
    /// duplicates within the batch. Pins down that not only the 3rd pass but also the 2nd pass
    /// (duplicates within the batch) depends on capability.
    #[test]
    fn plan_case_differing_names_are_not_batch_duplicates_when_case_sensitive() {
        let rule = FixedStringReplace::new("X", "");
        let plan = build_plan(
            &items(&[("C:\\d\\AX.txt", "AX.txt"), ("C:\\d\\a.txt", "a.txt")]),
            &rule,
            ExtensionScope::Stem,
            &NameEquivalence::Exact,
            |_| false,
            &|_| TokenLookup::EMPTY,
        );
        assert_eq!(plan.entries[0].new_name, "A.txt");
        assert_eq!(plan.entries[0].status, EntryStatus::Ok);
        assert_eq!(plan.entries[1].status, EntryStatus::Unchanged);
    }

    // ---- apply_plan: execution ----

    /// Holds the concrete `Arc<MockFileSystem>` and, while passing it as `as Arc<dyn FileSystem>`,
    /// lets the call records be referenced directly (`FileSystem` has no `as_any`, so downcasting
    /// is not used).
    fn arc_mock(paths: Vec<&str>) -> Arc<MockFileSystem> {
        Arc::new(MockFileSystem::new(paths))
    }

    fn rename_calls(mock: &MockFileSystem) -> Vec<(PathBuf, String)> {
        mock.get_calls()
            .iter()
            .filter_map(|c| match c {
                CallLog::Rename(p, n) => Some((p.clone(), n.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn apply_plan_renames_only_applicable_entries() {
        let mock = arc_mock(vec![]);
        let fs: Arc<dyn FileSystem> = mock.clone();
        let rule = FixedStringReplace::new("old", "new");
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\old1.txt", "old1.txt"),
                ("C:\\d\\keep.txt", "keep.txt"), // Unchanged
                ("C:\\d\\old2.txt", "old2.txt"),
            ]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, None, None, None);
        assert!(outcome.is_full_success());
        assert_eq!(outcome.renamed_count(), 2);

        assert_eq!(
            rename_calls(&mock),
            vec![
                (PathBuf::from("C:\\d\\old1.txt"), "new1.txt".to_string()),
                (PathBuf::from("C:\\d\\old2.txt"), "new2.txt".to_string()),
            ]
        );
    }

    #[test]
    fn apply_plan_stops_on_error_and_keeps_partial_undo() {
        let mock = arc_mock(vec![]);
        // Make the second rename fail.
        mock.set_error(PathBuf::from("C:\\d\\b_old.txt"), "boom".to_string());
        let fs: Arc<dyn FileSystem> = mock.clone();
        let rule = FixedStringReplace::new("_old", "");
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\a_old.txt", "a_old.txt"),
                ("C:\\d\\b_old.txt", "b_old.txt"),
                ("C:\\d\\c_old.txt", "c_old.txt"),
            ]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, None, None, None);
        assert!(!outcome.is_full_success());
        // Only a_old succeeds, it stops at b_old, and c_old is not executed. Only the succeeded
        // part remains in the undo.
        assert_eq!(outcome.renamed_count(), 1);
        assert_eq!(outcome.undo.entries[0].old_name, "a_old.txt");
        assert_eq!(outcome.undo.entries[0].new_name, "a.txt");
    }

    /// #2346: The parent window of the elevation prompt (`owner`) reaches `rename_batch`.
    #[test]
    fn apply_plan_passes_owner_to_rename_batch() {
        let mock = arc_mock(vec![]);
        let fs: Arc<dyn FileSystem> = mock.clone();
        let rule = FixedStringReplace::new("_old", "");
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\a_old.txt", "a_old.txt"),
                ("C:\\d\\b_old.txt", "b_old.txt"),
            ]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, Some(0x1234), None, None);
        assert!(outcome.is_full_success());
        assert_eq!(
            *mock.rename_owners.lock().unwrap(),
            vec![Some(0x1234), Some(0x1234)]
        );
    }

    /// #2346: The default `rename_batch` (sequential) stops at the failure of the second one and
    /// does not call `rename` for the third.
    #[test]
    fn default_rename_batch_stops_at_first_failure() {
        let mock = arc_mock(vec![]);
        mock.set_error(PathBuf::from("C:\\d\\b.txt"), "boom".to_string());
        let fs: Arc<dyn FileSystem> = mock.clone();
        let outcome = fs.as_writable().unwrap().rename_batch(
            &items(&[
                ("C:\\d\\a.txt", "a2.txt"),
                ("C:\\d\\b.txt", "b2.txt"),
                ("C:\\d\\c.txt", "c2.txt"),
            ]),
            RenameIntent::NewName,
            None,
            None,
            None,
        );
        assert_eq!(outcome.renamed, vec![0]);
        assert!(outcome.error.is_some());
        let called: Vec<PathBuf> = mock
            .get_calls()
            .into_iter()
            .filter_map(|c| match c {
                CallLog::Rename(p, _) => Some(p),
                _ => None,
            })
            .collect();
        assert_eq!(
            called,
            vec![PathBuf::from("C:\\d\\a.txt"), PathBuf::from("C:\\d\\b.txt")]
        );
    }

    /// #2346: Only the `renamed` returned by the FS (0 and 2, with the first skipped) goes into the
    /// undo, and the error remains too.
    #[test]
    fn apply_plan_records_only_renamed_indices() {
        let mock = arc_mock(vec![]);
        *mock.rename_batch_script.lock().unwrap() = Some((vec![0, 2], "skipped".to_string()));
        let fs: Arc<dyn FileSystem> = mock.clone();
        let rule = FixedStringReplace::new("_old", "");
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\a_old.txt", "a_old.txt"),
                ("C:\\d\\b_old.txt", "b_old.txt"),
                ("C:\\d\\c_old.txt", "c_old.txt"),
            ]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, None, None, None);
        assert!(outcome.error.is_some());
        let names: Vec<&str> = outcome
            .undo
            .entries
            .iter()
            .map(|e| e.old_name.as_str())
            .collect();
        assert_eq!(names, vec!["a_old.txt", "c_old.txt"]);
    }

    /// An FS whose `rename_batch` returns the actual destinations (`actual_paths`) (a mimic of the
    /// local shell path; #2353). It uses no other methods.
    struct ActualDestFs {
        actual: HashMap<usize, PathBuf>,
    }

    impl FileSystem for ActualDestFs {
        fn list_directory(
            &self,
            _path: &Path,
            _sink: &mut dyn crate::domain::file_system::ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            Ok(())
        }
        fn exists(&self, _path: &Path) -> bool {
            false
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(Vec::new())
        }
        fn get_item(&self, _path: &Path) -> Result<crate::domain::FileItem, AppError> {
            Err(AppError::Unknown("unused".into()))
        }
        fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
            Some(self)
        }
    }

    impl crate::domain::file_system::WritableFileSystem for ActualDestFs {
        fn create_dir_impl(
            &self,
            _parent: &Path,
            _name: &str,
            _owner: Option<isize>,
        ) -> Result<PathBuf, AppError> {
            unreachable!()
        }
        fn delete_items(
            &self,
            _paths: &[PathBuf],
            _names: Option<&[String]>,
            _owner: Option<isize>,
            _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            _cancel: Option<&AtomicBool>,
        ) -> Result<Vec<crate::domain::file_system::TrashedItem>, AppError> {
            unreachable!()
        }
        #[allow(clippy::too_many_arguments)]
        fn copy_items(
            &self,
            _srcs: &[PathBuf],
            _names: Option<&[String]>,
            _dest_names: Option<&[Option<String>]>,
            _dest: &Path,
            _owner: Option<isize>,
            _conflict: &mut crate::domain::job_ui::ConflictResolver,
            _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            _cancel: Option<&AtomicBool>,
        ) -> Result<Vec<crate::domain::file_system::TransferDest>, AppError> {
            unreachable!()
        }
        #[allow(clippy::too_many_arguments)]
        fn move_items(
            &self,
            _srcs: &[PathBuf],
            _names: Option<&[String]>,
            _dest_names: Option<&[Option<String>]>,
            _dest: &Path,
            _owner: Option<isize>,
            _conflict: &mut crate::domain::job_ui::ConflictResolver,
            _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
            _cancel: Option<&AtomicBool>,
        ) -> Result<Vec<crate::domain::file_system::TransferDest>, AppError> {
            unreachable!()
        }
        fn duplicate_item(
            &self,
            _src: &Path,
            _dest_dir: &Path,
            _new_name: &str,
            _owner: Option<isize>,
            _cancel: Option<&AtomicBool>,
        ) -> (Option<PathBuf>, Result<(), AppError>) {
            unreachable!()
        }
        fn update_timestamps(
            &self,
            _path: &Path,
            _created: Option<std::time::SystemTime>,
            _modified: Option<std::time::SystemTime>,
            _accessed: Option<std::time::SystemTime>,
            _owner: Option<isize>,
        ) -> Result<(), AppError> {
            unreachable!()
        }
        fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
            unreachable!()
        }
        fn create_file(
            &self,
            _parent: &Path,
            _base: &str,
            _owner: Option<isize>,
        ) -> Result<PathBuf, AppError> {
            unreachable!()
        }
        fn rename(&self, _t: &Path, _n: &str, _o: Option<isize>) -> Result<(), AppError> {
            unreachable!()
        }
        fn rename_batch(
            &self,
            items: &[(PathBuf, String)],
            _intent: RenameIntent,
            _owner: Option<isize>,
            _cancel: Option<&AtomicBool>,
            _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        ) -> crate::domain::file_system::RenameBatchOutcome {
            crate::domain::file_system::RenameBatchOutcome {
                renamed: (0..items.len()).collect(),
                actual_paths: self.actual.clone(),
                error: None,
            }
        }
    }

    /// #2353: When the FS returns the actual destination (`b (2).txt`, which was attached to avoid
    /// a collision), the undo record holds that. With the planned `b.txt` as is, the undo would
    /// rename someone else's colliding file. An item without an actual destination follows the
    /// plan.
    #[test]
    fn apply_plan_records_actual_destination() {
        let rule = FixedStringReplace::new("_old", "");
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\a_old.txt", "a_old.txt"),
                ("C:\\d\\b_old.txt", "b_old.txt"),
            ]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let fs: Arc<dyn FileSystem> = Arc::new(ActualDestFs {
            actual: [(1, PathBuf::from("C:\\d\\b (2).txt"))].into(),
        });
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, None, None, None);
        assert!(outcome.is_full_success());
        let e = &outcome.undo.entries;
        assert_eq!(e[0].new_path, PathBuf::from("C:\\d\\a.txt"));
        assert_eq!(e[0].new_name, "a.txt");
        assert_eq!(e[1].new_path, PathBuf::from("C:\\d\\b (2).txt"));
        assert_eq!(e[1].new_name, "b (2).txt");
    }

    /// #2353: On an FS that returns no actual destination (the default sequential implementation),
    /// it follows the plan.
    #[test]
    fn apply_plan_keeps_planned_destination_without_actual() {
        let mock = arc_mock(vec![]);
        let fs: Arc<dyn FileSystem> = mock.clone();
        let rule = FixedStringReplace::new("_old", "");
        let plan = plan_ci(
            &items(&[("C:\\d\\a_old.txt", "a_old.txt")]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, None, None, None);
        assert_eq!(
            outcome.undo.entries[0].new_path,
            PathBuf::from("C:\\d\\a.txt")
        );
        assert_eq!(outcome.undo.entries[0].new_name, "a.txt");
    }

    /// Progress notification (a #935 review finding). At the start it sends `processed_items == 0`
    /// once to have the progress dialog created, and after that it sends the completed counts.
    /// Without this the dialog = the means of canceling would not appear, and a bulk rename of a
    /// large number of items could not be interrupted.
    #[test]
    fn apply_plan_reports_progress_for_each_item() {
        use std::sync::Mutex;
        let mock = arc_mock(vec![]);
        let fs: Arc<dyn FileSystem> = mock.clone();
        let rule = FixedStringReplace::new("old", "new");
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\old1.txt", "old1.txt"),
                ("C:\\d\\keep.txt", "keep.txt"), // Unchanged: not included in the progress denominator
                ("C:\\d\\old2.txt", "old2.txt"),
            ]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );

        let seen: Mutex<Vec<(usize, usize, String)>> = Mutex::new(Vec::new());
        let sink = |info: ProgressInfo| {
            seen.lock().unwrap().push((
                info.total_items,
                info.processed_items,
                info.current_item_name,
            ));
        };
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, None, None, Some(&sink));
        assert!(outcome.is_full_success());

        // The denominator is the 2 execution targets (Ok). The first is the notification for item 0
        // (for creating the dialog).
        assert_eq!(
            seen.into_inner().unwrap(),
            vec![
                (2, 0, String::new()),
                (2, 1, "new1.txt".to_string()),
                (2, 2, "new2.txt".to_string()),
            ]
        );
    }

    #[test]
    fn apply_plan_honors_cancellation() {
        let fs: Arc<dyn FileSystem> = arc_mock(vec![]);
        let cancel = AtomicBool::new(true);
        let rule = FixedStringReplace::new("old", "new");
        let plan = plan_ci(
            &items(&[("C:\\d\\old.txt", "old.txt")]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, None, Some(&cancel), None);
        assert!(matches!(outcome.error, Some(AppError::OperationCancelled)));
        assert_eq!(outcome.renamed_count(), 0);
    }

    // ---- Bulk Undo / Redo ----

    #[test]
    fn batch_undo_reverses_all_renames() {
        let mock = arc_mock(vec![]);
        let fs: Arc<dyn FileSystem> = mock.clone();
        let rule = FixedStringReplace::new("old", "new");
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\old1.txt", "old1.txt"),
                ("C:\\d\\old2.txt", "old2.txt"),
            ]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, None, None, None);
        assert_eq!(outcome.renamed_count(), 2);

        // Bulk undo: restores new_path -> old_name in reverse order.
        outcome.undo.apply_undo(&fs).expect("undo ok");

        // 2 forward + 2 undo (reverse order: new2 -> old2, new1 -> old1).
        assert_eq!(
            rename_calls(&mock),
            vec![
                (PathBuf::from("C:\\d\\old1.txt"), "new1.txt".to_string()),
                (PathBuf::from("C:\\d\\old2.txt"), "new2.txt".to_string()),
                (PathBuf::from("C:\\d\\new2.txt"), "old2.txt".to_string()),
                (PathBuf::from("C:\\d\\new1.txt"), "old1.txt".to_string()),
            ]
        );
    }

    #[test]
    fn batch_redo_reapplies_all_renames() {
        let mock = arc_mock(vec![]);
        let fs: Arc<dyn FileSystem> = mock.clone();
        let rule = FixedStringReplace::new("old", "new");
        let plan = plan_ci(
            &items(&[("C:\\d\\old1.txt", "old1.txt")]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, None, None, None);
        outcome.undo.apply_redo(&fs).expect("redo ok");

        // Forward + redo (re-applying old_path -> new_name).
        assert_eq!(
            rename_calls(&mock),
            vec![
                (PathBuf::from("C:\\d\\old1.txt"), "new1.txt".to_string()),
                (PathBuf::from("C:\\d\\old1.txt"), "new1.txt".to_string()),
            ]
        );
    }

    // ---- Plan representation of Undo/Redo (#935: an adapter for submitting to the existing
    // request_batch_rename) ----

    /// Common setup that runs 2 renames and returns their inverse-operation list.
    fn two_rename_undo() -> (Arc<MockFileSystem>, BatchRenameUndo) {
        let mock = arc_mock(vec![]);
        let fs: Arc<dyn FileSystem> = mock.clone();
        let rule = FixedStringReplace::new("old", "new");
        let plan = plan_ci(
            &items(&[
                ("C:\\d\\old1.txt", "old1.txt"),
                ("C:\\d\\old2.txt", "old2.txt"),
            ]),
            &rule,
            ExtensionScope::Stem,
            |_| false,
        );
        let outcome = apply_plan(&fs, &plan, RenameIntent::NewName, None, None, None);
        assert_eq!(outcome.renamed_count(), 2);
        (mock, outcome.undo)
    }

    #[test]
    fn to_undo_plan_reverses_direction_and_order() {
        let (_mock, undo) = two_rename_undo();
        let plan = undo.to_undo_plan();

        // All items are execution targets, in the same reverse order as apply_undo (new2 -> old2,
        // new1 -> old1).
        assert!(plan.entries.iter().all(|e| e.status == EntryStatus::Ok));
        let steps: Vec<(PathBuf, String)> = plan
            .entries
            .iter()
            .map(|e| (e.old_path.clone(), e.new_name.clone()))
            .collect();
        assert_eq!(
            steps,
            vec![
                (PathBuf::from("C:\\d\\new2.txt"), "old2.txt".to_string()),
                (PathBuf::from("C:\\d\\new1.txt"), "old1.txt".to_string()),
            ]
        );
    }

    #[test]
    fn to_redo_plan_reapplies_forward_in_order() {
        let (_mock, undo) = two_rename_undo();
        let plan = undo.to_redo_plan();

        assert!(plan.entries.iter().all(|e| e.status == EntryStatus::Ok));
        let steps: Vec<(PathBuf, String)> = plan
            .entries
            .iter()
            .map(|e| (e.old_path.clone(), e.new_name.clone()))
            .collect();
        assert_eq!(
            steps,
            vec![
                (PathBuf::from("C:\\d\\old1.txt"), "new1.txt".to_string()),
                (PathBuf::from("C:\\d\\old2.txt"), "new2.txt".to_string()),
            ]
        );
    }

    /// Via the plan (`apply_plan`), it also produces the same rename sequence as calling
    /// `apply_undo` directly. The basis for the undo stack being able to reuse
    /// `request_batch_rename` rather than a dedicated job.
    #[test]
    fn undo_plan_execution_matches_apply_undo() {
        let (mock, undo) = two_rename_undo();
        let fs: Arc<dyn FileSystem> = mock.clone();

        let outcome = apply_plan(
            &fs,
            &undo.to_undo_plan(),
            RenameIntent::RestoreName,
            None,
            None,
            None,
        );
        assert!(outcome.is_full_success());

        // After the 2 forward ones, the 2 reverse restores follow.
        assert_eq!(
            rename_calls(&mock),
            vec![
                (PathBuf::from("C:\\d\\old1.txt"), "new1.txt".to_string()),
                (PathBuf::from("C:\\d\\old2.txt"), "new2.txt".to_string()),
                (PathBuf::from("C:\\d\\new2.txt"), "old2.txt".to_string()),
                (PathBuf::from("C:\\d\\new1.txt"), "old1.txt".to_string()),
            ]
        );
    }

    #[test]
    fn empty_undo_produces_empty_plans() {
        let undo = BatchRenameUndo::default();
        assert!(!undo.to_undo_plan().has_applicable());
        assert!(!undo.to_redo_plan().has_applicable());
    }

    // ---- Metadata tokens (#2573) ----

    use crate::application::rename_tokens::{ItemFacts, PathNames, Scanned};
    use crate::domain::item_metadata::ItemMetadata;

    fn titled(title: &str) -> ItemMetadata {
        ItemMetadata {
            title: Some(title.to_string()),
            ..ItemMetadata::default()
        }
    }

    fn facts(m: ItemMetadata) -> ItemFacts {
        ItemFacts {
            metadata: Some(std::sync::Arc::new(m)),
            ..ItemFacts::default()
        }
    }

    fn ready(f: &ItemFacts) -> TokenLookup<'_> {
        TokenLookup::scanned(Scanned::Ready(Some(f)))
    }

    const PENDING: TokenLookup<'static> = TokenLookup {
        names: PathNames {
            parent: None,
            grandparent: None,
        },
        scanned: Scanned::Pending,
        item: None,
    };

    /// One transformation through `build_replace_rule`, with metadata that holds only a title.
    fn apply_titled(spec: &ReplaceSpec, input: &str, title: &str) -> String {
        let f = facts(titled(title));
        build_replace_rule(spec)
            .expect("valid pattern")
            .apply_with(input, 0, &ready(&f))
            .expect("value available")
    }

    fn plan_with_metas(
        items: &[(PathBuf, String)],
        rule: &dyn RenameRule,
        metas: &[Option<ItemMetadata>],
    ) -> RenamePlan {
        let facts: Vec<Option<ItemFacts>> = metas.iter().cloned().map(|m| m.map(facts)).collect();
        build_plan(
            items,
            rule,
            ExtensionScope::Stem,
            &NameEquivalence::IgnoreCase,
            |_| false,
            &|i| TokenLookup::scanned(Scanned::Ready(facts[i].as_ref())),
        )
    }

    #[test]
    fn missing_value_is_skipped_not_blocking() {
        let rule = build_replace_rule(&spec(SearchMode::Fixed, "_", "{title}", false)).unwrap();
        let plan = plan_with_metas(
            &items(&[("C:\\d\\p_1.txt", "p_1.txt"), ("C:\\d\\p_2.txt", "p_2.txt")]),
            rule.as_ref(),
            &[Some(titled("T")), None],
        );
        assert_eq!(plan.entries[0].new_name, "pT1.txt");
        assert_eq!(plan.entries[0].status, EntryStatus::Ok);
        assert_eq!(plan.entries[1].status, EntryStatus::MissingValue);
        assert_eq!(plan.entries[1].new_name, "p_2.txt");
        assert_eq!(plan.entries[1].new_path, PathBuf::from("C:\\d\\p_2.txt"));
        assert!(!plan.entries[1].is_applicable());
        assert!(
            !plan.has_conflicts(),
            "a skip is not counted as a collision"
        );
        assert!(!plan.has_pending());
        assert!(plan.has_applicable());
        assert_eq!(plan.skipped_count(), 1);
    }

    /// An item that does not match the search does not use the replacement string, so whether the
    /// value is missing or still being read it stays "no change" (it is not displayed as "no value
    /// (skipped)" or "being read").
    #[test]
    fn unmatched_item_is_unchanged_regardless_of_metadata() {
        for mode in [SearchMode::Fixed, SearchMode::Wildcard, SearchMode::Regex] {
            let rule = build_replace_rule(&spec(mode, "IMG*", "{title}", true)).unwrap();
            let plan = plan_with_metas(
                &items(&[("C:\\d\\memo.txt", "memo.txt")]),
                rule.as_ref(),
                &[None],
            );
            assert_eq!(plan.entries[0].status, EntryStatus::Unchanged, "{mode:?}");
            let plan = build_plan(
                &items(&[("C:\\d\\memo.txt", "memo.txt")]),
                rule.as_ref(),
                ExtensionScope::Stem,
                &NameEquivalence::IgnoreCase,
                |_| false,
                &|_| PENDING,
            );
            assert_eq!(plan.entries[0].status, EntryStatus::Unchanged, "{mode:?}");
            assert!(!plan.has_pending(), "{mode:?}");
        }
    }

    #[test]
    fn pending_blocks_execution() {
        let rule = build_replace_rule(&spec(SearchMode::Fixed, "_", "{title}", false)).unwrap();
        let f = facts(titled("T"));
        let plan = build_plan(
            &items(&[("C:\\d\\p_1.txt", "p_1.txt"), ("C:\\d\\p_2.txt", "p_2.txt")]),
            rule.as_ref(),
            ExtensionScope::Stem,
            &NameEquivalence::IgnoreCase,
            |_| false,
            &|i| {
                if i == 0 { ready(&f) } else { PENDING }
            },
        );
        assert!(plan.has_pending());
        assert_eq!(plan.entries[1].status, EntryStatus::Pending);
        assert!(!plan.entries[1].is_applicable());
        assert_eq!(plan.entries[1].new_name, "p_2.txt");
        assert!(!plan.has_conflicts());
        assert_eq!(plan.skipped_count(), 0);
    }

    #[test]
    fn skipped_item_still_occupies_its_name() {
        let rule = build_replace_rule(&spec(SearchMode::Regex, "^(keep|other)$", "{title}", false))
            .unwrap();
        let plan = plan_with_metas(
            &items(&[
                ("C:\\d\\keep.txt", "keep.txt"),
                ("C:\\d\\other.txt", "other.txt"),
            ]),
            rule.as_ref(),
            &[None, Some(titled("keep"))],
        );
        assert_eq!(plan.entries[0].status, EntryStatus::MissingValue);
        assert_eq!(plan.entries[1].new_name, "keep.txt");
        assert_eq!(
            plan.entries[1].status,
            EntryStatus::Conflict(ConflictKind::DuplicateInBatch)
        );
    }

    #[test]
    fn regex_mode_escapes_dollar_in_values() {
        let s = spec(SearchMode::Regex, r"(\d+)", "{title}", false);
        assert_eq!(apply_titled(&s, "p1", "a$1"), "pa$1");
        // A `$1` written by the user is a capture reference as before.
        let s = spec(SearchMode::Regex, r"(\d+)", "[$1]{title}", false);
        assert_eq!(apply_titled(&s, "p1", "a$1"), "p[1]a$1");
    }

    /// Even when a token is written right after a capture reference, the reference is not
    /// concatenated with the value into a different name (this prevents `$1` + `Sunset` -> a group
    /// named `$1Sunset` -> empty).
    #[test]
    fn regex_capture_ref_followed_by_token_keeps_the_ref() {
        let s = spec(SearchMode::Regex, r"^(\d+)_.*", "$1{title}", false);
        assert_eq!(apply_titled(&s, "001_x", "Sunset"), "001Sunset");
        // The same for a named reference.
        let s = spec(SearchMode::Regex, r"^(?P<n>\d+)_.*", "$n-{title}", false);
        assert_eq!(apply_titled(&s, "001_x", "S"), "001-S");
        // Even when a value comes right after a lone `$`, it does not become a reference.
        let s = spec(SearchMode::Regex, r"x", "a$ {title}", false);
        assert_eq!(apply_titled(&s, "x", "T"), "a$ T");
        let s = spec(SearchMode::Regex, r"x", "a$${title}x$", false);
        assert_eq!(apply_titled(&s, "x", "T"), "a$Tx$");
        let s = spec(SearchMode::Regex, r"x", "a$-{title}", false);
        assert_eq!(apply_titled(&s, "x", "T"), "a$-T");
    }

    /// `${title}` in regular expression mode is a named capture reference, not a token (it does not
    /// change the meaning of existing presets). `$${title}` is an escaped `$` plus a token.
    #[test]
    fn regex_dollar_brace_is_capture_not_token() {
        let s = spec(SearchMode::Regex, r"^(?P<title>.+)_x$", "${title}!", false);
        let rule = build_replace_rule(&s).unwrap();
        assert!(!rule.needs_scan(), "`${{title}}` is a reference");
        assert_eq!(rule.apply("abc_x", 0), "abc!");
        let s = spec(SearchMode::Regex, r"x", "$${title}", false);
        assert!(build_replace_rule(&s).unwrap().needs_scan());
        assert_eq!(apply_titled(&s, "x", "T"), "$T");
        // In fixed and wildcard modes `$` is always a literal, so `${title}` is a `$` plus a token.
        let s = spec(SearchMode::Fixed, "x", "${title}", true);
        assert_eq!(apply_titled(&s, "x", "T"), "$T");
    }

    /// A regular expression replacement string that contains no tokens gives the same result as
    /// before even after normalization.
    #[test]
    fn regex_replacement_without_tokens_is_unchanged_by_normalization() {
        for (search, replace, input, want) in [
            (r"(\d+)_(\w+)", "${2}_${1}", "12_ab", "ab_12"),
            (r"(\d+)", "<$1>", "a7", "a<7>"),
            (r"(\d+)", "$$1", "a7", "a$1"),
            (r"(\d+)", "a$", "7", "a$"),
            (r"(\d+)", "$1_", "7", ""), // `$1_` is, as before, "the name `1_`", so empty
        ] {
            let s = spec(SearchMode::Regex, search, replace, false);
            assert_eq!(
                build_replace_rule(&s).unwrap().apply(input, 0),
                want,
                "{replace}"
            );
        }
    }

    #[test]
    fn wildcard_value_with_star_is_literal() {
        let s = spec(SearchMode::Wildcard, "*_x", "[*]{title}", false);
        // The `$` of a value is escaped, and `*` / `?` become `_` by normalization. The `*` in a
        // literal part becomes a reference.
        assert_eq!(apply_titled(&s, "foo_x", "c$1d*e"), "[foo]c$1d_e");
        // The `$` in a literal part stays as it is.
        let s = spec(SearchMode::Wildcard, "*_x", "$*{title}", false);
        assert_eq!(apply_titled(&s, "foo_x", "t"), "$foot");
        // The counter is shared across tokens.
        let s = spec(SearchMode::Wildcard, "*_*", "*{title}*", false);
        assert_eq!(apply_titled(&s, "a_b", "T"), "aTb");
    }

    #[test]
    fn fixed_mode_inserts_value_verbatim() {
        for ci in [false, true] {
            let s = spec(SearchMode::Fixed, "x", "{title}", ci);
            assert_eq!(apply_titled(&s, "xx", "a$1"), "a$1a$1");
        }
    }

    #[test]
    fn sequence_prefix_expands_tokens() {
        let rule = seq("{title}_", "-{pages}", 1, 1, 2);
        assert!(rule.needs_scan());
        let f = facts(ItemMetadata {
            page_count: Some(7),
            ..titled("T")
        });
        assert_eq!(rule.apply_with("ignored", 2, &ready(&f)).unwrap(), "T_03-7");
        let only_title = facts(titled("T"));
        assert_eq!(
            rule.apply_with("ignored", 0, &ready(&only_title)),
            Err(TokenUnavailable::Missing)
        );
        assert_eq!(
            rule.apply_with("ignored", 0, &PENDING),
            Err(TokenUnavailable::Pending)
        );
    }

    #[test]
    fn rules_without_tokens_do_not_use_metadata() {
        for replace in ["b", "{foo}", "{", "$1"] {
            let rule = build_replace_rule(&spec(SearchMode::Regex, "a", replace, false)).unwrap();
            assert!(!rule.needs_scan(), "{replace}");
        }
        for mode in [SearchMode::Fixed, SearchMode::Wildcard, SearchMode::Regex] {
            assert!(
                !build_replace_rule(&spec(mode, "a", "b", false))
                    .unwrap()
                    .needs_scan()
            );
            assert!(
                build_replace_rule(&spec(mode, "a", "{width}", true))
                    .unwrap()
                    .needs_scan()
            );
        }
        assert!(!seq("p", "s", 1, 1, 2).needs_scan());
        assert!(
            !ConvertCase {
                mode: CaseMode::Upper
            }
            .needs_scan()
        );
        // An empty search string stays untransformed even if the replacement string has a token
        // (and no metadata is needed either).
        assert!(
            !build_replace_rule(&spec(SearchMode::Fixed, "", "{title}", false))
                .unwrap()
                .needs_scan()
        );
        // An invalid format is a PatternError.
        assert!(build_replace_rule(&spec(SearchMode::Fixed, "a", "{taken:%Q}", false)).is_err());
    }

    // ---- Date and location tokens (#1370) ----

    fn in_trip<'a>(scanned: Scanned<'a>) -> TokenLookup<'a> {
        TokenLookup {
            names: PathNames {
                parent: Some("Trip"),
                grandparent: None,
            },
            scanned,
            item: None,
        }
    }

    /// Failing condition: a rule with only `{parent}` requests a background read / becomes "being
    /// read" while reading / falls into the fixed-string optimization (which does not interpret
    /// tokens) and leaves `{parent}` as characters.
    #[test]
    fn parent_only_rule_needs_no_scan_and_expands_while_pending() {
        for (mode, search, replace) in [
            (SearchMode::Fixed, "IMG", "{parent}"),
            // A wildcard is a whole match, so the rest is received with `*` and written back.
            (SearchMode::Wildcard, "IMG*", "{parent}*"),
            (SearchMode::Regex, "IMG", "{parent}"),
        ] {
            let rule = build_replace_rule(&spec(mode, search, replace, false)).unwrap();
            assert!(!rule.needs_scan(), "{mode:?}");
            let plan = build_plan(
                &items(&[("C:\\Trip\\IMG_1.jpg", "IMG_1.jpg")]),
                rule.as_ref(),
                ExtensionScope::Stem,
                &NameEquivalence::IgnoreCase,
                |_| false,
                &|_| in_trip(Scanned::Pending),
            );
            assert_eq!(plan.entries[0].status, EntryStatus::Ok, "{mode:?}");
            assert_eq!(plan.entries[0].new_name, "Trip_1.jpg", "{mode:?}");
        }
        let seq_rule = seq("{parent}_", "", 1, 1, 2);
        assert!(!seq_rule.needs_scan());
        assert_eq!(
            seq_rule
                .apply_with("x", 0, &in_trip(Scanned::Pending))
                .unwrap(),
            "Trip_01"
        );
    }

    /// Failing condition: when the counter prefix has no value, it returns "no value" without
    /// looking at the suffix being read (the contract that being read takes priority breaks between
    /// the prefix and the suffix).
    #[test]
    fn sequence_pending_suffix_wins_over_missing_prefix() {
        let rule = seq("{grandparent}", "{modified:%Y}", 1, 1, 0);
        assert!(rule.needs_scan());
        assert!(rule.needs_fs_times());
        assert!(
            !build_replace_rule(&spec(SearchMode::Fixed, "a", "{taken}", false))
                .unwrap()
                .needs_fs_times()
        );
        assert!(
            build_replace_rule(&spec(SearchMode::Regex, "a", "{created}", false))
                .unwrap()
                .needs_fs_times()
        );
        assert_eq!(
            rule.apply_with("x", 0, &in_trip(Scanned::Pending)),
            Err(TokenUnavailable::Pending)
        );
        assert_eq!(
            rule.apply_with("x", 0, &in_trip(Scanned::Ready(None))),
            Err(TokenUnavailable::Missing)
        );
    }

    /// Failing condition: `{modified:…}` in the counter prefix is not expanded with each item's
    /// modification date.
    #[test]
    fn sequence_prefix_uses_modified_time() {
        use chrono::TimeZone;
        let rule = seq("{modified:%Y%m%d}_", "", 1, 1, 0);
        let f = ItemFacts {
            modified: Some(
                chrono::Local
                    .with_ymd_and_hms(2024, 1, 2, 3, 4, 5)
                    .unwrap()
                    .into(),
            ),
            ..ItemFacts::default()
        };
        assert_eq!(rule.apply_with("x", 0, &ready(&f)).unwrap(), "20240102_1");
    }

    // ---- Composed rule (#1386) ----

    fn compose(
        spec: &ComposeSpec,
        items: &[(PathBuf, String)],
        scope: ExtensionScope,
    ) -> ComposedRule {
        ComposedRule::build(spec, items, scope, &|_| TokenLookup::EMPTY).expect("valid spec")
    }

    fn new_names(
        spec: &ComposeSpec,
        items: &[(PathBuf, String)],
        scope: ExtensionScope,
    ) -> Vec<String> {
        let rule = compose(spec, items, scope);
        plan_ci(items, &rule, scope, |_| false)
            .entries
            .into_iter()
            .map(|e| e.new_name)
            .collect()
    }

    /// Failing condition: any of the name template, replacement and case conversion does not take
    /// effect at the same time (the Issue's example "date + counter + lowercase extension" cannot
    /// be built in one go).
    #[test]
    fn composed_applies_all_steps_at_once() {
        use chrono::TimeZone;
        let items = items(&[
            ("C:\\d\\Report A.TXT", "Report A.TXT"),
            ("C:\\d\\Report B.TXT", "Report B.TXT"),
        ]);
        let spec = ComposeSpec {
            template: "{counter}_{name}".into(),
            replace: spec(SearchMode::Fixed, " ", "_", false),
            counter: CounterDefaults {
                start: 1,
                step: 1,
                width: 2,
            },
            case: Some(CaseMode::Lower),
            ..ComposeSpec::default()
        };
        assert_eq!(
            new_names(&spec, &items, ExtensionScope::FullName),
            vec!["01_report_a.txt", "02_report_b.txt"]
        );

        let f = ItemFacts {
            modified: Some(
                chrono::Local
                    .with_ymd_and_hms(2024, 1, 2, 3, 4, 5)
                    .unwrap()
                    .into(),
            ),
            ..ItemFacts::default()
        };
        let spec = ComposeSpec {
            template: "{modified:%Y%m%d}_{counter}{ext}".into(),
            case: Some(CaseMode::Lower),
            ..ComposeSpec::default()
        };
        let rule =
            ComposedRule::build(&spec, &items, ExtensionScope::FullName, &|_| ready(&f)).unwrap();
        assert!(rule.needs_fs_times());
        let plan = build_plan(
            &items,
            &rule,
            ExtensionScope::FullName,
            &NameEquivalence::IgnoreCase,
            |_| false,
            &|_| ready(&f),
        );
        let names: Vec<&str> = plan.entries.iter().map(|e| e.new_name.as_str()).collect();
        assert_eq!(names, vec!["20240102_1.txt", "20240102_2.txt"]);
    }

    /// Failing condition: the replacement looks at the original name instead of the result of the
    /// name template (the order of stages breaks), or `{name}` in the replacement string points at
    /// an intermediate name instead of the original name.
    #[test]
    fn replace_sees_template_output() {
        let items = items(&[("C:\\d\\a.txt", "a.txt")]);
        let spec = ComposeSpec {
            template: "x_{name}".into(),
            replace: spec(SearchMode::Regex, "^x_", "[{name}]", false),
            ..ComposeSpec::default()
        };
        assert_eq!(
            new_names(&spec, &items, ExtensionScope::Stem),
            vec!["[a]a.txt"]
        );
    }

    /// When the extension is not included in the target (`Stem`), `build_plan` re-attaches the
    /// extension to the result, so `{ext}` in the name template would be doubled. `{ext}` is for
    /// when the extension is included (`FullName`).
    ///
    /// Failing condition: with `Stem`, `{ext}` stops being doubled (the behavior of re-attaching
    /// changes), or with `FullName`, `{ext}` drops the extension / adds one extra.
    #[test]
    fn ext_token_doubles_extension_under_stem_scope() {
        let items = items(&[("C:\\d\\a.txt", "a.txt")]);
        let stem = ComposeSpec {
            template: "{name}{ext}".into(),
            ..ComposeSpec::default()
        };
        assert_eq!(
            new_names(&stem, &items, ExtensionScope::Stem),
            vec!["a.txt.txt"]
        );
        let full = ComposeSpec {
            template: "{counter}{ext}".into(),
            ..ComposeSpec::default()
        };
        assert_eq!(
            new_names(&full, &items, ExtensionScope::FullName),
            vec!["1.txt"]
        );
        let same = ComposeSpec {
            template: "{name}".into(),
            ..ComposeSpec::default()
        };
        assert_eq!(
            new_names(&same, &items, ExtensionScope::FullName),
            vec!["a.txt"]
        );
    }

    /// Failing condition: the automatic padding decides the width by the digits of the original
    /// name rather than the name after the name template and replacement (the digits added by
    /// `{name}{counter}` are not aligned).
    #[test]
    fn auto_pad_uses_intermediate_names() {
        let items = items(&[("C:\\d\\a.txt", "a.txt"), ("C:\\d\\b.txt", "b.txt")]);
        let spec = ComposeSpec {
            template: "{name}{counter}".into(),
            counter: CounterDefaults {
                start: 9,
                step: 91,
                width: 0,
            },
            pad: Some(PadSpec {
                target: NumberTarget::All,
                width: PadWidth::Auto,
            }),
            ..ComposeSpec::default()
        };
        assert_eq!(
            new_names(&spec, &items, ExtensionScope::Stem),
            vec!["a009.txt", "b100.txt"]
        );
    }

    /// Failing condition: the default input (template `{name}`, empty search field, no padding and
    /// no case change) changes the name, or an empty name template field is read as "erase the
    /// name".
    #[test]
    fn identity_spec_changes_nothing() {
        let items = items(&[("C:\\d\\a.txt", "a.txt"), ("C:\\d\\B 1.JPG", "B 1.JPG")]);
        for template in [DEFAULT_NAME_TEMPLATE, ""] {
            let spec = ComposeSpec {
                template: template.into(),
                ..ComposeSpec::default()
            };
            let rule = compose(&spec, &items, ExtensionScope::FullName);
            assert!(!rule.needs_scan());
            let plan = plan_ci(&items, &rule, ExtensionScope::FullName, |_| false);
            assert!(
                plan.entries
                    .iter()
                    .all(|e| e.status == EntryStatus::Unchanged),
                "{template:?}"
            );
        }
    }

    /// Failing condition: the default of the "Counter" row is not applied to `{counter}` in the
    /// replacement string, or the numbering does not follow the order of the list.
    #[test]
    fn counter_usable_in_replacement() {
        let items = items(&[
            ("C:\\d\\IMG_a.jpg", "IMG_a.jpg"),
            ("C:\\d\\IMG_b.jpg", "IMG_b.jpg"),
        ]);
        let spec = ComposeSpec {
            replace: spec(SearchMode::Fixed, "IMG", "P{counter}", false),
            counter: CounterDefaults {
                start: 5,
                step: 5,
                width: 3,
            },
            ..ComposeSpec::default()
        };
        assert_eq!(
            new_names(&spec, &items, ExtensionScope::Stem),
            vec!["P005_a.jpg", "P010_b.jpg"]
        );
    }

    /// Failing condition: when only one of the stages needs a background read, the composed rule
    /// answers that it does not (the dialog does not start reading, and it stays "being read" or no
    /// value forever).
    #[test]
    fn composed_needs_scan_is_union() {
        let with = |template: &str, replace: &str| {
            compose(
                &ComposeSpec {
                    template: template.into(),
                    replace: spec(SearchMode::Fixed, "a", replace, false),
                    ..ComposeSpec::default()
                },
                &[],
                ExtensionScope::Stem,
            )
        };
        assert!(with("{title}", "b").needs_scan());
        assert!(with("{name}", "{title}").needs_scan());
        assert!(!with("{name}_{counter}{parent}", "{name}").needs_scan());
        assert!(with("{created}", "b").needs_fs_times());
        assert!(with("{name}", "{modified}").needs_fs_times());
        assert!(!with("{taken}", "{title}").needs_fs_times());
    }

    /// Failing condition: "being read" or no value of the name template is swallowed by a later
    /// stage.
    #[test]
    fn pending_and_missing_propagate_through_pipeline() {
        let items = items(&[("C:\\d\\a.txt", "a.txt")]);
        let spec = ComposeSpec {
            template: "{title}".into(),
            case: Some(CaseMode::Upper),
            ..ComposeSpec::default()
        };
        let rule = compose(&spec, &items, ExtensionScope::Stem);
        let plan = build_plan(
            &items,
            &rule,
            ExtensionScope::Stem,
            &NameEquivalence::IgnoreCase,
            |_| false,
            &|_| PENDING,
        );
        assert_eq!(plan.entries[0].status, EntryStatus::Pending);
        let plan = plan_with_metas(&items, &rule, &[None]);
        assert_eq!(plan.entries[0].status, EntryStatus::MissingValue);
        let plan = plan_with_metas(&items, &rule, &[Some(titled("t"))]);
        assert_eq!(plan.entries[0].new_name, "T.txt");
    }

    /// Failing condition: the format errors of the name template and the replacement string are
    /// returned with the kind (token / search pattern) mixed up (the dialog shows a different
    /// wording).
    #[test]
    fn compose_errors_keep_their_kind() {
        let build = |template: &str, search: &str, replace: &str, mode: SearchMode| {
            ComposedRule::build(
                &ComposeSpec {
                    template: template.into(),
                    replace: spec(mode, search, replace, false),
                    ..ComposeSpec::default()
                },
                &[],
                ExtensionScope::Stem,
                &|_| TokenLookup::EMPTY,
            )
            .err()
        };
        assert_eq!(
            build("{counter:+}", "", "", SearchMode::Fixed),
            Some(ComposeError::Template(TemplateError::InvalidToken(
                "{counter:+}".into()
            )))
        );
        assert_eq!(
            build("{name}", "a", "{taken:%Q}", SearchMode::Fixed),
            Some(ComposeError::Template(TemplateError::InvalidDateFormat(
                "%Q".into()
            )))
        );
        assert!(matches!(
            build("{name}", "a(", "", SearchMode::Regex),
            Some(ComposeError::Pattern(_))
        ));
        // While the search field is empty, the format of the replacement string is not looked at
        // (the replacement does nothing).
        assert_eq!(build("{name}", "", "{taken:%Q}", SearchMode::Fixed), None);
    }
}
