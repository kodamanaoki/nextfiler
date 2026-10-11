//! 一括リネームの置換文字列・連番の接頭辞/接尾辞に差し込むメタデータトークン（#2573）。
//!
//! `{taken}` / `{taken:<strftime書式>}` / `{width}` / `{height}` / `{title}` / `{artist}` /
//! `{album}` / `{pages}` を解釈する。未知の `{foo}` や閉じ括弧の無い `{` は文字のまま残し、
//! エスケープ記法は持たない。トークンの種類は [`Token`] に集約してあるので、将来のトークン
//! （#1370 の `{created}` 等）は同じ enum に足せる。
//!
//! 展開した値は [`sanitize_value`] でファイル名に使えない文字を `_` へ置換し、前後の空白を
//! 落とす。正規化後に空なら「値なし」として [`TokenUnavailable::Missing`] を返す。
//! 値の読み込みが済んでいない項目は [`TokenUnavailable::Pending`]（こちらが優先）。

use crate::domain::item_metadata::ItemMetadata;
use chrono::format::{Item, StrftimeItems};
use chrono::{DateTime, Local};
use std::fmt::Write as _;

/// `{taken}` の書式省略時の既定。
pub const DEFAULT_TAKEN_FORMAT: &str = "%Y%m%d_%H%M%S";

/// テンプレートの解析エラー。メッセージの i18n は呼び出し側（presentation）の仕事。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplateError {
    /// `{taken:<書式>}` の書式が strftime として解釈できない。
    InvalidDateFormat(String),
}

impl std::fmt::Display for TemplateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TemplateError::InvalidDateFormat(fmt) => {
                write!(f, "invalid date format in {{taken:{fmt}}}")
            }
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

/// 1 項目のメタデータの引き当て結果。
#[derive(Clone, Copy, Debug)]
pub enum MetadataLookup<'a> {
    /// 読み込み未完了。
    Pending,
    /// 読み込み済み。メタデータが全く無い項目は `None`。
    Ready(Option<&'a ItemMetadata>),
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
    /// 撮影日時。保持するのは strftime 書式（省略時は [`DEFAULT_TAKEN_FORMAT`]）。
    Taken(String),
    Width,
    Height,
    Title,
    Artist,
    Album,
    Pages,
}

impl Token {
    /// `{` と `}` の間の文字列を解釈する。未知の名前は `Ok(None)`。
    fn parse(body: &str) -> Result<Option<Token>, TemplateError> {
        let tok = match body {
            "taken" => Token::Taken(DEFAULT_TAKEN_FORMAT.to_string()),
            "width" => Token::Width,
            "height" => Token::Height,
            "title" => Token::Title,
            "artist" => Token::Artist,
            "album" => Token::Album,
            "pages" => Token::Pages,
            _ => match body.strip_prefix("taken:") {
                // 空の書式は既定書式と同じ扱いにする。
                Some("") => Token::Taken(DEFAULT_TAKEN_FORMAT.to_string()),
                Some(fmt) => {
                    validate_date_format(fmt)?;
                    Token::Taken(fmt.to_string())
                }
                None => return Ok(None),
            },
        };
        Ok(Some(tok))
    }

    /// 正規化前の値。参照先が無ければ `None`。
    fn raw_value(&self, m: &ItemMetadata) -> Option<String> {
        match self {
            Token::Taken(fmt) => {
                let local: DateTime<Local> = DateTime::from(m.date_taken?);
                format_date(&local, fmt)
            }
            Token::Width => m.width.map(|v| v.to_string()),
            Token::Height => m.height.map(|v| v.to_string()),
            Token::Title => m.title.clone(),
            Token::Artist => {
                if m.artists.is_empty() {
                    None
                } else {
                    Some(m.artists.join("; "))
                }
            }
            Token::Album => m.album.clone(),
            Token::Pages => m.page_count.map(|v| v.to_string()),
        }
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

    /// 1 つでもトークンを含むか（＝メタデータの読み込みが要るか）。
    pub fn uses_metadata(&self) -> bool {
        self.segments.iter().any(|s| matches!(s, Segment::Token(_)))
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

    /// トークンを `meta` の値で置き換えた文字列を返す。リテラル部分はそのまま、トークンの値は
    /// `escape` に従って退避する。
    pub fn expand(
        &self,
        meta: &MetadataLookup<'_>,
        escape: ValueEscape,
    ) -> Result<String, TokenUnavailable> {
        let mut out = String::new();
        for seg in &self.segments {
            match seg {
                Segment::Text(t) => out.push_str(t),
                Segment::Token(tok) => {
                    let m = match meta {
                        MetadataLookup::Pending => return Err(TokenUnavailable::Pending),
                        MetadataLookup::Ready(None) => return Err(TokenUnavailable::Missing),
                        MetadataLookup::Ready(Some(m)) => m,
                    };
                    let value = tok
                        .raw_value(m)
                        .and_then(|v| sanitize_value(&v))
                        .ok_or(TokenUnavailable::Missing)?;
                    match escape {
                        ValueEscape::None => out.push_str(&value),
                        ValueEscape::Dollar => out.push_str(&value.replace('$', "$$")),
                    }
                }
            }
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

    fn expand(t: &str, m: &ItemMetadata) -> Result<String, TokenUnavailable> {
        RenameTemplate::parse(t)
            .unwrap()
            .expand(&MetadataLookup::Ready(Some(m)), ValueEscape::None)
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
        assert!(t.uses_metadata());
        let u = RenameTemplate::parse("{unknown} {").unwrap();
        assert!(!u.uses_metadata());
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
            t.expand(&MetadataLookup::Pending, ValueEscape::None),
            Err(TokenUnavailable::Pending)
        );
    }

    #[test]
    fn dollar_escape_doubles_dollar_in_values_only() {
        let m = ItemMetadata {
            title: Some("a$1".into()),
            ..meta()
        };
        let t = RenameTemplate::parse("$x{title}").unwrap();
        let l = MetadataLookup::Ready(Some(&m));
        assert_eq!(t.expand(&l, ValueEscape::Dollar).unwrap(), "$xa$$1");
        assert_eq!(t.expand(&l, ValueEscape::None).unwrap(), "$xa$1");
    }
}
