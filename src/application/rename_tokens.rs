//! 一括リネームの置換文字列・連番の接頭辞/接尾辞に差し込むトークン（#2573 / #1370）。
//!
//! メタデータの `{taken}` / `{taken:<strftime書式>}` / `{width}` / `{height}` / `{title}` /
//! `{artist}` / `{album}` / `{pages}`（#2573）と、ファイルの日時 `{created}` / `{modified}`
//! （書式は `{taken}` と同じ）・所在の `{parent}` / `{grandparent}`（#1370）を解釈する。
//! 未知の `{foo}` や閉じ括弧の無い `{` は文字のまま残し、エスケープ記法は持たない。
//!
//! 値の出所は 2 つある。メタデータと日時は項目ごとに背景で読む（[`ItemFacts`]。読み終えるまでは
//! [`Scanned::Pending`]）。親・祖父のフォルダー名はパスから組めるので読み込みを待たない
//! （[`PathNames`]）。どちらを要るかは [`Token::needs_scan`] が決める。
//!
//! 展開した値は [`sanitize_value`] でファイル名に使えない文字を `_` へ置換し、前後の空白を
//! 落とす。正規化後に空なら「値なし」として [`TokenUnavailable::Missing`] を返す。
//! 値の読み込みが済んでいない項目は [`TokenUnavailable::Pending`]（こちらが優先）。

use crate::domain::item_metadata::ItemMetadata;
use chrono::format::{Item, StrftimeItems};
use chrono::{DateTime, Local};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::SystemTime;

/// 日時トークン（`{taken}` / `{created}` / `{modified}`）の書式省略時の既定。
pub const DEFAULT_DATE_FORMAT: &str = "%Y%m%d_%H%M%S";

/// テンプレートの解析エラー。メッセージの i18n は呼び出し側（presentation）の仕事。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplateError {
    /// 日時トークン（`{taken:<書式>}` 等）の書式が strftime として解釈できない。
    InvalidDateFormat(String),
}

impl std::fmt::Display for TemplateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TemplateError::InvalidDateFormat(fmt) => write!(f, "invalid date format: {fmt}"),
        }
    }
}

/// トークンを展開できなかった理由。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenUnavailable {
    /// メタデータの読み込みが未完了（実行を止める）。
    Pending,
    /// 読み込みは済んだが参照先の値が無い（その項目だけスキップする）。
    Missing,
}

/// 1 項目について背景で読む値（メタデータと日時）。値の無いフィールドは `None`。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ItemFacts {
    pub metadata: Option<Arc<ItemMetadata>>,
    pub created: Option<SystemTime>,
    pub modified: Option<SystemTime>,
}

/// 背景読み取りの引き当て結果。
#[derive(Clone, Copy, Debug)]
pub enum Scanned<'a> {
    /// 読み込み未完了。
    Pending,
    /// 読み込み済み。何も読めなかった項目は `None`。
    Ready(Option<&'a ItemFacts>),
}

/// パスから組める所在の名前。組めない（ドライブ直下・仮想パス等）ものは `None`。
#[derive(Clone, Copy, Debug, Default)]
pub struct PathNames<'a> {
    pub parent: Option<&'a str>,
    pub grandparent: Option<&'a str>,
}

/// 1 項目のトークン値の引き当て口。
#[derive(Clone, Copy, Debug)]
pub struct TokenLookup<'a> {
    pub names: PathNames<'a>,
    pub scanned: Scanned<'a>,
}

impl TokenLookup<'static> {
    /// どの値も持たない引き当て口（トークンはすべて値なし）。
    pub const EMPTY: Self = Self {
        names: PathNames {
            parent: None,
            grandparent: None,
        },
        scanned: Scanned::Ready(None),
    };
}

impl<'a> TokenLookup<'a> {
    /// 所在の名前を持たず、背景読み取りの結果だけを持つ引き当て口。
    pub fn scanned(scanned: Scanned<'a>) -> Self {
        Self {
            names: PathNames::default(),
            scanned,
        }
    }
}

/// 日時トークンが指す日時。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateField {
    /// 撮影日時（メタデータ）。
    Taken,
    /// 作成日時（FS）。
    Created,
    /// 更新日時（FS）。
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

/// 値を展開文字列へ入れるときの退避方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueEscape {
    /// そのまま挿入する（固定文字列の置換）。
    None,
    /// `$` を `$$` へ退避する（正規表現の展開文字列に入れる値）。
    Dollar,
}

/// 差し込めるトークン。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Token {
    /// 日時。保持するのは strftime 書式（省略時は [`DEFAULT_DATE_FORMAT`]）。
    Date(DateField, String),
    Width,
    Height,
    Title,
    Artist,
    Album,
    Pages,
    /// 項目を含むフォルダーの名前（#1370）。
    Parent,
    /// その 1 つ上のフォルダーの名前（#1370）。
    Grandparent,
}

impl Token {
    /// `{` と `}` の間の文字列を解釈する。未知の名前は `Ok(None)`。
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
            _ => return Self::parse_date(body),
        };
        Ok(Some(tok))
    }

    /// `{taken}` / `{taken:<書式>}` の形の日時トークン（`created` / `modified` も同じ）。
    fn parse_date(body: &str) -> Result<Option<Token>, TemplateError> {
        for field in DateField::ALL {
            let Some(rest) = body.strip_prefix(field.name()) else {
                continue;
            };
            let fmt = match rest.strip_prefix(':') {
                // 空の書式は既定書式と同じ扱いにする。
                None if rest.is_empty() => DEFAULT_DATE_FORMAT,
                Some("") => DEFAULT_DATE_FORMAT,
                Some(fmt) => {
                    validate_date_format(fmt)?;
                    fmt
                }
                // `{takenx}` のような別の名前。
                None => continue,
            };
            return Ok(Some(Token::Date(field, fmt.to_string())));
        }
        Ok(None)
    }

    /// 背景読み取り（[`ItemFacts`]）の値を要るか。所在の名前はパスから組むので要らない。
    fn needs_scan(&self) -> bool {
        !matches!(self, Token::Parent | Token::Grandparent)
    }

    /// FS の日時（[`ItemFacts::created`] / [`ItemFacts::modified`]）を要るか。
    fn needs_fs_times(&self) -> bool {
        matches!(
            self,
            Token::Date(DateField::Created | DateField::Modified, _)
        )
    }

    /// 正規化前の値。参照先が無ければ `Ok(None)`、読み込みが済んでいなければ `Err(Pending)`。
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
            // 上で返している（所在の名前は読み取りの状態に関わらず引ける）。
            Token::Parent => lookup.names.parent.map(str::to_string),
            Token::Grandparent => lookup.names.grandparent.map(str::to_string),
        })
    }
}

/// 書式を strftime として解析し、解釈できなければエラーにする。表示時の panic を避けるため
/// 実際に整形も試す。
fn validate_date_format(fmt: &str) -> Result<(), TemplateError> {
    let bad = || TemplateError::InvalidDateFormat(fmt.to_string());
    if StrftimeItems::new(fmt).any(|i| matches!(i, Item::Error)) {
        return Err(bad());
    }
    let sample = DateTime::<Local>::from(std::time::UNIX_EPOCH);
    format_date(&sample, fmt).map(|_| ()).ok_or_else(bad)
}

/// `Display` の失敗（`to_string` なら panic する）を `None` で受ける整形。
fn format_date(dt: &DateTime<Local>, fmt: &str) -> Option<String> {
    let mut out = String::new();
    write!(out, "{}", dt.format_with_items(StrftimeItems::new(fmt))).ok()?;
    Some(out)
}

/// ファイル名に使えない文字（`\ / : * ? " < > |` と制御文字）を `_` に置換し、前後の空白を
/// 落とす。結果が空なら `None`（値なし）。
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

/// 正規表現の置換文字列のリテラル部分を、後ろに何が連結されても意味が変わらない形へ書き換える。
///
/// - `$name` / `$1` → `${name}` / `${1}`（名前の終わりを明示する）
/// - `$$` と `${...}` はそのまま
/// - 名前の続かない単独の `$` → `$$`（regex クレートでは元々リテラルの `$`。後ろにトークンの値が
///   来ると `$値` という参照になってしまうので、退避形で固定する）
///
/// どれも regex クレートの展開規則の下で意味を変えない書き換えで、トークンを含まない置換文字列の
/// 結果は従来と同じ。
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
                // `${...}` は閉じ括弧まで写す（閉じなければ regex 側でもリテラル扱いの残り）。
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

/// 実パスから親・祖父のフォルダー名を組む（`{parent}` / `{grandparent}` の値, #1370）。
/// ルート（`C:\`・`\\server\share`）は名前を持たないので `None`。
///
/// 仮想パス（クラウド・接続型・書庫）には使わない——Google Drive の `gdrive://{id}` のように
/// パスの親がフォルダーを表さない形があるため、判定は呼び出し側が持つ。
pub fn folder_names(path: &std::path::Path) -> (Option<String>, Option<String>) {
    let name = |p: Option<&std::path::Path>| {
        p.and_then(std::path::Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
    };
    let parent = path.parent();
    (name(parent), name(parent.and_then(std::path::Path::parent)))
}

/// テンプレートの 1 片。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Segment {
    Text(String),
    Token(Token),
}

/// トークンを含みうる文字列。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RenameTemplate {
    segments: Vec<Segment>,
}

impl RenameTemplate {
    /// トークンを解釈しない、全体がリテラルのテンプレート。
    pub fn literal(text: impl Into<String>) -> Self {
        let text = text.into();
        let segments = if text.is_empty() {
            Vec::new()
        } else {
            vec![Segment::Text(text)]
        };
        Self { segments }
    }

    /// 文字列を解析する。未知の `{foo}` と閉じ括弧の無い `{` はそのまま文字として残す。
    pub fn parse(src: &str) -> Result<Self, TemplateError> {
        Self::parse_inner(src, false)
    }

    /// 正規表現の置換文字列として解析する。[`Self::parse`] との違いは 2 つ:
    ///
    /// - 直前が `$` の `{...}`（`${1}` / `${name}`）はキャプチャ参照なのでトークンとして読まない。
    ///   読むと、`(?P<title>…)` を `${title}` で参照していた既存の置換がメタデータへ化ける。
    /// - リテラル部分の参照を区切りの明確な形へ正規化する（[`normalize_regex_refs`]）。
    ///   regex クレートは `$name` の名前を英数字と `_` の最長一致で読むため、`$1{title}` の
    ///   `$1` がトークンの値（`Sunset`）と連結されて `$1Sunset` という別の名前になり、空へ展開される。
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
            // `$$` は `$` の退避なので、`{` の直前の `$` の連なりが奇数個のときだけ参照の `${`。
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
            // トークンでなければ `{` だけを文字として消費し、その直後から読み直す。
            text.push('{');
            rest = after;
        }
        text.push_str(rest);
        if !text.is_empty() {
            segments.push(Segment::Text(text));
        }
        Ok(Self { segments })
    }

    /// 1 つでもトークンを含むか（＝項目ごとに展開が要るか）。
    pub fn has_tokens(&self) -> bool {
        self.segments.iter().any(|s| matches!(s, Segment::Token(_)))
    }

    /// 背景読み取り（メタデータ・日時）を要るトークンを含むか。`{parent}` だけなら偽。
    pub fn needs_scan(&self) -> bool {
        self.segments
            .iter()
            .any(|s| matches!(s, Segment::Token(t) if t.needs_scan()))
    }

    /// FS の日時を要るトークン（`{created}` / `{modified}`）を含むか。`{taken}` は撮影日時
    /// （メタデータ）なので含めない。
    pub fn needs_fs_times(&self) -> bool {
        self.segments
            .iter()
            .any(|s| matches!(s, Segment::Token(t) if t.needs_fs_times()))
    }

    /// リテラル部分だけを `f` で変換した写しを返す（ワイルドカードの `*` / `?` 変換用）。
    /// `f` はテンプレート先頭から順に呼ばれる。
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

    /// トークンを `lookup` の値で置き換えた文字列を返す。リテラル部分はそのまま、トークンの値は
    /// `escape` に従って退避する。
    ///
    /// 値の無いトークンがあっても最後まで見て、読み込み中のトークンが 1 つでもあれば
    /// `Pending` を返す（`{parent}` の値が無いことより、まだ読めていないことを優先して示す）。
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
                    let Some(value) = tok.raw_value(lookup)?.and_then(|v| sanitize_value(&v))
                    else {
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
        }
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
        // `{{title}` は最初の `{` が文字、続きがトークン。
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
        // 解析は通っても整形が失敗しうる書式でも panic しない。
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

    /// 落ちる条件: `{created}` / `{modified}` が既定書式・指定書式で FS の日時を整形しない、
    /// または撮影日時と取り違える。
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
        // FS の日時を読むのは `{created}` / `{modified}` だけ（`{taken}` はメタデータ）。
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

    /// 落ちる条件: FS が日時を返さなかった項目（`None`）を値なし（スキップ）にしない。
    /// メタデータが無い項目でも日時は引ける（フォルダー・メタデータの無いファイル）。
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

    /// 落ちる条件: 日時トークンの書式エラーを `taken` 以外で検出しない、または前方一致で
    /// `{createdx}` のような別名をトークンとして読む。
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

    /// 落ちる条件: `{parent}` / `{grandparent}` が背景読み取りを要求する（読み込み中に
    /// `Pending` になる）、または値の無い所在を値なしにしない。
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

    /// 落ちる条件: 値なしのトークンが先にあると、後ろの読み込み中トークンを見ずに
    /// `Missing` を返す（「読み込み中」が優先という契約を破り、実行ボタンが先に有効になる）。
    #[test]
    fn pending_wins_over_missing_folder_name() {
        let t = RenameTemplate::parse("{parent}{title}").unwrap();
        assert_eq!(
            t.expand(&named(None, None), ValueEscape::None),
            Err(TokenUnavailable::Pending)
        );
    }

    /// 落ちる条件: ドライブ直下・UNC の共有直下で、ルートを親フォルダー名として返す。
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
